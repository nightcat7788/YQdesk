# Spike A: media loop（phase 0）——结论

capture → convert → encode → decode → present，每一环单独测过（Task 3–10、7b，
报告在 `docs/spikes/reports/`），本文件按固定六节给出媒体回路的最终结论：
环境、内存搬运的代价、抓屏、全链路逐环延迟、两条上屏路径、对照设计文档
通过标准的判定。Task 9/10 的路线调查记录与驱动事实分别保留在第 5 节内，
没有删除。数字来源：单环数字来自 R19/R19b 安静窗口复测（计算类 R19 完成；
抓屏与单环 present 被会话锁屏挡住，由 R19b 于解锁后补测，两组 before→after
都在 phase0-results.md 留档）；第 4/6 节的全链路数字来自 Task 11 的
`--mode loop` 矩阵（2026-12-17 20:22–20:32，每行前有验证过的安静窗口与
解锁桌面）。

## 1. 环境

（Task 1 记录，详见 `docs/spikes/2026-12-16-phase0-results.md`）

- 机器：开发机，Intel(R) Arc(TM) 130T GPU (16GB)（vendor 0x8086，核显，
  同时驱动显示器与视频引擎），3072x1920 的 60Hz 屏。
- rustc 1.100.1 (20ddd0171 2026-11-25)，cargo 1.100.1，stable-msvc；
  MSVC 14.44.35207，Windows SDK 10.0.26100.0。
- `windows` 0.101.0，wgpu 30.0.2（wgpu-hal 30.0.2），slint 1.19.1，
  windows 0.62.2（改名依赖，供 hal 路线的 D3D12 调用）。
- 所有已发布数字均为 release 构建（`cargo build --release -p media-loop`
  一次，之后直接运行 `./target/release/media-loop.exe`，运行期间无 cargo
  父进程）；AC 供电。
- 会话自 15:00 起锁屏约 4 小时 50 分：R19 由此只复测了纯计算模式
  （synthetic/convert/encode/encode-pipeline/decode）；抓屏与单环 present
  的复测由 R19b 在解锁后补做。

## 2. 一帧搬进搬出内存的代价（Task 3）

`--mode synthetic`：每帧一次 BGRA 上传 + 两次回读（NV12、BGRA），每段计时
含完整 GPU flush 等待（完成成本，不是入队成本）。下表为 R19 安静窗口的
入库值（p50 / p95，ms，n=600；before→after 全表见 phase0-results.md）：

| 分辨率 | upload_bgra_ms | readback_nv12_ms | readback_bgra_ms |
|---|---|---|---|
| 1920x1080 | 1.378 / 1.876 | 4.064 / 5.526 | 9.188 / 12.538 |
| 3072x1920 | 6.861 / 8.246 | 8.886 / 11.823 | 19.552 / 24.809 |
| 3840x2160 | 9.609 / 11.430 | 12.536 / 15.547 | 26.534 / 32.051 |

4K 一帧的 CPU 往返 ≈ 9.6 + 12.5 + 26.5 ≈ **49 ms**（p50）——一次全帧 CPU
往返就超过整帧预算的两倍，**零拷贝是硬要求**。（安静复测值比并行负载下的
首测值高约 50%，两次安静复跑数值一致；首测值只作 before 记录，不作数。）

## 3. 抓屏：WGC 和 DXGI

（Task 5 忙时会话测量 + R19b 安静解锁桌面复测；两组 JSON 都已入库）

`--mode capture`，3072x1920 桌面，release，AC。Task 5 的首测在并行负载下
（notes 带 "measured under concurrent load"），R19b 在验证过的安静解锁窗口
重跑（20:41–20:50）。**WGC 的"恒定 30Hz"被 R19b 推翻：忙时会话的假象**；
安静桌面 p50 回到 16.667ms（60Hz）。

| 指标（ms） | WGC fixed（忙） | WGC fixed（R19b 安静） | DXGI fixed（忙） | DXGI fixed（R19b 安静） |
|---|---|---|---|---|
| frame_interval p50 | 33.333 | **16.667** | 16.683 | **16.689** |
| frame_interval p95 | 33.334 | **33.334** | 18.051 | **17.992** |
| capture_latency p50 | 0.000* | 0.000* | 0.585 | **0.689** |
| capture_latency p95 | 0.000* | 0.000* | 1.018 | **1.061** |
| 帧数 n | 542 / 15s | 917 / 20s | 901 / 15s | 900 / 15s |

（WGC dwmflush 行同样：忙时 p50 33.332 → 安静 16.668。`\*` WGC 的
capture_latency 饱和为 0 是时间戳伪影：多数帧的 `SystemRelativeTime` 晚于
收到时刻——Task 11 loop 的 wgc 行 3097 帧里 3095 帧如此，不是真的零延迟。）

结论（按安静值修正）：

1. **两个 API 都能到 60Hz**：安静桌面上 WGC p50 16.667、DXGI p50 16.689。
   区别在交付的**稳定性**：DXGI 的 p95 ≈ 18ms（贴着 60Hz 节拍），WGC 的
   p95 ≈ 33.3ms（16.7/33.3 混合交付——每隔几帧丢一个合成器帧）；忙时
   会话里 WGC 退化成恒定 30Hz 而 DXGI 保持 60Hz。**推荐 DXGI 桌面复制为
   主路**的依据是这三条：p95 稳定性、时间戳可用性（下条）、静止画面行为
   （下下条）；WGC 作 API 覆盖兜底（如受保护内容场景）。
2. **DXGI 的 `LastPresentTime` 给出真实延迟**：0.6–1.4ms p50（含每帧安全
   `CopyResource` + GPU 等待），是可用的采集时间戳；WGC 的
   `SystemRelativeTime` 不能当采集时间戳用（可复算的计数：安静
   `capture-wgc.json` 的 "captured_at clamps" 注记——683 帧里 680 帧戳晚于
   收到；Task 11 loop 的 wgc 行同注记 3097 帧里 3095 帧。早前"≈86%"的
   说法来自已被 R19b 覆盖的忙时 JSON，不再可复算），采集
   延迟只能靠 DXGI 的戳。
3. **静止画面产不出帧**（DXGI）：桌面不变时 `AcquireNextFrame` 超时
   （`DXGI_ERROR_WAIT_TIMEOUT`，capture_dxgi.rs ~186），指针/元数据更新也
   被丢弃（`LastPresentTime == 0`，~200）——产品必须按需取帧并在超时时
   自行合成帧。此行为由代码路径和临时 probe（推进的 LastPresentTime、
   ~1ms 延迟）确立；钉住的测试 `dxgi_returns_none_on_static_screen` 尚未
   通过，仅仅因为用户正在用这台机器（桌面不静止）——待一个静止桌面复测。
   WGC 的静止画面行为未测。锁屏（安全桌面）下桌面复制直接
   `拒绝访问 (0x80070005)`——产品要处理会话锁屏（UAC/锁屏画面抓不到）。
4. Task 11 loop 的 wgc 对照行（第 4 节）与此一致：全链消费形态下 WGC 交付
   p50 16.667ms / p95 33.334ms 的混合节拍，并再次确认时间戳不可用。

## 4. 每一环的延迟：`--mode loop` 全链路（Task 11）

每帧六个时间戳：captured（合成器戳/合成源的 pacer 起帧时刻）→ convert
submitted（Blt 提交 + GPU 等待完成）→ encode submitted → encode ready
（码流拷出）→ decode ready（解码纹理交付）→ present submitted（present
调用返回）。逐环取相邻差（饱和到零），全部完成成本含 GPU 等待。
环节代数（`loop_run.rs:113-123`）：`convert_submit` 的区间是
captured→转换完成（含抓屏交付），`capture_latency_ms` 是"收到−合成器戳"，
已含在 `convert_submit` 里、不单独成环；每帧恒等式 **total −（转换+编码+解码+上屏）=
encode_submitted − convert_submitted**——转换完成到 `ProcessInput` 之前
（`MfEncoder::submit` 先等 `METransformNeedInput`，200µs 轮询
（`PIPELINE_POLL`，encoder.rs:1121）+ 包 IMFSample，encoder.rs:524-543、
:563）的一段，未单列为环节。按中位数计算：1080p dxgi→d3d11 行
14.122 −（1.849+8.582+1.818+1.197）≈ 0.68ms，1080p dxgi→wgpu-slint 行
13.709 −（1.673+9.085+1.783+0.634）≈ 0.53ms——两者是**中位数之差**，
不是实测的环节中位数。

链路形态（ruling）：真实抓屏行 capture-paced（每抓一帧处理一帧，动画窗口
每 2ms 重绘保证合成器一直有新内容）；合成源行按 R24 以 60fps Instant
deadline 自 pacing（除最后 ~2ms 外 sleep，其余自旋；R28：11 张预生成、
预上传的图案纹理轮转，计时环内无每帧 CPU 工作——逐帧生成+上传的替代方案
实测 ~41ms/4K 帧 ≈ 24fps，是测试源的成本而非链路的成本）。编码单帧在飞
（Intel MFT 一次只收一帧），解码在环内等出（异步 inbox 解码器的
HaveOutput 事件晚 ~2ms，不等就会把一整个帧间隔泄进 decode 环节）。

矩阵（60s/行，release，quiet window + 解锁桌面验证后直跑 exe；
1080p 6000 kbit/s、3K 15000、4K 30000，gop 30，编码戳 60fps）。
行 1（dxgi→wgpu-slint h264 1080p）的第一次运行被桌面活动污染
（encode 12.2ms、capture 3.9ms、仅 ~45fps），已弃用并重跑——入库值是重跑值，
弃用值只在 task-11-report 留档。
关于 quiet-window 注记的出处：这七行已提交报告的 `load:` 注记写的是旧默认句
（"no cargo/rustc/media-loop/iroh processes were seen in tasklist"）——该检查是
任务实现者在程序外用 tasklist 做的（每次运行前，时间戳在 task-11-report），
程序本身不校验；本次已把 `load_note()` 的默认句改为如实标注出处
（"quiet window checked by the operator via tasklist before the run (this
program does not verify it)"），已提交的 JSON 不改。已提交的
`capture-*.json` / `present-*.json` / `decode-*.json` 同样带着代码早先无条件写死的固定句
（"measured under concurrent load …"）；R19/R19b 的复测在每次运行前由实现者
核查了安静窗口（时间戳见本文 R19 节、结果文档 R19 节），固定句与实情不符。
自本次修改起，capture/present/decode 三个模式与 loop 一样改用同一句如实标注出处的
`load_note()`（`MEDIA_LOOP_LOAD_NOTE` 可按次覆盖）。

### 1080p（从 3K 抓屏缩到 1920x1080；合成行无抓屏）

| 行 | 帧/60s | 实测节奏 | capture_latency | convert_submit | encode_latency | decode_latency | present_submit | **total_ms** |
|---|---|---|---|---|---|---|---|---|
| dxgi → d3d11 h264 | 3597 | 59.9 fps | 0.688 / 13.530 | 1.849 / 14.595 | 8.582 / 10.742 | 1.818 / 2.491 | 1.197 / 1.843 | **14.122 / 25.984** |
| dxgi → wgpu-slint h264 | 3600 | 59.8 fps | 0.587 / 3.811 | 1.673 / 4.472 | 9.085 / 12.092 | 1.783 / 2.308 | 0.634 / 0.975 | **13.709 / 16.737** |
| wgc → d3d11 h264（对照行） | 3097 | 51.6 fps | 0.000* / 0.000* | 0.000* / 0.000* | 5.093 / 5.483 | 2.034 / 2.801 | 1.325 / 2.326 | 0.878* / 4.631* |

格式：p50 / p95（ms）。帧数列是 JSON 注记的 presented 数（完成整链的帧），
fps 列是 JSON 注记的 observed chain cadence（实测链路节奏）。
\* wgc 行的 captured_at 来自 `SystemRelativeTime`，
3097 帧里 3095 帧晚于收到时刻——该行的 capture_latency/convert_submit/
total_ms 是时间戳伪影（从收到之后才起算），只作节奏对照行，不作延迟记录
（见第 3 节结论 2）。该行 frame_interval p50 16.667 / p95 33.334。

### 3K（3072x1920 原始抓屏）

| 行 | 帧/60s | 实测节奏 | capture_latency | convert_submit | encode_latency | decode_latency | present_submit | **total_ms** |
|---|---|---|---|---|---|---|---|---|
| dxgi → wgpu-slint h264 | 1613 | 26.8 fps | 10.739 / 33.230 | 11.537 / 34.181 | 19.522 / 39.255 | 2.123 / 3.031 | 0.769 / 1.249 | **34.152 / 66.771** |
| dxgi → d3d11 h264 | 2843 | 47.3 fps | 10.805 / 16.455 | 11.512 / 17.319 | 10.358 / 16.398 | 1.918 / 2.617 | 1.089 / 1.687 | **24.444 / 35.737** |

3K 60fps 不可持续：单环安静值（encode 16.8 + convert 0.5 + decode 2.2 +
present ~1 ≈ 20.5ms 处理）已超 16.7ms 帧预算，串行 depth-1 回路必然掉帧
（frame_interval p95 35.9/77.6ms 的双峰即掉帧信号）。wgpu-slint 行更差：
Slint 渲染线程在同一 iGPU 上持续占用，把 encode 从 ~10ms 抬到 ~19.5ms。

### 4K 60（3840x2160，合成源）

| 行 | 帧/60s | 实测节奏 | encode_latency | decode_latency | present_submit | **total_ms** |
|---|---|---|---|---|---|---|
| syn → wgpu-slint h264 | 2932 | 48.7 fps | 9.963 / 13.478 | 2.092 / 2.672 | 7.517 / 12.193 | **19.995 / 26.691** |
| syn → d3d11 h264 | 3601 | 59.9 fps | 8.700 / 9.882 | 2.206 / 2.999 | 1.058 / 1.448 | **12.146 / 13.475** |

（合成行按 R28/R25 不报 capture_latency/convert_submit：无抓屏、无转换，
帧源在计时环开始前已在显存。）

### HEVC 全链路

`--mode loop --source synthetic --present d3d11 --codec hevc --width 3840
--height 2160`：**未验证**。`MfDecoder::new(.., Codec::Hevc, ..)` 构造即败：
`no Hevc decoder MFT found for the render GPU (adapter hardware list and
inbox/Store decoder list are both empty)`——本机没有装 HEVC Video
Extension（与 Task 8 单环结论一致）。HEVC 编码本身可用（encode 环
4K ≈ 20.3ms p50，R19 安静值），解码环不可用使全链路无法成立。

### 环节读数

- **capture**：安静回路里 DXGI capture_latency p50 0.59–0.69ms，与 Task 5
  一致；3K 行升到 ~10.8ms——不是采集变慢，而是串行回路处理上一帧时下一帧
  在复制队列里排队（capture-paced 回路的固有排队，包含在 convert_submit/
  total 里，正是产品要消除的形态）。
- **convert**：回路里 1080p ≈ 1.7–1.8ms（含抓屏交付），单环 0.594ms；
  一致的量级。
- **encode**：1080p ≈ 8.6–9.1ms（单环安静 7.7 + 桌面合成/上屏共享 iGPU 的
  争用 ~1ms）；4K 合成行 ≈ 8.7ms（60fps 满速保持，与 Task 7b 单飞结论
  一致）；3K 抓屏行 10.4–19.5ms。
- **decode**：所有行 p50 ≈ 1.8–2.2ms，与单环安静值（1080p 1.707 /
  3K 2.243）一致——异步 inbox 解码器必须环内等待，否则纹理晚一个帧间隔
  才浮出（本实现的 `MfDecoder::wait_output` 补丁，见 task-11-report）。
- **present**：1080p d3d11 1.20ms（blt 进后台缓冲 + flush + Present1），
  wgpu-slint 0.63ms（blt + flush + wgpu poll + UI 线程投递）；4K 差距拉大：
  d3d11 1.06ms vs wgpu-slint 7.52ms（4K RGBA 共享纹理导入 + Slint 重绘
  争用）。两路都 zero_copy=true（HalDx12Shared / 后台缓冲 blt）。
- **zero_copy**：七行 JSON 全部 `zero_copy=true`——全链（抓屏 GPU→GPU 拷贝、
  VideoProcessor 转换、硬编、硬解、上屏）无任何整帧 CPU 回读或上传；唯一
  的 CPU 拷贝是编码器出来的码流和解码器进去的压缩字节（设计 7.5 明确允许）。
  若某环回退到 CPU 路径，notes 会标 `zero_copy=false` 并指名环节（wgpu 路
  的 CPU 回退实现仍在，本次七行都没有触发）。

## 5. 两条上屏路径

### 5.1 路线调查记录（Task 9 Step 1，保留）

解码器输出是 D3D11 纹理，界面渲染在 wgpu（D3D12）上，每帧要跨一次 API
边界。调查过的路线：

#### 路线 1 — `wgpu-hal` D3D12 `texture_from_raw`（采用：走得通，零拷贝）

机制（对照 slint 1.19.1 / wgpu 30.0.2 / wgpu-hal 30.0.2 源码核实）：

1. Slint 的 `unstable-wgpu-30` 特性把整个 wgpu 重导出为
   `slint::wgpu_30::wgpu`，wgpu 再重导出 `wgpu::hal`，hal 版本不可能漂移。
2. wgpu 设备/队列必须自建才能钉死后端：`slint::BackendSelector::
   require_wgpu_30(WGPUConfiguration::Manual { instance, adapter, device,
   queue })` 接受完全自建的 wgpu 栈。`Instance` 用 `Backends::DX12` 创建，
   枚举适配器取 DXGI LUID 等于 `pick_render_gpu` 的那个
   （`Adapter::as_hal::<Dx12>()` → `hal::dx12::Adapter::as_raw()` →
   `GetDesc1()`）。
3. wgpu 的 D3D12 设备从 `wgpu::Queue::as_hal::<Dx12>()` →
   `hal::dx12::Queue::as_raw()` → `ID3D12CommandQueue::GetDevice()` 拿到
   （`hal::dx12::Device::raw_device()` 也可）。
4. 转换后的 RGBA 帧写进 `D3D11_RESOURCE_MISC_SHARED |
   D3D11_RESOURCE_MISC_SHARED_NTHANDLE` 的 D3D11 纹理；NT 句柄
   （`IDXGIResource1::CreateSharedHandle`）在 wgpu 的 D3D12 设备上打开
   （`OpenSharedHandle`），得到的 `ID3D12Resource` 用
   `hal::dx12::Device::texture_from_raw` + `create_texture_from_hal`
   包成 wgpu 纹理，Slint 用 `slint::Image::try_from(wgpu::Texture)` 显示
   （只收 `Rgba8Unorm`/`Rgba8UnormSrgb`，需要 `TEXTURE_BINDING |
   RENDER_ATTACHMENT`——所以转换输出是 RGBA 不是 BGRA）。
5. wgpu-hal 30 对 `windows` 0.62 构建，本 crate 用 `windows` 0.101：
   D3D12 调用走改名的 `windows-d3d12` 依赖，两侧只交换裸 NT 句柄值，
   无 COM 对象跨界。

实测：零拷贝成立（`zero_copy = true`，截图核实像素正确）。

#### 路线 2 — `wgpu-native-texture-interop` crate（堵死）

锁定 wgpu ^29.0.1；Slint 链接 wgpu 30.0.2，跨大版本的句柄类型不互通。
**对本栈不可用**（版本必须与渲染器的 wgpu 精确一致）。

#### 路线 3 — D3D11On12（未试验；路线 1 已走通）

可行性备注：`D3D11On12CreateDevice` 可包 wgpu 的 D3D12 设备，
`CreateWrappedResource` 可把 wgpu 纹理暴露给 D3D11 视频处理器，
`ID3D11On12Device1` 的 fence 能给出比 CPU 侧屏障更干净的跨 API 同步；
代价是 extra device 层 + 每帧 fence 接线。

#### 兜底 — CPU 回读 + `Queue::write_texture`（已实现，未启用）

路线 1 失败时自动激活（`ImportRoute::CpuReadbackUpload`，
`zero_copy = false`），路线 1 的具体报错记录在 notes。本次所有行都是
HalDx12Shared，未触发。

#### 另一条独立路线 — 自写 D3D11 flip-model 呈现器（Task 10，采用为备选）

不经 wgpu：NV12→BGRA `VideoProcessorBlt` 直接进 flip-model 后台缓冲，
`IDXGISwapChain1::Present1(0, 0)`，单 D3D11 设备端到端，无 UI 线程、无
跨 API 同步、天然零拷贝。

### 5.2 驱动事实（保留）

1. `Present1(0, 0, null)` 在本栈（Intel Arc 130T iGPU + Windows 11 + DWM
   合成窗口）**驱动内访问违例**；`Present(0, 0)` 可以；传零值
   `DXGI_PRESENT_PARAMETERS`（DirtyRectsCount=0 → 全帧脏）让 `Present1`
   正常。
2. 本驱动上**每个进程第一次 `VideoProcessorBlt` 输出黑色**（视频引擎冷启动
   ，任何状态设置都不改）——`ColorConverter::new` 构造时烧一次 64x64 的
   暖场 blt。
3. **`MFTEnumEx` 的 `MFT_ENUM_FLAG_ENUM_ADAPTERS` 在本 OS build 上不给
   activation 挂适配器属性**，无法用于验证编码器适配器；用 `MFTEnum2` +
   8 字节 `MFT_ENUM_ADAPTER_LUID` blob 才能按适配器过滤（编解码都要）。
4. **异步 MFT（Intel 编码器）要先 `SetOutputType` 再 `SetInputType`**；
   反过来会被 `MF_E_TRANSFORM_TYPE_NOT_SET` 拒绝。inbox 解码器则相反，
   不设输入类型枚举不出输出类型——协商要按 MFT 形态回退。
5. 异步 inbox 解码器（Microsoft H264 Video Decoder MF）`ProcessInput` 后
   ~2ms 才发 `METransformHaveOutput`： paced 循环里单次 `decode` 调用拿不到
   本帧纹理，必须在环内等待输出（Task 11 给 `MfDecoder` 加了与编码器对称的
   `wait_output`，不改任何既有路径），否则解码环节整体偏大一个帧间隔。

### 5.3 实测对比

单环 present（`--mode present`，1920x1080，600 帧；R19b 安静解锁桌面复测
值，见 JSON）与 loop 行内的 present 环（第 4 节）：

| 指标 | wgpu-slint（路线 1） | d3d11 flip（Task 10） |
|---|---|---|
| 导入途径 | wgpu-hal D3D12 `texture_from_raw`（共享 NT 句柄，零拷贝） | NV12→BGRA blt 进 flip-model 后台缓冲，`Present1(0,0)`（零拷贝） |
| 单环 present_import p50 | 0.837 ms | 0.804 ms |
| 单环 present_call p50 | 0.844 ms | 9.177 ms |
| 单环 present_submit p50 | 0.001 ms（通道投递） | 8.418 ms（Present1 阻塞） |
| 单环 present_interval p50 | 7.088 ms（不受显示节律约束） | 16.599 ms（≈60Hz，受显示节律约束） |
| loop 行 present_submit p50（1080p） | 0.634 ms | 1.197 ms |
| loop 行 present_submit p50（4K 合成） | 7.517 ms | 1.058 ms |
| 1080p 全链 total_ms p50（dxgi 抓屏行） | 13.709 | 14.122 |
| 4K 全链 total_ms p50（合成源行） | 19.995（48.7 fps） | 12.146（59.9 fps） |

（Task 9/10 首测的 0.619/0.705 import、0.908 call、5.3ms interval 是并行
负载会话的值，已按 R19b 安静值替换并在 R19/R19b 的 before→after 表留档。）

**显示节律（R19b 修正，重要）**：合成桌面上 **D3D11 flip 路线是
vsync-paced 的**——安静解锁桌面里 `Present1(0, 0)` 会等待（submit p50
8.4ms、interval p50 16.6ms ≈ 60Hz）；Task 10 首测的"Present1 永不阻塞、
循环自跑 ~5ms"属于锁屏/忙时会话（合成器不在全速消费，提交不排队）。
**wgpu+Slint 路线仍然不受显示节律约束**（interval p50 7.1ms，帧投递是
通道异步的）。对产品的含义：D3D11 直连路在正常桌面上天然按 60Hz 走；
Slint 路需要显式节拍（SyncInterval 1 / frame-latency waitable object）。
但两条路都不应依赖"偶然的提交背压"——锁屏/忙时 D3D11 路也会失去节拍，
产品的显示节拍要自己做。

代码量（`wc -l`）：

| 路径 | 专有文件 | 行数 | 共享 |
|---|---|---|---|
| wgpu-slint | `present_wgpu.rs` + `ui/spike.slint` | 666 + 38 = 704 | `present.rs` 376、`color.rs` 454 |
| d3d11 flip | `present_d3d11.rs` + `win32_window.rs` | 217 + 213 = 430 | 同上 |

### 5.4 路径推荐（回写 5.3）

**首选路线 1**（共享 NT 句柄 → wgpu/Slint）：零拷贝成立、1080p 全链
13.7ms p50 达标、界面与视频同一渲染栈（工具栏浮层自然）。**备选 Task 10
D3D11 直接呈现器**：代码少 274 行、无 UI 线程与跨 API 同步、4K 下 present
环显著便宜（1.06 vs 7.52ms）——4K 或性能受限平台上值得作为快速上屏通道，
Slint 层另画。两者导入途径、延迟、代码量均已记录（本节 + JSON）。

## 6. 对照设计文档通过标准的逐条判定

（0.2 原型 A 的通过标准；p50 取本任务 JSON 的 `total_ms`，附 p95）

| 标准 | 结果 |
|---|---|
| 1080p60 抓到到呈现提交的中位数 ≤ 15ms，中途没有 CPU 拷贝画面 | **达标**。dxgi→d3d11：14.122ms p50（p95 25.984），3597 帧 ≈ 59.9 fps；dxgi→wgpu-slint：13.709ms p50（p95 16.737），3600 帧 ≈ 59.8 fps。zero_copy=true（两行，无整帧 CPU 拷贝；唯一 CPU 拷贝是码流，7.5 允许）。注意 p95 25.98 的尾部来自 capture-paced 排队（上一帧处理时下一帧排队），产品用重叠管线消除。 |
| 4K60（合成画面源）≤ 25ms | **达标**。syn→d3d11：12.146ms p50（p95 13.475），3601/3601 帧 @59.9 fps，零拷贝；syn→wgpu-slint：19.995ms p50（p95 26.691）也 ≤25，但回路只有 48.7 fps（Slint 4K present 7.5ms + 渲染争用），该行帧数 2932 < 3000 的节奏线。HEVC 4K 全链：**未验证**（解码器缺失，错误原文在第 4 节）。 |
| 两条路径的延迟和代码量有记录 | **有**。两条上屏路径的单环数字（第 5.3 节表 + `present-*.json`）、loop 行内 present 环、HalDx12Shared / flip-model 导入途径、代码行数（704 vs 430 行专有代码）全部记录在案。 |

count ≥ 3000 的节奏线：行 1（3600）、行 2（3597）、行 6（3601）、行 7
（3097）达标；行 3（1613，3K 链处理超帧预算）、行 4（2843，同因较轻）、
行 5（2932，Slint 4K present 拖慢）未达——都以实测节奏如实记录，原因是
串行 depth-1 回路的处理时间超过 16.7ms，不是测量缺陷。各行帧数是 JSON
注记的 presented 数、节奏是 JSON 注记的 observed chain cadence。
