//! Directory presence heartbeat supervisor, dual-stack LAN discovery
//! (mDNS TXT + Ed25519-signed UDP 48710 beacon responder & active scanner),
//! and unified directory + LAN device cache/merging.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::{Endpoint, EndpointId, SecretKey, Watcher};
use tokio::sync::{Notify, watch};
use yq_core::directory::{DeviceRow, DirectoryError};
use yq_core::discovery::{
    self, BEACON_PORT, BeaconIdentity, LanDevice, LanMetadata, SERVICE_PORT_FALLBACK,
    beacon::probe_unicast_addrs_guarded, bind_beacon_responder, id_from_txt, id_hex_prefix,
    merge_lan_device_in_place, pick_preferred_addr, probe_lan,
};
use yq_core::settings::{AccountPeersStore, SettingsStore};

use crate::auth_store::{
    DirectoryHandle, NO_SERVER_HINT, REGISTRATION_REFUSED_HINT, save_short_id,
};
use crate::gnb_dial::{allows_gnb, should_attempt_gnb_direct};
use crate::state::{
    AppState, DeviceSnapshot, LanDeviceSnapshot, current_platform, local_host_name,
    normalize_short_id, unix_ms_now,
};

const HEARTBEAT: Duration = Duration::from_secs(30);
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);
fn registration_hint(err: &DirectoryError) -> &'static str {
    match err {
        DirectoryError::Status(401) => REGISTRATION_REFUSED_HINT,
        DirectoryError::Status(403) => "目录服务器拒绝注册，请确认该账号或设备有注册权限。",
        DirectoryError::Status(404) => "找不到注册接口，请核对目录地址和反向代理路径。",
        DirectoryError::Status(429) => "注册请求过于频繁，请等待自动重试。",
        DirectoryError::Status(500..=599) => "目录服务暂时不可用，请稍后重试或联系管理员。",
        DirectoryError::Config(_) => "目录配置无效，请核对服务器地址。",
        DirectoryError::Decode(_) => "无法识别目录响应，请检查服务版本与代理设置。",
        DirectoryError::Http(reason) if reason == "timeout" => {
            "注册请求超时，请检查网络和代理后重试。"
        }
        DirectoryError::Http(reason) if reason == "dns" => {
            "无法解析目录域名，请核对域名和 DNS 设置。"
        }
        DirectoryError::Http(reason) if reason == "tls" => {
            "无法建立安全连接，请检查服务器证书和本机时间。"
        }
        DirectoryError::Http(reason) if reason == "connect" => {
            "无法建立连接，请核对目录服务是否运行及端口是否正确。"
        }
        _ => "注册失败，原因待确认。请运行网络诊断后重试。",
    }
}

const LAN_SCAN_INTERVAL: Duration = crate::gnb_budget::INTERVAL;
const LAN_DEVICE_TTL: Duration = Duration::from_secs(25);
const LAN_UDP_PROBE_WINDOW: Duration = Duration::from_millis(600);
const LAN_MDNS_BROWSE_WINDOW: Duration = Duration::from_millis(600);

const STATUS_LAN_ACTIVE: &str = "局域网发现已开启：同网段设备可自动发现并凭验证码直连";

// For loops that already do the initial work before waiting. An ordinary
// interval starts with a ready tick and repeats the startup scan immediately.
fn discovery_interval(period: Duration) -> tokio::time::Interval {
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker
}

fn publish_discovery_status(state: &AppState, status: &str) {
    let mut s = state.lock();
    if s.discovery_status != status {
        status.clone_into(&mut s.discovery_status);
    }
}

fn is_overlay_peer(ip: IpAddr, peers: &[Ipv4Addr]) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(v4) if peers.contains(&v4))
}

fn local_overlay_ip(state: &AppState) -> Option<IpAddr> {
    let s = state.lock();
    s.gnb
        .virtual_ip
        .trim()
        .parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| !ip.is_unspecified())
        .map(IpAddr::V4)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscoverySource {
    Mdns,
    Lan,
    Gnb,
}

/// LAN and mDNS track individual sockets. Only the latest signed GNB batch
/// for a peer proves its overlay sockets, independently of LAN observations.
#[derive(Debug)]
struct LanObservation {
    source: DiscoverySource,
    device: LanDevice,
    seen: Instant,
    unix_ms: u64,
}

#[derive(Debug)]
struct CachedLanEntry {
    endpoint_id: String,
    paths: Vec<LanObservation>,
}

impl CachedLanEntry {
    fn merged_at(&self, now: Instant) -> Option<(LanDevice, u64)> {
        let mut live = self
            .paths
            .iter()
            .filter(|p| now.saturating_duration_since(p.seen) <= LAN_DEVICE_TTL);
        let first = live.next()?;
        let mut device = first.device.clone();
        let mut last_seen = first.unix_ms;
        for path in live {
            merge_lan_device_in_place(&mut device, path.device.clone());
            last_seen = path.unix_ms;
        }
        Some((device, last_seen))
    }
}

// This policy only limits background discovery on the fixed beacon port.
// A user can still dial the authenticated peer, even when auto-refresh paused.
const GNB_BATCH_LIMIT: usize = crate::gnb_budget::BATCH;
const GNB_SILENT_LIMIT: u8 = 5;
const GNB_PENDING_LIMIT: usize = crate::gnb_budget::OUTSTANDING;

struct PendingProbe {
    misses: u8,
    next: Instant,
    reserved: Option<crate::gnb_budget::Outstanding>,
}

#[derive(Default)]
struct OverlayRefresh {
    // Only current-room IPs are kept. A successful signed reply clears
    // outstanding misses even when received by an explicit dial.
    pending: HashMap<Ipv4Addr, PendingProbe>,
    next_batch: Option<Instant>,
    cursor: usize,
}

impl OverlayRefresh {
    fn paused(&self) -> bool {
        self.pending
            .values()
            .any(|pending| pending.misses >= GNB_SILENT_LIMIT)
            || self
                .pending
                .values()
                .map(|pending| pending.misses as usize)
                .sum::<usize>()
                >= GNB_PENDING_LIMIT
    }

    #[cfg(test)]
    fn take(&mut self, ips: &[Ipv4Addr], now: Instant) -> Vec<Ipv4Addr> {
        self.take_if(ips, now, |_, _| true)
    }

    fn take_if(
        &mut self,
        ips: &[Ipv4Addr],
        now: Instant,
        reserve: impl Fn(Ipv4Addr, &mut Option<crate::gnb_budget::Outstanding>) -> bool,
    ) -> Vec<Ipv4Addr> {
        if ips.is_empty() || self.next_batch.is_some_and(|next| next > now) {
            return Vec::new();
        }
        // active_gnb_peer_ips is sorted and deduplicated.
        self.pending.retain(|ip, _| ips.binary_search(ip).is_ok());
        let remaining = GNB_PENDING_LIMIT.saturating_sub(
            self.pending
                .values()
                .map(|pending| pending.misses as usize)
                .sum::<usize>(),
        );
        let limit = GNB_BATCH_LIMIT.min(remaining);
        let mut due = Vec::with_capacity(limit);
        for _ in 0..ips.len() {
            if due.len() == limit {
                break;
            }
            self.cursor %= ips.len();
            let ip = ips[self.cursor];
            self.cursor += 1;
            let entry = self.pending.entry(ip).or_insert(PendingProbe {
                misses: 0,
                next: now,
                reserved: None,
            });
            if entry.misses >= GNB_SILENT_LIMIT || now < entry.next {
                continue;
            }
            if !reserve(ip, &mut entry.reserved) {
                if entry.misses == 0 {
                    self.pending.remove(&ip);
                }
                // Do not scan the whole directory against a full machine budget.
                if due.is_empty() && !self.cursor.is_multiple_of(GNB_BATCH_LIMIT) {
                    continue;
                }
                break;
            }
            // Reserve before awaiting IO. Cancellation must not refund a
            // request which may already have gone out.
            entry.next = now + LAN_SCAN_INTERVAL * (1 << entry.misses);
            entry.misses += 1;
            due.push(ip);
        }
        if !due.is_empty() {
            self.next_batch = Some(now + LAN_SCAN_INTERVAL);
        }
        due
    }
}

#[derive(Default)]
struct LanEntries {
    background: OverlayRefresh,
    gnb_epoch: u64,
    overlay_ips: Vec<Ipv4Addr>,
    peers: HashMap<String, CachedLanEntry>,
}

impl LanEntries {
    fn record(
        &mut self,
        source: DiscoverySource,
        devices: Vec<LanDevice>,
        local_id: Option<&EndpointId>,
        seen: Instant,
        unix_ms: u64,
    ) {
        for mut device in devices {
            let Some(peer_id) = id_from_txt(&device.id_b64) else {
                continue;
            };
            if Some(&peer_id) == local_id {
                continue;
            }
            if source == DiscoverySource::Gnb
                && let IpAddr::V4(ip) = device.addr.ip().to_canonical()
            {
                self.background.pending.remove(&ip);
            }
            let primary = device.addr;
            let addrs = std::mem::take(&mut device.addrs);
            for addr in std::iter::once(primary).chain(addrs.into_iter().filter(|a| *a != primary))
            {
                if addr.port() == SERVICE_PORT_FALLBACK || addr.ip().is_unspecified() {
                    continue;
                }
                let entry =
                    self.peers
                        .entry(device.id_b64.clone())
                        .or_insert_with(|| CachedLanEntry {
                            endpoint_id: peer_id.to_string(),
                            paths: Vec::new(),
                        });
                if source == DiscoverySource::Gnb {
                    // A restart can change the QUIC port without changing the
                    // key or IP. Keep all paths from the winning probe, but
                    // never let an older, slower scan resurrect stale sockets.
                    if entry
                        .paths
                        .iter()
                        .any(|p| p.source == source && p.seen > seen)
                    {
                        continue;
                    }
                    entry.paths.retain(|p| p.source != source || p.seen == seen);
                } else if source == DiscoverySource::Lan {
                    // A verified beacon supersedes old LAN and mDNS ports on
                    // this interface only. Preserve other NICs and GNB proof.
                    let same_ip = |p: &LanObservation| {
                        p.device.addr.ip().to_canonical() == addr.ip().to_canonical()
                    };
                    if entry
                        .paths
                        .iter()
                        .any(|p| p.source == DiscoverySource::Lan && same_ip(p) && p.seen > seen)
                    {
                        continue;
                    }
                    entry.paths.retain(|p| {
                        !same_ip(p)
                            || p.source == DiscoverySource::Gnb
                            || p.seen > seen
                            || (p.source == DiscoverySource::Lan && p.seen == seen)
                    });
                }
                if let Some(index) = entry
                    .paths
                    .iter()
                    .position(|p| p.source == source && p.device.addr == addr)
                {
                    if entry.paths[index].seen > seen {
                        continue;
                    }
                    entry.paths.remove(index);
                }
                let single = LanDevice {
                    addr,
                    addrs: vec![addr],
                    ..device.clone()
                };
                entry.paths.push(LanObservation {
                    source,
                    device: single,
                    seen,
                    unix_ms,
                });
                // Preserve the newest non-empty metadata when sources race.
                entry.paths.sort_by_key(|p| p.seen);
            }
        }
    }

    fn retain_paths(&mut self, keep: impl Fn(&LanObservation) -> bool) {
        self.peers.retain(|_, entry| {
            entry.paths.retain(&keep);
            !entry.paths.is_empty()
        });
    }
}

/// Keep the rendered list shared between scans. Only a live response from the
/// current directory can establish a short-ID binding, never a LAN beacon.
#[derive(Default)]
struct DirectoryCache {
    rows: Arc<[(DeviceSnapshot, String)]>,
    generation: u64,
    confirmed_at: Option<Instant>,
    peers: HashMap<u32, Option<EndpointId>>,
}

impl DirectoryCache {
    fn confirm(&mut self, generation: u64, rows: &[DeviceRow], now: Instant) -> bool {
        if self.generation != generation {
            return false;
        }
        self.peers.clear();
        for row in rows {
            let Some(id) = numeric_device_id(&row.short_id) else {
                continue;
            };
            let key = row
                .public_key
                .trim()
                .parse::<EndpointId>()
                .ok()
                .filter(|_| row.online);
            self.peers
                .entry(id)
                .and_modify(|old| *old = None)
                .or_insert(key);
        }
        self.confirmed_at = Some(now);
        true
    }

    fn peer(&self, id: &str, now: Instant) -> Option<EndpointId> {
        if now.saturating_duration_since(self.confirmed_at?) > HEARTBEAT {
            return None;
        }
        let key = (*self.peers.get(&numeric_device_id(id)?)?)?;
        // A subsequent account refresh can remove the device or change its key.
        let mut rows = self.rows.iter().filter(|(row, _)| row.id == id);
        let (row, public_key) = rows.next()?;
        (rows.next().is_none()
            && row.online
            && !row.is_self
            && public_key.trim().parse::<EndpointId>().ok() == Some(key))
        .then_some(key)
    }
}

fn numeric_device_id(id: &str) -> Option<u32> {
    (id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.parse().ok())
        .flatten()
}

/// Shared in-memory LAN discovery cache and directory-device base table.
///
/// Both the background LAN scanner and directory/account device sync project
/// through this cache so LAN devices remain visible with zero directory server
/// and seamlessly merge with directory/account rows whenever both exist.
pub(crate) struct LanDiscoveryCache {
    entries: Mutex<LanEntries>,
    directory_base: Mutex<DirectoryCache>,
    refresh_notify: Notify,
    lan_observed: Notify,
    gnb_observed: Notify,
    pending_network_change: AtomicBool,
}

impl Default for LanDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl LanDiscoveryCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(LanEntries::default()),
            directory_base: Mutex::default(),
            refresh_notify: Notify::new(),
            lan_observed: Notify::new(),
            gnb_observed: Notify::new(),
            pending_network_change: AtomicBool::new(false),
        }
    }

    pub fn trigger_refresh(&self) {
        self.refresh_notify.notify_one();
    }

    /// Wakes the scanner AND schedules a controlled-side `endpoint.network_change()`
    /// so newly brought-up OpenGNB `10.199.0.x` interfaces enter live `CallMeMaybe`
    /// candidates for zero-disruption relay->GNB multipath promotion.
    pub fn trigger_gnb_network_change(&self) {
        self.pending_network_change.store(true, Ordering::Release);
        self.refresh_notify.notify_one();
    }

    pub fn take_network_change(&self) -> bool {
        self.pending_network_change.swap(false, Ordering::AcqRel)
    }

    pub async fn notified(&self) {
        self.refresh_notify.notified().await;
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, LanEntries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reserve_gnb_refresh(&self, epoch: u64, ips: &[Ipv4Addr], now: Instant) -> Vec<Ipv4Addr> {
        let mut entries = self.entries();
        if entries.gnb_epoch != epoch {
            return Vec::new();
        }
        entries.background.take_if(ips, now, |ip, held| {
            crate::gnb_budget::Outstanding::reserve("refresh", ip, held)
        })
    }

    pub(crate) fn gnb_refresh_paused(&self) -> bool {
        self.entries().background.paused()
    }

    pub(crate) fn gnb_probe_current(&self, state: &AppState, epoch: u64) -> bool {
        let s = state.lock();
        should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running) && self.gnb_epoch() == epoch
    }

    pub fn gnb_epoch(&self) -> u64 {
        self.entries().gnb_epoch
    }

    /// Invalidate atomically with respect to late replies, preserving LAN discoveries.
    pub fn invalidate_gnb(&self) {
        let mut entries = self.entries();
        entries.gnb_epoch = entries.gnb_epoch.wrapping_add(1);
        entries.background = OverlayRefresh::default();
        // mDNS can advertise an old virtual address alongside the physical NIC.
        let previous = std::mem::take(&mut entries.overlay_ips);
        entries.retain_paths(|p| {
            p.source != DiscoverySource::Gnb && !is_overlay_peer(p.device.addr.ip(), &previous)
        });
    }

    pub fn upsert_batch(
        &self,
        devices: Vec<LanDevice>,
        local_id: Option<&EndpointId>,
        now_instant: Instant,
        now_unix_ms: u64,
    ) {
        self.entries().record(
            DiscoverySource::Lan,
            devices,
            local_id,
            now_instant,
            now_unix_ms,
        );
        self.lan_observed.notify_waiters();
    }

    /// Wait only for a signed response from an existing background LAN
    /// scan. Neither mDNS nor a different NIC can interrupt an ongoing dial.
    pub async fn changed_lan_socket(
        &self,
        since: Instant,
        original: &iroh::EndpointAddr,
    ) -> SocketAddr {
        let id = discovery::txt_id(&original.id);
        loop {
            let updated = self.lan_observed.notified();
            if let Some(entry) = self.entries().peers.get(&id)
                && let Some(path) = entry.paths.iter().find(|p| {
                    let socket = p.device.addr;
                    p.source == DiscoverySource::Lan
                        && p.seen >= since
                        && !original.ip_addrs().any(|old| *old == socket)
                        && original.ip_addrs().any(|old| old.ip() == socket.ip())
                })
            {
                return path.device.addr;
            }
            updated.await;
        }
    }

    /// Only call with replies verified by the targeted GNB unicast probe.
    /// Capture the epoch before selecting targets and starting the probe.
    pub fn upsert_gnb_batch(
        &self,
        epoch: u64,
        devices: Vec<LanDevice>,
        local_id: Option<&EndpointId>,
        now_instant: Instant,
        now_unix_ms: u64,
    ) -> bool {
        let mut entries = self.entries();
        if entries.gnb_epoch != epoch {
            return false;
        }
        entries.record(
            DiscoverySource::Gnb,
            devices,
            local_id,
            now_instant,
            now_unix_ms,
        );
        drop(entries);
        self.gnb_observed.notify_waiters();
        true
    }

    /// A background scan may finish after the dialer's one-shot probe.
    /// Only consider signed scans started during this dial in this room.
    pub async fn changed_gnb_socket(
        &self,
        epoch: u64,
        since: Instant,
        ip: Ipv4Addr,
        original: &iroh::EndpointAddr,
    ) -> Option<SocketAddr> {
        let id = discovery::txt_id(&original.id);
        loop {
            // Register before reading to avoid losing a concurrent broadcast.
            let updated = self.gnb_observed.notified();
            {
                let entries = self.entries();
                if entries.gnb_epoch != epoch {
                    return None;
                }
                if let Some(entry) = entries.peers.get(&id)
                    && let Some(path) = entry.paths.iter().find(|p| {
                        let socket = p.device.addr;
                        p.source == DiscoverySource::Gnb
                            && p.seen >= since
                            && socket.ip().to_canonical() == IpAddr::V4(ip)
                            && socket.port() != 0
                            && !original.ip_addrs().any(|old| old.port() == socket.port())
                    })
                {
                    return Some(path.device.addr);
                }
            }
            updated.await;
        }
    }

    pub fn verified_gnb_addrs(&self, id_b64: &str) -> Vec<SocketAddr> {
        self.verified_gnb_addrs_at(id_b64, Instant::now())
    }

    fn verified_gnb_addrs_at(&self, id_b64: &str, now: Instant) -> Vec<SocketAddr> {
        let entries = self.entries();
        let Some(entry) = entries.peers.get(id_b64.trim()) else {
            return Vec::new();
        };
        entry
            .paths
            .iter()
            .filter(|p| {
                p.source == DiscoverySource::Gnb
                    && now.saturating_duration_since(p.seen) <= LAN_DEVICE_TTL
            })
            .map(|p| p.device.addr)
            .collect()
    }

    pub fn evict_stale(&self, now_instant: Instant, ttl: Duration) {
        self.entries()
            .retain_paths(|p| now_instant.saturating_duration_since(p.seen) <= ttl);
    }

    pub fn clear_lan_devices(&self) {
        let mut entries = self.entries();
        entries.gnb_epoch = entries.gnb_epoch.wrapping_add(1);
        entries.background = OverlayRefresh::default();
        entries.overlay_ips.clear();
        entries.peers.clear();
    }

    fn directory(&self) -> std::sync::MutexGuard<'_, DirectoryCache> {
        self.directory_base
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn directory_peer(&self, normalized_short_id: &str) -> Option<EndpointId> {
        self.directory().peer(normalized_short_id, Instant::now())
    }

    pub fn clear_directory_base(&self) {
        let mut directory = self.directory();
        *directory = DirectoryCache {
            generation: directory.generation.wrapping_add(1),
            ..DirectoryCache::default()
        };
    }

    pub fn get_by_id_b64(&self, id_b64: &str) -> Option<LanDevice> {
        self.entries()
            .peers
            .get(id_b64.trim())?
            .merged_at(Instant::now())
            .map(|(device, _)| device)
    }

    pub fn resolve_input(&self, input: &str) -> Option<LanDevice> {
        let now = Instant::now();
        let known: Vec<LanDevice> = self
            .entries()
            .peers
            .values()
            .filter_map(|e| e.merged_at(now).map(|(device, _)| device))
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
        let base = self.directory();
        base.rows.iter().find_map(|(snap, pk)| {
            if !pk.is_empty() && pk.eq_ignore_ascii_case(&peer_pk) {
                let norm = normalize_short_id(&snap.id);
                (!norm.is_empty()).then_some(norm)
            } else {
                None
            }
        })
    }

    fn snapshot_lan_devices(
        &self,
        data_dir: &Path,
        state: &AppState,
        epoch: u64,
    ) -> Vec<LanDeviceSnapshot> {
        // An empty scan needs no account files, but must still remember
        // overlay addresses for an mDNS reply arriving before a room change.
        let overlay_ips = crate::gnb_host::configured_gnb_peer_ips(state);
        {
            let mut guard = self.entries();
            if guard.gnb_epoch != epoch {
                return Vec::new();
            }
            if guard.peers.is_empty() {
                guard.overlay_ips = overlay_ips;
                return Vec::new();
            }
        }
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
        let (allow_gnb, lan_enabled) = {
            let s = state.lock();
            (allows_gnb(&s.network_route_mode), s.lan_discovery)
        };
        // A room change may have invalidated the generation during file I/O.
        let mut guard = self.entries();
        if guard.gnb_epoch != epoch {
            return Vec::new();
        }
        let now = Instant::now();
        guard.retain_paths(|p| {
            if now.saturating_duration_since(p.seen) > LAN_DEVICE_TTL {
                return false;
            }
            let on_overlay = is_overlay_peer(p.device.addr.ip(), &overlay_ips);
            match p.source {
                DiscoverySource::Gnb => allow_gnb && on_overlay,
                _ if !allow_gnb => lan_enabled && !on_overlay,
                _ => true,
            }
        });
        guard.overlay_ips = overlay_ips;
        let mut out: Vec<LanDeviceSnapshot> = guard
            .peers
            .values()
            .filter_map(|entry| {
                let (device, last_seen_unix_ms) = entry.merged_at(now)?;
                // Discovery sorts by IP family, so a 10.x overlay can win over
                // a 172.16/12 physical LAN. Preserve all sockets for dialing,
                // but display a separate physical candidate when available.
                let display_addr = device
                    .addrs
                    .iter()
                    .copied()
                    .find(|a| {
                        !is_overlay_peer(a.ip(), &guard.overlay_ips)
                            && yq_core::transport::is_lan_ip(a.ip())
                    })
                    .unwrap_or(device.addr);
                let name = if device.name.trim().is_empty() {
                    id_from_txt(&device.id_b64)
                        .map(|id| format!("YQdesk-{}", id_hex_prefix(&id)))
                        .unwrap_or_else(|| "YQdesk".to_owned())
                } else {
                    device.name.trim().to_owned()
                };
                let platform = if device.platform.trim().is_empty() {
                    "windows".to_owned()
                } else {
                    device.platform.trim().to_owned()
                };
                let account_bound = valid_acct
                    && peers
                        .peer_endpoint_ids
                        .iter()
                        .any(|pk| pk.eq_ignore_ascii_case(&entry.endpoint_id));
                Some(LanDeviceSnapshot {
                    id: format!("lan:{}", device.id_b64),
                    endpoint_id: entry.endpoint_id.clone(),
                    short_id: device.short_id.trim().to_owned(),
                    name,
                    platform,
                    lan_addr: display_addr.to_string(),
                    ip: display_addr.ip().to_string(),
                    account_bound,
                    last_seen_unix_ms,
                    gnb_ip: String::new(),
                    gnb_direct: false,
                })
            })
            .collect();
        drop(guard);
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
        let epoch = self.gnb_epoch();
        let mut lan_snaps = self.snapshot_lan_devices(data_dir, state, epoch);
        let dir_base = Arc::clone(&self.directory().rows);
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
        let local_lan_ip = yq_core::net_iface::local_lan_ipv4()
            .map(|ip| ip.to_string())
            .unwrap_or_default();
        let local_health = crate::service_ipc::collect_local_health();
        if !merged.is_empty() {
            crate::service_ipc::enrich_devices_tags_and_health(
                Some(data_dir),
                &local_health,
                &mut merged,
            );
        }
        let mut s = state.lock();
        if self.gnb_epoch() != epoch {
            return;
        }
        if !merged.is_empty() {
            apply_wol_bindings_to_devices(&mut merged, &s.wol_targets);
        }
        // Avoid a full snapshot copy and a Flutter rebuild on idle polls.
        if s.local_lan_ip != local_lan_ip {
            s.local_lan_ip = local_lan_ip;
        }
        if s.device_health != local_health {
            s.device_health = local_health;
        }
        if s.lan_devices != lan_snaps {
            s.lan_devices = lan_snaps;
        }
        if s.devices != merged {
            s.devices = merged;
        }
    }
}

fn apply_wol_bindings_to_devices(
    devices: &mut [DeviceSnapshot],
    wol_targets: &[crate::state::WolTargetSnapshot],
) {
    if wol_targets.is_empty() || devices.is_empty() {
        return;
    }
    let bindings: HashMap<_, _> = wol_targets
        .iter()
        .map(|t| (normalize_short_id(&t.id), t))
        .collect();
    for dev in devices {
        if dev.mac.is_empty() {
            let key = normalize_short_id(&dev.id);
            if let Some(target) = bindings.get(&key) {
                dev.mac.clone_from(&target.mac);
                dev.broadcast.clone_from(&target.broadcast);
            }
        }
    }
}

fn extract_socket_ip(addr: &str) -> Option<IpAddr> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<SocketAddr>()
        .ok()
        .map(|s| s.ip())
        .or_else(|| trimmed.parse::<IpAddr>().ok())
}

fn same_device_identity_hint(dev: &DeviceSnapshot, lan: &LanDeviceSnapshot) -> bool {
    let lan_name = lan.name.trim();
    if lan_name.is_empty() {
        return false;
    }
    let name_matches = (!dev.hostname.trim().is_empty()
        && dev.hostname.trim().eq_ignore_ascii_case(lan_name))
        || (!dev.name.trim().is_empty() && dev.name.trim().eq_ignore_ascii_case(lan_name));
    if !name_matches {
        return false;
    }
    let dev_plat = dev.platform.trim();
    let lan_plat = lan.platform.trim();
    dev_plat.is_empty() || lan_plat.is_empty() || dev_plat.eq_ignore_ascii_case(lan_plat)
}

// Older directories retain the platform recorded at first registration.
// Only a matching endpoint ID may refresh a non-empty Mac capability hint.
// The authenticated session always checks actual permissions again.
fn refresh_platform(directory: &str, lan: &str, key_matched: bool) -> bool {
    directory.trim().is_empty()
        || (key_matched
            && matches!(directory, "macos" | "macos-desktop")
            && matches!(lan, "macos" | "macos-desktop"))
}

/// Losslessly merges directory/account devices (carrying optional 64-hex
/// `public_key`) with discovered LAN devices:
/// - Pass 1: when a directory row carries a non-empty `public_key`, ONLY matches
///   `public_key == lan.endpoint_id` (case-insensitive) — NEVER falls back to
///   self-reported `short_id` (prevents LAN beacon spoofing). Only when a
///   directory row has an empty `public_key` may it match by normalized `short_id`.
/// - Pass 2: appends non-matching LAN peers as pure-LAN online devices
///   (`id = lan:<id_b64>`), suppressing duplicate unbound shadow entries on the
///   exact same `(lan_ip, hostname/name, platform)` as an already LAN-verified
///   account-bound device (e.g. a leftover service/GUI secondary key or stale
///   mDNS cache on the same physical PC) without ever mutating the verified
///   card's `public_key` or `lan_target`.
pub(crate) fn merge_directory_and_lan_devices(
    directory_base: &[(DeviceSnapshot, String)],
    lan_devices: &[LanDeviceSnapshot],
    active_target: Option<&str>,
) -> Vec<DeviceSnapshot> {
    // The directory prefix stays in order until both passes finish. Match
    // against its original keys instead of allocating a second copy per row.
    let mut list: Vec<DeviceSnapshot> = directory_base
        .iter()
        .map(|(snap, _)| {
            let mut s = snap.clone();
            s.is_lan = false;
            s.lan_addr.clear();
            s.lan_target.clear();
            // The directory can outlive several local sessions.
            s.controlled = active_target.is_some_and(|t| !t.is_empty() && t == s.id);
            s
        })
        .collect();

    let mut unmatched_lan: Vec<&LanDeviceSnapshot> = Vec::new();
    for lan in lan_devices {
        let lan_sid_norm = std::cell::LazyCell::new(|| normalize_short_id(&lan.short_id));
        let matched = directory_base.iter().position(|(dev, pk)| {
            let pk_trimmed = pk.trim();
            if !pk_trimmed.is_empty() {
                pk_trimmed.eq_ignore_ascii_case(&lan.endpoint_id)
            } else {
                !lan_sid_norm.is_empty() && normalize_short_id(&dev.id) == *lan_sid_norm
            }
        });
        if let Some(index) = matched {
            let dev = &mut list[index];
            let pk = &directory_base[index].1;
            dev.is_lan = true;
            dev.online = true;
            dev.lan_addr = lan.lan_addr.clone();
            dev.lan_target = lan.id.clone();
            if !lan.gnb_ip.is_empty() {
                dev.gnb_ip = lan.gnb_ip.clone();
                dev.gnb_direct = lan.gnb_direct;
            }
            if active_target == Some(lan.id.as_str()) {
                dev.controlled = true;
            }
            if dev.name.trim().is_empty() {
                dev.name = lan.name.clone();
            }
            if refresh_platform(&dev.platform, &lan.platform, !pk.trim().is_empty()) {
                dev.platform = lan.platform.clone();
            }
        } else {
            unmatched_lan.push(lan);
        }
    }

    for lan in unmatched_lan {
        let lan_ip = extract_socket_ip(&lan.lan_addr).or_else(|| extract_socket_ip(&lan.ip));
        let is_shadow_dup = !lan.account_bound
            && lan_ip.is_some_and(|ip| {
                list.iter().any(|dev| {
                    dev.is_lan
                        && dev.account_bound
                        && extract_socket_ip(&dev.lan_addr) == Some(ip)
                        && same_device_identity_hint(dev, lan)
                })
            });
        if is_shadow_dup {
            continue;
        }
        let controlled = active_target == Some(lan.id.as_str());
        list.push(DeviceSnapshot {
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
            gnb_direct: lan.gnb_direct,
        });
    }

    list.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| b.is_self.cmp(&a.is_self))
            .then_with(|| b.is_lan.cmp(&a.is_lan))
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// The response guard must use the original server and registration code,
/// but a heartbeat loop need not retain the user's entire settings file.
struct PresenceSettings {
    server_url: String,
    registration_code: String,
    short_id: Option<String>,
}

impl From<yq_core::settings::SettingsFile> for PresenceSettings {
    fn from(settings: yq_core::settings::SettingsFile) -> Self {
        Self {
            server_url: settings.server_url,
            registration_code: settings.registration_code,
            short_id: settings.short_id,
        }
    }
}

fn open_presence(
    data_dir: &Path,
    secret: SecretKey,
) -> Option<(DirectoryHandle, PresenceSettings)> {
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let handle = DirectoryHandle::from_data_dir(data_dir, &settings, secret)?;
    Some((handle, settings.into()))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_presence_supervisor(
    data_dir: PathBuf,
    secret: SecretKey,
    endpoint: Option<Endpoint>,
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
        let Some((handle, settings)) = open_presence(&data_dir, secret.clone()) else {
            if !*service_delegated.borrow() {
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
        let mut watcher = endpoint.as_ref().map(|ep| ep.watch_addr());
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
                changed = async {
                    match watcher.as_mut() {
                        Some(w) => w.updated().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if changed.is_ok() { 2 } else { 0 }
                }
            };
            if step == 0 {
                return;
            }
            if step == 1 {
                break;
            }

            if *service_delegated.borrow_and_update() || endpoint.is_none() {
                // While YQdeskService is active (or running without a local
                // controlled endpoint), NEVER register/publish GUI's address so
                // the service remains the sole directory & relay owner. Keep
                // the device list & account peer state fresh (read-only).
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
                let (name, code) = {
                    let snap = SettingsStore::open(&data_dir)
                        .and_then(|s| s.load())
                        .unwrap_or_default();
                    let name = if snap.device_alias.trim().is_empty() {
                        local_host_name()
                    } else {
                        snap.device_alias.trim().to_owned()
                    };
                    (name, snap.registration_code)
                };
                match handle
                    .dir
                    .register(&handle.secret, &name, current_platform(), &code)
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
                        tracing::debug!(reason = registration_hint(&err), "目录注册失败，稍后重试");
                        state.update(|s| {
                            s.footer_status = "目录服务器连接失败".to_owned();
                            s.footer_online = false;
                            s.network_status = registration_hint(&err).to_owned();
                            s.network_status_kind = "error".to_owned();
                        });
                    }
                }
            }

            if registered.is_some()
                && let Some(w) = watcher.as_mut()
            {
                let addr = crate::intranet::advertised(&state, w.get());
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
                lan_cache.as_deref(),
            )
            .await;
        }
    }
}

async fn sync_devices_from_server(
    data_dir: &Path,
    settings: &PresenceSettings,
    handle: &DirectoryHandle,
    local_short_id: Option<&str>,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    lan_cache: Option<&LanDiscoveryCache>,
) {
    let url = settings.server_url.trim();
    let begin_request = || lan_cache.map(|cache| cache.directory().generation);
    let accept_response = |generation, rows: &[DeviceRow]| {
        let Some((cache, epoch)) = lan_cache.zip(generation) else {
            return true;
        };
        let s = state.lock();
        if s.server_url.trim().trim_end_matches('/') != url.trim_end_matches('/')
            || s.registration_code != settings.registration_code
        {
            return false;
        }
        drop(s);
        cache.directory().confirm(epoch, rows, Instant::now())
    };
    let active_acct = yq_core::settings::AccountSessionStore::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .filter(|acct| {
            acct.is_logged_in()
                && acct.server_url.trim().trim_end_matches('/') == url.trim_end_matches('/')
        });

    if let Some(acct) = active_acct {
        let generation = begin_request();
        match handle.dir.account_devices(&acct.session_token).await {
            Ok(rows) => {
                if !accept_response(generation, &rows) {
                    return;
                }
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

    let generation = begin_request();
    if let Ok(rows) = handle.dir.devices(&handle.secret).await {
        if !accept_response(generation, &rows) {
            return;
        }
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

/// A delegated agent has no device browser. Only probe overlay peers whose
/// configuration lacks an endpoint key, and never broadcast these probes.
pub(crate) async fn run_agent_overlay_scanner(
    endpoint: Endpoint,
    state: Arc<AppState>,
    cache: Arc<LanDiscoveryCache>,
    mut shutdown: watch::Receiver<bool>,
    mut reload: watch::Receiver<u64>,
) {
    let local_id = endpoint.id();
    loop {
        if *shutdown.borrow_and_update() {
            return;
        }
        let epoch = cache.gnb_epoch();
        let unbound = {
            let s = state.lock();
            s.gnb.running
                && allows_gnb(&s.network_route_mode)
                && (s.gnb.lease_peers.is_empty()
                    || s.gnb.lease_peers.iter().any(|p| p.public_key.is_empty()))
        };
        if unbound {
            let ips = crate::gnb_host::active_gnb_peer_ips(&state)
                .into_iter()
                .filter(Ipv4Addr::is_private)
                .collect::<Vec<_>>();
            let ips = cache.reserve_gnb_refresh(epoch, &ips, Instant::now());
            if !ips.is_empty()
                && !reload.has_changed().unwrap_or(true)
                && !shutdown.has_changed().unwrap_or(true)
                && cache.gnb_epoch() == epoch
                && state.lock().gnb.running
            {
                let started = Instant::now();
                let replies = probe_unicast_addrs_guarded(
                    &ips,
                    BEACON_PORT,
                    LAN_UDP_PROBE_WINDOW,
                    Some(&local_id),
                    || {
                        !reload.has_changed().unwrap_or(true)
                            && !shutdown.has_changed().unwrap_or(true)
                            && cache.gnb_probe_current(&state, epoch)
                    },
                )
                .await;
                if !reload.has_changed().unwrap_or(true) {
                    cache.upsert_gnb_batch(epoch, replies, Some(&local_id), started, unix_ms_now());
                }
            }
        }
        cache.evict_stale(Instant::now(), LAN_DEVICE_TTL);
        tokio::select! {
            _ = shutdown.changed() => return,
            changed = reload.changed() => {
                if changed.is_err() { return; }
                cache.invalidate_gnb();
                endpoint.network_change().await;
            }
            _ = tokio::time::sleep(LAN_SCAN_INTERVAL) => {}
        }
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
                controlled: false,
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
                gnb_direct: false,
            },
            public_key,
        ));
    }

    let base_rows: Arc<[_]> = base_rows.into();
    let generation = lan_cache.map(|cache| (cache, cache.gnb_epoch()));
    if let Some(cache) = lan_cache {
        cache.directory().rows = Arc::clone(&base_rows);
    }
    let mut lan_list = if let (Some((cache, epoch)), Some(dir)) = (generation, data_dir) {
        cache.snapshot_lan_devices(dir, state, epoch)
    } else {
        state.lock().lan_devices.clone()
    };

    let active_target = controlling_short_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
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
    let local_lan_ip = yq_core::net_iface::local_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_default();
    let local_health = crate::service_ipc::collect_local_health();
    if !merged.is_empty() {
        crate::service_ipc::enrich_devices_tags_and_health(data_dir, &local_health, &mut merged);
    }
    {
        let mut s = state.lock();
        if generation.is_some_and(|(cache, epoch)| cache.gnb_epoch() != epoch) {
            return;
        }
        if s.local_lan_ip != local_lan_ip {
            s.local_lan_ip = local_lan_ip;
        }
        if s.device_health != local_health {
            s.device_health = local_health;
        }
        if s.lan_devices != lan_list {
            s.lan_devices = lan_list;
        }
        apply_wol_bindings_to_devices(&mut merged, &s.wol_targets);
        if s.devices != merged {
            s.devices = merged;
        }
        for i in 0..s.recent_devices.len() {
            let rec = &s.recent_devices[i];
            if let Some(&online) = online_map.get(&rec.id)
                && rec.online != online
            {
                s.recent_devices[i].online = online;
            }
        }
        for i in 0..s.wol_targets.len() {
            let target = &s.wol_targets[i];
            let key = normalize_short_id(&target.id);
            if let Some(&online) = online_map.get(&key)
                && target.online != online
            {
                s.wol_targets[i].online = online;
            }
        }
    }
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
    let mut ticker = discovery_interval(ANNOUNCE_POLL);

    loop {
        let delegated = *service_delegated.borrow_and_update();
        let allow_remote = *allow_remote_rx.borrow_and_update();
        // Drop history, presets and macros before any network or timer await.
        let (physical_lan_enabled, saved_id, alias) = SettingsStore::open(&data_dir)
            .and_then(|s| s.load())
            .map(|f| (f.lan_discovery, f.short_id, f.device_alias))
            .unwrap_or_default();
        let gnb_allowed = {
            let g = state.lock();
            should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running)
        };
        let lan_enabled = physical_lan_enabled || gnb_allowed;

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
            publish_discovery_status(&state, msg);
        } else {
            let local_overlay = local_overlay_ip(&state);
            let direct = pick_preferred_addr(
                watcher
                    .get()
                    .ip_addrs()
                    .copied()
                    .filter(|a| yq_core::transport::is_lan_ip(a.ip()))
                    .filter(|a| gnb_allowed || Some(a.ip().to_canonical()) != local_overlay),
            );
            match direct {
                Some(direct) if direct.port() != SERVICE_PORT_FALLBACK => {
                    let short_id = {
                        let current = state.lock();
                        if !current.device_id.trim().is_empty() {
                            current.device_id.trim().to_owned()
                        } else {
                            saved_id.as_deref().unwrap_or_default().trim().to_owned()
                        }
                    };
                    let name = if !alias.trim().is_empty() {
                        alias.trim().to_owned()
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
                        publish_discovery_status(&state, STATUS_LAN_ACTIVE);
                    } else if let Some(err) = beacon_err.or(mdns_err) {
                        publish_discovery_status(
                            &state,
                            &format!("局域网发现开启中，但宣告失败：{err}（稍后重试）"),
                        );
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
                    publish_discovery_status(&state, msg);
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
    endpoint: Option<Endpoint>,
    local_id: EndpointId,
    data_dir: PathBuf,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut watcher = endpoint.as_ref().map(|ep| ep.watch_addr());
    let mut ticker = discovery_interval(LAN_SCAN_INTERVAL);

    loop {
        if *shutdown.borrow_and_update() {
            break;
        }
        let gnb_allowed = {
            let g = state.lock();
            should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running)
        };
        if lan_cache.take_network_change()
            && gnb_allowed
            && let Some(ep) = endpoint.as_ref()
        {
            tracing::debug!(
                "OpenGNB 节点状态变更：触发待机端点 network_change() 刷新虚拟网卡候选地址"
            );
            ep.network_change().await;
        }
        let lan_enabled = state.lock().lan_discovery;
        let gnb_epoch = lan_cache.gnb_epoch();
        let gnb_peer_ips = crate::gnb_host::active_gnb_peer_ips(&state);
        if !lan_enabled && gnb_peer_ips.is_empty() {
            lan_cache.clear_lan_devices();
            {
                let mut s = state.lock();
                if s.lan_scanning {
                    s.lan_scanning = false;
                }
            }
            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
        } else {
            state.update(|s| s.lan_scanning = true);
            let mut local_ips: Vec<IpAddr> = match watcher.as_mut() {
                _ if !lan_enabled => Vec::new(),
                Some(w) => w.get().ip_addrs().map(|a| a.ip()).collect(),
                None => tokio::task::spawn_blocking(|| {
                    yq_core::net_iface::probe_local_network_inventory()
                        .physical_ipv4
                        .into_iter()
                        .map(IpAddr::V4)
                        .collect()
                })
                .await
                .unwrap_or_default(),
            };

            // The physical LAN probe derives directed broadcast destinations
            // from these addresses. GNB has its own signed unicast probe.
            let local_overlay = local_overlay_ip(&state);
            local_ips.retain(|ip| Some(ip.to_canonical()) != local_overlay);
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
            let gnb_started = Instant::now();
            let gnb_fut = async {
                if gnb_peer_ips.is_empty() || !allows_gnb(&state.lock().network_route_mode) {
                    return Vec::new();
                }
                let due = lan_cache.reserve_gnb_refresh(gnb_epoch, &gnb_peer_ips, gnb_started);
                if due.is_empty() || !state.lock().gnb.running || lan_cache.gnb_epoch() != gnb_epoch
                {
                    return Vec::new();
                }
                probe_unicast_addrs_guarded(
                    &due,
                    BEACON_PORT,
                    LAN_UDP_PROBE_WINDOW,
                    Some(&local_id),
                    || {
                        !shutdown.has_changed().unwrap_or(true)
                            && lan_cache.gnb_probe_current(&state, gnb_epoch)
                    },
                )
                .await
            };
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

            let still_lan = state.lock().lan_discovery;
            let still_gnb = !crate::gnb_host::active_gnb_peer_ips(&state).is_empty();
            if still_lan || still_gnb {
                let now_inst = Instant::now();
                let now_ms = unix_ms_now();
                if still_lan && !mdns_list.is_empty() {
                    let mut entries = lan_cache.entries();
                    // A browse begun in the previous room can advertise its old adapter.
                    if entries.gnb_epoch == gnb_epoch {
                        entries.record(
                            DiscoverySource::Mdns,
                            mdns_list,
                            Some(&local_id),
                            now_inst,
                            now_ms,
                        );
                    }
                }
                if still_lan && !udp_list.is_empty() {
                    lan_cache.upsert_batch(udp_list, Some(&local_id), now_inst, now_ms);
                }
                if still_gnb && !gnb_list.is_empty() {
                    lan_cache.upsert_gnb_batch(
                        gnb_epoch,
                        gnb_list,
                        Some(&local_id),
                        gnb_started,
                        now_ms,
                    );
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

    #[test]
    fn registration_diagnosis_never_displays_raw_errors() {
        for (err, expected) in [
            (DirectoryError::Http("dns".into()), "DNS"),
            (DirectoryError::Http("timeout".into()), "超时"),
            (DirectoryError::Http("tls".into()), "证书"),
            (DirectoryError::Status(503), "暂时不可用"),
            (DirectoryError::Status(429), "自动重试"),
            (
                DirectoryError::Http("http://secret.example/?token=private".into()),
                "原因待确认",
            ),
        ] {
            let hint = registration_hint(&err);
            assert!(hint.contains(expected) && !hint.contains("secret"));
        }
    }

    #[tokio::test]
    async fn gnb_reservations_cannot_send_after_shutdown_policy_change_or_reload() {
        use std::net::UdpSocket;
        let sink = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = sink.local_addr().unwrap().port();
        let state = AppState::default();
        let cache = LanDiscoveryCache::new();
        state.update(|s| {
            s.network_route_mode = "auto".into();
            s.gnb.running = true;
        });
        let epoch = cache.gnb_epoch();
        let send = || {
            probe_unicast_addrs_guarded(
                &[Ipv4Addr::LOCALHOST],
                port,
                Duration::from_millis(5),
                None,
                || cache.gnb_probe_current(&state, epoch),
            )
        };
        let mut buf = [0; 1024];
        sink.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        send().await;
        assert!(sink.recv_from(&mut buf).unwrap().1.ip().is_loopback());
        sink.set_nonblocking(true).unwrap();

        let reserved = send();
        state.update(|s| s.gnb.running = false);
        reserved.await;
        state.update(|s| {
            s.gnb.running = true;
            s.network_route_mode = "standard".into();
        });
        send().await;
        state.update(|s| s.network_route_mode = "auto".into());
        assert!(cache.gnb_probe_current(&state, epoch));
        cache.invalidate_gnb();
        send().await;
        assert_eq!(
            sink.recv_from(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // Exercise both processes with the real reservation and UDP send paths.
    // Only synthetic scheduling identities are private. No packets leave loopback.
    #[cfg(windows)]
    #[tokio::test]
    async fn gnb_client_and_agent_share_one_loopback_batch() {
        use crate::gnb_budget::Outstanding;
        use std::net::UdpSocket;
        const CHILD: &str = "YQ_TEST_GNB_LOOPBACK";
        let ips: Vec<_> = (1..=32).map(|v| Ipv4Addr::new(10, 199, 0, v)).collect();
        let reserve = |scope: &str, ids: &[Ipv4Addr]| {
            let mut policy = OverlayRefresh::default();
            let due = policy.take_if(ids, Instant::now(), |ip, slot| {
                Outstanding::reserve(scope, ip, slot)
            });
            (policy, due.len())
        };
        async fn send(count: usize, port: u16) {
            for _ in 0..count {
                let replies = discovery::probe_unicast_addrs_filtered(
                    &[Ipv4Addr::LOCALHOST],
                    port,
                    Duration::from_millis(5),
                    None,
                )
                .await;
                assert!(replies.is_empty());
            }
        }
        if let Ok(value) = std::env::var(CHILD) {
            let (scope, port) = value.split_once(':').unwrap();
            let (_agent, count) = reserve(scope, &ips);
            assert_eq!(count, 5);
            send(count, port.parse().unwrap()).await;
            assert_eq!(reserve(scope, &ips[8..]).1, 0);
            return;
        }
        let scope = format!("loopback.{}", std::process::id());
        let sink = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = sink.local_addr().unwrap().port();
        let (_gui, count) = reserve(&scope, &ips[..3]);
        assert_eq!(count, 3);
        send(count, port).await;
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "presence_host::tests::gnb_client_and_agent_share_one_loopback_batch",
            ])
            .env(CHILD, format!("{scope}:{port}"))
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        sink.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut buffer = [0; 2048];
        for _ in 0..8 {
            let (n, from) = sink.recv_from(&mut buffer).unwrap();
            assert!(from.ip().is_loopback());
            let packet: serde_json::Value = serde_json::from_slice(&buffer[..n]).unwrap();
            assert_eq!(packet["kind"], "probe");
        }
        sink.set_nonblocking(true).unwrap();
        assert_eq!(
            sink.recv_from(&mut buffer).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn offline_overlay_refresh_backs_off_stops_and_keeps_the_foreground_path() {
        let mut policy = OverlayRefresh::default();
        let ip = Ipv4Addr::new(10, 199, 0, 8);
        let start = Instant::now();
        for secs in [0, 8, 24, 56, 120] {
            let now = start + Duration::from_secs(secs);
            if secs != 0 {
                assert!(
                    policy
                        .take(&[ip], now - Duration::from_millis(1))
                        .is_empty()
                );
            }
            assert_eq!(policy.take(&[ip], now), [ip]);
            assert!(policy.take(&[ip], now).is_empty());
        }
        assert!(policy.paused());
        assert!(
            policy
                .take(&[ip], start + Duration::from_secs(3600))
                .is_empty()
        );
        let cache = LanDiscoveryCache::new();
        cache.entries().background = policy;
        let epoch = cache.gnb_epoch();
        let addr = SocketAddr::from((ip, 49002));
        let id = SecretKey::generate().public();
        let peer = LanDevice {
            id_b64: discovery::txt_id(&id),
            addr,
            addrs: vec![addr],
            name: String::new(),
            platform: String::new(),
            short_id: "123456789".to_owned(),
        };
        assert!(cache.upsert_gnb_batch(epoch, vec![peer], None, start, 0));
        assert!(!cache.gnb_refresh_paused());
        assert_eq!(
            cache.verified_gnb_addrs_at(&discovery::txt_id(&id), start),
            [addr]
        );
        cache.invalidate_gnb();
        assert!(
            cache
                .reserve_gnb_refresh(epoch, &[ip], start + LAN_SCAN_INTERVAL)
                .is_empty()
        );
        assert!(
            cache
                .reserve_gnb_refresh(cache.gnb_epoch(), &[], start)
                .is_empty()
        );
    }

    #[test]
    fn repeated_refresh_notifications_cannot_exhaust_the_host_in_one_burst() {
        let mut policy = OverlayRefresh::default();
        let ips: Vec<_> = (1..=100).map(|n| Ipv4Addr::new(10, 199, 0, n)).collect();
        let start = Instant::now();
        let mut total = 0;
        for i in 0..2000 {
            let now = start + Duration::from_secs(i);
            let batch = policy.take(&ips, now);
            assert!(batch.len() <= 8);
            assert!(policy.take(&ips, now).is_empty());
            total += batch.len();
        }
        assert!(policy.paused());
        assert_eq!(total, 64);
    }

    #[test]
    fn directory_refresh_preserves_bindings_and_updates_online_status() {
        let state = Arc::new(AppState::default());
        let target = Arc::new(Mutex::new(None));
        state.update(|s| {
            s.wol_targets.push(crate::state::WolTargetSnapshot {
                id: "123456789".into(),
                name: "desktop".into(),
                mac: "00:11:22:33:44:55".into(),
                broadcast: "192.168.1.255".into(),
                online: false,
            })
        });
        for online in [true, true, false] {
            let row = DeviceRow {
                short_id: "123456789".into(),
                online,
                ..DeviceRow::default()
            };
            apply_directory_devices(&state, &target, None, vec![row]);
            let s = state.lock();
            assert_eq!(s.devices[0].mac, s.wol_targets[0].mac);
            assert_eq!(s.devices[0].broadcast, s.wol_targets[0].broadcast);
            assert_eq!(s.wol_targets[0].online, online);
        }
    }

    #[test]
    fn lan_refresh_after_disconnect_drops_control_without_a_directory_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        let cache = LanDiscoveryCache::new();
        let target = Arc::new(Mutex::new(Some("123456789".to_owned())));
        apply_directory_devices_with_lan(
            &state,
            &target,
            None,
            vec![DeviceRow {
                short_id: "123456789".into(),
                online: true,
                ..Default::default()
            }],
            Some(&cache),
            Some(dir.path()),
        );
        assert!(state.lock().devices[0].controlled);
        assert!(!cache.directory().rows[0].0.controlled);

        *target.lock().unwrap() = None;
        cache.sync_to_state(dir.path(), &state, &target);
        let snapshot = state.lock();
        assert!(snapshot.devices[0].online);
        assert!(!snapshot.devices[0].controlled);
    }

    #[test]
    fn unchanged_announcements_keep_the_published_snapshot() {
        let state = AppState::default();
        publish_discovery_status(&state, STATUS_LAN_ACTIVE);
        let revision = state.revision();
        let before = state.shared_snapshot();
        publish_discovery_status(&state, STATUS_LAN_ACTIVE);
        assert_eq!(revision, state.revision());
        assert!(Arc::ptr_eq(&before, &state.shared_snapshot()));
        publish_discovery_status(&state, "局域网发现已关闭");
        assert_eq!(state.revision(), revision + 1);
        assert_eq!(before.discovery_status, STATUS_LAN_ACTIVE);
        assert_eq!(state.lock().discovery_status, "局域网发现已关闭");
    }

    #[test]
    fn empty_scan_remembers_overlay_for_a_late_mdns_reply_without_reading_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("not-created");
        let state = AppState::default();
        let cache = LanDiscoveryCache::new();
        let overlay = discovered_at("10.88.1.3:65001".parse().unwrap());
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: overlay.addr.ip().to_string(),
                ..Default::default()
            });
        });
        assert!(
            cache
                .snapshot_lan_devices(&data, &state, cache.gnb_epoch())
                .is_empty()
        );
        assert!(!data.exists());
        cache.entries().record(
            DiscoverySource::Mdns,
            vec![overlay.clone()],
            None,
            Instant::now(),
            0,
        );
        assert!(cache.get_by_id_b64(&overlay.id_b64).is_some());
        cache.invalidate_gnb();
        assert!(cache.get_by_id_b64(&overlay.id_b64).is_none());
    }

    #[test]
    fn presence_keeps_only_the_original_directory_identity() {
        let mut settings = yq_core::settings::SettingsFile {
            server_url: "https://directory.test/".into(),
            registration_code: "original".into(),
            short_id: Some("123456789".into()),
            ..Default::default()
        };
        settings.set_device_tags("111222333", ["personal"]);
        let url = settings.server_url.as_ptr();
        let code = settings.registration_code.as_ptr();
        let PresenceSettings {
            server_url,
            registration_code,
            short_id,
        } = settings.into();
        assert_eq!(server_url, "https://directory.test/");
        assert_eq!(registration_code, "original");
        assert_eq!(short_id.as_deref(), Some("123456789"));
        assert_eq!(server_url.as_ptr(), url);
        assert_eq!(registration_code.as_ptr(), code);
    }

    #[test]
    fn refresh_mac_capability_requires_matching_endpoint_not_short_id() {
        assert!(refresh_platform("macos", "macos-desktop", true));
        assert!(refresh_platform("macos-desktop", "macos", true));
        assert!(!refresh_platform("macos", "macos-desktop", false));
        assert!(!refresh_platform("windows", "macos-desktop", true));
        assert!(!refresh_platform("macos-desktop", "", true));
    }
    use yq_core::settings::{AccountPeersFile, AccountPeersStore};

    #[test]
    fn only_a_fresh_unique_live_directory_key_can_skip_lookup() {
        let cache = LanDiscoveryCache::new();
        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(None));
        let peer = SecretKey::from([38; 32]).public();
        let id = "012345678";
        let row = DeviceRow {
            short_id: id.into(),
            public_key: peer.to_string(),
            online: true,
            ..DeviceRow::default()
        };
        let now = Instant::now();
        let rows = vec![row.clone()];
        let generation = cache.directory().generation;
        apply_directory_devices_with_lan(
            &state,
            &controlling,
            None,
            rows.clone(),
            Some(&cache),
            None,
        );
        assert_eq!(cache.directory_peer(id), None);
        assert!(cache.directory().confirm(generation, &rows, now));
        assert_eq!(cache.directory_peer(id), Some(peer));
        assert!(
            cache
                .directory()
                .peer(id, now + HEARTBEAT + Duration::from_millis(1))
                .is_none()
        );
        for invalid in [
            vec![row.clone(), row.clone()],
            vec![DeviceRow {
                public_key: String::new(),
                ..row.clone()
            }],
            vec![DeviceRow {
                online: false,
                ..row.clone()
            }],
            vec![DeviceRow {
                public_key: SecretKey::from([39; 32]).public().to_string(),
                ..row.clone()
            }],
        ] {
            assert!(cache.directory().confirm(generation, &invalid, now));
            assert!(cache.directory_peer(id).is_none());
        }
        cache.clear_directory_base();
        assert!(!cache.directory().confirm(generation, &rows, now));
        assert!(cache.directory_peer(id).is_none());
    }

    fn discovered_at(addr: SocketAddr) -> LanDevice {
        LanDevice {
            id_b64: discovery::txt_id(&SecretKey::from([79; 32]).public()),
            addr,
            addrs: vec![addr],
            name: "Peer".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        }
    }

    #[test]
    fn signed_lan_restart_retires_old_ports_only_on_the_same_peer_and_ip() {
        let cache = LanDiscoveryCache::new();
        let old = discovered_at("192.168.31.63:49001".parse().unwrap());
        let restarted = discovered_at("192.168.31.63:49002".parse().unwrap());
        let other = discovered_at("192.168.32.63:49003".parse().unwrap());
        let overlay = discovered_at("10.199.0.1:49001".parse().unwrap());
        let id = &old.id_b64;
        let t = Instant::now();
        let newer = t + Duration::from_millis(1);
        cache.upsert_batch(vec![old.clone(), other.clone()], None, t, 0);
        cache
            .entries()
            .record(DiscoverySource::Mdns, vec![old.clone()], None, newer, 1);
        assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), vec![overlay.clone()], None, t, 0));
        cache.upsert_batch(vec![restarted.clone()], None, newer, 1);
        cache.upsert_batch(vec![old.clone()], None, t, 0);
        let live = cache.get_by_id_b64(id).unwrap();
        assert!(!live.addrs.contains(&old.addr));
        assert!(live.addrs.contains(&restarted.addr));
        assert!(live.addrs.contains(&other.addr));
        assert_eq!(cache.verified_gnb_addrs(id), [overlay.addr]);
    }

    #[test]
    fn newer_gnb_batch_replaces_old_ports_and_ips_despite_late_replies() {
        let cache = LanDiscoveryCache::new();
        let old = discovered_at("10.88.1.3:65001".parse().unwrap());
        let restarted = discovered_at("10.88.1.3:65002".parse().unwrap());
        let moved = discovered_at("10.88.1.5:65003".parse().unwrap());
        let lan = discovered_at("192.168.23.42:65002".parse().unwrap());
        let id = &old.id_b64;
        let epoch = cache.gnb_epoch();
        let t = Instant::now();
        let observe = |devices, ms| {
            assert!(cache.upsert_gnb_batch(
                epoch,
                devices,
                None,
                t + Duration::from_millis(ms),
                ms
            ));
        };
        cache.upsert_batch(vec![lan.clone()], None, t, 0);
        observe(vec![old.clone()], 1);
        observe(vec![restarted.clone()], 3);
        observe(vec![old.clone()], 2);
        assert_eq!(cache.verified_gnb_addrs(id), vec![restarted.addr]);
        observe(vec![restarted.clone(), moved.clone()], 4);
        assert_eq!(
            cache.verified_gnb_addrs(id),
            vec![restarted.addr, moved.addr]
        );
        observe(vec![moved.clone()], 5);
        observe(vec![], 6);
        assert_eq!(cache.verified_gnb_addrs(id), vec![moved.addr]);
        assert!(cache.resolve_input("10.88.1.3").is_none());
        assert!(cache.get_by_id_b64(id).unwrap().addrs.contains(&lan.addr));
    }

    #[test]
    fn physical_refresh_cannot_extend_an_old_gnb_socket() {
        let cache = LanDiscoveryCache::new();
        let overlay = discovered_at("10.88.1.3:65001".parse().unwrap());
        let lan = discovered_at("192.168.23.42:65002".parse().unwrap());
        let id = &overlay.id_b64;
        let t0 = Instant::now();
        assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), vec![overlay.clone()], None, t0, 0));
        for seconds in [8, 16, 24] {
            cache.upsert_batch(
                vec![lan.clone()],
                None,
                t0 + Duration::from_secs(seconds),
                seconds * 1_000,
            );
        }
        assert_eq!(
            cache.verified_gnb_addrs_at(id, t0 + LAN_DEVICE_TTL),
            vec![overlay.addr]
        );
        let expired = t0 + LAN_DEVICE_TTL + Duration::from_millis(1);
        // Readers must enforce the TTL even before the next scan evicts stale records.
        assert!(cache.verified_gnb_addrs_at(id, expired).is_empty());
        assert_eq!(cache.entries().peers[id].merged_at(expired).unwrap().0, lan);
        cache.evict_stale(expired, LAN_DEVICE_TTL);
        assert_eq!(cache.get_by_id_b64(id).unwrap(), lan);
        assert!(cache.resolve_input("10.88.1.3").is_none());
    }

    #[test]
    fn mdns_and_lan_candidates_are_never_gnb_proof_even_for_the_same_socket() {
        let cache = LanDiscoveryCache::new();
        let overlay = discovered_at("10.88.1.3:65001".parse().unwrap());
        let id = &overlay.id_b64;
        let now = Instant::now();
        cache
            .entries()
            .record(DiscoverySource::Mdns, vec![overlay.clone()], None, now, 0);
        assert!(cache.verified_gnb_addrs(id).is_empty());
        assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), vec![overlay.clone()], None, now, 0));
        let later = now + LAN_DEVICE_TTL;
        cache.upsert_batch(vec![overlay.clone()], None, later, 25_000);
        cache.entries().record(
            DiscoverySource::Mdns,
            vec![overlay.clone()],
            None,
            later,
            25_000,
        );
        assert_eq!(cache.verified_gnb_addrs_at(id, later), vec![overlay.addr]);
        let expired = later + Duration::from_millis(1);
        cache.evict_stale(expired, LAN_DEVICE_TTL);
        assert!(cache.verified_gnb_addrs_at(id, expired).is_empty());
        assert_eq!(cache.get_by_id_b64(id).unwrap(), overlay);
    }

    #[test]
    fn mixed_discovery_keeps_physical_lan_visible_separately_from_gnb() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let cache = LanDiscoveryCache::new();
        let overlay = discovered_at("10.199.0.2:65001".parse().unwrap());
        let lan = discovered_at("172.20.0.15:65002".parse().unwrap());
        state.update(|s| {
            s.lan_discovery = true;
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: overlay.addr.ip().to_string(),
                ..Default::default()
            });
        });
        let now = Instant::now();
        let epoch = cache.gnb_epoch();
        assert!(cache.upsert_gnb_batch(epoch, vec![overlay.clone()], None, now, 0));
        cache.upsert_batch(vec![lan.clone()], None, now, 1);
        let mut snapshots = cache.snapshot_lan_devices(dir.path(), &state, epoch);
        crate::gnb_host::enrich_gnb_ips_on_snapshots(&state, &cache, &[], &mut snapshots, &mut []);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].lan_addr, lan.addr.to_string());
        assert_eq!(snapshots[0].ip, "172.20.0.15");
        assert_eq!(snapshots[0].gnb_ip, "10.199.0.2");
        assert_eq!(cache.get_by_id_b64(&lan.id_b64).unwrap().addrs.len(), 2);
        cache.invalidate_gnb();
        assert_eq!(cache.get_by_id_b64(&lan.id_b64).unwrap(), lan);
    }

    #[test]
    fn switching_rooms_rejects_late_gnb_replies_but_preserves_physical_lan() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let cache = LanDiscoveryCache::new();
        let overlay = discovered_at("10.88.1.3:65001".parse().unwrap());
        let lan = discovered_at("192.168.23.42:65002".parse().unwrap());
        state.update(|s| {
            s.lan_discovery = true;
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: overlay.addr.ip().to_string(),
                ..Default::default()
            });
        });
        let now = Instant::now();
        let first = cache.gnb_epoch();
        cache.upsert_batch(vec![lan.clone()], None, now, 0);
        cache
            .entries()
            .record(DiscoverySource::Mdns, vec![overlay.clone()], None, now, 0);
        assert!(cache.upsert_gnb_batch(first, vec![overlay.clone()], None, now, 0));
        assert_eq!(
            cache.snapshot_lan_devices(dir.path(), &state, first).len(),
            1
        );
        cache.invalidate_gnb();
        assert!(
            cache
                .snapshot_lan_devices(dir.path(), &state, first)
                .is_empty()
        );
        assert!(!cache.upsert_gnb_batch(first, vec![overlay.clone()], None, now, 0));
        assert!(cache.verified_gnb_addrs(&overlay.id_b64).is_empty());
        assert_eq!(cache.get_by_id_b64(&lan.id_b64).unwrap(), lan);
        assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), vec![overlay.clone()], None, now, 0));
        assert_eq!(
            cache.verified_gnb_addrs(&overlay.id_b64),
            vec![overlay.addr]
        );
    }

    #[test]
    fn standard_mode_excludes_custom_overlay_but_keeps_unrelated_10_199_lan() {
        let dir = tempfile::tempdir().unwrap();
        let cache = LanDiscoveryCache::new();
        let state = AppState::default();
        let mut dev = discovered_at("10.88.1.3:65001".parse().unwrap());
        let physical = "10.199.23.42:65002".parse().unwrap();
        dev.addrs.push(physical);
        state.update(|s| {
            s.network_route_mode = "standard".into();
            s.lan_discovery = true;
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: dev.addr.ip().to_string(),
                ..Default::default()
            });
        });
        cache.upsert_batch(vec![dev.clone()], None, Instant::now(), 0);
        let snapshots = cache.snapshot_lan_devices(dir.path(), &state, cache.gnb_epoch());
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].lan_addr, physical.to_string());
        assert_eq!(
            cache.get_by_id_b64(&dev.id_b64).unwrap().addrs,
            vec![physical]
        );
    }

    #[test]
    fn standard_mode_stops_gnb_scanning_and_removes_previous_overlay_targets() {
        let dir = tempfile::tempdir().unwrap();
        let cache = LanDiscoveryCache::new();
        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(None));
        let peer = SecretKey::from([78; 32]).public();
        let overlay: SocketAddr = "10.199.23.42:65001".parse().unwrap();
        let physical: SocketAddr = "192.168.23.42:65002".parse().unwrap();
        let mut dev = LanDevice {
            id_b64: discovery::txt_id(&peer),
            addr: overlay,
            addrs: vec![overlay],
            name: "Peer".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        };
        state.update(|s| {
            s.lan_discovery = false;
            s.network_route_mode = "auto".into();
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: overlay.ip().to_string(),
                ..Default::default()
            });
        });
        cache.upsert_batch(vec![dev.clone()], None, Instant::now(), 1000);
        cache.sync_to_state(dir.path(), &state, &controlling);
        assert!(!crate::gnb_host::active_gnb_peer_ips(&state).is_empty());
        assert_eq!(state.lock().lan_devices.len(), 1);

        state.update(|s| s.network_route_mode = "standard".into());
        cache.sync_to_state(dir.path(), &state, &controlling);
        assert!(crate::gnb_host::active_gnb_peer_ips(&state).is_empty());
        assert!(state.lock().lan_devices.is_empty());
        assert!(state.lock().devices.is_empty());
        assert!(cache.get_by_id_b64(&dev.id_b64).is_none());

        // A late multi-interface discovery must retain only the physical socket.
        state.update(|s| s.lan_discovery = true);
        dev.addrs.push(physical);
        cache.upsert_batch(vec![dev.clone()], None, Instant::now(), 2000);
        cache.sync_to_state(dir.path(), &state, &controlling);
        let filtered = cache.get_by_id_b64(&dev.id_b64).unwrap();
        assert_eq!(filtered.addr, physical);
        assert_eq!(filtered.addrs, vec![physical]);
        assert_eq!(state.lock().lan_devices[0].lan_addr, physical.to_string());
    }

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
                gnb_direct: false,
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
            gnb_direct: false,
        }];

        let merged = merge_directory_and_lan_devices(&dir_rows, &spoofed_lan, None);
        assert_eq!(merged.len(), 2, "spoofer must NOT merge into victim row");
        let victim = merged.iter().find(|d| d.id == "222222222").unwrap();
        assert!(!victim.is_lan);
        assert!(!victim.online);
        assert!(victim.lan_target.is_empty());
        assert!(merged.iter().any(|d| d.id == attacker_lan_id && d.is_lan));

        // Legacy rows without an endpoint key still match formatted short IDs.
        let mut legacy = dir_rows;
        legacy[0].1.clear();
        legacy[0].0.id = "222 222 222".into();
        let merged = merge_directory_and_lan_devices(&legacy, &spoofed_lan, None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].lan_target, attacker_lan_id);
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
                expires_unix_ms: u64::MAX / 2,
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
            &settings.into(),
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

    #[test]
    fn merge_suppresses_unbound_lan_shadow_on_same_ip_host_and_keeps_distinct_hosts() {
        let bound_pk = SecretKey::from([11u8; 32]).public();
        let shadow_pk = SecretKey::from([12u8; 32]).public();
        let other_pk = SecretKey::from([13u8; 32]).public();

        let dir_base = vec![(
            DeviceSnapshot {
                id: "730534867".into(),
                name: "YQ-AMD".into(),
                alias: String::new(),
                hostname: "YQ-AMD".into(),
                platform: "windows".into(),
                online: true,
                controlled: false,
                is_self: false,
                account_bound: true,
                last_seen_unix_ms: 10_000,
                mac: String::new(),
                broadcast: String::new(),
                is_lan: false,
                lan_addr: String::new(),
                lan_target: String::new(),
                tags: Vec::new(),
                health_summary: String::new(),
                gnb_ip: String::new(),
                gnb_direct: false,
            },
            bound_pk.to_string(),
        )];

        // Deliberately place the unbound shadow BEFORE the verified bound LAN entry
        // to verify order-independent two-pass deduplication!
        let lan_devices = vec![
            LanDeviceSnapshot {
                id: format!("lan:{}", discovery::txt_id(&shadow_pk)),
                endpoint_id: shadow_pk.to_string(),
                short_id: String::new(),
                name: "YQ-AMD".into(),
                platform: "windows".into(),
                lan_addr: "192.168.31.92:61001".into(),
                ip: "192.168.31.92".into(),
                account_bound: false,
                last_seen_unix_ms: 10_000,
                gnb_ip: String::new(),
                gnb_direct: false,
            },
            LanDeviceSnapshot {
                id: format!("lan:{}", discovery::txt_id(&bound_pk)),
                endpoint_id: bound_pk.to_string(),
                short_id: "730534867".into(),
                name: "YQ-AMD".into(),
                platform: "windows".into(),
                lan_addr: "192.168.31.92:54321".into(),
                ip: "192.168.31.92".into(),
                account_bound: true,
                last_seen_unix_ms: 10_000,
                gnb_ip: String::new(),
                gnb_direct: false,
            },
            // Another distinct PC on a different IP must remain visible.
            LanDeviceSnapshot {
                id: format!("lan:{}", discovery::txt_id(&other_pk)),
                endpoint_id: other_pk.to_string(),
                short_id: String::new(),
                name: "GUEST-PC".into(),
                platform: "windows".into(),
                lan_addr: "192.168.31.99:55555".into(),
                ip: "192.168.31.99".into(),
                account_bound: false,
                last_seen_unix_ms: 10_000,
                gnb_ip: String::new(),
                gnb_direct: false,
            },
        ];

        let merged = merge_directory_and_lan_devices(&dir_base, &lan_devices, None);
        assert_eq!(
            merged.len(),
            2,
            "shadow duplicate on 192.168.31.92 must be suppressed"
        );
        let amd = merged.iter().find(|d| d.id == "730534867").unwrap();
        assert!(amd.is_lan && amd.account_bound);
        assert_eq!(
            amd.lan_target,
            format!("lan:{}", discovery::txt_id(&bound_pk))
        );
        assert_eq!(amd.lan_addr, "192.168.31.92:54321");
        assert!(merged.iter().any(|d| d.name == "GUEST-PC"));
    }
}
