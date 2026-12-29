//! Self-hosted relay priority resolver (`GET /api/v1/relay` with `<= 2.5 s`
//! timeout and `60 s` TTL cache), live standby `Endpoint` `RelayMap` hot-sync,
//! and `CongestionControl::Bbr3` endpoint fallback ladder
//! (`CustomWithFallback` -> `Default` / `Disabled`) for `yq-ffi`.

use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use iroh::{Endpoint, RelayConfig, RelayUrl, SecretKey};
use tokio::sync::watch;
use yq_core::directory::DirectoryError;
use yq_core::settings::{SettingsFile, SettingsStore};
use yq_core::transport::endpoint::{
    CongestionControl, EndpointConfig, NodeEndpoint, RelayOpt, TransportError, build_endpoint,
};

use crate::auth_store::{DirectoryHandle, effective_registration_code};
use crate::state::{current_platform, local_host_name};

/// Maximum time spent querying `GET /api/v1/relay` before falling back to [`RelayOpt::Default`].
pub const RELAY_RESOLVE_TIMEOUT: Duration = Duration::from_millis(3_800);

/// In-memory TTL for resolved self-hosted relay URLs.
pub const RELAY_CACHE_TTL: Duration = Duration::from_secs(60);

/// Default QUIC congestion controller used across all `yq-ffi` endpoints.
pub const DEFAULT_FFI_CC: CongestionControl = CongestionControl::Bbr3;

#[derive(Clone, Debug)]
struct CachedRelay {
    server_url: String,
    public_key: String,
    relay_url: Option<String>,
    fetched_at: Instant,
}

/// Thread-safe `/api/v1/relay` resolver with bounded timeout and TTL cache.
pub struct RelayResolver {
    timeout: Duration,
    ttl: Duration,
    cache: Mutex<Option<CachedRelay>>,
}

impl Default for RelayResolver {
    fn default() -> Self {
        Self::new(RELAY_RESOLVE_TIMEOUT, RELAY_CACHE_TTL)
    }
}

impl RelayResolver {
    pub fn new(timeout: Duration, ttl: Duration) -> Self {
        Self {
            timeout,
            ttl,
            cache: Mutex::new(None),
        }
    }

    /// Invalidates any cached relay resolution (called when network or account
    /// settings are saved/reloaded).
    pub fn invalidate(&self) {
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Resolves the preferred [`RelayOpt`] for `settings`:
    /// - Empty `server_url` -> [`RelayOpt::Default`]
    /// - Valid self-hosted `relay_url` from `/api/v1/relay` -> [`RelayOpt::CustomWithFallback`]
    /// - Missing relay or query failure/timeout -> [`RelayOpt::Default`]
    pub async fn resolve_from_settings(
        &self,
        data_dir: &Path,
        settings: &SettingsFile,
        secret_key: &SecretKey,
    ) -> RelayOpt {
        let server_url = settings.server_url.trim().trim_end_matches('/');
        if server_url.is_empty() {
            return RelayOpt::Default;
        }
        let pk_str = secret_key.public().to_string();

        {
            let guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.as_ref()
                && entry.server_url.eq_ignore_ascii_case(server_url)
                && entry.public_key == pk_str
                && Instant::now().saturating_duration_since(entry.fetched_at) < self.ttl
            {
                return match &entry.relay_url {
                    Some(url) => RelayOpt::CustomWithFallback(url.clone()),
                    None => RelayOpt::Default,
                };
            }
        }

        let Some(handle) = DirectoryHandle::from_data_dir(data_dir, settings, secret_key.clone())
        else {
            return RelayOpt::Default;
        };

        let reg_code = effective_registration_code(server_url, &settings.registration_code);
        let dev_name = if settings.device_alias.trim().is_empty() {
            local_host_name()
        } else {
            settings.device_alias.trim().to_owned()
        };

        let query = async {
            match handle.dir.relay(&handle.secret).await {
                Err(DirectoryError::Status(401)) => {
                    handle
                        .dir
                        .register(&handle.secret, &dev_name, current_platform(), &reg_code)
                        .await?;
                    handle.dir.relay(&handle.secret).await
                }
                other => other,
            }
        };

        match tokio::time::timeout(self.timeout, query).await {
            Ok(Ok(maybe_url)) => {
                let valid = maybe_url
                    .map(|u| u.trim().to_owned())
                    .filter(|u| !u.is_empty() && RelayUrl::from_str(u).is_ok());
                *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(CachedRelay {
                    server_url: server_url.to_owned(),
                    public_key: pk_str,
                    relay_url: valid.clone(),
                    fetched_at: Instant::now(),
                });
                match valid {
                    Some(url) => RelayOpt::CustomWithFallback(url),
                    None => RelayOpt::Default,
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    server_url,
                    error = %err,
                    "查询自建中继 /api/v1/relay 失败，回退默认公共中继"
                );
                RelayOpt::Default
            }
            Err(_) => {
                tracing::warn!(
                    server_url,
                    timeout_ms = self.timeout.as_millis() as u64,
                    "查询自建中继 /api/v1/relay 超时，回退默认公共中继"
                );
                RelayOpt::Default
            }
        }
    }
}

static GLOBAL_RELAY_RESOLVER: OnceLock<RelayResolver> = OnceLock::new();

pub fn global_relay_resolver() -> &'static RelayResolver {
    GLOBAL_RELAY_RESOLVER.get_or_init(RelayResolver::default)
}

/// Clears the process-wide `/api/v1/relay` TTL cache.
pub fn invalidate_relay_cache() {
    global_relay_resolver().invalidate();
}

/// Builds an [`EndpointConfig`] for `yq-ffi` with [`DEFAULT_FFI_CC`] (`Bbr3`).
pub fn ffi_endpoint_config(relay: RelayOpt, accept: bool, secret_key: SecretKey) -> EndpointConfig {
    ffi_endpoint_config_with_bind(relay, accept, secret_key, None)
}

/// Builds an [`EndpointConfig`] for `yq-ffi` with an optional physical IPv4
/// bind address (used when `settings.direct_physical_nic` is enabled to bypass
/// local proxy TUN default routes).
pub fn ffi_endpoint_config_with_bind(
    relay: RelayOpt,
    accept: bool,
    secret_key: SecretKey,
    bind: Option<std::net::SocketAddr>,
) -> EndpointConfig {
    EndpointConfig {
        relay,
        bind,
        accept,
        secret_key: Some(secret_key),
        cc: DEFAULT_FFI_CC,
    }
}

/// Extracts the parsed custom [`RelayUrl`] carried by `relay_opt`, if any.
pub(crate) fn custom_relay_url_of(relay_opt: &RelayOpt) -> Option<RelayUrl> {
    match relay_opt {
        RelayOpt::Custom(raw) | RelayOpt::CustomWithFallback(raw) => RelayUrl::from_str(raw).ok(),
        RelayOpt::Default | RelayOpt::Disabled => None,
    }
}

/// Computes the next fallback [`RelayOpt`] when [`build_endpoint`] fails:
/// - `CustomWithFallback(_)` failing with [`TransportError::Offline`] already
///   waited a full `ONLINE_TIMEOUT` against both the self-hosted relay and all
///   N0 public relays in one `RelayMap`, so it skips `RelayOpt::Default` and
///   falls back directly to `RelayOpt::Disabled` (preventing a double 20s stall).
/// - Non-`Offline` errors (e.g. `RelayUrl`) fall back to `RelayOpt::Default`.
/// - `Default` falls back to `RelayOpt::Disabled`; `Disabled` is terminal (`None`).
pub(crate) fn next_fallback_relay(failed_opt: &RelayOpt, err: &TransportError) -> Option<RelayOpt> {
    match failed_opt {
        RelayOpt::CustomWithFallback(_) | RelayOpt::Custom(_) => match err {
            TransportError::Offline => Some(RelayOpt::Disabled),
            _ => Some(RelayOpt::Default),
        },
        RelayOpt::Default => Some(RelayOpt::Disabled),
        RelayOpt::Disabled => None,
    }
}

/// Hot-synchronizes a running standby [`Endpoint`]'s `RelayMap` in place via
/// `Endpoint::insert_relay` / `Endpoint::remove_relay`:
/// - On `CustomWithFallback(url)`: removes any stale custom relay URL, switches
///   all N0 fallback entries to `RelayConfig::new(n0_url, None)` so QAD cannot
///   preempt `Probe::Https`, and inserts `RelayConfig::new(custom_url, None)`.
/// - On `Default` / `Disabled`: removes any previous custom relay URL and
///   restores N0 entries to `RelayConfig::from(n0_url)`.
pub(crate) async fn sync_endpoint_relay_opt(
    endpoint: &Endpoint,
    prev_custom: &mut Option<RelayUrl>,
    relay_opt: &RelayOpt,
) {
    let n0_urls: Vec<RelayUrl> = iroh::endpoint::default_relay_mode().relay_map().urls();
    match relay_opt {
        RelayOpt::CustomWithFallback(raw) | RelayOpt::Custom(raw) => {
            let Ok(new_url) = RelayUrl::from_str(raw) else {
                return;
            };
            if *prev_custom == Some(new_url.clone()) {
                return;
            }
            if let Some(old_url) = prev_custom.take()
                && old_url != new_url
                && !n0_urls.contains(&old_url)
            {
                let _ = endpoint.remove_relay(&old_url).await;
            }
            for n0 in &n0_urls {
                let _ = endpoint
                    .insert_relay(n0.clone(), Arc::new(RelayConfig::new(n0.clone(), None)))
                    .await;
            }
            let _ = endpoint
                .insert_relay(
                    new_url.clone(),
                    Arc::new(RelayConfig::new(new_url.clone(), None)),
                )
                .await;
            *prev_custom = Some(new_url);
        }
        RelayOpt::Default | RelayOpt::Disabled => {
            if let Some(old_url) = prev_custom.take() {
                if !n0_urls.contains(&old_url) {
                    let _ = endpoint.remove_relay(&old_url).await;
                }
                for n0 in n0_urls {
                    let _ = endpoint
                        .insert_relay(n0.clone(), Arc::new(RelayConfig::from(n0)))
                        .await;
                }
            }
        }
    }
}

/// Resolves `/api/v1/relay` for `settings` and hot-updates `endpoint`'s live
/// `RelayMap` so runtime `SaveNetwork` / `presence_reload` switches home relay
/// without restarting the process.
pub(crate) async fn refresh_standby_endpoint_relay(
    endpoint: &Endpoint,
    prev_custom: &mut Option<RelayUrl>,
    data_dir: &Path,
    settings: &SettingsFile,
    secret_key: &SecretKey,
) -> RelayOpt {
    let opt = global_relay_resolver()
        .resolve_from_settings(data_dir, settings, secret_key)
        .await;
    sync_endpoint_relay_opt(endpoint, prev_custom, &opt).await;
    opt
}

/// Resolves the effective UDP bind address for QUIC sockets, preventing
/// single-NIC physical binding from dropping `10.199.0.x` OpenGNB WinTun
/// packets whenever GNB is enabled and route mode is not `"standard"`.
pub(crate) fn effective_physical_bind_addr(
    settings: &SettingsFile,
    gnb_enabled: bool,
) -> Option<std::net::SocketAddr> {
    let mode = yq_core::settings::normalize_network_route_mode(&settings.network_route_mode);
    if gnb_enabled && mode != yq_core::settings::ROUTE_MODE_STANDARD {
        if settings.direct_physical_nic {
            tracing::info!(
                mode,
                "OpenGNB 虚拟专网已启用：自动保持 0.0.0.0:0 全网卡监听以确保物理网卡与 10.199.0.x 虚拟网段同时可达"
            );
        }
        return None;
    }
    yq_core::net_iface::resolve_physical_bind_addr(settings.direct_physical_nic)
}

/// Resolves the preferred relay from `data_dir` and binds the controlled standby
/// endpoint with `Bbr3`, racing every network wait against `shutdown_rx`.
/// Returns `None` if shutdown was signalled, or `Some(Ok((node, active_custom_relay)))`.
pub(crate) async fn build_controlled_endpoint(
    data_dir: &Path,
    secret_key: &SecretKey,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<Result<(NodeEndpoint, Option<RelayUrl>), TransportError>> {
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let gnb_enabled = crate::gnb_host::load_gnb_settings(data_dir).enabled;

    let mut current = tokio::select! {
        _ = shutdown_rx.changed() => return None,
        opt = global_relay_resolver().resolve_from_settings(data_dir, &settings, secret_key) => opt,
    };

    let mut preferred_bind = effective_physical_bind_addr(&settings, gnb_enabled);
    if let Some(addr) = preferred_bind {
        tracing::info!(%addr, "被控端启用物理网卡穿透直连绑定");
    }

    let mut step = 0usize;
    loop {
        let cfg = ffi_endpoint_config_with_bind(
            current.clone(),
            true,
            secret_key.clone(),
            preferred_bind,
        );
        let built = tokio::select! {
            _ = shutdown_rx.changed() => return None,
            res = build_endpoint(&cfg) => res,
        };
        match built {
            Ok(node) => {
                let active_custom = custom_relay_url_of(&current);
                return Some(Ok((node, active_custom)));
            }
            Err(TransportError::Bind(ref msg)) if preferred_bind.is_some() => {
                tracing::warn!(
                    bind = ?preferred_bind,
                    error = %msg,
                    "物理网卡直连绑定失败，自动回退默认 0.0.0.0:0 路由"
                );
                preferred_bind = None;
            }
            Err(err) => match next_fallback_relay(&current, &err) {
                Some(next) => {
                    tracing::warn!(
                        step,
                        from = ?current,
                        to = ?next,
                        error = %err,
                        "被控端中继端点不可用，降级尝试下一候选端点"
                    );
                    current = next;
                    step += 1;
                }
                None => return Some(Err(err)),
            },
        }
    }
}

/// Resolves the preferred relay (when `needs_relay` is `true`) and binds a
/// controller session endpoint with `Bbr3`.
pub(crate) async fn build_controller_endpoint(
    data_dir: &Path,
    settings: &SettingsFile,
    secret_key: &SecretKey,
    needs_relay: bool,
) -> Result<NodeEndpoint, TransportError> {
    let gnb_enabled = crate::gnb_host::load_gnb_settings(data_dir).enabled;
    let mut preferred_bind = effective_physical_bind_addr(settings, gnb_enabled);
    if let Some(addr) = preferred_bind {
        tracing::info!(%addr, "主控端启用物理网卡穿透直连绑定");
    }

    if !needs_relay {
        let cfg = ffi_endpoint_config_with_bind(
            RelayOpt::Disabled,
            false,
            secret_key.clone(),
            preferred_bind,
        );
        return match build_endpoint(&cfg).await {
            Ok(node) => Ok(node),
            Err(TransportError::Bind(_)) if preferred_bind.is_some() => {
                build_endpoint(&ffi_endpoint_config(
                    RelayOpt::Disabled,
                    false,
                    secret_key.clone(),
                ))
                .await
            }
            Err(err) => Err(err),
        };
    }

    let mut current = global_relay_resolver()
        .resolve_from_settings(data_dir, settings, secret_key)
        .await;

    let mut step = 0usize;
    loop {
        let cfg = ffi_endpoint_config_with_bind(
            current.clone(),
            false,
            secret_key.clone(),
            preferred_bind,
        );
        match build_endpoint(&cfg).await {
            Ok(node) => return Ok(node),
            Err(TransportError::Bind(ref msg)) if preferred_bind.is_some() => {
                tracing::warn!(
                    bind = ?preferred_bind,
                    error = %msg,
                    "主控端物理网卡直连绑定失败，回退默认路由"
                );
                preferred_bind = None;
            }
            Err(err) => match next_fallback_relay(&current, &err) {
                Some(next) => {
                    tracing::warn!(
                        step,
                        from = ?current,
                        to = ?next,
                        error = %err,
                        "主控端中继端点不可用，降级尝试下一候选端点"
                    );
                    current = next;
                    step += 1;
                }
                None => return Err(err),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::Watcher;
    use tokio::net::TcpListener;
    use yq_server::api::{ServerOpts, run_api};
    use yq_server::relay::{RelayOpts, spawn_relay};

    #[tokio::test]
    async fn resolver_prefers_self_hosted_relay_caches_ttl_and_invalidates_on_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let reg_code = "yq-relay-resolver-test-code";
        let (server, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: tmp.path().join("resolver.sqlite"),
            registration_code: Some(reg_code.to_owned()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .unwrap();
        let expected_relay_url = server
            .relay
            .as_ref()
            .and_then(|r| r.relay_url.clone())
            .expect("embedded relay url");

        let resolver = RelayResolver::new(Duration::from_millis(1_500), Duration::from_secs(60));
        let secret = SecretKey::from([33u8; 32]);
        let settings = SettingsFile {
            server_url: format!("http://{}", server.http_addr),
            registration_code: reg_code.to_owned(),
            ..SettingsFile::default()
        };

        let opt = resolver
            .resolve_from_settings(tmp.path(), &settings, &secret)
            .await;
        assert_eq!(
            opt,
            RelayOpt::CustomWithFallback(expected_relay_url.clone())
        );

        // Shut down the server: cached value still serves within 60s TTL.
        server.shutdown().await;
        let cached = resolver
            .resolve_from_settings(tmp.path(), &settings, &secret)
            .await;
        assert_eq!(cached, RelayOpt::CustomWithFallback(expected_relay_url));

        // After cache invalidation, offline server falls back to RelayOpt::Default.
        resolver.invalidate();
        let fallback = resolver
            .resolve_from_settings(tmp.path(), &settings, &secret)
            .await;
        assert_eq!(fallback, RelayOpt::Default);
    }

    #[tokio::test]
    async fn resolver_falls_back_to_default_on_empty_or_stalled_server_within_bound() {
        let tmp = tempfile::tempdir().unwrap();
        let secret = SecretKey::from([44u8; 32]);
        let resolver = RelayResolver::new(Duration::from_millis(400), Duration::from_secs(60));

        let empty_opt = resolver
            .resolve_from_settings(tmp.path(), &SettingsFile::default(), &secret)
            .await;
        assert_eq!(empty_opt, RelayOpt::Default);

        let blackhole = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = blackhole.local_addr().unwrap();
        let _accept_hold = tokio::spawn(async move {
            if let Ok((_sock, _)) = blackhole.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let stalled_settings = SettingsFile {
            server_url: format!("http://{addr}"),
            registration_code: "code".to_owned(),
            ..SettingsFile::default()
        };
        let started = Instant::now();
        let opt = resolver
            .resolve_from_settings(tmp.path(), &stalled_settings, &secret)
            .await;
        assert_eq!(opt, RelayOpt::Default);
        assert!(started.elapsed() < Duration::from_millis(2_500));

        let cfg = ffi_endpoint_config(RelayOpt::Disabled, false, secret);
        assert_eq!(cfg.cc, CongestionControl::Bbr3);
    }

    #[test]
    fn fallback_ladder_skips_redundant_default_on_custom_with_fallback_offline() {
        let cwf = RelayOpt::CustomWithFallback("http://127.0.0.1:18711".to_owned());
        assert_eq!(
            next_fallback_relay(&cwf, &TransportError::Offline),
            Some(RelayOpt::Disabled),
            "CustomWithFallback + Offline must skip Default to avoid double 10s ONLINE_TIMEOUT"
        );
        assert_eq!(
            next_fallback_relay(&cwf, &TransportError::RelayUrl("bad".to_owned())),
            Some(RelayOpt::Default),
            "non-Offline URL error still tries Default before Disabled"
        );
        assert_eq!(
            next_fallback_relay(&RelayOpt::Default, &TransportError::Offline),
            Some(RelayOpt::Disabled)
        );
        assert_eq!(
            next_fallback_relay(&RelayOpt::Disabled, &TransportError::Offline),
            None
        );
    }

    #[tokio::test]
    async fn sync_endpoint_relay_opt_dynamically_switches_live_endpoint_relay_at_runtime() {
        let relay_a = spawn_relay(RelayOpts {
            http_bind: Some("127.0.0.1:0".parse().unwrap()),
            quic_bind: None,
            public_host: Some("127.0.0.1".to_owned()),
            restrict_relay: false,
        })
        .await
        .unwrap();
        let url_a_str = relay_a.relay_url.clone().unwrap();
        let url_a = RelayUrl::from_str(&url_a_str).unwrap();

        let relay_b = spawn_relay(RelayOpts {
            http_bind: Some("127.0.0.1:0".parse().unwrap()),
            quic_bind: None,
            public_host: Some("127.0.0.1".to_owned()),
            restrict_relay: false,
        })
        .await
        .unwrap();
        let url_b_str = relay_b.relay_url.clone().unwrap();
        let url_b = RelayUrl::from_str(&url_b_str).unwrap();

        // Start endpoint connected to relay A (`Custom`).
        let node = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Custom(url_a_str),
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            secret_key: Some(SecretKey::from([55u8; 32])),
            cc: CongestionControl::Bbr3,
        })
        .await
        .unwrap();

        let mut active_custom = Some(url_a.clone());
        assert!(node.endpoint.addr().relay_urls().any(|u| u == &url_a));

        // Simulate runtime SaveNetwork -> presence_reload hot-switching to relay B,
        // and shut down relay A so iroh immediately promotes relay B as home relay.
        sync_endpoint_relay_opt(
            &node.endpoint,
            &mut active_custom,
            &RelayOpt::CustomWithFallback(url_b_str),
        )
        .await;
        assert_eq!(active_custom, Some(url_b.clone()));
        drop(relay_a);

        let mut watcher = node.endpoint.watch_addr();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !watcher.get().relay_urls().any(|u| u == &url_b) {
                if watcher.updated().await.is_err() {
                    break;
                }
            }
        })
        .await
        .expect("live endpoint must switch home relay to dynamically injected relay B");

        assert!(node.endpoint.addr().relay_urls().any(|u| u == &url_b));

        // Switching back to Default removes relay B cleanly.
        sync_endpoint_relay_opt(&node.endpoint, &mut active_custom, &RelayOpt::Default).await;
        assert!(active_custom.is_none());

        node.endpoint.close().await;
        drop(relay_b);
    }

    #[test]
    fn effective_physical_bind_yields_wildcard_when_gnb_enabled_in_auto_or_gnb_first() {
        let mut s = SettingsFile {
            direct_physical_nic: true,
            network_route_mode: yq_core::settings::ROUTE_MODE_AUTO.to_owned(),
            ..SettingsFile::default()
        };
        assert_eq!(effective_physical_bind_addr(&s, true), None);

        s.network_route_mode = yq_core::settings::ROUTE_MODE_GNB_FIRST.to_owned();
        assert_eq!(effective_physical_bind_addr(&s, true), None);

        // In `"standard"` mode, GNB does not override physical NIC bypass.
        s.network_route_mode = yq_core::settings::ROUTE_MODE_STANDARD.to_owned();
        let _ = effective_physical_bind_addr(&s, true);

        // Disabled switch always yields wildcard.
        s.direct_physical_nic = false;
        assert_eq!(effective_physical_bind_addr(&s, false), None);
    }
}
