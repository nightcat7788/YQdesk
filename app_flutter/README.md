# YQdesk Flutter Multi-Platform Client (`app_flutter`)

`app_flutter/` 是 YQdesk 五端共用（Windows / Linux / macOS / Android / iOS）的自适应远程桌面前端，通过 `dart:ffi` 直连纯 Rust 跨平台桥接库 `crates/yq-ffi`，并在各平台原生 Runner 层接入零拷贝硬件解码纹理。

---

## 目录结构

```text
app_flutter/
├── lib/
│   ├── main.dart                         # 应用入口与窗口生命周期挂载
│   └── src/
│       ├── bridge/yq_ffi_bridge.dart     # dart:ffi 动态库绑定、状态轮询、MethodChannel 与无 DLL Mock 模式
│       ├── input/scancode_map.dart       # Flutter PhysicalKeyboardKey -> PC AT Set-1 硬件扫描码映射
│       ├── models/yq_state.dart          # 不可变状态模型（设备、安全、会话遥测、画质、隐私屏、文件传输）
│       ├── theme/yq_theme.dart           # 高对比浅色 / 深色双主题 Token（支持跟随系统与手动切换）
│       ├── screens/
│       │   ├── home_shell.dart           # 响应式主框架（>=760px 左侧导航栏，<760px 底部 NavigationBar）
│       │   ├── assist_screen.dart        # 远程协助页（本机 ID/验证码、票据分享、智能粘贴拆分、最近连接）
│       │   ├── devices_screen.dart       # 我的设备页（目录在线列表、过滤本机、一键远控）
│       │   ├── settings_screen.dart      # 二级设置页（本机信息 / 常规 / 安全 / 网络实时注册反馈 / 关于）
│       │   └── stream_screen.dart        # 远控串流画布（零拷贝 Texture、键鼠/相对鼠标捕获、拖拽传文件）
│       └── widgets/
│           ├── stream_hud.dart           # UU 风格自由拖拽磁吸悬浮球 + 扁平一级控制中心 + 网络详情浮层
│           ├── touch_trackpad_layer.dart # 虚拟触控板指针模式 + 双指捏合缩放直点模式双擎交互层
│           ├── virtual_keybar.dart       # 底部可折叠锁定态修饰键条（Ctrl/Alt/Shift/Win/F1-F12/Mac映射）
│           ├── terminal_panel.dart       # 双形态复用加密终端（免桌面全屏模式 + 会话内侧滑抽屉）
│           ├── file_transfer_drawer.dart # 响应式侧滑双向文件管理器（本机/远端四态目录浏览 + 传输队列）
│           ├── dialogs.dart              # 被控授权弹窗、公钥指纹变更告警、断开确认与 WOL 绑定/唤醒弹窗
│           └── status_banner.dart        # 绿/红/蓝高对比状态反馈横条
├── windows/runner/
│   ├── flutter_window.{h,cpp}            # 顶层全屏切换、WM_DROPFILES 原生文件拖放、失焦自动释放 ClipCursor
│   └── yq_video_texture.{h,cpp}          # D3D11 DXGI 共享句柄外部纹理注册器、后台 STA IFileOpenDialog 选文件
└── test/
    └── widget_test.dart                  # 响应式布局、主题、智能粘贴、磁吸 HUD、窄屏零溢出、文件四态与游标解锁测试
```

---

## 原生通道契约（`com.yqdesk/video_texture`）

为保持 `pubspec.yaml` 零冗余第三方原生插件依赖，桌面原生能力统一收敛于 `com.yqdesk/video_texture` `MethodChannel`：

- `ensureTexture() -> int?`：向 Flutter 引擎注册 GPU 外部纹理并返回 `textureId`。
- `disposeTexture()`：注销外部纹理并解绑 Rust 帧就绪回调。
- `setFullscreen({enabled: bool}) -> bool`：切换无边框独占显示器全屏。
- `pickFiles() -> List<String>`：在独立 STA 线程弹出系统原生多文件选择框（`IFileOpenDialog`），不阻塞 UI 线程。
- `setCursorLocked({locked: bool}) -> bool`：游戏相对鼠标模式下将系统光标限制在客户区内，失焦或掉线时自动释放。
- `onFilesDropped(List<String> paths)`（Native → Dart 回调）：捕获系统文件拖放并自动触发会话文件上传。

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
