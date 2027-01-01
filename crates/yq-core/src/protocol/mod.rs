//! The YQdesk wire protocol: frozen frame header, control messages, stream kinds.
//!
//! Everything in here is the wire format. Changes are protocol changes:
//! constants and variant numbers are append-only, layouts are frozen.

pub mod agent;
pub mod audio;
pub mod control;
pub mod features;
pub mod file;
pub mod frame;
pub mod input;
pub mod shard;
pub mod stream;
pub mod wire;

pub use agent::{
    AGENT_CHUNK_MAX_BYTES, AGENT_EXEC_DEFAULT_TIMEOUT_SECS, AGENT_EXEC_MAX_OUTPUT_BYTES,
    AGENT_EXEC_MAX_TIMEOUT_SECS, AGENT_EXEC_MIN_TIMEOUT_SECS, AGENT_MAX_RESPONSE_BYTES,
    AGENT_MAX_SCREENSHOT_PNG_BYTES, AGENT_STREAM_RESERVE_STEP, AGENT_UI_TREE_MAX_DEPTH,
    AGENT_UI_TREE_MAX_NODES, AgentOp, AgentResponse, AgentWindowInfo, ExecResponse,
    ListWindowsResponse, ScreenshotResponse, ScreenshotTarget, UiActionKind, UiActionRequest,
    UiActionResponse, UiMouseButton, UiNodeInfo, UiRect, UiSelector, UiTreeResponse,
    chunk_agent_payload, decode_agent_response, encode_agent_response,
    truncate_utf8_on_char_boundary,
};
pub use audio::{
    AUDIO_CODEC_OPUS, AUDIO_DATAGRAM_MAX, AUDIO_DATAGRAM_MIN, AUDIO_MARKER, AUDIO_MAX_PAYLOAD,
    AudioDatagram, AudioFormat, DisplayEntry, decode_audio_datagram, encode_audio_datagram,
};
pub use control::{
    CONTROL_MAX_LEN, Capabilities, ColorMode, ControlMessage, ControlReadError, CursorShape,
    DisplayInfo, PowerAction, QualityTier, ReceiverReport, RejectReason, SYSTEM_HEALTH_MAX_CHARS,
    SenderStats, StreamReport, VirtualDisplayMode, clamp_health_summary, decode_control,
    encode_control, read_control, write_control,
};
pub use features::{
    FEATURE_AGENT_CONTROL, FEATURE_AUDIO, FEATURE_AUDIO_RED, FEATURE_CURSOR_SHAPE, FEATURE_FEC,
    FEATURE_FILE_TRANSFER, FEATURE_FOLDER_TRANSFER, FEATURE_GAMEPAD, FEATURE_HIGH_FPS,
    FEATURE_INPUT_ECHO, FEATURE_INPUT_RECEIPT, FEATURE_MAC_HOST, FEATURE_MAC_INPUT,
    FEATURE_MAC_SCREEN, FEATURE_MAC_UNAVAILABLE, FEATURE_MULTI_DISPLAY, FEATURE_PORT_FORWARD,
    FEATURE_PRIVACY_MODE, FEATURE_QUALITY_TIER, FEATURE_REMOTE_POWER, FEATURE_RICH_CLIPBOARD,
    FEATURE_TERMINAL, FEATURE_TRUE_COLOR_444, FEATURE_ULTRA_FILE_TRANSFER,
    FEATURE_VIRTUAL_CLIPBOARD, FEATURE_VIRTUAL_DISPLAY, FEATURE_VIRTUAL_DISPLAY_FOLLOW,
    FEATURE_WEBRTC_P2P, FEATURE_WOL_RELAY, PeerFeatures, our_features,
};
pub use file::{
    ChunkHeaderError, FILE_CHUNK_HEADER_LEN, FILE_CHUNK_LEN, FILE_CHUNK_MAX_LEN,
    FILE_LIST_MAX_ENTRIES, FILE_MAX_SIZE, FILE_NAME_MAX, FILE_STREAMS,
    FILE_TREE_NEED_BATCH_MAX_ITEMS, FOLDER_ULTRA_MAX_ENTRIES, FileEntry, FileListing, FileReject,
    TransferId, decode_chunk_header, encode_chunk_header,
};
pub use frame::{
    FLAG_KEYFRAME, FLAG_STATIC_REFINE, FRAME_HEADER_LEN, FrameHeader, MAX_VIDEO_FRAME_BYTES,
    MAX_VIDEO_FRAME_DIM, VIDEO_PAYLOAD_STREAM_INIT_CAP,
};
pub use input::{
    CLIPBOARD_FILES_MAX_ITEMS, CLIPBOARD_IMAGE_CHUNK_MAX, CLIPBOARD_IMAGE_MAX_DIM,
    CLIPBOARD_IMAGE_MAX_LEN, CLIPBOARD_MAX_LEN, CLIPBOARD_VIRTUAL_CHUNK_MAX,
    CLIPBOARD_VIRTUAL_MAX_ENTRIES, CLIPBOARD_VIRTUAL_WINDOW_CHUNKS, ClipboardFileItem,
    ClipboardFsEntry, ClipboardMessage, ClipboardVirtualEntry, FrameError, INPUT_BODY_READ_BOUND,
    INPUT_MAX_LEN, InputEvent, InputKind, MOVE_DATAGRAM_LEN, MOVE_MARKER, MouseButton,
    MoveDatagram, decode_clipboard, decode_input, decode_move_datagram, encode_clipboard,
    encode_input, encode_move_datagram, read_clipboard, read_clipboard_within, read_input,
    write_clipboard, write_input,
};
pub use shard::{
    FEC_RATIO_DEN, FramePlan, MAX_DATA_SHARDS, MAX_TOTAL_SHARDS, SHARD_HEADER_LEN,
    SHARD_TARGET_BYTES, ShardHeader, shards_on_stripe, stripe_of_shard,
};
pub use stream::{ALPN, Codec, PROTOCOL_VERSION, StreamKind, permission};
pub use wire::{WireError, decode, encode, wire_config};
