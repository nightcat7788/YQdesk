# YQdesk (v0.2.0)

**YQdesk** 是一款基于 **Rust 核心 + `iroh` (QUIC) P2P 直连/自建中继 + GPU 零拷贝硬件编解码 + Flutter 钛金暖碳 Bento 五端界面 + AI Agent CLI** 的高性能、可私有化部署远程桌面与远程运维套件。

设计目标聚焦四件事：**连得上**（P2P 打洞优先、局域网 Ed25519 签名信标发现、OpenGNB 虚拟专网直连与自托管中继无缝兜底）、**传得快**（全链路 GPU 显存零拷贝四槽纹理池、17 字节裸鼠标 Datagram、多流 SHA-256 断点续传与 COM `IDataObject` 流式剪贴板）、**操控顺**（Titanium Graphite & Signal Amber 钛金暖碳 Bento UI、悬浮胶囊侧导岛、全局 `Ctrl+K` 速连命令面板、非对称 Bento 驾驶舱、磁吸悬浮球控制中心、流畅/高清/原画三档热切、YUV 4:4:4 无损文字模式、144Hz 高刷、MttVDD 虚拟屏与防采集穿透隐私屏）、**可编排**（原生 `yq-cli` 与 Windows `IUIAutomation` 后台无打扰 GUI 自动化，一键接入 Claude Code / Codex / Antigravity）。

---

## 系统架构与仓库结构

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                     主控终端 / 浏览器门户 / AI Agent CLI                      │
│  app_flutter/ (五端钛金暖碳 Bento UI) · yq-cli (AI 自动化/运维 CLI) · WebCodecs SPA │
│  crates/yq-app-desktop/ (Windows Slint 原生轻量客户端，并存维护)               │
└───────────────────┬─────────────────────────────────────┬────────────────────┘
                    │ dart:ffi (C-ABI) + DXGI 四槽纹理桥   │ Rust 直接调用
┌───────────────────▼────────────────────┐  ┌─────────────▼────────────────────┐
│ crates/yq-ffi/                         │  │ crates/yq-platform-windows/      │
│ 跨平台 C-ABI 运行时/高频键鼠/文件/GNB桥 │◄─┤ DXGI/WGC 抓屏 · MF 硬编硬解 ·     │
└───────────────────┬────────────────────┘  │ D3D11 零拷贝 · WASAPI · MttVDD ·  │
                    │                       │ COM IDataObject · UIA · 隐私屏    │
┌───────────────────▼───────────────────────┴──────────────────────────────────┐
│ crates/yq-core/ (纯跨平台 Rust 核心，零平台/UI/GPU 依赖)                       │
│ Wire Protocol v2 · iroh QUIC · RS-FEC · 自适应码率 · 多流 FileEngine/YQDIR01  │
│ YUV444 脏块编解码 · Opus 音频 · 端口转发 · 签名信标 · 五维诊断 · OpenGNB 协调  │
└───────────────────▲──────────────────────────────────────────────────────────┘
                    │ 目录注册 / 账号多租户 / 限时分享 / GNB 坐标 / 加密 QUIC 中继
┌───────────────────▼──────────────────────────────────────────────────────────┐
│ crates/yq-server/ (单二进制自托管目录 API + WebCodecs 门户 + 内嵌 iroh-relay)  │
└──────────────────────────────────────────────────────────────────────────────┘
```

| 目录 / Crate | 版本 | 角色与职责 |
| :--- | :--- | :--- |
| `crates/yq-core` | `0.2.0` | 纯跨平台核心：Wire Protocol v2、QUIC 会话与只读权限白名单、RS-FEC、YUV 4:4:4、Opus 音频、1 TiB 秒级开传分段续传与 25 万文件免临时盘目录树同步（兼容 `YQDIR01`）、TCP 端口转发、签名 UDP 信标、五维网络诊断、OpenGNB 配置协调与 AI Skill 生成器。 |
| `crates/yq-platform-windows` | `0.2.0` | Windows 硬件与系统层：DXGI/WGC 抓屏、Media Foundation（H.264/HEVC/AV1）硬编硬解、D3D11 四槽共享纹理桥、WASAPI 音频与引用计数静音自愈、MttVDD 虚拟显示器自动安装与崩溃恢复、COM `IDataObject` 零拷贝流式剪贴板、`IUIAutomation` 控件树与后台操作、`WDA_EXCLUDEFROMCAPTURE` 安全隐私屏。 |
| `crates/yq-ffi` | `0.2.0` | 五端共用 C-ABI 动态/静态库（`yq_ffi`）：托管主控/被控运行时、零 JSON 高频键鼠、文件与富剪贴板同步、AI Agent 宿主、OpenGNB 托管与确定性关停。 |
| `crates/yq-service` | `0.2.0` | Windows `SYSTEM` 无人值守系统服务（`yq-service.exe`）：Session 0 守护、`Default ↔ Winlogon` 安全桌面跟随（穿透 UAC 与锁屏）、`%ProgramFiles%\YQdesk` 受保护二进制托管、NTFS Owner/SDDL 加固、Job Object 子进程防孤儿回收与心跳失活无感回退。 |
| `crates/yq-cli` | `0.2.0` | 跨平台 CLI 与 AI Agent 远程操控客户端（`yq-cli`）：免画面视频暂停直连，支持设备发现、五维网络诊断、远程命令/交互终端、递归文件/文件夹传输、窗口枚举/定向截屏、Windows UIA 控件树探测与 `--bg` 后台无打扰操作。 |
| `crates/yq-server` | `0.2.0` | Linux / Windows 单二进制自托管服务端（SQLite WAL）：账号与设备多租户隔离、9 位设备短 ID、OpenGNB 账号/房间虚拟专网协调、内置 WebCodecs 浏览器门户、15 分钟限时可撤回分享与内嵌 `iroh-relay` 中继。 |
| `app_flutter` | `0.2.0+2` | 五端自适应 Flutter 客户端（Windows / Linux / macOS / Android / iOS）：Titanium Graphite & Signal Amber 深色旗舰与 Warm Sandstone 浅色双主题、悬浮胶囊侧导岛、`Ctrl+K` 速连命令面板、非对称 Bento 驾驶舱、磁吸悬浮球控制中心、FPS 相对游戏鼠标锁定、三抽屉互斥工作台与原生 Win32 拖拽/选文件桥。 |
| `crates/yq-app-desktop` | `0.2.0` | Windows Slint 原生轻量客户端（支持双击启动 GUI 及命令行子模式）。 |
| `crates/yq-bench` | `0.2.0` | 端到端延迟、首帧、弱网损伤链路（丢包/限速/抖动）、FEC 与拥塞控制基准测试工具。 |

---

## v0.2.0 核心能力总览

- **开箱直连与私有化部署兼得**：默认内置目录与中继服务器 `https://desktop.homedns.net` 及默认 OpenGNB Index `107.172.127.175/9001`，下载即连零配置；同时可在「设置 › 网络」一键切换至私有自托管 `yq-server`。
- **多路径连接、账号多租户与零信任安全**：
  - 支持 9 位设备短 ID + 临时验证码 / 固定密码（Argon2id 挑战应答）、一次性票据（`YQ1.*`）、同账号 Ed25519 公钥免密互信（支持单机强制密码覆盖）与局域网 Ed25519 签名 UDP 信标发现。
  - 全程 QUIC TLS 1.3 端到端加密 + Ed25519 公钥 TOFU 指纹告警；只读会话（`permission::VIEW`）在传输核心 `read_task` 执行显式控制消息白名单；服务端认证支持 `X-YQ-Account` 与 `Authorization: Bearer`。
- **OpenGNB 虚拟专网（账号专网 & 房间专网）**：
  - 支持同账号多设备自动分配零冲突 `10.199.0.<slot>`（`1001..=1250`）虚拟内网 IP 与隔离密钥（严格校验设备归属、解绑即时吊销并轮换账号 `passcode`、250 槽满自动淘汰最旧租约）。
  - 支持免登录临时房间专网（`POST /api/v1/gnb/room`，仅传 SHA-256 `room_proof`、24 小时过期回收与每源建房限流），配合三层单播信标探测实现跨 NAT 点对点内网直连。
- **超低延迟音视频、YUV 4:4:4、144Hz 与 MttVDD 虚拟屏**：
  - 全链路 D3D11/DXGI 共享显存零拷贝四槽纹理池（`FlutterSurfacePool`）、单帧独立 QUIC 流（迟到即弃不积压）、RS-FEC 抗丢包、**流畅 / 高清 / 原画**热切、**YUV 4:4:4（YCoCg-R 脏块无损文字模式）**与 **60 / 120 / 144Hz** 刷新率切换。
  - 内置 **MttVDD（Virtual Display Driver）自动检测与 SHA-256 校验安全安装**，支持无屏主机自动挂载虚拟屏、**匹配主控分辨率（`MatchClient`）**与**扩展副屏（`ExtendSecond`）**，并在落盘恢复点保护下 100% 崩溃自愈。
- **COM `IDataObject` 智能双模剪贴板与 1 TiB / 25 万文件免临时盘断点续传**：
  - Windows 主控/被控之间直接 `Ctrl+C` / `Ctrl+V` 复制粘贴文本、PNG 截图以及文件/文件夹：常规批量走 STA COM `IDataObject` + `IStream` 零预占按需流式拉取（自带私有回声隔离标记与重解析点拦截）；当复制内容超过 `2 GiB` 或目录超出 `2,048` 项单包上限时，智能展示「断点续传拉取」一键转入 `FileEngine` 续传并自动挂载本地 `CF_HDROP`。
  - 支持资源管理器拖入画面一键发送、侧滑双目录文件管理器与 `yq-cli cp`：**单文件上限 1 TiB**（`>= 64 MiB` 采用 O(1) 采样指纹秒级开传 + `16 MiB` 分段 SHA-256 流式校验 + `.part.yq` 断点续传）、**超大文件夹免临时盘目录树同步**（最高 250,000 条目、原位跳过已完好子文件、小文件合并流）、**双向暂停 / 继续 / 失败重试**以及网络闪断重连自动续传（100% 向后兼容旧版 `YQDIR01` 对端）。
- **钛金暖碳 Bento UI、游戏鼠标与移动触控双擎**：
  - 全新 **Titanium Graphite (`#111214`/`#17181B`/`#1B1C20`) & Signal Amber (`#EA580C`/`#F97316`)** 深色旗舰视觉体系（搭配 Warm Sandstone 浅色主题），采用桌面悬浮胶囊侧导岛（Floating Capsule Rail）、顶部仪器状态栏 + 全局 `Ctrl+K` 速连命令面板、非对称 `11:9` Bento 远程协助驾驶舱、设备墙网格/列表视图、磁吸贴边悬浮球控制中心、FPS 相对鼠标（`WM_INPUT` 原始位移 + 安全弹窗/最小化自动解锁）及 XInput 手柄透传、云键位预设与宏录制。
  - 移动端/平板内置虚拟触控板与 `1x–4x` 双指捏合直点双模式、锁态修饰键条与 `Windows ↔ macOS (Ctrl ↔ Cmd)` 键位互换。
- **AI Agent GUI 操控与 `yq-cli`**：
  - 通过 `yq-cli` 自动化驱动远程 Windows 设备（自动暂停视频流，极低带宽开销）：支持 `devices`、`doctor`、`exec`、`shell`、`cp`、`windows`、`shot` 以及 `ui tree / invoke / set-value / click / type / key / scroll --bg`（基于 `IUIAutomation` 后台操作，不抢占被控端鼠标光标与前台焦点）。
  - 支持在客户端「设置 › 常规」或 `yq-cli skill install` 一键为 **Claude Code**、**Codex**、**Antigravity** 写入 `yqdesk-remote/SKILL.md`。
- **WebCodecs 浏览器门户与 15 分钟限时分享**：
  - `yq-server` 内置零安装 WebCodecs (`VideoDecoder`) 单页工作台（`GET /`），采用 Titanium Graphite & Signal Amber 悬浮顶栏与精密 Bento 卡片设计，支持免登录 9 位 ID + 验证码直连远程桌面或轻量终端，含客户端解码队列背压自愈与服务端零拷贝关键帧缓存。
  - 支持生成 15 分钟限时只读分享链接（`GET /s/{share_token}`）：临时验证码纯内存零落盘、硬锁 `permission::VIEW`、`POST /action` 恒返 `403`、多访客复用同一共享只读会话并发观看、主持人一键撤回秒级掐断所有活跃流。
- **五维网络诊断、隐私屏与 `SYSTEM` 无人值守服务**：
  - 内置五维网络诊断（`doctor`）：一键检测本地网卡、DNS 解析、目录服务 API、中继 TLS 通道与 UDP/QUIC 直连/打洞状态。
  - 防窥隐私屏严格校验 `WDA_EXCLUDEFROMCAPTURE` + 自动引用计数静音 + 本地 `Ctrl+Alt+P` 秒退；Windows `SYSTEM` 无人值守服务支持穿透 UAC 与锁屏登录，受保护安装至 `%ProgramFiles%\YQdesk`。

---

## 快速构建与验证

### 1. 环境依赖（Windows 开发机）
- **Rust**：`rustup` 稳定版工具链（`edition = "2024"`，目标 `x86_64-pc-windows-msvc`）
- **C++ 工具链**：Visual Studio 2022 Build Tools（含 MSVC v143、Windows 11 SDK 与 CMake）
- **Flutter SDK**：Flutter Stable（支持 Windows Desktop 构建）

### 2. 编译五端 Flutter 客户端与 Rust 组件（v0.2.0）
```powershell
# 1) 编译跨平台 Rust FFI 核心、Windows 无人值守服务与 AI Agent CLI
cargo build --release -p yq-ffi -p yq-service -p yq-cli

# 2) Flutter 静态检查与 Widget/Model 测试
Set-Location app_flutter
flutter pub get
flutter analyze
flutter test

# 3) 构建 Windows Release 客户端并部署配套二进制
flutter build windows --release
Copy-Item ..\target\release\yq_ffi.dll, ..\target\release\yq-service.exe, ..\target\release\yq-cli.exe build\windows\x64\runner\Release\ -Force
.\build\windows\x64\runner\Release\yqdesk_flutter.exe
```

### 3. 使用 `yq-cli`（AI Agent 与命令行运维）
```powershell
# 发现同账号与局域网设备
yq-cli devices --lan --json

# 运行五维网络诊断
yq-cli doctor --json

# 后台枚举窗口、截屏与 Windows UIA 控件操作
yq-cli windows <target> --json
yq-cli shot <target> screen.png
yq-cli ui tree <target> --hwnd <HWND> --depth 5 --json
yq-cli ui invoke <target> --hwnd <HWND> --name "确定" --bg --json

# 一键安装 Claude Code / Codex / Antigravity Skill
yq-cli skill install
```

### 4. 编译与部署自托管服务端（`yq-server`）
```bash
# 编译目录 + WebCodecs 门户 + OpenGNB 协调 + 内嵌中继单二进制
cargo build --release -p yq-server

# 示例启动（Linux/Windows，详见 crates/yq-server/deploy/README.md）
./target/release/yq-server \
  --http-bind 0.0.0.0:8710 \
  --db-path /var/lib/yqdesk/yq.sqlite \
  --relay-http-bind 0.0.0.0:8711 \
  --public-host your.domain.example
```

### 5. 运行全量质量门禁
```powershell
# Windows 全工作区门禁（fmt + 8 Crate clippy 零警告 + 全量测试 + Release 弱网基准 + 100 万轮 Fuzz）
powershell -ExecutionPolicy Bypass -File tools\check.ps1
```
```bash
# Linux / macOS 跨平台门禁（yq-core + yq-server + yq-cli）
bash tools/check.sh
```

### 6. 本地数据与配置目录
- 默认数据目录：Windows `%LOCALAPPDATA%\YQdesk`（支持 `YQDESK_DATA_DIR` 覆盖，便于同机双开隔离测试）；服务态受保护目录 `%ProgramData%\YQdesk`。
- 默认文件接收目录：`%USERPROFILE%\Downloads\YQdesk`（支持 `YQDESK_DOWNLOAD_DIR` 覆盖）。

---

## 文档索引

- **[产品化开发路线图](docs/PRODUCT_ROADMAP.md)**：四阶段演进规划与验收标准。
- **[开发者架构与协议手册](docs/DEVELOPER_GUIDE.md)**：Wire Protocol v2、`yq-ffi` C-ABI 契约、GPU 零拷贝管线与跨层红线。
- **[Flutter 五端客户端开发说明](app_flutter/README.md)**：前端目录结构、原生 MethodChannel 契约与响应式断点规范。
- **[自托管服务器部署指南](crates/yq-server/deploy/README.md)**：`yq-server` 参数、`systemd` 守护单元、Docker 与 TLS 反代说明。
- **[原始总体设计基线（2026-12-16）](docs/superpowers/specs/2026-12-16-yqdesk-design.md)**：项目立项指标（M1–M10）与传输/渲染选型推演。
