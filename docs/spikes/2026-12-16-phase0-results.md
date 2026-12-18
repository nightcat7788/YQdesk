# Phase 0 环境记录（2026-12-16）

# 第 0 步总结（2026-12-17）

（Task 16。本文其余部分是按任务留档的原始记录，本节是第 0 步的汇总判定。
所有数字取自已提交的 JSON（`docs/spikes/reports/`）或结论文档
（`docs/spikes/2026-12-16-spike-a-media-loop.md`、`docs/spikes/2026-12-16-spike-b-iroh-transport.md`）；
同一指标有忙时/安静两组值时，一律以 R19/R19b 安静复测值为准。）

## 一、设计文档【待验证】项清点

（扫描 `docs/superpowers/specs/2026-12-16-yqdesk-design.md` 全文的【待验证】标注。）

| 项 | 位置 | 判定 |
|---|---|---|
| 换网：切换期间画面能停多久、切换后是否从中继升级回直连 | 7.2 | **仍未验证（部分）**：机制的一半已证实——`--relay-only` 强制拨号/握手走中继后，同机会话毫秒级升级回直连（结束重采样 20/20 direct；`iroh-connect-localrelay.json`、`iroh-tp-localrelay.json` 的路径重采样）；"切换期间画面能停多久"必须等用户执行换网步骤（`tools/switch-network.ps1`，管理员权限 + 8 秒有线网卡中断）。出处：docs/spikes/2026-12-16-spike-b-iroh-transport.md 第 1/2/4 节 |
| `portmapper_config` 支持 UPnP/NAT-PMP/PCP 里的哪几种 | 7.2 | **仍未验证**：本次未测端口映射（本机无真实 NAT 环境） |
| iroh 在目标网络上的打洞实际成功率 | 7.2 | **仍未验证**：本机未装 WSL2、无第二台机器、手机热点待用户执行；回环/本地中继的路径数据不能当跨 NAT 数据。出处：spike-b 第 2 节 |
| QUIC 窗口与并行流（"要调大窗口、并行开流才能跑满千兆/万兆"） | 7.2 | **已验证（环回部分）**：默认 64 KiB 流窗口（探针自己的默认 `DEFAULT_STREAM_WINDOW_KB = 64`，非 iroh 出厂的 ≈1.2 MiB 默认）+ 4 条并行流 p50 1410 Mbps（1 流 1148、16 流 1230），窗口加大到 1/8/64 MB 无增益（1190/978/1010 Mbps）——环回上吞吐不是窗口瓶颈，默认窗口已够千兆级。长延迟（高带宽时延积）/万兆链路未测，该子项保持【待验证】（已回写 7.2）。出处：`docs/spikes/reports/iroh-tp-loopback-s1/s4/s16/w1/w8/w64.json` |
| 纯中继稳态吞吐（本次补标） | 7.2 | **仍未验证**：`--relay-only` 只约束拨号/握手，同机上 iroh 毫秒级升级直连，稳态中继吞吐测不到（两个中继运行的 1047/1062 Mbps 是升级后直连的上界）。关闭方式：两台不能直连的机器，或 iroh 1.7 `unstable-custom-transports` 的 `PathSelector` 钉住 relay 路径。出处：spike-b 第 3 节。【待验证】标注已回写 7.2 |
| AV1 全链 | 7.5 | **仍未验证**：开发机 iGPU 无 AV1 编码器（MFTEnum2 硬件枚举为空），AV1 全链无法在本机验证 |
| AMD HEVC 编码器适配 | 7.5 | **仍未验证**：本机只有 Intel 核显，无 AMD 硬件 |

附录 C 里标"（未验证）"的调研项（同类，顺带清点）：

- wgpu 公开接口不支持导入外部纹理 → **已验证（仅限 wgpu 30.0.2）**：本阶段在 wgpu 30.0.2（Cargo.lock 实际锁定的版本；wgpu-hal 30.0.2 路线在 `spikes/media-loop/src/present_wgpu.rs`）上证实公开接口无外部纹理导入、原型走 wgpu-hal D3D12 共享 NT 句柄（spike-a 第 5.1 节路线 1）；设计文档附录 C 的该行写的是 wgpu 31.0.1，本阶段未对 31.x 构建过，"issue #2320 仍开"是调研时的说法、phase 0 未复查该 issue 现状。
- Slint 的 wgpu 集成（1.12 起）→ **已验证**：slint 1.19.1 的 `unstable-wgpu-30` 接受自建 wgpu 设备/队列，零拷贝上屏成立（同上）。
- str0m 0.26.0 → **仍未验证**（未选型、未测）。

清点结果：设计文档原有【待验证】项 6 个，本步回答 1 个（QUIC 窗口与并行流的环回部分）；仍未验证 5 个 + 本次补标 1 个（纯中继稳态吞吐）。仍未验证的项全部卡在硬件/环境/用户操作上（第二台机器、4K 屏、真实 NAT、换网操作、经用户许可的软件安装），不是代码或测量欠账。

## 二、第 8 节第 0 步通过标准逐条判定

| 编号 | 判定 | 实测 |
|---|---|---|
| 0.1 环境与工具链 | **达标** | rustc 1.100.1 stable-msvc + MSVC 14.44.35207 + Windows SDK 10.0.26100.0；`windows` 0.101.0 + `wgpu` 30.0.2 的程序构建运行，wgpu 枚举到 Dx12 后端的 Intel Arc 130T（本文工具链/依赖版本/Step 5 三节） |
| 0.2 原型 A（媒体回路） | **达标**（两个子项按标准本身标"未验证"） | 1080p60 ≤ 15ms：14.122ms p50（dxgi→d3d11）/ 13.709ms p50（dxgi→wgpu-slint），均 ~60fps、全链 `zero_copy=true`；4K60 合成源 ≤ 25ms：12.146ms p50 @59.9fps（Slint 行 19.995ms 但 48.7fps）；两条路径的延迟与代码量已记录（704 vs 430 行专有代码）。HEVC 全链未验证（本机无 HEVC 解码器）；4K 抓屏未验证（无 4K 屏）。出处：spike-a 第 4/6 节、`loop-*.json` |
| 0.3 原型 B（iroh 传输） | **部分达标** | 首帧时间分布**有数据**（回环 dial p50 6.14/p95 9.31ms、首字节 7.73/12.46ms；本地中继 dial 2.75/7.12、首字节 3.34/9.30ms）；直连比例**有数据**（回环 100% 直连；中继拨号运行 100% 毫秒级升级回直连；跨 NAT 未验证）；中继吞吐**部分有数据**（中继辅助拨号 1047/1062 Mbps，稳态纯中继未测得）；换网恢复时间**未验证**（待用户执行换网步骤）。附加回答：流优先级环回无增益（默认 p50 1.983/p95 7.693ms vs 优先 2.220/9.400ms）、停止发送亚毫秒生效（`stopped()` p50 0.354ms、省 78.1% 字节）、数据报可用（RTT p50 0.324ms、`max_datagram_size` 由路径 MTU 推导 1162–1414）。出处：spike-b 第 1–5 节、本文 Task 13 节、`iroh-*.json` |
| 0.4 CrossDesk 基线 | **未验证** | 未开始——安装并运行 CrossDesk 待用户同意；同机首帧/文件速度/画面延迟的手工测量与手机拍摄由用户执行 |

## 三、给第 1 步计划的输入

- **上屏路径**：首选共享 NT 句柄 → wgpu-hal D3D12 `texture_from_raw` 进 wgpu/Slint（零拷贝成立、1080p 全链 13.709ms p50、界面与视频同一渲染栈、工具栏浮层自然）；备选自写 D3D11 flip-model 呈现器（专有代码少 274 行、无 UI 线程与跨 API 同步、4K 上屏环节 1.06 vs 7.52ms），Slint 层另画。两条路的显示节拍都要自己做：D3D11 路在合成桌面 vsync-paced（安静 interval ≈16.6ms）但锁屏/忙时会失去节拍，Slint 路不受显示节律约束（interval ≈7.1ms）——产品用 SyncInterval 1 或 frame-latency waitable object；spike 的跨 API 同步是 CPU 侧，产品形态是共享 D3D12 fence。出处：spike-a 第 5 节、`present-*.json`。
- **Windows 抓屏接口**：DXGI 桌面复制为主路（安静桌面 60Hz 节拍稳定、p95 ≈18ms 贴着 60Hz、`LastPresentTime` 给出真实采集延迟 0.689/1.061ms p50/p95、静止画面行为明确）；WGC 兜底（安静时 p50 16.667ms 也是 60Hz，但 p95 ≈33.3ms 混合交付、`SystemRelativeTime` 不能当采集时间戳；忙时会话曾整体退化 30Hz——R19b 证明那是繁忙会话假象，不是 API 性质）。锁屏（安全桌面）下桌面复制直接拒绝访问（0x80070005），产品要处理会话锁屏。出处：spike-a 第 3 节、本文 R19/R19b 节、`capture-*.json`。
- **默认编码格式与协商规则**：主控端上报解码能力、被控端选双方都支持的最优项；默认 HEVC、其次 H.264，H.264 是所有机器都能跑的保底。本机教训写进了 7.5：开发机无 HEVC Video Extension，HEVC 解码不可用而编码可用，所以本机全链对照用 H.264——能力协商必须按端点实测，不能按型号假设。量级参考：HEVC 编码环 4K ≈ 20.3ms p50（安静值）；编码器单帧在飞即可（Intel MFT 不收第二帧，4K 单帧服务 ≈9ms < 16.7ms 帧预算），1080p 单飞（depth 1）H.264 203 / HEVC 198 fps，加深在飞可到 237（H.264）、3K ≈ 130–140fps（安静值）。出处：spike-a 第 4 节 HEVC 行、`encode-pipeline-h264-3k.json` / `encode-pipeline-hevc-3k.json` / `encode-pipeline-h264-1080p.json` / `encode-pipeline-hevc-1080p.json`（注记 `throughput_fps_d1..d8`：H.264 1080p 203.05/217.00/228.50/237.37，HEVC 1080p 197.81/222.24/216.22/176.82；H.264 3K 131.68/138.86/140.08/140.38，HEVC 3K 127.53/138.09/137.98/137.95）、本文 R19 节。
- **QUIC 窗口/流设置**：默认 64 KiB 流窗口（探针默认 `DEFAULT_STREAM_WINDOW_KB = 64`；iroh 出厂默认 ≈1.2 MiB）vs 1/8/64 MB——环回吞吐 ≈1.0–1.4 Gbps（默认窗口 4 流最佳 p50 1410 Mbps），不是窗口瓶颈；并行流 1→4 有增益（1148→1410 Mbps），16 流无进一步增益。第 1 步不必先调窗口；吞吐的剩余上限（pacing/每路径处理/syscall）未定位，是第 1 步的吞吐工作项（发送合批、socket 缓冲、pacing 配置）。出处：`docs/spikes/reports/iroh-tp-loopback-*.json`。
- **中继够不够 4K**：诚实结论——中继辅助拨号的运行测得 ≈1 Gbps（本地中继 1047、公共中继 1062 Mbps），但两条连接都在毫秒内升级为直连，**纯中继稳态吞吐未验证**（【待验证】已回写 7.2）。已有数据支持的结论是：中继拨号/握手路径无问题；一旦 iroh 能升级直连，带宽远超 4K 码率需求（50–150 Mbps 的 ~7 倍）。关闭方式：两台不能直连的机器，或 iroh `unstable-custom-transports` 的 `PathSelector`。出处：spike-b 第 3 节。
- **跨 NAT 打洞**：**未验证**——本机未装 WSL2、无第二台机器、手机热点待用户执行。iroh 真实跨 NAT 的直连成功率与 `portmapper_config` 的映射支持范围都保持【待验证】。

## 四、待用户参与的未完成项

| 项 | 需要用户做什么 |
|---|---|
| CrossDesk 基线（Task 15） | 同意在本机安装并运行 CrossDesk（免注册，装上即分配设备 ID/密码）；同机首帧、文件速度、画面延迟、操作手感的 10 次手工测量与 240 帧手机拍摄由用户执行 |
| 换网测试（Task 14 第 5 步） | 以管理员运行 `tools/switch-network.ps1`（禁用有线网卡 8 秒后自动恢复；Ctrl+C/脚本错误经 `finally` 自动恢复，但 8 秒窗口内强杀进程会留下禁用状态——此时在管理员终端执行 `Enable-NetAdapter -Name '<网卡名>'` 手动恢复，并用 `Get-NetAdapter` 确认状态为 Up；脚本禁用前也会打印这一命令），按 spike-b 第 4 节的步骤直连/`--relay-only` 各 5 轮 |
| `dxgi_returns_none_on_static_screen` | 解锁桌面、鼠标键盘静止约 2 秒时重跑（R19b 的三次尝试都因用户正在使用桌面而失败） |
| `frame_latency_is_sane` | 解锁桌面时重跑（R19b 已通过过一次；锁屏会话下必败——动画窗口不被合成） |
| HEVC 解码 | 从 Microsoft Store 安装"HEVC 视频扩展"（可选，不阻塞） |
| AV1 编码 / 4K 真实抓屏 | 本机 iGPU 无 AV1 编码器、无 4K 显示器——有硬件才能验证 |
| NAT 打洞 / 纯中继稳态吞吐 | 第二台不能直连的机器（或装 WSL2 / 手机热点），或 iroh `unstable-custom-transports` 的 PathSelector 钉住 relay |
| 限速链路上的流优先级 | 环回无瓶颈测不出优先级收益（本轮为负结果），需限速或真实网络复测 |
| wgpu+Slint 路的显示节拍 | Slint 路不受显示节律约束，产品形态（SyncInterval 1 / frame-latency waitable object）在第 1 步验证 |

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

> **勘误（2026-12-17，R19b 安静解锁桌面复测）**：上面结论 1/2 的"WGC 恒为 30Hz / 只有 DXGI 是
> 60Hz"被推翻——那是繁忙会话（四个 phase 0 任务并行抢同一台机器）的假象，不是 WGC 抓屏路径的
> 性质。安静解锁桌面上 WGC 的 frame_interval p50 = **16.667ms（60Hz）**，与 DXGI 的 16.689ms 相同
> （DXGI dwmflush 16.702ms）；真正稳定的差异在**交付稳定性**：DXGI p95 ≈18ms（贴着 60Hz 节拍）vs
> WGC p95 ≈33.3ms（16.7/33.3 混合交付），以及 WGC 的 `SystemRelativeTime` 不能当采集时间戳（可复算
> 的计数：安静 `capture-wgc.json` 注记 "captured_at clamps: 0 stamps predated session creation
> (clamped to the origin instant), 680 stamps postdated receipt"，即 683 帧里 680 帧戳晚于收到；
> Task 11 loop 的 wgc 行同注记 3097 帧里 3095 帧。原先"≈86% 的帧戳晚于收到"来自已被 R19b 覆盖的
> 忙时会话 JSON，不再可从任何提交 JSON 复算）。推荐 DXGI 为主路的依据改为"交付稳定性 + 时间戳可用 + 静止画面行为"，
> 不再是帧率。前后值见下方 `## 安静环境复测（R19）` 的 capture 三行（p50 33.333/33.332/33.333 →
> 16.667/16.668/16.667）与 `docs/spikes/2026-12-16-spike-a-media-loop.md` 第 3 节。原文保留不改。

```bash
cargo run --release -p media-loop -- --mode capture --source wgc  --tick fixed    --seconds 15 --out docs/spikes/reports/capture-wgc-tickfixed.json
cargo run --release -p media-loop -- --mode capture --source wgc  --tick dwmflush --seconds 15 --out docs/spikes/reports/capture-wgc-dwmflush.json
cargo run --release -p media-loop -- --mode capture --source dxgi --tick fixed    --seconds 15 --out docs/spikes/reports/capture-dxgi.json
cargo run --release -p media-loop -- --mode capture --source dxgi --tick dwmflush --seconds 15 --out docs/spikes/reports/capture-dxgi-dwmflush.json
```


## 安静环境复测（R19）

日期 2026-12-17。Task 3–10、7b 的全部 media-loop 数字都是在四个实现者并行抢同一 iGPU/CPU 时测的（notes 标注 "measured under concurrent load"）；本节在验证过的安静窗口里重测并给出 before→after。release 构建（`cargo build --release -p media-loop` 一次，之后直接运行 `./target/release/media-loop.exe`，标志与各 brief 的 `cargo run` 形式一致），AC 供电，"before" 取自本轮开始前的提交值（已先复制到 `target/reports-before-r19/`，不入库）。

**安静窗口协议与一次重要的工具修正**：窗口 = 60 秒内 tasklist 无 `cargo.exe`/`rustc.exe`/`media-loop*.exe`/`iroh-probe.exe`，每 15s 轮询、5 次连续干净才成立，每次运行前重新建立。轮询检查器做过阳性对照（放一个名为 `cargo.exe` 的无害进程，脚本必须报 BUSY；移除后必须报 QUIET）。首次实现用 `tasklist /FO CSV`，阳性对照证明该输出形式在 Git Bash 管道里完全看不到进程（纯表格形式正常），15:00–15:31 的一轮检查因此全部作废，全部计算类运行在修正后的检查器下重跑；本节只认修正后（v3）的时间戳。

**锁屏**：本机会话自 15:00 之前起锁屏（`LockApp.exe` + `LogonUI.exe` 常驻），前台轮询等待解锁约 4.5 小时（至 19:41）未果。锁屏不影响纯计算模式，synthetic/convert/encode/encode-pipeline/decode 共 22 次运行全部在 v3 安静窗口内完成并入库；但抓屏与 present 依赖桌面合成：锁屏下 WGC 三次尝试各只收到 2–3 帧（正常应 ~570 帧），DXGI 桌面复制直接 `拒绝访问 (0x80070005)`，present 两个模式各试跑一次跑完、数字未采纳。JSON 当时已回滚为提交值。**R19b 补测（同日 20:41–20:50）**：会话解锁后（并等到 Task 11 的循环矩阵结束、连续 3 分钟无任何 media-loop.exe），这七条命令在各自的 v3 安静窗口内全部重跑成功并入库，下表中这七行已是真实的前后值（before 仍取自 target/reports-before-r19/）。

### 实际运行命令（工作目录 `C:\YQwork\YQdesk`）

```bash
cargo build --release -p media-loop
# synthetic（Task 3）
./target/release/media-loop.exe --mode synthetic --width 1920 --height 1080 --frames 600 --out docs/spikes/reports/synthetic-1080p.json
./target/release/media-loop.exe --mode synthetic --width 3072 --height 1920 --frames 600 --out docs/spikes/reports/synthetic-3k.json
./target/release/media-loop.exe --mode synthetic --width 3840 --height 2160 --frames 600 --out docs/spikes/reports/synthetic-4k.json
# capture（Tasks 4、5）——锁屏期间尝试过（WGC 只收 2-3 帧、DXGI 拒绝访问，无效）；R19b 于 20:41-20:47 解锁后重跑并入库
./target/release/media-loop.exe --mode capture --source wgc  --tick fixed    --seconds 15 --out docs/spikes/reports/capture-wgc.json
./target/release/media-loop.exe --mode capture --source wgc  --tick fixed    --seconds 20 --out docs/spikes/reports/capture-wgc-tickfixed.json
./target/release/media-loop.exe --mode capture --source wgc  --tick dwmflush --seconds 20 --out docs/spikes/reports/capture-wgc-dwmflush.json
./target/release/media-loop.exe --mode capture --source dxgi --tick fixed    --seconds 15 --out docs/spikes/reports/capture-dxgi.json        # 锁屏尝试失败；R19b 解锁后重跑成功
./target/release/media-loop.exe --mode capture --source dxgi --tick dwmflush --seconds 15 --out docs/spikes/reports/capture-dxgi-dwmflush.json # 锁屏尝试失败；R19b 解锁后重跑成功
# convert（Task 6）
./target/release/media-loop.exe --mode convert --source synthetic --width 1920 --height 1080 --out docs/spikes/reports/convert-1080p.json
./target/release/media-loop.exe --mode convert --source synthetic --width 3072 --height 1920 --out docs/spikes/reports/convert-3k.json
./target/release/media-loop.exe --mode convert --source synthetic --width 2560 --height 1600 --out docs/spikes/reports/convert-2560x1600.json
# encode（Task 7）
./target/release/media-loop.exe --mode encode --codec h264 --width 1920 --height 1080 --frames 600 --bitrate-kbps 6000  --out docs/spikes/reports/encode-h264-1080p.json
./target/release/media-loop.exe --mode encode --codec h264 --width 3072 --height 1920 --frames 600 --bitrate-kbps 15000 --out docs/spikes/reports/encode-h264-3k.json
./target/release/media-loop.exe --mode encode --codec h264 --width 3840 --height 2160 --frames 600 --bitrate-kbps 30000 --out docs/spikes/reports/encode-h264-4k.json
./target/release/media-loop.exe --mode encode --codec hevc --width 1920 --height 1080 --frames 600 --bitrate-kbps 6000  --out docs/spikes/reports/encode-hevc-1080p.json
./target/release/media-loop.exe --mode encode --codec hevc --width 3072 --height 1920 --frames 600 --bitrate-kbps 15000 --out docs/spikes/reports/encode-hevc-3k.json
./target/release/media-loop.exe --mode encode --codec hevc --width 3840 --height 2160 --frames 600 --bitrate-kbps 30000 --out docs/spikes/reports/encode-hevc-4k.json
# encode-pipeline（Task 7b）
./target/release/media-loop.exe --mode encode-pipeline --codec h264 --width 1920 --height 1080 --frames 600 --bitrate-kbps 6000  --out docs/spikes/reports/encode-pipeline-h264-1080p.json
./target/release/media-loop.exe --mode encode-pipeline --codec h264 --width 3072 --height 1920 --frames 600 --bitrate-kbps 15000 --out docs/spikes/reports/encode-pipeline-h264-3k.json
./target/release/media-loop.exe --mode encode-pipeline --codec h264 --width 3840 --height 2160 --frames 600 --bitrate-kbps 30000 --out docs/spikes/reports/encode-pipeline-h264-4k.json
./target/release/media-loop.exe --mode encode-pipeline --codec hevc --width 1920 --height 1080 --frames 600 --bitrate-kbps 6000  --out docs/spikes/reports/encode-pipeline-hevc-1080p.json
./target/release/media-loop.exe --mode encode-pipeline --codec hevc --width 3072 --height 1920 --frames 600 --bitrate-kbps 15000 --out docs/spikes/reports/encode-pipeline-hevc-3k.json
./target/release/media-loop.exe --mode encode-pipeline --codec hevc --width 3840 --height 2160 --frames 600 --bitrate-kbps 30000 --out docs/spikes/reports/encode-pipeline-hevc-4k.json
# decode（Task 8）——先重建 dump（先删旧文件）
./target/release/media-loop.exe --mode encode --codec h264 --width 1920  --height 1080 --frames 600 --bitrate-kbps 6000  --dump target/h264-1080p.bin     --out target/encode-for-dump-1080p.json
./target/release/media-loop.exe --mode encode --codec h264 --width 3072 --height 1920 --frames 600 --bitrate-kbps 15000 --dump target/h264-3072x1920.bin --out target/encode-for-dump-3k.json
./target/release/media-loop.exe --mode decode --codec h264 --width 1920  --height 1080 --input target/h264-1080p.bin     --out docs/spikes/reports/decode-h264-1080p.json
./target/release/media-loop.exe --mode decode --codec h264 --width 3072 --height 1920 --input target/h264-3072x1920.bin --out docs/spikes/reports/decode-h264-3072x1920.json
# present（Tasks 9、10）——锁屏期间尝试过（跑完但数字未采纳）；R19b 于 20:49-20:50 解锁后重跑并入库
./target/release/media-loop.exe --mode present --present wgpu-slint --width 1920 --height 1080 --seconds 10 --out docs/spikes/reports/present-wgpu-slint.json
./target/release/media-loop.exe --mode present --present d3d11      --width 1920 --height 1080 --seconds 10 --out docs/spikes/reports/present-d3d11.json
```

### before → after（每行一个 JSON+stage；粗体百分比 = p50 移动超过 20%）

| 文件 | stage | count | p50 | p95 | 备注 |
|---|---|---|---|---|---|
| `capture-dxgi-dwmflush.json` | `capture_latency_ms` | 899 → 900 | 1.352 → 1.239 | 2.359 → 1.797 |  |
| `capture-dxgi-dwmflush.json` | `capture_poll_hit_ms` | 899 → 900 | 0.661 → 0.73 | 1.029 → 1.078 |  |
| `capture-dxgi-dwmflush.json` | `capture_poll_ms` | 899 → 900 | 0.661 → 0.73 | 1.029 → 1.078 |  |
| `capture-dxgi-dwmflush.json` | `frame_interval_ms` | 898 → 899 | 16.705 → 16.702 | 18.71 → 18.357 |  |
| `capture-dxgi.json` | `capture_latency_ms` | 902 → 901 | 0.585 → 0.689 | 1.018 → 1.061 |  |
| `capture-dxgi.json` | `capture_poll_hit_ms` | 902 → 901 | 7.872 → 7.447 | 16.045 → 16.165 |  |
| `capture-dxgi.json` | `capture_poll_ms` | 1703 → 1693 | 8.165 → 8.181 | 15.58 → 15.562 |  |
| `capture-dxgi.json` | `frame_interval_ms` | 901 → 900 | 16.683 → 16.689 | 18.051 → 17.992 |  |
| `capture-wgc-dwmflush.json` | `capture_latency_ms` | 585 → 838 | 0 → 0 | 0 → 0 |  |
| `capture-wgc-dwmflush.json` | `capture_poll_hit_ms` | 585 → 838 | 0.926 → 1.087 | 1.492 → 1.559 |  |
| `capture-wgc-dwmflush.json` | `capture_poll_ms` | 7636 → 8200 | 1.116 → 1.121 | 1.578 → 1.581 |  |
| `capture-wgc-dwmflush.json` | `frame_interval_ms` | 584 → 837 | 33.332 → 16.668 **-50%** | 33.334 → 33.336 |  |
| `capture-wgc-tickfixed.json` | `capture_latency_ms` | 543 → 918 | 0 → 0 | 0 → 0 |  |
| `capture-wgc-tickfixed.json` | `capture_poll_hit_ms` | 543 → 918 | 1.344 → 1.341 | 2.51 → 2.477 |  |
| `capture-wgc-tickfixed.json` | `capture_poll_ms` | 5911 → 7892 | 2.397 → 2.316 | 2.653 → 2.68 |  |
| `capture-wgc-tickfixed.json` | `frame_interval_ms` | 542 → 917 | 33.333 → 16.667 **-50%** | 33.334 → 33.334 |  |
| `capture-wgc.json` | `capture_latency_ms` | 573 → 683 | 0 → 0 | 13.255 → 0 |  |
| `capture-wgc.json` | `capture_poll_hit_ms` | 573 → 683 | 1.396 → 1.38 | 2.53 → 2.508 |  |
| `capture-wgc.json` | `capture_poll_ms` | 5906 → 5977 | 2.371 → 2.341 | 2.612 → 2.677 |  |
| `capture-wgc.json` | `frame_interval_ms` | 572 → 682 | 33.333 → 16.667 **-50%** | 33.334 → 33.334 |  |
| `convert-1080p.json` | `convert_gpu_ms` | 600 → 600 | 0.036 → 0.03 | 0.116 → 0.175 |  |
| `convert-1080p.json` | `convert_submit_ms` | 600 → 600 | 0.617 → 0.594 | 0.996 → 0.974 |  |
| `convert-2560x1600.json` | `convert_gpu_ms` | 600 → 600 | 0.041 → 0.03 **-25%** | 0.111 → 0.175 |  |
| `convert-2560x1600.json` | `convert_submit_ms` | 600 → 600 | 0.529 → 0.627 | 0.91 → 0.983 |  |
| `convert-3k.json` | `convert_gpu_ms` | 600 → 600 | 0.047 → 0.033 **-31%** | 0.108 → 0.13 |  |
| `convert-3k.json` | `convert_submit_ms` | 600 → 600 | 0.564 → 0.467 | 0.905 → 0.891 |  |
| `decode-h264-1080p.json` | `decode_latency_ms` | 600 → 600 | 2.006 → 1.707 | 3.727 → 3.081 |  |
| `decode-h264-3072x1920.json` | `decode_latency_ms` | 600 → 600 | 3.011 → 2.243 **-26%** | 13.901 → 6.215 |  |
| `encode-h264-1080p.json` | `encode_latency_ms` | 600 → 600 | 6.552 → 7.716 | 12.686 → 10.627 |  |
| `encode-h264-1080p.json` | `encode_submit_ms` | 600 → 600 | 1.084 → 0.705 **-35%** | 2.191 → 1.732 |  |
| `encode-h264-1080p.json` | `frame_bytes` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-h264-3k.json` | `encode_latency_ms` | 600 → 600 | 18.338 → 16.835 | 27.453 → 26.574 |  |
| `encode-h264-3k.json` | `encode_submit_ms` | 600 → 600 | 1.251 → 1.237 | 2.32 → 2.281 |  |
| `encode-h264-3k.json` | `frame_bytes` | 600 → 600 | 31248 → 31248 | 31250 → 31250 |  |
| `encode-h264-4k.json` | `encode_latency_ms` | 600 → 600 | 22.474 → 21.381 | 32.829 → 31.24 |  |
| `encode-h264-4k.json` | `encode_submit_ms` | 600 → 600 | 1.225 → 1.264 | 2.167 → 2.243 |  |
| `encode-h264-4k.json` | `frame_bytes` | 600 → 600 | 62498 → 62498 | 62500 → 62500 |  |
| `encode-hevc-1080p.json` | `encode_latency_ms` | 600 → 600 | 7.908 → 8.314 | 14.989 → 11.342 |  |
| `encode-hevc-1080p.json` | `encode_submit_ms` | 600 → 600 | 1.658 → 1.097 **-34%** | 3.217 → 2.294 |  |
| `encode-hevc-1080p.json` | `frame_bytes` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-hevc-3k.json` | `encode_latency_ms` | 600 → 600 | 23.1 → 15.43 **-33%** | 34.708 → 23.496 |  |
| `encode-hevc-3k.json` | `encode_submit_ms` | 600 → 600 | 1.787 → 1.398 **-22%** | 3.653 → 2.62 |  |
| `encode-hevc-3k.json` | `frame_bytes` | 600 → 600 | 31248 → 31248 | 31252 → 31252 |  |
| `encode-hevc-4k.json` | `encode_latency_ms` | 600 → 600 | 26.096 → 20.318 **-22%** | 41.37 → 31.322 |  |
| `encode-hevc-4k.json` | `encode_submit_ms` | 600 → 600 | 1.695 → 1.587 | 3.008 → 2.882 |  |
| `encode-hevc-4k.json` | `frame_bytes` | 600 → 600 | 62500 → 62500 | 62500 → 62500 |  |
| `encode-pipeline-h264-1080p.json` | `encode_latency_ms_d1` | 600 → 600 | 3.058 → 4.381 **+43%** | 7.149 → 6.989 |  |
| `encode-pipeline-h264-1080p.json` | `encode_latency_ms_d2` | 600 → 600 | 3.411 → 4.459 **+31%** | 4.523 → 5.825 |  |
| `encode-pipeline-h264-1080p.json` | `encode_latency_ms_d4` | 600 → 600 | 3.1 → 4.028 **+30%** | 3.731 → 6.334 |  |
| `encode-pipeline-h264-1080p.json` | `encode_latency_ms_d8` | 600 → 600 | 3.066 → 4.02 **+31%** | 3.681 → 5.037 |  |
| `encode-pipeline-h264-1080p.json` | `encode_submit_ms_d1` | 600 → 600 | 0.664 → 0.696 | 1.217 → 1.184 |  |
| `encode-pipeline-h264-1080p.json` | `encode_submit_ms_d2` | 600 → 600 | 0.846 → 0.705 | 1.602 → 1.29 |  |
| `encode-pipeline-h264-1080p.json` | `encode_submit_ms_d4` | 600 → 600 | 0.705 → 0.682 | 1.19 → 1.311 |  |
| `encode-pipeline-h264-1080p.json` | `encode_submit_ms_d8` | 600 → 600 | 0.693 → 0.683 | 1.194 → 1.139 |  |
| `encode-pipeline-h264-1080p.json` | `frame_bytes_d1` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-h264-1080p.json` | `frame_bytes_d2` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-h264-1080p.json` | `frame_bytes_d4` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-h264-1080p.json` | `frame_bytes_d8` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-h264-3k.json` | `encode_latency_ms_d1` | 600 → 600 | 6.663 → 6.816 | 7.957 → 15.508 |  |
| `encode-pipeline-h264-3k.json` | `encode_latency_ms_d2` | 600 → 600 | 6.669 → 6.841 | 7.925 → 8.892 |  |
| `encode-pipeline-h264-3k.json` | `encode_latency_ms_d4` | 600 → 600 | 6.585 → 6.814 | 7.903 → 8.517 |  |
| `encode-pipeline-h264-3k.json` | `encode_latency_ms_d8` | 600 → 600 | 6.568 → 6.788 | 7.456 → 9.149 |  |
| `encode-pipeline-h264-3k.json` | `encode_submit_ms_d1` | 600 → 600 | 0.936 → 0.749 | 1.63 → 1.492 |  |
| `encode-pipeline-h264-3k.json` | `encode_submit_ms_d2` | 600 → 600 | 0.935 → 0.739 **-21%** | 1.674 → 1.471 |  |
| `encode-pipeline-h264-3k.json` | `encode_submit_ms_d4` | 600 → 600 | 0.941 → 0.773 | 1.763 → 1.676 |  |
| `encode-pipeline-h264-3k.json` | `encode_submit_ms_d8` | 600 → 600 | 0.908 → 0.752 | 1.528 → 1.463 |  |
| `encode-pipeline-h264-3k.json` | `frame_bytes_d1` | 600 → 600 | 31248 → 31248 | 31250 → 31250 |  |
| `encode-pipeline-h264-3k.json` | `frame_bytes_d2` | 600 → 600 | 31248 → 31248 | 31250 → 31250 |  |
| `encode-pipeline-h264-3k.json` | `frame_bytes_d4` | 600 → 600 | 31248 → 31248 | 31250 → 31250 |  |
| `encode-pipeline-h264-3k.json` | `frame_bytes_d8` | 600 → 600 | 31248 → 31248 | 31250 → 31250 |  |
| `encode-pipeline-h264-4k.json` | `encode_latency_ms_d1` | 600 → 600 | 8.876 → 9.2 | 9.949 → 12.25 |  |
| `encode-pipeline-h264-4k.json` | `encode_latency_ms_d2` | 600 → 600 | 8.878 → 9.207 | 9.74 → 11.419 |  |
| `encode-pipeline-h264-4k.json` | `encode_latency_ms_d4` | 600 → 600 | 8.905 → 9.245 | 9.791 → 10.869 |  |
| `encode-pipeline-h264-4k.json` | `encode_latency_ms_d8` | 600 → 600 | 8.936 → 9.233 | 9.83 → 11.341 |  |
| `encode-pipeline-h264-4k.json` | `encode_submit_ms_d1` | 600 → 600 | 1.047 → 0.812 **-22%** | 1.714 → 1.575 |  |
| `encode-pipeline-h264-4k.json` | `encode_submit_ms_d2` | 600 → 600 | 1.044 → 0.786 **-25%** | 1.592 → 1.582 |  |
| `encode-pipeline-h264-4k.json` | `encode_submit_ms_d4` | 600 → 600 | 1.046 → 0.78 **-25%** | 1.768 → 1.43 |  |
| `encode-pipeline-h264-4k.json` | `encode_submit_ms_d8` | 600 → 600 | 1.094 → 0.835 **-24%** | 1.742 → 1.536 |  |
| `encode-pipeline-h264-4k.json` | `frame_bytes_d1` | 600 → 600 | 62498 → 62498 | 62500 → 62500 |  |
| `encode-pipeline-h264-4k.json` | `frame_bytes_d2` | 600 → 600 | 62498 → 62498 | 62500 → 62500 |  |
| `encode-pipeline-h264-4k.json` | `frame_bytes_d4` | 600 → 600 | 62498 → 62498 | 62500 → 62500 |  |
| `encode-pipeline-h264-4k.json` | `frame_bytes_d8` | 600 → 600 | 62498 → 62498 | 62500 → 62500 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_latency_ms_d1` | 600 → 600 | 4.28 → 4.451 | 8.387 → 7.324 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_latency_ms_d2` | 600 → 600 | 4.203 → 4.279 | 5.68 → 5.615 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_latency_ms_d4` | 600 → 600 | 4.181 → 4.302 | 5.681 → 5.957 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_latency_ms_d8` | 600 → 600 | 4.232 → 5.354 **+26%** | 6.495 → 7.233 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_submit_ms_d1` | 600 → 600 | 0.938 → 0.837 | 2.018 → 1.559 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_submit_ms_d2` | 600 → 600 | 0.909 → 0.886 | 1.739 → 1.772 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_submit_ms_d4` | 600 → 600 | 0.876 → 0.903 | 1.678 → 1.768 |  |
| `encode-pipeline-hevc-1080p.json` | `encode_submit_ms_d8` | 600 → 600 | 0.918 → 0.958 | 1.847 → 1.75 |  |
| `encode-pipeline-hevc-1080p.json` | `frame_bytes_d1` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-hevc-1080p.json` | `frame_bytes_d2` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-hevc-1080p.json` | `frame_bytes_d4` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-hevc-1080p.json` | `frame_bytes_d8` | 600 → 600 | 12500 → 12500 | 12500 → 12500 |  |
| `encode-pipeline-hevc-3k.json` | `encode_latency_ms_d1` | 600 → 600 | 6.481 → 6.909 | 13.411 → 15.404 |  |
| `encode-pipeline-hevc-3k.json` | `encode_latency_ms_d2` | 600 → 600 | 6.833 → 6.88 | 9.996 → 8.933 |  |
| `encode-pipeline-hevc-3k.json` | `encode_latency_ms_d4` | 600 → 600 | 6.881 → 6.898 | 8.285 → 9.068 |  |
| `encode-pipeline-hevc-3k.json` | `encode_latency_ms_d8` | 600 → 600 | 6.724 → 6.883 | 8.206 → 9.141 |  |
| `encode-pipeline-hevc-3k.json` | `encode_submit_ms_d1` | 600 → 600 | 0.625 → 1.047 **+68%** | 1.413 → 2.119 |  |
| `encode-pipeline-hevc-3k.json` | `encode_submit_ms_d2` | 600 → 600 | 0.803 → 1.009 **+26%** | 3.993 → 1.978 |  |
| `encode-pipeline-hevc-3k.json` | `encode_submit_ms_d4` | 600 → 600 | 1.036 → 1.033 | 1.739 → 2.132 |  |
| `encode-pipeline-hevc-3k.json` | `encode_submit_ms_d8` | 600 → 600 | 0.876 → 1.034 | 1.533 → 2.169 |  |
| `encode-pipeline-hevc-3k.json` | `frame_bytes_d1` | 600 → 600 | 31248 → 31248 | 31252 → 31252 |  |
| `encode-pipeline-hevc-3k.json` | `frame_bytes_d2` | 600 → 600 | 31248 → 31248 | 31252 → 31252 |  |
| `encode-pipeline-hevc-3k.json` | `frame_bytes_d4` | 600 → 600 | 31248 → 31248 | 31252 → 31252 |  |
| `encode-pipeline-hevc-3k.json` | `frame_bytes_d8` | 600 → 600 | 31248 → 31248 | 31252 → 31252 |  |
| `encode-pipeline-hevc-4k.json` | `encode_latency_ms_d1` | 600 → 600 | 9.272 → 9.334 | 12.362 → 12.885 |  |
| `encode-pipeline-hevc-4k.json` | `encode_latency_ms_d2` | 600 → 600 | 9.024 → 9.305 | 11.524 → 11.597 |  |
| `encode-pipeline-hevc-4k.json` | `encode_latency_ms_d4` | 600 → 600 | 9.404 → 9.449 | 11.236 → 11.79 |  |
| `encode-pipeline-hevc-4k.json` | `encode_latency_ms_d8` | 600 → 600 | 9.336 → 9.408 | 11.627 → 11.879 |  |
| `encode-pipeline-hevc-4k.json` | `encode_submit_ms_d1` | 600 → 600 | 0.948 → 1.026 | 1.63 → 2.137 |  |
| `encode-pipeline-hevc-4k.json` | `encode_submit_ms_d2` | 600 → 600 | 0.913 → 1.046 | 1.507 → 2.141 |  |
| `encode-pipeline-hevc-4k.json` | `encode_submit_ms_d4` | 600 → 600 | 0.998 → 1.126 | 1.606 → 2.271 |  |
| `encode-pipeline-hevc-4k.json` | `encode_submit_ms_d8` | 600 → 600 | 0.999 → 1.123 | 1.638 → 2.349 |  |
| `encode-pipeline-hevc-4k.json` | `frame_bytes_d1` | 600 → 600 | 62500 → 62500 | 62500 → 62500 |  |
| `encode-pipeline-hevc-4k.json` | `frame_bytes_d2` | 600 → 600 | 62500 → 62500 | 62500 → 62500 |  |
| `encode-pipeline-hevc-4k.json` | `frame_bytes_d4` | 600 → 600 | 62500 → 62500 | 62500 → 62500 |  |
| `encode-pipeline-hevc-4k.json` | `frame_bytes_d8` | 600 → 600 | 62500 → 62500 | 62500 → 62500 |  |
| `present-d3d11.json` | `present_call_ms` | 600 → 600 | 0.908 → 9.177 **+911%** | 1.33 → 11.827 |  |
| `present-d3d11.json` | `present_import_ms` | 600 → 600 | 0.705 → 0.804 | 1.077 → 1.221 |  |
| `present-d3d11.json` | `present_interval_ms` | 599 → 599 | 5.312 → 16.599 **+212%** | 9.793 → 19.499 |  |
| `present-d3d11.json` | `present_submit_ms` | 600 → 600 | 0.189 → 8.418 **+4357%** | 0.34 → 11.049 |  |
| `present-wgpu-slint.json` | `present_call_ms` | 600 → 600 | 0.623 → 0.844 **+36%** | 1.992 → 3.433 |  |
| `present-wgpu-slint.json` | `present_import_ms` | 600 → 600 | 0.619 → 0.837 **+35%** | 1.989 → 3.429 |  |
| `present-wgpu-slint.json` | `present_interval_ms` | 599 → 599 | 4.962 → 7.088 **+43%** | 7.678 → 11.058 |  |
| `present-wgpu-slint.json` | `present_submit_ms` | 600 → 600 | 0.001 → 0.001 **+22%** | 0.002 → 0.003 |  |
| `synthetic-1080p.json` | `readback_bgra_ms` | 600 → 600 | 6.098 → 9.188 **+51%** | 8.927 → 12.538 |  |
| `synthetic-1080p.json` | `readback_nv12_ms` | 600 → 600 | 2.672 → 4.064 **+52%** | 4.362 → 5.526 |  |
| `synthetic-1080p.json` | `upload_bgra_ms` | 600 → 600 | 0.816 → 1.378 **+69%** | 1.356 → 1.876 |  |
| `synthetic-3k.json` | `readback_bgra_ms` | 600 → 600 | 13.339 → 19.552 **+47%** | 18.712 → 24.809 |  |
| `synthetic-3k.json` | `readback_nv12_ms` | 600 → 600 | 6.319 → 8.886 **+41%** | 8.878 → 11.823 |  |
| `synthetic-3k.json` | `upload_bgra_ms` | 600 → 600 | 4.705 → 6.861 **+46%** | 6.802 → 8.246 |  |
| `synthetic-4k.json` | `readback_bgra_ms` | 600 → 600 | 17.941 → 26.534 **+48%** | 26.098 → 32.051 |  |
| `synthetic-4k.json` | `readback_nv12_ms` | 600 → 600 | 8.465 → 12.536 **+48%** | 12.298 → 15.547 |  |
| `synthetic-4k.json` | `upload_bgra_ms` | 600 → 600 | 6.334 → 9.609 **+52%** | 9.374 → 11.43 |  |

### 安静窗口证据（修正后检查器 v3 的时间戳；每次运行前重新验证）

| 运行 | QUIET 时刻 | 结果 |
|---|---|---|
| R2-synthetic-1080p | 16:37:22 | 入库 |
| R2-synthetic-3k | 16:38:53 | 入库 |
| R2-synthetic-4k | 16:40:42 | 入库 |
| R2-convert-1080p | 16:42:47 | 入库 |
| R2-convert-3k | 16:44:13 | 入库 |
| R2-convert-2560x1600 | 16:45:36 | 入库 |
| R2-encode-h264-1080p | 16:47:03 | 入库 |
| R2-encode-h264-3k | 16:48:25 | 入库 |
| R2-encode-h264-4k | 16:49:52 | 入库 |
| R2-encode-hevc-1080p | 16:52:12 | 入库；16:50:47 轮询曾报 BUSY（外部 `media-loop.exe` PID 32428），脚本等其消失后才放行 |
| R2-encode-hevc-3k | 16:53:51 | 入库 |
| R2-encode-hevc-4k | 16:55:19 | 入库 |
| R2-encode-pipeline-h264-1080p | 16:56:49 | 入库 |
| R2-encode-pipeline-h264-3k | 16:58:17 | 入库 |
| R2-encode-pipeline-h264-4k | 16:59:53 | 入库 |
| R2-encode-pipeline-hevc-1080p | 17:01:39 | 入库 |
| R2-encode-pipeline-hevc-3k | 17:03:11 | 入库 |
| R2-encode-pipeline-hevc-4k | 17:04:48 | 入库 |
| R2-encode-dump-1080p | 17:06:36 | 入库（dump 写 target/） |
| R2-encode-dump-3k | 17:07:57 | 入库（dump 写 target/） |
| R2-decode-h264-1080p | 17:09:25 | 入库 |
| R2-decode-h264-3072x1920 | 17:10:42 | 入库 |
| FB-capture-wgc | 19:42:46 | 锁屏尝试：15s 只收 3 帧，无效，JSON 回滚 |
| FB-capture-wgc-tickfixed | 19:44:18 | 锁屏尝试：20s 只收 3 帧，无效，JSON 回滚 |
| FB-capture-wgc-dwmflush | 19:45:53 | 锁屏尝试：20s 只收 3 帧，无效，JSON 回滚 |
| FB-capture-dxgi | 19:47:33 | 锁屏尝试：`拒绝访问 (0x80070005)` |
| FB-capture-dxgi-dwmflush | 19:48:51 | 锁屏尝试：`拒绝访问 (0x80070005)` |
| FB-present-wgpu-slint | 19:50:06 | 锁屏尝试：跑完但锁屏桌面非验证窗口，数字未采纳，JSON 回滚 |
| FB-present-d3d11 | 19:51:45 | 锁屏尝试：跑完但锁屏桌面非验证窗口，数字未采纳，JSON 回滚 |
| R19b-capture-wgc | 20:41:34 | 入库（先等 Task 11 的循环矩阵结束：20:30-20:38 期间 BUSY，其后连续 3 分钟无 media-loop.exe） |
| R19b-capture-wgc-tickfixed | 20:43:14 | 入库 |
| R19b-capture-wgc-dwmflush | 20:44:47 | 入库 |
| R19b-capture-dxgi | 20:46:17 | 入库 |
| R19b-capture-dxgi-dwmflush | 20:47:43 | 入库 |
| R19b-present-wgpu-slint | 20:49:07 | 入库 |
| R19b-present-d3d11 | 20:50:24 | 入库 |

另记录：15:00–15:31 有一轮计算类运行，其前置检查被阳性对照证明是盲检（`tasklist /FO CSV` 在管道里看不到进程），该轮数字被 16:36–17:10 的 v3 复跑覆盖（两次复跑数值一致性也印证了机器上并无并发构建负载）。捕获窗口证据时还发现等待解锁的脚本曾误报 UNLOCKED（tasklist 偶发空输出），修正为"必须看到 explorer.exe 且 >100 行才算有效轮询"。

### 测试结果（每条命令实际输出摘要）

1. `cargo test -p media-loop -- --ignored dxgi_returns_none_on_static_screen`——共 3 次尝试（19:51 / 19:53 / 19:54，间隔约 1 分钟），**全部 FAILED**，同一原因：`DxgiCapture::new` 返回 `HRESULT(0x80070005) 拒绝访问`（锁屏的安全桌面禁止桌面复制）。这是环境限制（会话锁屏），不是代码缺陷；未通过的原因与 Task 5 结论 5 所述"待静默复测轮"一致，但静默复测轮同样被锁屏挡住。
2. `cargo test -p media-loop -- --ignored frame_latency_is_sane`——FAILED：`只抓到 9 帧`（断言需 ≥60；锁屏下动画窗口不被合成，约 86 秒只收到 9 帧）。同一环境限制。
3. `cargo test --workspace`——**通过**：全部 target 0 failed（非忽略测试共 7 个：3+1+2+1，全过）。
4. `cargo test -p media-loop -- --ignored`（另用 `--no-fail-fast` 跑完整套）——13 个忽略测试中 **11 通过、2 失败**：color 1、encode 4、gpu 3、present 2（`d3d11_presenter_shows_frame`、`wgpu_slint_shows_frame_and_overlay`）、roundtrip 1 全过；失败的正是上面 capture.rs 的两个，原因均为锁屏环境。注意 present 相关测试在锁屏下通过，说明 present 路径不依赖被合成的桌面，但其测量数字仍按协议不计入本轮结论。

R19b（解锁后重测，用户正在使用机器）：
5. `cargo test -p media-loop -- --ignored dxgi_returns_none_on_static_screen`——3 次尝试（20:51:26 / 20:52:37 / 20:53:42，间隔约 1 分钟），**全部 FAILED**，原因与锁屏轮完全不同：桌面复制 API 正常出帧，三次都在同一断言失败——`静止画面下 10 次里有 10 次拿到了帧`（capture.rs:65）。用户正在使用机器、桌面不静止，这正是该测试的设计场景，属环境限制而非代码缺陷。
6. `cargo test -p media-loop --no-fail-fast -- --ignored`（R19b）——13 个忽略测试 **12 通过、1 失败**：`frame_latency_is_sane` 本轮**通过**（5.65s，抓帧充足），失败的仅剩 `dxgi_returns_none_on_static_screen`（上述"桌面不静止"原因）。
7. `cargo test --workspace`（R19b）——全部通过，0 failed（含 Task 13/14 新增的 iroh probe 测试，最大单 target 36 passed）。

### 读数（详见 task-r19-report）

- 编解码与转换类在安静机器上普遍**变好**：`encode_submit_ms` -21%～-35%（h264/hevc 1080p、pipeline 3k/4k）、hevc `encode_latency_ms` -22%～-33%、`decode_latency_ms` -15%～-26%、`convert_gpu_ms` -25%～-31%。方向与"并发负载污染"假设一致。
- synthetic 的 upload/readback **全体变慢 +41%～+69%**，且两轮复跑（盲检轮与 v3 轮）数值几乎一致——这是 12-16 与 12-17 之间真实的机器状态差异，不是负载抖动；最可能是 GPU 功率/时钟状态不同（前一轮四任务并行持续把 iGPU 顶在高频，本轮安静/锁屏下帧间降频，单帧带宽型操作付出升频代价），也不排除驱动或散热状态差异，需受控实验才能定论。encode-pipeline-h264-1080p 的 latency +30%～+43% 同方向。
- frame_bytes 与 count 在所有模式上逐字节/逐帧一致，说明测量本身是稳定的。
- capture/present（R19b 解锁补测）：WGC 三种 tick 的 frame_interval p50 全部由 33.33ms（30Hz）变为 **16.667ms（60Hz）**（p95 仍有 33.3ms 成分，交付呈逐帧/隔帧混合）——Task 5 结论 2 把 30Hz 归为"WGC 抓屏路径的性质"在安静解锁桌面上不成立，繁忙会话下才是 30Hz；DXGI 两种 tick 保持 ~16.7ms 不变。
- present-d3d11 在解锁桌面上 Present 真正等待垂直同步：submit 0.189→8.418ms、call 0.908→9.177ms、present_interval 5.312→16.599ms（60Hz 节拍）；繁忙/锁屏会话下它几乎立即返回，之前的 5.3ms 只是循环节拍而非合成器节拍。present-wgpu-slint 的 import/call/interval 上升 35%～43%（interval 4.962→7.088ms）。
## iroh 探针：优先级、停止发送、数据报（Task 13）

三个场景全部 `--release` 双进程跑在同一台机器的环回上（`network_label=loopback`，
数字不能当成网络性能）。两进程共享同一系统时钟：单程延迟用消息体里的
`spike_common::system_time_ms`（被控端写前打戳、控制端读后打戳），数据报 RTT 用
控制端进程内 `Instant`。三个报告都记录了 `timer_resolution_1ms=true`
（`timeBeginPeriod(1)`：tokio 定时器在 Windows 默认 ~15.6ms 粒度下会把 10ms/5ms/2ms
的节奏拉长到 ~64Hz，探针全程把系统计时分辨率提到 1ms）。注：Task 12 的已提交数字
是在未提高计时分辨率时测的（该守卫是进程级的，2026-12-17 才加入）；那三个场景
没有 <16ms 的定时器节奏，影响可忽略。每轮测量前用 tasklist 确认
60 秒无 cargo.exe/rustc.exe/iroh-probe.exe/media-loop*.exe（15s 轮询），运行期间复查
均为 0。

### 1) 流优先级（priority）

命令（host 先启动）：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario priority
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled priority --bulk-streams 8 --seconds 10 --out docs/spikes/reports/iroh-priority-loopback.json
```

被控端开 8 条 bulk 流灌满链路，另一条流每 10ms 发一条 64 字节消息
（序号 + 发送时间戳），控制端算单程延迟；两轮各 ~990 个样本（count 996/986）：

| 轮次 | p50 (ms) | p95 (ms) | mean (ms) | max (ms) |
|---|---|---|---|---|
| 全部默认优先级 | 1.983 | 7.693 | 2.700 | 23.529 |
| 延迟流 `set_priority(10)` | 2.220 | 9.400 | 3.187 | 28.593 |

**结论（按要求写明）：优先轮没有变好，反而一致地略差**（p95 比值 1.22；单独重复跑
一轮复现同样方向：default p50 1.374/p95 5.531，prioritized p50 2.372/p95 10.595，
排除了轮次顺序/温漂的解释——第一轮在热身后反而更快；重复轮仅在任务报告中
留档，未提交 JSON）。noq 1.7 的调度器语义是
"高优先级流的排队数据总是先发"，但在这个 8 流饱和 + 环回 ~1.4Gbps 的条件下，
`set_priority(10)` 没有降低 64B 消息的单程延迟。对 7.3 的影响：QUIC 流优先级
不能指望零成本生效，媒体层必须准备在应用层自己做优先级排队（例如独立连接、
或验证 `set_incremental`/`send_fairness` 等调度参数后再定）。**这个负结果只
适用于本机环回；在 7.3 定稿前必须在限速（throttled）或真实网络上复查**——
复查实验需要：一条有瓶颈的路径；两轮都施加高于链路速率的 bulk 负载，使发送端
持续积压（permanently backlogged）；与本次相同的 ≥600 样本轮次；并把
`network_label` 更新为真实网络标签。

### 2) 停止发送（stop）

命令：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario stop
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled stop --frame-bytes 262144 --seconds 10 --out docs/spikes/reports/iroh-stop-loopback.json
```

被控端每 5ms 开一条新流发一帧（8 字节帧号头 + 262136 字节填充，共 262144），
控制端只读 8 字节头，对序号小于最新的流调 `stop(0)`。stop 轮共开 1998 帧，
1997 帧被停（只有最后一帧没被停），0 帧"写完才被停"。

- stop→`stopped()` 观察延迟（控制端调 stop 的时间戳 → 被控端 `stopped()`
  完成的时间戳，共享时钟）：count 1997，**p50 0.354ms，p95 1.486ms**，
  mean 0.514ms，max 6.132ms。
- 字节节省：stop 轮被控端实际写出 21.9%（按 8KiB 分块计数；快照在最后一帧
  排空之前，是下界），**bytes_saved_percent = 78.1**。对照轮（不停止，控制端
  必须整读每一帧）：1998/1998 帧全部写满，written_percent = 100.0——不停止的
  代价就是每一帧都要推完。
- 未被停止的流完整到达：**true**（stop 轮最后一帧 262144 字节全部到达且逐字节
  校验通过；对照轮 1998/1998 帧完整）。

**结论**：停止发送在环回上"迟到作废"成立——过时帧的 `stopped()` 亚毫秒级到达
发送端，78% 的字节根本没上线路，且不影响的帧完好无损。7.3 的停止发送设计
可以按计划推进。

### 3) 数据报（datagram）

命令：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario datagram
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled datagram --msgs-per-sec 500 --seconds 10 --out docs/spikes/reports/iroh-datagram-loopback.json
```

**API 确认：iroh 1.7 的 `Connection` 直接暴露 `send_datagram(Bytes)` /
`read_datagram()`（还有 `send_datagram_wait`/`read_many_datagrams`/
`max_datagram_size`），默认开启**——传输配置里 noq 默认
`datagram_receive_buffer_size = Some(…)`；探测到的 `max_datagram_size()` 是
**由路径 MTU 推导、随路径和运行变化的值**：两次环回运行分别测得 1414 和 1162；
真实路径上通常更小（≈1200），鼠标轨迹数据报的载荷预算要按 ~1200 留。
无需额外传输配置即可使用。因此走数据报 ping-pong（500 msg/s，64 字节，
被控端原样回显），RTT 用控制端进程内 `Instant` 计时：

- RTT：count 4992（10 秒窗口内实际发出的全部 4992 条都收到回显并被计时），
  **p50 0.324ms，p95 1.277ms**，mean 0.441ms，max 4.522ms。（该报告 JSON 在
  fix round 1 中随 note 文案更新重新生成过；重测数字与首轮同量级。）
- 丢包：0/4992（环回），本地 `send_datagram` 无失败。

**结论**：iroh 1.7 数据报可用且环回 RTT 亚毫秒级，鼠标轨迹可以直接走
`send_datagram`；不需要回退到"每条消息一条流"的方案
（该回退路径已实现：`StreamPerMessage`，仅在 `max_datagram_size()=None` 时启用；
**本机未执行，未验证**）。

## Task 11：媒体回路总测（--mode loop，2026-12-17）

新增 `--mode loop`：每帧抓屏（或合成源）→ VideoProcessor 转 NV12 → MF 硬编
（单帧在飞）→ MF 硬解（环内等出）→ 上屏，每帧六个时间戳、逐环取差。真实
抓屏行 capture-paced；合成源行按 R24 以 60fps Instant deadline 自 pacing，
并按 R28 用 11 张预生成、预上传的图案纹理轮转（逐帧生成+上传的替代方案实测
~41ms/4K 帧 ≈ 24fps，是测试源的成本而非链路的成本）。实现说明：异步 inbox
解码器 `ProcessInput` 后 ~2ms 才发 HaveOutput，paced 循环必须环内等待
（给 `MfDecoder` 加了对称的 `wait_output`，不改既有路径），否则解码环节整体
偏大一个帧间隔（修前 19.3ms → 修后 2.1ms p50）。

矩阵（每行 60s，release，验证过的安静窗口 + 解锁桌面，直跑 exe；
1080p 6000 kbit/s、3K 15000、4K 30000，gop 30；格式 p50/p95，ms）：

| 行 | 帧/60s | total_ms | capture | convert | encode | decode | present |
|---|---|---|---|---|---|---|---|
| dxgi→d3d11 h264 1080p | 3597 (59.9fps) | **14.122 / 25.984** | 0.688 | 1.849 | 8.582 | 1.818 | 1.197 |
| dxgi→wgpu-slint h264 1080p | 3600 (59.8fps) | **13.709 / 16.737** | 0.587 | 1.673 | 9.085 | 1.783 | 0.634 |
| wgc→d3d11 h264 1080p（对照） | 3097 (51.6fps) | 时间戳伪影* | 0* | 0* | 5.093 | 2.034 | 1.325 |
| dxgi→wgpu-slint h264 3k | 1613 (26.8fps) | 34.152 / 66.771 | 10.739 | 11.537 | 19.522 | 2.123 | 0.769 |
| dxgi→d3d11 h264 3k | 2843 (47.3fps) | 24.444 / 35.737 | 10.805 | 11.512 | 10.358 | 1.918 | 1.089 |
| syn→wgpu-slint h264 4k | 2932 (48.7fps) | 19.995 / 26.691 | — | — | 9.963 | 2.092 | 7.517 |
| syn→d3d11 h264 4k | 3601 (59.9fps) | **12.146 / 13.475** | — | — | 8.700 | 2.206 | 1.058 |
| syn→d3d11 hevc 4k | 未验证 | `no Hevc decoder MFT found for the render GPU (adapter hardware list and inbox/Store decoder list are both empty)` | | | | | |

帧数列是各 JSON 注记的 presented 数（完成整链的帧），fps 是 JSON 注记的
observed chain cadence（实测链路节奏）。
\* wgc 行 captured_at 来自 SystemRelativeTime，3097 帧里 3095 帧晚于收到，
capture_latency/convert_submit/total_ms 从收到之后才起算（时间戳伪影），
只作节奏对照。3K 两行与 4K wgpu 行未到 60fps：串行 depth-1 链处理时间
（3K ≈ 20.5ms、Slint 4K present 7.5ms + 渲染争用）超 16.7ms 帧预算。

通过标准判定（0.2 原型 A）：1080p60 ≤ 15ms **达标**（14.122 / 13.709ms p50，
均 ~60fps，zero_copy=true）；4K60 合成源 ≤ 25ms **达标**（12.146ms p50
@59.9fps，zero_copy=true；Slint 上屏 19.995ms p50 但 48.7fps）；两条路径的
延迟与代码量**有记录**（wgpu/Slint 704 行 vs d3d11 430 行专有代码）。结论
详见 `docs/spikes/2026-12-16-spike-a-media-loop.md`。

```bash
./target/release/media-loop.exe --mode loop --source dxgi --present wgpu-slint --codec h264 --width 1920 --height 1080 --seconds 60 --gop 30 --bitrate-kbps 6000  --out docs/spikes/reports/loop-dxgi-wgpu-slint-h264-1080p.json
./target/release/media-loop.exe --mode loop --source dxgi --present d3d11      --codec h264 --width 1920 --height 1080 --seconds 60 --gop 30 --bitrate-kbps 6000  --out docs/spikes/reports/loop-dxgi-d3d11-h264-1080p.json
./target/release/media-loop.exe --mode loop --source dxgi --present wgpu-slint --codec h264 --width 3072 --height 1920 --seconds 60 --gop 30 --bitrate-kbps 15000 --out docs/spikes/reports/loop-dxgi-wgpu-slint-h264-3k.json
./target/release/media-loop.exe --mode loop --source dxgi --present d3d11      --codec h264 --width 3072 --height 1920 --seconds 60 --gop 30 --bitrate-kbps 15000 --out docs/spikes/reports/loop-dxgi-d3d11-h264-3k.json
./target/release/media-loop.exe --mode loop --source synthetic --present wgpu-slint --codec h264 --width 3840 --height 2160 --seconds 60 --gop 30 --bitrate-kbps 30000 --out docs/spikes/reports/loop-syn-wgpu-slint-h264-4k.json
./target/release/media-loop.exe --mode loop --source synthetic --present d3d11      --codec h264 --width 3840 --height 2160 --seconds 60 --gop 30 --bitrate-kbps 30000 --out docs/spikes/reports/loop-syn-d3d11-h264-4k.json
./target/release/media-loop.exe --mode loop --source wgc       --present d3d11      --codec h264 --width 1920 --height 1080 --seconds 60 --gop 30 --bitrate-kbps 6000  --out docs/spikes/reports/loop-wgc-d3d11-h264-1080p.json
./target/release/media-loop.exe --mode loop --source synthetic --present d3d11      --codec hevc --width 3840 --height 2160 --seconds 60 --gop 30 --bitrate-kbps 30000  # 失败：无 HEVC 解码器（未验证）
```

