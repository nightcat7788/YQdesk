//! Control messages: `[u32 little-endian length][bincode body]` frames.

use iroh::endpoint::{ReadError, ReadExactError, RecvStream, SendStream};
use serde::{Deserialize, Serialize};

use super::agent::AgentOp;
use super::audio::{AudioFormat, DisplayEntry};
use super::file::{FileListing, FileReject, TransferId};
use super::wire::{WireError, decode, encode};

/// Upper bound for one control frame's body. Checked before any allocation.
pub const CONTROL_MAX_LEN: usize = 64 * 1024;

/// Maximum character count for [`ControlMessage::SystemHealth`]'s `summary`.
pub const SYSTEM_HEALTH_MAX_CHARS: usize = 160;

/// Trims control/newline characters and truncates `raw` on a char boundary to
/// at most [`SYSTEM_HEALTH_MAX_CHARS`] (160) Unicode scalar values.
pub fn clamp_health_summary(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .trim()
        .chars()
        .take(SYSTEM_HEALTH_MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub codecs: Vec<u8>,
    pub max_width: u16,
    pub max_height: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub display_id: u8,
    pub width: u16,
    pub height: u16,
}

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    BadToken,
    Version,
    Unauthorized,
    Internal,
    NoCommonCodec,
}

/// The controller-side counters reported back to the sender.
///
/// Field semantics: `decoded` counts only frames that produced a presented
/// texture. Decoder `Ok(None)` results, keyframe-wait skips and payload
/// errors other than `Late` are counted nowhere, so the identity
/// `received == decoded + dropped_stale + late` holds only for stretches in
/// which nothing was skipped. Plan C's loss accounting depends on this.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReceiverReport {
    pub received: u64,
    pub decoded: u64,
    pub dropped_stale: u64,
    pub late: u64,
    pub last_decoded_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SenderStats {
    pub target_bitrate_kbps: u32,
    pub encode_us_p50: u32,
    pub queue_us_p50: u32,
    pub sent_fps: f32,
    pub dropped_unsent: u64,
    pub uni_open_waits: u64,
}

/// The receiver's stream-level account, sent back with every `ReceiverReport`.
/// Every field is cumulative since the session began, so losing a report costs
/// time resolution and never correctness (plan 3A's controller reads capacity
/// as a difference between two reports). Until plan 3B lands its forward-error
/// correction, `fec_recovered` and `parity_bytes` are always 0.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamReport {
    /// Payload bytes of the frames received whole (where the capacity reading
    /// comes from; it does not say whether a frame was presented).
    pub completed_bytes: u64,
    /// Frames dropped at their deadline with at least half of their bytes
    /// readable (the loss shape: holes).
    pub late_holed: u64,
    /// Frames dropped at their deadline with less than half of their bytes
    /// readable (the capacity shape: starvation).
    pub late_starved: u64,
    /// The sequence number of the latest keyframe that decoded.
    pub last_keyframe_seq: u64,
    /// Frames completed by parity shards (plan 3B fills this; always 0 until
    /// then).
    pub fec_recovered: u64,
    /// Parity shard bytes received (plan 3B fills this; always 0 until then).
    pub parity_bytes: u64,
}

/// Live video quality tier requested by the controller.
/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum QualityTier {
    /// 流畅：`4_000 kbps` + `AdaptMode::V2` + `max_fps = 0`.
    Smooth,
    /// 高清（默认）：`8_000 kbps` + `AdaptMode::Off` + `max_fps = 0`.
    #[default]
    Hd,
    /// 原画：直连 `24_000 kbps` / 中继封顶 `20_000 kbps` + `AdaptMode::Off` + `max_fps = 0`.
    Original,
}

impl QualityTier {
    /// Wire/JSON lowercase identifier (`"smooth"`, `"hd"`, `"original"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Hd => "hd",
            Self::Original => "original",
        }
    }

    /// Parses the JSON lowercase identifier into a [`QualityTier`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "smooth" => Some(Self::Smooth),
            "hd" => Some(Self::Hd),
            "original" => Some(Self::Original),
            _ => None,
        }
    }
}

/// Live video chroma / pixel mode requested by the controller.
/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorMode {
    #[default]
    Yuv420,
    Yuv444,
}

impl ColorMode {
    /// Wire/JSON lowercase identifier (`"yuv420"`, `"yuv444"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yuv420 => "yuv420",
            Self::Yuv444 => "yuv444",
        }
    }

    /// Parses the JSON lowercase identifier into a [`ColorMode`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "yuv420" => Some(Self::Yuv420),
            "yuv444" => Some(Self::Yuv444),
            _ => None,
        }
    }
}

/// Hardware cursor shape reported by the controlled side.
/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    #[default]
    Default,
    Text,
    Pointer,
    Wait,
    Progress,
    Crosshair,
    ResizeNwSe,
    ResizeNeSw,
    ResizeEw,
    ResizeNs,
    Move,
    NotAllowed,
    Help,
    Hidden,
}

impl CursorShape {
    /// Wire/JSON lowercase identifier matching the FFI `cursorShape` contract.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Text => "text",
            Self::Pointer => "pointer",
            Self::Wait => "wait",
            Self::Progress => "progress",
            Self::Crosshair => "crosshair",
            Self::ResizeNwSe => "nwse",
            Self::ResizeNeSw => "nesw",
            Self::ResizeEw => "ew",
            Self::ResizeNs => "ns",
            Self::Move => "move",
            Self::NotAllowed => "not_allowed",
            Self::Help => "help",
            Self::Hidden => "hidden",
        }
    }

    /// Parses the JSON lowercase identifier into a [`CursorShape`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "default" => Some(Self::Default),
            "text" => Some(Self::Text),
            "pointer" => Some(Self::Pointer),
            "wait" => Some(Self::Wait),
            "progress" => Some(Self::Progress),
            "crosshair" => Some(Self::Crosshair),
            "nwse" => Some(Self::ResizeNwSe),
            "nesw" => Some(Self::ResizeNeSw),
            "ew" => Some(Self::ResizeEw),
            "ns" => Some(Self::ResizeNs),
            "move" => Some(Self::Move),
            "not_allowed" => Some(Self::NotAllowed),
            "help" => Some(Self::Help),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }
}

/// Adaptive / extended virtual display mode requested by the controller.
/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualDisplayMode {
    #[default]
    Off,
    MatchClient,
    ExtendSecond,
}

impl VirtualDisplayMode {
    /// Wire/JSON lowercase identifier (`"off"`, `"match"`, `"extend"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MatchClient => "match",
            Self::ExtendSecond => "extend",
        }
    }

    /// Parses the JSON lowercase identifier into a [`VirtualDisplayMode`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "match" => Some(Self::MatchClient),
            "extend" => Some(Self::ExtendSecond),
            _ => None,
        }
    }
}

/// Local machine only. The wire never accepts a command line or a host name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Restart,
    Shutdown,
}

/// Append-only: never renumber, only add at the end. Peers that only know a
/// prefix of these variants stay compatible: unknown bodies decode to
/// [`ControlReadError::Unknown`] and are skipped.
///
/// `Debug` is hand-written (see the impl below): the derived one prints
/// `Hello`'s token.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello {
        version: u16,
        token: [u8; 32],
        capabilities: Capabilities,
        permission: u8,
    },
    Welcome {
        version: u16,
        display: DisplayInfo,
        codec: u8,
        width: u16,
        height: u16,
        granted: u8,
    },
    Busy,
    Reject {
        reason: RejectReason,
    },
    Ping {
        t1: u64,
    },
    Pong {
        t1: u64,
        t2: u64,
        t3: u64,
    },
    KeyframeRequest {
        after_seq: u64,
    },
    ReceiverReport(ReceiverReport),
    SenderStats(SenderStats),
    Authorizing,
    SetClipboardSync {
        enabled: bool,
    },
    /// Which optional features this side speaks. Sent once by each side,
    /// right after the Hello/Welcome exchange and before any feature's
    /// stream opens; the bits live in [`super::features`]. A peer that only
    /// knows a prefix of the variants skips this message as unknown, so an
    /// older build loses nothing.
    Features {
        flags: u64,
    },
    /// The controlled side's display inventory, sent right after the
    /// handshake. Names are cut to 32 characters on the encoding side
    /// ([`DisplayEntry::new`]); the decoder's only bound is
    /// [`CONTROL_MAX_LEN`]'s bincode limit, never the peer's restraint.
    DisplayList {
        displays: Vec<DisplayEntry>,
    },
    /// The controller picks a display to watch; the controlled side rebuilds
    /// its send pipeline for it. Gated on the peer's `FEATURE_MULTI_DISPLAY`.
    SelectDisplay {
        display_id: u8,
    },
    /// A switch finished: the send pipeline restarted (sequence from 0, the
    /// first frame a keyframe) at `width`×`height`.
    DisplaySwitched {
        display_id: u8,
        width: u16,
        height: u16,
    },
    /// Turn the session's audio on or off. Gated on the peer's
    /// `FEATURE_AUDIO`.
    AudioRequest {
        on: bool,
    },
    /// Audio started, in this exact format.
    AudioStarted {
        format: AudioFormat,
    },
    /// Audio was refused; `reason` is a short human-readable note (≤ 64
    /// characters) for the controller's UI.
    AudioRefused {
        reason: String,
    },
    /// Mute the controlled side's speakers; needs CONTROL permission, and a
    /// view-only session refuses it like every other privileged request. The
    /// controlled side remembers its original state before the first mute
    /// and restores it at the session's end when `restore_on_end` is set.
    SetSpeakerMute {
        muted: bool,
        restore_on_end: bool,
    },
    /// Controller ↔ controlled: start one file's transfer. `sha256` is the
    /// hash the sender computed by reading the whole file once; the
    /// receiver re-reads and verifies after the last chunk. `chunk_len` and
    /// `streams` tell the receiver the shape of its write side.
    /// `transfer_id` routes the messages within this session only;
    /// resumption matches by `(sha256, size)`.
    FileOffer {
        transfer_id: TransferId,
        name: String,
        size: u64,
        sha256: [u8; 32],
        chunk_len: u32,
        streams: u8,
    },
    /// The answer to a `FileOffer`. `reason` is always present when
    /// `accepted` is false; a `resume_offset` above zero means the receiver
    /// holds a half-written file with the same `(sha256, size)` and the
    /// sender skips the chunks already there.
    FileAnswer {
        transfer_id: TransferId,
        accepted: bool,
        resume_offset: u64,
        reason: Option<FileReject>,
    },
    /// Either side: cancel a transfer. Both stop writing, RESET their own
    /// streams and drop the state at once.
    FileCancel {
        transfer_id: TransferId,
    },
    /// Receiver → sender: the file is complete, the hash verified and it is
    /// on disk.
    FileDone {
        transfer_id: TransferId,
    },
    /// A mid-transfer failure (reading or writing the disk, the connection,
    /// chunks that never arrive). `reason` says why.
    FileError {
        transfer_id: TransferId,
        reason: FileReject,
    },
    /// Browse a directory of the peer. An empty `path` means the peer's
    /// home directory; `request_id` correlates the reply.
    FileBrowse {
        request_id: u32,
        path: String,
    },
    /// The reply to a `FileBrowse`: when the directory itself fails,
    /// `error` is non-empty and `entries` is empty; above
    /// [`FILE_LIST_MAX_ENTRIES`](super::file::FILE_LIST_MAX_ENTRIES)
    /// `truncated` is true.
    FileListing(FileListing),
    /// Create a directory on the peer; a `FileOpResult` answers.
    FileMkdir {
        request_id: u32,
        path: String,
    },
    /// Ask the peer to send one of its files over (the window's ← send). On
    /// success the peer replies with a `FileOffer` (a transfer of its own
    /// making), on failure with a `FileOpResult`.
    FilePull {
        request_id: u32,
        path: String,
    },
    /// The failure answer to `FileMkdir` / `FilePull`; an empty `error`
    /// string means success.
    FileOpResult {
        request_id: u32,
        error: String,
    },
    /// The controlled side challenges a password: `salt` is the stored
    /// Argon2id record's salt and `nonce` is fresh for this single challenge.
    PasswordChallenge {
        salt: [u8; 16],
        nonce: [u8; 32],
    },
    /// The controller answers a challenge: the proof binds both ends'
    /// identities.
    PasswordProof {
        client_nonce: [u8; 16],
        proof: [u8; 32],
    },
    /// The receiver's stream-level account, sent with every `ReceiverReport`
    /// (plan 3A). A peer from before plan 3A skips it as an unknown message.
    StreamReport(StreamReport),
    /// Controller → controlled: switch video quality tier live. Gated on the
    /// peer's `FEATURE_QUALITY_TIER`.
    SetQualityTier {
        tier: QualityTier,
    },
    /// Controlled → controller: confirms quality tier switch with the active
    /// target bitrate in kbps.
    QualityTierApplied {
        tier: QualityTier,
        target_bitrate_kbps: u32,
    },
    /// Controller → controlled: enable or disable the controlled-side privacy
    /// curtain. Requires `permission::CONTROL` and `FEATURE_PRIVACY_MODE`.
    SetPrivacyMode {
        enabled: bool,
    },
    /// Controlled → controller: reports current privacy curtain state and an
    /// optional human-readable reason (e.g. refusal or local exit hotkey).
    PrivacyModeState {
        enabled: bool,
        reason: String,
    },
    /// Controller → controlled: pause (`true`) or resume (`false`) video
    /// capture and encoding (e.g. for headless terminal-only mode).
    SetVideoPaused {
        paused: bool,
    },
    /// Controller → controlled: open a remote terminal session.
    TerminalOpen {
        term_id: u32,
        cols: u16,
        rows: u16,
    },
    /// Controlled → controller: remote terminal started successfully.
    TerminalOpened {
        term_id: u32,
        shell: String,
    },
    /// Controlled → controller: remote terminal request was refused.
    TerminalRefused {
        term_id: u32,
        reason: String,
    },
    /// Bidirectional: UTF-8 terminal input or output bytes (`≤ 16 KiB` per frame).
    TerminalData {
        term_id: u32,
        data: Vec<u8>,
    },
    /// Controller → controlled: terminal viewport size hint.
    TerminalResize {
        term_id: u32,
        cols: u16,
        rows: u16,
    },
    /// Controller → controlled: terminate the active remote terminal session.
    TerminalClose {
        term_id: u32,
    },
    /// Controlled → controller: remote terminal process exited.
    TerminalExited {
        term_id: u32,
        exit_code: i32,
    },
    /// Controller → controlled: request LAN Wake-on-LAN relay broadcast.
    WolRelayRequest {
        mac: [u8; 6],
        broadcast: String,
    },
    /// Controlled → controller: result of a LAN Wake-on-LAN relay broadcast.
    WolRelayResult {
        ok: bool,
        message: String,
    },
    /// Controller → controlled: switch chroma mode (`Yuv420` vs `Yuv444`).
    SetColorMode {
        mode: ColorMode,
    },
    /// Controlled → controller: confirms active color mode and optional note.
    ColorModeApplied {
        mode: ColorMode,
        reason: String,
    },
    /// Controller → controlled: request target frame rate (`0` = auto, `60`, `120`, `144`).
    SetTargetFps {
        fps: u16,
    },
    /// Controlled → controller: confirms active target frame rate.
    TargetFpsApplied {
        fps: u16,
    },
    /// Controller → controlled: enable or disable virtual gamepad injection.
    SetGamepadEnabled {
        enabled: bool,
    },
    /// Controlled → controller: reports active virtual gamepad backend state.
    GamepadBackendState {
        enabled: bool,
        backend: String,
        reason: String,
    },
    /// Controller → controlled: associate a batch of outgoing file transfers so
    /// the controlled side mounts them into its system file clipboard (`CF_HDROP`)
    /// once all transfers in `transfer_ids` reach `Done`.
    ClipboardStageFiles {
        batch_id: u64,
        transfer_ids: Vec<TransferId>,
    },
    /// Controlled → controller: reports whether a staged file batch finished
    /// mounting into the controlled side's system clipboard.
    ClipboardFilesMounted {
        batch_id: u64,
        ok: bool,
        message: String,
    },
    /// Controlled → controller: reports active system cursor shape and whether
    /// the remote desktop has confined/hidden the cursor (e.g. FPS game lock).
    /// Gated on the peer's `FEATURE_CURSOR_SHAPE`.
    CursorState {
        shape: CursorShape,
        locked: bool,
    },
    /// Controlled → controller: lightweight hardware health summary of the
    /// controlled machine (`<= 160` characters), sent once after handshake.
    SystemHealth {
        summary: String,
    },
    /// Controller → controlled: switch virtual display mode (`Off`, `MatchClient`,
    /// or `ExtendSecond`) at target `width`×`height` and `refresh_hz`. Requires
    /// `permission::CONTROL` and `FEATURE_VIRTUAL_DISPLAY`.
    SetVirtualDisplay {
        mode: VirtualDisplayMode,
        width: u16,
        height: u16,
        refresh_hz: u16,
    },
    /// Controlled → controller: reports active virtual display mode, whether a
    /// local VDD driver is ready, active `display_id` and dimensions, plus an
    /// optional human-readable status or fallback message.
    VirtualDisplayState {
        mode: VirtualDisplayMode,
        driver_ready: bool,
        active_display_id: u8,
        width: u16,
        height: u16,
        message: String,
    },
    /// Controller → controlled: execute an AI Agent / CLI desktop inspection or
    /// UI Automation operation. Requires `permission::CONTROL` and
    /// `FEATURE_AGENT_CONTROL`.
    AgentRequest {
        request_id: u64,
        op: AgentOp,
    },
    /// Controlled → controller: bounded `<= 32 KiB` response slice for an
    /// [`ControlMessage::AgentRequest`], reassembled up to `<= 8 MiB` on the
    /// controller without increasing `CONTROL_MAX_LEN` (`64 KiB`).
    AgentResponseChunk {
        request_id: u64,
        ok: bool,
        offset: u32,
        total_len: u32,
        eof: bool,
        payload: Vec<u8>,
    },
    /// Bidirectional (`FEATURE_ULTRA_FILE_TRANSFER`): pause (`true`) or resume
    /// (`false`) an active single-file or folder tree transfer. Suspends
    /// inbound chunk read timeouts while paused.
    FileSetPaused {
        transfer_id: TransferId,
        paused: bool,
    },
    /// Sender → receiver (`FEATURE_ULTRA_FILE_TRANSFER`): instant-start offer
    /// for large files (`>= 64 MiB`), carrying an O(1) sampled `fast_id`
    /// (`YQFAST01`) instead of a pre-computed whole-file SHA-256.
    FileUltraOffer {
        transfer_id: TransferId,
        name: String,
        size: u64,
        fast_id: [u8; 32],
        chunk_len: u32,
        streams: u8,
    },
    /// Sender → receiver (`FEATURE_ULTRA_FILE_TRANSFER`): SHA-256 verification
    /// digest for one `16 MiB` segment of an ultra single-file transfer.
    FileSegmentVerify {
        transfer_id: TransferId,
        segment_index: u32,
        sha256: [u8; 32],
    },
    /// Sender → receiver (`FEATURE_ULTRA_FILE_TRANSFER`): zero-temp-disk
    /// resumable folder tree sync offer (`<= 250,000` entries, `<= 1 TiB`).
    FileTreeOffer {
        transfer_id: TransferId,
        root_name: String,
        total_entries: u32,
        total_bytes: u64,
    },
    /// Receiver → sender (`FEATURE_ULTRA_FILE_TRANSFER`): bounded batch
    /// (`<= 2,048` pairs/frame, `<< 64 KiB`) of `(entry_index, resume_offset)`
    /// entries the receiver still needs after local disk comparison.
    FileTreeNeedBatch {
        transfer_id: TransferId,
        items: Vec<(u32, u64)>,
        eof: bool,
    },
    /// Controller → controlled (`FEATURE_ULTRA_FILE_TRANSFER`): escalate the
    /// active clipboard `batch_id` (`> 2 GiB` or `> 2,048` truncated entries)
    /// into a resumable `FileEngine` transfer.
    ClipboardPullResumable {
        batch_id: u64,
    },
    /// Bidirectional (`FEATURE_WEBRTC_P2P`): SDP / ICE signaling message for
    /// upgrading a Web Portal session to a direct browser-to-host WebRTC P2P
    /// DataChannel (payload stays well under `CONTROL_MAX_LEN`).
    WebRtcSignal {
        session_tag: u64,
        kind: String,
        payload: String,
    },
    /// Host → opted-in controller, once after successful injection.
    FirstInputApplied,
    /// Controller → host, only with FEATURE_VIRTUAL_DISPLAY_FOLLOW and
    /// CONTROL. IDs increase strictly from a positive value per session.
    /// The target must already be the session's active virtual output.
    ResizeVirtualDisplay {
        request_id: u64,
        display_id: u8,
        width: u16,
        height: u16,
        refresh_hz: u16,
    },
    /// Host → controller. Successful resizes follow DisplaySwitched and
    /// report the actual dimensions selected by the driver.
    VirtualDisplayResized {
        request_id: u64,
        accepted: bool,
        mode: VirtualDisplayMode,
        driver_ready: bool,
        active_display_id: u8,
        width: u16,
        height: u16,
        message: String,
    },
    /// Host → opted-in controller. Echo only timestamps, never input contents.
    /// sent_ns uses the controller clock, applied_ns the host capture clock.
    InputApplied {
        sent_ns: u64,
        applied_ns: u64,
    },
    /// Controller → host. Requires FEATURE_REMOTE_POWER and a CONTROL grant.
    PowerRequest {
        action: PowerAction,
    },
    /// Host → controller. None means the OS accepted the scheduled action.
    PowerResult {
        action: PowerAction,
        error: Option<String>,
    },
}

/// Hand-written `Debug`: the derived one prints `Hello`'s 32-byte token — a
/// live secret — and `Debug` output ends up in persistent logs (also through
/// error messages that echo an unexpected reply). Every arm formats exactly
/// as the derive did; only `Hello` shows its token as `<redacted>`.
impl std::fmt::Debug for ControlMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hello {
                version,
                capabilities,
                permission,
                ..
            } => f
                .debug_struct("Hello")
                .field("version", version)
                .field("token", &"<redacted>")
                .field("capabilities", capabilities)
                .field("permission", permission)
                .finish(),
            Self::Welcome {
                version,
                display,
                codec,
                width,
                height,
                granted,
            } => f
                .debug_struct("Welcome")
                .field("version", version)
                .field("display", display)
                .field("codec", codec)
                .field("width", width)
                .field("height", height)
                .field("granted", granted)
                .finish(),
            Self::Busy => f.write_str("Busy"),
            Self::Reject { reason } => f.debug_struct("Reject").field("reason", reason).finish(),
            Self::Ping { t1 } => f.debug_struct("Ping").field("t1", t1).finish(),
            Self::Pong { t1, t2, t3 } => f
                .debug_struct("Pong")
                .field("t1", t1)
                .field("t2", t2)
                .field("t3", t3)
                .finish(),
            Self::KeyframeRequest { after_seq } => f
                .debug_struct("KeyframeRequest")
                .field("after_seq", after_seq)
                .finish(),
            Self::ReceiverReport(report) => f.debug_tuple("ReceiverReport").field(report).finish(),
            Self::SenderStats(stats) => f.debug_tuple("SenderStats").field(stats).finish(),
            Self::Authorizing => f.write_str("Authorizing"),
            Self::SetClipboardSync { enabled } => f
                .debug_struct("SetClipboardSync")
                .field("enabled", enabled)
                .finish(),
            Self::Features { flags } => f.debug_struct("Features").field("flags", flags).finish(),
            Self::DisplayList { displays } => f
                .debug_struct("DisplayList")
                .field("displays", displays)
                .finish(),
            Self::SelectDisplay { display_id } => f
                .debug_struct("SelectDisplay")
                .field("display_id", display_id)
                .finish(),
            Self::DisplaySwitched {
                display_id,
                width,
                height,
            } => f
                .debug_struct("DisplaySwitched")
                .field("display_id", display_id)
                .field("width", width)
                .field("height", height)
                .finish(),
            Self::AudioRequest { on } => f.debug_struct("AudioRequest").field("on", on).finish(),
            Self::AudioStarted { format } => f
                .debug_struct("AudioStarted")
                .field("format", format)
                .finish(),
            Self::AudioRefused { reason } => f
                .debug_struct("AudioRefused")
                .field("reason", reason)
                .finish(),
            Self::SetSpeakerMute {
                muted,
                restore_on_end,
            } => f
                .debug_struct("SetSpeakerMute")
                .field("muted", muted)
                .field("restore_on_end", restore_on_end)
                .finish(),
            Self::FileOffer {
                transfer_id,
                name,
                size,
                sha256,
                chunk_len,
                streams,
            } => f
                .debug_struct("FileOffer")
                .field("transfer_id", transfer_id)
                .field("name", name)
                .field("size", size)
                .field("sha256", sha256)
                .field("chunk_len", chunk_len)
                .field("streams", streams)
                .finish(),
            Self::FileAnswer {
                transfer_id,
                accepted,
                resume_offset,
                reason,
            } => f
                .debug_struct("FileAnswer")
                .field("transfer_id", transfer_id)
                .field("accepted", accepted)
                .field("resume_offset", resume_offset)
                .field("reason", reason)
                .finish(),
            Self::FileCancel { transfer_id } => f
                .debug_struct("FileCancel")
                .field("transfer_id", transfer_id)
                .finish(),
            Self::FileDone { transfer_id } => f
                .debug_struct("FileDone")
                .field("transfer_id", transfer_id)
                .finish(),
            Self::FileError {
                transfer_id,
                reason,
            } => f
                .debug_struct("FileError")
                .field("transfer_id", transfer_id)
                .field("reason", reason)
                .finish(),
            Self::FileBrowse { request_id, path } => f
                .debug_struct("FileBrowse")
                .field("request_id", request_id)
                .field("path", path)
                .finish(),
            Self::FileListing(listing) => f.debug_tuple("FileListing").field(listing).finish(),
            Self::FileMkdir { request_id, path } => f
                .debug_struct("FileMkdir")
                .field("request_id", request_id)
                .field("path", path)
                .finish(),
            Self::FilePull { request_id, path } => f
                .debug_struct("FilePull")
                .field("request_id", request_id)
                .field("path", path)
                .finish(),
            Self::FileOpResult { request_id, error } => f
                .debug_struct("FileOpResult")
                .field("request_id", request_id)
                .field("error", error)
                .finish(),
            Self::PasswordChallenge { salt, nonce } => f
                .debug_struct("PasswordChallenge")
                .field("salt", salt)
                .field("nonce", nonce)
                .finish(),
            Self::PasswordProof {
                client_nonce,
                proof,
            } => f
                .debug_struct("PasswordProof")
                .field("client_nonce", client_nonce)
                .field("proof", proof)
                .finish(),
            Self::StreamReport(report) => f.debug_tuple("StreamReport").field(report).finish(),
            Self::SetQualityTier { tier } => f
                .debug_struct("SetQualityTier")
                .field("tier", tier)
                .finish(),
            Self::QualityTierApplied {
                tier,
                target_bitrate_kbps,
            } => f
                .debug_struct("QualityTierApplied")
                .field("tier", tier)
                .field("target_bitrate_kbps", target_bitrate_kbps)
                .finish(),
            Self::SetPrivacyMode { enabled } => f
                .debug_struct("SetPrivacyMode")
                .field("enabled", enabled)
                .finish(),
            Self::PrivacyModeState { enabled, reason } => f
                .debug_struct("PrivacyModeState")
                .field("enabled", enabled)
                .field("reason", reason)
                .finish(),
            Self::SetVideoPaused { paused } => f
                .debug_struct("SetVideoPaused")
                .field("paused", paused)
                .finish(),
            Self::TerminalOpen {
                term_id,
                cols,
                rows,
            } => f
                .debug_struct("TerminalOpen")
                .field("term_id", term_id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::TerminalOpened { term_id, shell } => f
                .debug_struct("TerminalOpened")
                .field("term_id", term_id)
                .field("shell", shell)
                .finish(),
            Self::TerminalRefused { term_id, reason } => f
                .debug_struct("TerminalRefused")
                .field("term_id", term_id)
                .field("reason", reason)
                .finish(),
            Self::TerminalData { term_id, data } => f
                .debug_struct("TerminalData")
                .field("term_id", term_id)
                .field("data_len", &data.len())
                .finish(),
            Self::TerminalResize {
                term_id,
                cols,
                rows,
            } => f
                .debug_struct("TerminalResize")
                .field("term_id", term_id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::TerminalClose { term_id } => f
                .debug_struct("TerminalClose")
                .field("term_id", term_id)
                .finish(),
            Self::TerminalExited { term_id, exit_code } => f
                .debug_struct("TerminalExited")
                .field("term_id", term_id)
                .field("exit_code", exit_code)
                .finish(),
            Self::WolRelayRequest { mac, broadcast } => f
                .debug_struct("WolRelayRequest")
                .field("mac", mac)
                .field("broadcast", broadcast)
                .finish(),
            Self::WolRelayResult { ok, message } => f
                .debug_struct("WolRelayResult")
                .field("ok", ok)
                .field("message", message)
                .finish(),
            Self::SetColorMode { mode } => {
                f.debug_struct("SetColorMode").field("mode", mode).finish()
            }
            Self::ColorModeApplied { mode, reason } => f
                .debug_struct("ColorModeApplied")
                .field("mode", mode)
                .field("reason", reason)
                .finish(),
            Self::SetTargetFps { fps } => f.debug_struct("SetTargetFps").field("fps", fps).finish(),
            Self::TargetFpsApplied { fps } => f
                .debug_struct("TargetFpsApplied")
                .field("fps", fps)
                .finish(),
            Self::SetGamepadEnabled { enabled } => f
                .debug_struct("SetGamepadEnabled")
                .field("enabled", enabled)
                .finish(),
            Self::GamepadBackendState {
                enabled,
                backend,
                reason,
            } => f
                .debug_struct("GamepadBackendState")
                .field("enabled", enabled)
                .field("backend", backend)
                .field("reason", reason)
                .finish(),
            Self::ClipboardStageFiles {
                batch_id,
                transfer_ids,
            } => f
                .debug_struct("ClipboardStageFiles")
                .field("batch_id", batch_id)
                .field("transfer_ids", transfer_ids)
                .finish(),
            Self::ClipboardFilesMounted {
                batch_id,
                ok,
                message,
            } => f
                .debug_struct("ClipboardFilesMounted")
                .field("batch_id", batch_id)
                .field("ok", ok)
                .field("message", message)
                .finish(),
            Self::CursorState { shape, locked } => f
                .debug_struct("CursorState")
                .field("shape", shape)
                .field("locked", locked)
                .finish(),
            Self::SystemHealth { summary } => f
                .debug_struct("SystemHealth")
                .field("summary", summary)
                .finish(),
            Self::SetVirtualDisplay {
                mode,
                width,
                height,
                refresh_hz,
            } => f
                .debug_struct("SetVirtualDisplay")
                .field("mode", mode)
                .field("width", width)
                .field("height", height)
                .field("refresh_hz", refresh_hz)
                .finish(),
            Self::VirtualDisplayState {
                mode,
                driver_ready,
                active_display_id,
                width,
                height,
                message,
            } => f
                .debug_struct("VirtualDisplayState")
                .field("mode", mode)
                .field("driver_ready", driver_ready)
                .field("active_display_id", active_display_id)
                .field("width", width)
                .field("height", height)
                .field("message", message)
                .finish(),
            Self::AgentRequest { request_id, op } => f
                .debug_struct("AgentRequest")
                .field("request_id", request_id)
                .field("op", op)
                .finish(),
            Self::AgentResponseChunk {
                request_id,
                ok,
                offset,
                total_len,
                eof,
                payload,
            } => f
                .debug_struct("AgentResponseChunk")
                .field("request_id", request_id)
                .field("ok", ok)
                .field("offset", offset)
                .field("total_len", total_len)
                .field("eof", eof)
                .field("payload_len", &payload.len())
                .finish(),
            Self::ResizeVirtualDisplay {
                request_id,
                display_id,
                width,
                height,
                refresh_hz,
            } => f
                .debug_struct("ResizeVirtualDisplay")
                .field("request_id", request_id)
                .field("display_id", display_id)
                .field("width", width)
                .field("height", height)
                .field("refresh_hz", refresh_hz)
                .finish(),
            Self::VirtualDisplayResized {
                request_id,
                accepted,
                mode,
                driver_ready,
                active_display_id,
                width,
                height,
                message,
            } => f
                .debug_struct("VirtualDisplayResized")
                .field("request_id", request_id)
                .field("accepted", accepted)
                .field("mode", mode)
                .field("driver_ready", driver_ready)
                .field("active_display_id", active_display_id)
                .field("width", width)
                .field("height", height)
                .field("message", message)
                .finish(),
            Self::FileSetPaused {
                transfer_id,
                paused,
            } => f
                .debug_struct("FileSetPaused")
                .field("transfer_id", transfer_id)
                .field("paused", paused)
                .finish(),
            Self::FileUltraOffer {
                transfer_id,
                name,
                size,
                fast_id,
                chunk_len,
                streams,
            } => f
                .debug_struct("FileUltraOffer")
                .field("transfer_id", transfer_id)
                .field("name", name)
                .field("size", size)
                .field("fast_id", fast_id)
                .field("chunk_len", chunk_len)
                .field("streams", streams)
                .finish(),
            Self::FileSegmentVerify {
                transfer_id,
                segment_index,
                sha256,
            } => f
                .debug_struct("FileSegmentVerify")
                .field("transfer_id", transfer_id)
                .field("segment_index", segment_index)
                .field("sha256", sha256)
                .finish(),
            Self::FileTreeOffer {
                transfer_id,
                root_name,
                total_entries,
                total_bytes,
            } => f
                .debug_struct("FileTreeOffer")
                .field("transfer_id", transfer_id)
                .field("root_name", root_name)
                .field("total_entries", total_entries)
                .field("total_bytes", total_bytes)
                .finish(),
            Self::FileTreeNeedBatch {
                transfer_id,
                items,
                eof,
            } => f
                .debug_struct("FileTreeNeedBatch")
                .field("transfer_id", transfer_id)
                .field("items_len", &items.len())
                .field("eof", eof)
                .finish(),
            Self::ClipboardPullResumable { batch_id } => f
                .debug_struct("ClipboardPullResumable")
                .field("batch_id", batch_id)
                .finish(),
            Self::FirstInputApplied => f.write_str("FirstInputApplied"),
            Self::InputApplied { .. } => f.write_str("InputApplied"),
            Self::PowerRequest { action } => f
                .debug_struct("PowerRequest")
                .field("action", action)
                .finish(),
            Self::PowerResult { action, error } => f
                .debug_struct("PowerResult")
                .field("action", action)
                .field("accepted", &error.is_none())
                .finish(),
            Self::WebRtcSignal {
                session_tag,
                kind,
                payload,
            } => f
                .debug_struct("WebRtcSignal")
                .field("session_tag", session_tag)
                .field("kind", kind)
                .field("payload_len", &payload.len())
                .finish(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControlReadError {
    /// The body inside the length prefix is not a known message (newer peer,
    /// unknown variant number); callers skip it and keep reading.
    #[error("unknown control message")]
    Unknown,
    #[error("control frame too large")]
    TooLarge,
    #[error("the control stream is closed")]
    Closed,
    #[error("read failed: {0}")]
    Read(#[source] iroh::endpoint::ReadError),
}

pub fn encode_control(msg: &ControlMessage) -> Result<Vec<u8>, WireError> {
    let body = encode(msg)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Decodes one in-hand `[u32 little-endian length][bincode body]` control
/// frame.
///
/// Errors: a frame shorter than the length prefix, *or* a body whose size
/// differs from the prefix in either direction — truncated **or** surplus
/// bytes — maps to [`ControlReadError::Closed`]; at this layer a partial
/// frame and a frame with extra bytes are indistinguishable, and neither is
/// a decodable message. A prefix above [`CONTROL_MAX_LEN`] is
/// [`ControlReadError::TooLarge`]; a right-sized body that does not decode
/// is [`ControlReadError::Unknown`] (an unknown or newer message type).
pub fn decode_control(frame: &[u8]) -> Result<ControlMessage, ControlReadError> {
    let Some((len_bytes, body)) = frame.split_first_chunk::<4>() else {
        return Err(ControlReadError::Closed);
    };
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len > CONTROL_MAX_LEN {
        return Err(ControlReadError::TooLarge);
    }
    if body.len() != len {
        return Err(ControlReadError::Closed);
    }
    // The full body is in hand; a decode failure means an unknown message.
    decode::<CONTROL_MAX_LEN, _>(body).map_err(|_| ControlReadError::Unknown)
}

/// Reads one control frame from a receive stream.
///
/// Length prefix and body are read with `read_exact`; a stream or connection
/// that ends or is reset maps to [`ControlReadError::Closed`], anything else
/// to [`ControlReadError::Read`].
pub async fn read_control(recv: &mut RecvStream) -> Result<ControlMessage, ControlReadError> {
    let mut len_bytes = [0u8; 4];
    read_exact_or_closed(recv, &mut len_bytes).await?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len > CONTROL_MAX_LEN {
        return Err(ControlReadError::TooLarge);
    }
    let mut body = vec![0u8; len];
    read_exact_or_closed(recv, &mut body).await?;
    decode::<CONTROL_MAX_LEN, _>(&body).map_err(|_| ControlReadError::Unknown)
}

pub async fn write_control(
    send: &mut SendStream,
    msg: &ControlMessage,
) -> Result<(), iroh::endpoint::WriteError> {
    // Same stance as `write_input`: encoding a plain enum without a size
    // limit is statically infallible (pinned by
    // `every_control_message_variant_encodes_within_the_bound`), a control
    // message is droppable and a panic is not.
    let frame = match encode_control(msg) {
        Ok(frame) => frame,
        Err(err) => {
            tracing::warn!(error = %err, "encoding a control message failed; dropping it");
            return Ok(());
        }
    };
    send.write_all(&frame).await
}

pub(crate) async fn read_exact_or_closed(
    recv: &mut RecvStream,
    buf: &mut [u8],
) -> Result<(), ControlReadError> {
    match recv.read_exact(buf).await {
        Ok(()) => Ok(()),
        Err(ReadExactError::FinishedEarly(_)) => Err(ControlReadError::Closed),
        Err(ReadExactError::ReadError(ReadError::Reset(_) | ReadError::ConnectionLost(_))) => {
            Err(ControlReadError::Closed)
        }
        Err(ReadExactError::ReadError(e)) => Err(ControlReadError::Read(e)),
    }
}
