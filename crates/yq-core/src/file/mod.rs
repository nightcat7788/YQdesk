//! The local, file-system half of file transfer: peer-name safety and the
//! receiving sink with its resume sidecar. The sending half (`source`,
//! `browse`) and the engine live in sibling modules added by their tasks;
//! this module declares only what it owns. Nothing here knows the network
//! exists, and nothing here writes outside the receive directory.

pub mod names;
pub mod sink;

pub use names::{check_peer_name, collision_free};
pub use sink::{OfferMeta, Sink, SinkError};
