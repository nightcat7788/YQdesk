//! Feature negotiation: the flags a side announces in
//! [`ControlMessage::Features`](super::ControlMessage::Features), and the
//! read-only view the other side keeps of them.
//!
//! One bit per optional feature. Both sides of a session send one
//! `Features` message right after the Hello/Welcome exchange, before any
//! feature's stream opens. A feature's streams never open unless the peer
//! announced the flag, and a peer that never sends `Features` at all is an
//! older build: its view reads empty and every optional feature stays off
//! on both sides.

/// This build can transfer files.
pub const FEATURE_FILE_TRANSFER: u64 = 1 << 0;
/// This build can carry audio in a session.
pub const FEATURE_AUDIO: u64 = 1 << 1;
/// This build can share and switch between several displays.
pub const FEATURE_MULTI_DISPLAY: u64 = 1 << 2;
/// This build can carry Reed-Solomon video shard redundancy (plan 3B).
pub const FEATURE_FEC: u64 = 1 << 3;
/// This build supports live video quality-tier switching (Smooth / Hd / Original).
pub const FEATURE_QUALITY_TIER: u64 = 1 << 4;
/// This build supports controlled-side privacy curtain mode.
pub const FEATURE_PRIVACY_MODE: u64 = 1 << 5;
/// This build supports encrypted remote terminal sessions.
pub const FEATURE_TERMINAL: u64 = 1 << 6;
/// This build can relay Wake-on-LAN magic packets on its local subnet.
pub const FEATURE_WOL_RELAY: u64 = 1 << 7;
/// This build supports XInput-compatible gamepad state passthrough.
pub const FEATURE_GAMEPAD: u64 = 1 << 8;
/// This build supports TCP-over-QUIC bidirectional port forwarding.
pub const FEATURE_PORT_FORWARD: u64 = 1 << 9;
/// This build supports YUV 4:4:4 true-color lossless-text mode.
pub const FEATURE_TRUE_COLOR_444: u64 = 1 << 10;
/// This build supports 60 / 120 / 144 Hz target frame-rate negotiation.
pub const FEATURE_HIGH_FPS: u64 = 1 << 11;
/// This build supports bidirectional rich clipboard sync (PNG image chunks + file lists).
pub const FEATURE_RICH_CLIPBOARD: u64 = 1 << 12;
/// This build supports 0ms local hardware cursor shape & lock-state sync.
pub const FEATURE_CURSOR_SHAPE: u64 = 1 << 13;
/// This build supports recursive `YQDIR01` folder transfer, pull, drag-drop, and clipboard sync.
pub const FEATURE_FOLDER_TRANSFER: u64 = 1 << 14;
/// This build supports adaptive virtual display resolution, headless fallback, and wireless extended display.
pub const FEATURE_VIRTUAL_DISPLAY: u64 = 1 << 15;
/// This build supports Opus frame-level forward audio redundancy (`prev` payload recovery).
pub const FEATURE_AUDIO_RED: u64 = 1 << 16;
/// This build supports zero-prestage on-demand streaming virtual file clipboard (`IDataObject` + `IStream`).
pub const FEATURE_VIRTUAL_CLIPBOARD: u64 = 1 << 17;
/// This build supports encrypted AI Agent / CLI desktop inspection and GUI automation.
pub const FEATURE_AGENT_CONTROL: u64 = 1 << 18;
/// This build supports ultra-large (`1 TiB`) fast-start segmented file transfer,
/// zero-temp-disk `250k`-entry resumable folder tree sync, bidirectional pause,
/// and resumable clipboard pull escalation.
pub const FEATURE_ULTRA_FILE_TRANSFER: u64 = 1 << 19;
/// This build supports WebRTC P2P signaling relay for browser direct-upgrade
/// sessions (gracefully falling back to HTTP/WebCodecs stream when unavailable).
pub const FEATURE_WEBRTC_P2P: u64 = 1 << 20;
/// Controller opt-in only. A host may acknowledge the first successful
/// keyboard or pointer injection without forwarding input data.
pub const FEATURE_INPUT_RECEIPT: u64 = 1 << 21;

/// Host-specific capabilities, announced after authentication only. A
/// directory label is a UI hint and never grants screen or input access.
pub const FEATURE_MAC_HOST: u64 = 1 << 22;
pub const FEATURE_MAC_SCREEN: u64 = 1 << 23;
pub const FEATURE_MAC_INPUT: u64 = 1 << 24;
pub const FEATURE_MAC_UNAVAILABLE: u64 = 1 << 25;
/// Opt-in on the controller and Windows host only. Requires virtual display
/// support and a control grant. The host never creates an output on resize.
pub const FEATURE_VIRTUAL_DISPLAY_FOLLOW: u64 = 1 << 26;
/// Controller opt-in: sampled injection times for input-to-frame telemetry.
pub const FEATURE_INPUT_ECHO: u64 = 1 << 27;
/// Opt-in by a desktop controller and a host supporting scheduled power actions.
/// This never grants access on its own.
pub const FEATURE_REMOTE_POWER: u64 = 1 << 28;

/// The features this build speaks. Every bit stays off until its own feature
/// plan turns it on — and a plan does so only once its feature works end to
/// end, never before. File transfer turned on at plan 2B's Task 8: an
/// end-to-end transfer over a loopback session, pause, cancel, the queue,
/// resume after a reconnect, the controlled side's wiring and the priority
/// on a rate-capped link all work (`tests/file_engine.rs`,
/// `tests/file_priority.rs`).
/// Audio turned on at plan 2C's Task 6: the controlled side's sender, the
/// controller's receive path, and the in-process loop over a real session
/// (clean and under 2 % loss) all work
/// (`tests/audio_loop.rs`). Multi-display turned on at plan 2C's Task 10:
/// the mixed-DPI mapping and both pipelines' rebuild paths work (the pure
/// geometry tests in the platform's `input.rs`, the app's switch wiring).
/// FEC turned on at plan 3B's Task 6: shard encoding/assembly, stripe
/// fallback, 256 uni-stream grant and in-process 2% loss recovery are wired.
pub fn our_features() -> u64 {
    FEATURE_FILE_TRANSFER
        | FEATURE_AUDIO
        | FEATURE_MULTI_DISPLAY
        | FEATURE_FEC
        | FEATURE_QUALITY_TIER
        | FEATURE_PRIVACY_MODE
        | FEATURE_TERMINAL
        | FEATURE_WOL_RELAY
        | FEATURE_GAMEPAD
        | FEATURE_PORT_FORWARD
        | FEATURE_TRUE_COLOR_444
        | FEATURE_HIGH_FPS
        | FEATURE_RICH_CLIPBOARD
        | FEATURE_CURSOR_SHAPE
        | FEATURE_FOLDER_TRANSFER
        | FEATURE_VIRTUAL_DISPLAY
        | FEATURE_AUDIO_RED
        | FEATURE_VIRTUAL_CLIPBOARD
        | FEATURE_AGENT_CONTROL
        | FEATURE_ULTRA_FILE_TRANSFER
        | FEATURE_WEBRTC_P2P
}

/// Read-only view of the flags a peer announced in its `Features` message;
/// empty for a peer that sent none (an older build).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerFeatures(u64);

impl PeerFeatures {
    /// Wraps the bits a peer announced. Crate-internal: a caller outside
    /// reads a peer's announcement through a session's `peer_features`.
    pub(crate) fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Whether the peer announced every bit of `flag` — a single `FEATURE_*`
    /// bit, or several ORed together.
    pub fn has(&self, flag: u64) -> bool {
        self.0 & flag == flag
    }

    /// Whether the peer announced nothing at all — an older build, or one
    /// that speaks no optional feature. Every optional feature stays off.
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    /// The raw announced bits, for logs and diagnostics.
    pub fn bits(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_host_permissions_require_an_explicit_announcement() {
        let mac =
            FEATURE_MAC_HOST | FEATURE_MAC_SCREEN | FEATURE_MAC_INPUT | FEATURE_MAC_UNAVAILABLE;
        assert_eq!(mac.count_ones(), 4);
        assert_eq!(mac & (our_features() | FEATURE_INPUT_RECEIPT), 0);
        let view = PeerFeatures::from_bits(FEATURE_MAC_HOST | FEATURE_MAC_SCREEN);
        assert!(view.has(FEATURE_MAC_HOST | FEATURE_MAC_SCREEN));
        assert!(!view.has(FEATURE_MAC_INPUT));
        assert!(!view.has(FEATURE_MAC_UNAVAILABLE));
    }

    #[test]
    fn has_reads_single_bits_and_combinations() {
        let peer = PeerFeatures::from_bits(FEATURE_FILE_TRANSFER | FEATURE_MULTI_DISPLAY);
        assert!(peer.has(FEATURE_FILE_TRANSFER));
        assert!(peer.has(FEATURE_MULTI_DISPLAY));
        assert!(!peer.has(FEATURE_AUDIO));
        assert!(peer.has(FEATURE_FILE_TRANSFER | FEATURE_MULTI_DISPLAY));
        assert!(!peer.has(FEATURE_FILE_TRANSFER | FEATURE_AUDIO));
        // The zero flag is trivially present: it asks for nothing.
        assert!(peer.has(0));
    }

    #[test]
    fn empty_reads_only_the_all_zero_view() {
        assert!(PeerFeatures::from_bits(0).is_empty());
        assert!(!PeerFeatures::from_bits(FEATURE_AUDIO).is_empty());
    }

    #[test]
    fn bits_round_trip_and_the_view_is_value_semantics() {
        let peer = PeerFeatures::from_bits(u64::MAX);
        assert_eq!(peer.bits(), u64::MAX);
        assert!(peer.has(FEATURE_FILE_TRANSFER | FEATURE_AUDIO | FEATURE_MULTI_DISPLAY));
        // Copy semantics: a copy keeps the bits.
        let copy = peer;
        assert_eq!(copy, peer);
    }
}
