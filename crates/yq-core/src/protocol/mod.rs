//! The YQdesk wire protocol: frozen frame header, control messages, stream kinds.
//!
//! Everything in here is the wire format. Changes are protocol changes:
//! constants and variant numbers are append-only, layouts are frozen.

pub mod audio;
pub mod control;
pub mod features;
pub mod frame;
pub mod input;
pub mod stream;
pub mod wire;

pub use audio::{
    AUDIO_CODEC_OPUS, AUDIO_DATAGRAM_MAX, AUDIO_DATAGRAM_MIN, AUDIO_MARKER, AUDIO_MAX_PAYLOAD,
    AudioDatagram, AudioFormat, DisplayEntry, decode_audio_datagram, encode_audio_datagram,
};
pub use control::{
    CONTROL_MAX_LEN, Capabilities, ControlMessage, ControlReadError, DisplayInfo, ReceiverReport,
    RejectReason, SenderStats, decode_control, encode_control, read_control, write_control,
};
pub use features::{
    FEATURE_AUDIO, FEATURE_FILE_TRANSFER, FEATURE_MULTI_DISPLAY, PeerFeatures, our_features,
};
pub use frame::{FLAG_KEYFRAME, FRAME_HEADER_LEN, FrameHeader};
pub use input::{
    CLIPBOARD_MAX_LEN, ClipboardMessage, FrameError, INPUT_MAX_LEN, InputEvent, InputKind,
    MOVE_DATAGRAM_LEN, MOVE_MARKER, MouseButton, MoveDatagram, decode_clipboard, decode_input,
    decode_move_datagram, encode_clipboard, encode_input, encode_move_datagram, read_clipboard,
    read_input, write_clipboard, write_input,
};
pub use stream::{ALPN, Codec, PROTOCOL_VERSION, StreamKind, permission};
pub use wire::{WireError, decode, encode, wire_config};
