# YQdesk Flutter Multi-Platform Client (`app_flutter`)

`app_flutter/` 是 YQdesk 五端共用（Windows / Linux / macOS / Android / iOS）的自适应远程桌面前端，通过 `dart:ffi` 直连纯 Rust 跨平台桥接库 `crates/yq-ffi`，并在各平台原生 Runner 层接入零拷贝硬件解码纹理。

---

## 目录结构

```text
app_flutter/
├── lib/
│   ├── main.dart                         # 应用入口与窗口生命周期挂载
│   └── src/
│       ├── bridge/yq_ffi_bridge.dart     # dart:ffi 动态库绑定、状态轮询、refreshLan 探测、headlessFiles 建连、setDeviceTags 标签管理、富剪贴板同步、虚拟屏/VDD 控制、15 分钟限时分享与无 DLL Mock 模式
│       ├── input/scancode_map.dart       # Flutter PhysicalKeyboardKey -> PC AT Set-1 硬件扫描码映射
│       ├── models/yq_state.dart          # 不可变状态模型（设备、彩色标签与硬件健康摘要、局域网设备、安全、会话遥测、headlessFiles、光标形态、画质、虚拟显示器与 VDD 驱动状态、限时网页分享、隐私屏、文件传输、富剪贴板同步）
│       ├── theme/yq_theme.dart           # 高对比浅色/深色双主题 Token、中文字体回退栈与等宽样式助手
│       ├── screens/
│       │   ├── home_shell.dart           # 响应式主框架（桌面侧边栏/移动端底栏 + 一键三态主题切换）
│       │   ├── assist_screen.dart        # 远程协助页（宽屏双主卡等高对齐、智能粘贴拆分、15 分钟限时只读网页分享生成/复制/撤回胶囊、四态局域网发现与最近连接网格）
│       │   ├── devices_screen.dart       # 我的设备页（全量在线/离线设备墙、局域网与动态彩色标签筛选、硬件健康摘要、双高频按钮 +「⋯」更多菜单）
│       │   ├── settings_screen.dart      # 二级设置页（本机信息含硬件健康状态 / 常规含虚拟显示器驱动检测与安装引导 / 安全未保存提示 / 网络注册反馈 / 关于）
│       │   └── stream_screen.dart        # 远控串流画布（零拷贝 Texture、免画面后台文件双栏工作台、自适应虚拟屏/扩展副屏联动、原生中文 IME、键鼠捕获、远端锁鼠提示、拖拽挂载剪贴板与顶部四态同步胶囊）
│       └── widgets/
│           ├── stream_hud.dart           # UU 风格磁吸悬浮球 + 5 胶囊筛选与四大语义分区（音画含三态虚拟屏切换/常用/外设/运维）控制中心
│           ├── touch_trackpad_layer.dart # 0ms 14 态本地硬件光标映射、黑边防误触钳制、虚拟触控板指针 + 双指捏合缩放直点双擎交互层
│           ├── virtual_keybar.dart       # 底部可折叠锁定态修饰键条（Ctrl/Alt/Shift/Win/F1-F12/Mac映射/中文键盘）
│           ├── terminal_panel.dart       # 双形态复用加密终端（免桌面全屏模式 + 会话内深色毛玻璃侧滑抽屉）
│           ├── file_transfer_drawer.dart # 双形态双向文件管理器（会话侧滑抽屉 + 免画面全屏双栏工作台、本机/远端四态目录浏览、文件夹整棵一键收发 + 传输队列）
│           ├── dialogs.dart              # 账号登录注册、被控授权、公钥告警、备注/彩色标签编辑、密码/后台文件与局域网验证码直连、WOL 唤醒弹窗
│           └── status_banner.dart        # 高对比状态横条、分段胶囊、桌面微光悬停容器 YqHoverCard 与卡片底座
├── windows/runner/
│   ├── flutter_window.{h,cpp}            # 顶层全屏切换、WM_INPUT 零跳原始相对鼠标与 ShowCursor 配对、WM_DROPFILES 拖放、OnDestroy 优雅关停 FFI
│   └── yq_video_texture.{h,cpp}          # 4 槽 D3D11 DXGI 共享句柄外部纹理桥接、C++ 直调 yq_ffi_input_mouse_rel/yq_ffi_shutdown、后台 STA IFileOpenDialog
└── test/
    ├── widget_test.dart                  # 响应式布局、主题、智能粘贴、磁吸 HUD、窄屏零溢出、文件四态与游标解锁测试
    ├── lan_discovery_test.dart           # 局域网四态发现、Mock 合并、验证码/同账号直连及 360x800 窄屏测试
    ├── rich_clipboard_sync_test.dart     # 三合一富剪贴板同步模型、顶部四态胶囊交互、拖拽挂载剪贴板及 360x800 窄屏测试
    ├── phase1_cursor_input_test.dart     # 0ms 14 态硬件光标映射、黑边防误触与拖出释放防卡键、WM_INPUT 去重/回退及退出解锁测试
    ├── phase2a_headless_files_test.dart  # 免开画面后台文件双栏工作台、无缝切回桌面、文件夹一键收发及 360x800 窄屏零溢出测试
    ├── phase2b_device_tags_health_test.dart # 设备彩色标签预设/自定义编辑、动态标签筛选栏、硬件健康摘要及 360x800 窄屏零溢出测试
    ├── phase3_virtual_display_test.dart  # 自适应虚拟屏/扩展副屏三态切换、物理像素偶数钳制、未装驱动优雅回退、常规页驱动检测引导及 360x800 窄屏零溢出测试
    └── phase4_share_link_test.dart       # 15 分钟限时只读屏幕分享状态模型、AssistScreen 生成/复制/撤回交互、禁用/错误态及 360x800 窄屏零溢出测试
```

---

## 双栈局域网自动发现与验证码直连

无需配置目录服务器或登录账号，同局域网设备即可自动互发现并建立纯内网低延迟直连：

- **双栈探测与安全防伪造**：Rust `yq-core` 并行结合 mDNS（`_yqdesk._udp.local.` TXT 携带 `id`/`name`/`plat`/`sid`）与 Ed25519 签名 UDP `48710` 广播探测/单播响应（128-bit 随机 `nonce` 防重放，以报文源 IP 锁定真实可达物理网卡）；受控侧仅在 `lan_discovery && allow_remote && !service_delegated` 时响应，主控侧每 8s 刷新、25s 自动淘汰离线节点。
- **双入口与组件复用**：「远程协助」页提供四态局域网发现卡片（已关闭一键开启 / 扫描中 / 空态 / 1~3 列响应式网格）；「我的设备」页提供 `局域网 (N)` 筛选胶囊、`局域网` 徽章与等宽 IP，并与同账号/目录设备按 `endpointId`/`shortId` 原位无损合并。
- **验证码与同账号免密直连**：点击局域网设备弹出原位扩展的 `YqPasswordConnectDialog(lanMode: true)`（默认明文展示验证码、支持回车提交，同账号互信设备额外提供「同账号免密直连」按钮），通过 `lan:<id_b64>` 经 `RelayOpt::Disabled` 0ms 直连；`refresh_lan` FFI 命令支持主动触发扫描（Mock 模式下注入确定性局域网测试设备）。

---

## 三合一双向富剪贴板与跨机文件/文件夹同步

共用 `session.clipboardOn` 总开关并经 `FEATURE_RICH_CLIPBOARD`（`1 << 12`）与 `FEATURE_FOLDER_TRANSFER`（`1 << 14`，旧版对端自动按能力降级为单文件 `Files` 或纯文本）协商，实现文本、截图与跨机文件/文件夹的双向无缝复制粘贴：

- **三合一剪贴板互通与零回声防护**：按 `CF_HDROP -> CF_DIB -> CF_UNICODETEXT` 优先级捕获系统剪贴板；截图/图片在释放剪贴板锁后自动完成 Win32 `CF_DIB` ↔ PNG 分片编解码（兼容 24/32-bit `BI_RGB`/`BI_BITFIELDS` 正负高度与 GDI 32bpp 全零 Alpha 修正，单帧 `<= 1 MiB`、总上限 `16 MiB`、`<= 8192x8192`，零临时文件残留）；双端所有本地写入串行收敛至单一同步循环，原子记录序列号与 SHA-256 内容/像素/路径指纹彻底消除回声死循环。
- **50 MiB 智能分流与拖拽自动挂载**：任一端 `Ctrl+C` 复制常规文件、文件夹（含嵌套子目录与空目录）或「文件 + 文件夹」混合选择时，按未压缩单批总大小 `<= 50 MiB`（`52_428_800` B）自动经 4 路低优 QUIC `FileEngine` 静默传输（文件夹自动走 `YQDIR01` 打包与接收端解包）并在落盘后一并写入接收端 `CF_HDROP`（附 `DROPEFFECT_COPY`），直接按 `Ctrl+V` 即可粘贴完整文件与目录树；`> 50 MiB` 进入待确认态避免偷跑大流量（仅对不支持 `FEATURE_FOLDER_TRANSFER` 的旧版对端跳过纯文件夹并提示）。主控端将文件或文件夹拖入串流窗口（`file_send` 携带 `mountClipboard: true`）在远端落盘/解包后同样自动挂载至被控端系统文件剪贴板。
- **`StreamScreen` 顶部四态同步胶囊**：基于 `session.clipboardSync`（`YqClipboardSyncState`）在画面顶部安全区按需展示轻量玻璃拟态胶囊（`idle` 态隐藏）：`confirm`（超 `50 MiB` 展示条目数与未压缩总大小，支持「拉取到本地剪贴板」/「同步到远端剪贴板」确认 `clipboard_confirm_sync` 或忽略）、`syncing`（实时字节/文件进度展示与 `clipboard_cancel_sync` 联动取消）、`ready`（就绪可 `Ctrl+V` 提示，`remote_to_local` 额外提供 `fileOpenLocation`「打开位置」快捷按钮）、`error`（超限或旧版对端不支持文件夹告警与 `clipboard_dismiss` 关闭），`360x800` 窄屏自适应 `Wrap` 零溢出。

---

## 免开画面后台文件管理双栏工作台（`headlessFiles`）与 `YQDIR01` 文件夹安全直传

在不打扰被控机屏幕采集与 GPU 视频编码的前提下提供独立后台文件运维工作台，并打通跨机文件夹全链路安全归档收发：

- **免开画面后台文件会话（`headlessFiles`）**：「我的设备」在线设备卡片右上角 `⋯` 菜单首项提供「后台文件」（`Key('device_menu_headless_files_<id>')`），支持同账号互信免密直连或经 `YqPasswordConnectDialog(headlessFiles: true)`（自动锁定 `control` 控制权限并提示免画面后台文件模式）验证建连；`connect(headlessFiles: true)` 建连后立即下发 `ControlMessage::SetVideoPaused { paused: true }`、抑制首帧等待提示与光标锁定并直接装配 `FileEngine`，被控端全程零抓屏与零视频编码开销。
- **响应式双栏工作台与无缝切回桌面**：`StreamScreen` 在 `session.headlessFiles` 激活时原位复用渲染 `YqFileTransferDrawer(fullScreen: true)`（`Key('headless_files_workbench')`）——宽屏（`>= 820px`）左右双栏并排展示「本地目录 ↔ 远程目录」及底部传输队列（挂载时自动并行拉取双端根目录），窄屏（如 `360x800`）自动折叠为单栏标签切换且零溢出；顶栏展示「免画面后台文件」徽标并提供「切换到远程桌面」（`Key('headless_files_switch_desktop_btn')`，调用 `setVideoPaused(false)` 同步清除 `headlessFiles` 与 `headlessTerminal` 并即时唤醒被控端抓屏编码切回实时桌面）与「断开连接」（`Key('headless_files_disconnect_btn')`），后台文件工作台内同样支持系统拖放文件/文件夹直传与顶部剪贴板同步胶囊。
- **四路文件夹（含子目录）跨机直传闭环**：经 `FEATURE_FOLDER_TRANSFER`（`1 << 14`）与 `ClipboardMessage::Entries`（append-only 协议扩展）协商，完整覆盖 ① 双端 `Ctrl+C / Ctrl+V` 文件夹及混选 `50 MiB` 智能分流同步、② 拖拽本地文件夹进入 `StreamScreen`（`mountClipboard: true` 自动打包上传、解包落盘并挂载远端 `CF_HDROP`，仅旧对端回退 `DIR_DROP_NOTICE`）、③ `YqFileTransferDrawer`（侧滑抽屉与全屏工作台）本地文件夹行一键整棵发送（`offer_directory`）与 ④ 远端文件夹行一键打包下载（`FilePull`，按钮 `Key('file_entry_transfer_${entry.name}')`）。
- **`YQDIR01` 安全目录归档防线（`crates/yq-core/src/file/archive.rs`）**：采用冻结魔数头 `b"YQDIR01\0"` + Gzip 流式压缩（传输层临时后缀 `.yqdir`，完整保留嵌套子目录树与空文件夹）：
  - **打包/扫描/拉取防越权与零残留**：全程强制通过 `std::fs::symlink_metadata` 拒绝根软链/重解析点并跳过所有子符号链接与 Windows NTFS Junction（`FILE_ATTRIBUTE_REPARSE_POINT`），杜绝目录环路与目录树外敏感文件泄露；限制单目录 `<= 10,000` 条目、未压缩总大小 `<= 16 GiB`，发送侧由 `TempBundleGuard` RAII 保障完成/失败/取消/断连零临时包残留。
  - **解包防穿越与防压缩炸弹**：`unpack_bundle_to_dir` 校验魔数后对根目录名及每条相对路径的**每一个 `Component`** 严格拦截 `..`、`.`、根/盘符前缀、NUL/控制字符、尾点/尾空格及 `CON`/`NUL`/`AUX`/`COM*`/`LPT*` 等 Windows 保留设备名，配合逐级 `symlink_metadata`、`OpenOptions::create_new(true)` 与 64 KiB 定长流式限额（`<= 10,000` 条目、`<= 16 GiB` 累计写出字节）防御 Zip-Slip、软链跟随覆盖与压缩炸弹；落盘遇同名目录自动避让为 `<name> (1)`..，任何异常自动回滚残缺目录并在收尾全路径清理临时 `.yqdir`。

---

## Windows 无人值守服务锁屏门禁、用户降权与 `owner_control.json` 实时控制同步

彻底闭环 Windows `SYSTEM` 无人值守服务（`yq-service --agent`）在锁屏/安全桌面下的防提权隔离、已登录桌面用户令牌降权，以及非提权 GUI 与后台服务之间的免 UAC 实时控制联动：

- **锁屏防提权硬门禁与登录桌面用户降权（`crates/yq-platform-windows/src/sysinfo.rs`, `crates/yq-ffi/src/{terminal_host,file_host,service_ipc}.rs`）**：
  - **锁屏 / 未登录硬拒绝**：服务代理（`is_service_agent: true`）检测到当前活动输入桌面为 `Winlogon`（锁屏或 UAC 安全桌面，忽略大小写）或 `WTSQueryUserToken(console_session_id)` 无已登录交互用户时，100% 硬阻断 `TerminalOpen` 与全部文件控制帧/入站 `File` 流（进入锁屏瞬间主动取消在途文件传输并卸载 `FileEngine`），返回清晰提示 `"当前处于 Windows 锁屏或未登录状态，已保护锁定终端与文件访问，请先在桌面登录"`，仅保留画面采集与键鼠注入供合法输入锁屏密码。
  - **已登录桌面用户令牌降权与私密目录隔离**：存在已登录交互用户时，远程终端经 `WTSQueryUserToken -> DuplicateTokenEx(SecurityImpersonation, TokenPrimary) -> CreateEnvironmentBlock -> CreateProcessAsUserW` 以当前桌面用户身份降权启动（工作目录取该用户真实 Profile 目录，永不回退 `SYSTEM`；全路径由 RAII `OwnedHandle`/`EnvBlockGuard` 保障零内核句柄泄漏，父端匿名管道清除 `HANDLE_FLAG_INHERIT` 并在派生后立即关闭子端副本防 EOF 死锁）；文件引擎按需懒加载挂载至该用户的 `Downloads\YQdesk` 与用户主目录，并通过规范化路径校验（前缀 `canonicalize`、`\\?\` 剥离、`..` 折叠、大小写与尾点/尾空格归一化）硬拦截浏览、读写或经父目录 `.yqdir` 打包拉取 `%ProgramData%\YQdesk\private`。
- **服务态被控安全悬浮条、DLL 安全加载与重解析点 / `--owner-sid` 加固**：`run_headless_service_agent_async` 按 `settings.overlay_show`（默认 `true`）启用既有 Win32 `YQdeskOverlayPillClass` 被控安全提示胶囊（显示控制者并支持一键断开）且启动即执行 `recover_stale_mute(&private_dir)` 崩溃静音自愈；`ViGEmClient.dll` 强制采用 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` 杜绝非受信 `PATH` DLL 劫持；`setup_program_data_layout`、`seed_user_data` 与 `write_preserving_dacl` 全程基于 `symlink_metadata` 扫描拒绝 NTFS 重解析点（`FILE_ATTRIBUTE_REPARSE_POINT`）/符号链接，且 GUI 提权安装/同步服务时自动传入非提权桌面用户 `--owner-sid <SID>`，为 `owner_code.json`（`FR`）与 `owner_control.json`（`FRFW`）写入显式受保护 DACL，防止跨管理员 UAC 授权后普通桌面用户失权。
- **`owner_control.json` 免 UAC 实时控制同步与失效账号清理**：在 `%ProgramData%\YQdesk\owner_control.json` 建立仅限 `SYSTEM / Administrators / <OwnerSID>` 读写的控制通道，双端统一使用 `write_preserving_dacl` 原地截断覆写以完整保留显式 `<OwnerSID>` DACL；当 GUI 在服务托管期间切换“允许远程协助”（`allow_remote`）、切换“显示被控提示条”（`overlay_show`）、点击“全部断开”（`disconnect_seq`）或“退出账号”（`logout_seq`）时，服务代理每 `250ms`（`<= 500ms`）轮询即时生效并同步回写 `service_status.json`（含 `ServiceStatusFile.allow_remote` 真实状态回传）；主动退出账号或 `account_devices` 请求遭遇 `HTTP 401` 时立即清空双端 `account.json` 与 `account_peers.json`，且 `is_same_account_trusted_peer` 强制联检有效登录态与规范化 `server_url` / `username` 一致性。

---

## 设备彩色标签（Tags）分组与硬件健康摘要

面向多设备运维场景提供轻量硬件健康画像与双主题柔和彩色标签分组过滤：

- **轻量硬件健康采样与 `append-only` 协议同步**：`sysinfo::collect_local_health_summary` 实时采样本机 CPU 逻辑核心数、`GlobalMemoryStatusEx` 已用/总内存、`GetDiskFreeSpaceExW` 系统盘剩余空间与 `GetTickCount64` 运行时长（格式如 `"16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天"`，实时展示于本机设备卡片与「设置 › 本机信息」`Key('settings_local_device_health')`）；远控建连后经末尾 append-only 扩展的 `ControlMessage::SystemHealth { summary: String }`（wire index `55`，`<= 160` 字符安全钳制，零改动既有 `.bin` 快照）单次同步并按设备 ID 本地持久化缓存至 `settings.device_health_cache`，断开后仍可在卡片查看最近一次硬件健康状态（`Key('device_health_<id>')`）。
- **彩色标签预设/自定义编辑与设备墙动态筛选**：支持经 `set_device_tags` FFI 指令（`{"op": "set_device_tags", "id": "<id>", "tags": [...]}`）为任意本机或远端设备绑定最多 `6` 个标签（单标签自动 trim 去重、`<= 16` 字符，持久化于 `settings.json` 并投影至 `DeviceSnapshot.tags` / `YqDeviceItem.tags`）；「我的设备」卡片右上角 `⋯` 菜单提供「编辑标签」（`Key('device_menu_tags_<id>')`），打开 `YqDeviceTagsDialog`（内置 `家里`/`公司`/`服务器`/`客户`/`开发机` 5 项快捷预设 `Key('tag_preset_<name>')` + 自定义输入 `Key('tag_custom_input')`、点击移除与明暗双主题彩色胶囊 `YqDeviceTagCapsule`），设备墙顶部筛选栏自动提取全量已用标签去重排序生成过滤芯片（`Key('device_tag_filter_<tag>')`，支持点击筛选、二次点击或切“全部”复位及标签删空自动回退），`360x800` 窄屏自适应 `Wrap` 零溢出。

---

## 0ms 本地硬件光标、WM_INPUT 原始相对鼠标与 4 槽防撕裂渲染

对标专业串流客户端体验，实现光标与视频帧解耦、原生原始输入零跳直通、比例黑边防误触以及窗口退出的全链路状态自愈：

- **0ms 本地硬件光标形状实时同步（`FEATURE_CURSOR_SHAPE = 1 << 13`）**：被控端抓屏统一剔除画面内嵌光标（`DxgiCapture` 原生不含光标，`WgcCapture` 显式调用 `SetIsCursorCaptureEnabled(false)` 消除本地与远端双光标重影），并以 ~30 Hz 轮询 `GetCursorInfo` + `GetClipCursor`，仅在 `(shape, locked)` 状态变化时推送 `ControlMessage::CursorState`（静止零带宽）；主控端 `YqTouchTrackpadLayer` 在 `videoRect` 内将 14 种状态（`default`/`text`/`pointer`/`wait`/`progress`/`crosshair`/`nwse`/`nesw`/`ew`/`ns`/`move`/`not_allowed`/`help`/`hidden`）0ms 映射至本地系统硬件光标（`relativeMouse` 或 `hidden` 为 `SystemMouseCursors.none`），并在检测到 `remoteCursorLocked`（远端 3D 游戏/应用锁定光标）且尚未开启相对鼠标时轻提示用户可开启游戏鼠标锁定。
- **Win32 `WM_INPUT` 零跳原始相对鼠标**：Windows 主控端开启相对鼠标（`setCursorLocked(true)`）时注册原生鼠标 `RAWINPUTDEVICE (0x01/0x02)`、以布尔位 `cursor_hidden_` 严格配对 `ShowCursor(FALSE/TRUE)` 并裁剪居中系统光标；收到 `WM_INPUT`（过滤 `MOUSE_MOVE_ABSOLUTE`）后在 C++ Runner 层零跳直调 `yq_ffi_input_mouse_rel(dx, dy)` 并重置光标回客户区中心，实现 360° 无限视角转动不撞边，同时 Dart 层通过 `nativeRawMouseActive` 自动抑制 `PointerMoveEvent.delta` 避免双重累加（保留非 Windows 平台及 Widget 测试回退）。在外部 `WM_KILLFOCUS`、`WM_ACTIVATEAPP(FALSE)`、`WM_ACTIVATE(WA_INACTIVE)`、`Ctrl+Alt+M` 紧急热键、会话掉线或 `OnDestroy` 时全路径幂等注销 `RIDEV_REMOVE` 并恢复光标。
- **比例黑边点击防误触与拖拽防卡键**：非相对鼠标模式下，鼠标移入 `videoRect` 外的比例黑边区时自动恢复 `SystemMouseCursors.basic`，并拦截黑边区内的 `PointerDown`（仅请求窗口焦点，不向远端误发画面边缘点击）、`PointerHover` 与 `PointerScroll`；若在画面内按下鼠标后拖入黑边，`PointerMove` 与 `PointerUp` 仍按 `[0.0, 1.0]` 边界钳制继续发送（`PointerCancel` 兜底 `onReleaseAll`），保证跨边界框选顺滑且绝不卡死远端鼠标按键。
- **4 槽 DXGI 共享纹理防撕裂环形队列**：Rust `FlutterSurfacePool` 升级为 **4 槽（`[TextureSlot; 4]`）** 并结合单调 `slot_id` + `acquired_keeps` 引用计数保活 `ID3D11Texture2D`，确保高刷双缓冲光栅线程并发持有 2 槽 + 1 槽 `latest_ready` 待采样时，解码线程仍可直接命中第 4 空闲槽（Pass 1 `ReuseIdle`），彻底消除纹理覆盖撕裂与槽位争用抖动。
- **`OnDestroy` 优雅退出与扬声器静音引用计数自愈**：`FlutterWindow::OnDestroy()` 按「解绑外部纹理与通道回调 → 销毁 `flutter_controller_` 停止 Engine/Isolate → 幂等调用 `yq_ffi_shutdown()`」顺序优雅关停，确保直接点窗口 `X` / `Alt+F4` 关闭也能可靠发送断连帧且无尾帧野指针；被控端将“远端静音”与“隐私屏自动静音”统一收敛至引用计数 RAII `SpeakerMuteCoordinator`，首次静音前原子落盘 `<data_dir>/mute_recovery.json`，在全部静音原因清零或会话退出等待耗时管线 `join` **之前**（含 `Drop` 兜底）立即恢复原音量并删文件，且 `yq_ffi_init` 启动时自动执行 `recover_stale_mute` 崩溃自愈。

---

## 自适应虚拟显示器、无屏合盖自动兜底与无线扩展副屏

借鉴 Apollo + Virtual-Display-Driver（MttVDD）体验，经 append-only `FEATURE_VIRTUAL_DISPLAY`（`1 << 15`）及 `ControlMessage::SetVirtualDisplay`（wire index `56`）/ `VirtualDisplayState`（wire index `57`）协商（零改动既有 `.bin` 快照），打通点对点零黑边分辨率匹配、无屏主机保底、无线扩展第二副屏与崩溃显示自愈：

- **`StreamHud` 音画三态虚拟屏实时切换与编解码管线同步重置**：在 `!readOnly && session.virtualDisplaySupported` 会话中，`StreamHud`「音画设置」分区原位复用 `_QualityTierPill` 渲染三态虚拟显示切换器 `Key('hud_vdisplay_switcher')`（附远端 VDD 就绪态动态 Tooltip）：
  - `off`（**原屏**，`Key('hud_vdisplay_off')`，默认）：采集被控端原生物理显示器，立即还原被控端原始分辨率与多屏拓扑；
  - `match`（**自适应**，`Key('hud_vdisplay_match')`）：主控端按画布物理像素宽高向下取偶并钳制于 `640..=3840` × `480..=2160`，联动当前目标帧率（规范化为 `60/120/144 Hz`）下发 `set_virtual_display` FFI 指令，驱动被控端虚拟屏点对点匹配主控窗口消除黑边；
  - `extend`（**扩展副屏**，`Key('hud_vdisplay_extend')`）：被控端通过 VDD 在主屏右侧挂载独立扩展虚拟副屏并将采集源切换至该副屏，将平板、手机或副机变成被控主机的无线第二块扩展屏幕。
  - **收发管线同步重置**：被控端激活/调整虚拟屏分辨率、切入扩展副屏或切回 `off` 重建 `run_sender` 时，同步下发 `DisplayList` + `DisplaySwitched` 触发主控端调用 `rebuild_windows_receiver` 重置 `last_decoded`（严守 `[media/sender-rebuild-seq-reset]`，彻底杜绝新流 `seq = 0` 被误判 `dropped_stale` 冻屏）。
- **未装驱动优雅降级与物理主屏零篡改保护**：所有 `ChangeDisplaySettingsExW` / `\\.\pipe\MttVDDPipe` 操作均封装于 `VirtualDisplayBackend` 抽象层且严格仅修改 `is_virtual` 虚拟显示器输出（全量单测 100% 注入 `FakeVddBackend`，零真实宿主机显示器副作用）；当被控端未安装 VDD 驱动（`remoteVddReady == false`）时，请求 `match` 或 `extend` 绝不强改用户物理主屏分辨率（零黑屏闪屏风险），100% 安全回退 `off` 并通过 `VirtualDisplayState.message` 回传友好提示（如 `"被控端未安装虚拟显示器驱动（MttVDD），暂无法开启扩展副屏"`）触发主控端轻量 Toast。
- **无屏合盖主机自动兜底与 `display_recovery.json` 崩溃自愈**：
  - **无屏 `1920x1080@60` 自动保底**：被控端建连枚举物理显示器发现 `0` 块活跃输出（无物理屏服务器、拔出显卡欺骗器或笔记本合盖）且检测到本机已安装 VDD 驱动时，自动激活 `1920x1080@60` 保底虚拟屏（与 `Welcome` 协商初始尺寸严格一致）以保障硬件抓屏与视频编码正常工作；
  - **原子落盘与全路径自愈**：任何修改虚拟屏分辨率或多屏拓扑前，均先以 `.tmp + sync_all + rename` 原子落盘 `<data_dir>/display_recovery.json` 记录原始显示快照；切回 `off`、会话断开（`SessionVirtualDisplayGuard`）或进程退出（RAII `Drop`）时立即恢复原始显示配置并清理恢复文件，且 `yq_ffi_init` 与 `yq-service --agent` 服务代理启动时自动执行 `recover_stale_display` 完成崩溃/断电自愈。
- **本机虚拟屏驱动只读检测与一键安装引导（`SettingsScreen > 常规`）**：`detect_vdd_driver()` 只读扫描 `EnumDisplayDevicesW`、`C:\VirtualDisplayDriver` 及 `HKLM\SYSTEM\CurrentControlSet\Enum\ROOT` PnP 注册表特征，识别主流 Windows 虚拟显示器驱动（`MttVDD` / `VirtualDisplayDriver` / `IddSampleDriver` / `usbmmidd` / `Parsec\VDA`）并同步至 `AppStateSnapshot.vdd`（`YqVddState`）；「设置 › 常规」新增「虚拟显示器与无屏远控」卡片（`Key('settings_vdd_card')`），展示驱动就绪/未安装徽标与场景说明，提供「重新检测」（`Key('vdd_refresh_btn')`，`vdd_refresh`）与未安装时的「安装驱动」（`Key('vdd_install_btn')`，`vdd_install`：通过 `VDD_INSTALL_BUSY` 防重入并以 `symlink_metadata` 拒绝重解析点，检测到程序目录 `drivers\vdd\*.inf` 时经 UAC 调用 `pnputil.exe` 安装，未内置 `.inf` 时给出清晰开源 MttVDD 安装指引）。

---

## 免安装 `WebCodecs` 浏览器远控工作台、15 分钟限时只读分享与公网安全防线

在自建 `yq-server` 单二进制内直接内嵌零客户端浏览器 `WebCodecs` 远控与轻量终端工作台，打通 `AssistScreen` 一键生成可随时撤回的 15 分钟只读屏幕分享链接（`/s/<share_token>`），并全面收口公网多租户安全防线：

- **`yq-server` 免安装 `WebCodecs` 浏览器远控工作台（`GET /`）**：
  - **单二进制零构建依赖前端（`crates/yq-server/src/web/index.html`）**：支持账号登录拉取名下在线/离线设备墙、输入 9 位设备 ID + 验证码直连及内嵌轻量加密终端；前端采用浏览器原生 `WebCodecs` `VideoDecoder` 硬解 H.264 渲染至 `<canvas>`（非安全上下文自动展示清晰的 HTTPS / `localhost` 访问指引），配合 0ms CSS 硬件光标形态同步与 `requestAnimationFrame` 鼠标移动节流合并；HTML 响应附带 `CSP` / `X-Frame-Options: DENY` / `nosniff` / `no-store`，全篇采用 `createElement` + `textContent` 零 `innerHTML` 彻底阻断设备名与终端输出 XSS。
  - **有界鉴权 QUIC-to-Web 网关（`crates/yq-server/src/web_portal.rs`）**：服务端托管临时 `iroh::Endpoint` + `ControllerSession`（全局 `Semaphore(32)` 并发会话上限、`45s` 空闲超时自动回收、每订阅者 `mpsc(32)` 有界队列背压丢 P 帧自动重请求关键帧）；`/api/v1/web/sessions/{sid}/{stream,action,ping,close}` 全路径强制校验 32 字节随机 `Bearer` 会话密钥（SHA-256 摘要常量时间比对，防止跨 `sid` 越权窥屏），经二进制分块流实时下推 H.264 视频帧、光标状态、分辨率变更与终端输出。
- **15 分钟限时只读屏幕分享链接（`/s/<share_token>` 与 `AssistScreen` 一键生成/复制/撤回）**：
  - **纯内存有界 `ShareRegistry`、`VIEW` 硬隔离与即时吊销（`crates/yq-server/src/share_api.rs`, `crates/yq-ffi/src/share_host.rs`）**：被控端经 Ed25519 `Signed` 签名请求 `POST /api/v1/share`（FFI `{"op": "share_create", "ttlSecs": 900}`，默认 `900s` = 15 分钟、上限 `3600s`）创建 24 字节随机 `share_token`（纯内存 `ShareRegistry` 上限 `4,096` 条，一次性 `temp_code` 手动 `Debug` 脱敏且**绝不落盘 SQLite**），返回 `<server_url>/s/<share_token>`；访客浏览器打开 `GET /s/<share_token>` 免安装免登录直看实时画面、`仅观看演示` 徽标与 `MM:SS` 倒计时，网关底层硬传 `permission::VIEW` 且不建立输入通道（`input = None`），`/action` 接口对分享/只读会话前置硬拒 `403 Forbidden`；被控端点击撤回（`POST /api/v1/share/revoke`，校验 `owner_device_id` 防跨设备越权撤回，FFI `{"op": "share_revoke"}`）、关闭“允许远程协助”、客户端退出或 TTL 到期时，立即经 `watch` 广播踢断全部在途访客流。
  - **`AssistScreen` 本机限时网页分享交互**：本机被控卡片底部原位嵌入限时免安装网页分享区（映射 `YqState.share` / `YqShareLinkState`）：未激活时展示说明微字与「分享观看链接」按钮（`Key('assist_share_create_btn')`，`!allowRemote || share.busy` 自动禁用，未配置目录服务器时精确提示 `"请先在设置 › 网络配置目录服务器地址"`）；生效中渲染高亮胶囊卡片（`Key('assist_share_active_card')`），展示 `仅观看 · 剩余 X 分钟` 徽标、单行省略号 `shareUrl`、「复制链接」（`Key('assist_share_copy_btn')`，写入系统剪贴板并轻提示）与警示「撤回」（`Key('assist_share_revoke_btn')`），保持宽屏双主卡严格等高对齐与 `360x800` 窄屏零溢出。
- **公网多租户安全防线收口（环回保护 / 流式帧上限 / IPv6 `/64` 限流与中继准入）**：
  - **端口转发默认环回保护与断连零泄漏（`crates/yq-core/src/tunnel/port_forward.rs`）**：被控端默认经 `tokio::net::lookup_host` 解析目标地址并强制校验候选地址非空且**全部** `SocketAddr::ip().is_loopback()`，随后直连已校验 `SocketAddr` 切片（彻底阻断 `169.254.169.254` 云元数据、内网网段探测与 DNS 重绑定 TOCTOU SSRF；保留显式策略入口 `run_controlled_port_forward_with_policy`），且活跃双向隧道绑定 `stop_rx.changed()` + `session.wait_closed()` 确保会话关闭立即断流零泄漏。
  - **视频帧与 `YUV 4:4:4` 流式有界内存保护（`protocol/frame.rs`, `media/{recv,yuv444}.rs`）**：多层联动拦截 `payload_len > 16 MiB`（`MAX_VIDEO_FRAME_BYTES`）与越界宽高（`1..=8192`），接收端以 `64 KiB`（`VIDEO_PAYLOAD_STREAM_INIT_CAP`）起步流式按块扩容杜绝 16B 伪造帧头触发一次性百兆内存预分配；`yuv444.rs` 在分配帧缓冲前校验最小字节数并以 `validate_dirty_rect` + `seen_tiles` 拦截越界与重复脏块。
  - **IPv6 `/64` 前缀归一化限流与可选中继准入（`crates/yq-server/src/{auth,api,relay,main}.rs`）**：`RateLimitKey` 将 IPv4 按 `/32`、IPv4-mapped IPv6 还原 IPv4、原生 IPv6 按 `/64` 前缀归一化并施加 `<= 8,192` 条容量淘汰防 OOM，统一覆盖 `WrongCodeLimiter` 与 `/api/v1/lookup/{id}`、`/api/v1/devices/{id}` 每源限流；`yq-server` CLI 新增 `--restrict-relay`，开启后通过 `RestrictedRelayAccess` + RAII `EphemeralRelayKeyGuard` 仅放行已注册设备与活跃本机 Web 网关临时公钥接入内嵌中继。

---

## 原生通道契约（`com.yqdesk/video_texture`）

为保持 `pubspec.yaml` 零冗余第三方原生插件依赖，桌面原生能力统一收敛于 `com.yqdesk/video_texture` `MethodChannel`：

- `ensureTexture() -> int?`：向 Flutter 引擎注册 GPU 外部纹理（对接 4 槽 DXGI 共享句柄池）并返回 `textureId`。
- `disposeTexture()`：注销外部纹理并解绑 Rust 帧就绪回调。
- `setFullscreen({enabled: bool}) -> bool`：切换无边框独占显示器全屏。
- `pickFiles() -> List<String>`：在独立 STA 线程弹出系统原生多文件选择框（`IFileOpenDialog`），不阻塞 UI 线程。
- `setCursorLocked({locked: bool}) -> bool`：游戏相对鼠标模式下注册 Win32 `RAWINPUTDEVICE`（`WM_INPUT` C++ 层零跳直调 `yq_ffi_input_mouse_rel`）、配对隐藏系统光标并居中限制在客户区内，失焦/失活/掉线/`OnDestroy` 时自动幂等释放。
- `onCursorUnlocked()`（Native → Dart 回调）：窗口失焦或失活自动解除原生光标锁定时同步通知 Dart 层复位相对鼠标锁定态。
- `onFilesDropped(List<String> paths)`（Native → Dart 回调）：捕获系统文件/文件夹拖放并自动触发带 `mountClipboard: true` 的会话文件或 `YQDIR01` 目录归档上传（远端落盘/解包后自动挂载至被控端系统剪贴板）。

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
