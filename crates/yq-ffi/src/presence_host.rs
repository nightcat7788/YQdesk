//! Directory presence heartbeat supervisor and LAN mDNS announcer for the
//! controlled-side standby host.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::{Endpoint, SecretKey, Watcher};
use tokio::sync::watch;
use yq_core::directory::{DeviceRow, DirectoryError};
use yq_core::settings::SettingsStore;

use crate::auth_store::{
    DirectoryHandle, NO_SERVER_HINT, REGISTRATION_REFUSED_HINT, save_short_id,
};
use crate::state::{
    AppState, DeviceSnapshot, current_platform, local_host_name, normalize_short_id,
};

const HEARTBEAT: Duration = Duration::from_secs(30);
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_presence_supervisor(
    data_dir: PathBuf,
    secret: SecretKey,
    endpoint: Endpoint,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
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
                state.update(|s| {
                    s.footer_status = "未配置目录服务器".to_owned();
                    s.footer_online = false;
                    if s.assist_hint.is_empty() {
                        s.assist_hint = NO_SERVER_HINT.to_owned();
                    }
                });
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
                let addr = watcher.get();
                if let Err(DirectoryError::Status(401)) =
                    handle.dir.publish(&handle.secret, &addr).await
                {
                    registered = None;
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
            )
            .await;
        }
    }
}

async fn sync_devices_from_server(
    data_dir: &std::path::Path,
    settings: &yq_core::settings::SettingsFile,
    handle: &DirectoryHandle,
    local_short_id: Option<&str>,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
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
                crate::account_host::apply_account_devices_and_peers(
                    data_dir,
                    &local_pk,
                    local_short_id,
                    rows,
                    state,
                    controlling_short_id,
                );
                return;
            }
            Err(DirectoryError::Status(401)) => {
                // Token was revoked or expired (e.g. logged out on GUI): clear
                // stale account & peer trust files immediately.
                if let Ok(store) = yq_core::settings::AccountSessionStore::open(data_dir) {
                    let _ = store.clear();
                }
                if let Ok(peers) = yq_core::settings::AccountPeersStore::open(data_dir) {
                    let _ = peers.clear();
                }
                state.update(|s| {
                    s.account.logged_in = false;
                    s.account.this_device_bound = false;
                    s.account.peer_count = 0;
                    s.account.status_message = "账号会话已失效，请重新登录".to_owned();
                    s.account.status_kind = "error".to_owned();
                });
            }
            Err(_) => return,
        }
    }

    if let Ok(rows) = handle.dir.devices(&handle.secret).await {
        let local_pk = handle.secret.public().to_string();
        crate::account_host::apply_account_devices_and_peers(
            data_dir,
            &local_pk,
            local_short_id,
            rows,
            state,
            controlling_short_id,
        );
    }
}

pub(crate) fn apply_directory_devices(
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
) {
    let active_target = controlling_short_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let local_footer_online = state.lock().footer_online;

    let mut online_map = std::collections::HashMap::new();
    let mut list: Vec<DeviceSnapshot> = Vec::with_capacity(rows.len());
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
        list.push(DeviceSnapshot {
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
        });
    }
    list.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| b.is_self.cmp(&a.is_self))
            .then_with(|| a.id.cmp(&b.id))
    });
    state.update(|s| {
        let bindings: std::collections::HashMap<String, (String, String)> = s
            .wol_targets
            .iter()
            .map(|t| {
                (
                    normalize_short_id(&t.id),
                    (t.mac.clone(), t.broadcast.clone()),
                )
            })
            .collect();
        for dev in &mut list {
            if dev.mac.is_empty() {
                let key = normalize_short_id(&dev.id);
                if let Some((mac, broadcast)) = bindings.get(&key) {
                    dev.mac = mac.clone();
                    dev.broadcast = broadcast.clone();
                }
            }
        }
        s.devices = list;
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

pub(crate) async fn run_lan_announcer(
    endpoint: Endpoint,
    id: iroh::EndpointId,
    data_dir: PathBuf,
    state: Arc<AppState>,
    mut shutdown: watch::Receiver<bool>,
    mut service_delegated: watch::Receiver<bool>,
) {
    let mut watcher = endpoint.watch_addr();
    let mut announcer: Option<yq_core::discovery::Announcer> = None;
    let mut announced: Option<(String, std::net::SocketAddr)> = None;
    let mut ticker = tokio::time::interval(ANNOUNCE_POLL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = watcher.updated() => {
                if changed.is_err() {
                    break;
                }
            }
            _ = service_delegated.changed() => {}
            _ = shutdown.changed() => break,
        }
        if *service_delegated.borrow_and_update() {
            if let Some(old) = announcer.take() {
                let _ = tokio::task::spawn_blocking(move || old.stop()).await;
            }
            announced = None;
            let msg = "局域网发现已交由系统服务托管";
            state.update(|s| {
                if s.discovery_status != msg {
                    s.discovery_status = msg.to_owned();
                }
            });
            continue;
        }
        let loaded = SettingsStore::open(&data_dir).and_then(|s| s.load());
        let enabled = loaded.as_ref().map(|f| f.lan_discovery).unwrap_or(false);
        let file = loaded.unwrap_or_default();
        let direct = watcher
            .get()
            .ip_addrs()
            .copied()
            .find(|addr| addr.port() != yq_core::discovery::SERVICE_PORT_FALLBACK);

        match (enabled, direct) {
            (true, Some(direct)) => {
                let instance = match file.short_id.as_deref() {
                    Some(short) if !short.trim().is_empty() => format!("YQdesk-{short}"),
                    _ => format!("YQdesk-{}", yq_core::discovery::id_hex_prefix(&id)),
                };
                if announced.as_ref() != Some(&(instance.clone(), direct)) {
                    if let Some(old) = announcer.take() {
                        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                    }
                    announced = None;
                    let inst_clone = instance.clone();
                    match tokio::task::spawn_blocking(move || {
                        yq_core::discovery::Announcer::announce(&inst_clone, &id, direct)
                    })
                    .await
                    {
                        Ok(Ok(new_ann)) => {
                            announcer = Some(new_ann);
                            announced = Some((instance, direct));
                            state.update(|s| {
                                s.discovery_status =
                                    "局域网发现开启中：本机正在局域网里宣告，其他设备输入 IP 就能直连"
                                        .to_owned();
                            });
                        }
                        Ok(Err(err)) => {
                            state.update(|s| {
                                s.discovery_status =
                                    format!("局域网发现开启中，但宣告失败：{err}（稍后重试）");
                            });
                        }
                        Err(err) => {
                            state.update(|s| {
                                s.discovery_status =
                                    format!("局域网发现开启中，但宣告失败：{err}（稍后重试）");
                            });
                        }
                    }
                }
            }
            _ => {
                if let Some(old) = announcer.take() {
                    let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                }
                announced = None;
                let msg = if enabled {
                    "局域网发现开启中：等待可宣告的直连地址…"
                } else {
                    "局域网发现已关闭"
                };
                state.update(|s| {
                    if s.discovery_status != msg {
                        s.discovery_status = msg.to_owned();
                    }
                });
            }
        }
    }

    if let Some(old) = announcer.take() {
        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
    }
}
