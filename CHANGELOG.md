# Changelog

All notable changes to **YQdesk** are documented in this file.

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
