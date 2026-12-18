//! Endpoint construction shared by the controlled and controller sides.

pub mod endpoint;

pub use endpoint::{
    EndpointConfig, NodeEndpoint, ONLINE_TIMEOUT, RelayOpt, TransportError, build_endpoint,
};
