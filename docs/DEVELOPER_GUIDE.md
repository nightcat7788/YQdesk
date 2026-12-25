# YQdesk 开发者架构与跨层接口手册

本手册面向参与 YQdesk 核心协议、平台硬件层、`yq-ffi` 桥接层与 Flutter 客户端研发的工程师与自动化 Agent，汇总当前生产代码的冻结接口契约与历史防坑守则。

---

## 1. Wire Protocol v2 协议规范（`crates/yq-core/src/protocol/`）

所有连接运行在 `iroh` (QUIC + TLS 1.3) 之上，按数据类型多路复用，彻底消除单个丢包阻塞整条远控会话的队头阻塞（Head-of-Line Blocking）：

### 1.1 QUIC 通道分工
- **双向控制流（Control Bi-Stream）**：承载握手（`Hello` / `Welcome` / `Features`）、挑战应答鉴权、心跳测距（`Ping`/`Pong`）、接收端统计（`ReceiverReport` / `StreamReport`）、发送端遥测（`SenderStats`）、多屏与画质切换、音频与静音控制、隐私屏开关及文件传输信令。格式为 `[u32 LE 长度 (≤ 64 KiB)][bincode 载荷]`。
- **输入单向流（Input Stream）**：可靠有序传递按键扫描码（AT Set-1 + `extended`）、鼠标点击、滚轮、文本块、`ReleaseAll` 与相对鼠标模式切换（`PointerMode` / `MouseRel`）。
- **高频鼠标移动不可靠报文（QUIC Datagram）**：固定 **17 字节**裸二进制：`[MOVE_MARKER=1 (1B)][seq u32 LE (4B)][t_ns u64 LE (8B)][x u16 LE (2B)][y u16 LE (2B)]`（坐标归一化至 `0..=65535`），不经 `bincode`，零排队延迟。
- **视频每帧独立单向流（`StreamKind::Video` / `StreamKind::VideoShard`）**：
  - 普通帧：1 字节流类型 + 27 字节固定小端 `FrameHeader` + 编码码流；接收端超过帧期限直接 `STOP_SENDING` 丢弃旧帧。
  - FEC 分片流：1 字节流类型 + 27 字节 `FrameHeader` + 12 字节 `ShardHeader` + RS 分片载荷，接收端集齐任意 `k` 片即刻还原整帧。
- **音频流（`StreamKind::Audio`）与文件流（`StreamKind::File`）**：文件流使用最低传输优先级（`priority::LOW`）开启 4 条并发单向流传输分块，绝不挤占视频与键鼠带宽。

### 1.2 特性协商位掩码（`features.rs`）
握手完成后双方立即互发 `ControlMessage::Features { flags }`，任何新协议动作必须先检查 `session.peer_features().has(FLAG)`：
- `FEATURE_FILE_TRANSFER = 1 << 0`：多流文件传输与远端目录浏览
- `FEATURE_AUDIO = 1 << 1`：Opus 桌面音频流与远端静音
- `FEATURE_MULTI_DISPLAY = 1 << 2`：多显示器枚举与热切换
- `FEATURE_FEC = 1 << 3`：Reed-Solomon 视频分片前向纠错
- `FEATURE_QUALITY_TIER = 1 << 4`：流畅 / 高清 / 原画三档实时切换
- `FEATURE_PRIVACY_MODE = 1 << 5`：被控端防采集安全隐私屏与状态同步
- `FEATURE_TERMINAL = 1 << 6`：加密远程命令行终端（PowerShell / CMD / Bash）与免桌面视频启停（`SetVideoPaused`）
- `FEATURE_WOL_RELAY = 1 << 7`：借由在线被控节点跨网段代发局域网 WOL 唤醒魔术包

> **协议演进铁律**：`ControlMessage` 枚举（`crates/yq-core/src/protocol/control.rs`）严格执行 **Append-Only（仅尾部追加）**。新增变体后必须同步更新手写 `Debug` 实现、`crates/yq-core/tests/protocol_compat.rs` 穷尽匹配表与 `parse_fuzz.rs`，且严禁改动 `crates/yq-core/tests/snapshots/*.bin` 既有快照文件。

---

## 2. 跨平台 `yq-ffi` C-ABI 与 JSON 契约（`crates/yq-ffi/`）

`yq-ffi` 同时产出 `cdylib`（`yq_ffi.dll` / `libyq_ffi.so` / `libyq_ffi.dylib`）与 `rlib`，所有导出符号均包裹 `std::panic::catch_unwind` 与空指针校验，零第三方 FFI 生成器依赖。

### 2.1 导出 C 函数清单
1. **生命周期与低频状态/命令通道**：
   - `yq_ffi_init(data_dir_utf8: *const c_char) -> i32`：幂等初始化后台多线程 Tokio 运行时、设备密钥、被控待机监听、目录心跳与 mDNS 广播（传 `NULL` 自动采用平台默认 `%LOCALAPPDATA%\YQdesk` 或 `YQDESK_DATA_DIR`）。
   - `yq_ffi_shutdown()`：有界超时（`≤ 3s`）优雅关闭活跃会话与后台任务。
   - `yq_ffi_get_state_json() -> *mut c_char`：返回完整 UI 状态快照 JSON（调用方须调 `yq_ffi_free_string` 释放）。
   - `yq_ffi_dispatch_json(cmd_json: *const c_char) -> *mut c_char`：派发 `{"op": "...", ...}` 命令并返回 `{"ok": bool, "message"?: string, ...}`。
   - `yq_ffi_free_string(ptr: *mut c_char)`：释放由 FFI 分配的返回字符串。
2. **高频低延迟键鼠通道（零 JSON 解析）**：
   - `yq_ffi_input_mouse_move(nx: f32, ny: f32)`
   - `yq_ffi_input_mouse_rel(dx: i32, dy: i32)`
   - `yq_ffi_input_mouse_button(button: u8, down: bool, nx: f32, ny: f32)`
   - `yq_ffi_input_wheel(dx_120: i32, dy_120: i32, nx: f32, ny: f32)`
   - `yq_ffi_input_key(scancode: u16, extended: bool, down: bool)`
   - `yq_ffi_input_release_all()`
3. **Windows D3D11 零拷贝纹理通道**：
   - `yq_ffi_set_frame_callback(cb: YqFrameReadyCallback, user_data: *mut c_void)`
   - `yq_ffi_acquire_dxgi_surface(out: *mut YqDxgiSurface) -> bool`
   - `yq_ffi_release_dxgi_surface(slot_id: u32, submitted_ns: u64)`

### 2.2 支持的 `yq_ffi_dispatch_json` 命令（`op`）
- **连接与被控授权**：`toggle_allow_remote`、`new_ticket`、`disconnect_all`、`prompt_answer`、`parse_share_text`、`connect`、`disconnect_session`、`pin_answer`
- **系统设置与安全**：`save_alias`、`save_network`、`set_lan_discovery`、`set_overlay_show`、`save_security`、`generate_password`、`change_password`、`untrust_device`、`service_install`、`service_uninstall`、`service_start`、`service_stop`、`service_sync`
- **会话实时控制**：`select_display`、`set_quality_tier` (`"smooth"|"hd"|"original"`)、`set_privacy_mode`、`set_relative_mouse`、`set_video_paused`、`set_touch_mode` (`"pointer"|"direct"`)、`set_mac_key_swap`、`set_audio`、`set_remote_mute`、`set_clipboard`、`send_shortcut`、`send_text`
- **加密远程终端与 WOL 唤醒**：`terminal_open`、`terminal_input`、`terminal_clear`、`terminal_close`、`wol_bind`、`wol_unbind`、`wol_wake`
- **账号与多设备绑定**：`account_register`、`account_login`、`account_logout`、`account_bind_local`、`account_unbind_local`、`account_unbind_device`、`account_rename_device`（同时兼容 `"cmd"` + camelCase 别名；`save_security` 扩展 `accountAutoTrust` / `accountRequirePassword`）
- **双向文件传输**：`file_browse_local`、`file_back_local`、`file_browse_remote`、`file_back_remote`、`file_mkdir_remote`、`file_send`、`file_pull`、`file_cancel`、`file_open_location`

---

## 3. Windows 零拷贝渲染与系统安全关键不变量

在修改媒体流水线、隐私屏或原生窗口代码时，**必须遵守以下四条已经过实战验证的工程不变量**（详见 `.agents/wiki/PITFALLS.md`）：

1. **进程内单实例 DLL 共享**：
   - `app_flutter/windows/runner/yq_video_texture.cpp` 通过运行时 `GetModuleHandleW(L"yq_ffi.dll")` 优先复用 Dart `DynamicLibrary.open` 已加载的模块句柄，确保 C++ 纹理注册器与 Dart 状态机访问同一份全局 `VideoSurfaceBridge` 三缓冲池，严禁静态链接生成两份隔离全局状态。
   - `FlutterDxgiPresenter`（`crates/yq-platform-windows/src/flutter_present.rs`）采用三缓冲 `DXGI_FORMAT_B8G8R8A8_UNORM` + `D3D11_RESOURCE_MISC_SHARED` 纹理槽；当 3 个槽位均被 Flutter 栅格线程持有未释放时自动分配溢出共享纹理，绝不覆写正在被合成器采样的显存。
2. **发送端管线重建必须联动接收端序号重置**：
   - 被控端在 `SelectDisplay` 或 `SetQualityTier` 时会停掉旧 `run_sender` 并启动新管线，新管线帧序号从 `seq = 0` 起算；主控端收到 `DisplaySwitched` 或实际发生档位变化的 `QualityTierApplied` 时，**必须同步重建 `run_receiver`**，否则 `recv.rs` 的 `seq <= last_decoded` 旧帧过滤会把 `0..=last_decoded` 的新帧全部丢弃导致画面冻结。
3. **隐私屏防盲锁与点击穿透**：
   - `crates/yq-platform-windows/src/privacy_curtain.rs` 创建的遮罩窗口必须同时具备 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT`，且必须在 `ShowWindow` 之前校验 `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` 与 `RegisterHotKey(Ctrl+Alt+P)` 均成功；任一失败必须立即销毁并返回错误，绝不让主控端看到黑屏或吞掉 `SendInput` 注入事件。
4. **Win32 `ClipCursor` 多重兜底释放**：
   - 开启游戏相对鼠标锁定时，除用户主动关闭外，C++ 层必须在 `WM_KILLFOCUS`、`WM_ACTIVATEAPP(FALSE)`、`WM_ACTIVATE(WA_INACTIVE)`、`OnDestroy` 中立即调用 `::ClipCursor(nullptr)`；Dart 层在检测到会话脱离 `connected`、`readOnly` 或按下紧急热键 `Ctrl+Alt+M` 时也必须无条件强制解锁。

---

## 4. 账号体系、多设备绑定与服务继承（`yq-server` / `yq-ffi` / `yq-service`）

1. **服务端账号路由与 SQLite Schema（`crates/yq-server/src/{db,auth,api,account_api}.rs`）**：
   - **SQLite 表与幂等迁移**：`accounts`（`username COLLATE NOCASE UNIQUE` + Argon2id `password_hash`）、`account_sessions`（仅存储 32B 随机 90 天令牌的 SHA-256 `token_hash` + `idx_account_sessions_account_id`），以及 `devices` 幂等 `ALTER TABLE` 增量列（`account_id`、`alias`、`wol_mac`、`wol_broadcast`、`bound_unix_ms` + `idx_devices_account_id`）。
   - **HTTP 路由（`/api/v1/account/*`）**：`POST /register`（`RegistrationGuard` + `argon2_permits`）、`POST /login`（`WrongCodeLimiter` + `argon2_permits`，未知用户名执行伪 Argon2id 返回常量 `401`）、`POST /logout`、`GET /devices`、`POST /devices/bind`、`POST /devices/{short_id}/unbind`、`POST /devices/{short_id}/meta`。
   - **多租户隔离**：`POST /api/v1/devices/challenge`（`ChallengeGuard`）支持凭有效 `X-YQ-Account` 或 `X-YQ-Reg` 注册新设备；一旦 `accounts` 非空，`GET /api/v1/devices` 严格按 `X-YQ-Account` 或 `signed.device.account_id` 隔离设备列表（零账号时保留旧单租户兼容）。
2. **同账号 Ed25519 互信、单机密码覆盖与云端同步（`crates/yq-ffi/src/account_host.rs`）**：
   - 仅当 `this_device_bound && account_auto_trust && !account_require_password && !auth_dual` 时，向 `account_peers.json` 中的同账号 Ed25519 `EndpointId` 授予 `permission::CONTROL` 免密互信；开启单机 `account_require_password` 或 `auth_dual` 时强制走密码挑战，退出登录、本地解绑或心跳检测到云端解绑时立即清空 `account_peers.json` 吊销权限。
   - `wol_bind` / `wol_unbind` / `account_rename_device` 同步云端 `alias`、`wol_mac` 与 `wol_broadcast`（`name` 优先取 `alias`，保留原始 `hostname`），心跳监督器将云端绑定变更回写本地 `settings.json`。
3. **`YQdeskService` 账号继承与防覆盖不变量（`crates/yq-service/src/acl.rs` / `crates/yq-ffi/src/{account_host,service_host}.rs`）**：
   - `SEEDED_CONFIG_FILES` 已纳入 `account.json` 与 `account_peers.json`，`service_install` / `service_sync` 自动将账号会话与互信对端同步至系统服务目录；`service_status.json` 仅暴露脱敏的 `accountUsername` 与 `accountBound` 字段。
   - GUI 登录或绑定本机**严禁调用 `publish`**，避免覆盖 `YQdeskService` 的 QUIC `EndpointAddr`；服务进程共用机器 `node.key` 并通过心跳独立同步 `account_peers.json`。

---

## 5. 代码体量与提交流程检查清单

每次提交前请逐项确认：
1. **单文件行数检查**：
   ```powershell
   Get-ChildItem crates -Recurse -Filter *.rs | ForEach-Object {
     $n = [System.IO.File]::ReadAllLines($_.FullName).Length
     if ($n -gt 2000) { Write-Error "$($_.FullName) 超出 2000 行红线: $n" }
   }
   ```
2. **Rust 全量门禁**：`powershell -ExecutionPolicy Bypass -File tools\check.ps1`
3. **Flutter 静态分析与测试**：在 `app_flutter/` 下运行 `flutter analyze`（0 issues）与 `flutter test`（全部通过）。
