//! Policy for YQdesk endpoints that only accept a physical LAN or GNB path.

use std::{fmt, future::poll_fn, net::SocketAddr, sync::Arc, time::Duration};

use futures_core::Stream;
use iroh::endpoint::transports::{FourTuple, PathSelection, PathSelectionContext, PathSelector};
use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, Connection, EndpointHooks, NetReportConfig,
    PathEvent, PathEventStream, PathId, PortmapperConfig, VarInt, WeakConnectionHandle, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, TransportAddr};

use super::{
    EndpointConfig, NodeEndpoint, RelayOpt, TransportError, configure_relay, transport_config,
};
use crate::{protocol::ALPN, transport::route::is_lan_ip};

const DENIED: &[u8] = b"LAN or verified GNB path required";
const DENIED_CODE: VarInt = VarInt::from_u32(403);
const RECHECK: Duration = Duration::from_secs(1);

type Allow = Arc<dyn Fn(EndpointId, SocketAddr) -> bool + Send + Sync>;

/// Bind a direct-only endpoint for either side of a YQdesk session. Ignores
/// `cfg.relay`. The caller must verify physical subnet membership or a current
/// GNB assignment for this peer, including on inbound connections.
///
/// Iroh can probe alternate addresses before the handshake hook runs. These
/// checks gate application sessions and pin the selected transmission path.
pub async fn build_restricted_endpoint(
    cfg: &EndpointConfig,
    allow: Allow,
) -> Result<NodeEndpoint, TransportError> {
    let bind = cfg.bind.unwrap_or_else(|| ([0, 0, 0, 0], 0).into());
    let mut builder = Endpoint::builder(presets::N0)
        .transport_config(transport_config(cfg)?)
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .path_selector(Arc::new(PinnedPath))
        .hooks(Policy(allow))
        // Remove the wildcard sockets from the preset before binding the
        // requested interface and address family.
        .clear_ip_transports()
        .bind_addr(bind)
        .map_err(|e| TransportError::Bind(e.to_string()))?;
    builder = configure_relay(builder, &RelayOpt::Disabled)?;
    if let Some(key) = &cfg.secret_key {
        builder = builder.secret_key(key.clone());
    }
    if cfg.accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .map_err(|e| TransportError::Iroh(e.to_string()))?;
    let mut addr = endpoint.addr();
    addr.addrs.retain(|addr| local_socket(addr).is_some());
    Ok(NodeEndpoint { endpoint, addr })
}

fn local_socket(addr: &TransportAddr) -> Option<SocketAddr> {
    match addr {
        TransportAddr::Ip(socket) if socket.port() != 0 && is_lan_ip(socket.ip()) => Some(*socket),
        _ => None,
    }
}

/// The selector runs inside iroh's remote state actor and has no peer ID.
/// Never call the application policy here. Keep the initial IP path even
/// if another path looks faster. A route change requires a new connection.
#[derive(Debug)]
struct PinnedPath;

impl PathSelector for PinnedPath {
    fn select(&self, ctx: &PathSelectionContext<'_>) -> PathSelection {
        // An empty selection tells iroh to retain its current selection.
        let mut selection = PathSelection::none();
        if ctx.current().is_none()
            && let Some(path) = ctx.paths().find(|p| {
                matches!(p.network_path(), FourTuple::Ip { remote, .. }
                    if remote.port() != 0 && is_lan_ip(remote.ip()))
            })
        {
            selection.set(&path);
        }
        selection
    }
}

#[derive(Clone)]
struct Policy(Allow);

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RestrictedRoutePolicy")
    }
}

impl Policy {
    async fn permits(
        &self,
        id: EndpointId,
        addrs: impl IntoIterator<Item = SocketAddr> + Send + 'static,
    ) -> bool {
        // The callback can enumerate adapters or acquire application locks.
        // Pass only copied addresses out of iroh snapshots to the worker.
        let allow = self.0.clone();
        tokio::task::spawn_blocking(move || addrs.into_iter().all(|addr| allow(id, addr)))
            .await
            .unwrap_or(false)
    }

    async fn monitor(
        &self,
        weak: WeakConnectionHandle,
        mut events: PathEventStream,
        id: EndpointId,
        addr: SocketAddr,
    ) {
        // Poll path events even while a periodic check of a GNB lease or
        // interface membership is running. Never retain a strong connection.
        let periodic = async {
            loop {
                tokio::time::sleep(RECHECK).await;
                if weak.upgrade().as_ref().and_then(initial_selected) != Some(addr)
                    || !self.permits(id, [addr]).await
                {
                    break;
                }
            }
        };
        tokio::pin!(periodic);
        loop {
            tokio::select! {
                _ = &mut periodic => break,
                event = poll_fn(|cx| std::pin::Pin::new(&mut events).poll_next(cx)) => {
                    match event {
                        None => return,
                        Some(PathEvent::Selected { id: PathId::ZERO, remote_addr, .. })
                            if local_socket(&remote_addr) == Some(addr) => (),
                        Some(PathEvent::Opened { id, remote_addr, .. })
                            if local_socket(&remote_addr).is_some_and(|socket| id != PathId::ZERO || socket == addr) => (),
                        Some(PathEvent::Closed { id, .. }) if id != PathId::ZERO => (),
                        // Includes losing the selected path, a public backup,
                        // a different selection and missing path events.
                        _ => break,
                    }
                }
            }
        }
        if let Some(conn) = weak.upgrade() {
            conn.close(DENIED_CODE, DENIED);
        }
    }
}

fn initial_selected(conn: &Connection) -> Option<SocketAddr> {
    let paths = conn.paths();
    if paths
        .iter()
        .any(|p| local_socket(p.remote_addr()).is_none())
    {
        return None;
    }
    let path = paths.get(PathId::ZERO)?;
    local_socket(path.remote_addr()).filter(|_| path.is_selected())
}

impl EndpointHooks for Policy {
    async fn before_connect(&self, remote: &EndpointAddr, _alpn: &[u8]) -> BeforeConnectOutcome {
        // Reject mixed sets as a whole: iroh may race any supplied candidate.
        let sockets = remote
            .addrs
            .iter()
            .map(local_socket)
            .collect::<Option<Vec<_>>>();
        if let Some(sockets) = sockets
            && !sockets.is_empty()
            && self.permits(remote.id, sockets).await
        {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }

    async fn after_handshake(&self, conn: &Connection) -> AfterHandshakeOutcome {
        // Subscribe first so a path change during authorization cannot be lost.
        let events = conn.path_events();
        let id = conn.remote_id();
        if let Some(addr) = initial_selected(conn)
            && self.permits(id, [addr]).await
            && initial_selected(conn) == Some(addr)
        {
            let policy = self.clone();
            let weak = conn.weak_handle();
            tokio::spawn(async move { policy.monitor(weak, events, id, addr).await });
            AfterHandshakeOutcome::Accept
        } else {
            AfterHandshakeOutcome::Reject {
                error_code: DENIED_CODE,
                reason: DENIED.to_vec(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use iroh::SecretKey;
    use tokio::time::timeout;

    #[tokio::test]
    async fn denied_or_mixed_candidates_are_rejected_before_dialing() {
        let id = SecretKey::generate().public();
        let policy = Policy(Arc::new(move |peer, _| peer == id));
        let lan = EndpointAddr::new(id).with_ip_addr("192.168.31.52:3456".parse().unwrap());
        let gnb = EndpointAddr::new(id).with_ip_addr("10.199.0.3:3456".parse().unwrap());
        for good in [&lan, &gnb] {
            assert!(matches!(
                policy.before_connect(good, ALPN).await,
                BeforeConnectOutcome::Accept
            ));
        }
        let mut wrong_id = lan.clone();
        wrong_id.id = SecretKey::generate().public();
        for bad in [
            wrong_id,
            EndpointAddr::new(id),
            lan.clone().with_ip_addr("8.8.8.8:3456".parse().unwrap()),
            lan.clone()
                .with_ip_addr("[::ffff:8.8.8.8]:3456".parse().unwrap()),
            lan.clone()
                .with_ip_addr("[2001:db8::2]:3456".parse().unwrap()),
            lan.clone().with_ip_addr("0.0.0.0:3456".parse().unwrap()),
            lan.with_relay_url("https://127.0.0.1:9999".parse().unwrap()),
        ] {
            assert!(matches!(
                policy.before_connect(&bad, ALPN).await,
                BeforeConnectOutcome::Reject
            ));
        }
    }

    async fn local(key: SecretKey, allow: Allow) -> NodeEndpoint {
        let cfg = EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            secret_key: Some(key.clone()),
            relay: RelayOpt::Custom("invalid relay must be ignored".into()),
            ..Default::default()
        };
        let node = build_restricted_endpoint(&cfg, allow).await.unwrap();
        assert_eq!(node.endpoint.id(), key.public());
        assert!(node.endpoint.address_lookup().unwrap().is_empty());
        assert_eq!(node.endpoint.bound_sockets().len(), 1);
        node
    }

    async fn connect(
        client: &NodeEndpoint,
        server: &NodeEndpoint,
    ) -> (
        Result<Connection, iroh::endpoint::ConnectError>,
        Result<Connection, iroh::endpoint::ConnectingError>,
    ) {
        let remote = EndpointAddr::new(server.endpoint.id())
            .with_ip_addr(server.endpoint.bound_sockets()[0]);
        timeout(Duration::from_secs(5), async {
            tokio::join!(client.endpoint.connect(remote, ALPN), async {
                server
                    .endpoint
                    .accept()
                    .await
                    .unwrap()
                    .accept()
                    .unwrap()
                    .await
            })
        })
        .await
        .expect("loopback handshake")
    }

    #[tokio::test]
    async fn inbound_hook_checks_the_authenticated_identity_before_accepting() {
        let client = local(SecretKey::generate(), Arc::new(|_, _| true)).await;
        let client_id = client.endpoint.id();
        let checked = Arc::new(AtomicBool::new(false));
        let seen = checked.clone();
        let server = local(
            SecretKey::generate(),
            Arc::new(move |id, socket| {
                seen.store(
                    id == client_id && socket.ip().is_loopback(),
                    Ordering::SeqCst,
                );
                id != client_id
            }),
        )
        .await;
        let (_, accepted) = connect(&client, &server).await;
        assert!(checked.load(Ordering::SeqCst));
        assert!(accepted.is_err());
    }

    #[tokio::test]
    async fn a_verified_connection_is_closed_when_its_assignment_expires() {
        let key = SecretKey::generate();
        let server_id = key.public();
        let client = local(
            SecretKey::generate(),
            Arc::new(move |peer, addr| peer == server_id && addr.ip().is_loopback()),
        )
        .await;
        let client_id = client.endpoint.id();
        let client_addr = client.endpoint.bound_sockets()[0];
        let granted = Arc::new(AtomicBool::new(true));
        let permit = granted.clone();
        let server = local(
            key,
            Arc::new(move |peer, addr| {
                peer == client_id && addr == client_addr && permit.load(Ordering::SeqCst)
            }),
        )
        .await;
        let (outgoing, incoming) = connect(&client, &server).await;
        let (outgoing, incoming) = (outgoing.unwrap(), incoming.unwrap());
        assert_eq!(initial_selected(&incoming), Some(client_addr));
        assert_eq!(
            initial_selected(&outgoing),
            Some(server.endpoint.bound_sockets()[0])
        );
        granted.store(false, Ordering::SeqCst);
        timeout(Duration::from_secs(5), async {
            tokio::join!(incoming.closed(), outgoing.closed())
        })
        .await
        .expect("both sides must observe route revocation");
    }
}
