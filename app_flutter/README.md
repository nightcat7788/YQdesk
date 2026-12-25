# YQdesk Flutter Multi-Platform Client (`app_flutter`)

`app_flutter/` 是 YQdesk 五端共用（Windows / Linux / macOS / Android / iOS）的自适应远程桌面前端，通过 `dart:ffi` 直连纯 Rust 跨平台桥接库 `crates/yq-ffi`，并在各平台原生 Runner 层接入零拷贝硬件解码纹理。

---

## 目录结构

```text
app_flutter/
├── lib/
│   ├── main.dart                         # 应用入口与窗口生命周期挂载
│   └── src/
│       ├── bridge/yq_ffi_bridge.dart     # dart:ffi 动态库绑定、状态轮询、refreshLan 探测、富剪贴板同步指令与无 DLL Mock 模式
│       ├── input/scancode_map.dart       # Flutter PhysicalKeyboardKey -> PC AT Set-1 硬件扫描码映射
│       ├── models/yq_state.dart          # 不可变状态模型（设备、局域网设备、安全、会话遥测、光标形态、画质、隐私屏、文件传输、富剪贴板同步）
│       ├── theme/yq_theme.dart           # 高对比浅色/深色双主题 Token、中文字体回退栈与等宽样式助手
│       ├── screens/
│       │   ├── home_shell.dart           # 响应式主框架（桌面侧边栏/移动端底栏 + 一键三态主题切换）
│       │   ├── assist_screen.dart        # 远程协助页（宽屏双主卡等高对齐、智能粘贴拆分、四态局域网发现与最近连接网格）
│       │   ├── devices_screen.dart       # 我的设备页（全量在线/离线设备墙、局域网筛选合并、双高频按钮 +「⋯」更多菜单）
│       │   ├── settings_screen.dart      # 二级设置页（本机信息 / 常规 / 安全未保存提示 / 网络注册反馈 / 关于）
│       │   └── stream_screen.dart        # 远控串流画布（零拷贝 Texture、原生中文 IME、键鼠捕获、远端锁鼠提示、拖拽挂载剪贴板与顶部四态同步胶囊）
│       └── widgets/
│           ├── stream_hud.dart           # UU 风格磁吸悬浮球 + 5 胶囊筛选与四大语义分区（音画/常用/外设/运维）控制中心
│           ├── touch_trackpad_layer.dart # 0ms 14 态本地硬件光标映射、黑边防误触钳制、虚拟触控板指针 + 双指捏合缩放直点双擎交互层
│           ├── virtual_keybar.dart       # 底部可折叠锁定态修饰键条（Ctrl/Alt/Shift/Win/F1-F12/Mac映射/中文键盘）
│           ├── terminal_panel.dart       # 双形态复用加密终端（免桌面全屏模式 + 会话内深色毛玻璃侧滑抽屉）
│           ├── file_transfer_drawer.dart # 响应式侧滑双向文件管理器（本机/远端四态目录浏览 + 传输队列）
│           ├── dialogs.dart              # 账号登录注册、被控授权、公钥告警、备注/密码与局域网验证码直连、WOL 唤醒弹窗
│           └── status_banner.dart        # 高对比状态横条、分段胶囊、桌面微光悬停容器 YqHoverCard 与卡片底座
├── windows/runner/
│   ├── flutter_window.{h,cpp}            # 顶层全屏切换、WM_INPUT 零跳原始相对鼠标与 ShowCursor 配对、WM_DROPFILES 拖放、OnDestroy 优雅关停 FFI
│   └── yq_video_texture.{h,cpp}          # 4 槽 D3D11 DXGI 共享句柄外部纹理桥接、C++ 直调 yq_ffi_input_mouse_rel/yq_ffi_shutdown、后台 STA IFileOpenDialog
└── test/
    ├── widget_test.dart                  # 响应式布局、主题、智能粘贴、磁吸 HUD、窄屏零溢出、文件四态与游标解锁测试
    ├── lan_discovery_test.dart           # 局域网四态发现、Mock 合并、验证码/同账号直连及 360x800 窄屏测试
    ├── rich_clipboard_sync_test.dart     # 三合一富剪贴板同步模型、顶部四态胶囊交互、拖拽挂载剪贴板及 360x800 窄屏测试
    └── phase1_cursor_input_test.dart     # 0ms 14 态硬件光标映射、黑边防误触与拖出释放防卡键、WM_INPUT 去重/回退及退出解锁测试
```

---

## 双栈局域网自动发现与验证码直连

无需配置目录服务器或登录账号，同局域网设备即可自动互发现并建立纯内网低延迟直连：

- **双栈探测与安全防伪造**：Rust `yq-core` 并行结合 mDNS（`_yqdesk._udp.local.` TXT 携带 `id`/`name`/`plat`/`sid`）与 Ed25519 签名 UDP `48710` 广播探测/单播响应（128-bit 随机 `nonce` 防重放，以报文源 IP 锁定真实可达物理网卡）；受控侧仅在 `lan_discovery && allow_remote && !service_delegated` 时响应，主控侧每 8s 刷新、25s 自动淘汰离线节点。
- **双入口与组件复用**：「远程协助」页提供四态局域网发现卡片（已关闭一键开启 / 扫描中 / 空态 / 1~3 列响应式网格）；「我的设备」页提供 `局域网 (N)` 筛选胶囊、`局域网` 徽章与等宽 IP，并与同账号/目录设备按 `endpointId`/`shortId` 原位无损合并。
- **验证码与同账号免密直连**：点击局域网设备弹出原位扩展的 `YqPasswordConnectDialog(lanMode: true)`（默认明文展示验证码、支持回车提交，同账号互信设备额外提供「同账号免密直连」按钮），通过 `lan:<id_b64>` 经 `RelayOpt::Disabled` 0ms 直连；`refresh_lan` FFI 命令支持主动触发扫描（Mock 模式下注入确定性局域网测试设备）。

---

## 三合一双向富剪贴板与跨机文件同步

共用 `session.clipboardOn` 总开关并经 `FEATURE_RICH_CLIPBOARD`（`1 << 12`，旧版对端自动降级为纯文本）协商，实现文本、截图与跨机文件的双向无缝复制粘贴：

- **三合一剪贴板互通与零回声防护**：按 `CF_HDROP -> CF_DIB -> CF_UNICODETEXT` 优先级捕获系统剪贴板；截图/图片在释放剪贴板锁后自动完成 Win32 `CF_DIB` ↔ PNG 分片编解码（兼容 24/32-bit `BI_RGB`/`BI_BITFIELDS` 正负高度与 GDI 32bpp 全零 Alpha 修正，单帧 `<= 1 MiB`、总上限 `16 MiB`、`<= 8192x8192`，零临时文件残留）；双端所有本地写入串行收敛至单一同步循环，原子记录序列号与 SHA-256 内容/像素/路径指纹彻底消除回声死循环。
- **50 MiB 智能分流与拖拽自动挂载**：任一端 `Ctrl+C` 复制常规文件（纯文件夹跳过并提示）时，单批总大小 `<= 50 MiB`（`52_428_800` B）自动经 4 路低优 QUIC `FileEngine` 静默传输并在落盘后写入接收端 `CF_HDROP`（附 `DROPEFFECT_COPY`），直接按 `Ctrl+V` 即可粘贴；`> 50 MiB` 进入待确认态避免偷跑大流量。主控端将文件拖入串流窗口（`file_send` 携带 `mountClipboard: true`）在远端落盘后同样自动挂载至被控端系统文件剪贴板。
- **`StreamScreen` 顶部四态同步胶囊**：基于 `session.clipboardSync`（`YqClipboardSyncState`）在画面顶部安全区按需展示轻量玻璃拟态胶囊（`idle` 态隐藏）：`confirm`（超 `50 MiB` 展示文件数与总大小，支持「拉取到本地剪贴板」/「同步到远端剪贴板」确认 `clipboard_confirm_sync` 或忽略）、`syncing`（实时字节/文件进度展示与 `clipboard_cancel_sync` 联动取消）、`ready`（就绪可 `Ctrl+V` 提示，`remote_to_local` 额外提供 `fileOpenLocation`「打开位置」快捷按钮）、`error`（超限或跳过纯文件夹告警与 `clipboard_dismiss` 关闭），`360x800` 窄屏自适应 `Wrap` 零溢出。

---

## 0ms 本地硬件光标、WM_INPUT 原始相对鼠标与 4 槽防撕裂渲染

对标专业串流客户端体验，实现光标与视频帧解耦、原生原始输入零跳直通、比例黑边防误触以及窗口退出的全链路状态自愈：

- **0ms 本地硬件光标形状实时同步（`FEATURE_CURSOR_SHAPE = 1 << 13`）**：被控端抓屏统一剔除画面内嵌光标（`DxgiCapture` 原生不含光标，`WgcCapture` 显式调用 `SetIsCursorCaptureEnabled(false)` 消除本地与远端双光标重影），并以 ~30 Hz 轮询 `GetCursorInfo` + `GetClipCursor`，仅在 `(shape, locked)` 状态变化时推送 `ControlMessage::CursorState`（静止零带宽）；主控端 `YqTouchTrackpadLayer` 在 `videoRect` 内将 14 种状态（`default`/`text`/`pointer`/`wait`/`progress`/`crosshair`/`nwse`/`nesw`/`ew`/`ns`/`move`/`not_allowed`/`help`/`hidden`）0ms 映射至本地系统硬件光标（`relativeMouse` 或 `hidden` 为 `SystemMouseCursors.none`），并在检测到 `remoteCursorLocked`（远端 3D 游戏/应用锁定光标）且尚未开启相对鼠标时轻提示用户可开启游戏鼠标锁定。
- **Win32 `WM_INPUT` 零跳原始相对鼠标**：Windows 主控端开启相对鼠标（`setCursorLocked(true)`）时注册原生鼠标 `RAWINPUTDEVICE (0x01/0x02)`、以布尔位 `cursor_hidden_` 严格配对 `ShowCursor(FALSE/TRUE)` 并裁剪居中系统光标；收到 `WM_INPUT`（过滤 `MOUSE_MOVE_ABSOLUTE`）后在 C++ Runner 层零跳直调 `yq_ffi_input_mouse_rel(dx, dy)` 并重置光标回客户区中心，实现 360° 无限视角转动不撞边，同时 Dart 层通过 `nativeRawMouseActive` 自动抑制 `PointerMoveEvent.delta` 避免双重累加（保留非 Windows 平台及 Widget 测试回退）。在外部 `WM_KILLFOCUS`、`WM_ACTIVATEAPP(FALSE)`、`WM_ACTIVATE(WA_INACTIVE)`、`Ctrl+Alt+M` 紧急热键、会话掉线或 `OnDestroy` 时全路径幂等注销 `RIDEV_REMOVE` 并恢复光标。
- **比例黑边点击防误触与拖拽防卡键**：非相对鼠标模式下，鼠标移入 `videoRect` 外的比例黑边区时自动恢复 `SystemMouseCursors.basic`，并拦截黑边区内的 `PointerDown`（仅请求窗口焦点，不向远端误发画面边缘点击）、`PointerHover` 与 `PointerScroll`；若在画面内按下鼠标后拖入黑边，`PointerMove` 与 `PointerUp` 仍按 `[0.0, 1.0]` 边界钳制继续发送（`PointerCancel` 兜底 `onReleaseAll`），保证跨边界框选顺滑且绝不卡死远端鼠标按键。
- **4 槽 DXGI 共享纹理防撕裂环形队列**：Rust `FlutterSurfacePool` 升级为 **4 槽（`[TextureSlot; 4]`）** 并结合单调 `slot_id` + `acquired_keeps` 引用计数保活 `ID3D11Texture2D`，确保高刷双缓冲光栅线程并发持有 2 槽 + 1 槽 `latest_ready` 待采样时，解码线程仍可直接命中第 4 空闲槽（Pass 1 `ReuseIdle`），彻底消除纹理覆盖撕裂与槽位争用抖动。
- **`OnDestroy` 优雅退出与扬声器静音引用计数自愈**：`FlutterWindow::OnDestroy()` 按「解绑外部纹理与通道回调 → 销毁 `flutter_controller_` 停止 Engine/Isolate → 幂等调用 `yq_ffi_shutdown()`」顺序优雅关停，确保直接点窗口 `X` / `Alt+F4` 关闭也能可靠发送断连帧且无尾帧野指针；被控端将“远端静音”与“隐私屏自动静音”统一收敛至引用计数 RAII `SpeakerMuteCoordinator`，首次静音前原子落盘 `<data_dir>/mute_recovery.json`，在全部静音原因清零或会话退出等待耗时管线 `join` **之前**（含 `Drop` 兜底）立即恢复原音量并删文件，且 `yq_ffi_init` 启动时自动执行 `recover_stale_mute` 崩溃自愈。

---

## 原生通道契约（`com.yqdesk/video_texture`）

为保持 `pubspec.yaml` 零冗余第三方原生插件依赖，桌面原生能力统一收敛于 `com.yqdesk/video_texture` `MethodChannel`：

- `ensureTexture() -> int?`：向 Flutter 引擎注册 GPU 外部纹理（对接 4 槽 DXGI 共享句柄池）并返回 `textureId`。
- `disposeTexture()`：注销外部纹理并解绑 Rust 帧就绪回调。
- `setFullscreen({enabled: bool}) -> bool`：切换无边框独占显示器全屏。
- `pickFiles() -> List<String>`：在独立 STA 线程弹出系统原生多文件选择框（`IFileOpenDialog`），不阻塞 UI 线程。
- `setCursorLocked({locked: bool}) -> bool`：游戏相对鼠标模式下注册 Win32 `RAWINPUTDEVICE`（`WM_INPUT` C++ 层零跳直调 `yq_ffi_input_mouse_rel`）、配对隐藏系统光标并居中限制在客户区内，失焦/失活/掉线/`OnDestroy` 时自动幂等释放。
- `onCursorUnlocked()`（Native → Dart 回调）：窗口失焦或失活自动解除原生光标锁定时同步通知 Dart 层复位相对鼠标锁定态。
- `onFilesDropped(List<String> paths)`（Native → Dart 回调）：捕获系统文件拖放并自动触发带 `mountClipboard: true` 的会话文件上传（落盘后自动挂载至远端系统剪贴板）。

---

## 常用开发命令

```powershell
# 静态分析（要求 0 issues）
& "C:\tools\flutter\bin\flutter.bat" analyze

# 运行全套组件与状态机单测（无需编译 DLL，自动走内置确定性 Mock 模式）
& "C:\tools\flutter\bin\flutter.bat" test

# 构建 Windows Release 包并配齐最新 Rust FFI 动态库
cargo build --release -p yq-ffi --manifest-path ..\Cargo.toml
& "C:\tools\flutter\bin\flutter.bat" build windows --release
Copy-Item ..\target\release\yq_ffi.dll build\windows\x64\runner\Release\ -Force
```
