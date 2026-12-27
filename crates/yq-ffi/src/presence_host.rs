//! Directory presence heartbeat supervisor, dual-stack LAN discovery
//! (mDNS TXT + Ed25519-signed UDP 48710 beacon responder & active scanner),
//! and unified directory + LAN device cache/merging.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::{Endpoint, EndpointId, SecretKey, Watcher};
use tokio::sync::{Notify, watch};
use yq_core::directory::{DeviceRow, DirectoryError};
use yq_core::discovery::{
    self, BEACON_PORT, BeaconIdentity, LanDevice, LanMetadata, SERVICE_PORT_FALLBACK,
    bind_beacon_responder, id_from_txt, id_hex_prefix, merge_lan_device_in_place,
    pick_preferred_addr, probe_lan, probe_unicast_addrs_filtered,
};
use yq_core::settings::{AccountPeersStore, SettingsStore};

use crate::auth_store::{
    DirectoryHandle, NO_SERVER_HINT, REGISTRATION_REFUSED_HINT, save_short_id,
};
use crate::state::{
    AppState, DeviceSnapshot, LanDeviceSnapshot, current_platform, local_host_name,
    normalize_short_id, unix_ms_now,
};

const HEARTBEAT: Duration = Duration::from_secs(30);
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);
const LAN_SCAN_INTERVAL: Duration = Duration::from_secs(8);
const LAN_DEVICE_TTL: Duration = Duration::from_secs(25);
const LAN_UDP_PROBE_WINDOW: Duration = Duration::from_millis(600);
const LAN_MDNS_BROWSE_WINDOW: Duration = Duration::from_millis(600);

const STATUS_LAN_ACTIVE: &str = "局域网发现已开启：同网段设备可自动发现并凭验证码直连";

#[derive(Clone, Debug)]
struct CachedLanEntry {
    device: LanDevice,
    endpoint_id: String,
    last_seen_unix_ms: u64,
    last_seen_instant: Instant,
}

/// Shared in-memory LAN discovery cache and directory-device base table.
///
/// Both the background LAN scanner and directory/account device sync project
/// through this cache so LAN devices remain visible with zero directory server
/// and seamlessly merge with directory/account rows whenever both exist.
pub(crate) struct LanDiscoveryCache {
    entries: Mutex<HashMap<String, CachedLanEntry>>,
    directory_base: Mutex<Vec<(DeviceSnapshot, String)>>,
    refresh_notify: Notify,
}

impl Default for LanDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl LanDiscoveryCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            directory_base: Mutex::new(Vec::new()),
            refresh_notify: Notify::new(),
        }
    }

    pub fn trigger_refresh(&self) {
        self.refresh_notify.notify_one();
    }

    pub async fn notified(&self) {
        self.refresh_notify.notified().await;
    }

    pub fn upsert_batch(
        &self,
        devices: Vec<LanDevice>,
        local_id: Option<&EndpointId>,
        now_instant: Instant,
        now_unix_ms: u64,
    ) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        for dev in devices {
            let Some(peer_id) = id_from_txt(&dev.id_b64) else {
                continue;
            };
            if local_id.is_some_and(|local| *local == peer_id) {
                continue;
            }
            let endpoint_id = peer_id.to_string();
            if let Some(existing) = guard.get_mut(&dev.id_b64) {
                merge_lan_device_in_place(&mut existing.device, dev);
                existing.last_seen_unix_ms = now_unix_ms;
                existing.last_seen_instant = now_instant;
            } else {
                let key = dev.id_b64.clone();
                guard.insert(
                    key,
                    CachedLanEntry {
                        device: dev,
                        endpoint_id,
                        last_seen_unix_ms: now_unix_ms,
                        last_seen_instant: now_instant,
                    },
                );
            }
        }
    }

    pub fn evict_stale(&self, now_instant: Instant, ttl: Duration) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.retain(|_, entry| {
            now_instant.saturating_duration_since(entry.last_seen_instant) <= ttl
        });
    }

    pub fn clear_lan_devices(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub fn set_directory_base(&self, base: Vec<(DeviceSnapshot, String)>) {
        *self
            .directory_base
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = base;
    }

    pub fn clear_directory_base(&self) {
        self.directory_base
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub fn get_by_id_b64(&self, id_b64: &str) -> Option<LanDevice> {
        let key = id_b64.trim();
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .map(|e| e.device.clone())
    }

    pub fn resolve_input(&self, input: &str) -> Option<LanDevice> {
        let known: Vec<LanDevice> = self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|e| e.device.clone())
            .collect();
        discovery::resolve_input(input, &known)
    }

    /// Resolves the 9-digit directory `short_id` for a discovered [`LanDevice`]
    /// (from the beacon's `short_id` field, falling back to matching its Ed25519
    /// `EndpointId` against the cached directory device table).
    pub fn resolve_short_id_for_lan_device(&self, device: &LanDevice) -> Option<String> {
        let sid = normalize_short_id(&device.short_id);
        if !sid.is_empty() {
            return Some(sid);
        }
        let peer_pk = id_from_txt(&device.id_b64)?.to_string();
        let base = self
            .directory_base
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        base.iter().find_map(|(snap, pk)| {
            if !pk.is_empty() && pk.eq_ignore_ascii_case(&peer_pk) {
                let norm = normalize_short_id(&snap.id);
                (!norm.is_empty()).then_some(norm)
            } else {
                None
            }
        })
    }

    pub fn snapshot_lan_devices(&self, data_dir: &Path) -> Vec<LanDeviceSnapshot> {
        let settings = SettingsStore::open(data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let acct_session = yq_core::settings::AccountSessionStore::open(data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let peers = AccountPeersStore::open(data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let valid_acct =
            crate::account_host::has_valid_account_peer_context(&settings, &acct_session, &peers);
        let guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<LanDeviceSnapshot> = guard
            .values()
            .map(|entry| {
                let fallback_name = id_from_txt(&entry.device.id_b64)
                    .map(|id| format!("YQdesk-{}", id_hex_prefix(&id)))
                    .unwrap_or_else(|| "YQdesk".to_owned());
                let name = if entry.device.name.trim().is_empty() {
                    fallback_name
                } else {
                    entry.device.name.trim().to_owned()
                };
                let platform = if entry.device.platform.trim().is_empty() {
                    "windows".to_owned()
                } else {
                    entry.device.platform.trim().to_owned()
                };
                let account_bound = valid_acct
                    && peers
                        .peer_endpoint_ids
                        .iter()
                        .any(|pk| pk.eq_ignore_ascii_case(&entry.endpoint_id));
                LanDeviceSnapshot {
                    id: format!("lan:{}", entry.device.id_b64),
                    endpoint_id: entry.endpoint_id.clone(),
                    short_id: entry.device.short_id.trim().to_owned(),
                    name,
                    platform,
                    lan_addr: entry.device.addr.to_string(),
                    ip: entry.device.addr.ip().to_string(),
                    account_bound,
                    last_seen_unix_ms: entry.last_seen_unix_ms,
                    gnb_ip: String::new(),
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.account_bound
                .cmp(&a.account_bound)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub fn sync_to_state(
        &self,
        data_dir: &Path,
        state: &Arc<AppState>,
        controlling_short_id: &Arc<Mutex<Option<String>>>,
    ) {
        let mut lan_snaps = self.snapshot_lan_devices(data_dir);
        let dir_base = self
            .directory_base
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let active_target = controlling_short_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut merged =
            merge_directory_and_lan_devices(&dir_base, &lan_snaps, active_target.as_deref());
        crate::gnb_host::enrich_gnb_ips_on_snapshots(
            state,
            self,
            &dir_base,
            &mut lan_snaps,
            &mut merged,
        );
        let local_health = crate::service_ipc::collect_local_health();
        crate::service_ipc::enrich_devices_tags_and_health(
            Some(data_dir),
            &local_health,
            &mut merged,
        );
        state.update(|s| {
            s.device_health = local_health;
            apply_wol_bindings_to_devices(&mut merged, &s.wol_targets);
            s.lan_devices = lan_snaps;
            s.devices = merged;
        });
    }
}

fn apply_wol_bindings_to_devices(
    devices: &mut [DeviceSnapshot],
    wol_targets: &[crate::state::WolTargetSnapshot],
) {
    let bindings: HashMap<String, (String, String)> = wol_targets
        .iter()
        .map(|t| {
            (
                normalize_short_id(&t.id),
                (t.mac.clone(), t.broadcast.clone()),
            )
        })
        .collect();
    for dev in devices {
        if dev.mac.is_empty() {
            let key = normalize_short_id(&dev.id);
            if let Some((mac, broadcast)) = bindings.get(&key) {
                dev.mac = mac.clone();
                dev.broadcast = broadcast.clone();
            }
        }
    }
}

/// Losslessly merges directory/account devices (carrying optional 64-hex
/// `public_key`) with discovered LAN devices:
/// - When a directory row carries a non-empty `public_key`, ONLY matches
///   `public_key == lan.endpoint_id` (case-insensitive) — NEVER falls back to
///   self-reported `short_id` (prevents LAN beacon spoofing).
/// - Only when a directory row has an empty `public_key` may it match by
///   normalized `short_id`.
/// - Appends non-matching LAN peers as pure-LAN online devices (`id = lan:<id_b64>`).
pub(crate) fn merge_directory_and_lan_devices(
    directory_base: &[(DeviceSnapshot, String)],
    lan_devices: &[LanDeviceSnapshot],
    active_target: Option<&str>,
) -> Vec<DeviceSnapshot> {
    let mut rows: Vec<(DeviceSnapshot, String)> = directory_base
        .iter()
        .map(|(snap, pk)| {
            let mut s = snap.clone();
            s.is_lan = false;
            s.lan_addr.clear();
            s.lan_target.clear();
            if active_target.is_some_and(|t| !t.is_empty() && t == s.id) {
                s.controlled = true;
            }
            (s, pk.clone())
        })
        .collect();

    for lan in lan_devices {
        let lan_sid_norm = normalize_short_id(&lan.short_id);
        let matched = rows.iter_mut().find(|(dev, pk)| {
            let pk_trimmed = pk.trim();
            if !pk_trimmed.is_empty() {
                pk_trimmed.eq_ignore_ascii_case(&lan.endpoint_id)
            } else {
                !lan_sid_norm.is_empty() && normalize_short_id(&dev.id) == lan_sid_norm
            }
        });
        if let Some((dev, _)) = matched {
            dev.is_lan = true;
            dev.online = true;
            dev.lan_addr = lan.lan_addr.clone();
            dev.lan_target = lan.id.clone();
            if !lan.gnb_ip.is_empty() {
                dev.gnb_ip = lan.gnb_ip.clone();
            }
            if active_target == Some(lan.id.as_str()) {
                dev.controlled = true;
            }
            if dev.name.trim().is_empty() {
                dev.name = lan.name.clone();
            }
            if dev.platform.trim().is_empty() {
                dev.platform = lan.platform.clone();
            }
        } else {
            let controlled = active_target == Some(lan.id.as_str());
            rows.push((
                DeviceSnapshot {
                    id: lan.id.clone(),
                    name: lan.name.clone(),
                    alias: String::new(),
                    hostname: lan.name.clone(),
                    platform: lan.platform.clone(),
                    online: true,
                    controlled,
                    is_self: false,
                    account_bound: lan.account_bound,
                    last_seen_unix_ms: lan.last_seen_unix_ms,
                    mac: String::new(),
                    broadcast: String::new(),
                    is_lan: true,
                    lan_addr: lan.lan_addr.clone(),
                    lan_target: lan.id.clone(),
                    tags: Vec::new(),
                    health_summary: String::new(),
                    gnb_ip: lan.gnb_ip.clone(),
                },
                lan.endpoint_id.clone(),
            ));
        }
    }

    let mut list: Vec<DeviceSnapshot> = rows.into_iter().map(|(snap, _)| snap).collect();
    list.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| b.is_self.cmp(&a.is_self))
            .then_with(|| b.is_lan.cmp(&a.is_lan))
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_presence_supervisor(
    data_dir: PathBuf,
    secret: SecretKey,
    endpoint: Endpoint,
    mut active_custom_relay: Option<iroh::RelayUrl>,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Option<Arc<LanDiscoveryCache>>,
    mut shutdown: watch::Receiver<bool>,
    mut reload: watch::Receiver<u64>,
    mut service_delegated: watch::Receiver<bool>,
) {
    loop {
        if *shutdown.borrow_and_update() {
            break;
        }
        let settings = SettingsStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();

        let Some(handle) = DirectoryHandle::from_data_dir(&data_dir, &settings, secret.clone())
        else {
            if !*service_delegated.borrow() {
                crate::relay_resolver::sync_endpoint_relay_opt(
                    &endpoint,
                    &mut active_custom_relay,
                    &yq_core::transport::RelayOpt::Default,
                )
                .await;
                state.update(|s| {
                    s.footer_status = "未配置目录服务器".to_owned();
                    s.footer_online = false;
                    if s.assist_hint.is_empty() {
                        s.assist_hint = NO_SERVER_HINT.to_owned();
                    }
                });
            }
            if let Some(cache) = &lan_cache {
                cache.clear_directory_base();
                cache.sync_to_state(&data_dir, &state, &controlling_short_id);
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = service_delegated.changed() => continue,
                res = reload.changed() => {
                    if res.is_err() {
                        break;
                    }
                    continue;
                }
            }
        };

        let mut ticker = tokio::time::interval(HEARTBEAT);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watcher = endpoint.watch_addr();
        let mut registered: Option<String> = None;
        let mut relay_synced_this_epoch = false;

        loop {
            let step = tokio::select! {
                _ = shutdown.changed() => 0u8,
                res = reload.changed() => {
                    if res.is_err() { 0 } else { 1 }
                }
                res = service_delegated.changed() => {
                    if res.is_err() { 0 } else { 1 }
                }
                _ = ticker.tick() => 2,
                changed = watcher.updated() => {
                    if changed.is_ok() { 2 } else { 0 }
                }
            };
            if step == 0 {
                return;
            }
            if step == 1 {
                break;
            }

            if *service_delegated.borrow_and_update() {
                // While YQdeskService is active, NEVER register/publish GUI's
                // endpoint address so the service remains the sole directory
                // heartbeat owner. Keep the device list & account peer state
                // fresh (read-only) for outgoing controller sessions.
                let local_id = {
                    let cur = state.lock().device_id.clone();
                    if cur.is_empty() {
                        settings.short_id.clone()
                    } else {
                        Some(cur)
                    }
                };
                sync_devices_from_server(
                    &data_dir,
                    &settings,
                    &handle,
                    local_id.as_deref(),
                    &state,
                    &controlling_short_id,
                    lan_cache.as_deref(),
                )
                .await;
                continue;
            }

            if registered.is_none() {
                let snap = SettingsStore::open(&data_dir)
                    .and_then(|s| s.load())
                    .unwrap_or_default();
                let name = if snap.device_alias.trim().is_empty() {
                    local_host_name()
                } else {
                    snap.device_alias.trim().to_owned()
                };
                match handle
                    .dir
                    .register(
                        &handle.secret,
                        &name,
                        current_platform(),
                        &snap.registration_code,
                    )
                    .await
                {
                    Ok(short_id) => {
                        let _ = save_short_id(&data_dir, &short_id);
                        registered = Some(short_id.clone());
                        state.update(|s| {
                            s.device_id = short_id.clone();
                            s.footer_status = "已连接目录服务器 · 在线".to_owned();
                            s.footer_online = true;
                            s.network_status = format!("已连接服务器，设备 ID：{short_id}");
                            s.network_status_kind = "success".to_owned();
                            if s.assist_hint == NO_SERVER_HINT
                                || s.assist_hint == REGISTRATION_REFUSED_HINT
                            {
                                s.assist_hint.clear();
                            }
                        });
                    }
                    Err(DirectoryError::Status(401)) => {
                        state.update(|s| {
                            s.footer_status = "目录注册被拒绝".to_owned();
                            s.footer_online = false;
                            s.network_status = REGISTRATION_REFUSED_HINT.to_owned();
                            s.network_status_kind = "error".to_owned();
                            s.assist_hint = REGISTRATION_REFUSED_HINT.to_owned();
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "目录注册失败，稍后重试");
                        state.update(|s| {
                            s.footer_status = "目录服务器连接失败".to_owned();
                            s.footer_online = false;
                            s.network_status = "无法连接服务器，请检查地址与网络后重试".to_owned();
                            s.network_status_kind = "error".to_owned();
                        });
                    }
                }
            }

            if registered.is_some() {
                if !relay_synced_this_epoch {
                    let snap = SettingsStore::open(&data_dir)
                        .and_then(|s| s.load())
                        .unwrap_or_default();
                    crate::relay_resolver::refresh_standby_endpoint_relay(
                        &endpoint,
                        &mut active_custom_relay,
                        &data_dir,
                        &snap,
                        &secret,
                    )
                    .await;
                    relay_synced_this_epoch = true;
                }
                let addr = watcher.get();
                if let Err(DirectoryError::Status(401)) =
                    handle.dir.publish(&handle.secret, &addr).await
                {
                    registered = None;
                    relay_synced_this_epoch = false;
                }
            }

            let effective_local_id = registered.clone().or_else(|| {
                let cur = state.lock().device_id.clone();
                if cur.is_empty() {
                    settings.short_id.clone()
                } else {
                    Some(cur)
                }
            });
            sync_devices_from_server(
                &data_dir,
                &settings,
                &handle,
                effective_local_id.as_deref(),
                &state,
                &controlling_short_id,
                lan_cache.as_deref(),
            )
            .await;
        }
    }
}

async fn sync_devices_from_server(
    data_dir: &Path,
    settings: &yq_core::settings::SettingsFile,
    handle: &DirectoryHandle,
    local_short_id: Option<&str>,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    lan_cache: Option<&LanDiscoveryCache>,
) {
    let url = settings.server_url.trim();
    let active_acct = yq_core::settings::AccountSessionStore::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .filter(|acct| {
            acct.is_logged_in()
                && acct.server_url.trim().trim_end_matches('/') == url.trim_end_matches('/')
        });

    if let Some(acct) = active_acct {
        match handle.dir.account_devices(&acct.session_token).await {
            Ok(rows) => {
                let local_pk = handle.secret.public().to_string();
                crate::account_host::apply_account_devices_and_peers_with_lan(
                    data_dir,
                    &local_pk,
                    local_short_id,
                    rows,
                    state,
                    controlling_short_id,
                    lan_cache,
                );
                return;
            }
            Err(DirectoryError::Status(401)) => {
                crate::account_host::clear_invalid_account_session(
                    data_dir,
                    state,
                    controlling_short_id,
                    lan_cache,
                );
            }
            Err(_) => return,
        }
    }

    if let Ok(rows) = handle.dir.devices(&handle.secret).await {
        let local_pk = handle.secret.public().to_string();
        crate::account_host::apply_account_devices_and_peers_with_lan(
            data_dir,
            &local_pk,
            local_short_id,
            rows,
            state,
            controlling_short_id,
            lan_cache,
        );
    }
}

#[cfg(test)]
pub(crate) fn apply_directory_devices(
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
) {
    apply_directory_devices_with_lan(
        state,
        controlling_short_id,
        local_short_id,
        rows,
        None,
        None,
    );
}

pub(crate) fn apply_directory_devices_with_lan(
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
    lan_cache: Option<&LanDiscoveryCache>,
    data_dir: Option<&Path>,
) {
    let active_target = controlling_short_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let local_footer_online = state.lock().footer_online;

    let mut online_map = HashMap::new();
    let mut base_rows: Vec<(DeviceSnapshot, String)> = Vec::with_capacity(rows.len());
    for row in rows {
        let is_self = local_short_id.is_some_and(|sid| !sid.is_empty() && sid == row.short_id);
        let online = row.online || (is_self && local_footer_online);
        online_map.insert(row.short_id.clone(), online);
        // Legacy non-account directory mode hides self; account-bound mode retains
        // ALL devices under the account (including this machine, online & offline).
        if is_self && !row.account_bound {
            continue;
        }
        let controlled = active_target.as_deref() == Some(row.short_id.as_str());
        let platform = if row.platform.trim().is_empty() {
            "windows".to_owned()
        } else {
            row.platform
        };
        let hostname = if row.hostname.trim().is_empty() {
            row.name.clone()
        } else {
            row.hostname
        };
        let public_key = row.public_key;
        base_rows.push((
            DeviceSnapshot {
                id: row.short_id,
                name: row.name,
                alias: row.alias,
                hostname,
                platform,
                online,
                controlled,
                is_self,
                account_bound: row.account_bound,
                last_seen_unix_ms: row.last_seen_unix_ms.unwrap_or(0),
                mac: row.wol_mac,
                broadcast: row.wol_broadcast,
                is_lan: false,
                lan_addr: String::new(),
                lan_target: String::new(),
                tags: Vec::new(),
                health_summary: String::new(),
                gnb_ip: String::new(),
            },
            public_key,
        ));
    }

    let mut lan_list = if let (Some(cache), Some(dir)) = (lan_cache, data_dir) {
        cache.set_directory_base(base_rows.clone());
        cache.snapshot_lan_devices(dir)
    } else {
        if let Some(cache) = lan_cache {
            cache.set_directory_base(base_rows.clone());
        }
        state.lock().lan_devices.clone()
    };

    let mut merged =
        merge_directory_and_lan_devices(&base_rows, &lan_list, active_target.as_deref());
    if let Some(cache) = lan_cache {
        crate::gnb_host::enrich_gnb_ips_on_snapshots(
            state,
            cache,
            &base_rows,
            &mut lan_list,
            &mut merged,
        );
    }
    let local_health = crate::service_ipc::collect_local_health();
    crate::service_ipc::enrich_devices_tags_and_health(data_dir, &local_health, &mut merged);

    state.update(|s| {
        s.device_health = local_health;
        s.lan_devices = lan_list;
        apply_wol_bindings_to_devices(&mut merged, &s.wol_targets);
        s.devices = merged;
        for rec in &mut s.recent_devices {
            if let Some(&online) = online_map.get(&rec.id) {
                rec.online = online;
            }
        }
        for target in &mut s.wol_targets {
            let key = normalize_short_id(&target.id);
            if let Some(&online) = online_map.get(&key) {
                target.online = online;
            }
        }
    });
}

struct ActiveBeaconResponder {
    identity_tx: watch::Sender<Option<BeaconIdentity>>,
    shutdown_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveBeaconResponder {
    async fn stop(self) {
        let _ = self.identity_tx.send(None);
        let _ = self.shutdown_tx.send(true);
        self.task.abort();
        let _ = self.task.await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_lan_announcer(
    endpoint: Endpoint,
    secret: SecretKey,
    data_dir: PathBuf,
    state: Arc<AppState>,
    mut shutdown: watch::Receiver<bool>,
    mut service_delegated: watch::Receiver<bool>,
    mut allow_remote_rx: watch::Receiver<bool>,
    mut reload: watch::Receiver<u64>,
) {
    let id = secret.public();
    let mut watcher = endpoint.watch_addr();
    let mut announcer: Option<discovery::Announcer> = None;
    let mut announced: Option<(String, SocketAddr, LanMetadata)> = None;
    let mut responder: Option<ActiveBeaconResponder> = None;
    let mut ticker = tokio::time::interval(ANNOUNCE_POLL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let delegated = *service_delegated.borrow_and_update();
        let allow_remote = *allow_remote_rx.borrow_and_update();
        let loaded = SettingsStore::open(&data_dir).and_then(|s| s.load());
        let physical_lan_enabled = loaded.as_ref().map(|f| f.lan_discovery).unwrap_or(false);
        let gnb_running = state.lock().gnb.running;
        let lan_enabled = physical_lan_enabled || gnb_running;
        let file = loaded.unwrap_or_default();

        if delegated || !lan_enabled || !allow_remote {
            if let Some(old) = announcer.take() {
                let _ = tokio::task::spawn_blocking(move || old.stop()).await;
            }
            announced = None;
            if let Some(old_resp) = responder.take() {
                old_resp.stop().await;
            }
            let msg = if delegated {
                "局域网发现已交由系统服务托管"
            } else if !lan_enabled {
                "局域网发现已关闭"
            } else {
                "允许远程连接已关闭：已暂停局域网被控发现"
            };
            state.update(|s| {
                if s.discovery_status != msg {
                    s.discovery_status = msg.to_owned();
                }
            });
        } else {
            let direct = pick_preferred_addr(watcher.get().ip_addrs().copied());
            match direct {
                Some(direct) if direct.port() != SERVICE_PORT_FALLBACK => {
                    let short_id = {
                        let cur = state.lock().device_id.clone();
                        if !cur.trim().is_empty() {
                            cur.trim().to_owned()
                        } else {
                            file.short_id.clone().unwrap_or_default().trim().to_owned()
                        }
                    };
                    let name = if !file.device_alias.trim().is_empty() {
                        file.device_alias.trim().to_owned()
                    } else {
                        local_host_name()
                    };
                    let platform = current_platform().to_owned();
                    let instance = if !short_id.is_empty() {
                        format!("YQdesk-{short_id}")
                    } else {
                        format!("YQdesk-{}", id_hex_prefix(&id))
                    };
                    let meta = LanMetadata {
                        name: name.clone(),
                        platform: platform.clone(),
                        short_id: short_id.clone(),
                    };

                    // 1. mDNS announcer (only when physical LAN discovery is enabled).
                    let mut mdns_err: Option<String> = None;
                    if !physical_lan_enabled {
                        if let Some(old) = announcer.take() {
                            let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                        }
                        announced = None;
                    } else if announced.as_ref() != Some(&(instance.clone(), direct, meta.clone()))
                    {
                        if let Some(old) = announcer.take() {
                            let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                        }
                        announced = None;
                        let inst_clone = instance.clone();
                        let meta_clone = meta.clone();
                        match tokio::task::spawn_blocking(move || {
                            discovery::Announcer::announce_meta(
                                &inst_clone,
                                &id,
                                direct,
                                &meta_clone,
                            )
                        })
                        .await
                        {
                            Ok(Ok(new_ann)) => {
                                announcer = Some(new_ann);
                                announced = Some((instance, direct, meta));
                            }
                            Ok(Err(err)) => mdns_err = Some(err.to_string()),
                            Err(err) => mdns_err = Some(err.to_string()),
                        }
                    }

                    // 2. Signed UDP 48710 beacon responder.
                    let identity = BeaconIdentity {
                        quic_port: direct.port(),
                        name,
                        platform,
                        short_id,
                    };
                    let mut beacon_err: Option<String> = None;
                    if let Some(active) = &responder {
                        active.identity_tx.send_if_modified(|cur| {
                            if cur.as_ref() != Some(&identity) {
                                *cur = Some(identity.clone());
                                true
                            } else {
                                false
                            }
                        });
                    } else {
                        let (id_tx, id_rx) = watch::channel(Some(identity));
                        let (shut_tx, shut_rx) = watch::channel(false);
                        let bind_addr =
                            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, BEACON_PORT));
                        match bind_beacon_responder(bind_addr, secret.clone(), id_rx, shut_rx).await
                        {
                            Ok((_bound, task)) => {
                                responder = Some(ActiveBeaconResponder {
                                    identity_tx: id_tx,
                                    shutdown_tx: shut_tx,
                                    task,
                                });
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, "UDP 局域网信标端口绑定失败，稍后重试");
                                beacon_err = Some(err.to_string());
                            }
                        }
                    }

                    if announcer.is_some() || responder.is_some() {
                        state.update(|s| {
                            if s.discovery_status != STATUS_LAN_ACTIVE {
                                s.discovery_status = STATUS_LAN_ACTIVE.to_owned();
                            }
                        });
                    } else if let Some(err) = beacon_err.or(mdns_err) {
                        state.update(|s| {
                            s.discovery_status =
                                format!("局域网发现开启中，但宣告失败：{err}（稍后重试）");
                        });
                    }
                }
                _ => {
                    if let Some(old) = announcer.take() {
                        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                    }
                    announced = None;
                    if let Some(old_resp) = responder.take() {
                        old_resp.stop().await;
                    }
                    let msg = "局域网发现开启中：等待可宣告的直连地址…";
                    state.update(|s| {
                        if s.discovery_status != msg {
                            s.discovery_status = msg.to_owned();
                        }
                    });
                }
            }
        }

        tokio::select! {
            _ = ticker.tick() => {}
            changed = watcher.updated() => {
                if changed.is_err() {
                    break;
                }
            }
            _ = service_delegated.changed() => {}
            _ = allow_remote_rx.changed() => {}
            res = reload.changed() => {
                if res.is_err() {
                    break;
                }
            }
            _ = shutdown.changed() => break,
        }
    }

    if let Some(old) = announcer.take() {
        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
    }
    if let Some(old_resp) = responder.take() {
        old_resp.stop().await;
    }
}

/// Active controller-side LAN scanner: runs whenever `lan_discovery == true`
/// (independent of `service_delegated` and directory server configuration),
/// combining UDP 48710 signed probes with short-window non-blocking mDNS
/// browsing every 8s and evicting peers unseen for 25s.
pub(crate) async fn run_lan_scanner(
    endpoint: Endpoint,
    local_id: EndpointId,
    data_dir: PathBuf,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut watcher = endpoint.watch_addr();
    let mut ticker = tokio::time::interval(LAN_SCAN_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *shutdown.borrow_and_update() {
            break;
        }
        let lan_enabled = state.lock().lan_discovery;
        let gnb_peer_ips = crate::gnb_host::active_gnb_peer_ips(&state);
        if !lan_enabled && gnb_peer_ips.is_empty() {
            lan_cache.clear_lan_devices();
            state.update(|s| s.lan_scanning = false);
            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
        } else {
            state.update(|s| s.lan_scanning = true);
            let local_ips: Vec<IpAddr> = watcher.get().ip_addrs().map(|a| a.ip()).collect();

            let udp_fut = async {
                if lan_enabled {
                    probe_lan(
                        &local_ips,
                        BEACON_PORT,
                        LAN_UDP_PROBE_WINDOW,
                        Some(&local_id),
                    )
                    .await
                    .unwrap_or_default()
                } else {
                    Vec::new()
                }
            };
            let gnb_fut = probe_unicast_addrs_filtered(
                &gnb_peer_ips,
                BEACON_PORT,
                LAN_UDP_PROBE_WINDOW,
                Some(&local_id),
            );
            let mdns_fut = async {
                if lan_enabled {
                    tokio::task::spawn_blocking(|| discovery::browse(LAN_MDNS_BROWSE_WINDOW))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            };
            let (udp_list, gnb_list, mdns_list) = tokio::join!(udp_fut, gnb_fut, mdns_fut);

            let still_active = state.lock().lan_discovery
                || !crate::gnb_host::active_gnb_peer_ips(&state).is_empty();
            if still_active {
                let now_inst = Instant::now();
                let now_ms = unix_ms_now();
                if !mdns_list.is_empty() {
                    lan_cache.upsert_batch(mdns_list, Some(&local_id), now_inst, now_ms);
                }
                if !udp_list.is_empty() {
                    lan_cache.upsert_batch(udp_list, Some(&local_id), now_inst, now_ms);
                }
                if !gnb_list.is_empty() {
                    lan_cache.upsert_batch(gnb_list, Some(&local_id), now_inst, now_ms);
                }
                lan_cache.evict_stale(now_inst, LAN_DEVICE_TTL);
            } else {
                lan_cache.clear_lan_devices();
            }

            state.update(|s| s.lan_scanning = false);
            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
        }

        tokio::select! {
            _ = shutdown.changed() => break,
            _ = lan_cache.notified() => {}
            _ = ticker.tick() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::settings::{AccountPeersFile, AccountPeersStore};

    #[test]
    fn lan_cache_merges_with_directory_marks_account_bound_and_evicts_stale() {
        let dir = tempfile::tempdir().unwrap();
        let local_id = SecretKey::from([1u8; 32]).public();
        let peer_a = SecretKey::from([2u8; 32]).public();
        let peer_b = SecretKey::from([3u8; 32]).public();
        let peer_a_hex = peer_a.to_string();
        let peer_b_hex = peer_b.to_string();

        // Mark peer_a as same-account trusted in account.json + settings.json + account_peers.json.
        let settings_store = SettingsStore::open(dir.path()).unwrap();
        let mut sf = settings_store.load().unwrap();
        sf.server_url = "http://127.0.0.1:8080".into();
        settings_store.save(&sf).unwrap();

        yq_core::settings::AccountSessionStore::open(dir.path())
            .unwrap()
            .save(&yq_core::settings::AccountSessionFile {
                server_url: "http://127.0.0.1:8080".into(),
                username: "alice".into(),
                session_token: "tok-alice".into(),
                expires_unix_ms: 99_999,
                device_bound: true,
            })
            .unwrap();

        AccountPeersStore::open(dir.path())
            .unwrap()
            .save(&AccountPeersFile {
                server_url: "http://127.0.0.1:8080".into(),
                username: "alice".into(),
                this_device_bound: true,
                updated_unix_ms: 1000,
                peer_endpoint_ids: vec![peer_a_hex.clone()],
            })
            .unwrap();

        let cache = LanDiscoveryCache::new();
        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(None));
        let t0 = Instant::now();

        // Insert local_id (must be filtered), peer_a (account-bound), and peer_b (pure LAN).
        let sock_local: SocketAddr = "192.168.31.10:65001".parse().unwrap();
        let sock_a: SocketAddr = "192.168.31.20:65002".parse().unwrap();
        let sock_b: SocketAddr = "192.168.31.30:65003".parse().unwrap();
        cache.upsert_batch(
            vec![
                LanDevice {
                    id_b64: discovery::txt_id(&local_id),
                    addr: sock_local,
                    addrs: vec![sock_local],
                    name: "SelfPC".into(),
                    platform: "windows".into(),
                    short_id: "111111111".into(),
                },
                LanDevice {
                    id_b64: discovery::txt_id(&peer_a),
                    addr: sock_a,
                    addrs: vec![sock_a],
                    name: "WorkPC".into(),
                    platform: "windows".into(),
                    short_id: "222222222".into(),
                },
                LanDevice {
                    id_b64: discovery::txt_id(&peer_b),
                    addr: sock_b,
                    addrs: vec![sock_b],
                    name: String::new(), // tests YQdesk-<6hex> fallback
                    platform: "macos".into(),
                    short_id: String::new(),
                },
            ],
            Some(&local_id),
            t0,
            5_000,
        );

        // 1. Without any directory server, s.devices still lists both LAN devices!
        cache.sync_to_state(dir.path(), &state, &controlling);
        let snap1 = state.snapshot();
        assert_eq!(snap1.lan_devices.len(), 2);
        assert_eq!(snap1.devices.len(), 2);
        let lan_a = snap1
            .lan_devices
            .iter()
            .find(|d| d.endpoint_id == peer_a_hex)
            .unwrap();
        assert!(lan_a.account_bound);
        assert_eq!(lan_a.id, format!("lan:{}", discovery::txt_id(&peer_a)));
        assert_eq!(lan_a.ip, "192.168.31.20");
        let lan_b = snap1
            .lan_devices
            .iter()
            .find(|d| d.endpoint_id == peer_b_hex)
            .unwrap();
        assert!(!lan_b.account_bound);
        assert!(lan_b.name.starts_with("YQdesk-"));

        // 2. Directory sync brings peer_a (offline in directory) + another offline dir device.
        //    peer_a must merge in-place (is_lan=true, online=true, lan_target=lan:...),
        //    and pure-LAN peer_b must remain visible!
        apply_directory_devices_with_lan(
            &state,
            &controlling,
            Some("111111111"),
            vec![
                DeviceRow {
                    short_id: "222222222".into(),
                    public_key: peer_a_hex.clone(),
                    name: "WorkPC-Dir".into(),
                    online: false,
                    account_bound: true,
                    ..Default::default()
                },
                DeviceRow {
                    short_id: "333333333".into(),
                    public_key: String::new(),
                    name: "OfflineDirPC".into(),
                    online: false,
                    account_bound: true,
                    ..Default::default()
                },
            ],
            Some(&cache),
            Some(dir.path()),
        );
        let snap2 = state.snapshot();
        assert_eq!(snap2.devices.len(), 3);
        let merged_a = snap2.devices.iter().find(|d| d.id == "222222222").unwrap();
        assert!(merged_a.is_lan);
        assert!(merged_a.online);
        assert_eq!(merged_a.lan_addr, "192.168.31.20:65002");
        assert_eq!(
            merged_a.lan_target,
            format!("lan:{}", discovery::txt_id(&peer_a))
        );
        assert!(
            snap2
                .devices
                .iter()
                .any(|d| d.id == format!("lan:{}", discovery::txt_id(&peer_b)) && d.is_lan)
        );

        // 3. Evict after >25s: pure-LAN peer_b disappears, peer_a reverts to directory offline.
        cache.evict_stale(t0 + Duration::from_secs(26), LAN_DEVICE_TTL);
        cache.sync_to_state(dir.path(), &state, &controlling);
        let snap3 = state.snapshot();
        assert!(snap3.lan_devices.is_empty());
        assert_eq!(snap3.devices.len(), 2);
        let reverted_a = snap3.devices.iter().find(|d| d.id == "222222222").unwrap();
        assert!(!reverted_a.is_lan);
        assert!(!reverted_a.online);
        assert!(reverted_a.lan_addr.is_empty());
        assert!(reverted_a.lan_target.is_empty());
    }

    #[test]
    fn lan_beacon_spoofed_short_id_cannot_hijack_directory_row_with_public_key() {
        let victim_pk = SecretKey::generate().public().to_string();
        let attacker_id = SecretKey::generate().public();
        let attacker_pk = attacker_id.to_string();
        let attacker_lan_id = format!("lan:{}", discovery::txt_id(&attacker_id));

        let dir_rows = vec![(
            DeviceSnapshot {
                id: "222222222".into(),
                name: "VictimOfficePC".into(),
                alias: String::new(),
                hostname: String::new(),
                platform: "windows".into(),
                online: false,
                controlled: false,
                is_self: false,
                account_bound: true,
                last_seen_unix_ms: 0,
                mac: String::new(),
                broadcast: String::new(),
                is_lan: false,
                lan_addr: String::new(),
                lan_target: String::new(),
                tags: Vec::new(),
                health_summary: String::new(),
                gnb_ip: String::new(),
            },
            victim_pk,
        )];
        let spoofed_lan = vec![LanDeviceSnapshot {
            id: attacker_lan_id.clone(),
            endpoint_id: attacker_pk,
            short_id: "222222222".into(),
            name: "Spoofer".into(),
            platform: "windows".into(),
            lan_addr: "192.168.1.99:48700".into(),
            ip: "192.168.1.99".into(),
            account_bound: false,
            last_seen_unix_ms: 1_000,
            gnb_ip: String::new(),
        }];

        let merged = merge_directory_and_lan_devices(&dir_rows, &spoofed_lan, None);
        assert_eq!(merged.len(), 2, "spoofer must NOT merge into victim row");
        let victim = merged.iter().find(|d| d.id == "222222222").unwrap();
        assert!(!victim.is_lan);
        assert!(!victim.online);
        assert!(victim.lan_target.is_empty());
        assert!(merged.iter().any(|d| d.id == attacker_lan_id && d.is_lan));
    }

    #[tokio::test]
    async fn account_devices_401_immediately_clears_session_and_peers_and_tags_health_project() {
        use std::future::Future;
        use std::pin::Pin;
        use yq_core::directory::{Directory, LookupReply};
        use yq_core::settings::AccountSessionStore;

        struct Reject401Dir;
        impl Directory for Reject401Dir {
            fn register(
                &self,
                _s: &SecretKey,
                _n: &str,
                _p: &str,
                _c: &str,
            ) -> Pin<Box<dyn Future<Output = Result<String, DirectoryError>> + Send + '_>>
            {
                Box::pin(std::future::ready(Ok("111111111".to_owned())))
            }
            fn publish(
                &self,
                _s: &SecretKey,
                _a: &iroh::EndpointAddr,
            ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
                Box::pin(std::future::ready(Ok(())))
            }
            fn lookup(
                &self,
                _s: &SecretKey,
                _id: &str,
            ) -> Pin<Box<dyn Future<Output = Result<LookupReply, DirectoryError>> + Send + '_>>
            {
                Box::pin(std::future::ready(Err(DirectoryError::Status(404))))
            }
            fn devices(
                &self,
                _s: &SecretKey,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>>
            {
                Box::pin(std::future::ready(Ok(vec![
                    DeviceRow {
                        short_id: "111111111".into(),
                        name: "SelfPC".into(),
                        online: true,
                        account_bound: true,
                        ..Default::default()
                    },
                    DeviceRow {
                        short_id: "222222222".into(),
                        name: "RemoteSrv".into(),
                        online: true,
                        account_bound: true,
                        ..Default::default()
                    },
                ])))
            }
            fn relay(
                &self,
                _s: &SecretKey,
            ) -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>>
            {
                Box::pin(std::future::ready(Ok(None)))
            }
            fn account_devices(
                &self,
                _token: &str,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>>
            {
                Box::pin(std::future::ready(Err(DirectoryError::Status(401))))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let peer_id = SecretKey::from([9u8; 32]).public();
        let store = SettingsStore::open(dir.path()).unwrap();
        let mut settings = store.load().unwrap();
        settings.server_url = "http://127.0.0.1:8710".into();
        settings.set_device_tags("222222222", ["公司", "服务器"]);
        settings.cache_device_health("222222222", "8核 · 内存 4/16 GB · 磁盘余 120 GB · 运行 5天");
        store.save(&settings).unwrap();

        AccountSessionStore::open(dir.path())
            .unwrap()
            .save(&yq_core::settings::AccountSessionFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                session_token: "expired-token".into(),
                expires_unix_ms: 99_999,
                device_bound: true,
            })
            .unwrap();
        AccountPeersStore::open(dir.path())
            .unwrap()
            .save(&AccountPeersFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                this_device_bound: true,
                updated_unix_ms: 1_000,
                peer_endpoint_ids: vec![peer_id.to_string()],
            })
            .unwrap();
        assert!(crate::account_host::is_same_account_trusted_peer(
            dir.path(),
            &peer_id
        ));

        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.account.logged_in = true;
            s.account.username = "alice".into();
            s.account.this_device_bound = true;
            s.account.peer_count = 1;
        });
        let controlling = Arc::new(Mutex::new(None));
        let handle = DirectoryHandle {
            dir: Arc::new(Reject401Dir),
            secret: SecretKey::from([1u8; 32]),
        };

        sync_devices_from_server(
            dir.path(),
            &settings,
            &handle,
            Some("111111111"),
            &state,
            &controlling,
            None,
        )
        .await;

        // 401 must have wiped account.json & account_peers.json and revoked auto-trust!
        assert!(
            !AccountSessionStore::open(dir.path())
                .unwrap()
                .load()
                .unwrap()
                .is_logged_in()
        );
        assert!(
            !AccountPeersStore::open(dir.path())
                .unwrap()
                .load()
                .unwrap()
                .this_device_bound
        );
        assert!(!crate::account_host::is_same_account_trusted_peer(
            dir.path(),
            &peer_id
        ));

        let snap = state.snapshot();
        assert!(!snap.account.logged_in);
        assert!(snap.account.username.is_empty());
        assert!(!snap.device_health.is_empty());

        let self_dev = snap.devices.iter().find(|d| d.id == "111111111").unwrap();
        assert!(self_dev.is_self);
        assert_eq!(self_dev.health_summary, snap.device_health);

        let remote_dev = snap.devices.iter().find(|d| d.id == "222222222").unwrap();
        assert_eq!(remote_dev.tags, vec!["公司", "服务器"]);
        assert_eq!(
            remote_dev.health_summary,
            "8核 · 内存 4/16 GB · 磁盘余 120 GB · 运行 5天"
        );
    }
}
