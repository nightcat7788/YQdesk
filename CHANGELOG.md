# Changelog

All notable changes to **YQdesk** are documented in this file.

## 0.5.0+27 · Internal Windows build

- Desktop control waits for a usable frame. A failed texture registration retries automatically, and the user can retry a failed video receiver without closing the file browser or terminal.
- Switching displays or stream settings clears the previous frame's ready state. Reconnecting restores applicable preferences as each capability becomes available.
- Returning from a device overview preserves the selected computer when its account, directory and endpoint still match.
- File transfers track same-name pulls independently, retain directory preparation across reconnects and allow a queued download to wait for the active transfer.
- Configuration sync no longer replaces installed binaries. Component upgrades preserve the service's existing user association.

## 0.5.0+7 · RC1 week 4 · Internal Windows build

- Video delivery now counts frames within the current RTT and feedback interval, shares small encoded FEC buffers with QUIC, and accounts for packet reordering on jittery links.
- The input queue keeps the leading and latest absolute position of each movement burst while the writer is blocked. Buttons, wheel events, keys and releases stay ordered.
- Capture timestamps expire even if feedback stops. Directory snapshots share paths and rows. HUD updates can reuse the terminal history.
- Windows audio capture temporarily raises the blocking worker's scheduling priority and restores it when capture ends. The silence-to-sound test retains its 30 ms limit.
- The simulated link wakes on demand and records delivery at the inbox. The release test retains its 5 ms limit.
- Windows Setup checks the installed runner even when the selected directory differs. The lab scripts verify downgrade rejection by supported installers and check both packages across a reboot.
- Client connections remain limited to LAN and verified GNB.

## 0.5.0+6 · RC1 week 3 · Internal Windows build

- Video headers on independent QUIC streams can progress past an incomplete header. Out-of-order frames share a bounded sequence window across plain video and FEC, and an expired delta cannot invalidate a newer displayed keyframe.
- Recovery resumes with an independent frame after suppressing encoded deltas. Delivery feedback limits encoder input during sustained congestion. Plain streams allow for frames still in transit so file transfers with delayed feedback can keep video moving.
- Windows playback retains the most recent 120 trace entries for the HUD. Diagnostic receivers keep the full trace ring.
- The optional v3 UI poll carries terminal appends and scrollback trimming. Older clients and readers with a stale revision can still request a complete snapshot.
- Windows Setup reads the previous build from the installed runner for legacy registrations. It checks for downgrades before stopping the service or closing the tray. Upgrade kits cover both older versions and earlier builds of 0.5.0.
- Connections remain limited to the local network and GNB.

## 0.5.0+5 · RC1 week 2 · Internal Windows build

- Device cards distinguish available LAN and GNB addresses from the route selected after authorization. The session shows the selected route and first frame separately.
- Connection errors explain the outcome of each attempted route and offer local diagnostics, GNB configuration or a lease refresh. Refreshing does not resend credentials.
- Reconnect checks the original device and permission, preserves disabled clipboard sync and holds paused transfers for explicit resume. Lost shells require a fresh start.
- FEC sends reuse parity scratch space. Complete frames bypass background repair, and a recovered stream retains the sequence number of a missed frame for the keyframe report.
- Windows file and terminal sessions defer the desktop decoder. File progress updates use a smaller optional polling format and leave file listings and terminal history in place.

## 0.5.0+4 · RC1 week 1 · Internal Windows build

- Device cards, GNB, quick search and LAN discovery share identity, platform and authorization checks. A view-only request stays view-only through the password prompt.
- LAN addresses remain visible alongside GNB addresses. An available physical LAN can still be used when the overlay is unavailable.
- Network settings show a local timeline for the most recent outgoing connection. It separates candidate checks, selected routes, first texture submission, confirmed input and recovery.
- The app and CLI check local LAN, discovery, directory, GNB runtime and peers, and proxy conditions. The diagnostics probe does not register a device or contact a relay.

## [0.3.0] - 2026-12-28

### Added
- **HEVC (H.265) / AV1 Dynamic Codec Negotiation**: Automatic hardware encoder/decoder capability probing on Windows Media Foundation with backward-compatible H.264 fallback and preserved codec across `4:4:4 <-> 4:2:0` switches.
- **Physical NIC TUN Bypass & Relay-to-P2P Auto-Upgrade**: Windows `GetIfEntry2` physical NIC binding to bypass Clash/Mihomo/Surge TUN proxies (`direct_physical_nic`), non-blocking `8s -> 15s -> 30s` Relay-to-P2P probing (`RelayP2pUpgrader`), and Network Doctor 2.0 with TUN/Fake-IP diagnostics, Clash/Surge `DIRECT` rules, and router/proxy AI prompt builder.
- **Static Text Refinement & Input Hardening**: Post-motion multi-pass `StaticRefiner` (`160ms` wait, up to 6 passes, `< 512 B` early stop) for sharp code/text clarity; `Ctrl+V` clipboard commit barrier (`250ms` max wait); real `\r\n`/`\n` Enter scancode splitting; and Winlogon lock-screen `Caps Lock` isolation.
- **Desktop Borderless, Viewport Zoom & 3-Target File Drop**:
  - Win32 borderless immersive stream window (`SetBorderless` retaining `WS_THICKFRAME` drag-resize).
  - `100%–300%` local viewport zoom & 4-way pan with exact inverse pointer/wheel coordinate mapping.
  - 3-target OS file drag-and-drop destination selector (`远端剪贴板 Ctrl+V` / `远端下载目录` / `文件传输队列`).
- **Portrait Mobile (`< 600dp`) Snug Workspace & Crash-Safe Window Fit**:
  - `40pt` top display-switcher / `满血 (Maxxing) <-> 省流 (Data Saver)` capsule and `44pt` 5-button single-thumb bottom dock.
  - Host-side Win32 foreground window fitter (`window_fit.rs`) backed by atomic `window_fit_recovery.json` startup crash recovery.
- **Web Portal Full Upgrade & QR Quick-Connect**:
  - Web Audio s16le PCM playback (`FRAME_KIND_AUDIO` via server-side Opus decode), real Chinese IME proxy (`compositionstart/update/end`), bidirectional clipboard sync (`FRAME_KIND_CLIPBOARD`), mobile touch gestures & bottom toolbar, `?id=` URL prefill, and `FEATURE_WEBRTC_P2P` / `ControlMessage::WebRtcSignal` signaling hook with seamless HTTP/WebCodecs fallback.
  - Pure-Dart zero-dependency ISO/IEC 18004 QR Code quick-connect modal on `AssistScreen`.
- **Android Native Controller APK (`arm64-v8a`)**:
  - Cross-platform encoded-video & PCM-audio ring bridge (`android_media.rs`) and Android Kotlin `MediaCodec` -> `SurfaceTexture` -> Flutter `Texture` + low-latency `AudioTrack` engine (`YqAndroidMediaEngine.kt`).
- **Operations, Diagnostics & Release Automation**:
  - One-click redacted diagnostic ZIP bundle exporter (`Settings > 关于`, stripping all tokens, passwords, codes, share URLs, and keys).
  - Windows x64 Inno Setup 6 installer (`packaging/windows/yqdesk.iss`) and automated multi-platform GitHub Tag Release workflow (`.github/workflows/release.yml`).

### Changed
- Split oversized modules (`web_portal.rs` -> `web_portal.rs` + `web_portal_session.rs`; `yq_ffi_bridge.dart` -> `yq_ffi_bridge.dart` + `yq_ffi_bridge_mock.dart`) while keeping every Rust source file `<= 2,000` lines.
- Decoupled legacy Slint prototype (`crates/yq-app-desktop`) from Cargo `default-members` (retained opt-in via `-p yq-app-desktop`).
- Isolated `yq-ffi` unit tests' `status_root` under each test's temporary data directory to prevent mutating or racing with a live Windows `YQdeskService`.

---

## [0.2.0] - 2026-12-27

### Added
- Titanium Graphite & Warm Sandstone + Signal Amber dual-theme Flutter client (`app_flutter/`) with floating capsule rail, `Ctrl+K` quick-connect palette, magnetic floating ball HUD, and 3-drawer workbench.
- 1 TiB segmented resumable file transfer, 250k-entry zero-temp-disk folder tree sync, COM `IDataObject` virtual streaming clipboard, and bidirectional pause/resume/retry.
- MttVDD virtual display driver integration (`MatchClient` / `ExtendSecond`) with SHA-256 verified online installer and crash recovery.
- OpenGNB virtual overlay mesh (account mesh + temporary room mesh), self-hosted WebCodecs portal + 15-minute revocable read-only share links, Windows `SYSTEM` unattended service (`yq-service`), and AI Agent `yq-cli` + `IUIAutomation` background automation.
