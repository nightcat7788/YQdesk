//! Endpoint construction shared by the controlled and controller sides.

pub mod cc_delay;
pub mod controlled;
pub mod controller;
pub mod endpoint;
#[cfg(feature = "testutil")]
pub mod impair;
pub mod keys;
pub mod pin_alert;
pub mod priority;
pub mod route;

pub use controlled::Incoming;
pub use controlled::{AUTHORIZE_TIMEOUT, ConnectRequest, Decision};
pub use controller::{
    AUTHORIZE_WAIT, ConnectionInfo, InputOptions, InputSender, MOVE_COALESCE, PathKind,
};
pub use endpoint::{
    CongestionControl, EndpointConfig, NodeEndpoint, ONLINE_TIMEOUT, RelayOpt, TransportError,
    build_endpoint,
};
pub use keys::{KeyStoreError, NodeKey, SecretStore, load_or_create};
pub use route::{RouteKind, SelectedRoute, classify_transport_addr, is_gnb_virtual_ip, is_lan_ip};
