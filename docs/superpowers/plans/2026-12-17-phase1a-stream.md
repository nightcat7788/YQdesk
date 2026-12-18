# 第 1 步计划 A：看得见（Windows 对 Windows 串流的最小闭环）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在同一台开发机上，让"被控端进程把桌面经抓屏、硬编、iroh、硬解、上屏串流给主控端进程"这条真实链路跑通并量出延迟：1080p60 画面延迟中位数 ≤ 20ms、首帧 ≤ 150ms，命令可复现。

**Architecture:** 产品代码从零放在 `crates/`；第 0 步的 `spikes/` 只作移植来源，不再修改。`yq-core` 放协议、连接票据、会话、时钟同步、媒体收发管线和平台接口，不含任何界面或 Windows 依赖。`yq-platform-windows` 把第 0 步验证过的 D3D11 设备、DXGI/WGC 抓屏、颜色转换、Media Foundation 编解码和共享句柄上屏移植到这些接口后面。`yq-bench` 用两个真实进程跑测量并出报告；`yq-app-desktop` 给出最小界面（被控端显示票据，主控端显示画面和统计浮层）。

**Tech Stack:** Rust stable（MSVC，2024 版）；`iroh` 1.7（QUIC，tokio）；`serde` + `bincode` 2；`windows` 0.101（D3D11、DXGI、Media Foundation）；`slint` ~1.19（`unstable-wgpu-30`）及其自带的 wgpu 30.0.2 / wgpu-hal；`tracing`、`thiserror`、`clap` 4。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。第 8 节"1. Windows 对 Windows"一行是本计划的直接依据；数字前提来自 `docs/spikes/2026-12-16-phase0-results.md` 顶部的总结。

## 第 1 步总览：拆成三个顺序计划

第 1 步以周计，含五个互相依赖的子系统。一份写到底的大计划会把后半段的接口和数字提前写死（第 0 步的计划就因此在 PSNR 常数、`--release`、API 名称上返工过）。所以拆成三个计划，每个计划结束时都有能运行、能测的软件，后一个计划按前一个的实测结果定稿。

| 计划 | 内容 | 结束时达到 | 对应第 8 节出口条件 |
|---|---|---|---|
| **A 看得见**（本计划） | 工作区骨架、协议、票据、会话、时钟同步、收发管线、Windows 媒体移植、`yq-bench` 串流场景、最小界面 | 两个进程串流 1080p60，延迟和首帧有脚本可复现 | 1080p60 画面延迟 ≤ 20ms；首帧 ≤ 150ms |
| **B 控得了**（A 合入后细化） | 输入协议；被控端 `SendInput` 注入；主控端采集（Slint 指针事件 + Raw Input 扫描码）；剪贴板文字双向同步；串流窗口工具栏、被控端连接提示（只看/可控制、同意/拒绝）、统计面板；私钥落盘；公钥变化的告警界面；`yq-bench click` 自动量操作手感 | 能看能控，操作手感有脚本可复现 | 操作手感 ≤ 40ms |
| **C 弱网与收尾**（B 合入后细化） | 进程内损伤代理（固定种子的丢包/抖动/限速）；2% 丢包下的迟到作废与按需关键帧验证；码率/画质自适应 v1；4K 合成源全链；`yq-bench` 完整化与回归阈值；CI 工作流与本地检查；协议解析的模糊测试；`yq-core` 跨目标 `cargo check`；结果文档与设计文档回写 | 第 1 步出口条件全部有数，或标明"未验证"及原因 | 4K60 ≤ 35ms（合成源）；2% 丢包下不出现跨帧阻塞 |

本计划只覆盖 A。B、C 的逐步细节等 A 的数字出来再写。

## Global Constraints

- 工具链：Rust stable，目标 `x86_64-pc-windows-msvc`，2024 版。不用 GNU 工具链。
- 最低系统：Windows 10 2004 及以上（64 位）。
- 依赖许可：只引入允许闭源使用的依赖。`slint` 走免版税许可选项，特性集照抄 `spikes/media-loop/Cargo.toml`。不引入 GPL 依赖。
- `yq-core` 不得依赖 `windows`、`slint`、wgpu 或任何界面库，只依赖 `iroh`、`tokio`、`serde`、`bincode` 等纯 Rust 库。平台差异全部在 `yq_core::platform` 的接口后面，由 `yq-platform-windows` 实现。
- 产品代码（`crates/*`）clippy 零警告；第 0 步 `spikes/` 的既有警告不在本计划范围。
- 单个文件不超过 2000 行。
- 日志用 `tracing`；协议、票据、会话、管线的错误用 `thiserror` 的类型化错误；应用和基准工具的顶层运行函数把原因汇总成 `String` 返回，是明示的例外；网络和解析路径上不写 `unwrap`/`expect`。
- 协议：枚举只追加不改动；未知的流类型和未知的控制消息必须跳过而不是断开连接；序列化结果有固定的比对文件。
- 时间戳：进程内一律 `yq_core::clock::monotonic_ns()`（纳秒，进程起点）；跨进程用 Ping/Pong 估出的时钟偏差换算。
- GPU 计时：取时间戳之前必须等 GPU 做完（移植 `spikes/media-loop/src/gpu_wait.rs` 的 `gpu_flush_and_wait`），否则数字偏小。
- 测试是交付物：每个任务先写失败的测试再实现。需要显卡或桌面会话的测试标 `#[ignore = "需要桌面会话和显卡"]`，在解锁的桌面上用 `cargo test -p <crate> -- --ignored` 跑；其余测试不加参数就能过。
- 性能数字只在 release 构建、安静窗口下采（60 秒内 `tasklist` 里没有 `cargo.exe`/`rustc.exe`/`media-loop*.exe`/`iroh-probe.exe`/`yq-bench.exe`/`yq-app-desktop.exe`），直接运行 `target\release\yq-bench.exe`；45 分钟等不到安静窗口就照测，并在报告里写 `measured under concurrent load`。报告存进 `docs/bench/reports/`。
- 同机回环不是网络：所有报告的 `network_label` 都是 `loopback`，不得当作网络性能。
- 验证不了的标"未验证"，不猜，写明原因（缺第二台电脑、缺 4K 屏、缺外部拍摄）。
- 提交：在分支 `phase1a-stream` 上本地提交，不推送。并行任务各用一个 `.worktrees/<任务名>` 工作树和分支 `phase1a-<任务名>`，由控制者合入 `phase1a-stream`；并入 `main` 前先问用户。
- `spikes/` 下的代码不再修改；`crates/` 不得依赖 `spike-common`。
- 开发机现状（设计文档第 4 节）：只有 Intel 核显、一块 60Hz 的 3072×1920 屏、没有第二台电脑。HEVC 解码在本机不可用，全链对照一律用 H.264。

## Review Focus

1. **两端的时钟原点不同。** 画面延迟若直接拿两端的纳秒数相减，会得到巨大的正数或负数。Task 4 的 `glass_to_glass_uses_the_offset`、Task 11 的 `clock_offset_stays_stable` 钉住它。
2. **一帧被主控端 `stop()` 之后，被控端还在往里写。** 发送端必须干净地放弃这一帧，不能卡住管线。Task 10 的 `late_frame_is_stopped_and_counted`、Task 11 的 `stopped_writer_finishes_cleanly` 钉住它。
3. **解码慢时旧帧在接收端排队。** 延迟会随时间累积，而不是丢掉旧帧。Task 10 的 `slow_decoder_never_queues_more_than_one_frame` 钉住它。
4. **第二个主控端，或者令牌不对的连接。** 必须分别回"正忙"和"拒绝"，且不影响正在进行的那条会话。Task 6 的 `busy_when_flag_set`、`bad_token_gets_reject`，Task 7 的 `second_controller_is_told_busy` 钉住它。
5. **画面静止时抓屏不出帧。** 发送端不能空转烧 CPU，也不能卡死；画面一动就要立刻出帧。Task 9 的 `static_screen_does_not_spin_or_stall`、Task 12 移植的 `dxgi_returns_none_on_static_screen` 钉住它。

## 文件结构

```
Cargo.toml                              工作区：crates/* 与 spikes/*；默认成员只有 crates/*
crates/
  yq-core/
    src/lib.rs
    src/protocol/{mod,wire,control,frame,stream}.rs   协议消息、帧头、流类型、冻结格式
    src/ticket.rs                                      连接票据
    src/clock.rs  src/stats.rs                         时钟偏差估计、分位数统计
    src/pin.rs                                         主控端记住的被控端公钥
    src/transport/{mod,endpoint,controlled,controller}.rs  端点、被控端会话、主控端会话
    src/platform.rs                                    平台媒体接口
    src/media/{mod,slot,send,recv}.rs                  最新项槽、发送管线、接收管线
    src/testutil.rs                                    假平台（仅测试和 testutil 特性）
  yq-platform-windows/
    src/{gpu,gpu_wait,color,texture}.rs                D3D11 设备、GPU 等待、颜色转换、纹理包装
    src/{capture_dxgi,capture_wgc}.rs                  抓屏
    src/{encoder,decoder,imgutil}.rs                   Media Foundation 编解码、PSNR
    src/{present,slint_ui,dpi}.rs                      上屏、界面线程辅助、DPI 感知
    src/media.rs                                       被控端/主控端的媒体装配
  yq-bench/
    src/{lib,main,report,stream,first_frame,controlled,controller,scene,capture_exclude,quiet_window}.rs
  yq-app-desktop/
    build.rs
    ui/{main_window,stream_window}.slint
    src/{lib,main,ui,controlled,controller,paths}.rs
docs/bench/reports/                     基准报告 JSON
docs/bench/phase1a-results.md           计划 A 的结果与结论
tools/check.ps1                         fmt、clippy、测试的一键检查
tools/run-phase1a-bench.ps1             安静窗口检查 + 基准命令
tools/cover-screen.ps1                  静止画面测试用的全屏遮盖窗口
```

## 并行分组

- Task 1 先做完（工作区骨架），之后按批同时开工：
  - 第一批：Task 2、Task 4（只共用 `lib.rs`）。
  - 第二批：Task 3、Task 5（都在 Task 2 之后；Task 3 要用 Task 2 的 `encode`/`decode`）。
  - 第三批：Task 6、Task 8（Task 6 在 5 之后；Task 8 在 2、4、5 之后，并且和 Task 5 都改 `crates/yq-core/Cargo.toml`，不能同批）。
  - Task 7 在 2–6 之后。Task 9 在 7、8 之后；Task 10 在 9 之后（要用它的 `connected_pair`、`NoRuntime`，也都往 `media/mod.rs` 加一行）；Task 11 在 10 之后。
- Task 12、13、14 是 Windows 平台移植，只依赖 Task 8 的接口，可以和 Task 7–11 同时开工；13 在 12 之后，14 在 13 之后。
- Task 15 在 9、10、13、14 之后；16 在 15 之后；17 在 16 之后；18 最后。
- 文件归属：每个任务只改自己列出的文件。`crates/yq-core/src/lib.rs` 的模块声明会被多个核心任务各加一行，按字母序插入；合并时由控制者取排序后的并集。

### 测试约定

- 单元测试写在模块里；集成测试放 `crates/<crate>/tests/`。
- 用到真实 iroh 的集成测试都在一个 tokio 运行时里建两个端点（`bind = Some("127.0.0.1:0")`、`RelayOpt::Disabled`），不触网、不需要显卡。
- 公共测试辅助放 `crates/yq-core/tests/common/mod.rs`（`build_pair()` 返回被控端和主控端两个 `NodeEndpoint`），各测试文件用 `mod common;` 引入。
- 要用时钟偏差（画面延迟）的测试，连接后先调 `yq_core::testutil::settle_clock(&session)`（Task 9 起提供；Task 7 里直接循环发 Ping），不要靠睡眠去等后台每秒一次的 Ping。

---

### Task 1: 工作区骨架

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/yq-core/{Cargo.toml,src/lib.rs}`、`crates/yq-platform-windows/{Cargo.toml,src/lib.rs}`、`crates/yq-bench/{Cargo.toml,src/main.rs}`、`crates/yq-app-desktop/{Cargo.toml,src/main.rs}`、`tools/check.ps1`

**Interfaces:**
- Consumes: 无。
- Produces: 四个能编译的 crate 和一组工作区依赖。后面的任务一律写 `iroh.workspace = true` 这种形式。`[workspace.dependencies]` 的版本：`iroh = "1.7"`、`tokio = { version = "1", features = ["macros", "rt-multi-thread", "time", "sync", "fs"] }`、`serde = { version = "1", features = ["derive"] }`、`serde_json = "1"`、`bincode = { version = "2", features = ["serde"] }`（`bincode::serde` 模块在这个特性后面，默认不开）、`thiserror = "2"`、`tracing = "0.1"`、`tracing-subscriber = { version = "0.3", features = ["env-filter"] }`、`clap = { version = "4", features = ["derive"] }`、`base64 = "0.22"`、`getrandom = "0.2"`、`pollster = "0.4"`、`tempfile = "3"`、`yq-core = { path = "crates/yq-core" }`、`yq-platform-windows = { path = "crates/yq-platform-windows" }`。`slint`、`windows`、`windows-d3d12` 三项照抄 `spikes/media-loop/Cargo.toml` 的写法，特性一个不改。

- [ ] **Step 1: 建分支**

Run: `git checkout -b phase1a-stream`
Expected: 从 `main`（`f43642c`）切出，工作区干净。

- [ ] **Step 2: 改根 `Cargo.toml`**

`members = ["crates/*", "spikes/*"]`；加 `default-members = ["crates/yq-core", "crates/yq-platform-windows", "crates/yq-bench", "crates/yq-app-desktop"]`；加 **Interfaces** 里的 `[workspace.dependencies]`。保留 `resolver = "3"` 和 `[workspace.package] edition = "2024"`。

- [ ] **Step 3: 建四个 crate**

- `yq-core`：依赖 `iroh`、`tokio`、`serde`、`serde_json`、`bincode`、`thiserror`、`tracing`、`base64`、`getrandom`（`serde_json` 是正式依赖：公钥固定记录和票据都用它）；开发依赖 `tracing-subscriber`；特性 `testutil = []`。`src/lib.rs` 只有一句模块文档。
- `yq-platform-windows`：依赖 `yq-core`（`workspace = true`）、`windows`、`windows-d3d12`、`slint`、`pollster`、`tracing`；构建依赖 `slint-build`。非 Windows 目标上编译成空 crate：`src/lib.rs` 里每个模块声明都包在 `#[cfg(windows)]` 里（本任务先只放模块文档）。
- `yq-bench`、`yq-app-desktop`：依赖 `yq-core`、`yq-platform-windows`、`clap`、`tokio`、`tracing`、`tracing-subscriber`；`src/main.rs` 只打印 `<crate 名> <版本>`。

- [ ] **Step 4: 写 `tools/check.ps1`**

依次运行，任一步失败就以非 0 退出并打印是哪一步：
1. `cargo fmt --all -- --check`
2. `cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings`
3. `cargo test --workspace`

- [ ] **Step 5: 验证**

Run: `cargo build --workspace && cargo test --workspace && cargo test`
Expected: 构建成功；第 0 步的 57 个测试仍然通过；不带 `--workspace` 的 `cargo test` 只跑默认成员。

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock crates tools/check.ps1
git commit -m "chore: workspace skeleton for the phase 1 crates"
```

---

### Task 2: 协议

把线上格式一次定死：帧头是手工定长的 27 字节；控制消息是"长度 + 正文"的帧，正文用 `bincode` 2（小端、定长整数）。

**Files:**
- Create: `crates/yq-core/src/protocol/{mod.rs,wire.rs,control.rs,frame.rs,stream.rs}`、`crates/yq-core/tests/{protocol_snapshots.rs,protocol_compat.rs}`、`crates/yq-core/tests/snapshots/{hello_v1.bin,welcome_v1.bin,receiver_report_v1.bin}`
- Modify: `crates/yq-core/src/lib.rs`（加 `pub mod protocol;`）

**Interfaces:**
- Consumes: 无。
- Produces（都在 `yq_core::protocol` 下）:
  - `pub const ALPN: &[u8] = b"yqdesk/1";`、`pub const PROTOCOL_VERSION: u16 = 1;`、`pub const FRAME_HEADER_LEN: usize = 27;`、`pub const CONTROL_MAX_LEN: usize = 64 * 1024;`
  - `pub fn wire_config() -> impl bincode::config::Config`：`bincode::config::standard().with_fixed_int_encoding().with_little_endian()`
  - `pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError>`、`pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError>`、`#[derive(Debug, thiserror::Error)] pub enum WireError { #[error("encode: {0}")] Encode(#[source] bincode::error::EncodeError), #[error("decode: {0}")] Decode(#[source] bincode::error::DecodeError) }`
  - `pub enum StreamKind: u8 { Video = 1, Input = 2, Clipboard = 3 }`（只追加）
  - `pub enum Codec { H264 = 0, Hevc = 1, Av1 = 2 }`（只追加），`impl Codec { pub fn as_u8(self) -> u8; pub fn from_u8(v: u8) -> Option<Codec> }`
  - `pub mod permission { pub const VIEW: u8 = 0; pub const CONTROL: u8 = 1; }`
  - `pub struct Capabilities { pub codecs: Vec<u8>, pub max_width: u16, pub max_height: u16 }`
  - `pub struct DisplayInfo { pub display_id: u8, pub width: u16, pub height: u16 }`
  - `pub const FLAG_KEYFRAME: u8 = 1;`
  - `pub struct FrameHeader { pub seq: u64, pub capture_ns: u64, pub codec: u8, pub flags: u8, pub display_id: u8, pub width: u16, pub height: u16, pub payload_len: u32 }`，`impl FrameHeader { pub fn is_keyframe(&self) -> bool; pub fn encode(&self) -> [u8; FRAME_HEADER_LEN]; pub fn decode(bytes: &[u8; FRAME_HEADER_LEN]) -> Result<FrameHeader, WireError>; }`
  - `pub enum RejectReason { BadToken, Version, Unauthorized, Internal, NoCommonCodec }`（只追加）
  - `pub struct ReceiverReport { pub received: u64, pub decoded: u64, pub dropped_stale: u64, pub late: u64, pub last_decoded_seq: u64 }`（派生 `Default`）
  - `pub struct SenderStats { pub target_bitrate_kbps: u32, pub encode_us_p50: u32, pub queue_us_p50: u32, pub sent_fps: f32, pub dropped_unsent: u64, pub uni_open_waits: u64 }`
  - `pub enum ControlMessage { Hello { version: u16, token: [u8; 32], capabilities: Capabilities, permission: u8 }, Welcome { version: u16, display: DisplayInfo, codec: u8, width: u16, height: u16 }, Busy, Reject { reason: RejectReason }, Ping { t1: u64 }, Pong { t1: u64, t2: u64, t3: u64 }, KeyframeRequest { after_seq: u64 }, ReceiverReport(ReceiverReport), SenderStats(SenderStats) }`（只追加）
  - `pub fn encode_control(msg: &ControlMessage) -> Result<Vec<u8>, WireError>`：`[u32 小端长度][正文]`
  - `pub fn decode_control(frame: &[u8]) -> Result<ControlMessage, ControlReadError>`、`pub async fn read_control(recv: &mut RecvStream) -> Result<ControlMessage, ControlReadError>`、`pub async fn write_control(send: &mut SendStream, msg: &ControlMessage) -> Result<(), iroh::endpoint::WriteError>`
  - `#[derive(Debug, thiserror::Error)] pub enum ControlReadError { #[error("unknown control message")] Unknown, #[error("control frame too large")] TooLarge, #[error("the control stream is closed")] Closed, #[error("read failed: {0}")] Read(#[source] iroh::endpoint::ReadError) }`。`Unknown` 表示长度前缀内的正文解不出已知消息（对方版本更新、变体号不认识），调用方跳过它继续读。
- `RecvStream`、`SendStream` 是 `iroh::endpoint::{RecvStream, SendStream}`。所有公开的消息类型派生 `Clone, Debug, PartialEq, Serialize, Deserialize`；`Capabilities`、`DisplayInfo`、`ReceiverReport`、`FrameHeader` 另加 `Eq`（`SenderStats` 有 `f32`，含它的 `ControlMessage` 也一样，派生不了 `Eq`）。

- [ ] **Step 1: 写冻结帧头的失败测试**

`crates/yq-core/tests/protocol_snapshots.rs`：

```rust
use yq_core::protocol::{FrameHeader, FLAG_KEYFRAME};

#[test]
fn frame_header_layout_is_frozen() {
    let h = FrameHeader {
        seq: 1, capture_ns: 2, codec: 0, flags: FLAG_KEYFRAME,
        display_id: 0, width: 1920, height: 1080, payload_len: 65536,
    };
    // 手写的小端布局：这就是线上格式，改它就是改协议。
    let expected: [u8; 27] = [
        1, 0, 0, 0, 0, 0, 0, 0, // seq
        2, 0, 0, 0, 0, 0, 0, 0, // capture_ns
        0,    // codec
        1,    // flags
        0,    // display_id
        0x80, 0x07, // width
        0x38, 0x04, // height
        0, 0, 1, 0, // payload_len
    ];
    assert_eq!(h.encode(), expected);
    assert_eq!(FrameHeader::decode(&expected).unwrap(), h);
}
```

同一个文件里写 `control_messages_match_their_snapshots`：三个用例（Hello：version 1、token 全 7、`Capabilities { codecs: vec![0], max_width: 3840, max_height: 2160 }`、permission VIEW；Welcome：version 1、`DisplayInfo { display_id: 0, width: 1920, height: 1080 }`、codec 0、1920×1080；`ReceiverReport(ReceiverReport { received: 10, decoded: 9, dropped_stale: 1, late: 0, last_decoded_seq: 9 })`），每个把 `encode_control` 的结果和 `tests/snapshots/<名>.bin` 逐字节比较。环境变量 `YQ_BLESS=1` 时改为写入文件。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test protocol_snapshots`
Expected: 编译失败，`FrameHeader` 未找到。

- [ ] **Step 3: 写兼容性测试**

`crates/yq-core/tests/protocol_compat.rs`：

```rust
use yq_core::protocol::*;

#[test]
fn unknown_control_message_is_skipped() {
    // 变体号 99 不存在；长度前缀保证后面的消息仍然对得上。
    let mut frame = 4u32.to_le_bytes().to_vec();
    frame.extend_from_slice(&99u32.to_le_bytes());
    assert!(matches!(decode_control(&frame), Err(ControlReadError::Unknown)));
}

#[test]
fn control_frame_length_is_bounded() {
    let frame = ((CONTROL_MAX_LEN + 1) as u32).to_le_bytes();
    assert!(matches!(decode_control(&frame), Err(ControlReadError::TooLarge)));
}

#[test]
fn truncated_control_frame_is_rejected() {
    let msg = ControlMessage::Busy;
    let mut frame = encode_control(&msg).unwrap();
    assert_eq!(decode_control(&frame).unwrap(), msg);
    frame.pop();
    assert!(decode_control(&frame).is_err());
}

#[test]
fn enum_values_are_stable() {
    assert_eq!(StreamKind::Video as u8, 1);
    assert_eq!(StreamKind::Input as u8, 2);
    assert_eq!(StreamKind::Clipboard as u8, 3);
    assert_eq!((Codec::H264 as u8, Codec::Hevc as u8, Codec::Av1 as u8), (0, 1, 2));
    assert_eq!(Codec::from_u8(1), Some(Codec::Hevc));
    assert_eq!(Codec::from_u8(9), None);
    // 定长整数下，RejectReason 的变体号是一个 u32
    assert_eq!(encode(&RejectReason::BadToken).unwrap(), vec![0, 0, 0, 0]);
    assert_eq!(encode(&RejectReason::Internal).unwrap(), vec![3, 0, 0, 0]);
    assert_eq!(encode(&RejectReason::NoCommonCodec).unwrap(), vec![4, 0, 0, 0]);
}

#[test]
fn keyframe_flag_round_trips() {
    let mut h = FrameHeader { seq: 9, capture_ns: 10, codec: 0, flags: 0, display_id: 1, width: 2560, height: 1440, payload_len: 3 };
    assert!(!h.is_keyframe());
    h.flags |= FLAG_KEYFRAME;
    assert!(FrameHeader::decode(&h.encode()).unwrap().is_keyframe());
}
```

- [ ] **Step 4: 实现**

- `wire.rs`：`wire_config`、`encode`、`decode`、`WireError`。
- `frame.rs`：`FrameHeader`。`encode` 调 `encode(self)` 并断言长度正好 27；`decode` 调 `decode` 并要求字节数正好 27。
- `control.rs`：`ControlMessage` 及三个读写函数。`read_control` 先 `read_exact` 4 字节长度，超过 `CONTROL_MAX_LEN` 返回 `TooLarge`，再读正文并解码；解码失败一律返回 `Unknown`。
- `stream.rs`：`ALPN`、`PROTOCOL_VERSION`、`StreamKind`、`Codec`、`permission`。
- `mod.rs`：重新导出全部公开项。

- [ ] **Step 5: 生成比对文件并验证**

Run: `YQ_BLESS=1 cargo test -p yq-core --test protocol_snapshots && cargo test -p yq-core --test protocol_snapshots --test protocol_compat`
Expected: 三个 `.bin` 出现在 `crates/yq-core/tests/snapshots/`，第二次运行全部 PASS。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): protocol messages, frame header and frozen snapshots"
```

---

### Task 3: 连接票据

**Files:**
- Create: `crates/yq-core/src/ticket.rs`、`crates/yq-core/tests/ticket.rs`
- Modify: `crates/yq-core/src/lib.rs`（加 `pub mod ticket;`）

**Interfaces:**
- Consumes: Task 2 的 `encode`/`decode`。
- Produces（`yq_core::ticket`）:
  - `pub const TICKET_PREFIX: &str = "YQ1.";`、`pub const TICKET_TTL: Duration = Duration::from_secs(600);`
  - `pub struct Ticket { pub version: u16, pub addr: EndpointAddr, pub token: [u8; 32], pub expires_unix_ms: u64 }`（`Clone, Debug, PartialEq, Serialize, Deserialize`）
  - `pub fn generate_token() -> Result<[u8; 32], TicketError>;`
  - `pub fn new_ticket(addr: EndpointAddr, token: [u8; 32], ttl: Duration) -> Result<Ticket, TicketError>;`
  - `impl Ticket { pub fn encode_to_string(&self) -> String; pub fn decode_from_string(s: &str) -> Result<Ticket, TicketError>; pub fn is_expired(&self, now_unix_ms: u64) -> bool }`
  - `pub enum TicketError { Prefix, Base64(#[source] base64::DecodeError), Decode(#[source] bincode::error::DecodeError), Encode(#[source] bincode::error::EncodeError), Version(u16), Clock }`（`thiserror::Error`）
- 文本格式：`"YQ1."` + URL 安全、无填充的 base64（`base64::engine::general_purpose::URL_SAFE_NO_PAD`）+ `encode(&Ticket)`。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/ticket.rs`：

```rust
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use iroh::{EndpointAddr, SecretKey, TransportAddr};
use yq_core::ticket::*;

fn sample_addr() -> EndpointAddr {
    EndpointAddr::from_parts(
        SecretKey::generate().public(),
        [TransportAddr::Ip("127.0.0.1:5000".parse().unwrap())],
    )
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

#[test]
fn roundtrip_preserves_every_field() {
    let ticket = new_ticket(sample_addr(), [5u8; 32], TICKET_TTL).unwrap();
    let back = Ticket::decode_from_string(&ticket.encode_to_string()).unwrap();
    assert_eq!(back, ticket);
}

#[test]
fn prefix_is_required() {
    assert!(matches!(Ticket::decode_from_string("ABCD"), Err(TicketError::Prefix)));
}

#[test]
fn garbage_is_rejected() {
    assert!(Ticket::decode_from_string("YQ1.%%%%").is_err());
}

#[test]
fn expiry_is_detected() {
    let before = unix_ms();
    let ticket = new_ticket(sample_addr(), [0u8; 32], TICKET_TTL).unwrap();
    assert!(ticket.expires_unix_ms >= before + TICKET_TTL.as_millis() as u64);
    assert!(!ticket.is_expired(before + 599_000));
    assert!(ticket.is_expired(before + 601_000));
}

#[test]
fn token_is_32_random_bytes() {
    assert_ne!(generate_token().unwrap(), generate_token().unwrap());
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test ticket`
Expected: 编译失败，`ticket` 模块未找到。

- [ ] **Step 3: 实现**

- `new_ticket`：`expires_unix_ms` = 生成时的 Unix 毫秒 + `ttl` 的毫秒数；系统时间早于 1970 年时返回 `Clock`。
- `decode_from_string`：依次检查前缀（`Prefix`）、base64、`decode`、`version == 1`（否则 `Version(v)`）。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test ticket`
Expected: 5 个测试全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): connection ticket"
```

---

### Task 4: 时钟与统计

**Files:**
- Create: `crates/yq-core/src/clock.rs`、`crates/yq-core/src/stats.rs`、`crates/yq-core/tests/clock.rs`
- Modify: `crates/yq-core/src/lib.rs`（加 `pub mod clock;`、`pub mod stats;`）

**Interfaces:**
- Consumes: 无。
- Produces（`yq_core::clock`）:
  - `pub fn monotonic_ns() -> u64`：离进程起点的纳秒数，内部是一个 `OnceLock<Instant>`。
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct ClockSample { pub offset_ns: i64, pub rtt_ns: u64 }`
  - `pub fn estimate_offset(t1: u64, t2: u64, t3: u64, t4: u64) -> Result<ClockSample, ClockError>`。t1、t4 是主控端时钟（发出 Ping、收到 Pong），t2、t3 是被控端时钟（收到 Ping、发出 Pong）。`offset_ns` = 被控端时钟 − 主控端时钟。
  - `#[derive(Debug, thiserror::Error)] #[error("timestamps are not consistent with a clock exchange")] pub struct ClockError;`
  - `#[derive(Debug, Default)] pub struct ClockSync`，最多保留最近 8 个样本。
  - `impl ClockSync { pub fn update(&mut self, sample: ClockSample); pub fn offset_ns(&self) -> Option<i64>; pub fn rtt_ns(&self) -> Option<u64>; pub fn controlled_to_controller_ns(&self, controlled_ns: u64) -> Option<i64>; pub fn glass_to_glass_ns(&self, capture_ns: u64, render_done_ns: u64) -> Option<i64>; }`（`offset_ns` 取中位数，`rtt_ns` 取最小值）
- Produces（`yq_core::stats`）: 把 `spikes/common/src/stats.rs` 原样移植过来，签名不变：`Samples::{new, push, len, is_empty, percentile(p: f64) -> Option<f64>, mean() -> Option<f64>, max() -> Option<f64>}`、`StageStat::new(name: &str, unit: &str, samples: &Samples) -> StageStat`。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/clock.rs`：

```rust
use yq_core::clock::*;

#[test]
fn zero_delay_gives_the_clock_difference() {
    // 被控端时钟比主控端快 5000ns
    let s = estimate_offset(1000, 6000, 6000, 1000).unwrap();
    assert_eq!(s, ClockSample { offset_ns: 5000, rtt_ns: 0 });
}

#[test]
fn delay_asymmetry_biases_only_half_the_difference() {
    // 上行 300ns、下行 200ns、被控端处理 100ns，真实偏差 5000ns
    let s = estimate_offset(1000, 6300, 6400, 1600).unwrap();
    assert_eq!(s.offset_ns, 5050);
    assert_eq!(s.rtt_ns, 500);
}

#[test]
fn negative_offset_is_supported() {
    // 被控端时钟比主控端慢 7000ns
    let s = estimate_offset(10_000, 3000, 3000, 10_000).unwrap();
    assert_eq!(s.offset_ns, -7000);
    assert_eq!(s.rtt_ns, 0);
}

#[test]
fn impossible_exchanges_are_rejected() {
    assert!(estimate_offset(1000, 6000, 6000, 999).is_err()); // 回包早于发包
    assert!(estimate_offset(1000, 6000, 6000, 1000 + 2_000_000_000).is_err()); // 往返 2 秒
}

#[test]
fn median_ignores_one_outlier() {
    let mut sync = ClockSync::default();
    assert_eq!(sync.offset_ns(), None);
    for offset in [1000, 1000, 1000, 1000, 9000] {
        sync.update(ClockSample { offset_ns: offset, rtt_ns: 300 });
    }
    sync.update(ClockSample { offset_ns: 1000, rtt_ns: 120 });
    assert_eq!(sync.offset_ns(), Some(1000));
    assert_eq!(sync.rtt_ns(), Some(120));
}

#[test]
fn glass_to_glass_uses_the_offset() {
    // 被控端的 15000 对应主控端的 10000；主控端在 12000 渲染完
    let mut sync = ClockSync::default();
    sync.update(ClockSample { offset_ns: 5000, rtt_ns: 0 });
    assert_eq!(sync.controlled_to_controller_ns(15000), Some(10000));
    assert_eq!(sync.glass_to_glass_ns(15000, 12000), Some(2000));
}

#[test]
fn monotonic_ns_never_goes_backwards() {
    let mut last = monotonic_ns();
    for _ in 0..1000 {
        let now = monotonic_ns();
        assert!(now >= last);
        last = now;
    }
}
```

`stats.rs` 的单元测试照搬 spike `stats.rs` 自带的用例，再加一个 `StageStat::new` 填对字段的断言。`spikes/common/tests/report.rs` 不在这里移植（`Report` 属于 Task 16）。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test clock`
Expected: 编译失败，`clock` 模块未找到。

- [ ] **Step 3: 实现**

- `estimate_offset`：全部用 `i128` 计算。`offset = ((t2 − t1) + (t3 − t4)) / 2`（向零取整），`rtt = (t4 − t1) − (t3 − t2)`；`t4 < t1`、`t3 < t2`、`rtt > 1_000_000_000` 任一成立就返回 `ClockError`。
- `controlled_to_controller_ns(c) = c − offset`；`glass_to_glass_ns(capture, render) = render − capture + offset`。
- `stats.rs` 从 spike 复制，只改 crate 名和错误类型。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test clock && cargo test -p yq-core stats`
Expected: 全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): clock sync and percentile statistics"
```

---

### Task 5: 端点构建

把 spike 的 `build_endpoint_on`（`spikes/iroh-probe/src/endpoint.rs`）移植成产品接口。本任务同时建好后面所有回环测试共用的测试辅助。

**Files:**
- Create: `crates/yq-core/src/transport/{mod.rs,endpoint.rs}`、`crates/yq-core/tests/common/mod.rs`、`crates/yq-core/tests/endpoint_loopback.rs`
- Modify: `crates/yq-core/src/lib.rs`（加 `pub mod transport;`）、`crates/yq-core/Cargo.toml`（开发依赖 `tempfile.workspace = true`）

**Interfaces:**
- Consumes: Task 2 的 `ALPN`。
- Produces（`yq_core::transport`）:
  - `pub const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);`
  - `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub enum RelayOpt { #[default] Disabled, Default, Custom(String) }`
  - `#[derive(Debug, Clone, Default)] pub struct EndpointConfig { pub relay: RelayOpt, pub bind: Option<SocketAddr>, pub accept: bool }`（`accept` 为真时端点带 ALPN，能接连接）
  - `#[derive(Debug, Clone)] pub struct NodeEndpoint { pub endpoint: Endpoint, pub addr: EndpointAddr }`
  - `#[derive(Debug, thiserror::Error)] pub enum TransportError { #[error("invalid bind address {0:?}")] Bind(String), #[error("invalid relay url: {0}")] RelayUrl(String), #[error("iroh: {0}")] Iroh(String), #[error("the endpoint did not come online within {ONLINE_TIMEOUT:?}")] Offline }`
  - `pub async fn build_endpoint(cfg: &EndpointConfig) -> Result<NodeEndpoint, TransportError>`
- Produces（测试辅助 `tests/common/mod.rs`）:
  - `pub async fn build_pair() -> (NodeEndpoint, NodeEndpoint)`：返回（被控端、主控端），都是 `bind = Some("127.0.0.1:0")`、`RelayOpt::Disabled`，被控端 `accept = true`。
  - `pub fn test_caps() -> Capabilities`：`{ codecs: vec![Codec::H264.as_u8()], max_width: 3840, max_height: 2160 }`。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/endpoint_loopback.rs`：

```rust
mod common;
use common::*;
use yq_core::protocol::ALPN;
use yq_core::transport::*;

#[tokio::test]
async fn loopback_endpoint_reports_an_ip_address() {
    let node = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        accept: true,
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(node.addr.addrs.iter().any(|a| match a {
        iroh::TransportAddr::Ip(sock) => sock.ip().is_loopback() && sock.port() != 0,
        _ => false,
    }));
}

#[tokio::test]
async fn two_endpoints_talk_on_loopback() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let server = tokio::spawn(async move {
        let conn = controlled.endpoint.accept().await.unwrap().accept().unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let mut buf = [0u8; 4];
        recv.read_exact(&mut buf).await.unwrap();
        send.write_all(&buf).await.unwrap();
        send.finish().unwrap();
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"ping").await.unwrap();
    send.finish().unwrap();
    let mut echoed = [0u8; 4];
    recv.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
    server.await.unwrap();
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test endpoint_loopback`
Expected: 编译失败，`transport` 模块未找到。

- [ ] **Step 3: 实现**

- `build_endpoint`：`Endpoint::builder(presets::N0)`；`bind` 为 `None` 时绑 `0.0.0.0:0`；`RelayOpt::Custom(url)` 用 `RelayMode::custom([RelayUrl::from_str(&url)?])`，`RelayOpt::Disabled` 用 `.relay_mode(RelayMode::Disabled).clear_address_lookup()`；`accept` 为真时 `.alpns(vec![ALPN.to_vec()])`。传输配置只改两项，其余保持 iroh 默认：`QuicTransportConfig::builder().keep_alive_interval(Duration::from_secs(5)).max_idle_timeout(Some(Duration::from_secs(30).try_into()?)).build()`（设计文档 7.2：保活间隔 5 秒，空闲超时不低于 30 秒；转换失败归 `Iroh`）。第 0 步探针把流窗口压到 64 KiB 是为了它自己的测试，产品不这么做。
- 绑定后：中继开启时 `tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())`，超时返回 `Offline`；中继关闭时不等。地址取 `endpoint.addr()`。
- 写 `tests/common/mod.rs`：第一行 `#![allow(dead_code)]`（后面的任务往里加辅助，不是每个测试文件都用得到全部，`-D warnings` 下会报未使用）。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test endpoint_loopback`
Expected: 2 个测试 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core Cargo.lock
git commit -m "feat(core): endpoint builder and loopback test helpers"
```

---

### Task 6: 被控端会话

**Files:**
- Create: `crates/yq-core/src/transport/controlled.rs`、`crates/yq-core/tests/controlled_session.rs`
- Modify: `crates/yq-core/src/transport/mod.rs`（加 `pub mod controlled;`）、`crates/yq-core/tests/common/mod.rs`（加 `raw_hello`）

**Interfaces:**
- Consumes: Task 2 的控制消息读写、`FrameHeader`、`StreamKind`、`Codec`；Task 5 的 `NodeEndpoint`。
- Produces（`yq_core::transport::controlled`）:
  - `pub const ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);`
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct VideoOffer { pub display: DisplayInfo, pub codec: Codec, pub width: u16, pub height: u16 }`
  - `#[derive(Debug)] pub enum AcceptOutcome { Session(ControlledSession), Busy, Rejected(RejectReason) }`
  - `#[derive(Debug, thiserror::Error)] pub enum AcceptError { #[error("no controller connected within {ACCEPT_TIMEOUT:?}")] Timeout, #[error("the controller's hello was invalid: {0}")] Handshake(String), #[error("transport: {0}")] Transport(String) }`
  - `pub async fn accept_controller(node: &NodeEndpoint, token: [u8; 32], offer: VideoOffer, busy: bool) -> Result<AcceptOutcome, AcceptError>`
  - `#[derive(Debug, Clone, thiserror::Error)] pub enum SessionError { #[error("the connection is closed")] Closed, #[error("write failed: {0}")] Write(String), #[error("opening a stream failed: {0}")] Open(String) }`
  - `#[derive(Debug)] pub struct ControlledSession`
  - `impl ControlledSession { pub fn remote_id(&self) -> EndpointId; pub fn capabilities(&self) -> &Capabilities; pub fn permission(&self) -> u8; pub async fn send_control(&self, msg: ControlMessage) -> Result<(), SessionError>; pub fn subscribe_control(&self) -> broadcast::Receiver<ControlMessage>; pub async fn open_video(&self, header: &FrameHeader) -> Result<VideoWriter, SessionError>; pub async fn wait_closed(&self); }`
  - `#[derive(Debug)] pub struct VideoWriter`
  - `impl VideoWriter { pub async fn write_payload(&mut self, data: &[u8]) -> Result<(), SessionError>; pub fn finish(self) -> Result<(), SessionError>; pub async fn stopped(&mut self) -> Result<Option<VarInt>, SessionError>; }`

- [ ] **Step 1: 写失败测试**

测试辅助（`tests/common/mod.rs`）新增：

```rust
/// 以"裸客户端"的身份打开控制流、发 Hello、读回第一条控制消息。
pub async fn raw_hello(
    conn: &iroh::endpoint::Connection,
    token: [u8; 32],
) -> (iroh::endpoint::SendStream, iroh::endpoint::RecvStream, ControlMessage) {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(&mut send, &ControlMessage::Hello {
        version: PROTOCOL_VERSION, token, capabilities: test_caps(), permission: permission::VIEW,
    }).await.unwrap();
    let reply = read_control(&mut recv).await.unwrap();
    (send, recv, reply)
}
```

`crates/yq-core/tests/controlled_session.rs`：

```rust
mod common;
use common::*;
use yq_core::protocol::*;
use yq_core::transport::controlled::*;

const TOKEN: [u8; 32] = [42; 32];

fn offer() -> VideoOffer {
    VideoOffer { display: DisplayInfo { display_id: 0, width: 1920, height: 1080 }, codec: Codec::H264, width: 1920, height: 1080 }
}

#[tokio::test]
async fn valid_hello_gets_welcome() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move { accept_controller(&controlled, TOKEN, offer(), false).await.unwrap() });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, TOKEN).await;
    assert_eq!(reply, ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: DisplayInfo { display_id: 0, width: 1920, height: 1080 },
        codec: 0, width: 1920, height: 1080,
    });
    let AcceptOutcome::Session(session) = session.await.unwrap() else { panic!("expected a session") };
    assert_eq!(session.remote_id(), conn.remote_id());
    assert_eq!(session.capabilities(), &test_caps());
    assert_eq!(session.permission(), permission::VIEW);
}

#[tokio::test]
async fn bad_token_gets_reject() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move { accept_controller(&controlled, TOKEN, offer(), false).await.unwrap() });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, [7; 32]).await;
    assert_eq!(reply, ControlMessage::Reject { reason: RejectReason::BadToken });
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Rejected(RejectReason::BadToken)));
}

#[tokio::test]
async fn busy_when_flag_set() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move { accept_controller(&controlled, TOKEN, offer(), true).await.unwrap() });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, TOKEN).await;
    assert_eq!(reply, ControlMessage::Busy);
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Busy));
}

#[tokio::test]
async fn ping_is_answered_with_pong() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move { accept_controller(&controlled, TOKEN, offer(), false).await.unwrap() });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv, _) = raw_hello(&conn, TOKEN).await;
    write_control(&mut send, &ControlMessage::Ping { t1: 42 }).await.unwrap();
    assert!(matches!(read_control(&mut recv).await.unwrap(), ControlMessage::Pong { t1: 42, t2, t3 } if t2 <= t3));
    session.await.unwrap();
}

#[tokio::test]
async fn video_stream_carries_header_and_payload() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        match accept_controller(&controlled, TOKEN, offer(), false).await.unwrap() {
            AcceptOutcome::Session(s) => s,
            _ => panic!("expected a session"),
        }
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let _ = raw_hello(&conn, TOKEN).await;
    let session = session.await.unwrap();
    let header = FrameHeader { seq: 3, capture_ns: 99, codec: 0, flags: FLAG_KEYFRAME, display_id: 0, width: 1920, height: 1080, payload_len: 3 };
    let mut writer = session.open_video(&header).await.unwrap();
    writer.write_payload(b"abc").await.unwrap();
    writer.finish().unwrap();
    let mut recv = conn.accept_uni().await.unwrap(); // 单条 RecvStream，不是元组
    let mut kind = [0u8; 1];
    recv.read_exact(&mut kind).await.unwrap();
    assert_eq!(kind[0], StreamKind::Video as u8);
    let mut bytes = [0u8; FRAME_HEADER_LEN];
    recv.read_exact(&mut bytes).await.unwrap();
    assert_eq!(FrameHeader::decode(&bytes).unwrap(), header);
    let mut payload = [0u8; 3];
    recv.read_exact(&mut payload).await.unwrap();
    assert_eq!(&payload, b"abc");
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test controlled_session`
Expected: 编译失败，`controlled` 模块未找到。

- [ ] **Step 3: 实现**

`accept_controller` 的顺序：

1. `tokio::time::timeout(ACCEPT_TIMEOUT, node.endpoint.accept())`；超时返回 `Timeout`，端点已关闭返回 `Transport`。
2. `incoming.accept()`，失败归 `Transport`。
3. `conn.accept_bi()`（10 秒超时），`read_control` 读第一条消息；`Unknown` 最多跳过 3 条。
4. 不是 Hello，或者 Hello 的版本不等于 `PROTOCOL_VERSION`：回 `Reject { Version }`，关闭连接，返回 `Rejected(Version)`。
5. 令牌逐字节比较（把 32 字节的异或累加起来再判是否为 0，不提前返回）：不对就回 `Reject { BadToken }`，关闭连接，返回 `Rejected(BadToken)`。
6. `busy` 为真：回 `Busy`，关闭连接，返回 `Busy`。
7. 主控端的能力表里没有 `offer.codec`：回 `Reject { NoCommonCodec }`，关闭连接，返回 `Rejected(NoCommonCodec)`。
8. 回 `Welcome`，启动两个后台任务：读任务循环 `read_control`，遇到 `Ping { t1 }` 立刻回 `Pong { t1, t2: 收到时的时间戳, t3: monotonic_ns() }`，其余消息送进 `broadcast::Sender<ControlMessage>`（容量 64）；写任务把 `mpsc::Receiver<ControlMessage>` 里的消息写出去。两条流的读写错误都只记日志并结束任务。

`open_video`：`conn.open_uni()`，写入 `StreamKind::Video as u8` 和 `header.encode()`，返回 `VideoWriter`。`finish` 转调 `SendStream::finish`，但 `Err(ClosedStream)` 当作成功：接收端读完负载后 `RecvStream` 一析构，noq 就发 STOP(0)，这一帧是对方收下或有意丢弃的，不是错误。`stopped` 直接转调 `SendStream::stopped`；对端没有停止时返回 `Ok(None)`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test controlled_session`
Expected: 5 个测试 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): controlled-side session"
```

---

### Task 7: 主控端会话、时钟同步、公钥固定

**Files:**
- Create: `crates/yq-core/src/transport/controller.rs`、`crates/yq-core/src/pin.rs`、`crates/yq-core/tests/controller_session.rs`、`crates/yq-core/tests/pin.rs`
- Modify: `crates/yq-core/src/transport/mod.rs`（加 `pub mod controller;`）、`crates/yq-core/src/lib.rs`（加 `pub mod pin;`）、`crates/yq-core/src/transport/controlled.rs`（加 `close`、`open_raw_uni`）

**Interfaces:**
- Consumes: Task 3 的 `Ticket`；Task 4 的 `estimate_offset`、`ClockSync`、`monotonic_ns`；Task 6 的会话和错误类型；Task 5 的 `build_endpoint`。
- Produces（`yq_core::pin`）:
  - `pub struct PinStore`
  - `#[derive(Debug, thiserror::Error)] pub enum PinError { #[error("i/o: {0}")] Io(#[source] std::io::Error), #[error("the stored pin file is corrupt: {0}")] Corrupt(String) }`
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum PinCheck { New, Known, Changed }`
  - `impl PinStore { pub fn open(dir: &Path) -> Result<PinStore, PinError>; pub fn check(&self, label: &str, id: &EndpointId) -> Result<PinCheck, PinError>; pub fn remember(&self, label: &str, id: &EndpointId) -> Result<(), PinError>; }`（文件名 `pinned_nodes.json`，内容是"标签 → 公钥的 JSON 字符串"的有序表；`remember` 立即写盘）
- Produces（`yq_core::transport::controller`）:
  - `pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);`、`pub const PING_INTERVAL: Duration = Duration::from_secs(1);`
  - `#[derive(Debug, thiserror::Error)] pub enum ConnectError { #[error("ticket: {0}")] Ticket(#[from] TicketError), #[error("ticket expired")] Expired, #[error("the remote is busy")] Busy, #[error("rejected: {0:?}")] Rejected(RejectReason), #[error("handshake failed: {0}")] Handshake(String), #[error("the remote's identity changed: it was pinned as {pinned} but presented {presented}")] IdentityChanged { pinned: String, presented: String }, #[error("no answer within {CONNECT_TIMEOUT:?}")] Timeout, #[error("pin store: {0}")] Pin(#[from] PinError), #[error("transport: {0}")] Transport(String) }`
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Welcome { pub version: u16, pub display: DisplayInfo, pub codec: Codec, pub width: u16, pub height: u16 }`
  - `#[derive(Debug)] pub struct ControllerSession`
  - `pub async fn connect_controller(node: &NodeEndpoint, ticket: &Ticket, caps: Capabilities, permission: u8, pins: Option<(&PinStore, &str)>) -> Result<ControllerSession, ConnectError>`
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct ClockView { pub offset_ns: Option<i64>, pub rtt_ns: Option<u64> }`
  - `impl ControllerSession { pub fn remote_id(&self) -> EndpointId; pub fn welcome(&self) -> Welcome; pub async fn send_control(&self, msg: ControlMessage) -> Result<(), SessionError>; pub fn subscribe_control(&self) -> broadcast::Receiver<ControlMessage>; pub async fn next_frame_stream(&self) -> Result<Option<FrameStream>, SessionError>; pub fn clock(&self) -> ClockView; pub async fn wait_closed(&self); }`
  - `#[derive(Debug)] pub struct FrameStream { pub header: FrameHeader, pub recv: RecvStream }`
  - `impl FrameStream { pub async fn read_payload(self, deadline: Instant) -> Result<Vec<u8>, FrameReadError>; pub fn abandon(self); }`
  - `#[derive(Debug, thiserror::Error)] pub enum FrameReadError { #[error("the frame did not arrive before its deadline")] Late, #[error("stopped by the writer")] Stopped, #[error("the connection is closed")] Closed, #[error("read failed: {0}")] Read(String) }`

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/pin.rs`：

```rust
use iroh::SecretKey;
use yq_core::pin::*;

#[test]
fn new_known_and_changed() {
    let dir = tempfile::tempdir().unwrap();
    let store = PinStore::open(dir.path()).unwrap();
    let id = SecretKey::generate().public();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::New);
    store.remember("pc", &id).unwrap();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::Known);
    assert_eq!(store.check("pc", &SecretKey::generate().public()).unwrap(), PinCheck::Changed);
    // 重新打开后记录还在
    let store = PinStore::open(dir.path()).unwrap();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::Known);
}

#[test]
fn corrupt_file_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pinned_nodes.json"), b"not json").unwrap();
    assert!(matches!(PinStore::open(dir.path()), Err(PinError::Corrupt(_))));
}
```

`crates/yq-core/tests/controller_session.rs`：

```rust
mod common;
use common::*;
use std::time::{Duration, Instant};
use yq_core::pin::*;
use yq_core::protocol::*;
use yq_core::ticket::*;
use yq_core::transport::controlled::*;
use yq_core::transport::controller::*;

const TOKEN: [u8; 32] = [42; 32];

fn offer() -> VideoOffer {
    VideoOffer { display: DisplayInfo { display_id: 0, width: 1920, height: 1080 }, codec: Codec::H264, width: 1920, height: 1080 }
}

async fn accept_and_ticket(controlled: &yq_core::transport::NodeEndpoint) -> (tokio::task::JoinHandle<AcceptOutcome>, String) {
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let text = ticket.encode_to_string();
    let t = tokio::spawn({
        let controlled = controlled.clone();
        async move { accept_controller(&controlled, TOKEN, offer(), false).await.unwrap() }
    });
    (t, text)
}

#[tokio::test]
async fn connect_via_ticket_gets_welcome_and_streams_video() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let session = connect_controller(&controller, &Ticket::decode_from_string(&text).unwrap(), test_caps(), permission::VIEW, None).await.unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else { panic!("expected a session") };
    assert_eq!(session.remote_id(), remote.remote_id());
    assert_eq!(session.welcome(), Welcome { version: PROTOCOL_VERSION, display: offer().display, codec: Codec::H264, width: 1920, height: 1080 });
    for seq in 0..3 {
        let header = FrameHeader { seq, capture_ns: seq, codec: 0, flags: if seq == 0 { FLAG_KEYFRAME } else { 0 }, display_id: 0, width: 1920, height: 1080, payload_len: 1 };
        let mut w = remote.open_video(&header).await.unwrap();
        w.write_payload(&[seq as u8]).await.unwrap();
        w.finish().unwrap();
    }
    for seq in 0..3u64 {
        let frame = session.next_frame_stream().await.unwrap().expect("frame stream");
        assert_eq!(frame.header.seq, seq);
        assert_eq!(frame.read_payload(Instant::now() + Duration::from_secs(5)).await.unwrap(), vec![seq as u8]);
    }
    remote.close().await;          // 本任务给 ControlledSession 加的关闭方法
    session.wait_closed().await;   // 主控端观察到连接关闭
    assert!(session.next_frame_stream().await.unwrap().is_none());
}
```

同一个文件里的其余测试：

- `second_controller_is_told_busy`：第一条会话建立后，被控端再以 `busy = true` 调一次 `accept_controller`；第二个主控端连接得到 `Err(ConnectError::Busy)`；之后第一条会话仍能 `open_video`。
- `expired_ticket_is_refused_without_dialing`：`new_ticket(.., Duration::ZERO)` 之后 `std::thread::sleep(Duration::from_millis(5))`，连接得到 `Err(ConnectError::Expired)`。
- `identity_pin_is_enforced`：`PinStore::open(tempdir)`，标签 `"pc"`。第一次连接（`New`）成功，并且 `check` 变成 `Known`；把 `pinned_nodes.json` 里 `"pc"` 的值改成另一个 `SecretKey::generate().public()` 的字符串后，再连接得到 `Err(ConnectError::IdentityChanged { .. })`。
- `unknown_stream_kind_is_skipped`：用 `remote.open_raw_uni(9)`（本任务给 `ControlledSession` 加的 `pub async fn open_raw_uni(&self, kind: u8) -> Result<SendStream, SessionError>`）开一条首字节是 9 的流并写几个字节；随后再开一条正常的视频流。主控端 `next_frame_stream()` 拿到的是那条视频流。
- `late_frame_is_stopped`：被控端开一条视频流（`payload_len = 100`）但不写负载；主控端 `read_payload(Instant::now() + Duration::from_millis(50))` 得到 `Err(FrameReadError::Late)`；被控端的 `writer.stopped()` 在 2 秒内返回。
- `ping_pong_fills_the_clock_view`：连接后循环 20 次 `session.send_control(Ping { t1: monotonic_ns() })`、间隔 20ms，最后等 50ms（被控端对每个 Ping 都回 Pong，主控端据此更新 `ClockSync`；只等后台每秒一次的 Ping 要好几秒才有足够样本）。`session.clock().rtt_ns` 是 `Some(r)` 且 `r < 5_000_000`；间隔 200 毫秒取两次 `offset_ns`，都是 `Some`，相差小于 1_000_000。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test pin --test controller_session`
Expected: 编译失败，`pin` 和 `controller` 模块未找到。

- [ ] **Step 3: 实现**

`connect_controller` 的顺序：

1. 票据过期（用 `SystemTime` 的 Unix 毫秒调 `is_expired`）返回 `Expired`，不拨号。
2. 整个拨号和握手包在 `tokio::time::timeout(CONNECT_TIMEOUT, ..)` 里，超时返回 `Timeout`。
3. `node.endpoint.connect(ticket.addr.clone(), ALPN)`，等待连接建立。
4. `pins` 为 `Some((store, label))` 时 `store.check(label, &conn.remote_id())`：`Changed` 就关闭连接并返回 `IdentityChanged`（两个公钥都用 `serde_json::to_string` 的结果）。
5. `open_bi`，发 `Hello { version: PROTOCOL_VERSION, token, capabilities, permission }`，读第一条回复（`Unknown` 最多跳过 3 条）：`Welcome` 且版本等于 1 才算成功；`Busy` 和 `Reject` 关闭连接后返回对应错误；其他情况返回 `Handshake`。
6. 成功且引脚是 `New` 时 `store.remember(label, &conn.remote_id())`。
7. 启动三个后台任务。读任务：`Pong { t1, t2, t3 }` 用 `estimate_offset(t1, t2, t3, monotonic_ns())` 更新 `Arc<Mutex<ClockSync>>`，其余消息送进 `broadcast::Sender`（容量 64）。写任务同 Task 6。时钟任务：用 `tokio::time::interval(PING_INTERVAL)`（第一个 tick 立刻到期，不要先睡一秒），每拍发 `Ping { t1: monotonic_ns() }`。

`next_frame_stream`：循环 `conn.accept_uni()`。读到首字节是 `StreamKind::Video` 就再读 `FRAME_HEADER_LEN` 字节并返回 `Some(FrameStream)`；其他首字节（包括不认识的）对该流调 `stop(0u32.into())` 后继续等；连接已关闭返回 `Ok(None)`。

`read_payload`：`tokio::time::timeout_at(deadline, self.recv.read_exact(&mut vec![0; payload_len]))`。超时就对该流调 `recv.stop(0u32.into())`（参数是 `VarInt`，裸 `0` 编不过）并返回 `Late`；读错误里被停止的映射成 `Stopped`，连接关闭映射成 `Closed`，其余映射成 `Read`（变体名以 `iroh::endpoint::ReadExactError` 的定义为准）。

`ControlledSession` 新增：`pub async fn close(&self)`（`conn.close(0u32.into(), b"bye")`）、`pub async fn open_raw_uni(&self, kind: u8) -> Result<SendStream, SessionError>`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test pin --test controller_session`
Expected: 2 + 7 个测试全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): controller-side session, clock sync and identity pinning"
```

---

### Task 8: 平台接口、最新项槽、假平台

**Files:**
- Create: `crates/yq-core/src/platform.rs`、`crates/yq-core/src/media/{mod.rs,slot.rs}`、`crates/yq-core/src/testutil.rs`、`crates/yq-core/tests/{slot.rs,testutil.rs}`
- Modify: `crates/yq-core/src/lib.rs`（加 `pub mod platform;`、`pub mod media;`，以及 `#[cfg(any(test, feature = "testutil"))] pub mod testutil;`）、`crates/yq-core/Cargo.toml`（加 `[dev-dependencies] yq-core = { path = ".", features = ["testutil"] }`，这样集成测试不加 `--features` 也能用假平台）

**Interfaces:**
- Consumes: Task 2 的 `DisplayInfo`、`FrameHeader`、`Codec`；Task 4 的 `monotonic_ns`。
- Produces（`yq_core::platform`）:
  - `#[derive(Debug, thiserror::Error)] pub enum PlatformError { #[error("unsupported on this machine: {0}")] Unsupported(String), #[error("the GPU device was lost: {0}")] DeviceLost(String), #[error("the display is not available (locked or secure desktop): {0}")] SessionUnavailable(String), #[error("{0}")] Other(String) }`
  - `pub struct VideoTexture(pub Arc<dyn Any + Send + Sync>)`，`impl VideoTexture { pub fn new<T: Any + Send + Sync>(value: T) -> Self; pub fn downcast_ref<T: Any>(&self) -> Option<&T>; }`
  - `pub struct CapturedFrame { pub texture: VideoTexture, pub capture_ns: u64, pub display: DisplayInfo }`
  - `pub struct EncodedBytes { pub width: u16, pub height: u16, pub keyframe: bool, pub codec: Codec, pub data: Vec<u8>, pub encode_done_ns: u64 }`
  - `pub struct CodedFrame { pub header: FrameHeader, pub data: Vec<u8> }`
  - `pub trait Capture: Send { fn display(&self) -> DisplayInfo; fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError>; }`
  - `pub trait Encoder: Send { fn encode(&mut self, frame: CapturedFrame, force_keyframe: bool) -> Result<EncodedBytes, PlatformError>; }`（码率在构造时给定；运行中调整留给计划 C——spike 只在开始编码前设过码率，运行中修改未验证）
  - `pub trait Decoder: Send { fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError>; }`
  - `pub trait Presenter: Send { fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError>; fn take_rendered(&mut self) -> Option<(u64, u64)>; }`（`present` 返回提交时间戳；`take_rendered` 返回一对"提交时间戳、渲染完成时间戳"，没有已完成的就返回 `None`）
- Produces（`yq_core::media::slot`）:
  - `pub struct LatestSlot<T>`
  - `impl<T> LatestSlot<T> { pub fn new(capacity: usize) -> Self; pub fn put(&self, item: T) -> Option<T>; pub fn take(&self, timeout: Duration) -> Option<T>; pub fn len(&self) -> usize; pub fn evicted(&self) -> u64; }`
  - 语义：`put` 满了就挤掉最旧的并把它返回；`take` 取**最新**的一项，同时丢掉比它旧的、还留在槽里的项。`capacity` 传 0 按 1 处理。被挤掉和被丢掉的项都计入 `evicted`。
- Produces（`yq_core::testutil`，只在测试和 `testutil` 特性下编译）:
  - `pub struct FakeFrame { pub marker: u64 }`
  - `pub struct FakeCapture`、`pub struct FakeCaptureControl`，`FakeCapture::new(width: u16, height: u16) -> (FakeCapture, FakeCaptureControl)`，`FakeCaptureControl::push_frame(&self) -> CapturedFrame`（`marker` 从 1 递增，`capture_ns = monotonic_ns()`），`FakeCaptureControl::polls(&self) -> u64`（轮询次数；`FakeCapture` 会被 `run_sender` 拿走，所以计数放在控制端，两者共享一个 `Arc<AtomicU64>`）。`next_frame` 在控制端推入的帧上等，超时返回 `None`。
  - `pub struct FakeEncoder { pub delay: Duration, pub frame_bytes: usize }`：`data` 的前 8 字节是 `marker` 的小端编码，其余补零到 `frame_bytes`；`width`/`height` 取自帧的 `display`。
  - `pub struct FakeDecoder { pub delay: Duration }`：把 `data` 前 8 字节还原成 `FakeFrame { marker }`。
  - `#[derive(Default)] pub struct FakePresenter { pub render_delay: Duration, /* 私有：已完成的（提交时间戳, 渲染完成时间戳）队列 */ }`：`present` 先记下提交时间戳，再等 `render_delay`，然后记下渲染完成时间戳并把这一对排进队列；`take_rendered` 取出最早的一对。构造时写 `FakePresenter { render_delay: .., ..Default::default() }`。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/slot.rs`：

```rust
use std::time::{Duration, Instant};
use yq_core::media::slot::LatestSlot;

#[test]
fn take_returns_the_newest_and_drops_older_items() {
    let slot = LatestSlot::new(2);
    assert_eq!(slot.put(1), None);
    assert_eq!(slot.put(2), None);
    assert_eq!(slot.put(3), Some(1)); // 满了，挤掉最旧的
    assert_eq!(slot.take(Duration::from_millis(10)), Some(3)); // 2 被丢掉
    assert_eq!(slot.len(), 0);
    assert_eq!(slot.evicted(), 2);
}

#[test]
fn take_waits_for_an_item_or_times_out() {
    let slot = LatestSlot::new(1);
    let started = Instant::now();
    assert_eq!(slot.take(Duration::from_millis(50)), None);
    assert!(started.elapsed() >= Duration::from_millis(45));
    slot.put(7);
    let started = Instant::now();
    assert_eq!(slot.take(Duration::from_secs(5)), Some(7));
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn capacity_zero_means_one() {
    let slot = LatestSlot::new(0);
    slot.put(1);
    assert_eq!(slot.put(2), Some(1));
}
```

`crates/yq-core/tests/testutil.rs`：

```rust
use std::time::Duration;
use yq_core::platform::*;
use yq_core::testutil::*;

#[test]
fn fake_capture_times_out_and_counts_polls() {
    let (mut capture, control) = FakeCapture::new(1920, 1080);
    for _ in 0..3 {
        assert!(capture.next_frame(Duration::from_millis(20)).unwrap().is_none());
    }
    assert_eq!(control.polls(), 3);
}

#[test]
fn fake_encoder_keeps_the_marker_and_the_keyframe_flag() {
    let (_capture, control) = FakeCapture::new(1920, 1080);
    let mut encoder = FakeEncoder { delay: Duration::ZERO, frame_bytes: 100 };
    let out = encoder.encode(control.push_frame(), true).unwrap();
    assert!(out.keyframe);
    assert_eq!((out.width, out.height), (1920, 1080));
    assert_eq!(out.data.len(), 100);
    let mut decoder = FakeDecoder { delay: Duration::ZERO };
    let texture = decoder.decode(&CodedFrame { header: yq_core::protocol::FrameHeader { seq: 0, capture_ns: 0, codec: 0, flags: 0, display_id: 0, width: 1920, height: 1080, payload_len: 100 }, data: out.data }).unwrap().unwrap();
    assert_eq!(texture.downcast_ref::<FakeFrame>().unwrap().marker, 1);
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test slot --test testutil`
Expected: 编译失败，`platform`、`media`、`testutil` 模块未找到。

- [ ] **Step 3: 实现**

- `LatestSlot`：`Mutex<VecDeque<T>>` 加 `Condvar`，`evicted` 用 `AtomicU64`。
- 四个 trait 按签名写；`VideoTexture` 是类型擦除的句柄，平台 crate 用 `downcast_ref` 取回自己的纹理类型。
- `media/mod.rs` 本任务只写 `pub mod slot;`；`pub mod send;`、`pub mod recv;` 分别由 Task 9、10 各加一行。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test slot --test testutil && cargo test -p yq-core`
Expected: 全部 PASS；`cargo build -p yq-core`（不带特性、不跑测试）时 `testutil` 不参与编译。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): platform traits, latest-item slot and fake platform"
```

---

### Task 9: 发送管线（被控端）

**Files:**
- Create: `crates/yq-core/src/media/send.rs`、`crates/yq-core/tests/sender_pipeline.rs`
- Modify: `crates/yq-core/src/media/mod.rs`（加 `pub mod send;`）、`crates/yq-core/src/testutil.rs`（加 `connected_pair`、`settle_clock`）

**Interfaces:**
- Consumes: Task 6 的 `ControlledSession`/`VideoWriter`/`SessionError`；Task 8 的 `Capture`、`Encoder`、`LatestSlot`、`CodedFrame`。
- Produces（`yq_core::media::send`）:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct SenderConfig { pub codec: Codec, pub bitrate_kbps: u32, pub keyframe_interval: u64 }`（`Default`：H.264、8000、120）
  - `#[derive(Clone, Copy, Debug, Default, PartialEq)] pub struct SenderSnapshot { pub stats: SenderStats, pub last_seq_sent: u64, pub keyframes: u64, pub running: bool }`
  - `pub struct SenderHandle { pub snapshot: watch::Receiver<SenderSnapshot>, .. }`，`impl SenderHandle { pub fn stop(&self); pub async fn join(self) -> Result<(), String>; }`
  - `#[derive(Debug, thiserror::Error)] #[error("the pipeline must be started inside a Tokio runtime")] pub struct NoRuntime;`
  - `pub fn run_sender<C: Capture + 'static, E: Encoder + 'static>(session: Arc<ControlledSession>, capture: C, encoder: E, cfg: SenderConfig) -> Result<SenderHandle, NoRuntime>`
- Produces（放进 `yq_core::testutil`）: `pub async fn connected_pair() -> (std::sync::Arc<ControlledSession>, std::sync::Arc<ControllerSession>)`：建两个端点，后台跑 `accept_controller`，用票据连上，返回两条会话。Task 10、11、15 也从这里用。`pub async fn settle_clock(session: &ControllerSession)`：调 20 次 `session.send_control(Ping { t1: monotonic_ns() })`、间隔 20ms，最后等 50ms，让时钟同步（最近 8 个样本的中位数）在半秒内建立。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/sender_pipeline.rs`：

```rust
mod common;
use common::*;
use std::time::Duration;
use yq_core::media::send::*;
use yq_core::platform::*;
use yq_core::protocol::*;
use yq_core::testutil::*;
use yq_core::transport::controller::FrameStream;

async fn read_frame(stream: FrameStream) -> (FrameHeader, Vec<u8>) {
    let header = stream.header;
    let data = stream.read_payload(std::time::Instant::now() + Duration::from_secs(5)).await.unwrap();
    (header, data)
}

fn marker_of(data: &[u8]) -> u64 { u64::from_le_bytes(data[..8].try_into().unwrap()) }

#[tokio::test]
async fn frames_flow_in_order_and_the_first_is_a_keyframe() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(remote.clone(), capture, FakeEncoder { delay: Duration::ZERO, frame_bytes: 64 }, SenderConfig::default()).unwrap();
    for _ in 0..30 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    // 之后的 3 秒内能读到多少读多少：并行跑测试时机器偶尔卡一下会挤掉一两帧，不算失败
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut seqs = Vec::new();
    while let Ok(Some(stream)) = tokio::time::timeout_at(deadline, session.next_frame_stream()).await.unwrap() {
        let (header, data) = read_frame(stream).await;
        assert_eq!(marker_of(&data), header.seq + 1);
        seqs.push((header.seq, header.flags));
    }
    assert!(seqs.len() >= 28, "only {} frames arrived", seqs.len());
    assert!(seqs.windows(2).all(|p| p[1].0 > p[0].0), "out of order: {seqs:?}");
    assert_eq!(seqs[0], (0, FLAG_KEYFRAME));
    sender.stop();
    sender.join().await.unwrap();
}
```

其余测试：

- `keyframes_repeat_at_the_configured_interval`：`keyframe_interval = 10`，推 25 帧；收到 25 帧后，带 `FLAG_KEYFRAME` 的序号是 `{0, 10, 20}`。
- `static_screen_does_not_spin_or_stall`：启动后 600ms 不推帧，然后每隔 16ms 推一帧、共 3 帧。3 帧都收到；空转期间的轮询次数 = 收到第 3 帧时的 `control.polls()`，要求在 4 到 12 之间。
- `slow_reader_drops_the_oldest_unsent`：`frame_bytes = 2 * 1024 * 1024`（要大于 iroh 默认的每流接收窗口 1,250,000 字节，`write_payload` 才会停在流控上；256 KiB 的帧对方不读也写得完——实测 20 帧全部写完、一次没堵——测不出东西），主控端不读；每隔 50ms 推一帧、共 3 帧（第 1 帧堵住写任务，第 2 帧留在编码后的槽里，第 3 帧把它挤掉）；2 秒后 `sender.snapshot.borrow().stats.dropped_unsent >= 1`。结束时只调 `sender.stop()`、不调 `join`：写任务卡在流控上，等测试运行时结束时随连接一起消失。
- `keyframe_request_forces_the_next_frame_key`：收到 0–5 帧后，主控端 `send_control(KeyframeRequest { after_seq: 5 })`，等 100ms 再推 2 帧；序号 6 的帧带 `FLAG_KEYFRAME`。
- `sender_stats_reach_the_controller`：300ms 内主控端的控制流上有 `ControlMessage::SenderStats(stats)`，且 `stats.target_bitrate_kbps == 8000`。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test sender_pipeline`
Expected: 编译失败，`send` 模块未找到。

- [ ] **Step 3: 实现**

`run_sender` 先用 `tokio::runtime::Handle::try_current()` 确认在运行时里，然后起五个执行单元：

1. **采集线程**（`std::thread`）：循环调 `capture.next_frame(100ms)`；有帧就放进 `LatestSlot<CapturedFrame>`（容量 1）。出错只记日志并继续；`DeviceLost` 停止。
2. **编码线程**（`std::thread`）：`take` 到一帧后判断是否关键帧（`seq == 0`，或 `seq >= force_key_from`，或 `seq % keyframe_interval == 0`），调 `encoder.encode`，把 `EncodedBytes` 和帧的 `capture_ns`、`display_id`、序号拼成 `CodedFrame`，放进第二个 `LatestSlot`（容量 1）。被挤掉的计入 `dropped_unsent`。
3. **写任务**（`tokio::spawn`）：`spawn_blocking` 里 `take` 第二个槽，`session.open_video(&header)`（等待超过 5ms 就给 `uni_open_waits` 加一），`write_payload`、`finish`。出错记日志后丢掉这一帧，不停任务。
4. **统计任务**（`tokio::spawn`）：每 100ms 汇总一次（编码耗时的 p50、从采集到开始编码的排队的 p50、上一秒发出的帧数、`dropped_unsent`、`uni_open_waits`），`send_control(SenderStats { .. })`，并更新 `snapshot`。
5. **关键帧请求任务**（`tokio::spawn`）：`session.subscribe_control()`，见到 `KeyframeRequest { after_seq }` 就把 `force_key_from` 设成 `after_seq + 1`。

`SenderHandle::stop` 置位 `stop`（`watch`），`join` 等五个执行单元结束。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test sender_pipeline`
Expected: 6 个测试 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): sender pipeline"
```

---

### Task 10: 接收管线（主控端）

**Files:**
- Create: `crates/yq-core/src/media/recv.rs`、`crates/yq-core/tests/receiver_pipeline.rs`
- Modify: `crates/yq-core/src/media/mod.rs`（加 `pub mod recv;`）

**Interfaces:**
- Consumes: Task 7 的 `ControllerSession`/`FrameStream`/`FrameReadError`/`ClockView`；Task 8 的 `Decoder`、`Presenter`、`LatestSlot`。
- Produces（`yq_core::media::recv`）:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct ReceiverConfig { pub frame_deadline: Duration, pub report_interval: Duration }`（`Default`：60ms、100ms）
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct FrameTrace { pub seq: u64, pub capture_ns: u64, pub header_ns: u64, pub recv_done_ns: u64, pub decode_done_ns: u64, pub submitted_ns: u64, pub render_done_ns: Option<u64>, pub glass_to_glass_ns: Option<i64> }`
  - `#[derive(Clone, Copy, Debug, Default, PartialEq)] pub struct ReceiverSnapshot { pub report: ReceiverReport, pub glass_to_glass_p50_ns: Option<u64>, pub fps: f32, pub awaiting_keyframe: bool, pub last_seq: u64 }`
  - `pub struct ReceiverHandle { pub snapshot: watch::Receiver<ReceiverSnapshot>, pub first_frame: watch::Receiver<Option<u64>>, .. }`
  - `impl ReceiverHandle { pub fn drain_traces(&self) -> Vec<FrameTrace>; pub fn stop(&self); pub async fn join(self) -> Result<(), String>; }`（`drain_traces` 取走并清空已渲染帧的追踪记录，环形缓冲最多 4096 条）
  - `pub fn run_receiver<D: Decoder + 'static, P: Presenter + 'static>(session: Arc<ControllerSession>, decoder: D, presenter: P, cfg: ReceiverConfig) -> Result<ReceiverHandle, NoRuntime>`
  - `first_frame` 在第一帧渲染完成时被置成 `Some(render_done_ns)`，之后不再改。

- [ ] **Step 1: 写失败测试**

`crates/yq-core/tests/receiver_pipeline.rs`，公共部分：

```rust
mod common;
use common::*;
use std::time::{Duration, Instant};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::*;
use yq_core::platform::*;
use yq_core::protocol::*;
use yq_core::testutil::*;

fn header(seq: u64, key: bool, len: u32) -> FrameHeader {
    FrameHeader { seq, capture_ns: monotonic_ns(), codec: 0, flags: if key { FLAG_KEYFRAME } else { 0 }, display_id: 0, width: 1920, height: 1080, payload_len: len }
}

async fn send(remote: &std::sync::Arc<yq_core::transport::controlled::ControlledSession>, seq: u64, key: bool) {
    let mut w = remote.open_video(&header(seq, key, 8)).await.unwrap();
    w.write_payload(&(seq + 1).to_le_bytes()).await.unwrap();
    w.finish().unwrap();
}
```

测试：

- `late_frame_is_stopped_and_counted`：被控端开一条 `payload_len = 100` 的视频流但不写负载；主控端 `run_receiver`，`frame_deadline = 50ms`。400ms 后 `snapshot.borrow().report.late == 1`；被控端的控制广播里有一条 `KeyframeRequest { after_seq: 0 }`；那个 `VideoWriter` 的 `stopped()` 在 2 秒内返回。
- `slow_decoder_never_queues_more_than_one_frame`：`FakeDecoder { delay: 50ms }`，`settle_clock(&session).await` 之后每 16ms 发一帧、共 40 帧，再等 2 秒。`report.dropped_stale >= 10`；`drain_traces()` 里每一条的 `glass_to_glass_ns` 都是 `Some(x)` 且 `x < 150_000_000`；序号严格递增。
- `gap_requests_keyframe_and_skips_until_the_next_keyframe`：`settle_clock(&session).await` 之后每隔 40ms 依次发 0（关键）、1、3、4、5（关键），发完再等 200ms 让第 5 帧走完解码和渲染。`drain_traces()` 的序号是 `[0, 1, 5]`；被控端收到过 `KeyframeRequest { after_seq: 1 }`；`snapshot().awaiting_keyframe == false`。
- `first_frame_signal_fires_once`：发 0（关键），等 200ms，`*receiver.first_frame.borrow()` 是 `Some(t)`；再发 1、2，等 200ms，仍是同一个 `t`。
- `render_done_feeds_glass_to_glass`：`FakePresenter { render_delay: Duration::from_millis(5), ..Default::default() }`；`settle_clock(&session).await` 后发一帧，等 200ms 再 `drain_traces()`；追踪记录里 `render_done_ns − submitted_ns >= 4ms`，`glass_to_glass_ns >= render_done_ns − submitted_ns`。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-core --test receiver_pipeline`
Expected: 编译失败，`recv` 模块未找到。

- [ ] **Step 3: 实现**

1. **接收循环**（`tokio::spawn`）：`session.next_frame_stream()`。每来一条就记下 `header_ns = monotonic_ns()` 和 `received += 1`；序号比上一条大过 1 以上（不是第一条）就置 `awaiting_keyframe` 并 `send_control(KeyframeRequest { after_seq: last_seq })`；`last_seq = header.seq`。然后为这条流起一个读任务。
2. **读任务**：`read_payload(Instant::now() + frame_deadline)`。成功就把 `(header, data)` 放进 `LatestSlot`（容量 1，被挤掉的计入 `dropped_stale`）；`Late` 就 `late += 1`、置 `awaiting_keyframe`、`send_control(KeyframeRequest { after_seq: header.seq.saturating_sub(1) })`；其他错误只记日志。`read_payload` 一返回，`RecvStream` 就析构：noq 在它析构时发 STOP(0) 并释放这条流的并发名额（iroh 默认每条连接只允许 100 条并发单向流），攒着不放会让对端的 `open_uni` 阻塞。
3. **解码线程**（`std::thread`）：`take` 到完整帧后，`awaiting_keyframe` 为真且这一帧不是关键帧就跳过；否则 `decoder.decode`，得到纹理就 `presenter.present`（`submitted_ns`），解码前后记 `recv_done_ns`（= `take` 的时刻）和 `decode_done_ns`。解码出的关键帧把 `awaiting_keyframe` 清掉。
4. **渲染回收**：解码线程每轮循环都调 `presenter.take_rendered()`，把待确认的 `FrameTrace` 补上 `render_done_ns`，用 `session.clock()` 算 `glass_to_glass_ns`，推进环形缓冲；第一帧同时写进 `first_frame`。提交后 200ms 内没有等到渲染完成的帧，`render_done_ns` 和 `glass_to_glass_ns` 保持 `None`，照样进缓冲（窗口被盖住或最小化时会出现）。
5. **回报任务**（`tokio::spawn`）：每 `report_interval` 发一次 `ReceiverReport`，更新 `snapshot`（最近 120 条追踪记录的 p50 和每秒帧数）。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-core --test receiver_pipeline`
Expected: 5 个测试 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): receiver pipeline"
```

---

### Task 11: 核心端到端回环测试

收发管线接在一起，用假平台在真实 iroh 回环上跑，钉住 Review Focus 里跨管线才暴露的两条。

**Files:**
- Create: `crates/yq-core/tests/end_to_end_loopback.rs`

**Interfaces:**
- Consumes: Task 9 的 `run_sender`、Task 10 的 `run_receiver`、Task 7 的会话。

- [ ] **Step 1: 写测试**

`crates/yq-core/tests/end_to_end_loopback.rs`：

```rust
mod common;
use common::*;
use std::time::Duration;
use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::platform::*;
use yq_core::testutil::*;

#[tokio::test]
async fn fake_platform_streams_300_frames_with_bounded_latency() {
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await; // 先让时钟同步建立
    let receiver = run_receiver(session.clone(), FakeDecoder { delay: Duration::ZERO }, FakePresenter { render_delay: Duration::ZERO, ..Default::default() }, ReceiverConfig::default()).unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(remote, capture, FakeEncoder { delay: Duration::ZERO, frame_bytes: 64 }, SenderConfig::default()).unwrap();
    for _ in 0..300 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let traces = receiver.drain_traces();
    assert!(traces.len() >= 290, "only {} frames were presented", traces.len());
    for pair in traces.windows(2) {
        assert!(pair[1].seq > pair[0].seq);
    }
    for t in &traces {
        let g2g = t.glass_to_glass_ns.expect("clock sync must be established");
        assert!(g2g < 40_000_000, "frame {} took {g2g} ns", t.seq);
    }
    assert!(session.clock().rtt_ns.unwrap() < 5_000_000);
    sender.stop();
    receiver.stop();
    sender.join().await.unwrap();
    receiver.join().await.unwrap();
}
```

- `clock_offset_stays_stable`：`settle_clock(&session).await` 后读一次 `session.clock().offset_ns`，再 `settle_clock` 一次读一次，两次都是 `Some`，相差小于 1_000_000。
- `stopped_writer_finishes_cleanly`：被控端开 5 条 `payload_len = 262144` 的视频流，每条分 16 块、每块之间睡 20ms 地慢慢写；主控端 `run_receiver`，`frame_deadline = 30ms`。3 秒后 `report.late == 5`；每个写端在 2 秒内看到 `stopped()` 返回，或 `write_payload`/`finish` 返回 `Err(_)`（对端停止流之后写入会失败，落在 `SessionError::Write` 里）；任务不 panic。
- `receiver_report_reaches_the_sender`：跑 1 秒的收发后停发送端，再等 300ms（让在途的帧走完），被控端的控制广播里最后一条 `ReceiverReport` 满足 `received == decoded + dropped_stale + late`（假平台回环下 `late == 0`，也没有等待关键帧时的跳帧）。

- [ ] **Step 2: 确认测试通过**

Run: `cargo test -p yq-core --test end_to_end_loopback`
Expected: 4 个测试 PASS。任何一个失败都先当真：它是 Review Focus 第 2、3 条的回归测试。

- [ ] **Step 3: Commit**

```bash
git add crates/yq-core
git commit -m "test(core): end-to-end loopback with the fake platform"
```

---

### Task 12: Windows 平台移植：GPU、抓屏、颜色转换

把 spike 里验证过的 D3D11 设备选择、GPU 等待、颜色转换、两种抓屏移植到 Task 8 的接口后面。只移植和适配，不改算法。

**Files:**
- Create: `crates/yq-platform-windows/src/{gpu.rs,gpu_wait.rs,color.rs,texture.rs,synth.rs,anim_window.rs,capture_dxgi.rs,capture_wgc.rs}`、`crates/yq-platform-windows/tests/{gpu.rs,capture.rs,color.rs}`、`tools/cover-screen.ps1`
- Modify: `crates/yq-platform-windows/src/lib.rs`、`crates/yq-platform-windows/Cargo.toml`（`windows` 的特性照抄 spike 的 media-loop）

**Interfaces:**
- Consumes: Task 8 的 `Capture`、`CapturedFrame`、`VideoTexture`、`PlatformError`；Task 4 的 `monotonic_ns`。
- 移植来源：`spikes/media-loop/src/{d3d11.rs → gpu.rs, gpu_wait.rs, color.rs, synth.rs, anim_window.rs, capture_dxgi.rs, capture_wgc.rs}`，以及 `capture.rs` 里两种抓屏共用的循环和 QPC→`Instant` 映射；测试来自 `spikes/media-loop/tests/{gpu.rs,capture.rs,color.rs}`。
- Produces:
  - `pub struct Gpu { pub adapter: DXGI_ADAPTER_DESC1, pub device: ID3D11Device, pub context: ID3D11DeviceContext }`（`Clone`）
  - `pub fn pick_render_gpu() -> Result<Gpu, PlatformError>`、`pub fn adapter_name(adapter: &DXGI_ADAPTER_DESC1) -> String`
  - `pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> Result<(), PlatformError>`
  - `pub fn create_bgra_texture(device: &ID3D11Device, width: u32, height: u32, bind: D3D11_BIND_FLAG, misc: D3D11_RESOURCE_MISC_FLAG) -> Result<ID3D11Texture2D, PlatformError>`、`pub fn create_nv12_texture(..)`（同签名）、`pub fn upload_bytes(context, texture: &ID3D11Texture2D, data: &[u8], row_bytes: usize) -> Result<(), PlatformError>`、`pub fn readback_bytes(context, texture: &ID3D11Texture2D, row_bytes: usize, rows: usize) -> Result<Vec<u8>, PlatformError>`
  - `pub struct ColorConverter`：公开方法名和参数与 spike 的 `color.rs` 一致。
  - `pub struct WinTexture { pub texture: ID3D11Texture2D, keepalive: Option<Box<dyn Any + Send + Sync>> }`，`impl WinTexture { pub fn new(texture: ID3D11Texture2D) -> Self; pub fn with_keepalive(texture: ID3D11Texture2D, keepalive: impl Any + Send + Sync) -> Self; pub fn as_video_texture(&self) -> VideoTexture; pub fn from_video(video: &VideoTexture) -> Result<&ID3D11Texture2D, PlatformError>; }`
  - `pub struct DxgiCapture`，`impl DxgiCapture { pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError>; }`，`impl Capture for DxgiCapture`
  - `pub struct WgcCapture`，`impl WgcCapture { pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError>; }`，`impl Capture for WgcCapture`
  - `pub mod synth`（`make_nv12_pattern`、`make_bgra_pattern`）、`pub mod anim_window`（`AnimWindow`，签名同 spike）

- [ ] **Step 1: 写失败的编译期断言和移植测试**

`crates/yq-platform-windows/tests/gpu.rs` 开头：

```rust
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn win_texture_is_send_and_sync() {
    assert_send_sync::<yq_platform_windows::texture::WinTexture>();
}
```

`tests/gpu.rs` 的其余测试从 spike 移植，全部保持 `#[ignore = "需要桌面会话和显卡"]`：`gpu_flush_and_wait_actually_waits`（断言不变：`wait_ms > 0.5` 且空等至少比真等待快一倍）、`pick_render_gpu_matches_primary_monitor`、`upload_then_readback_round_trips`。`tests/capture.rs` 移植 `frame_latency_is_sane` 和 `dxgi_returns_none_on_static_screen`（都 `#[ignore]`，抓屏改用 `Capture::next_frame`；帧延迟改用 `monotonic_ns() − frame.capture_ns`，原来的 `received_at`/`captured_at` 字段不再有，断言 < 250ms）。`tests/color.rs` 移植 `bgra_to_nv12_matches_bt709_on_color_blocks`（`#[ignore]`）。

另建 `tools/cover-screen.ps1`（从 `.superpowers/sdd/2026-12-16-phase0-validation/cover.ps1` 复制；那个文件不入库）：显示一个置顶的全屏静态窗口 9 秒，文字是 ASCII 的 "Static-screen capture test in progress…"。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-platform-windows --test gpu`
Expected: 编译失败，模块未找到。

- [ ] **Step 3: 实现**

- `gpu.rs`、`gpu_wait.rs`、`color.rs`、`synth.rs`、`anim_window.rs`：从 spike 复制，错误类型换成 `PlatformError`。
- `texture.rs`：按签名写。`windows` 0.101 给 `ID3D11Texture2D`、`Direct3D11CaptureFrame` 等接口类型实现了 `Send` 和 `Sync`（已核对源码），`win_texture_is_send_and_sync` 应当直接通过，不需要再包一层。
- `capture_dxgi.rs`：`next_frame(timeout)` 调 `AcquireNextFrame`。拿到帧后按 spike 的做法拷进自己的一张 BGRA 纹理、等 GPU 做完再 `ReleaseFrame`，返回 `CapturedFrame { texture, capture_ns: LastPresentTime 映射成的 monotonic_ns, display }`。`DXGI_ERROR_WAIT_TIMEOUT` 返回 `Ok(None)`；只有指针更新的帧（`LastPresentTime == 0`，spike 记作 `pointer_only_skips`）同样返回 `Ok(None)`。拒绝访问或 `DXGI_ERROR_ACCESS_LOST`（锁屏、安全桌面、切换显示模式）返回 `PlatformError::SessionUnavailable`，管线只记日志并继续轮询，解锁后自动恢复。
- `capture_wgc.rs`：移植 spike 的轮询循环（`TryGetNextFrame`，间隔 400µs，等到 `timeout`）；`capture_ns` 取收到帧的时刻（`SystemRelativeTime` 在本机不能当采集时间戳）；把 `Direct3D11CaptureFrame` 放进 `WinTexture::keepalive`，纹理被用着期间不还给帧池。超时返回 `Ok(None)`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-platform-windows && cargo test -p yq-platform-windows -- --ignored --skip dxgi_returns_none`
Expected: 不加 `--ignored` 时只有 `win_texture_is_send_and_sync`（其余都标了忽略）；加 `--ignored --skip dxgi_returns_none` 在解锁的桌面上全部通过。

`dxgi_returns_none_on_static_screen` 单独跑，而且必须盖屏——桌面上只要有一点在动（代理界面自己的刷新、光标闪烁）它就会失败：后台起 `powershell -NoProfile -STA -ExecutionPolicy Bypass -File tools/cover-screen.ps1`，`sleep 3` 后 `cargo test -p yq-platform-windows --test capture dxgi_returns_none -- --ignored --nocapture`。其余 ignored 测试不盖屏：屏幕盖住时动画窗口不被合成，`frame_latency_is_sane`、进程内回路和基准都会失败。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-platform-windows tools/cover-screen.ps1 Cargo.lock
git commit -m "feat(platform-windows): D3D11 device, DXGI/WGC capture and colour conversion"
```

---

### Task 13: Windows 平台移植：编码器、解码器

**Files:**
- Create: `crates/yq-platform-windows/src/{encoder.rs,decoder.rs,imgutil.rs}`、`crates/yq-platform-windows/tests/{encode.rs,roundtrip.rs}`
- Modify: `crates/yq-platform-windows/src/lib.rs`、`Cargo.toml`

**Interfaces:**
- Consumes: Task 8 的 `Encoder`、`Decoder`、`EncodedBytes`、`CodedFrame`；Task 12 的 `Gpu`、`ColorConverter`、`WinTexture`、`synth`。
- 移植来源：`spikes/media-loop/src/{encoder.rs,decoder.rs}`；测试 `spikes/media-loop/tests/{encode.rs,roundtrip.rs}`。
- Produces:
  - `pub struct EncoderInfo`（字段同 spike 的 `EncoderInfo`，`adapter_luid` 的类型是 `windows::Win32::Foundation::LUID`）
  - `pub fn list_hardware_encoders(gpu: &Gpu) -> Result<Vec<EncoderInfo>, PlatformError>`
  - `pub struct MfEncoder`，`impl MfEncoder { pub fn new(gpu: &Gpu, codec: Codec, width: u16, height: u16, bitrate_kbps: u32, gop: u32) -> Result<Self, PlatformError>; pub fn codec(&self) -> Codec; }`，`impl Encoder for MfEncoder`
  - `pub struct MfDecoder`，`impl MfDecoder { pub fn new(gpu: &Gpu, codec: Codec, width: u16, height: u16) -> Result<Self, PlatformError>; }`，`impl Decoder for MfDecoder`
  - `pub mod imgutil`（移植 `spikes/media-loop/src/imgutil.rs` 的 `psnr_db` 等；回环画质测试要用）

- [ ] **Step 1: 写失败的测试**

`tests/encode.rs`、`tests/roundtrip.rs` 从 spike 移植（断言不变）：`lists_hardware_encoders_on_the_render_gpu`、`warp_adapter_lists_no_hardware_encoders`、`pipelined_encode_keeps_order_and_count`、`encodes_120_frames_at_about_the_requested_bitrate`、`encode_decode_round_trip_quality_is_reasonable`（断言不变：关键帧 PSNR ≥ 28.0dB、平均 ≥ 24.0dB）。五个都 `#[ignore]`。

新增一个不忽略的单元测试，放在 `src/decoder.rs` 里：

```rust
#[test]
fn missing_hevc_decoder_is_a_typed_unsupported_error() {
    // 本机没装 HEVC 视频扩展时必须得到 Unsupported，而不是 panic 或别的错误
    if let Err(e) = MfDecoder::lookup_subtype_for_test(Codec::Hevc) {
        assert!(matches!(e, PlatformError::Unsupported(_)), "got {e:?}");
    }
}
```

`MfDecoder::lookup_subtype_for_test` 是一个 `#[cfg(test)]` 函数，只做"MFTEnum2 找得到解码器吗"这一步，不建设备。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-platform-windows missing_hevc`
Expected: 编译失败。

- [ ] **Step 3: 实现**

- `encoder.rs`、`decoder.rs` 从 spike 复制。错误类型换成 `PlatformError`：找不到硬件编码器或解码器一律 `Unsupported`（带 MFT 的报错原文）。
- `impl Encoder for MfEncoder::encode(frame, force_keyframe)`：取 `WinTexture::from_video(&frame.texture)?`，`bgra_to_nv12` 缩放到编码尺寸，`gpu_flush_and_wait`，然后走 spike 的单帧编码路径（`encode`），结果拼成 `EncodedBytes { width, height, keyframe, codec, data, encode_done_ns: monotonic_ns() }`。
- `impl Decoder for MfDecoder::decode(frame)`：走 spike 的 `decode` 加 `wait_output`（不等的话硬件解码器会把输出晚发约 2ms），输出纹理包成 `WinTexture::new(..).as_video_texture()`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-platform-windows && cargo test -p yq-platform-windows -- --ignored`
Expected: 不忽略的测试通过；忽略的在解锁桌面上全部通过。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-platform-windows Cargo.lock
git commit -m "feat(platform-windows): Media Foundation encoder and decoder behind the platform traits"
```

---

### Task 14: Windows 上屏：共享句柄进 Slint

**Files:**
- Create: `crates/yq-platform-windows/src/{present.rs,slint_ui.rs,dpi.rs}`、`crates/yq-platform-windows/tests/present.rs`
- Modify: `crates/yq-platform-windows/src/lib.rs`、`Cargo.toml`

**Interfaces:**
- Consumes: Task 8 的 `Presenter`、`VideoTexture`；Task 12 的 `Gpu`、`ColorConverter`、`WinTexture`、`synth`。
- 移植来源：`spikes/media-loop/src/present_wgpu.rs` 的 `create_wgpu_manual`、`try_import_route_hal_dx12`、共享 RGBA 目标和"NV12→RGBA→共享纹理"的 `present` 前半段，以及 `spawn_ui` 里的 `BackendSelector` 配置。界面线程本身不再属于呈现器：它挪到应用和基准工具里，通过下面的接口对接。
- Produces:
  - `pub trait VideoBridge: Send + 'static { fn submit_frame(&self, texture: slint::wgpu_30::wgpu::Texture, on_rendered: Box<dyn FnOnce(u64) + Send>); fn set_stats(&self, text: String); }`（`on_rendered` 在这一帧渲染完成后被界面线程调用，参数是渲染完成时刻的 `monotonic_ns()`）
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum ImportRoute { HalDx12Shared, CpuReadbackUpload }`
  - `pub struct SlintPresenter`
  - `impl SlintPresenter { pub fn new(gpu: &Gpu, device: slint::wgpu_30::wgpu::Device, queue: slint::wgpu_30::wgpu::Queue, width: u32, height: u32, bridge: Box<dyn VideoBridge>) -> Result<Self, PlatformError>; pub fn route(&self) -> ImportRoute; }`
  - `impl Presenter for SlintPresenter`：`present` 把解码出的 NV12 纹理转成 RGBA、写进共享目标，再把对应的 wgpu 纹理交给 `bridge.submit_frame`，返回提交时间戳；`take_rendered` 取走一条"提交时间戳、渲染完成时间戳"。
  - `pub struct UiGlobals { pub instance: slint::wgpu_30::wgpu::Instance, pub adapter: slint::wgpu_30::wgpu::Adapter, pub device: slint::wgpu_30::wgpu::Device, pub queue: slint::wgpu_30::wgpu::Queue }`
  - `pub fn create_wgpu_manual(gpu: &Gpu) -> Result<UiGlobals, PlatformError>`
  - `pub trait UiHandle: Send { fn shutdown(&self); }`
  - `pub struct UiThread`，`impl UiThread { pub fn wait_started(&self, timeout: Duration) -> Result<(), String>; pub fn shutdown(&self); pub fn join(self) -> Result<(), String>; }`
  - `pub fn spawn_ui_thread<F>(gpu: &Gpu, build: F) -> Result<UiThread, String> where F: FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static`：新线程上先 `slint::BackendSelector::new().require_wgpu_30(WGPUConfiguration::Manual { .. }).select()`，再在事件循环线程里调 `build`，然后 `slint::run_event_loop()`。
  - `pub fn enable_per_monitor_v2() -> Result<(), PlatformError>`（`src/dpi.rs`）：`SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`，必须在创建任何窗口之前调用。这样 Slint 才知道真实的缩放比例；窗口尺寸用物理像素设置（见 `slint_ui.rs`），1080p 的串流窗口才放得进 3072×1920 的屏（第 0 步发现过：DPI 不感知的进程里 1920×1080 的逻辑窗口超出屏幕）。
  - `pub struct VideoView`，`impl VideoView { pub fn new(window: slint::Window, show_frame: impl Fn(slint::Image) + Send + 'static, set_stats: impl Fn(String) + Send + 'static) -> VideoView; }`，`impl VideoBridge for VideoView`：`submit_frame` 用 `slint::invoke_from_event_loop` 在界面线程上 `slint::Image::try_from(texture)`、调 `show_frame`、`request_redraw`，把 `on_rendered` 排进待确认队列。渲染完成靠 `window.set_rendering_notifier`：回调签名 `FnMut(RenderingState, &GraphicsAPI)`，在 `RenderingState::AfterRendering` 时清空待确认队列、逐个触发 `on_rendered(monotonic_ns())`。每个窗口只能注册一次（第二次返回 `SetRenderingNotifierError::AlreadySet`），所以 `VideoView::new` 里注册一次。`slint::Image` 和 `slint::Window` 都不是 `Send`：前者只在界面线程上构造和使用，后者不存进 `VideoView`（它只留 `Arc<Mutex<VecDeque<Box<dyn FnOnce(u64) + Send>>>>` 和组件的 `slint::Weak`）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-platform-windows/tests/present.rs`（`#[ignore]`，需要桌面）：在 `spawn_ui_thread` 的回调里用 `slint::slint!` 宏内联定义一个只有 `frame: image` 和 `stats: string` 两个属性的窗口（宏体第一行写 `#[edition = "1.19"]`，否则有弃用警告、过不了 `-D warnings`），窗口尺寸用物理像素设置，建 `VideoView` 和 `SlintPresenter`，用 `slint::Timer` 每 16ms 把一张 `synth::make_nv12_pattern` 上传后交给 `SlintPresenter::present`，共 60 帧；之后循环 `presenter.take_rendered()` 直到 `None`，收集（提交, 渲染完成）对，再关掉界面线程。

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn presenter_shows_frames_through_the_shared_handle() {
    // ……按上面的描述准备界面线程、窗口、VideoView 和 SlintPresenter，跑满 60 帧……
    assert_eq!(presenter.route(), ImportRoute::HalDx12Shared); // 本机如此（第 0 步已证实）；换机器这条断言可能要改
    let mut rendered = Vec::new();
    while let Some(pair) = presenter.take_rendered() {
        rendered.push(pair);
    }
    assert!(rendered.len() >= 5, "only {} frames were rendered", rendered.len());
    for (submitted, done) in &rendered {
        assert!(done.saturating_sub(*submitted) < 100_000_000);
    }
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-platform-windows --test present`
Expected: 编译失败。

- [ ] **Step 3: 实现**

- `present.rs`：按来源移植。首选共享 NT 句柄路线；它不可用时退到"回读 + 上传"，`route()` 如实报告是哪条。两条路线交给 Slint 的 wgpu 纹理都必须带 `TEXTURE_BINDING | RENDER_ATTACHMENT` 用法、格式 `Rgba8Unorm`（`slint::Image::try_from` 的要求）。D3D12 侧的类型（`ID3D12Device`、`ID3D12CommandQueue`、`ID3D12Resource`、`HANDLE`，以及按 LUID 选适配器用的 `IDXGIAdapter3`）必须来自 `windows-d3d12`（windows 0.62），其余来自 `windows` 0.101，照 spike 的写法。
- `slint_ui.rs`：`create_wgpu_manual`（适配器按 LUID 钉在渲染显卡上、D3D12 后端，同 spike）、`spawn_ui_thread`、`VideoView`。`VideoView` 里维护一个待确认队列：一次渲染只显示最新的一帧，被更新的帧不再渲染，它们的 `on_rendered` 按先进先出和实际渲染的那一帧一起结算（同一个渲染完成时间戳）。窗口尺寸一律用物理像素设置（`window().set_size(slint::WindowSize::PhysicalSize { width, height })`）；`.slint` 里的 `width`/`height` 属性是逻辑像素，开了每显示器 DPI 感知后两者不相等。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-platform-windows --test present -- --ignored && cargo test -p yq-platform-windows --test present`
Expected: 不忽略时编译通过、0 个测试；`--ignored` 时在解锁桌面上 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-platform-windows Cargo.lock
git commit -m "feat(platform-windows): Slint video presenter through the shared-handle import route"
```

---

### Task 15: Windows 媒体装配与进程内回路

**Files:**
- Create: `crates/yq-platform-windows/src/media.rs`、`crates/yq-platform-windows/tests/in_process_loop.rs`
- Modify: `crates/yq-platform-windows/src/lib.rs`、`Cargo.toml`（开发依赖 `yq-core` 带 `testutil` 特性、`tokio`）

**Interfaces:**
- Consumes: Task 9、10 的 `run_sender`/`run_receiver`；Task 12–14 的类型；`yq_core::testutil::connected_pair` 和 `FakePresenter`。
- Produces:
  - `pub struct ControlledMedia { pub gpu: Gpu, pub capture: Box<dyn Capture>, pub encoder: MfEncoder }`（`wgc` 为真时里面是 `WgcCapture`，否则是 `DxgiCapture`，所以用 `Box<dyn Capture>`）
  - `pub fn controlled_media(codec: Codec, width: u16, height: u16, bitrate_kbps: u32, gop: u32, display_id: u8, wgc: bool) -> Result<ControlledMedia, PlatformError>`
  - `pub fn controller_decoder(codec: Codec, width: u16, height: u16) -> Result<(Gpu, MfDecoder), PlatformError>`

- [ ] **Step 1: 写失败的测试**

`crates/yq-platform-windows/tests/in_process_loop.rs`（`#[ignore]`）：`real_media_loop_over_loopback`

1. 起一个 `AnimWindow`（320×240、置顶），保证桌面一直在变。
2. `connected_pair()` 建两条回环会话；`settle_clock(&session).await`。
3. 被控端：`controlled_media(H264, 1920, 1080, 8000, 120, 0, false)`，`run_sender`。
4. 主控端：`controller_decoder(H264, 1920, 1080)`，`run_receiver`，呈现器用 `yq_core::testutil::FakePresenter { render_delay: Duration::ZERO, ..Default::default() }`。
5. 跑 5 秒后 `drain_traces()`。

```rust
    assert!(traces.len() >= 200, "only {} frames in 5 s", traces.len());
    let mut g2g: Vec<i64> = traces.iter().map(|t| t.glass_to_glass_ns.unwrap()).collect();
    g2g.sort_unstable();
    let p50 = g2g[g2g.len() / 2];
    eprintln!("in-process loop: {} frames, glass-to-glass p50 {:.2} ms", traces.len(), p50 as f64 / 1e6);
    assert!(p50 < 30_000_000);
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-platform-windows --test in_process_loop`
Expected: 编译失败。

- [ ] **Step 3: 实现**

- `media.rs`：两个构造函数按签名写。`controlled_media` 里 `MfEncoder::new` 用同一个 `Gpu`，保证抓屏、转换、编码在同一块显卡上（零拷贝的前提）。
- 测试辅助：`Cargo.toml` 的开发依赖写 `yq-core = { workspace = true, features = ["testutil"] }`；测试文件里直接 `use yq_core::testutil::{connected_pair, settle_clock};`，不需要本 crate 的 `tests/common`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-platform-windows --test in_process_loop -- --ignored --nocapture`
Expected: 在解锁桌面上 PASS，并打印 p50。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-platform-windows Cargo.lock
git commit -m "feat(platform-windows): media assembly and in-process loop test"
```

---

### Task 16: `yq-bench` 串流场景

两个真实进程（被控端、主控端）走完抓屏到上屏的全链，主控端进程出一份 JSON 报告。命令行只做解析，逻辑都在库里，集成测试直接调库。

**Files:**
- Create: `crates/yq-bench/src/{lib.rs,main.rs,report.rs,stream.rs,first_frame.rs,controlled.rs,controller.rs,scene.rs,capture_exclude.rs,quiet_window.rs}`、`crates/yq-bench/tests/{report.rs,cli.rs,scene.rs,bench_loopback.rs}`
- Delete: Task 1 占位的 `crates/yq-bench/src/main.rs` 内容
- Modify: `crates/yq-bench/Cargo.toml`（开发依赖 `tempfile.workspace = true`；`windows` 用 `workspace = true` 再加特性 `Win32_UI_WindowsAndMessaging`、`Win32_Foundation`，给 `capture_exclude.rs` 用）

**Interfaces:**
- Consumes: Task 5 的 `build_endpoint`；Task 6、7 的会话；Task 9、10 的管线；Task 12–15 的 Windows 类型；Task 14 的 `enable_per_monitor_v2`（两个子进程角色启动时都先调它）。
- Produces:
  - 命令行：
    - `yq-bench stream [--seconds 20] [--width 1920] [--height 1080] [--bitrate-kbps 8000] [--source scene|desktop] [--out <文件>] [--check]`
    - `yq-bench first-frame [--runs 10] [--out <文件>] [--check]`
    - 内部子命令（给 `stream`/`first-frame` 拉起子进程用，不给用户用）：`yq-bench _controlled --ticket-file <文件> --seconds <n> --width .. --height .. --bitrate-kbps .. --source scene|desktop`、`yq-bench _controller --ticket-file <文件> --seconds <n> --report <文件> [--no-window-exclusion]`
  - `yq_bench::report`（移植 `spikes/common/src/report.rs`）: `pub struct Report { pub title: String, pub env: serde_json::Value, pub network_label: String, pub stages: Vec<StageStat>, pub notes: Vec<String> }`、`pub fn write_json(path: &Path, report: &Report) -> std::io::Result<()>`、`pub fn collect_env() -> serde_json::Value`、`pub const NETWORK_LABEL: &str = "loopback";`
  - `yq_bench::report::BenchThresholds { pub glass_to_glass_p50_ms: f64, pub min_fps: f64, pub first_frame_p50_ms: f64 }`（`Default`：20.0、58.0、150.0）、`pub fn check_stream(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>>`、`pub fn check_first_frame(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>>`
  - 主控端报告的阶段名（固定，后续计划沿用）：`glass_to_glass_ms`、`capture_to_recv_ms`、`decode_ms`、`render_ms`、`frame_interval_ms`；`first_frame` 的报告只有 `first_frame_ms`。报告给中位数、95 分位、99 分位、帧数。
  - `pub fn run_stream(opts: StreamOpts) -> Result<Report, String>`、`pub fn run_first_frame(opts: FirstFrameOpts) -> Result<Report, String>`（`StreamOpts`、`FirstFrameOpts` 的定义见下一条）
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Source { Scene, Desktop }`；`#[derive(Debug, Clone)] pub struct StreamOpts { pub seconds: u64, pub width: u16, pub height: u16, pub bitrate_kbps: u32, pub source: Source, pub out: std::path::PathBuf, pub check: bool, pub skip_quiet_window: bool }`；`#[derive(Debug, Clone)] pub struct FirstFrameOpts { pub runs: u32, pub out: std::path::PathBuf, pub check: bool, pub skip_quiet_window: bool }`。`skip_quiet_window` 只给测试用，命令行不暴露：为真时不等安静窗口，报告的 `load` 备注写 `quiet window skipped`，这样的报告不能当作达标依据。
  - `yq_bench::Cli`（clap 派生，从 `lib.rs` 导出；`main.rs` 只 `Cli::parse()` 后调库函数）：`pub enum Command { Stream(StreamArgs), FirstFrame(FirstFrameArgs), #[command(name = "_controlled", hide = true)] Controlled(ControlledArgs), #[command(name = "_controller", hide = true)] Controller(ControllerArgs) }`。`StreamArgs`、`FirstFrameArgs` 是 `#[derive(Args, Debug)]`，各带 `impl From<..> for StreamOpts`/`FirstFrameOpts`（`out` 的默认值在这里算，`skip_quiet_window` 恒为假）。退出码：`--check` 不达标时为 1。
  - `yq_bench::quiet_window::wait_for_quiet_window(cap: Duration) -> QuietOutcome`，`pub enum QuietOutcome { Quiet { since: std::time::SystemTime }, TimedOut }`：每 15 秒用 `std::process::Command` 调一次 `tasklist /FO CSV /NH`，连续 60 秒没有 `cargo.exe`/`rustc.exe`/`media-loop*.exe`/`iroh-probe.exe`/`yq-app-desktop.exe`，以及除自己之外的 `yq-bench.exe`，才算安静。
  - `yq_bench::scene::SceneWindow::new(width: u32, height: u32) -> Result<SceneWindow, String>`、`SceneWindow::tick(&mut self, frame: u32)`（换下一帧画面并重绘）、`SceneWindow::pump_events(&mut self) -> bool`（处理一轮窗口消息，窗口被关掉时返回假）：以 spike 的 `AnimWindow`（`spikes/media-loop/src/anim_window.rs`）为基础改写——它是带边框的 `WS_OVERLAPPEDWINDOW` 窗口、不设位置，这里要 `WS_POPUP`、`WS_EX_TOPMOST`、显式位置 (0,0)。内容是按帧号滚动的斜条纹加帧计数。`crates/` 不得依赖 spike，所以是照着改写而不是引用。
  - `yq_bench::capture_exclude::exclude_window_from_capture(title: &str) -> Result<(), String>`：`FindWindowW` 找到标题对应的窗口后 `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-bench/tests/report.rs`：

```rust
use yq_bench::report::*;
use yq_core::stats::{Samples, StageStat};

fn report_with(stages: &[(&str, f64)]) -> Report {
    Report {
        title: "t".into(), env: serde_json::Value::Null, network_label: NETWORK_LABEL.into(),
        stages: stages.iter().map(|(name, p50)| {
            let mut s = Samples::new();
            s.push(p50);
            StageStat::new(name, "ms", &s)
        }).collect(),
        notes: vec![],
    }
}

#[test]
fn stream_check_passes_at_the_thresholds() {
    let r = report_with(&[("glass_to_glass_ms", 20.0), ("frame_interval_ms", 17.2)]);
    assert_eq!(check_stream(&r, &BenchThresholds::default()), Ok(()));
}

#[test]
fn stream_check_names_each_missed_threshold() {
    let r = report_with(&[("glass_to_glass_ms", 20.1), ("frame_interval_ms", 18.0)]);
    let misses = check_stream(&r, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 2);
    assert!(misses[0].contains("glass_to_glass_ms") && misses[1].contains("fps"));
}
```

`crates/yq-bench/tests/cli.rs`：用 `Cli::parse_from(["yq-bench", "stream"])` 断言默认值是 20 秒、1920×1080、8000 kbit/s、`source = scene`、`check = false`；`first-frame` 默认 10 次。

`crates/yq-bench/tests/scene.rs`（`#[ignore]`）：窗口能建出来，`pump_events` 返回真。

`crates/yq-bench/tests/bench_loopback.rs`（`#[ignore]`，需要桌面）：

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn short_stream_run_produces_a_report() {
    let dir = tempfile::tempdir().unwrap();
    let report = yq_bench::run_stream(yq_bench::StreamOpts {
        seconds: 4, width: 1280, height: 720, bitrate_kbps: 4000,
        source: yq_bench::Source::Scene, out: dir.path().join("r.json"), check: false,
        skip_quiet_window: true, // 在 cargo test 里跑，cargo.exe 自己就在任务列表里，等不到安静窗口
    }).unwrap();
    let g2g = report.stages.iter().find(|s| s.name == "glass_to_glass_ms").expect("glass_to_glass_ms");
    assert!(g2g.count > 0, "no frame was measured");
    assert!(report.notes.iter().any(|n| n.contains("present route")));
    assert!(std::path::Path::new(&dir.path().join("r.json")).exists());
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-bench --test report --test cli`
Expected: 编译失败。

- [ ] **Step 3: 实现**

- `run_stream`/`run_first_frame` 开头：`opts.skip_quiet_window` 为假时 `wait_for_quiet_window(45 分钟)`，结果写进报告的 `load` 备注；为真时备注写 `quiet window skipped`。
- `_controlled`：开 DPI 感知；`build_endpoint`（中继关闭、绑 `127.0.0.1:0`、`accept`）；`generate_token`、`new_ticket`，票据文本先写进 `<ticket-file>.tmp` 再改名成 `--ticket-file`（读的一方不会读到半截）；`source = scene` 时起 `SceneWindow`（960×540），建窗口的那个线程每 16ms 调一次 `tick` 和 `pump_events`；`accept_controller`（用它自己的 `ACCEPT_TIMEOUT`，30 秒足够——`_controller` 两秒内就会被拉起），拿到会话后 `controlled_media` + `run_sender`，跑满 `--seconds` 停止。
- `_controller`：开 DPI 感知；等票据文件出现（最多 60 秒）；`build_endpoint`（不接连接）；`spawn_ui_thread` 里用 `slint::slint!`（宏体第一行 `#[edition = "1.19"]`）建一个 `frame`/`stats` 两属性的窗口，尺寸等于编码尺寸（物理像素），标题 `YQbench controller`，建 `VideoView` 和 `SlintPresenter`；窗口出来后调 `exclude_window_from_capture`（除非 `--no-window-exclusion`），失败时把原因写进报告的备注而不是中止；记下 `t0 = monotonic_ns()` 再 `connect_controller`；`controller_decoder` + `run_receiver`；每 100ms 用 `set_stats` 更新浮层文字；跑满 `--seconds` 停止，写报告。
- 报告的阶段定义（都来自 `FrameTrace`，时钟换算用会话的 `clock()`）：`glass_to_glass_ms` = 渲染完成 − 采集；`capture_to_recv_ms` = 负载收齐 − 采集；`decode_ms` = 解码完成 − 负载收齐；`render_ms` = 渲染完成 − 提交；`frame_interval_ms` = 相邻两帧提交时刻之差；`first_frame_ms` = 第一帧渲染完成 − `t0`。`fps` = 追踪记录条数 ÷ 时钟同步建立后的时长。
- 报告备注固定包含：`source`、`present route`、`controller window excluded from capture`、`clock rtt p50`、收帧回报的四个计数、`build profile`、`measured_at_system_ms`、`load`（安静窗口的起始时间，或 `measured under concurrent load`；环境变量 `YQ_BENCH_LOAD_NOTE` 可覆盖）、主显示器的分辨率和刷新率。
- `stream`：临时目录里放票据文件；按上面的规则等安静窗口；再拉起 `_controlled`（多给 2 秒）和 `_controller`（同一可执行文件，`std::env::current_exe()`），等两者退出（上限 秒数 + 60 秒）；读主控端报告，打印一张表，`--out` 默认是 `docs/bench/reports/stream-<宽>x<高>-<源>.json`；`--check` 时调 `check_stream`。
- `first-frame`：同样先按规则等安静窗口。一个 `_controlled` 接受连续 `runs` 次连接：每次先删除票据文件，再生成新令牌、写新票据（照旧先写 `.tmp` 再改名），然后 `accept_controller`——不清掉旧文件的话，下一个 `_controller` 可能拿着上一轮的令牌去连，被拒绝后这一次就白测了。依次拉起 `runs` 个 `_controller`（`--seconds 2`），每个退出后再起下一个；汇总 p50/p95；`--check` 时调 `check_first_frame`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-bench && cargo test -p yq-bench --test scene --test bench_loopback -- --ignored --nocapture`
Expected: 不忽略的测试通过；忽略的在解锁桌面上通过，`bench_loopback` 打印出的帧数大于 0。

- [ ] **Step 5: Commit**

```bash
git add crates Cargo.lock
git commit -m "feat(bench): stream scenario with two real processes and a JSON report"
```

---

### Task 17: 最小桌面应用

**Files:**
- Create: `crates/yq-app-desktop/ui/{main_window.slint,stream_window.slint}`、`crates/yq-app-desktop/src/{lib.rs,main.rs,ui.rs,controlled.rs,controller.rs,paths.rs}`、`crates/yq-app-desktop/build.rs`、`crates/yq-app-desktop/tests/{cli.rs,app_smoke.rs}`
- Delete: Task 1 占位的 `crates/yq-app-desktop/src/main.rs` 内容
- Modify: `crates/yq-app-desktop/Cargo.toml`（加 `slint.workspace = true` 和构建依赖 `slint-build`；`windows`：`workspace = true` 加特性 `Win32_System_DataExchange`、`Win32_System_Memory`、`Win32_System_Ole`）

**Interfaces:**
- Consumes: Task 5–7、9、10、12–16 的公开接口。
- Produces:
  - 命令行：`yq-app-desktop controlled [--relay disabled|default] [--display 0] [--width 1920] [--height 1080] [--bitrate-kbps 8000]`、`yq-app-desktop controller <票据> [--no-pin] [--exit-after-first-frame]`（最后一个只给冒烟测试用）。解析放在 `lib.rs`（导出 `Cli`，clap 派生），`main.rs` 只调 `Cli::parse()`，`tests/cli.rs` 用 `Cli::parse_from` 断言默认值。
  - `yq_app_desktop::paths::data_dir() -> Result<PathBuf, std::io::Error>`：`%LOCALAPPDATA%\YQdesk`，不存在就建。
  - `#[derive(Debug, Clone)] pub struct ControlledOpts { pub relay: RelayOpt, pub display: u8, pub width: u16, pub height: u16, pub bitrate_kbps: u32 }`、`#[derive(Debug, Clone)] pub struct ControllerOpts { pub ticket: String, pub no_pin: bool, pub exit_after_first_frame: bool }`
  - `yq_app_desktop::controlled::run(opts: ControlledOpts) -> Result<(), AppError>`、`yq_app_desktop::controller::run(opts: ControllerOpts) -> Result<(), AppError>`，`#[derive(Debug, thiserror::Error)] pub enum AppError { #[error("startup: {0}")] Startup(String), #[error(transparent)] Connect(#[from] yq_core::transport::controller::ConnectError), #[error(transparent)] Platform(#[from] yq_core::platform::PlatformError) }`
  - `ui/main_window.slint`：`export component MainWindow inherits Window`，属性 `ticket: string`、`status: string`、`detail: string`，回调 `copy-ticket`、`new-ticket`、`disconnect`。布局：标题"YQdesk"、只读可选中的票据文本框、按钮"复制""重新生成""断开"、状态行、明细行。
  - `ui/stream_window.slint`：`export component StreamWindow inherits Window`，属性 `frame: image`、`stats: string`、`status: string`。画面铺满窗口，右上角半透明统计浮层（照 `spikes/media-loop/ui/spike.slint`），画面出来之前居中显示 `status`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/cli.rs`：用 `Cli::parse_from` 断言 `controlled` 的默认值（中继 `default`、显示器 0、1920×1080、8000）；`controller` 必须带票据文本。

`crates/yq-app-desktop/tests/app_smoke.rs`（`#[ignore]`，需要桌面）。可执行文件这样找：`std::env::current_exe()` 在 `target/debug/deps/` 下，上两级目录里的 `yq-app-desktop.exe` 就是（第一步的 `cargo test -p yq-app-desktop` 已经把它编出来）。被控端加 `--relay disabled`、主控端加 `--no-pin`：冒烟测试不触网，也不往用户的 `%LOCALAPPDATA%\YQdesk` 里写公钥记录。

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn controller_shows_a_frame_from_a_controlled_process() {
    // 1. 拉起 `yq-app-desktop controlled --relay disabled --width 1280 --height 720`，
    //    读它的标准输出里以 "TICKET " 开头的那一行。
    // 2. 拉起 `yq-app-desktop controller <票据> --no-pin --exit-after-first-frame`。
    // 3. 主控端进程在 20 秒内以 0 退出，标准输出有 "FIRST_FRAME <毫秒>" 一行，数值能解析。
    // 4. 结束前杀掉被控端子进程。
}
```

- [ ] **Step 2: 确认测试失败**

Run: `cargo test -p yq-app-desktop --test cli --test app_smoke`
Expected: 编译失败。

- [ ] **Step 3: 实现**

- `main.rs`：`enable_per_monitor_v2`，`tracing` 输出到标准错误和 `data_dir()/yqdesk.log`，解析参数后调库。
- `controlled.rs`：`spawn_ui_thread` 建 `MainWindow`；`build_endpoint`（`--relay` 决定中继，默认走 iroh 的公共中继）；生成令牌和票据，显示在窗口里并打印一行 `TICKET <票据>`。循环：`accept_controller`，结果为 `Rejected(reason)` 或 `Busy` 时把原因写进 `status` 后继续等；拿到会话就把 `status` 设成"已连接"，起 `controlled_media` + `run_sender`，等 `wait_closed` 后停管线、换新令牌和新票据。"重新生成"按钮做同样的事；"断开"按钮调 `session.close()`；"复制"把票据文本放进剪贴板（`windows` 特性 `Win32_System_DataExchange`、`Win32_System_Memory`、`Win32_System_Ole`；格式号写 `CF_UNICODETEXT.0 as u32`，`GlobalAlloc` 返回 `HGLOBAL` 而 `SetClipboardData` 收 `Option<HANDLE>`，用 `HANDLE(h.0)` 转换）。窗口尺寸一律用物理像素设置（`window().set_size(slint::WindowSize::PhysicalSize { .. })`）。
- `controller.rs`：`PinStore::open(data_dir())`（`--no-pin` 时不建）；`spawn_ui_thread` 里先建一个 640×360 的 `StreamWindow` 显示"连接中…"，握手成功后把窗口改成协商出的编码尺寸，建 `VideoView` 和 `SlintPresenter`；`connect_controller`（标签用票据里节点公钥的 JSON 字符串）；`IdentityChanged` 时把两个公钥写进 `status` 并以非 0 退出（让用户确认的界面留给计划 B）；`Busy` 同样显示后退出；成功后 `controller_decoder` + `run_receiver`，每 200ms 更新浮层；窗口被关掉或连接断开就停管线退出。`--exit-after-first-frame` 时在 `first_frame` 变成 `Some` 后打印 `FIRST_FRAME <毫秒>` 并以 0 退出。
- `ui.rs`：在界面线程里创建组件，返回带 `slint::Weak` 的句柄给工作线程，更新一律走 `slint::invoke_from_event_loop`。

- [ ] **Step 4: 验证**

Run: `cargo test -p yq-app-desktop && cargo test -p yq-app-desktop --test app_smoke -- --ignored --nocapture`
Expected: 不忽略的测试通过；忽略的在解锁桌面上通过。

- [ ] **Step 5: Commit**

```bash
git add crates Cargo.lock
git commit -m "feat(app-desktop): minimal controlled and controller windows"
```

---

### Task 18: 测量、结果文档与设计文档回写

**Files:**
- Create: `tools/run-phase1a-bench.ps1`、`docs/bench/phase1a-results.md`、`docs/bench/reports/` 下的报告
- Modify: `docs/superpowers/specs/2026-12-16-yqdesk-design.md`（第 8 节第 1 步一行；7.3、7.5 里本计划新证实的内容）

**Interfaces:**
- Consumes: Task 16 的命令和报告。

**计划 A 的通过标准**

| 编号 | 命令 | 标准 |
|---|---|---|
| A-1 | `yq-bench stream --seconds 30 --width 1920 --height 1080 --source scene --check` | `glass_to_glass_ms` 中位数 ≤ 20ms，帧率 ≥ 58 |
| A-2 | `yq-bench first-frame --runs 10 --check` | `first_frame_ms` 中位数 ≤ 150ms |
| A-3 | 以上两份报告和 `tools/run-phase1a-bench.ps1` 已提交 | 别人照着脚本能复现 |

同机回环、内部时间戳（渲染完成为止，不含显示器扫描），报告里必须这样标。2560×1600 和 `--source desktop` 两个场景只记录不设门槛。

- [ ] **Step 1: 写基准脚本**

`tools/run-phase1a-bench.ps1`：`cargo build --release -p yq-bench -p yq-app-desktop`；然后按顺序跑下面四条，每条之前重新等安静窗口（`yq-bench` 自己会等，上限 45 分钟）：

```powershell
target\release\yq-bench.exe first-frame --runs 10 --check --out docs/bench/reports/phase1a-first-frame.json
target\release\yq-bench.exe stream --seconds 30 --width 1920 --height 1080 --source scene --check --out docs/bench/reports/phase1a-stream-1080p-scene.json
target\release\yq-bench.exe stream --seconds 30 --width 1920 --height 1080 --source desktop --out docs/bench/reports/phase1a-stream-1080p-desktop.json
target\release\yq-bench.exe stream --seconds 30 --width 2560 --height 1600 --source scene --out docs/bench/reports/phase1a-stream-2560x1600-scene.json
```

- [ ] **Step 2: 在解锁的桌面上跑**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/run-phase1a-bench.ps1`
Expected: 四份报告落在 `docs/bench/reports/`；前两条带 `--check` 的退出码是 0。脚本运行期间不要碰鼠标键盘。

- [ ] **Step 3: A-1 不达标时按这个顺序查**

1. 确认是 release 构建、报告的 `load` 备注是安静窗口。
2. 看 `capture_to_recv_ms`：它包含转换和编码，应当接近第 0 步串行链里"转换 1.8 + 编码 8.6"的量级（1080p）。高出 3ms 以上，就去查采集的拷贝和编码的转换是不是在抢同一个立即上下文。
3. 看 `render_ms`：1080p 下超过 5ms，就查是不是一帧触发了两次重绘。
4. 以上都不是，再动线程结构。
查出来的原因和处理写进结果文档。查不出就如实记"未达标"，不调门槛。

- [ ] **Step 4: 写结果文档**

`docs/bench/phase1a-results.md`，固定六节：一、命令与环境；二、结果表（每个场景的中位数、95 分位、99 分位、帧数、帧率、首帧）；三、对照上面的通过标准；四、分环拆解，以及和第 0 步串行链 14.1ms 的对比；五、未验证项和原因（真实网络、外部拍摄的玻璃到玻璃延迟、4K、HEVC、第二台电脑）；六、给计划 B、C 的输入。每个数字旁边写它来自哪份报告。

- [ ] **Step 5: 回写设计文档**

- 第 8 节第 1 步一行末尾加 `**计划 A 结果（<日期>，同机回环，docs/bench/phase1a-results.md）**：<A-1、A-2 的实测值和是否达标>；键鼠、剪贴板、弱网留给计划 B、C`。
- 7.3 里"每帧一路""迟到作废""关键帧按需"三条：实现已落地，补一句实测依据（迟到帧的作废时延、关键帧恢复用了几帧）。
- 7.5 延迟预算那句补上"跨进程回环实测"的数字。
- 只改这三处；其余【待验证】原样保留。

- [ ] **Step 6: 全量检查**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/check.ps1`
Expected: fmt、clippy、全部默认测试通过。另跑一遍 `cargo test -p yq-platform-windows -p yq-bench -p yq-app-desktop -- --ignored --skip dxgi_returns_none`，在解锁桌面上全部通过；最后按 Task 12 的办法盖屏单独跑 `dxgi_returns_none_on_static_screen`。

- [ ] **Step 7: Commit**

```bash
git add tools/run-phase1a-bench.ps1 docs/bench docs/superpowers/specs/2026-12-16-yqdesk-design.md
git commit -m "docs: phase 1A results and spec write-back"
```

---

## 完成定义

Task 18 之后：对 `phase1a-stream` 做一次整体审阅（从 `main` 分叉点到头），修复、复审；然后请用户确认后再并入 `main`。不推送。

