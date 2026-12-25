# YQdesk

**YQdesk** 是一款基于 **Rust 核心 + `iroh` (QUIC) P2P 直连/自建中继 + 零拷贝硬件编解码 + Flutter 五端共用界面** 的高性能、可私有化部署远程桌面套件。

设计目标聚焦三件事：**连得上**（P2P 打洞优先、自托管中继兜底、换网会话自愈）、**传得快**（全链路 GPU 显存零拷贝、17 字节裸鼠标 Datagram、多流 SHA-256 断点续传）、**操控顺**（借鉴云游戏级串流交互：磁吸贴边悬浮球、扁平一级控制中心、流畅/高清/原画三档实时切换、防采集穿透隐私屏）。

---

## 系统架构与仓库结构

```text
┌────────────────────────────────────────────────────────────────────────────┐
│                        五端主控 / 桌面被控前端层                             │
│  app_flutter/ (Windows · Linux · macOS · Android · iOS 自适应双色主题 UI)    │
│  crates/yq-app-desktop/ (Windows Slint 原生轻量端，并存维护)                 │
└───────────────────┬────────────────────────────────────┬───────────────────┘
                    │ dart:ffi (C-ABI) + 原生 GPU 纹理桥   │ Rust 直接调用
┌───────────────────▼───────────────────┐  ┌─────────────▼───────────────────┐
│ crates/yq-ffi/                        │  │ crates/yq-platform-windows/     │
│ 跨平台 C-ABI 状态/命令/高频键鼠/文件桥  │◄─┤ DXGI/WGC 抓屏 · MF 硬编硬解 ·   │
└───────────────────┬───────────────────┘  │ D3D11 零拷贝纹理 · SendInput ·   │
                    │                      │ WASAPI 音频 · 防采集安全隐私屏   │
┌───────────────────▼──────────────────────┴─────────────────────────────────┐
│ crates/yq-core/ (纯跨平台 Rust 核心，零平台/UI/GPU 依赖)                     │
│ Wire Protocol v2 · iroh QUIC 传输与重连守护 · RS-FEC 纠删码 · 自适应码率 v2  │
│ 多流断点续传 FileEngine · Opus 音频管线 · Argon2id + Ed25519 TOFU 安全认证   │
└───────────────────▲────────────────────────────────────────────────────────┘
                    │ 目录注册 / 在线心跳 / 短 ID 寻址 / 端到端加密 QUIC 中继
┌───────────────────▼────────────────────────────────────────────────────────┐
│ crates/yq-server/ (单二进制自托管目录 API + 内嵌 iroh-relay，SQLite 存储)    │
└────────────────────────────────────────────────────────────────────────────┘
```

| 目录 / Crate | 角色与职责 |
| :--- | :--- |
| `crates/yq-core` | 纯跨平台核心：二进制协议、票据、QUIC 会话、发送/接收流水线、FEC 纠错、自适应码率、多流文件传输、目录客户端与认证状态机。 |
| `crates/yq-platform-windows` | Windows 硬件适配层：DXGI/WGC 桌面采集、Media Foundation（H.264/HEVC/AV1）硬编硬解、D3D11/DXGI 共享句柄呈现器、WASAPI 环回采集/播放/静音、`SendInput` 注入、被控提示条与 `WDA_EXCLUDEFROMCAPTURE` 安全隐私屏。 |
| `crates/yq-ffi` | 五端共用 C-ABI 动态/静态库（`yq_ffi`）：封装主控与被控后台运行时、高频零 JSON 键鼠通道、D3D11 三缓冲纹理交换及双向文件传输宿主。 |
| `app_flutter` | 五端自适应 Flutter 客户端（Windows / Linux / macOS / Android / iOS）：浅色/深色高对比主题、磁吸悬浮球 + 扁平一级控制中心、三档画质切换、侧滑文件管理器、Win32 原生拖拽上传与选文件桥。 |
| `crates/yq-app-desktop` | Windows Slint 桌面客户端（支持零参数双击启动被控 GUI 及命令行子模式）。 |
| `crates/yq-service` | Windows `SYSTEM` 无人值守系统服务与控制台会话守护代理（`yq-service.exe`）：Session 0 监控控制台会话切换、动态跟随 `Default ↔ Winlogon` 穿透 UAC 提权弹窗与 Windows 锁屏登录、机器级 DPAPI 无损继承 9 位设备 ID。 |
| `crates/yq-server` | Linux / Windows 单二进制自托管服务端：目录注册、9 位设备短 ID、在线状态与内嵌 `iroh-relay` 中继服务（支持 `systemd` 与 Docker 部署）。 |
| `crates/yq-bench` | 端到端延迟、首帧、弱网损伤链路（丢包/限速/抖动）、FEC 与拥塞控制基准测试工具。 |

---

## 核心已交付能力（v0.2 基线）

- **连接与安全**：9 位设备短 ID + 临时验证码 / 固定密码（Argon2id 挑战应答） / 一次性票据直连 / 局域网 mDNS 自动发现；支持**账号体系与多设备绑定**（`X-YQ-Account` 90 天会话令牌、同账号设备列表多租户隔离、同账号 Ed25519 公钥免密互信及单机强制密码覆盖、云端别名与 WOL MAC 同步）；全程 QUIC TLS 1.3 端到端加密 + Ed25519 公钥指纹变更（TOFU Pin）强拦截告警。
- **超低延迟音视频、4:4:4 真彩与 144Hz 高刷**：GPU 显存直采直编 → 单帧独立 QUIC 单向流（迟到即弃不积压） → D3D11 硬解与 DXGI `MISC_SHARED` 三缓冲零拷贝上屏；内置 Reed-Solomon `GF(2^8)` 纠删码、**流畅 / 高清 / 原画** 三档热切、**YUV 4:4:4（YCoCg-R 脏块无损文字模式）** 与 **60 / 120 / 144Hz** 帧率上限切换。
- **UU 风格高保真 UI 与电竞/极客工具链**：设备墙（网格/列表视图与筛选）、多阶段动画连接过渡遮罩、磁吸贴边悬浮球与扁平一级控制中心；内置 **XInput 手柄透传与虚拟手柄图层**、**云键位预设（FPS / MOBA / 办公）与快捷键宏录制回放**，以及 **TCP-over-QUIC 免公网端口映射抽屉**。
- **双向高速文件传输**：支持从资源管理器直接将文件拖入远控画面一键发送，以及侧滑双目录文件管理器（本机/远端浏览、远端新建文件夹、4 流低优先级并发传输、SHA-256 完整性校验与断点续传）。
- **安全防窥隐私屏**：一键将物理被控屏幕置为全屏防窥黑屏并自动静音扬声器；严格校验 `WDA_EXCLUDEFROMCAPTURE`（主控端画面不受遮挡，`SendInput` 100% 穿透），支持被控端本地按 `Ctrl+Alt+P` 秒退与断线/退出 100% 自动恢复。
- **移动与触控双擎套件**：内置**指针模式（虚拟触控板 + 远程虚拟光标）**与**触屏模式（`1x–4x` 双指捏合缩放 + 直点映射）**一键切换，搭配底部可折叠锁定态修饰键条（`Ctrl/Alt/Shift/Win`、`Esc/Tab/方向键/F1-F12`）与 **Windows ↔ macOS (`Ctrl ↔ Cmd`)** 智能键位互换。
- **免桌面加密远程终端与 WOL 远程开机**：支持从设备卡片免拉起视频流直连加密 PowerShell / Bash 终端（可一键无缝升级至远程桌面画面）或会话内呼出终端抽屉（受「设置 › 安全 › 允许远程终端」与完全控制权限双重保护，断线自动清理子进程树）；支持局域网 UDP 魔术包与活跃远控节点跨网段代发 WOL 远程唤醒。
- **Windows `SYSTEM` 无人值守服务（穿透 UAC 与锁屏）**：支持在「设置 › 安全」一键 UAC 提权安装/同步/启停/卸载 `YQdeskService`（未安装时保持免安装便携运行）；服务态自动跟随 `Default ↔ Winlogon` 安全桌面、穿透 UIPI 操控 UAC 弹窗与重启后锁屏界面，并在服务运行时自动挂起 GUI 本地被控监听避免 ID 冲突（心跳失活 `>5s` 自动无感回退便携待机）。

---

## 快速构建与验证

### 1. 环境依赖（Windows 开发机）
- **Rust**：`rustup` 稳定版工具链（`edition = "2024"`，目标 `x86_64-pc-windows-msvc`）
- **C++ 工具链**：Visual Studio 2022 Build Tools（含 MSVC v143、Windows 11 SDK 与 CMake）
- **Flutter SDK**：Flutter `3.50.4` Stable（本机路径 `C:\tools\flutter\bin\flutter.bat`）

### 2. 编译与运行五端 Flutter 客户端（推荐主线）
```powershell
# 1) 编译跨平台 Rust FFI 核心动态库与 Windows 无人值守服务组件
cargo build --release -p yq-ffi -p yq-service

# 2) 代码静态检查与组件/模型测试
Set-Location app_flutter
& "C:\tools\flutter\bin\flutter.bat" analyze
& "C:\tools\flutter\bin\flutter.bat" test

# 3) 构建 Windows Release 客户端并将 yq_ffi.dll 与 yq-service.exe 放入同目录运行
& "C:\tools\flutter\bin\flutter.bat" build windows --release
Copy-Item ..\target\release\yq_ffi.dll, ..\target\release\yq-service.exe build\windows\x64\runner\Release\ -Force
.\build\windows\x64\runner\Release\yqdesk_flutter.exe
```

### 3. 编译自托管服务端与基准工具
```powershell
# 编译目录与中继服务端（Linux 部署详见 crates/yq-server/deploy/README.md）
cargo build --release -p yq-server

# 运行全工作区 9 步质量门禁（fmt + clippy 零警告 + 全量单测 + Release 弱网基准 + 100 万轮协议 Fuzz）
powershell -ExecutionPolicy Bypass -File tools\check.ps1
```

### 4. 本地数据与配置目录
- 默认路径：Windows `%LOCALAPPDATA%\YQdesk`（可通过环境变量 `YQDESK_DATA_DIR` 覆盖，方便同机双开隔离测试）。
- 默认文件接收路径：`%USERPROFILE%\Downloads\YQdesk`（可通过环境变量 `YQDESK_DOWNLOAD_DIR` 覆盖）。

---

## 开发文档索引

- **[产品化开发路线图（对标 UU 远程四阶段总纲）](docs/PRODUCT_ROADMAP.md)**：阶段 1–4 功能规划、里程碑状态与产品验收标准。
- **[开发者架构与协议手册](docs/DEVELOPER_GUIDE.md)**：Wire Protocol v2、`yq-ffi` C-ABI 契约、GPU 零拷贝管线与跨层红线。
- **[Flutter 五端客户端开发说明](app_flutter/README.md)**：前端目录结构、原生 MethodChannel 契约与响应式断点规范。
- **[自托管服务器部署指南](crates/yq-server/deploy/README.md)**：`yq-server` 参数、`systemd` 守护单元、Docker 与 TLS 反代说明。
- **[原始总体设计基线（2026-12-16）](docs/superpowers/specs/2026-12-16-yqdesk-design.md)**：项目立项指标（M1–M10）与传输/渲染选型推演。
