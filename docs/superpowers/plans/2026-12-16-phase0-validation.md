# 第 0 步：环境与验证 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在开发机上装好 Rust 工具链，用两个可丢弃的原型量出决定第 1 步设计的数字，并记录 CrossDesk 的基线。

**Architecture:** 原型代码放在 `spikes/` 下，可丢弃，不进产品 crate。两个原型各是一个命令行程序，逻辑都在各自的 lib 里，`main.rs` 只做命令行解析。程序带测量开关，跑完输出 JSON 报告。数字和结论写进 `docs/spikes/` 和 `docs/baseline/`，并回写设计文档里的【待验证】项。

**Tech Stack:** Rust stable（MSVC 工具链，2024 版）；`windows` crate（D3D11、DXGI、Media Foundation、Windows.Graphics.Capture、Win32 窗口）；`slint` ~1.19（特性 `unstable-wgpu-30`，内置 wgpu 30）；`iroh` 1.7；`iroh-relay`；tokio；serde、serde_json；clap。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。第 8 节的“第 0 步细分”是本计划的直接依据。

本计划只覆盖第 0 步。第 1 步的计划等第 0 步的数字出来再写，因为上屏走哪条路、抓屏用哪个接口都由这里的实测决定。

## Global Constraints

- 工具链：Rust stable，目标 `x86_64-pc-windows-msvc`。不用 GNU 工具链。
- 目标系统：Windows 10 2004 及以上，64 位。原型如果用了比它新的接口，要在结论文档里标注。
- 依赖许可：不引入 GPL 依赖。
- 可丢弃：`spikes/` 下的代码是原型。不做完整的测试，只做本计划列出的自检；需要显卡或桌面的测试标 `#[ignore]`，在这台机器上用 `--ignored` 跑。
- 性能数字必须可复现：每个数字都来自一条写在结论文档里的命令；报告 JSON 存进 `docs/spikes/reports/`。
- 时钟：原型内部的时间戳一律用 `std::time::Instant`（经 Task 2 的 `now_ms`）。跨进程的时间戳用 `SystemTime` 的毫秒数（`system_time_ms`），并在报告里注明。
- 样本量：延迟类指标每档至少 600 帧；连接类指标至少 20 次。报告给中位数、95 分位、99 分位。
- GPU 计时：取时间戳之前必须等 GPU 做完（Task 3 的 `gpu_flush_and_wait`），否则数字偏小。
- 验证不了的标“未验证”，不猜，写明原因（缺第二台电脑、缺 4K 屏、缺云服务器等）。
- 单个文件不超过 2000 行。
- 提交：每个任务结束时在分支 `phase0-validation` 上本地提交一次，不推送。
- 开发机的现状见设计文档第 4 节第 2 条：只有 Intel 核显、一块 60Hz 的 3K 屏、有线千兆、Wi-Fi 7，没有第二台电脑。
- `media-loop` 的测试文件开头统一导入 `windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG}`，下文的测试代码不再重复写。

## Review Focus

1. 机器上有两块显示适配器（Intel Arc 核显，和“GameViewer Virtual Display Adapter”虚拟显示器）。选错显卡，后面的零拷贝会全断。Task 3 的 `pick_render_gpu_matches_primary_monitor` 钉住。
2. GPU 的工作是异步的。不等它做完就取时间戳，延迟会被低估。Task 3 的 `gpu_flush_and_wait_actually_waits` 钉住。
3. 抓屏接口给的帧时间和进程里的 `Instant` 不是同一个原点，直接相减得到的是垃圾。Task 4 的 `frame_latency_is_sane` 钉住。
4. 画面静止时抓屏不出新帧。按“每 16.7ms 一帧”假设写的管线会卡死或空转。Task 5 的 `dxgi_returns_none_on_static_screen` 钉住，并把“产品要按需补帧”记进结论。
5. 两个端点跑在同一台机器上时，量到的是回环，不是网络。把它当成网络数字会高估 iroh。Task 12 的 `report_is_labelled_loopback` 钉住。

---

### Task 1: 工具链与仓库骨架（对应 0.1）

**Files:**
- Create: `.gitignore`, `Cargo.toml`, `rust-toolchain.toml`, `spikes/toolchain-check/Cargo.toml`, `spikes/toolchain-check/src/main.rs`, `docs/spikes/reports/.gitkeep`
- 一并提交（已存在）: `docs/superpowers/specs/2026-12-16-yqdesk-design.md`, `docs/superpowers/plans/2026-12-16-phase0-validation.md`

**Interfaces:**
- Produces: Cargo 工作区（成员 `spikes/*`，`resolver = "3"`，`edition = "2024"`）；分支 `phase0-validation`；`toolchain-check` 程序，输出 JSON：`{"rustc": "...", "dxgi_adapters": [{"name": "...", "vendor_id": 0, "adapter_luid": "..."}], "wgpu_adapters": [{"backend": "...", "name": "...", "device_type": "..."}]}`。

- [ ] **Step 1: 安装 rustup（不需要管理员）**

Run（PowerShell）: `winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements`，然后开一个新终端运行 `rustup default stable-x86_64-pc-windows-msvc && rustup component add rustfmt clippy`
Expected: `rustc --version` 输出 `rustc 1.xx.x (...)`

- [ ] **Step 2: 安装 VS 2022 C++ 生成工具（需要管理员）**

会弹 UAC，需要用户点“是”。下载 6–8GB，要 20–60 分钟。
Run: `winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"`
Expected: 退出码 0 或 3010；`ls "/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/VC/Tools/MSVC"` 有版本目录；`ls "/c/Program Files (x86)/Windows Kits/10/Include"` 有 `10.0.22621.0` 或更高。

- [ ] **Step 3: 初始化仓库并提交文档**

Run: `git init -b main && git checkout -b phase0-validation`
写 `.gitignore`（至少：`/target/`、`*.pdb`）和 `rust-toolchain.toml`（`[toolchain]` 下 `channel = "stable"`、`targets = ["x86_64-pc-windows-msvc"]`）。
Run: `git add .gitignore rust-toolchain.toml docs && git commit -m "docs: add YQdesk design spec and phase 0 plan"`
Expected: `git log --oneline` 有 1 条提交。

- [ ] **Step 4: 建工作区和 `toolchain-check`**

写根 `Cargo.toml`：`[workspace]` 下 `members = ["spikes/*"]`、`resolver = "3"`；`[workspace.package]` 下 `edition = "2024"`。
`spikes/toolchain-check` 依赖：`windows`（crates.io 当前最新的稳定版，版本进 `Cargo.lock`；特性 `Graphics_Dxgi`、`Graphics_Direct3D`、`Win32_Foundation`、`Win32_System_Com`）、`wgpu = "30"`、`serde_json = "1"`。
程序用 `CreateDXGIFactory1` 枚举 `IDXGIAdapter1`，用 `wgpu::Instance::default().enumerate_adapters(wgpu::Backends::all())` 枚举 wgpu 适配器，按 Interfaces 的 JSON 格式输出。

- [ ] **Step 5: 验证能编译、能运行**

Run: `cargo run -p toolchain-check`
Expected: DXGI 列表里有 `"Intel(R) Arc(TM) 130T GPU"`；wgpu 列表里有同名适配器，backend 是 `Dx12`。

- [ ] **Step 6: 记录环境**

新建 `docs/spikes/2026-12-16-phase0-results.md`，写入：rustc 版本、`windows` 和 wgpu 的版本号、Step 5 的 JSON 原文。

- [ ] **Step 7: Commit**

```bash
git add -A
git commit -m "chore: workspace skeleton and toolchain check"
```

---

### Task 2: 测量公共库

两个原型共用：样本统计、JSON 报告、时钟换算、环境信息。

**Files:**
- Create: `spikes/common/Cargo.toml`（包名 `spike-common`）, `spikes/common/src/lib.rs`, `spikes/common/src/stats.rs`, `spikes/common/src/report.rs`
- Test: `spikes/common/src/stats.rs`（内嵌测试）, `spikes/common/tests/report.rs`

**Interfaces:**
- Produces:

```rust
pub struct Samples { /* Vec<f64> */ }
impl Samples {
    pub fn new() -> Self;
    pub fn push(&mut self, value: f64);
    pub fn len(&self) -> usize;
    pub fn percentile(&self, p: f64) -> Option<f64>;   // p 取 0–100，线性插值
    pub fn mean(&self) -> Option<f64>;
    pub fn max(&self) -> Option<f64>;
}
#[derive(serde::Serialize)]
pub struct StageStat {
    pub name: String, pub unit: String, pub count: usize,
    pub p50: Option<f64>, pub p95: Option<f64>, pub p99: Option<f64>,
    pub mean: Option<f64>, pub max: Option<f64>,
}
impl StageStat { pub fn new(name: &str, unit: &str, samples: &Samples) -> Self; }
#[derive(serde::Serialize)]
pub struct Report {
    pub title: String,
    pub env: serde_json::Value,          // collect_env() 的结果
    pub network_label: String,           // 见 Task 12 的 report_is_labelled_loopback
    pub stages: Vec<StageStat>,
    pub notes: Vec<String>,
}
pub fn write_json(path: &std::path::Path, report: &Report) -> std::io::Result<()>;
pub fn now_ms(origin: std::time::Instant) -> f64;
pub fn system_time_ms() -> f64;          // Unix 毫秒，跨进程用
pub fn collect_env() -> serde_json::Value;   // 键：cpu、ram_gb、os_build、on_ac
```

- [ ] **Step 1: 写失败的测试**

`spikes/common/src/stats.rs`：

```rust
#[test]
fn percentile_interpolates_linearly() {
    let mut s = Samples::new();
    for v in 1..=10 { s.push(v as f64); }
    assert_eq!(s.percentile(0.0), Some(1.0));
    assert_eq!(s.percentile(50.0), Some(5.5));
    assert!((s.percentile(95.0).unwrap() - 9.55).abs() < 1e-9);
    assert_eq!(s.max(), Some(10.0));
}

#[test]
fn empty_samples_have_no_statistics() {
    let s = Samples::new();
    assert_eq!(s.len(), 0);
    assert_eq!(s.percentile(50.0), None);
    assert_eq!(s.mean(), None);
}
```

`spikes/common/tests/report.rs`：

```rust
#[test]
fn report_json_has_every_required_field() {
    let mut s = spike_common::Samples::new();
    for v in 1..=100 { s.push(v as f64); }
    let report = spike_common::Report {
        title: "t".into(),
        env: spike_common::collect_env(),
        network_label: "loopback".into(),
        stages: vec![spike_common::StageStat::new("encode", "ms", &s)],
        notes: vec![],
    };
    let path = std::env::temp_dir().join("spike_common_report_test.json");
    spike_common::write_json(&path, &report).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["network_label"], "loopback");
    assert_eq!(v["stages"][0]["name"], "encode");
    assert_eq!(v["stages"][0]["p50"], 50.5);
    assert!(v["env"]["on_ac"].is_boolean());
    assert!(v["env"]["cpu"].is_string());
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p spike-common`
Expected: FAIL，报 `Samples`、`Report` 未定义。

- [ ] **Step 3: 实现 `stats.rs` 和 `report.rs`**

`collect_env` 的取法：CPU 型号读注册表 `HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0` 的 `ProcessorNameString`；是否接交流电用 `GetSystemPowerStatus`；内存和系统版本用 `GlobalMemoryStatusEx` 和 `RtlGetVersion`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p spike-common`
Expected: PASS，3 个测试。

- [ ] **Step 5: Commit**

```bash
git add spikes/common Cargo.toml Cargo.lock
git commit -m "feat(spikes): shared stats and report helpers"
```

---

### Task 3: D3D11 设备与 GPU 纹理（合成画面）

建立 `media-loop` 原型，先量清楚一件事：把一帧画面在显存和内存之间搬一次要多久。这是“不走零拷贝”的代价。

**Files:**
- Create: `spikes/media-loop/Cargo.toml`, `spikes/media-loop/src/lib.rs`（导出全部模块）, `spikes/media-loop/src/main.rs`, `spikes/media-loop/src/args.rs`, `spikes/media-loop/src/d3d11.rs`, `spikes/media-loop/src/gpu_wait.rs`, `spikes/media-loop/src/synth.rs`
- Test: `spikes/media-loop/tests/gpu.rs`

**Interfaces:**
- Consumes: Task 2 的 `Samples`、`StageStat`、`Report`、`write_json`、`collect_env`。
- Produces:

```rust
// d3d11.rs
pub struct Gpu {
    pub device: ID3D11Device,            // windows::Win32::Graphics::Direct3D11
    pub context: ID3D11DeviceContext,
    pub adapter: DXGI_ADAPTER_DESC1,     // windows::Win32::Graphics::Dxgi
}
pub fn pick_render_gpu() -> windows::core::Result<Gpu>;   // 驱动主显示器的那块显卡
pub fn create_nv12_texture(device: &ID3D11Device, w: u32, h: u32, bind: D3D11_BIND_FLAG, misc: D3D11_RESOURCE_MISC_FLAG) -> windows::core::Result<ID3D11Texture2D>;
pub fn create_bgra_texture(device: &ID3D11Device, w: u32, h: u32, bind: D3D11_BIND_FLAG, misc: D3D11_RESOURCE_MISC_FLAG) -> windows::core::Result<ID3D11Texture2D>;
pub fn upload_bytes(context: &ID3D11DeviceContext, tex: &ID3D11Texture2D, data: &[u8], row_bytes: u32) -> windows::core::Result<()>;      // CPU → GPU
pub fn readback_bytes(context: &ID3D11DeviceContext, tex: &ID3D11Texture2D, row_bytes: u32, rows: u32) -> windows::core::Result<Vec<u8>>;  // GPU → CPU，经 staging 纹理；每行拷 row_bytes 字节，纹理自己的行距由实现处理

// gpu_wait.rs
pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> windows::core::Result<()>;   // Flush，再用 D3D11_QUERY_EVENT 等 GPU 做完

// synth.rs
pub fn make_bgra_pattern(w: u32, h: u32, frame_no: u32) -> Vec<u8>;        // 已知图案：色块、渐变、随帧号移动的方块
pub fn make_nv12_pattern(w: u32, h: u32, frame_no: u32) -> Vec<u8>;        // Y 平面是横向渐变，UV 平面填 128，另有一块细节区随 frame_no 移动，保证每帧都不同
```

- [ ] **Step 1: 写失败的测试**

`spikes/media-loop/tests/gpu.rs`，三个测试都标 `#[ignore = "需要真实显卡"]`：

```rust
#[test]
#[ignore = "需要真实显卡"]
fn pick_render_gpu_matches_primary_monitor() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let name = String::from_utf16_lossy(&gpu.adapter.Description);
    assert!(!name.contains("Basic Render") && !name.contains("Virtual"), "选中了 {name}");
    assert_eq!(gpu.adapter.VendorId, 0x8086, "这台开发机上应是 Intel 核显，选中了 {name}");
}

#[test]
#[ignore = "需要真实显卡"]
fn upload_then_readback_round_trips() {
    let (w, h) = (256u32, 256u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let data = media_loop::synth::make_nv12_pattern(w, h, 0);
    media_loop::d3d11::upload_bytes(&gpu.context, &tex, &data, w).unwrap();
    media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    let back = media_loop::d3d11::readback_bytes(&gpu.context, &tex, w, h * 3 / 2).unwrap();
    assert_eq!(back.len(), data.len());
    assert!(back.iter().zip(&data).all(|(a, b)| a.abs_diff(*b) <= 1));
}

#[test]
#[ignore = "需要真实显卡"]
fn gpu_flush_and_wait_actually_waits() {
    // 连续做 32 次 4K NV12 纹理之间的拷贝，然后等。等的耗时应明显大于 0。
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let a = media_loop::d3d11::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let b = media_loop::d3d11::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let t0 = std::time::Instant::now();
    for _ in 0..32 { gpu.context.CopyResource(&b, &a); }
    media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    assert!(t0.elapsed().as_secs_f64() * 1000.0 > 0.05);
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored`
Expected: 编译失败，`d3d11`、`gpu_wait`、`synth` 模块不存在。

- [ ] **Step 3: 实现 `d3d11.rs`、`gpu_wait.rs`、`synth.rs`**

`pick_render_gpu`：枚举 `IDXGIAdapter1`，对每块枚举 `IDXGIOutput`，选 `DXGI_OUTPUT_DESC.DesktopCoordinates` 覆盖点 (0,0) 的第一块（主显示器）。跳过描述里含 `Microsoft Basic Render Driver` 的软件适配器。
`create_nv12_texture`：`DXGI_FORMAT_NV12`，`D3D11_USAGE_DEFAULT`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop -- --ignored`
Expected: PASS，3 个测试。

- [ ] **Step 5: 实现 `main.rs` 的 `--mode synthetic`**

`args.rs` 用 clap 定义：`--mode`、`--width`、`--height`、`--frames`（默认 600）、`--out`。
每帧记录三段耗时，每段量完都调 `gpu_flush_and_wait`：
- `upload_bgra_ms`：`make_bgra_pattern` 的结果经 `upload_bytes` 传到一张 BGRA 纹理。
- `readback_nv12_ms`：一张 NV12 纹理经 `readback_bytes` 读回。
- `readback_bgra_ms`：那张 BGRA 纹理经 `readback_bytes` 读回。
报告的 `env` 用 `collect_env()`，`network_label` 填 `"none"`。

- [ ] **Step 6: 三个分辨率各跑一遍**

Run:
```bash
cargo run -p media-loop -- --mode synthetic --width 1920 --height 1080 --frames 600 --out docs/spikes/reports/synthetic-1080p.json
cargo run -p media-loop -- --mode synthetic --width 3072 --height 1920 --frames 600 --out docs/spikes/reports/synthetic-3k.json
cargo run -p media-loop -- --mode synthetic --width 3840 --height 2160 --frames 600 --out docs/spikes/reports/synthetic-4k.json
```
Expected: 三个 JSON 都有 `upload_bgra_ms`、`readback_nv12_ms`、`readback_bgra_ms` 三项，`count` 都是 600。

- [ ] **Step 7: Commit**

```bash
git add spikes/media-loop docs/spikes/reports Cargo.lock
git commit -m "feat(spikes): D3D11 device, textures and CPU copy cost"
```

---

### Task 4: WGC 抓屏

**Files:**
- Create: `spikes/media-loop/src/capture.rs`（`Capture` 接口和 `CapturedFrame`）, `spikes/media-loop/src/capture_wgc.rs`, `spikes/media-loop/src/anim_window.rs`
- Modify: `spikes/media-loop/src/main.rs`（加 `--mode capture`、`--source wgc`、`--seconds`）
- Test: `spikes/media-loop/tests/capture.rs`

**Interfaces:**
- Consumes: Task 3 的 `Gpu`、`pick_render_gpu`。
- Produces:

```rust
// capture.rs
pub struct CapturedFrame {
    pub texture: ID3D11Texture2D,       // BGRA，抓屏接口给的
    pub width: u32,
    pub height: u32,
    pub captured_at: std::time::Instant,   // 由系统给的帧时间换算到本进程的 Instant
    pub received_at: std::time::Instant,
}
pub trait Capture {
    fn size(&self) -> (u32, u32);
    fn next_frame(&mut self, timeout: std::time::Duration) -> windows::core::Result<Option<CapturedFrame>>;
}

// capture_wgc.rs
pub struct WgcCapture { /* Direct3D11CaptureFramePool、GraphicsCaptureSession、GraphicsCaptureItem */ }
impl WgcCapture {
    pub fn new(gpu: &Gpu, monitor_index: u32) -> windows::core::Result<Self>;
}
impl Capture for WgcCapture { /* 用 TryGetNextFrame 轮询；帧的表面经 IDirect3DDxgiInterfaceAccess 取出 ID3D11Texture2D */ }

// anim_window.rs
pub struct AnimWindow { pub hwnd: windows::Win32::Foundation::HWND }
impl AnimWindow {
    pub fn new(width: u32, height: u32) -> Result<Self, String>;   // 一个 GDI 小窗口
    pub fn tick(&mut self, frame_no: u32);                           // 每 tick 移动一个色块，保证屏幕在变
    pub fn pump_events(&mut self) -> bool;
}
```

`captured_at` 的换算：`Direct3D11CaptureFrame::SystemRelativeTime` 和 `Instant` 都基于 `QueryPerformanceCounter`。创建抓屏时记下一对基准（某一刻的 `QueryPerformanceCounter` 值和 `Instant::now()`），用它换算。

- [ ] **Step 1: 写失败的测试**

`spikes/media-loop/tests/capture.rs`：

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn frame_latency_is_sane() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut win = media_loop::anim_window::AnimWindow::new(320, 240).unwrap();
    let mut cap = media_loop::capture_wgc::WgcCapture::new(&gpu, 0).unwrap();
    let mut latency = spike_common::Samples::new();
    for i in 0..180u32 {
        win.tick(i);
        win.pump_events();
        if let Some(f) = cap.next_frame(std::time::Duration::from_millis(500)).unwrap() {
            let ms = (f.received_at - f.captured_at).as_secs_f64() * 1000.0;
            assert!((0.0..1000.0).contains(&ms), "帧延迟 {ms}ms 不合理，时钟换算错了");
            latency.push(ms);
        }
    }
    assert!(latency.len() >= 60, "只抓到 {} 帧", latency.len());
    println!("capture latency p50 = {:?}", latency.percentile(50.0));
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored frame_latency_is_sane`
Expected: 编译失败，`capture_wgc`、`anim_window` 模块不存在。

- [ ] **Step 3: 实现 `capture.rs`、`capture_wgc.rs`、`anim_window.rs`**

`WgcCapture::new`：经 `IGraphicsCaptureItemInterop::CreateForMonitor` 拿显示器，帧池格式 `B8G8R8A8UIntNormalized`，缓冲 2 帧。
`Cargo.toml` 需要的 `windows` 特性（按需增减）：`Graphics_Capture`、`Win32_System_WinRT`、`Win32_System_WinRT_Direct3D11`、`UI_WindowsAndMessaging`、`Win32_Graphics_Gdi`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop -- --ignored frame_latency_is_sane`
Expected: PASS，并打印中位数。

- [ ] **Step 5: 实现 `--mode capture --source wgc` 并测量**

同时开动画窗口，跑满 `--seconds`。报告三项：`frame_interval_ms`（相邻两帧 `captured_at` 的差）、`capture_latency_ms`（`received_at - captured_at`）、`capture_poll_ms`（每次 `next_frame` 阻塞的时间）。

Run: `cargo run -p media-loop -- --mode capture --source wgc --seconds 10 --out docs/spikes/reports/capture-wgc.json`
Expected: `frame_interval_ms` 的中位数在 16.7ms 附近（60Hz），`count` ≥ 500。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes/reports Cargo.lock
git commit -m "feat(spikes): WGC screen capture with sane clock mapping"
```

---

### Task 5: DXGI 桌面复制抓屏（对照）

**Files:**
- Create: `spikes/media-loop/src/capture_dxgi.rs`
- Modify: `spikes/media-loop/src/capture.rs`（`CapturedFrame` 加 `pub from_last_present: bool`）, `spikes/media-loop/src/main.rs`（`--source dxgi`）
- Test: `spikes/media-loop/tests/capture.rs`

**Interfaces:**
- Consumes: Task 4 的 `Capture`、`CapturedFrame`。
- Produces:

```rust
pub struct DxgiCapture { /* IDXGIOutputDuplication */ }
impl DxgiCapture {
    pub fn new(gpu: &Gpu, monitor_index: u32) -> windows::core::Result<Self>;   // IDXGIOutput1::DuplicateOutput
}
impl Capture for DxgiCapture { /* AcquireNextFrame；拿到的 IDXGIResource 取出 ID3D11Texture2D；每帧用完 ReleaseFrame */ }
```

`captured_at`：`DXGI_OUTDUPL_FRAME_INFO::LastPresentTime`（有值时）换算到 `Instant`，没有值就用 `received_at`，`from_last_present` 标明来源。

- [ ] **Step 1: 写失败的测试**

追加到 `tests/capture.rs`：

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn dxgi_returns_none_on_static_screen() {
    // 不开动画窗口。屏幕静止时桌面复制不应产帧。屏幕上可能有光标闪烁之类的干扰，所以试 10 次，至少 8 次应是没有帧。
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut cap = media_loop::capture_dxgi::DxgiCapture::new(&gpu, 0).unwrap();
    let mut none = 0;
    for _ in 0..10 {
        if cap.next_frame(std::time::Duration::from_millis(200)).unwrap().is_none() { none += 1; }
    }
    assert!(none >= 8, "静止画面下 10 次里有 {} 次拿到了帧", 10 - none);
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored dxgi_returns_none_on_static_screen`
Expected: 编译失败，`capture_dxgi` 模块不存在。

- [ ] **Step 3: 实现 `capture_dxgi.rs`**

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop -- --ignored dxgi_returns_none_on_static_screen`
Expected: PASS。

- [ ] **Step 5: 测量并和 WGC 对比**

Run: `cargo run -p media-loop -- --mode capture --source dxgi --seconds 10 --out docs/spikes/reports/capture-dxgi.json`
Expected: 三项和 Task 4 相同的指标。把 `capture-wgc.json` 和 `capture-dxgi.json` 的中位数并排记进 `docs/spikes/2026-12-16-phase0-results.md`。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes
git commit -m "feat(spikes): DXGI desktop duplication capture for comparison"
```

---

### Task 6: 色彩转换 BGRA → NV12

**Files:**
- Create: `spikes/media-loop/src/color.rs`
- Modify: `spikes/media-loop/src/main.rs`（`--mode convert`）
- Test: `spikes/media-loop/tests/color.rs`

**Interfaces:**
- Produces:

```rust
pub struct ColorConverter { /* ID3D11VideoProcessorEnumerator、ID3D11VideoProcessor、ID3D11VideoContext */ }
impl ColorConverter {
    pub fn new(gpu: &Gpu) -> windows::core::Result<Self>;   // 显式设成 BT.709 有限范围
    pub fn bgra_to_nv12(&self, context: &ID3D11DeviceContext, src: &ID3D11Texture2D, dst: &ID3D11Texture2D, dst_w: u32, dst_h: u32) -> windows::core::Result<()>;   // 含缩放
    pub fn nv12_to_bgra(&self, context: &ID3D11DeviceContext, src: &ID3D11Texture2D, dst: &ID3D11Texture2D, dst_w: u32, dst_h: u32) -> windows::core::Result<()>;
}
pub fn bt709_limited_y(r: u8, g: u8, b: u8) -> f64;   // CPU 参考：16 + (0.2126r + 0.7152g + 0.0722b) × 219 / 255
```

- [ ] **Step 1: 写失败的测试**

`spikes/media-loop/tests/color.rs`：

```rust
#[test]
#[ignore = "需要真实显卡"]
fn bgra_to_nv12_matches_bt709_on_color_blocks() {
    // 256×256 的 BGRA，横排四块纯色：黑、白、红、蓝（每块 64 像素宽），
    // 正中再盖一块 128 灰（x、y 都在 96–160 之间）。
    let (w, h) = (256u32, 256u32);
    let blocks: [(u8, u8, u8); 4] = [(0, 0, 0), (255, 255, 255), (255, 0, 0), (0, 0, 255)];
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (r, g, b) = if (96..160).contains(&x) && (96..160).contains(&y) { (128, 128, 128) } else { blocks[x / 64] };
            let i = (y * w as usize + x) * 4;
            bgra[i..i + 3].copy_from_slice(&[b, g, r]);
        }
    }
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, render, misc) = (D3D11_BIND_FLAG(0), D3D11_BIND_RENDER_ATTACHMENT, D3D11_RESOURCE_MISC_FLAG(0));
    let src = media_loop::d3d11::create_bgra_texture(&gpu.device, w, h, none, misc).unwrap();
    media_loop::d3d11::upload_bytes(&gpu.context, &src, &bgra, w * 4).unwrap();
    let dst = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, render, misc).unwrap();
    let conv = media_loop::color::ColorConverter::new(&gpu).unwrap();
    conv.bgra_to_nv12(&gpu.context, &src, &dst, w, h).unwrap();
    media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    let nv12 = media_loop::d3d11::readback_bytes(&gpu.context, &dst, w, h * 3 / 2).unwrap();
    // NV12：先是 w×h 的 Y 平面，后面是交错的 UV 平面，每行 w 字节。
    let (y_plane, uv) = nv12.split_at((w * h) as usize);
    let uv_at = |x: usize, y: usize| (uv[(y / 2) * w as usize + (x / 2) * 2], uv[(y / 2) * w as usize + (x / 2) * 2 + 1]);
    // 取样点都避开中间的灰块。
    for (x, (r, g, b)) in [(32usize, blocks[0]), (80, blocks[1]), (176, blocks[2]), (224, blocks[3]), (128, (128, 128, 128))] {
        let actual = y_plane[128 * w as usize + x] as f64;
        assert!((actual - media_loop::color::bt709_limited_y(r, g, b)).abs() <= 4.0, "x={x} 的亮度 {actual}");
    }
    let (gu, gv) = uv_at(128, 128);
    assert!(gu.abs_diff(128) <= 4 && gv.abs_diff(128) <= 4, "灰块的色度应居中：U={gu} V={gv}");
    assert!(uv_at(176, 128).1 >= 200, "红的 V 应很大");
    assert!(uv_at(224, 128).0 >= 200, "蓝的 U 应很大");
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored bgra_to_nv12`
Expected: 编译失败，`color` 模块不存在。

- [ ] **Step 3: 实现 `color.rs`**

用 `ID3D11VideoContext::VideoProcessorBlt`。输入和输出的色彩空间都显式设成 BT.709 有限范围（`VideoProcessorSetStreamColorSpace1`、`VideoProcessorSetOutputColorSpace1`）。如果测试稳定地差一个固定的偏移，说明驱动用了别的矩阵或范围，把实测值记进结果文档，不要改测试。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop -- --ignored bgra_to_nv12`
Expected: PASS。

- [ ] **Step 5: 实现并测量 `--mode convert`**

`--source wgc` 抓屏得到的 3K 画面，缩到 `--width`、`--height`。报告两项：`convert_submit_ms`（`VideoProcessorBlt` 调用本身的耗时）和 `convert_gpu_ms`（含 `gpu_flush_and_wait`）。

Run（`--width/--height` 依次为 1920/1080、3072/1920、2560/1600，各跑一次）:
```bash
cargo run -p media-loop -- --mode convert --source wgc --width 1920 --height 1080 --seconds 10 --out docs/spikes/reports/convert-1080p.json
```
Expected: 两项都有，`count` ≥ 500。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes/reports
git commit -m "feat(spikes): BT.709 BGRA to NV12 conversion via video processor"
```

---

### Task 7: Media Foundation 硬件编码

**Files:**
- Create: `spikes/media-loop/src/encoder.rs`
- Modify: `spikes/media-loop/src/main.rs`（`--mode encode`、`--codec`、`--bitrate-kbps`、`--gop`、`--dump`）
- Test: `spikes/media-loop/tests/encode.rs`

**Interfaces:**
- Consumes: Task 3 的 `Gpu`、`pick_render_gpu`、`create_nv12_texture`、`synth::make_nv12_pattern`。
- Produces:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec { H264, Hevc, Av1 }

pub struct EncoderConfig { pub codec: Codec, pub width: u32, pub height: u32, pub fps: u32, pub bitrate_kbps: u32, pub gop: u32 }

pub struct EncoderInfo { pub name: String, pub codec: Codec, pub adapter_luid: i64 }

pub struct EncodedFrame { pub data: Vec<u8>, pub keyframe: bool, pub submitted_at: std::time::Instant, pub ready_at: std::time::Instant }

pub struct MfEncoder { /* IMFTransform、IMFDXGIDeviceManager、IMFMediaEventGenerator、输出 media type */ }
impl MfEncoder {
    pub fn list_hardware(gpu: &Gpu) -> Result<Vec<EncoderInfo>, String>;   // 只列和 Gpu 同一块显卡上的硬件编码器
    pub fn new(gpu: &Gpu, cfg: &EncoderConfig) -> Result<Self, String>;
    pub fn encode(&mut self, nv12: &ID3D11Texture2D, force_keyframe: bool) -> Result<Option<EncodedFrame>, String>;   // 提交一帧；返回已经就绪的输出
    pub fn drain(&mut self, timeout: std::time::Duration) -> Result<Option<EncodedFrame>, String>;
}
```

- [ ] **Step 1: 写失败的测试**

`spikes/media-loop/tests/encode.rs`：

```rust
#[test]
#[ignore = "需要硬件编码器"]
fn lists_hardware_encoders_on_the_render_gpu() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let list = media_loop::encoder::MfEncoder::list_hardware(&gpu).unwrap();
    assert!(!list.is_empty());
    assert!(list.iter().all(|e| e.adapter_luid == gpu.adapter.AdapterLuid), "列到了别的显卡上的编码器");
    assert!(list.iter().any(|e| e.codec == media_loop::encoder::Codec::H264), "没有 H.264 硬件编码器");
}

#[test]
#[ignore = "需要硬件编码器"]
fn encodes_120_frames_at_about_the_requested_bitrate() {
    use media_loop::encoder::{Codec, EncoderConfig, MfEncoder};
    let (w, h, n) = (1920u32, 1080u32, 120u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let mut enc = MfEncoder::new(&gpu, &EncoderConfig { codec: Codec::H264, width: w, height: h, fps: 60, bitrate_kbps: 6000, gop: 30 }).unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let mut outs = Vec::new();
    for i in 0..n {
        media_loop::d3d11::upload_bytes(&gpu.context, &tex, &media_loop::synth::make_nv12_pattern(w, h, i), w).unwrap();
        if let Some(f) = enc.encode(&tex, i % 30 == 0).unwrap() { outs.push(f); }
    }
    while let Some(f) = enc.drain(std::time::Duration::from_secs(2)).unwrap() { outs.push(f); }
    assert!(outs[0].keyframe, "第一帧应是关键帧");
    assert_eq!(outs.len(), n as usize);
    let kbps = outs.iter().map(|f| f.data.len() as f64).sum::<f64>() * 8.0 / 1000.0 / (n as f64 / 60.0);
    assert!((1200.0..36000.0).contains(&kbps), "实际码率 {kbps} kbps，目标 6000");
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored`
Expected: 新增的两个测试编译失败，`encoder` 模块不存在；之前的测试仍然通过。

- [ ] **Step 3: 实现 `encoder.rs`**

- 枚举：`MFTEnumEx`，类别 `MFT_CATEGORY_VIDEO_ENCODER`，标志含 `MFT_ENUM_FLAG_HARDWARE`、`MFT_ENUM_FLAG_SORTANDFILTER`、`MFT_ENUM_FLAG_ENUM_ADAPTERS`，按 `MFT_ENUM_ADAPTER_INFO` 里的 LUID 过滤。
- 输入 NV12，输出 H.264（`MFVideoFormat_H264`）或 HEVC（`MFVideoFormat_HEVC`）。AV1 有就列出来，没有不影响。
- 编码器设成 D3D11 感知：`IMFTransform::ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, …)`，管理器用 `MFCreateDXGIDeviceManager` 在 `Gpu` 的设备上建。
- 低延迟：`CODECAPI_AVLowLatencyMode`；码率控制用 CBR，`CODECAPI_AVEncCommonMeanBitRate` 设成 `bitrate_kbps`。不产生 B 帧。
- 异步编码器靠 `IMFMediaEventGenerator` 的 `METransformNeedInput`、`METransformHaveOutput` 驱动，用 `GetEvent(MF_EVENT_FLAG_NO_WAIT)` 轮询。
- 输入样本：`MFCreateDXGISurfaceBuffer` 包住 NV12 纹理。
- 输出：`ProcessOutput`，`ConvertToContiguousBuffer` 后 `Lock` 拷出字节。码流数据每帧只有几十 KB，这一次读回内存是设计允许的（设计文档 7.5）。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop -- --ignored`
Expected: 全部 PASS。

- [ ] **Step 5: 实现并测量 `--mode encode`**

`--dump FILE` 把每一帧的输出追加写进文件（格式自定，记在文件头），Task 8 用。报告：`encode_submit_ms`（`ProcessInput` 调用的耗时）、`encode_latency_ms`（`submitted_at` 到 `ready_at`）、`frame_bytes`（每帧字节数）；`bitrate_kbps_actual` 记进 `notes`。

Run（`--codec` 依次换 `h264`、`hevc`；宽高依次换 1920/1080、3072/1920、3840/2160，共 6 条。下面是其中的两条）:
```bash
cargo run -p media-loop -- --mode encode --codec h264 --width 1920 --height 1080 --frames 600 --bitrate-kbps 6000 --dump target/h264-1080p.bin --out docs/spikes/reports/encode-h264-1080p.json
cargo run -p media-loop -- --mode encode --codec hevc --width 3840 --height 2160 --frames 600 --bitrate-kbps 30000 --out docs/spikes/reports/encode-hevc-4k.json
```
Expected: 每条都有 `encode_submit_ms` 和 `encode_latency_ms`，`count` = 600。如果 HEVC 编码器不存在，记“未验证”，不编造。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes/reports
git commit -m "feat(spikes): Media Foundation hardware encoder"
```

---

### Task 8: Media Foundation 硬件解码与编解码往返

**Files:**
- Create: `spikes/media-loop/src/decoder.rs`, `spikes/media-loop/src/imgutil.rs`
- Modify: `spikes/media-loop/src/main.rs`（`--mode decode --input`）
- Test: `spikes/media-loop/tests/roundtrip.rs`, `spikes/media-loop/src/imgutil.rs`（内嵌测试）

**Interfaces:**
- Consumes: Task 6 的 `ColorConverter::nv12_to_bgra`；Task 7 的 `Codec`、`MfEncoder`、`EncodedFrame`。
- Produces:

```rust
pub struct MfDecoder { /* IMFTransform、IMFDXGIDeviceManager、IMFMediaEventGenerator */ }
impl MfDecoder {
    pub fn new(gpu: &Gpu, codec: Codec, width: u32, height: u32) -> Result<Self, String>;
    pub fn decode(&mut self, data: &[u8], keyframe: bool) -> Result<Option<ID3D11Texture2D>, String>;   // 提交一帧码流；返回已经就绪的解码输出（NV12 纹理）
    pub fn drain(&mut self, timeout: std::time::Duration) -> Result<Option<ID3D11Texture2D>, String>;
}

// imgutil.rs
pub fn psnr_db(a: &[u8], b: &[u8]) -> f64;   // 完全相同时返回 f64::INFINITY
```

- [ ] **Step 1: 写失败的测试**

`spikes/media-loop/src/imgutil.rs` 内嵌（不需要显卡，默认就跑）：

```rust
#[test]
fn psnr_of_known_difference() {
    let a = vec![100u8; 256];
    let b = vec![110u8; 256];
    assert!((psnr_db(&a, &b) - 18.13).abs() < 0.05);
    assert!(psnr_db(&a, &a).is_infinite());
}
```

`spikes/media-loop/tests/roundtrip.rs`：

```rust
#[test]
#[ignore = "需要硬件编解码器"]
fn encode_decode_round_trip_quality_is_reasonable() {
    use media_loop::encoder::{Codec, EncoderConfig, MfEncoder};
    let (w, h, n) = (1920u32, 1080u32, 60u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let conv = media_loop::color::ColorConverter::new(&gpu).unwrap();
    let (none, render, misc) = (D3D11_BIND_FLAG(0), D3D11_BIND_RENDER_ATTACHMENT, D3D11_RESOURCE_MISC_FLAG(0));
    let src = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let bgra = media_loop::d3d11::create_bgra_texture(&gpu.device, w, h, render, misc).unwrap();
    // 比较统一在 BGRA 上做：原图转一次 BGRA 存下来，之后每个解码输出也转成 BGRA 再比。
    let to_bgra = |nv12: &ID3D11Texture2D| -> Vec<u8> {
        conv.nv12_to_bgra(&gpu.context, nv12, &bgra, w, h).unwrap();
        media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
        media_loop::d3d11::readback_bytes(&gpu.context, &bgra, w * 4, h).unwrap()
    };
    media_loop::d3d11::upload_bytes(&gpu.context, &src, &media_loop::synth::make_nv12_pattern(w, h, 0), w).unwrap();
    let original = to_bgra(&src);
    let mut enc = MfEncoder::new(&gpu, &EncoderConfig { codec: Codec::H264, width: w, height: h, fps: 60, bitrate_kbps: 10000, gop: 30 }).unwrap();
    let mut dec = media_loop::decoder::MfDecoder::new(&gpu, Codec::H264, w, h).unwrap();
    let mut psnrs = Vec::new();
    for i in 0..n {
        if let Some(out) = enc.encode(&src, i % 30 == 0).unwrap() {
            if let Some(tex) = dec.decode(&out.data, out.keyframe).unwrap() { psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex))); }
        }
    }
    while let Some(out) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
        if let Some(tex) = dec.decode(&out.data, out.keyframe).unwrap() { psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex))); }
    }
    while let Some(tex) = dec.drain(std::time::Duration::from_secs(2)).unwrap() { psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex))); }
    assert_eq!(psnrs.len(), n as usize);
    assert!(psnrs[0] >= 28.0, "关键帧 PSNR {} dB", psnrs[0]);
    let avg = psnrs.iter().sum::<f64>() / psnrs.len() as f64;
    assert!(avg >= 24.0, "平均 PSNR {avg} dB");
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop`
Expected: `psnr_of_known_difference` 编译失败，`imgutil` 模块不存在。

- [ ] **Step 3: 实现 `imgutil.rs` 和 `decoder.rs`**

`decoder.rs` 的做法和 Task 7 对称：枚举本显卡上的硬件解码器（`MFT_CATEGORY_VIDEO_DECODER`），设成 D3D11 感知，输入是编码输出格式，输出是 NV12。解码器输出的纹理从样本里 `IMFDXGIBuffer::GetResource` 取。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p media-loop && cargo test -p media-loop -- --ignored`
Expected: 全部 PASS。

- [ ] **Step 5: 实现并测量 `--mode decode --input`**

读 Task 7 `--dump` 出来的文件，逐帧送进解码器。报告：`decode_latency_ms`（提交到就绪）。

Run: `cargo run -p media-loop -- --mode decode --codec h264 --width 1920 --height 1080 --input target/h264-1080p.bin --out docs/spikes/reports/decode-h264-1080p.json`
Expected: `count` = 600。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes/reports
git commit -m "feat(spikes): Media Foundation hardware decoder and round-trip check"
```

---

### Task 9: 上屏路径一（wgpu 加 Slint）

**Files:**
- Create: `spikes/media-loop/build.rs`, `spikes/media-loop/ui/spike.slint`, `spikes/media-loop/src/present.rs`（`PresentTiming`、`Presenter` 枚举）, `spikes/media-loop/src/present_wgpu.rs`
- Modify: `spikes/media-loop/src/main.rs`（`--mode present --present wgpu-slint`）
- Test: `spikes/media-loop/tests/present.rs`

**Interfaces:**
- Consumes: Task 6 的 `ColorConverter::nv12_to_bgra`。
- Produces:

```rust
// present.rs
pub struct PresentTiming { pub zero_copy: bool, pub import_or_upload_ms: f64, pub submit_ms: f64 }
pub enum Presenter { WgpuSlint(WgpuSlintPresenter) }

// present_wgpu.rs
pub struct WgpuSlintPresenter { /* Slint 窗口、Image 的句柄、wgpu 的设备和队列 */ }
impl WgpuSlintPresenter {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self, String>;
    pub fn present(&mut self, nv12: &ID3D11Texture2D) -> Result<PresentTiming, String>;   // 转成 BGRA 后显示
    pub fn pump_events(&mut self) -> bool;      // false 表示用户关了窗口
    pub fn screenshot(&self, path: &std::path::Path) -> Result<(), String>;   // 用 WGC 抓自己的窗口，存 PNG
}
```

- [ ] **Step 1: 查清导入途径（先查再写）**

按顺序试，把每一条的结果（能用、不能用、卡在哪）写进 `docs/spikes/2026-12-16-spike-a-media-loop.md`：
1. `wgpu-hal`（版本必须和 wgpu 完全一致）的 D3D12 后端 `texture_from_raw`。资源来自 D3D12 设备 `OpenSharedHandle` 打开 D3D11 的共享 NT 句柄；D3D11 纹理创建时带 `D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE`。先确认 wgpu 30 能不能拿到 hal。
2. 第三方的 `wgpu-native-texture-interop` crate。
3. D3D11on12。
一条都走不通时，退到 CPU 回读后 `Queue::write_texture` 上传，`zero_copy` 报 false，并把回读加上传的耗时记下来。

- [ ] **Step 2: 写失败的测试**

`spikes/media-loop/tests/present.rs`：

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn wgpu_slint_shows_frame_and_overlay() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut p = media_loop::present_wgpu::WgpuSlintPresenter::new(&gpu, 1280, 720).unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, 1280, 720, D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0)).unwrap();
    let mut timings = Vec::new();
    for i in 0..60u32 {
        media_loop::d3d11::upload_bytes(&gpu.context, &tex, &media_loop::synth::make_nv12_pattern(1280, 720, i), 1280).unwrap();
        timings.push(p.present(&tex).unwrap());
        p.pump_events();
    }
    let path = std::path::Path::new("target/wgpu-slint.png");
    p.screenshot(path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 10_000);
    assert_eq!(timings.len(), 60);
    println!("zero_copy = {}", timings[0].zero_copy);
}
```

- [ ] **Step 3: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored wgpu_slint`
Expected: 编译失败，`present_wgpu` 模块不存在。

- [ ] **Step 4: 实现 Slint 界面和 `present_wgpu.rs`**

`Cargo.toml` 加 `slint = { version = "~1.19", features = ["unstable-wgpu-30"] }` 和 `slint-build = "~1.19"`；`build.rs` 编译 `ui/spike.slint`。
`ui/spike.slint` 的内容：一个 `Window`，里面一张占满的 `Image`（属性 `frame`），右上角浮一块半透明黑底的 `Rectangle`，里面一行白字（属性 `stats`）。
后端用 `slint::BackendSelector::require_wgpu_30` 选定；设备和队列从 `slint::GraphicsAPI::WGPU30 { device, queue, .. }` 取。显示走 `slint::Image::try_from(wgpu::Texture)`，把它赋给 `frame` 属性。
PNG 编码用 `image` crate。

- [ ] **Step 5: 跑测试，确认通过，并肉眼看截图**

Run: `cargo test -p media-loop -- --ignored wgpu_slint`
Expected: PASS；打开 `target/wgpu-slint.png`，能看到合成画面，右上角有半透明工具条。

- [ ] **Step 6: 实现 `--mode present --present wgpu-slint` 并测量**

跑满 `--seconds`，每帧都 `present` 加 `pump_events`。报告：`present_import_ms`、`present_submit_ms`、`present_interval_ms`（相邻两次 `present` 的间隔）。`zero_copy` 的取值记进 `notes`。

Run: `cargo run -p media-loop -- --mode present --present wgpu-slint --width 1920 --height 1080 --seconds 10 --out docs/spikes/reports/present-wgpu-slint.json`
Expected: `present_interval_ms` 的中位数在 16.7ms 附近。

- [ ] **Step 7: Commit**

```bash
git add spikes/media-loop docs/spikes Cargo.lock
git commit -m "feat(spikes): present decoded frames through wgpu inside Slint"
```

---

### Task 10: 上屏路径二（D3D11 直接呈现）

**Files:**
- Create: `spikes/media-loop/src/win32_window.rs`, `spikes/media-loop/src/present_d3d11.rs`
- Modify: `spikes/media-loop/src/present.rs`（`Presenter` 加 `D3d11(D3d11Presenter)` 变体）, `spikes/media-loop/src/main.rs`（`--present d3d11`）
- Test: `spikes/media-loop/tests/present.rs`

**Interfaces:**
- Consumes: Task 9 的 `PresentTiming`。
- Produces:

```rust
// win32_window.rs
pub struct Win32Window { pub hwnd: windows::Win32::Foundation::HWND, pub width: u32, pub height: u32 }
impl Win32Window {
    pub fn new(title: &str, width: u32, height: u32) -> Result<Self, String>;
    pub fn pump_events(&mut self) -> bool;   // false 表示用户关了窗口
}

// present_d3d11.rs
pub struct D3d11Presenter { /* 交换链、ColorConverter、Win32Window */ }
impl D3d11Presenter {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self, String>;
    pub fn present(&mut self, nv12: &ID3D11Texture2D) -> Result<PresentTiming, String>;
    pub fn pump_events(&mut self) -> bool;
    pub fn screenshot(&self, path: &std::path::Path) -> Result<(), String>;
}
```

- [ ] **Step 1: 写失败的测试**

追加到 `tests/present.rs`：

```rust
#[test]
#[ignore = "需要桌面会话和显卡"]
fn d3d11_presenter_shows_frame() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut p = media_loop::present_d3d11::D3d11Presenter::new(&gpu, 1280, 720).unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, 1280, 720, D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0)).unwrap();
    for i in 0..10u32 {
        media_loop::d3d11::upload_bytes(&gpu.context, &tex, &media_loop::synth::make_nv12_pattern(1280, 720, i), 1280).unwrap();
        assert!(p.present(&tex).unwrap().zero_copy);
        p.pump_events();
    }
    let path = std::path::Path::new("target/d3d11.png");
    p.screenshot(path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 10_000);
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p media-loop -- --ignored d3d11_presenter`
Expected: 编译失败，`present_d3d11`、`win32_window` 模块不存在。

- [ ] **Step 3: 实现 `win32_window.rs` 和 `present_d3d11.rs`**

窗口用 `CreateWindowExW`，消息循环用 `PeekMessageW`（不阻塞）。
呈现器：`IDXGIFactory2::CreateSwapChainForHwnd`（`DXGI_FORMAT_B8G8R8A8_UNORM`，`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`，2 个缓冲），每帧用 `ColorConverter::nv12_to_bgra` 转到后台缓冲区，`Present1(0, 0)`。全程在显存里，`zero_copy` 恒为 true。

- [ ] **Step 4: 跑测试，确认通过，并肉眼看截图**

Run: `cargo test -p media-loop -- --ignored d3d11_presenter`
Expected: PASS；`target/d3d11.png` 能看到合成画面。

- [ ] **Step 5: 实现 `--mode present --present d3d11` 并测量**

报告三项和 Task 9 相同。

Run: `cargo run -p media-loop -- --mode present --present d3d11 --width 1920 --height 1080 --seconds 10 --out docs/spikes/reports/present-d3d11.json`
Expected: `present_interval_ms` 的中位数在 16.7ms 附近。

- [ ] **Step 6: Commit**

```bash
git add spikes/media-loop docs/spikes/reports
git commit -m "feat(spikes): direct D3D11 flip-model presenter"
```

---

### Task 11: 媒体回路总测与结论

**Files:**
- Modify: `spikes/media-loop/src/main.rs`（`--mode loop`）
- Create: `docs/spikes/2026-12-16-spike-a-media-loop.md`
- Modify: `docs/superpowers/specs/2026-12-16-yqdesk-design.md`（回写【待验证】）, `docs/spikes/2026-12-16-phase0-results.md`

**Interfaces:**
- Consumes: Task 4、5 的 `Capture`；Task 6–10 的全部接口。
- Produces: `--mode loop --source wgc|dxgi|synthetic --present wgpu-slint|d3d11 --codec h264|hevc --width --height --seconds 60 --out FILE`。`--source synthetic` 时用 `make_nv12_pattern(w, h, frame_no)` 当画面源，跳过抓屏和色彩转换。

- [ ] **Step 1: 实现 `--mode loop`**

每一帧记六个时间点：抓到、转换已提交、编码已提交、编码就绪、解码就绪、呈现已提交。报告：`capture_latency_ms`、`convert_submit_ms`、`encode_latency_ms`、`decode_latency_ms`、`present_submit_ms`、`total_ms`（抓到到呈现已提交）、`frame_interval_ms`。整条链上只要有一次整帧画面的 CPU 回读或上传，报告的 `notes` 里就写 `zero_copy=false` 并说明是哪一环。

- [ ] **Step 2: 跑矩阵**

每条 60 秒。宽高用 1920/1080（从 3K 抓屏缩小）、3072/1920（原始）、3840/2160（只能用 `--source synthetic`）。上屏两条路都跑。编码默认 `hevc`，`h264` 只跑 1080p 对照。

```bash
cargo run -p media-loop -- --mode loop --source wgc --present wgpu-slint --codec hevc --width 1920 --height 1080 --seconds 60 --out docs/spikes/reports/loop-wgc-wgpu-hevc-1080p.json
cargo run -p media-loop -- --mode loop --source wgc --present d3d11 --codec hevc --width 1920 --height 1080 --seconds 60 --out docs/spikes/reports/loop-wgc-d3d11-hevc-1080p.json
cargo run -p media-loop -- --mode loop --source wgc --present wgpu-slint --codec hevc --width 3072 --height 1920 --seconds 60 --out docs/spikes/reports/loop-wgc-wgpu-hevc-3k.json
cargo run -p media-loop -- --mode loop --source wgc --present d3d11 --codec hevc --width 3072 --height 1920 --seconds 60 --out docs/spikes/reports/loop-wgc-d3d11-hevc-3k.json
cargo run -p media-loop -- --mode loop --source synthetic --present wgpu-slint --codec hevc --width 3840 --height 2160 --seconds 60 --out docs/spikes/reports/loop-syn-wgpu-hevc-4k.json
cargo run -p media-loop -- --mode loop --source synthetic --present d3d11 --codec hevc --width 3840 --height 2160 --seconds 60 --out docs/spikes/reports/loop-syn-d3d11-hevc-4k.json
cargo run -p media-loop -- --mode loop --source wgc --present d3d11 --codec h264 --width 1920 --height 1080 --seconds 60 --out docs/spikes/reports/loop-wgc-d3d11-h264-1080p.json
```
Expected: 七个 JSON 都齐全，每项 `count` ≥ 3000。

- [ ] **Step 3: 写结论文档**

`docs/spikes/2026-12-16-spike-a-media-loop.md`，固定六节：
1. 环境（贴 Task 1 记下的）。
2. 一帧搬进搬出内存的代价（Task 3 的三张表）。
3. 抓屏：WGC 和 DXGI 的间隔、延迟、静止画面的行为。
4. 每一环的延迟表：行是分辨率，列是 `capture_latency_ms`、`convert_submit_ms`、`encode_latency_ms`、`decode_latency_ms`、`present_submit_ms`、`total_ms`，给中位数和95 分位。
5. 两条上屏路径：各自用了哪种导入途径（Task 9 Step 1 的记录）、延迟、代码行数（`wc -l` 对应文件）。
6. 对照设计文档的通过标准逐条判定：

| 标准 | 结果 |
|---|---|
| 1080p60 抓到到呈现提交的中位数 ≤ 15ms，中途没有 CPU 拷贝画面 | 达标 / 未达标，附实测值 |
| 4K60（合成画面源）≤ 25ms | 达标 / 未达标 / 未验证，附实测值或原因 |
| 两条路径的延迟和代码量有记录 | 有 / 没有 |

- [ ] **Step 4: 回写设计文档**

把 5.3、7.5、第 8 节里本原型回答了的【待验证】改成结论，并给出 5.3 的路径推荐（首选还是备选）。没回答的保留【待验证】并注明原因。把同样的数字摘进 `docs/spikes/2026-12-16-phase0-results.md`。

- [ ] **Step 5: Commit**

```bash
git add spikes/media-loop docs
git commit -m "docs(spikes): media loop results and spec updates"
```

---

### Task 12: iroh 探针：建连与吞吐

Task 12–14 和 Task 3–11 互不依赖，可以穿插做。

**Files:**
- Create: `spikes/iroh-probe/Cargo.toml`, `spikes/iroh-probe/src/lib.rs`（导出全部模块，含 `make_report`）, `spikes/iroh-probe/src/main.rs`, `spikes/iroh-probe/src/addr.rs`, `spikes/iroh-probe/src/endpoint.rs`, `spikes/iroh-probe/src/host.rs`, `spikes/iroh-probe/src/scenarios/mod.rs`, `spikes/iroh-probe/src/scenarios/connect.rs`, `spikes/iroh-probe/src/scenarios/throughput.rs`
- Test: `spikes/iroh-probe/tests/probe.rs`

**Interfaces:**
- Consumes: Task 2 的 `Report`、`Samples`、`StageStat`、`system_time_ms`。
- Produces:

```rust
pub const ALPN: &[u8] = b"/yq-probe/1";
pub enum RelayOpt { Default /* presets::N0 的公共中继 */, Custom(String), Disabled }

pub fn make_report(title: &str, network_label: Option<&str>) -> spike_common::Report;   // network_label 为 None 时填 "loopback"

pub fn encode_addr(addr: &iroh::endpoint::EndpointAddr) -> Result<String, String>;   // 用 iroh 自带的 Display/FromStr；没有就序列化成 JSON
pub fn decode_addr(s: &str) -> Result<iroh::endpoint::EndpointAddr, String>;

pub struct ProbeEndpoint { pub endpoint: iroh::endpoint::Endpoint }
pub async fn build_endpoint(relay: RelayOpt, listen: bool) -> Result<ProbeEndpoint, String>;   // listen=true 时把 ALPN 交给 builder().alpns()

pub struct HostConfig { pub echo_streams: bool, pub sink_streams: u32 }     // 接受连接后：每条入站单向流原样回显一条新流 / 只收不回
pub async fn run_host(ep: ProbeEndpoint, cfg: HostConfig) -> Result<(), String>;

pub struct ConnectResult { pub dial_ms: f64, pub first_byte_ms: f64, pub via_relay: bool }
pub async fn run_connect(ep: &ProbeEndpoint, addr: &iroh::endpoint::EndpointAddr, n: u32) -> Result<Vec<ConnectResult>, String>;

pub struct ThroughputResult { pub mbps: f64, pub streams: u32, pub chunk_kb: u32 }
pub async fn run_throughput(ep: &ProbeEndpoint, addr: &iroh::endpoint::EndpointAddr, streams: u32, chunk_kb: u32, seconds: u32) -> Result<ThroughputResult, String>;
```

- [ ] **Step 1: 写失败的测试**

`spikes/iroh-probe/tests/probe.rs`：

```rust
#[tokio::test]
async fn addr_round_trips() {
    let ep = iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, true).await.unwrap();
    let text = iroh_probe::addr::encode_addr(&ep.endpoint.addr()).unwrap();
    assert_eq!(iroh_probe::addr::decode_addr(&text).unwrap(), ep.endpoint.addr());
}

#[tokio::test]
async fn stop_only_affects_the_stopped_stream() {
    // 两个端点都在本机，不用中继。控制端开 4 条单向流，各写 100 KB 后 finish。
    // 控制端这一侧扮演接收方：它先读完 4 条流的开头各 16 字节，然后对第 1、2 条调 RecvStream::stop(0)，
    // 把第 3、4 条读完整。被控端这一侧是发送方，它报告每条流的 SendStream::stopped() 是否完成。
    // 断言三条：第 1、2 条的 stopped() 在 2 秒内完成；第 3、4 条的 stopped() 在 2 秒内不完成；
    // 第 3、4 条读到的字节数各是 100 * 1024 - 16。
}
```

流的角色和方向按上面注释里写的来（发送方是被控端，接收方是控制端，和真实产品一致）。断言用 `futures_lite::future::or` 加定时器实现“2 秒内不完成”。

```rust
#[test]
fn report_is_labelled_loopback() {
    // 没有传 --network-label 时，生成的 Report.network_label 必须是 "loopback"。
    assert_eq!(iroh_probe::make_report("connect", None).network_label, "loopback");
    assert_eq!(iroh_probe::make_report("connect", Some("wsl2-nat")).network_label, "wsl2-nat");
}
```

- [ ] **Step 2: 跑测试，确认失败**

Run: `cargo test -p iroh-probe`
Expected: 编译失败，crate 不存在。

- [ ] **Step 3: 实现 `addr.rs`、`endpoint.rs`、`host.rs` 和两个场景**

`build_endpoint`：`Endpoint::builder(...)`，`RelayMode::Default`、`RelayMode::Custom`、`RelayMode::Disabled` 对应三种 `RelayOpt`。`Disabled` 时没有任何地址查找服务。
`run_connect`：`t0` 取在 `endpoint.connect` 之前，`t1` 取在它返回时，`t2` 取在收到被控端的回显时。`via_relay` 从连接的 `remote_info()` 里直连地址是否为空判断。
`run_throughput`：控制端开 `streams` 条单向流，每条不停地写 `chunk_kb` 大小的块，被控端只收不回，跑满 `seconds`。
命令行：`iroh-probe host --relay default|disabled|<url> --addr-out FILE`；`iroh-probe ctrl --addr-file FILE --relay ... connect --n 20 --out FILE`；`… throughput --streams 4 --chunk-kb 256 --seconds 10 --out FILE`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cargo test -p iroh-probe`
Expected: PASS，3 个测试。

- [ ] **Step 5: 量建连和吞吐（回环，不用中继）**

两个终端。先 `cargo run -p iroh-probe -- host --relay disabled --addr-out target/host.addr`，再：

```bash
cargo run -p iroh-probe -- ctrl --addr-file target/host.addr --relay disabled connect --n 20 --out docs/spikes/reports/iroh-connect-loopback.json
cargo run -p iroh-probe -- ctrl --addr-file target/host.addr --relay disabled throughput --streams 1 --chunk-kb 256 --seconds 10 --out docs/spikes/reports/iroh-tp-loopback-s1.json
cargo run -p iroh-probe -- ctrl --addr-file target/host.addr --relay disabled throughput --streams 4 --chunk-kb 256 --seconds 10 --out docs/spikes/reports/iroh-tp-loopback-s4.json
cargo run -p iroh-probe -- ctrl --addr-file target/host.addr --relay disabled throughput --streams 16 --chunk-kb 256 --seconds 10 --out docs/spikes/reports/iroh-tp-loopback-s16.json
```
Expected: `dial_ms` 的中位数 < 50ms；吞吐随流数变化的情况有记录。

- [ ] **Step 6: 调窗口看吞吐上限，并试 0-RTT**

给 `throughput` 加 `--recv-window-mb`、`--stream-window-mb`、`--max-streams` 三个开关，映射到 `QuicTransportConfig` 的接收窗口、单流窗口和并发流上限。把 1、8、64 MB 三档的吞吐记进结果。
再看 `connect_with_opts` 加 `into_0rtt` 能不能直接用上 0-RTT：能就量，记 `dial_0rtt_ms`；不顺手就记“未做”。

- [ ] **Step 7: Commit**

```bash
git add spikes/iroh-probe docs/spikes/reports Cargo.lock
git commit -m "feat(spikes): iroh connect and throughput probe"
```

---

### Task 13: iroh 探针：优先级、停止发送、数据报

这三样是设计文档 7.3 媒体层的地基：流优先级、“迟到作废”靠的停止发送、给鼠标轨迹用的数据报。

**Files:**
- Create: `spikes/iroh-probe/src/scenarios/priority.rs`, `spikes/iroh-probe/src/scenarios/stop.rs`, `spikes/iroh-probe/src/scenarios/datagram.rs`
- Modify: `spikes/iroh-probe/src/main.rs`（三个子命令）

**Interfaces:**
- Consumes: Task 12 的 `build_endpoint`、`run_host`、`make_report`、`system_time_ms`。
- Produces:

```rust
pub struct PriorityResult { pub default_p50_ms: f64, pub default_p95_ms: f64, pub prioritized_p50_ms: f64, pub prioritized_p95_ms: f64 }
pub async fn run_priority(ep: &ProbeEndpoint, addr: &EndpointAddr, bulk_streams: u32, seconds: u32) -> Result<PriorityResult, String>;

pub struct StopResult { pub stopped_observed_ms: Samples, pub bytes_saved_percent: f64, pub other_streams_intact: bool }
pub async fn run_stop(ep: &ProbeEndpoint, addr: &EndpointAddr, frame_bytes: u32, seconds: u32) -> Result<StopResult, String>;

pub enum DatagramResult {
    Supported { rtt_p50_ms: f64, rtt_p95_ms: f64 },
    StreamPerMessage { overhead_bytes_per_message: u32, p50_ms: f64, p95_ms: f64, note: String },
}
pub async fn run_datagram(ep: &ProbeEndpoint, addr: &EndpointAddr, msgs_per_sec: u32, seconds: u32) -> Result<DatagramResult, String>;
```

- [ ] **Step 1: 实现 `priority.rs` 并测量**

被控端开 `bulk_streams`（默认 8）条低负载流，每条不停地写，把链路占满。另开一条流，每 10ms 发一条 64 字节的消息（序号加被控端的 `system_time_ms`）。控制端收这条流，算每条消息的单程延迟。跑两轮：一轮所有流都是默认优先级，一轮这条流调 `set_priority(10)`。

Run（host 同 Task 12 Step 5，再加 `… priority --bulk-streams 8 --seconds 10 --out docs/spikes/reports/iroh-priority-loopback.json`）
Expected: 优先轮的 95 分位明显低于默认轮。如果两条差不多，在 `notes` 写明，这会改变 7.3 的设计（优先级要自己在应用层排队实现）。

- [ ] **Step 2: 实现 `stop.rs` 并测量**

被控端每 5ms 开一条新流发一帧（默认 256 KB），帧头 8 字节是帧序号。控制端只读帧头，对序号比最新的小的流调 `stop(0)`。量三样：
- 从控制端调 `stop` 到被控端的 `SendStream::stopped()` 完成，用了多久（被控端在另一条流上回报它观察到停止的时间戳）。
- 被控端实际写出的字节，占“全部发完应写的字节”的百分比。再跑一轮不停止的对照。
- 没被停止的流是否仍然完整到达。

Run: `… stop --frame-bytes 262144 --seconds 10 --out docs/spikes/reports/iroh-stop-loopback.json`
Expected: `other_streams_intact` 为 true；`bytes_saved_percent` 大于 0。

- [ ] **Step 3: 实现 `datagram.rs` 并测量**

先确认 iroh 1.7 的连接接口有没有暴露 `send_datagram` 和 `read_datagram`。有：来回 ping，量往返延迟。没有：量“每条消息开一条单向流、写、finish”在每秒 500 条时的延迟和每条多出的字节开销，结果用 `StreamPerMessage` 返回，并在 `note` 里写明“数据报不可用，鼠标轨迹要走流”。

Run: `… datagram --msgs-per-sec 500 --seconds 10 --out docs/spikes/reports/iroh-datagram-loopback.json`

- [ ] **Step 4: 把三个结果写进 `docs/spikes/2026-12-16-phase0-results.md`**

- [ ] **Step 5: Commit**

```bash
git add spikes/iroh-probe docs/spikes
git commit -m "feat(spikes): iroh priority, stop-sending and datagram probes"
```

---

### Task 14: iroh 探针：中继与换网

**Files:**
- Create: `spikes/iroh-probe/src/scenarios/switch.rs`, `tools/switch-network.ps1`, `docs/spikes/2026-12-16-spike-b-iroh-transport.md`
- Modify: `spikes/iroh-probe/src/main.rs`（`--relay-only` 开关、`switch` 子命令）

**Interfaces:**
- Produces:

```rust
pub struct SwitchResult { pub survived: bool, pub max_gap_ms: f64, pub gaps_over_100ms: u32 }
pub async fn run_switch(ep: &ProbeEndpoint, addr: &EndpointAddr, seconds: u32) -> Result<SwitchResult, String>;   // 被控端每 10ms 发一条带时间戳的消息；控制端记录相邻消息的间隔
```

`--relay-only`：拨号用的地址只留中继地址，逼连接走中继。

- [ ] **Step 1: 起一个本地中继**

按 `iroh-relay` 的 README 装好并启动一个本机开发模式的中继（不启用 TLS）。把确切命令记进结论文档。

- [ ] **Step 2: 量中继路径的建连和吞吐**

两端都用 `--relay <本地中继地址>`，控制端加 `--relay-only`。跑 `connect --n 20` 和 `throughput --streams 4`。
Run: 输出到 `docs/spikes/reports/iroh-connect-localrelay.json`、`docs/spikes/reports/iroh-tp-localrelay.json`
Expected: `via_relay` 全为 true。这组数字是中继代码路径的上限，不含真实网络。

- [ ] **Step 3: 量公共中继上的真实吞吐（短时）**

两端都用 `--relay default`，加 `--relay-only`，`throughput --seconds 20`。这是别人共享的基础设施，只跑这一次、只跑 20 秒。输出到 `docs/spikes/reports/iroh-tp-n0relay.json`。机器连不上外网时记“未验证”。

- [ ] **Step 4: 跨两个网络的打洞**

需要第二个网络域。按顺序试，哪个可用用哪个，都不可用就记“未验证”：
1. WSL2（`wsl --status` 可用）：在 WSL2 里装 rustup，把 `iroh-probe` 放在 WSL2 里当被控端，它在 Hyper-V 的 NAT 后面；Windows 这边在家用路由器的 NAT 后面。这是真实的跨 NAT。
2. 手机热点：用户把本机的 Wi-Fi 连到手机热点（需要用户操作），记录做法和结果。

跑 `connect --n 20`。输出到 `docs/spikes/reports/iroh-connect-nat.json`。记下 `via_relay` 的比例。用 `--network-label wsl2-nat`（或 `hotspot`）标注。

- [ ] **Step 5: 换网**

写 `tools/switch-network.ps1`：需要管理员。禁用有线网卡，等 8 秒，再启用。
先跑 `run_switch`（60 秒），第 20 秒时在另一个终端跑脚本。

Run: `… switch --seconds 60 --out docs/spikes/reports/iroh-switch.json`
Expected: `survived` 为 true；`max_gap_ms` 有记录。直连和 `--relay-only` 各跑一次。重复 5 次，记 5 次的结果。
注意：两个端点在同一台机器上时，被禁用的网卡会让两个端点同时换路。这是同机换网，和真实的“手机从 Wi-Fi 切到蜂窝”不完全一样，在结论文档里写明。

- [ ] **Step 6: 写结论文档**

`docs/spikes/2026-12-16-spike-b-iroh-transport.md`，固定五节：
1. 建连时间分布：回环、本地中继、公共中继、跨 NAT（或“未验证”）。
2. 直连比例：每种网络下多少。
3. 中继吞吐：本地中继和公共中继各多少 Mbps，对 4K 码率（50–150 Mbps）够不够。
4. 换网恢复：每次的 `survived` 和 `max_gap_ms`。
5. 对照设计文档的通过标准：首帧时间分布、直连比例、中继吞吐、换网恢复时间四项，各自“有数据 / 未验证”。

- [ ] **Step 7: 回写设计文档并 Commit**

把 7.2 里本原型回答了的【待验证】改成结论。

```bash
git add spikes/iroh-probe tools docs
git commit -m "docs(spikes): iroh relay and network switch results"
```

---

### Task 15: CrossDesk 基线

这一步需要用户参与：要装 CrossDesk，要用手机拍屏量延迟。

**Files:**
- Create: `tools/baseline-checklist.md`, `docs/baseline/2026-12-16-crossdesk-baseline.md`

**Interfaces:**
- Produces: `docs/baseline/2026-12-16-crossdesk-baseline.md`，一张表：每项指标一行，列是“测法、10 次的值、中位数、状态（已测 / 未测加原因）”。

- [ ] **Step 1: 写清单**

`tools/baseline-checklist.md` 列出设计文档 7.11 的六项：首帧时间、文件传输速度（千兆局域网和跨网络）、画面延迟、操作手感、换网后的表现、弱网下每小时卡顿时长。每项写清操作步骤和记录方法。

- [ ] **Step 2: 装 CrossDesk，试同机连接**

从 GitHub Releases 装最新版。开启 IP 直连，试着用本机的局域网 IP 连自己。它的文档写明不接受回环地址，局域网 IP 能不能连自己没有验证过。
Expected: 能连，继续第 3 步。不能连，去第 4 步。

- [ ] **Step 3: 同机能测的先测**

同机连接只测不依赖第二台电脑的三项，每项 10 次：首帧时间（录屏数帧）、文件传输速度（同机回环，只是它传输栈的速度上限，不是网络速度）、画面延迟（用 240 帧的手机同时拍下两个窗口，数帧）。

- [ ] **Step 4: 其余项目如实标注**

没有第二台电脑的项（真实网络下的首帧、跨网络文件传输、操作手感、换网、弱网）一律写“未测：需要第二台 Windows 电脑”。同机也连不上的，全部写“未测”。

- [ ] **Step 5: Commit**

```bash
git add tools docs/baseline
git commit -m "docs: CrossDesk baseline measurements"
```

---

### Task 16: 第 0 步总结

**Files:**
- Modify: `docs/spikes/2026-12-16-phase0-results.md`, `docs/superpowers/specs/2026-12-16-yqdesk-design.md`

- [ ] **Step 1: 写总结**

`docs/spikes/2026-12-16-phase0-results.md`，三部分：
1. 设计文档里所有【待验证】项的清单，每项标“已验证（结论加出处）”，或者“仍未验证（原因）”。
2. 对照设计文档第 8 节第 0 步的通过标准，逐条判定。
3. 给第 1 步计划的输入：上屏选哪条路、抓屏用哪个接口、默认编码格式、QUIC 的窗口和并发流的取值、中继够不够 4K、跨 NAT 打洞有没有数据。

- [ ] **Step 2: 设计文档同步**

删掉已经改成结论的【待验证】标注，确认第 4、7、8 节的数字和总结一致。

- [ ] **Step 3: 收尾**

Run: `cargo test --workspace && cargo test --workspace -- --ignored && cargo clippy --workspace --all-targets`
Expected: 测试全过；clippy 不报 error（原型不要求零警告）。

Run: `git checkout main && git merge --no-ff phase0-validation && git branch -d phase0-validation`
Expected: 合并成功，无冲突。不推送。
