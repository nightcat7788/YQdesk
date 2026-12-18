//! The YQdesk wire protocol: frozen frame header, control messages, stream kinds.
//!
//! Everything in here is the wire format. Changes are protocol changes:
//! constants and variant numbers are append-only, layouts are frozen.

pub mod control;
pub mod frame;
pub mod stream;
pub mod wire;

pub use control::{
    CONTROL_MAX_LEN, Capabilities, ControlMessage, ControlReadError, DisplayInfo, ReceiverReport,
    RejectReason, SenderStats, decode_control, encode_control, read_control, write_control,
};
pub use frame::{FLAG_KEYFRAME, FRAME_HEADER_LEN, FrameHeader};
pub use stream::{ALPN, Codec, PROTOCOL_VERSION, StreamKind, permission};
pub use wire::{WireError, decode, encode, wire_config};
