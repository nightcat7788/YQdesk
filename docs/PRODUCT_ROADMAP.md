# YQdesk 产品化开发总纲与演进路线图

> 历史路线图。下一版任务与发布条件见[0.5.0 RC1 计划](YQDESK_0.5_RC1_PLAN.zh-CN.md)。[0.5 总体计划](YQDESK_0.5_PLAN.zh-CN.md)和[项目评审](review-0.5/README.md)保留各阶段背景。

本文档定义 YQdesk 从核心原型迈向**全平台成熟产品**的分阶段研发路线、交互设计准则与硬性验收门禁。整体产品体验对标**网易 UU 远程**（云游戏级跟手度 + 极简无广告 UI + 高频操控一级直达），底层保留 YQdesk **100% 自托管可控、零会员限速门槛、全程端到端加密**的核心优势。

---

## 一、 当前产品基线（已完成并归档）

| 模块 | 状态 | 已落地核心能力 |
| :--- | :---: | :--- |
| **核心协议与弱网传输（`yq-core`）** | ✅ 已完成 | Wire Protocol v2、`iroh` QUIC P2P 直连/中继自愈、17B 鼠标裸 Datagram、RS-FEC 纠删码、自适应码率 v2、Opus 音频、4 流 SHA-256 断点续传文件引擎、Argon2id + Ed25519 TOFU 认证。 |
| **自托管目录与中继（`yq-server`）** | ✅ 已上线 | 单二进制 SQLite 目录服务 + 内嵌 `iroh-relay`，已完成 Debian 13 x86_64 公网 `systemd` 非 root 加固部署与健康探针验证。 |
| **五端共用架构底座（`yq-ffi` + `app_flutter`）** | ✅ 已完成 | 零第三方桥接依赖的 C-ABI 动态库、Windows D3D11 `BGRA8` `MISC_SHARED` 三缓冲零拷贝外部纹理、浅色/深色高对比主题、桌面侧栏/移动底栏响应式骨架。 |
| **阶段 1：桌面会话体验与生产力追平** | ✅ 已完成 | 自由拖拽磁吸贴边悬浮球（3 秒静置半透明）、扁平一级控制中心、流畅/高清/原画三档实时热切换、Win32 原生窗口拖拽直传 + 侧滑双栏文件管理器、`WDA_EXCLUDEFROMCAPTURE` 防采集穿透安全隐私屏（联动静音 + `Ctrl+Alt+P` 秒退）。 |
| **阶段 2A/2B：触控双模式与悬浮修饰键套件** | ✅ 已完成 | 虚拟触控板指针模式（加速度光标/单双指点击/双指滚轮/双击拖拽）与直点捏合缩放模式一键切换、底部锁定态修饰键与 `F1–F12` 悬浮栏、Windows ↔ macOS `Ctrl ↔ Cmd` 无卡键热切换。 |
| **阶段 3A/3B：免桌面加密终端与 WOL 唤醒** | ✅ 已完成 | 免桌面独立全屏终端（零抓屏开销，支持一键升级开启桌面视频）+ 会话侧滑终端抽屉、UTF-8 编码无孤儿进程回收、安全页独立终端开关、本机广播与活跃会话跨网段代发 WOL 远程唤醒。 |
| **阶段 3C：Windows `SYSTEM` 无人值守服务化** | ✅ 已完成 | `crates/yq-service` Session 0 守护进程、`Default ↔ Winlogon` 安全桌面抓屏/注入动态切换 + `SendSAS` 锁屏唤醒、机器级 DPAPI 无损继承 9 位设备 ID、SDDL 最小权限分层存储、GUI 被控自动避让与 5s 心跳失活回退、「设置 › 安全」一键 UAC 安装/同步/启停/卸载。 |
| **UU 高保真 UI 复刻与电竞/开发特色套件** | ✅ 已完成 | UU 电光蓝视觉体系、响应式设备墙（网格/列表切换与筛选）、多阶段动画连接遮罩、XInput 手柄透传与虚拟手柄图层、云键位映射（FPS/MOBA/办公）与快捷键宏录制回放、TCP-over-QUIC 加密端口映射抽屉。 |
| **阶段 4A：YUV 4:4:4 真彩与 120/144Hz 高刷** | ✅ 已完成 | 可逆整数 YCoCg-R + `64×64` 脏块 RLE 无损 4:4:4 真彩编解码管线（`1080p` 单像素红蓝文字 `max_abs_err=0`）+ `FlutterDxgiPresenter` `BGRA8` 直通快径 + `60/120/144Hz` `FramePacer` 实时切换。 |
| **账号体系与多设备绑定（跨端闭环）** | ✅ 已完成 | 自托管 `/api/v1/account/*` 注册/登录/绑定/解绑/云端元数据同步（`accounts`、`account_sessions` SHA-256 90 天会话与 `devices` 幂等迁移 + 多租户隔离）、同账号 Ed25519 互信与单机密码覆盖、云端 WOL/别名同步、`YQdeskService` 账号会话与 `account_peers.json` 无损继承。 |

---

## 二、 后续产品开发阶段规划（Stages 2 – 4）

```mermaid
flowchart LR
  P1["阶段 1（已完成）\n磁吸 HUD · 三档画质\n拖拽传文件 · 隐私屏"] --> P2["阶段 2：移动与触控套件\n虚拟触控板双模式 · 修饰键栏\nAndroid/iOS 硬解纹理"]
  P2 --> P3["阶段 3：极客工具与无人值守\n免桌面远程终端 · WOL 唤醒\nWin 系统服务穿透 UAC/锁屏"]
  P3 --> P4["阶段 4：旗舰视效与跨 OS 被控\nYUV 4:4:4 真彩 · IDD 虚拟屏\nmacOS/Linux 原生采集库"]
```

### 阶段 2：移动端 & 触控平板操控套件与五端硬解闭环

解决手机/平板与二合一触控本远控 PC 时“手指点不准细小按钮、缺系统组合键、软解码发热掉帧”三大核心痛点：

1. **2A — 触控“指针模式 vs 直点模式”双擎交互层（`app_flutter` 跨端通用）**
   - **指针模式（虚拟触控板，窄屏默认）**：画布化身高精度笔记本触控板驱动远程虚拟光标（支持加速度曲线）：
     - 单指滑动：移动远程光标；单指轻点：左键点击；双指轻点（或长按）：右键点击；
     - 双指上下/左右滑动：平滑滚轮；单指双击后按住拖动：框选或拖拽窗口。
   - **触屏模式（直觉点按）**：双指捏合无级缩放（`1.0x – 4.0x`）与平移视口，单指点哪即触发对应远端绝对坐标左键点击，长按触发右键。
   - **模式切换**：在一级控制中心与窄屏右下角悬浮快捷钮一键秒切，并持久化记忆上次偏好。

2. **2B — 底部悬浮修饰键条与跨系统键位映射（`app_flutter` + `yq-ffi`）**
   - **可折叠虚拟按键条**：窄屏/触控模式下在底部渲染高对比悬浮键条，覆盖：
     - 锁定态修饰键（单击锁定高亮、发完下一键自动弹起，双击常驻锁定）：`Ctrl`、`Alt`、`Shift`、`Win/Cmd`；
     - 高频功能键：`Esc`、`Tab`、`Del`、方向键（`↑↓←→`）、`F1–F12` 滑动副栏、软键盘显隐开关。
   - **跨 OS 智能键位映射**：提供「Windows ↔ macOS 修饰键互换（`Ctrl ↔ Command`）」会话开关，消除跨系统复制粘贴肌肉记忆冲突。
   - **手柄透传预留**：抽象标准 Gamepad 轴/按键输入帧，为远程游戏串流铺路。

3. **2C — Android 与 iOS 原生零拷贝硬件解码纹理桥**
   - **Android 端**：Rust 交叉编译 `aarch64-linux-android` (`libyq_ffi.so`) + Kotlin `MediaCodec` 硬件解码器直接绑定 Flutter `TextureRegistry.SurfaceTextureEntry`（零 CPU 像素拷贝上屏）。
   - **iOS 端**：Rust 静态库 (`aarch64-apple-ios`) + Swift `VideoToolbox` (`VTDecompressionSession`) 输出 `CVPixelBuffer` 直通 `FlutterTexture`（需 macOS/Xcode 构建机）。

**阶段 2 验收门禁**：`360×800` 手机竖屏与横屏全场景零布局溢出；虚拟触控板左/右键、滚轮、拖拽与锁定修饰键单测 100% 覆盖；真机 1080p60 硬解渲染稳定无内存泄漏。

---

### 阶段 3：开发者轻量工具与全天候无人值守服务化

面向程序员异地排障、AI 工作台操控与 7×24 小时无人值守办公主机：

1. **3A — 免桌面加密远程终端（Remote Terminal over QUIC）**
   - **产品体验**：在「我的设备」在线卡片与远控一级控制中心均提供「远程终端」入口；无需拉起视频抓屏管线，仅用几 KB/s 带宽即可在内置高对比终端视图中交互执行远端 PowerShell / CMD / Bash 命令（支持复制粘贴、`Ctrl+C` 中断、窗口行列 `resize` 同步与多标签会话）。
   - **安全红线**：严格校验 `permission::CONTROL`（只读观摩会话一律拒绝）与特性位 `FEATURE_TERMINAL`；被控端可在「设置 › 安全」一键开关终端授权，所有进程退出或会话断开时强制回收子 Shell 句柄树，防止孤儿进程。

2. **3B — 局域网与同网段节点远程开机（Wake-on-LAN）**
   - **产品体验**：局域网发现与历史连接自动记录可信设备的物理网卡 MAC 地址（亦支持手动编辑绑定）；当目标设备离线时，「我的设备」卡片提供「远程唤醒」按钮：
     - 主被控同处一局域网：本机直接广播 UDP Magic Packet（端口 `9` / `7`）；
     - 异地公网远控：若目录中存在同局域网在线的另一台可信 YQdesk 节点，支持委托该节点代发局域网唤醒包，并轮询目录上线状态自动提示「已开机，点击连接」。

3. **3C — Windows `SYSTEM` 服务模式（穿透 UAC 提权弹窗与 Winlogon 锁屏登录）**
   - **痛点根治**：普通用户态进程在 Windows 弹出 UAC 管理员确认框或系统重启/锁屏进入 `Winlogon` 安全桌面（Secure Desktop）时，抓屏会黑屏且 `SendInput` 被系统 UIPI 拦截。
   - **架构方案**：新增可选安装的轻量 Windows 服务进程（`SYSTEM` 权限，Session 0），动态监测当前活跃控制台会话（`WTSGetActiveConsoleSessionId`）与输入桌面（`OpenInputDesktop` 切换 `Default` ↔ `Winlogon`），在当前活跃会话桌面拉起受控 Worker 完成无死角抓屏与输入注入，实现重启后远程输入 Windows 登录密码与远程点击 UAC「是」。

**阶段 3 验收门禁**：只读权限与未授权请求 100% 拦截；终端断开后零残留子进程；UAC 弹窗与锁屏界面下画面与键鼠点击正常响应。

---

### 阶段 4：旗舰视效、虚拟显示器与跨桌面 OS 原生被控

1. **4A — YUV 4:4:4 真彩文字编码模式**
   - 在现有 `NV12` (4:2:0) 高效管线旁扩展无色度下采样（4:4:4 / RGB 直通支持硬件）的「真彩设计档」，彻底消除深色 IDE 代码、精细表格及 CAD 红蓝边缘的色度模糊。
2. **4B — Windows IDD 虚拟显示器与无线副屏**
   - 集成微软 Indirect Display Driver (IDD) 虚拟显示能力：无物理显示器的无头主机（Headless Mini-PC/服务器）连入即自动挂载虚拟屏，支持主控端自定义 `1080p / 2K / 4K` 与 `60Hz / 120Hz / 144Hz` 分辨率刷新率，并支持将平板电脑作为主机的扩展无线副屏。
3. **4C — macOS 与 Linux 原生平台适配库（主被控全功能闭环）**
   - `crates/yq-platform-macos`：`ScreenCaptureKit` 抓屏 + `VideoToolbox` 硬编硬解 + `CVMetalTextureCache` Flutter 零拷贝纹理 + `CGEvent` 键鼠注入（含辅助功能/录屏权限引导）。
   - `crates/yq-platform-linux`：`PipeWire` (`xdg-desktop-portal`) 抓屏 + `VAAPI` / `NVENC` 硬编硬解 + `libei` / `uinput` 注入。

---

## 三、 产品工程纪律与质量门禁（全阶段强制执行）

1. **架构分层与代码体量红线**：
   - `yq-core` 保持 100% 纯跨平台 Rust，严禁引入任何 OS 窗口、UI 框架或 GPU 句柄依赖；
   - `crates/` 下任意单个 `.rs` 源文件实际物理行数 **严禁超过 `2,000` 行**（新增独立职责必须拆分为聚焦子模块，如 `file_host.rs`、`privacy_curtain.rs`）。
2. **协议向前/向后兼容铁律**：
   - `ControlMessage`、`InputKind`、`RejectReason` 等线上 `bincode` 枚举**只允许在尾部追加新变体，严禁重排、删除或修改既有变体字段**；
   - `crates/yq-core/tests/snapshots/*.bin` 既有二进制协议快照必须 100% 原样通过；新能力一律通过 `Features` 位掩码协商降级。
3. **零热路径内存抖动与显式资源回收**：
   - 视频帧渲染循环与高频指针输入热路径严禁每帧冗余堆分配或 JSON 序列化；
   - 所有 GPU 共享纹理、COM 接口（`IFileOpenDialog` / MFT）、系统全局状态（Win32 `ClipCursor`、`RegisterHotKey`、防窥遮罩窗口、被控扬声器静音、防休眠句柄）必须在失焦、断线与 `Drop` 时 100% 对称释放，杜绝死锁与资源泄漏。
4. **交付验证标准**：
   - 每次迭代合入前必须通过：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、受影响 Rust 单测/集成测试、`flutter analyze` 零警告、`flutter test` 全绿，以及跨层独立对抗审查得分 **`≥ 90/100`**。
