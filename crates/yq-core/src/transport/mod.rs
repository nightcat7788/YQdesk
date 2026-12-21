//! Endpoint construction shared by the controlled and controller sides.

pub mod controlled;
pub mod controller;
pub mod endpoint;
pub mod priority;

pub use controlled::Incoming;
pub use controlled::{AUTHORIZE_TIMEOUT, ConnectRequest, Decision};
pub use controller::{AUTHORIZE_WAIT, InputOptions, InputSender, MOVE_COALESCE};
pub use endpoint::{
    EndpointConfig, NodeEndpoint, ONLINE_TIMEOUT, RelayOpt, TransportError, build_endpoint,
};
