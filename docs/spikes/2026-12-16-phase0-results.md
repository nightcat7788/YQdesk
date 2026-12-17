# Phase 0 环境记录（2026-12-16）

## 工具链

- rustc：`rustc 1.100.1 (20ddd0171 2026-11-25)`
- cargo：`cargo 1.100.1 (3acc79c0c 2026-11-05)`
- 工具链：`stable-x86_64-pc-windows-msvc`（rustup 默认，rustfmt / clippy 已装）
- MSVC：VS 2022 Build Tools `VC/Tools/MSVC/14.44.35207`
- Windows SDK：`10.0.26100.0`

## 依赖版本（Cargo.lock 实际锁定）

- `windows` 0.101.0（features：`Win32_Graphics_Dxgi`、`Win32_Graphics_Direct3D`、`Win32_Foundation`、`Win32_System_Com`）
- `wgpu` 30.0.2
- `serde_json` 1.0.157

## Step 5：`cargo run -p toolchain-check` 输出原文

```json
{
  "dxgi_adapters": [
    {
      "adapter_luid": "00000000-0000f90f",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-000172a4",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-0000fd43",
      "name": "Microsoft Basic Render Driver",
      "vendor_id": 5140
    }
  ],
  "rustc": "rustc 1.100.1 (20ddd0171 2026-11-25)",
  "wgpu_adapters": [
    {
      "backend": "Vulkan",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "Cpu",
      "name": "Microsoft Basic Render Driver"
    },
    {
      "backend": "Gl",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    }
  ]
}
```

结论：DXGI 与 wgpu 均枚举到 `Intel(R) Arc(TM) 130T GPU (16GB)`（vendor_id 32902 = 0x8086 Intel），
wgpu 存在 `Dx12` 后端适配器，满足 Phase 0 验证预期。

## Task 5：抓屏对照——WGC vs DXGI 桌面复制（2026-12-17）

`--mode capture`，3072x1920 桌面，`--seconds 15`，release 构建，AC 供电。
测量期间其他 phase 0 任务在本机并行编译/测量（notes 里有 "measured under concurrent load"）。
新增 `--tick`：`fixed` = 每 2ms tick 动画窗口；`dwmflush` = 每次 `DwmFlush()`（等一次合成器帧完成）后立即 tick 一次，再以 1ms 超时轮询到拿到该周期的帧。用来回答"Task 4 的 30Hz 中位数是仪器假象还是抓屏路径本身的性质"。

| 指标（ms） | WGC fixed | WGC dwmflush | DXGI fixed | DXGI dwmflush |
|---|---|---|---|---|
| frame_interval p50 | **33.333** | **33.332** | **16.683** | **16.705** |
| frame_interval p95 | 33.334 | 33.334 | 18.051 | 18.710 |
| capture_latency p50 | 0.000* | 0.000* | 0.585 | 1.352 |
| capture_latency p95 | 0.000* | 0.000* | 1.018 | 2.359 |
| capture_poll p50 | 2.397 | 1.116 | 8.165 | 0.661 |
| 帧数 n | 542 | 584 | 901 | 898 |

\* WGC 的 capture_latency 在这两次运行里几乎全部饱和为 0：542 帧里 537 帧、584 帧里 571 帧的
`SystemRelativeTime` 时间戳晚于 `received_at`（notes 的 "stamps postdated receipt"），即 WGC 给出的
时间戳系统性偏晚（落在取帧时刻之后），不是真的零延迟。

结论：
1. **`DwmFlush` 同步绘制不改变交付帧率**：WGC 在两种 tick 下都是 33.33ms（30Hz），DXGI 在两种 tick
   下都是 16.7ms（60Hz）。Task 4 的 30Hz 不是 2ms 固定 tick 绘制节拍的仪器假象——把绘制精确同步到
   合成器帧（每帧一次 tick）也一样 30Hz。这是 WGC 抓屏路径在本机上的性质（帧池每两个合成器帧交付一个）。
2. **DXGI 桌面复制在本机上交付真正的 60Hz**，两种 tick 模式都是；WGC 是 30Hz。
3. DXGI 的 capture_latency 含每帧安全 `CopyResource`（复制到自有纹理 + 完整 GPU 等待后才
   `ReleaseFrame`），即便如此 p50 也只有 0.6–1.4ms。
4. DXGI 的 `LastPresentTime == 0`（指针/元数据更新）按设计被丢弃：四次运行 pointer-only skips 都是 0
   （测量期间无鼠标移动）；`capture_poll`（fixed 模式 8.2ms）是 2ms 超时轮询在 DXGI 内部阻塞到下一帧
   的实际等待，不是开销。
5. **静止画面产不出新帧，产品要按需补帧**：桌面内容不变时桌面复制不产帧——`AcquireNextFrame` 只会
   等到超时返回 `DXGI_ERROR_WAIT_TIMEOUT`（`capture_dxgi.rs` ~186），指针/元数据更新也被当作非帧
   丢弃（`LastPresentTime == 0`，~200-203）。因此"没有变化就没有帧"是抓屏路径的常态而非异常：假设
   固定 16.7ms 一帧的管线在静止画面上要么停转（等帧不来）、要么空转（忙等超时）；产品必须按需/事件
   驱动地取帧，并在超时时自行合成帧（如响应一次客户端请求，或按保活间隔补一帧），不能指望抓屏源
   恒定供帧。钉住的测试 `dxgi_returns_none_on_static_screen` 尚未通过仅仅是因为其他并行任务让桌面
   持续动画——14 次运行都是 10/10 拿到帧，且时间戳连续推进（间隔 ~16.7ms，是真实合成器提交而非
   同一帧重放），行为本身已由临时 probe 确认（推进的 `LastPresentTime`、~1ms 延迟、首帧 origin
   clamp 正常）；待静默复测轮在空闲桌面重跑。
6. **偏差记录**：brief 允许无时间戳的更新回退用 `received_at` 充当 `captured_at`（`from_last_present`
   标明来源）；实现改为直接丢弃指针-only 帧（见结论 4），使两个后端的 `from_last_present` 恒为
   `true`。原因：`received_at` 充当的戳与合成器提交无关，会把"收到间隔"混进 `frame_interval_ms`，
   污染帧间隔分布。

```bash
cargo run --release -p media-loop -- --mode capture --source wgc  --tick fixed    --seconds 15 --out docs/spikes/reports/capture-wgc-tickfixed.json
cargo run --release -p media-loop -- --mode capture --source wgc  --tick dwmflush --seconds 15 --out docs/spikes/reports/capture-wgc-dwmflush.json
cargo run --release -p media-loop -- --mode capture --source dxgi --tick fixed    --seconds 15 --out docs/spikes/reports/capture-dxgi.json
cargo run --release -p media-loop -- --mode capture --source dxgi --tick dwmflush --seconds 15 --out docs/spikes/reports/capture-dxgi-dwmflush.json
```

