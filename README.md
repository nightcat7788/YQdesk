# <picture><source media="(prefers-color-scheme: dark)" srcset="docs/brand/YQdesk-on-dark.svg"><img alt="YQdesk" src="docs/brand/YQdesk.svg" width="240"></picture>

YQdesk 自研代码采用 [Apache License 2.0](LICENSE)。OpenGNB、Wintun 和其他第三方组件保留各自的许可。GNB 引擎源码单独管理，公开仓库包含 YQdesk 的组网和调用代码。参见[源码隔离与发布检查](docs/GNB_DISTRIBUTION.zh-CN.md)。

> **0.5.0+27 内部测试**　[稳定性修复与验证记录](docs/review-0.5/ga-27.zh-CN.md) · [新版设备首页与桌面预览](docs/review-0.5/ga-26.zh-CN.md) · [Windows 快速入门](docs/QUICK_START.zh-CN.md) · [+25 验证记录](docs/review-0.5/ga-25.zh-CN.md) · [Windows 组网修复](docs/review-0.5/ga-24.zh-CN.md) · [0.5.0 RC1 计划](docs/YQDESK_0.5_RC1_PLAN.zh-CN.md) · [0.5 总体计划](docs/YQDESK_0.5_PLAN.zh-CN.md) · [项目审查与 OpenRemote 对照](docs/review-0.5/README.md)
>
> **0.6 开发中**　[+29 弱网恢复、操作延迟与高清文字](docs/review-0.6/desktop-29.zh-CN.md) · [+28 内测说明与实测结果](docs/review-0.6/desktop-28.zh-CN.md) · [Mac 主控与串流恢复](docs/superpowers/specs/2026-12-30-yqdesk-0.6-myvnc.md) · [PiuLink 源码对照与验收用例](docs/superpowers/specs/2026-12-30-yqdesk-0.6-piulink.md) · [固定画质修复与 Mac 主控验证](docs/review-0.6/controller-mac.zh-CN.md)
>
> **0.6.0+30**　桌面侧栏「我的设备」随设备上下线更新，只列出可以发起远程桌面的设备。列表可滚动。「全部设备」保留离线设备，方便唤醒和管理。
>
> **0.6.0+31**　修复 Windows 和 Mac 主控的中文输入法重连、全角标点和选词回车问题。终端在组词时保留方向键和回车给输入法。
>
> **0.6.0+32**　Windows 和 Mac 主控的普通窗口新增会话顶栏。点显示器可切屏、匹配窗口、选择远端虚拟屏分辨率或恢复原屏。点连接时长可查看近 60 秒延迟、帧率与解码码率。控制中心和断开按钮常驻顶栏。 [使用说明与验证记录](docs/review-0.6/desktop-32.zh-CN.md)
>
> **0.6.0+33**　远控窗口右上角的「控制中心」改为分级菜单。悬停或点击分类展开左侧选项，按 Esc 逐级收起。Ctrl+Alt+→ 切换下一屏，Windows 上 Ctrl+Alt+F 切换全屏。
>
> 当前开发版的[连接方式](docs/network-dual-mode-routing.md)仅允许局域网直连与 GNB 跨网。连接成功后提示实际线路，均不可用时说明原因并停止。[第四阶段验证](docs/review-0.5/phase4.zh-CN.md)记录本地回归、Windows 安装包和待实测项。[双机验收](docs/review-0.5/gnb-pair.zh-CN.md)与[管理员验收](docs/review-0.5/phase4-lab.zh-CN.md)分别收集跨网和系统重启证据。下方发布版本与试点包按各自版本说明使用。

**YQdesk** 是一款基于 **Rust 核心 + `iroh` (QUIC) 局域网直连与 GNB 跨网 + GPU 零拷贝硬件编解码 + Flutter 跨平台界面 + AI Agent CLI** 的高性能、可私有化部署远程桌面与远程运维套件。

[![Release v0.3.0](https://img.shields.io/github/v/release/nightcat7788/YQdesk)](https://github.com/nightcat7788/YQdesk/releases/tag/v0.3.0)

设计目标聚焦四件事：**连得上**（物理局域网优先、Ed25519 签名信标、OpenGNB 虚拟专网和连接后线路确认）、**传得快**（HEVC/AV1/H.264 动态硬编硬解协商、全链路 GPU 显存零拷贝四槽纹理池、静止文字多轮锐化、17 字节裸鼠标 Datagram、1 TiB 秒级开传分段续传与 COM `IDataObject` 流式剪贴板）、**操控顺**（石板灰与雾白双主题、低饱和蓝灰主色、无边框沉浸窗口、100%–300% 精准映射缩放镜、拖入三落点、手机 Snug 竖屏工作区、4:4:4 无损文字、144Hz 高刷、MttVDD 虚拟屏与防窥隐私屏）、**可编排**（原生 `yq-cli` 与 Windows `IUIAutomation` 后台无打扰 GUI 自动化，一键接入 Claude Code / Codex / Antigravity）。

---

## 下载与在线入口

- **Windows 当前工作版**：[首次使用与团队部署](docs/QUICK_START.zh-CN.md)。新配置默认仅主动连接，首次启动可选内置目录、团队目录或不使用目录。既有安装升级后请复核访问权限。下方历史发布包不包含本次工作版更改。

- **GitHub Releases (`v0.3.0`)**：[下载 Windows 安装包 / 便携版 / Android ARM64 APK / Linux 服务端](https://github.com/nightcat7788/YQdesk/releases/tag/v0.3.0)
  - `YQdesk-Setup-0.3.0-x64.exe`：Windows x64 Inno Setup 安装包（支持安装/平滑升级无人值守 `YQdeskService`）
  - `YQdesk-windows-x64.zip`：Windows x64 绿色便携包
  - `YQdesk-android-arm64.apk`：Android `arm64-v8a` 原生硬件解码控制端 APK（`MediaCodec` + `SurfaceTexture` + `AudioTrack`）
  - `yq-server-linux-x86_64.tar.gz`：Linux x86_64 自托管服务端与 `yq-cli`
- **0.5 网页目录**　登录后可查看设备，扫码可复制设备号。请使用 YQdesk 客户端通过局域网直连或 GNB 跨网连接。公网目录不再提供浏览器远控或观看链接。自托管用户需同时更新服务端。
- **更新日志**：详见 [CHANGELOG.md](CHANGELOG.md)

---

## 系统架构与仓库结构

```text
┌────────────────────────────────────────────────────────────────────────────────┐
│                      主控终端 / 浏览器门户 / AI Agent CLI                       │
│  app_flutter/ (Windows/macOS/Linux/Android/iOS) · yq-cli · WebCodecs/WebAudio  │
└───────────────────┬─────────────────────────────────────┬──────────────────────┘
                    │ dart:ffi (C-ABI) + DXGI / MediaCodec│ Rust 直接调用
┌───────────────────▼────────────────────┐  ┌─────────────▼──────────────────────┐
│ crates/yq-ffi/                         │  │ crates/yq-platform-windows/        │
│ 跨平台 C-ABI · Android Media 桥 · 诊断包│◄─┤ DXGI/WGC · MF H.264/HEVC/AV1 ·     │
└───────────────────┬────────────────────┘  │ D3D11 零拷贝 · WASAPI · MttVDD ·    │
                    │                       │ COM IDataObject · UIA · 原地缩窗    │
┌───────────────────▼───────────────────────┴────────────────────────────────────┐
│ crates/yq-core/ (纯跨平台 Rust 核心，零平台/UI/GPU 依赖)                        │
│ Wire Protocol v2 · iroh QUIC · TUN 物理网卡绑定 · 静止锐化 · RS-FEC · YUV444   │
│ Opus 音频 · 1 TiB/25 万文件 FileEngine · 端口转发 · 网络诊断 2.0 · OpenGNB      │
└───────────────────▲────────────────────────────────────────────────────────────┘
                    │ 目录注册 / 账号与设备列表 / GNB 协调
┌───────────────────▼────────────────────────────────────────────────────────────┐
│ crates/yq-server/ (单二进制自托管目录 API + 网页设备列表)  │
└────────────────────────────────────────────────────────────────────────────────┘
```

| 目录 / Crate | 版本 | 角色与职责 |
| :--- | :--- | :--- |
| `crates/yq-core` | `0.3.0` | 纯跨平台核心：Wire Protocol v2、动态编解码协商、QUIC 会话与只读白名单、物理网卡 TUN 穿透、静止文字多轮锐化、RS-FEC、YUV 4:4:4、Opus 音频、1 TiB/25 万文件续传、端口转发、网络诊断 2.0 与 OpenGNB 协调。 |
| `crates/yq-platform-windows` | `0.3.0` | Windows 硬件与系统层：DXGI/WGC 抓屏、Media Foundation（H.264/HEVC/AV1）硬编硬解、D3D11 四槽共享纹理桥、WASAPI 音频与静音自愈、MttVDD 虚拟屏、COM `IDataObject` 流式剪贴板、`Ctrl+V` 提交屏障、`Winlogon CapsLock` 隔离、崩溃可恢复原地缩窗、`IUIAutomation` 与防窥隐私屏。 |
| `crates/yq-ffi` | `0.5.0` | 五端共用 C-ABI 动态/静态库（`yq_ffi`）：托管主控/被控运行时、局域网与 GNB 选路、Android 视频/音频环形队列桥、一键脱敏诊断包导出、高频零 JSON 键鼠、AI Agent 与 OpenGNB 宿主。 |
| `crates/yq-service` | `0.5.0` | Windows `SYSTEM` 无人值守系统服务（`yq-service.exe`）：Session 0 守护、`Default ↔ Winlogon` 安全桌面跟随（穿透 UAC 与锁屏）、NTFS Owner/SDDL 加固与心跳失活无感回退。 |
| `crates/yq-cli` | `0.5.0` | 跨平台 CLI 与 AI Agent 远程操控客户端（`yq-cli`）：免画面视频暂停直连，支持设备发现、网络诊断、远程终端、递归文件传输、截屏与 Windows UIA `--bg` 后台操作。 |
| `crates/yq-server` | `0.3.0` | Linux / Windows 自托管目录、账号、设备列表与 GNB 协调服务。回环监听可用于本机预览，0.5 客户端禁用公网和中继回退。 |
| `app_flutter` | `0.6.0+33` | 五端自适应 Flutter 客户端（Windows / macOS / Linux / Android / iOS），支持设备概览、授权后桌面预览、深浅主题、无边框窗口、100%–300% 缩放、拖放、手机竖屏布局、二维码快连与 Android `MediaCodec`/`AudioTrack` 引擎。 |
| `crates/yq-app-desktop` | `0.3.0` | 归档旧版 Slint 桌面原型（已移出 `default-members`，按需通过 `-p yq-app-desktop` 编译，详见 [README](crates/yq-app-desktop/README.md)）。 |
| `crates/yq-bench` | `0.3.0` | 端到端延迟、首帧、弱网损伤链路、FEC 与拥塞控制基准测试工具。 |

---

## 快速构建与验证

客户端统一使用三段版本号。每次大功能更新将末位加一，例如 `0.8.1` → `0.8.2` → `0.8.3`。应用、安装器和发布包使用相同版本，不加构建后缀。Android 的内部升级编号由 Gradle 从版本号计算。

### 1. 编译 Windows 客户端与配套 Rust 组件
```powershell
# 1) 编译 Rust FFI、无人值守服务与 CLI
cargo fetch --locked --target x86_64-pc-windows-msvc
cargo build --locked --release -p yq-ffi -p yq-service -p yq-cli

# 2) Flutter 分析与全量单元测试
Set-Location app_flutter
flutter pub get
flutter analyze
flutter test

# 3) 构建 Windows Release 客户端并部署配套二进制
flutter build windows --release
$previousRoot = $env:YQDESK_PROGRAM_DATA
try {
  $env:YQDESK_PROGRAM_DATA = Join-Path $env:TEMP ("yqdesk-startup-" + [guid]::NewGuid())
  flutter test --no-pub test/windows_startup_smoke.dart
} finally {
  $env:YQDESK_PROGRAM_DATA = $previousRoot
}
Copy-Item ..\target\release\yq_ffi.dll, ..\target\release\yq-service.exe, ..\target\release\yq-cli.exe build\windows\x64\runner\Release\ -Force
.\build\windows\x64\runner\Release\yqdesk_flutter.exe
```

### 2. 生成 Windows 便携包、安装程序与校验清单

部署前参阅[团队试点验收清单](docs/WINDOWS_PILOT.md)。标准开发包包含操作指南、第三方组件清单、Visual C++ x64 运行库和 GNB 组件。干净构建环境请先按[组件说明](docs/review-0.5/phase2.zh-CN.md)准备受控物料。脚本默认从 Visual Studio 的 Redist 目录提取运行库，可用 `-CrtDir` 指定对应的 x64 CRT 目录。

```powershell
# 在仓库根目录运行，需先完成上面的 Rust 与 Flutter 构建，并安装 PowerShell 7 和 Inno Setup 6。
# 每次选用新的输出目录，避免覆盖旧版本。
pwsh -NoProfile -File packaging/windows/prepare-gnb.ps1 -VerifyOnly
pwsh -NoProfile -File packaging/windows/package.ps1 -OutputDir dist/windows-preview
pwsh -NoProfile -File packaging/windows/test-package.ps1 -OutputDir dist/windows-preview
```

### 3. 编译与部署自托管服务端（`yq-server`）
```bash
# Linux 需提前安装 cmake 与 pkg-config（用于内嵌 libopus 音频解码）
CMAKE_POLICY_VERSION_MINIMUM=3.5 cargo build --release -p yq-server -p yq-cli

# 0.5 目录示例使用默认 GNB 索引。关闭中继时，当前 CLI 会忽略 --public-host。
# 既有自建索引部署请保留原设置，并在升级后核对实际下发的索引地址。
./target/release/yq-server \
  --db /var/lib/yq/yq.sqlite \
  --http 0.0.0.0:8710 \
  --relay off \
  --trust-proxy
```

### 4. 使用 `yq-cli`（AI Agent 与运维）
```powershell
yq-cli devices --lan --json
yq-cli doctor --json
yq-cli windows <target> --json
yq-cli shot <target> screen.png
yq-cli ui tree <target> --hwnd <HWND> --depth 5 --json
yq-cli skill install
```

### 5. 运行全量质量门禁
```powershell
# Windows 全工作区门禁（fmt + 8 Crate clippy 零警告 + 全量测试 + Release 弱网基准 + 100 万轮 Fuzz）
powershell -ExecutionPolicy Bypass -File tools\check.ps1
```
```bash
# Linux / macOS 跨平台门禁
bash tools/check.sh
```

---

## 本地数据目录与文档索引

- **默认数据目录**：Windows `%LOCALAPPDATA%\YQdesk`（支持 `YQDESK_DATA_DIR` 覆盖）；服务态 `%ProgramData%\YQdesk`。
- **默认文件接收与诊断包导出目录**：`%USERPROFILE%\Downloads\YQdesk`（支持 `YQDESK_DOWNLOAD_DIR` 覆盖）。
- **[更新日志](CHANGELOG.md)** · **[产品化开发路线图](docs/PRODUCT_ROADMAP.md)** · **[开发者架构手册](docs/DEVELOPER_GUIDE.md)** · **[Flutter 客户端说明](app_flutter/README.md)** · **[自托管部署指南](crates/yq-server/deploy/README.md)**
