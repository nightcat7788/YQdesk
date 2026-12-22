//! The local, file-system half of file transfer: peer-name safety, the
//! receiving sink with its resume sidecar, the sending source, the
//! directory browser, and the engine that joins them to the wire. Nothing
//! here writes outside the receive directory.

pub mod browse;
pub mod engine;
pub mod names;
pub mod sink;
pub mod source;

pub use browse::{list_dir, make_dir};
pub use engine::{
    Direction, FileEngine, FileEngineConfig, FileError, FileEvent, FileTransport, TransferState,
    TransferView,
};
pub use names::{check_peer_name, collision_free};
pub use sink::{OfferMeta, Sink, SinkError};
pub use source::{hash_file, plan_transfer, send_stream, send_stream_into};
