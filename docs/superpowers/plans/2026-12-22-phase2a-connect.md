# 第 2 步计划 A：连接（yq-server、目录客户端、配对与授权、局域网发现、换网）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让连接不再依赖一段手工粘贴的票据：自托管 `yq-server`（注册分配 9 位短 ID、在线状态、地址簿、下发中继地址、内嵌 iroh 中继、SQLite、Docker 文件），`yq-core` 的目录客户端、密码验证码授权（Argon2id + 挑战应答 + 落盘限流）、可信设备名单、局域网 mDNS 发现进产品，被控端弹窗显示"谁在连、要什么、可勾选信任"，会话在网络切换里不断线也不重问授权，并给出 M1（换网保持率 ≥ 99%）与 M5（跨网络首帧中位数 ≤ 500 ms）的基准命令。

**Architecture:** 目录是一个 HTTP 服务（axum + SQLite），每个请求用节点私钥签名（挑战注册 + 签名头），它只回答"短 ID → 公钥、在不在、地址是什么"，媒体从不经过它。授权阶梯在被控端：可信设备名单直接放行 → 验证码（临时密码/访问密码）在已认证的 QUIC 会话里挑战应答（Argon2id 派生密钥 + HMAC-SHA256，限流计数落盘，重启不清零）→ 弹窗确认（可勾选"信任此设备"）。换网靠三层：QUIC 连接不绑 IP（iroh 的 keep-alive 5 s / 空闲 30 s 已在 `endpoint.rs`）、`PathEvent` 监控把"网络切换中"画成状态条而不是断开屏、会话守护进程在连接真断时重查地址重连，断开后 120 s 宽限窗口内的重连不再弹窗。

**Tech Stack:** 沿用计划 C 的栈（Rust stable MSVC、edition 2024、iroh 1.7、tokio、tracing、thiserror）。新增（全部已用 `cargo info` 核对版本与许可）：`argon2` 0.6.0（MIT OR Apache-2.0）、`hmac` 0.13.0（MIT OR Apache-2.0）、`sha2` 0.11.3（MIT OR Apache-2.0）、`reqwest` 0.13.5（MIT OR Apache-2.0，`json` + `rustls` 特性；`rustls` 走 aws-lc-rs——C 经 `cc` 编、无 CMake，本机已编过）、`mdns-sd` 0.23.1（Apache-2.0 OR MIT）、`axum` 0.8.9（MIT）、`rusqlite` 0.44.0（MIT，`bundled` 特性——捆绑的 SQLite 用 `cc` 走 MSVC 的 cl.exe 编译，**不需要 CMake**）、`iroh-relay` 1.7.0（MIT OR Apache-2.0，**`server` 特性**——非默认，需显式开启；已在锁文件里）、`qrcodegen` 1.8.0（MIT，yq-app-desktop）。没有 GPL/AGPL 依赖；`yq-core` 不新增任何界面、Windows 专属依赖（argon2/hmac/sha2/mdns-sd 纯 Rust；reqwest 的 aws-lc-rs 见上；四个目标的 `cargo check` 由 CI 证明，本机只验过 MSVC——见清单）。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。直接依据：8 节第 2 步行（出口条件 M1、M5、M3、M10——M3 与 M10 属计划 2B/2C）与"验证硬件的限制"段；2.1 的 M1、2.2 的 M5；7.0（一会话一主控端）、7.1（身份与配对）、7.2（iroh 传输：建连、换网、端口映射、IPv6、中继限码、局域网直连）、7.8（服务端）、7.9（安全）、7.10（界面）；10 节"服务端的接口细节、存储方式、部署文件留给实现者"。UI 的版式与用词依据 `.superpowers/sdd/2026-12-22-phase2-plan/ui-reference.md`（UU 远程参考）与 `ui-shell-brief.md`（外壳的属性与回调名）。

## Global Constraints

计划 A/B/C 的全局约束原样有效（工具链、最低系统、依赖许可、`yq-core` 不依赖界面与 Windows、clippy 零警告、单文件不超过 2000 行、`tracing` 不用 `println`（协议行 stdout 除外）、类型化错误、网络与解析路径无 `unwrap`、测试是交付物、验证不了的标"未验证"）。以下是本计划新增或改动的：

- **协议版本不变，仍是 2**；`ControlMessage` 只在末尾追加本计划列出的两个变体，不加字段、不改序号。旧对端（只认识前缀）跳过未知消息（`ControlReadError::Unknown`），本计划不引入任何可选特性开关（见"范围"的说明），`our_features()` 不加 2A 的位。
- **注释语言跟随文件**：`yq-core` 与 `yq-bench` 用英文（现有文件如此），`yq-app-desktop` 用中文（src 与 .slint 都是），`yq-platform-windows` 保持原样。本计划不触碰 `yq-platform-windows`。
- **机密纪律**：节点私钥、配对令牌、验证码（临时密码）、访问密码、 Argon2id 记录的 hash 永不进日志、永不 `#[derive(Debug)]`（手写 Debug 打 `<redacted>`）、永不进受版本控制的文件（全部落在数据目录）；密码不走命令行参数（进程列表可见），CLI 从 stdin 读；ticket 文本只走 stdout 协议行（既有约定）。
- **外壳已在**：UI 外壳在分支 `phase2-ui-shell`（工作树 `C:\YQwork\YQdesk\.worktrees\p2ui`，提交 `05f76e3`、`5b0aa63`），控制者在 2A 的应用任务（Task 9 起）开工前把它合入基分支。应用任务只往外壳的位子里填东西，不做任何版式改动；属性/回调名以实现为准，逐字使用——`MainWindow` 的 `ticket-qr`（`MainWindowHandle::set_ticket_qr`）、`minimize()`、`close-window()` 都已存在；控件用外壳自绘的 `Card`/`PrimaryButton`/`SecondaryButton`/`ToggleSwitch`/`StatusPill`/`NavRow`/`GroupHeader`/`HintBar`/`EyeIcon`/`PencilIcon` 与 `Theme` 色值，输入用 std-widgets 的 `LineEdit`/`CheckBox`。两处外壳修正按其语义来写：设备页的信息条「被控中 · 本机正在控制此电脑」跟随**选中设备**的 `controlled` 标志（这台设备正被本机控制）；窗口级 `being-controlled` 指**本机**正被别人控制，显示在远程协助页。
- **验证全部无头**：每条测试 `tokio::time::timeout` 兜底；性能界限只在 release 断言的写明；需要第二台机器、真实路由器、真实组播网络或 docker 的一律 `#[ignore]` 并入"留给正式测量的清单"。
- **服务器规模与边界**（设计 7.8）：个人与小团队自托管（几千台设备）；媒体不经服务器；服务器不验密码；不做遥测、不做账号。
- **部署明示**：本机没有 docker。`deploy/Dockerfile` 与 `deploy/docker-compose.yml` 写出后只做书面检查（读一遍、对一遍端口与路径），标"未验证"，第一次真实运行在"留给正式测量的清单"里。
- **数字的出处**：iroh 行为的事实全部引 1.7 源码（本文引用 `%USERPROFILE%\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\` 下的文件，下文简写 `REG`）；M1/M5 的门槛数字由 Task 14 的命令产生，进程内数字只作回归地板，真实跨网络的数字标"未验证"。

## Review Focus

设计隐含、但没有哪个任务的测试会顺带覆盖、最可能伤到使用者的六种情况。每行在拥有那段代码的任务里钉了测试。

1. **限流计数重启清零**——暴力试验证码的人只要让被控端重启就重置了计数（CrossDesk 的毛病，设计 7.1 点名）。应该发生的：失败计数与锁定期落盘（`auth_state.json`），重启后同一个来源继续被锁。Task 3 的 `a_locked_state_survives_a_reload`、Task 4 的 `a_locked_out_peer_is_rejected_without_a_challenge` 钉住它。
2. **截获的证明被重放**——密码证明若只绑密码不绑会话，抓一次包（或借一次合法会话记录）就能反复用。应该发生的：每次挑战有新鲜的服务端 nonce，证明绑定两端身份与两个 nonce，重放必败。Task 4 的 `a_replayed_proof_is_wrong` 钉住它。
3. **目录把短 ID 指到别人**——自托管服务器被改了映射（或注册时看错），主控端连到一台不认识的机器却毫无提示。应该发生的：短 ID 连接同样走 pin（TOFU 首连记键、变键告警拦停），票据路径已有的保护一字不少。残余风险在 pin 建立之前：一个冒充被控机的对端能收下证明并按 Argon2id 逐次离线猜测弱访问密码——所以访问密码至少 12 字符，或由应用生成 16 字符（Task 2 在核心里拒绝更短的，Task 11 的界面一句话讲明原因）。Task 5 的 `a_changed_key_through_the_directory_still_trips_the_pin_alert` 钉住它。
4. **验证码进了不该进的地方**——命令行参数、日志、磁盘明文、Debug 输出。应该发生的：stdin 读入、`<redacted>` Debug、磁盘只有 Argon2id 记录、临时验证码只在内存。Task 2 的 `the_record_debug_redacts_the_hash`、Task 5 的 `the_password_input_debug_redacts`、Task 9 的 `the_temp_code_is_never_written_to_disk` 钉住它。
5. **换网变成"已断开，点击重连"**——8 秒断流里界面弹了断开屏、或恢复后要重新授权。应该发生的：同一会话照旧（QUIC 层活着），状态条显示"网络切换中…"，恢复后帧继续；真断了时守护进程在 120 s 宽限内自动重连且不弹窗。Task 13 的 `an_eight_second_blackout_keeps_the_session_and_shows_no_disconnect`、`a_lost_connection_reconnects_within_the_grace_window_without_a_prompt` 钉住它。
6. **免密会话被无感重授权**——被控端弹窗只答了一次，之后同一来源换了个短 ID 再来。应该发生的：信任按节点公钥记，不看短 ID；公钥变了的"老朋友"走 pin 告警。Task 11 的 `trust_follows_the_node_key_not_the_short_id` 钉住它。
7. **注册码试错变成设备存在性探针**——拿一个错注册码挨个试公钥，从"注册成功/失败"就能数出服务器上有哪些设备。应该发生的：错码与未知公钥返回**同一个**错误（同一个状态码、同一个响应体），并对每个来源限制错码次数（服务器内存里的计数即可）；界面上"注册码不对"和"没有这台设备"也不区分。Task 7 的 `a_wrong_code_and_an_unknown_key_fail_identically`、`too_many_wrong_codes_locks_the_source` 钉住它。

## 范围

做的：

- `yq-server`（新 crate）：注册码注册（裁决 R-2A-4：`--registration-code` / `YQ_SERVER_REGISTRATION_CODE`，都没给就首跑生成、库里只存 Argon2id 哈希、明文只打印一次）——注册分配 9 位短 ID、绑定公钥；签名头鉴权；在线状态（30 s 心跳、90 s 在线窗）；地址簿（发布/查询 `EndpointAddr`）；设备列表；下发中继地址；内嵌 iroh 中继（`iroh-relay` 的 `Server`）；SQLite 存储（rusqlite bundled）；`deploy/Dockerfile` + `deploy/docker-compose.yml`（只做书面检查）。
- `yq-core` 新模块：`directory`（trait + HTTP 客户端 + 测试假件 + 签名头协议）、`auth`（Argon2id 记录、挑战应答证明、限流、宽限信任）、`settings`（settings.json / password.json / trusted_devices.json / auth_state.json 四个存储）、`discovery`（mDNS 宣告与浏览）。
- 协议：`ControlMessage` 末尾追加 `PasswordChallenge` / `PasswordProof` 两个变体（含快照与兼容测试）。
- 传输：被控端授权阶梯（`accept_controller_auth`，`AuthHooks`）；主控端按地址连接与验证码应答（`connect_controller_addr`）；会话守护（`supervise_sessions`）；`ControlledSession::path_kind`；`RelayOpt::Custom` 同时清掉 n0 的地址发现（自托管时地址只进自己的目录）。
- 应用（填外壳的位子）：本设备卡片（本设备ID、本设备验证码 + 显隐 + 复制并分享；`ticket-qr` 由外壳定义、本计划喂数）、远程伙伴设备（9 位 ID + 验证码 + 按 ID/IP/票据连接）、设置›安全（验证码连接/免密连接/双重验证、验证码更新三档、访问密码——至少 12 字符或一键生成 16 字符、可信设备名单）、设置›网络（服务器地址、注册码、局域网发现开关、中继与端口映射状态）、设置›本机信息（设备别名）、提示对话框的"信任此设备"复选框、串流窗口控制中心的「安全」行（已信任此设备 / 被控端身份）、串流窗口搬进主进程（裁决 R-2A-8）、设备页被控中信息条与本机被控状态接线。
- 换网：`PathEvent` 监控、会话守护与自动重连（宽限窗口免弹窗）、"网络切换中…"状态条、走中继的会话起步码率封顶（`RELAY_BITRATE_CAP_KBPS = 20_000`）。
- `yq-bench`：`directory` 场景（进程内：循环回程 HTTP 的 yq-server + 损伤链路 + 假上屏器），M1/M5 的命令与 `--check` 地板。
- 门禁：`tools/check.ps1`、`tools/check.sh` 各加 `yq-server` 一行。

不做的（不属于 2A）：

- 文件传输、音频、多显示器（计划 2B/2C；`StreamKind::File = 4`、`StreamKind::Audio = 5` 与相应 `FEATURE_*` 位是它们的）。
- 账号体系、设备分组、远控黑名单、IP 过滤、勿扰时段（参考里有，设计 3.1 不做；本计划的信任名单只按节点公钥）。
- 目录与中继的 TLS 终结（自托管部署用反向代理；客户端签名头与端到端加密不依赖它）。
- 手机端、浏览器控制端、多主控端同时连接。
- 端口映射的新实现：iroh 1.7 的 `PortmapperConfig` 默认就是 `Enabled{}`，同时支持 UPnP、PCP、NAT-PMP（`REG\iroh-1.7.0\src\endpoint.rs:851`、`portmapper.rs:20-33`）；本机默认端点早已开着它。本计划只写一条 `#[ignore]` 的真路由器检查进清单。
- IPv6 优先与并行拨号的新实现：iroh 的路径选择"按偏置 RTT 排序、IPv6 优先于 IPv4、中继作备份、粘滞"（`REG\iroh-1.7.0\src\endpoint.rs:888-891`），`Endpoint::connect` 并行尝试直连地址与中继、先到先用（`endpoint.rs:1127-1145`）。无需代码。
- 换网中把会话无缝搬进新 QUIC 连接（连接级迁移之外）：超出设计 7.2 的要求（10 s 内恢复会话必须还在），守护重连已覆盖。

**关于特性协商**：2A 不加 `FEATURE_*` 位。理由：验证码挑战只出现在"无票据令牌"的新连接里——旧构建只会拿票据令牌（不为零）走原握手，从不进入阶梯；目录、局域网发现、设置全是本地或 HTTP 层的事，不产生新的流种类。两个新 `ControlMessage` 变体按追加规则对旧对端不可见。

## 文件结构

```
Cargo.toml                              改（共享，逐行见下）：[workspace.dependencies] 加 9 行
crates/
  yq-core/
    Cargo.toml                          改：argon2、hmac、sha2、reqwest、mdns-sd
    src/lib.rs                          改：pub mod 行（auth、directory、discovery、settings）
    src/protocol/control.rs             改（共享，追加）：两个变体 + Debug 两臂
    src/auth/mod.rs                     新：re-export
    src/auth/password.rs                新：PasswordRecord、proof_key、compute_proof、verify_proof
    src/auth/rate_limit.rs              新：RateLimitConfig、RateLimiterState
    src/auth/grace.rs                   新：GraceTrust
    src/settings/mod.rs                 新：re-export
    src/settings/file.rs                新：write_replaced、SettingsError
    src/settings/stores.rs              新：SettingsStore、PasswordStoreFile、TrustedDevices、AuthStateFile
    src/directory/mod.rs                新：Directory trait、DirectoryError
    src/directory/proto.rs              新：请求/响应类型、签名头、verify_headers、NonceCache
    src/directory/http.rs               新：HttpDirectory（reqwest）
    src/directory/fake.rs               新：FakeDirectory
    src/discovery/mod.rs                新：LanDevice、announce、browse（mdns-sd，fake 可测）
    src/transport/controlled.rs         改：TicketTokens、AuthHooks、PasswordVerifier、accept_controller_auth(_within)、MAX_PASSWORD_ATTEMPTS、ControlledSession::path_kind
    src/transport/controller.rs         改：PasswordInput、connect_controller_addr(_within)、ConnectError::PasswordRequired、supervise_sessions、SessionEvent
    src/transport/endpoint.rs           改：RelayOpt::Custom 同时 clear_address_lookup
    tests/snapshots/{password_challenge_v1,password_proof_v1}.bin   新（快照）
    tests/auth_handshake.rs             新：阶梯与挑战应答的端到端
    tests/directory_roundtrip.rs        新：FakeDirectory 的行为契约
  yq-server/                            新 crate（全部新建）
    Cargo.toml
    src/main.rs                         CLI：--http --db --relay-http --relay-quic --public-host
    src/lib.rs                          run_api、ServerOpts、RunningServer
    src/api.rs                          axum 路由
    src/auth.rs                         签名头校验、挑战缓存、NonceCache 接线
    src/db.rs                           rusqlite：devices、presence、短 ID
    src/relay.rs                        spawn_relay（iroh-relay Server）
    deploy/Dockerfile                   新（只书面检查）
    deploy/docker-compose.yml           新（只书面检查）
    tests/api.rs                        新：HTTP 往返（HttpDirectory 打真服务器）
  yq-app-desktop/
    Cargo.toml                          改：qrcodegen
    src/paths.rs                        不改：四个存储文件与 node.key 同级，目录解析零改动
    src/controlled.rs                   改：外壳接线 + 验证码/信任/心跳/发现/守护的装配（含窗口级 being-controlled：本机被控）
    src/controller.rs                   改：拆出主进程可跑的 controller_flow（R-2A-8）、按 ID/局域网/票据连接、守护驱动、控制中心「安全」行的数据
    src/ui.rs                           改：跟随外壳既有 setter/on_*（含 set_ticket_qr）；不新增外壳属性
    src/lib.rs                          改：pub mod auth_ui、settings_ui 两行
    src/auth_ui.rs                      新：AuthHooks 装配（临时验证码 + 访问密码 + 限流 + 信任 + 宽限的 PasswordVerifier/trusted 组合）
    src/settings_ui.rs                  新：设置三个分区（安全/网络/本机信息）的读写装配
    ui/main_window.slint                不改版式：外壳已定义 ticket-qr 等全部位子；本计划只喂数据、填占位
    ui/settings_security.slint          改（外壳占位卡片填内容）：验证码连接/免密连接/双重验证、验证码更新、访问密码、可信设备
    ui/settings_network.slint           改（外壳占位卡片填内容）：服务器地址、注册码、局域网发现、中继与端口映射状态
    ui/settings_machine.slint           改（外壳组件增量）：设备别名的可编辑行（machine-alias + save-alias）
  yq-bench/
    Cargo.toml                          改：依赖 yq-server
    src/lib.rs                          改（共享，逐行见下）：Command 加 Directory 变体 + match 臂
    src/directory.rs                    新：进程内 directory 场景（M1/M5）
tests/  (yq-app-desktop/tests/)         新：auth_flow.rs（无头：阶梯与外壳装配的按钮流）
```

**本计划追加的 `ControlMessage` 变体**（合并时按 2A → 2B → 2C 的顺序接在 `Features { flags: u64 }` 之后，各计划的相对次序不变）：

```rust
/// 被控端 → 主控端：一次验证码挑战。salt 是验证码记录的 Argon2id 盐，
/// nonce 是本次会话新鲜的服务端随机数；证明绑定两者与两端身份。
PasswordChallenge { salt: [u8; 16], nonce: [u8; 32] },
/// 主控端 → 被控端：对上一条挑战的应答。client_nonce 由主控端新取，
/// proof = HMAC-SHA256(Argon2id(code, salt), domain || salt || nonce || client_nonce || 双方 id)。
PasswordProof { client_nonce: [u8; 16], proof: [u8; 32] },
```

**需要改动的共享文件**（表外文件的每一处改动，逐行报给控制者）：

- `Cargo.toml`（工作区）：`[workspace.dependencies]` 追加 9 行——`argon2 = "0.6"`、`hmac = "0.13"`、`sha2 = "0.11"`、`reqwest = { version = "0.13", default-features = false, features = ["json", "rustls"] }`、`mdns-sd = "0.23"`、`qrcodegen = "1.8"`、`axum = "0.8"`、`rusqlite = { version = "0.44", features = ["bundled"] }`、`iroh-relay = { version = "1.7", features = ["server"] }`（`server` 非默认特性：`iroh-relay` 的 `pub mod server` 挂在 `#[cfg(feature = "server")]` 后面（`REG\iroh-relay-1.7.0\src\lib.rs:41-42`），不开就解析不了 `Server`/`ServerConfig`）。不改其他任何行（`crates/*` 已使新 crate 成为成员；`Cargo.lock` 合并时重生成）。
- `crates/yq-core/src/protocol/control.rs`：只在 `ControlMessage` 枚举末尾追加上面两个变体；`impl Debug` 加两臂（字段不是机密——盐公开、nonce 一次性、证明单次有效——按 derive 的格式打印）；`CONTROL_MAX_LEN`、长度前缀、解码上界全部不动。不加字段、不重排。
- `crates/yq-core/src/lib.rs`：`pub mod auth;`、`pub mod directory;`、`pub mod discovery;`、`pub mod settings;` 四行。`protocol/mod.rs` 不动（`ControlMessage` 已 re-export，变体随之可见）。
- `crates/yq-core/tests/protocol_snapshots.rs`：`control_messages_match_their_snapshots` 的 `cases` 数组追加两个条目（`password_challenge_v1.bin`、`password_proof_v1.bin`），并保留一次性生成快照的临时测试（跑一次、删掉）。其余协议测试（`protocol_compat.rs`、`parse_fuzz.rs` 等）不动、现有快照文件不动。
- `crates/yq-bench/src/lib.rs`：`Command` 枚举加 `Directory(DirectoryArgs)` 变体 + `run_command` 加一个 match 臂，各一行。
- `tools/check.ps1`：两遍 clippy 的 `-p` 列表各加 `-p yq-server`；`cargo test --workspace` 已覆盖新 crate 的测试，不加步。
- `tools/check.sh`：加两步 `cargo clippy -p yq-server --all-targets -- -D warnings` 与 `cargo test -p yq-server`（axum + bundled SQLite 在三个系统都能编；Ubuntu runner 自带 gcc）。
- `.github/workflows/ci.yml` **不改**：`core` 作业跑 `check.sh`（已含 yq-server），`windows` 作业跑 `check.ps1`。给控制者的建议（不在本计划做）：`cross-target` 作业可加一行 `yq-server` 的 `cargo check`。
- 应用侧外壳文件（`ui/main_window.slint`、`ui/settings_*.slint`、`src/ui.rs`、`src/controlled.rs`、`src/controller.rs`）：只做增量填充（往外壳暴露的属性里喂数据、注册外壳暴露的回调、把设置组件的占位卡换成真实内容），不改版式、不改外壳定义的属性与回调名。`ticket-qr`、`minimize()`、`close-window()` 都是外壳定义并已实现的，本计划只使用。唯一的结构性增量：`ui/settings_machine.slint` 的别名可编辑行（`in-out property <string> machine-alias` + `callback save-alias()`），任务 10 给出确切形状。

## 并行分组

任务编号是写草稿时的编号，**不等于执行顺序**；本文档里的任务已经按执行顺序排好，从头到尾做就是对的。合并次序遵守简报：2A 最先，然后 2B、2C。前置：特性协商地基（`Features { flags }`）与 UI 外壳（`phase2-ui-shell`，提交 `05f76e3`、`5b0aa63`）在 Task 9 开工前由控制者合入基分支；Task 1–8 不依赖外壳，可先行。

- **Task 1 最先，单独做**：两个协议变体是一切授权路径的地基，只碰 `protocol/control.rs`（追加）和快照测试。
- Task 1 之后两条车道并行：**核心车道** Task 2（`auth/`，纯逻辑）→ Task 3（`settings/`，纯逻辑）→ Task 4（`controlled.rs` 的阶梯）→ Task 5（`controller.rs` 应答 + 端到端）；**服务端车道** Task 6（`directory/`）→ Task 7（yq-server API）→ Task 8（内嵌中继与部署文件）。Task 8 只依赖 iroh-relay 的事实，可与 Task 6/7 并行起稿，合并排在 7 之后。
- Task 2 与 Task 6 都新增 `sha2` 依赖：Task 6 在 Task 2 合入后开工（工作区依赖行只有一份）。
- 两条车道都合入后，应用任务**依次**做（它们共享 `controlled.rs`、`ui.rs` 和外壳文件）：Task 9（装配与卡片）→ Task 10（注册与按 ID 连接）→ Task 11（安全设置、信任与提示；**前置：外壳 Task S2 合入**——`center_items`/`CenterItem`/`CenterLeaf` 是 S2 的交付，`p2ui@5b0aa63` 只有 S1）→ Task 12（局域网发现）→ Task 13（换网守护与中继限码）。
- Task 13 的核心部分（`supervise_sessions`）只碰 `controller.rs`，可在 Task 5 之后、应用任务之前先行（标记为 13a）；应用接线（13b）随其余应用任务之后。Task 14 最后：它依赖 5、7、8、13a。

---

### Task 1: 协议：两个授权变体与快照

`ControlMessage` 的握手阶段需要一条"被控端考验证码"的通路。挑战应答的消息对（`PasswordChallenge`/`PasswordProof`）按追加规则接在枚举末尾；旧对端在票据模式下永远看不到它们（阶梯只在令牌为零/陌生时进入，见 Task 4），兼容性靠既有的 `Unknown` 跳过机制，不升级 `PROTOCOL_VERSION`。

**Files:**
- Modify（共享）: `crates/yq-core/src/protocol/control.rs`（枚举末尾追加两个变体 + `Debug` 两臂）
- Create: `crates/yq-core/tests/snapshots/password_challenge_v1.bin`、`crates/yq-core/tests/snapshots/password_proof_v1.bin`
- Modify（共享）: `crates/yq-core/tests/protocol_snapshots.rs`（`cases` 数组追加两行；临时生成测试）

**Interfaces:**
- Consumes: 既有 `encode_control`/`decode_control`、`CONTROL_MAX_LEN`、手写 `Debug`。
- Produces: `ControlMessage::PasswordChallenge { salt: [u8; 16], nonce: [u8; 32] }`、`ControlMessage::PasswordProof { client_nonce: [u8; 16], proof: [u8; 32] }`——后续所有任务只用这两个形状。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/protocol_snapshots.rs`：`cases` 数组（类型 `[(&str, ControlMessage); N]`）在末尾追加两条，数组长度改成"现有条目数 + 2"（地基的 `Features` 快照若已在数组里，按它之后的次序追加）：

```rust
// 变体的字节随追加次序而定：合并后以第一次快照运行为准，此后冻结。
(
    "password_challenge_v1.bin",
    ControlMessage::PasswordChallenge {
        salt: [1; 16],
        nonce: [2; 32],
    },
),
(
    "password_proof_v1.bin",
    ControlMessage::PasswordProof {
        client_nonce: [3; 16],
        proof: [4; 32],
    },
),
```

同文件加一个临时测试（生成快照后删除；`encode_control` 的返回字节写进两个 `.bin` 文件）：

```rust
#[test]
fn dump_new_snapshots_once() {
    for (name, msg) in [("password_challenge_v1.bin", /*同上的挑战*/), ("password_proof_v1.bin", /*同上的应答*/)] {
        std::fs::write(snapshot_path(name), encode_control(&msg).unwrap()).unwrap();
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test protocol_snapshots`
Expected: 编译失败——`PasswordChallenge`/`PasswordProof` 不是 `ControlMessage` 的变体（枚举还没加）。

- [ ] **Step 3: 实现变体**

`control.rs`：枚举末尾（地基已合入——`Features { flags: u64 }` 在 `987894a` 是最后一个变体——本计划的两条接在它之后）追加两个变体，各带一句文档注释（盐是记录的 Argon2id 盐、nonce 单次新鲜；证明绑定两端身份）；`impl Debug` 加两臂，格式与 derive 一致（`debug_struct("PasswordChallenge").field("salt", ..).field("nonce", ..)`）。长度前缀、`CONTROL_MAX_LEN`、`decode_control`/`read_control` 一概不动。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test protocol_snapshots && cargo test -p yq-core --test protocol_compat`
Expected: PASS（旧快照文件逐字节不变；`protocol_compat` 的前缀跳过用例不受追加影响）。删除 Step 1 的临时生成测试再跑一遍确认。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Commit: `feat(protocol): password challenge and proof control messages`

### Task 2: 核心认证：Argon2id 记录、挑战应答证明、限流与宽限信任

纯逻辑，无 I/O。三个文件构成 Task 4/5/9/11 全部要用的数学与状态。Argon2id 参数取 RFC 9106 的第二推荐（m=19456 KiB、t=2、p=1、输出 32 字节）：一次派生在本机几十毫秒，对 M5 的 500 ms 预算安全（Task 14 的基准会量到）。证明输入绑定两端节点身份，防"借另一台被控端的会话重放"。

**Files:**
- Create: `crates/yq-core/src/auth/mod.rs`、`crates/yq-core/src/auth/password.rs`、`crates/yq-core/src/auth/rate_limit.rs`、`crates/yq-core/src/auth/grace.rs`
- Modify: `crates/yq-core/src/lib.rs`（`pub mod auth;`）
- Modify: `Cargo.toml`（工作区 3 行：argon2、hmac、sha2）、`crates/yq-core/Cargo.toml`（3 个 workspace 依赖）

**Interfaces:**
- Consumes: `iroh::EndpointId`（`serde_json::to_string` 的 JSON 形式作为身份字符串，与 `PinStore`/pin 标签一致）、`getrandom`。
- Produces（`yq_core::auth`）:

```rust
// password.rs —— 英文注释
pub const PROOF_DOMAIN: &[u8] = b"yqdesk-auth1";
pub fn argon2_params() -> argon2::Params;  // m=19456, t=2, p=1, output 32
/// 手写 Debug：hash 打 <redacted>。serde 只由 settings 存储使用（Task 3）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordRecord { pub salt: [u8; 16], pub hash: [u8; 32] }
impl PasswordRecord {
    /// 随机 16 字节盐 + Argon2id(password, salt)。临时验证码用这条（长度策略归 UI）。
    pub fn new(password: &str) -> Result<PasswordRecord, AuthError>;
    /// 访问密码专用：不足 FIXED_PASSWORD_MIN_LEN 拒绝（AuthError::TooShort）。
    /// 弱访问密码会在冒充的机器上被离线逐次猜出（裁决 R-2A-6）。
    pub fn new_fixed(password: &str) -> Result<PasswordRecord, AuthError>;
    /// 设置密码时的本地自检（不用于在线路径）。
    pub fn verify(&self, password: &str) -> bool;
}
/// 访问密码的最短长度（裁决 R-2A-6）：12。
pub const FIXED_PASSWORD_MIN_LEN: usize = 12;
/// Argon2id(code, salt) —— 主控端每次挑战现算。
pub fn proof_key(code: &str, salt: &[u8; 16]) -> Result<[u8; 32], AuthError>;
/// HMAC-SHA256(key, PROOF_DOMAIN || salt || server_nonce || client_nonce
///             || controller_id_json || controlled_id_json)
pub fn compute_proof(key: &[u8; 32], salt: &[u8; 16], server_nonce: &[u8; 32],
                     client_nonce: &[u8; 16], controller: &EndpointId,
                     controlled: &EndpointId) -> [u8; 32];
/// 常数时间比较 compute_proof(key, ...) 与 proof。
pub fn verify_proof(key: &[u8; 32], salt: &[u8; 16], server_nonce: &[u8; 32],
                    client_nonce: &[u8; 16], controller: &EndpointId,
                    controlled: &EndpointId, proof: &[u8; 32]) -> bool;
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("argon2: {0}")] Argon(String),
    #[error("random source: {0}")] Random(getrandom::Error),
    #[error("password must be at least {FIXED_PASSWORD_MIN_LEN} characters")]
    TooShort,
}

// rate_limit.rs
#[derive(Clone, Copy, Debug)]
pub struct RateLimitConfig { pub max_attempts: u32, pub window: Duration,
                             pub base_lockout: Duration, pub max_lockout: Duration }
impl Default for RateLimitConfig { /* 5 次 / 10 min / 30 s 起、翻倍、封顶 15 min */ }
/// serde 形状由 Task 3 的 AuthStateFile 落盘；键是节点 id 的 JSON 字符串。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FailureEntry { pub count: u32, pub first_unix_ms: u64, pub locked_until_unix_ms: u64 }
#[derive(Default)]
pub struct RateLimiterState { /* entries: BTreeMap<String, FailureEntry> + config */ }
impl RateLimiterState {
    pub fn new(config: RateLimitConfig) -> Self;
    /// Err(剩余锁定毫秒) = 拒绝；Ok = 可尝试。窗口内的失败数清点、锁定期判定都在这里。
    pub fn check(&self, remote: &str, now_unix_ms: u64) -> Result<(), u64>;
    /// 记一次失败，返回新触发的锁定毫秒（0 = 未触发锁定）。
    pub fn record_failure(&mut self, remote: &str, now_unix_ms: u64) -> u64;
    pub fn record_success(&mut self, remote: &str, now_unix_ms: u64);
    pub fn snapshot(&self) -> BTreeMap<String, FailureEntry>;
    pub fn restore(entries: BTreeMap<String, FailureEntry>, config: RateLimitConfig) -> Self;
}

// grace.rs —— 会话宽限：断线后 120 s 内的自动重连免弹窗（Task 13）。
pub struct GraceTrust { /* entries: Mutex<HashMap<String, (u8, Instant)>> */ }
impl GraceTrust {
    pub fn new() -> Self;
    pub fn remember(&self, remote: &EndpointId, granted: u8, ttl: Duration);
    /// 过期条目顺带清除；`None` = 宽限外。
    pub fn granted(&self, remote: &EndpointId) -> Option<u8>;
}
```

- [ ] **Step 1: 写失败的测试**（各模块 `#[cfg(test)] mod tests`，全可 `start_paused`）

`password.rs`：`a_record_verifies_its_password_and_rejects_others`；`the_proof_matches_only_the_right_inputs`（改 salt/nonce/任一 id 各断言 `verify_proof` 为 false）；`the_record_debug_redacts_the_hash`（`format!("{record:?}")` 不含 hash 的任何字节、含 `<redacted>`）；`a_fixed_password_below_twelve_is_refused`（`new_fixed` 对 11 字符返回 `TooShort`、对 12 字符成功；`new` 不做长度检查——临时验证码是 8 字符）。

`rate_limit.rs`（`now_unix_ms` 注入，无真实时钟）：`five_failures_within_the_window_then_lockout`（第 5 次 `record_failure` 返回 30_000）；`the_lockout_doubles_and_caps_at_fifteen_minutes`（连续触发到 ≥900_000 后不再涨）；`a_success_clears_the_count`；`an_old_failure_leaves_the_window`（`window` 之后 check 为 Ok）。

`grace.rs`：`a_remembered_peer_is_granted_within_the_ttl_and_gone_after`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --lib auth`
Expected: 编译失败（模块不存在）。

- [ ] **Step 3: 实现三个文件与 `auth/mod.rs` 的 re-export**

argon2 crate 的 `Params::new(19456, 2, 1, Some(32))`；hmac/sha2 组成 `Hmac<Sha256>`；常数时间比较用 `hmac::digest` 的 `verify_slice` 语义（或 `subtle` 等价物，hmac crate 已带）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --lib auth`
Expected: PASS（10 条全绿）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(core): argon2 password records, challenge proofs, rate limiting, grace trust`

### Task 3: 核心设置存储：四个 JSON 文件

数据目录下的四份状态（简报把文件格式与位置留给本计划，已记入 notes）：`settings.json`（服务器地址、别名、短 ID 缓存、局域网发现开关）、`password.json`（访问密码的 Argon2id 记录与验证码刷新策略——**只存记录，永不存明文**；临时验证码不落盘，见 Task 9）、`trusted_devices.json`（可信设备名单）、`auth_state.json`（限流计数，重启不清零——Review Focus 1）。写入全部走"临时文件 + 刷盘 + 改名"（与 `dpapi.rs` 里自由函数 `write_replaced` 同一形状——N1）。

**Files:**
- Create: `crates/yq-core/src/settings/mod.rs`、`crates/yq-core/src/settings/file.rs`、`crates/yq-core/src/settings/stores.rs`
- Modify: `crates/yq-core/src/lib.rs`（`pub mod settings;`）

**Interfaces:**
- Consumes: Task 2 的 `PasswordRecord`（serde 形状）、`FailureEntry`。
- Produces（`yq_core::settings`）:

```rust
pub enum SettingsError { Io(std::io::Error), Corrupt(String) }  // thiserror
/// 写临时文件、flush 到盘、改名覆盖：磁盘上永远只有完整的新旧版本之一。
pub fn write_replaced(path: &Path, bytes: &[u8]) -> Result<(), SettingsError>;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum CodeRefresh { Never, Daily, AfterSession }   // 默认 AfterSession
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SettingsFile {
    pub server_url: String,          // "" = 未配置（票据/局域网仍然可用）
    pub registration_code: String,   // 注册码，与 server_url 同存；注释：低价值机密，明文可接受——
                                     // 泄露的最坏结果是别人注册进这台私有服务器（裁决 R-2A-4 之后有注册码挡着）
    pub device_alias: String,        // "" = 用主机名
    pub short_id: Option<String>,    // 9 位；注册成功后缓存
    pub lan_discovery: bool,
}
impl Default for SettingsFile { /* server_url ""、alias ""、short_id None、lan_discovery true */ }
pub struct SettingsStore { /* path */ }
impl SettingsStore {
    pub fn open(dir: &Path) -> Result<Self, SettingsError>;      // 缺文件 = 默认值
    pub fn load(&self) -> Result<SettingsFile, SettingsError>;
    pub fn save(&self, s: &SettingsFile) -> Result<(), SettingsError>;
}
pub struct PasswordStoreFile { /* path */ }
#[derive(Serialize, Deserialize, Default)]
pub struct PasswordFile {
    pub fixed: Option<PasswordRecord>,  // 访问密码的记录；None = 未设置
    pub refresh: Option<CodeRefresh>,   // 覆盖 settings 里的策略（单一事实源在 password.json）
}
impl PasswordStoreFile {
    pub fn open(dir: &Path) -> Result<Self, SettingsError>;
    pub fn load(&self) -> Result<PasswordFile, SettingsError>;
    pub fn save(&self, f: &PasswordFile) -> Result<(), SettingsError>;
}
pub struct TrustedDevices { /* path */ }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TrustedEntry { pub permission: u8, pub name: String, pub added_unix_ms: u64 }
impl TrustedDevices {
    pub fn open(dir: &Path) -> Result<Self, SettingsError>;
    /// (节点 id JSON 字符串, 条目) 的列表，按加入次序。
    pub fn list(&self) -> Result<Vec<(String, TrustedEntry)>, SettingsError>;
    pub fn grant(&self, node: &iroh::EndpointId, permission: u8, name: &str) -> Result<(), SettingsError>;
    pub fn revoke(&self, node_json: &str) -> Result<(), SettingsError>;
    pub fn permission_of(&self, node: &iroh::EndpointId) -> Result<Option<u8>, SettingsError>;
}
pub struct AuthStateFile { /* path */ }
impl AuthStateFile {
    pub fn open(dir: &Path) -> Result<Self, SettingsError>;
    pub fn load(&self) -> Result<BTreeMap<String, FailureEntry>, SettingsError>;  // 缺文件 = 空
    pub fn save(&self, entries: &BTreeMap<String, FailureEntry>) -> Result<(), SettingsError>;
}
```

- [ ] **Step 1: 写失败的测试**（`stores.rs` 的 `#[cfg(test)]`，`tempfile` 临时目录）

`round_trip_for_every_store`（四个存储各存/读一轮，值逐字段相等）；`a_missing_file_means_defaults`（`SettingsFile::default()`、空 `PasswordFile`、空表）；`a_corrupt_file_is_reported`（写垃圾字节 → `Corrupt`）；`grant_then_revoke_updates_the_list`；`a_locked_state_survives_a_reload`（存入一条 `locked_until` 在未来的 `FailureEntry`，重新 `load` 后 `RateLimiterState::restore(...).check(...)` 仍 `Err`——Review Focus 1 的钉子）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --lib settings`
Expected: 编译失败。

- [ ] **Step 3: 实现**

`file.rs` 先行（`write_replaced` 逐字对照 `dpapi.rs` 里自由函数 `write_replaced` 的实现——它不是 `DpapiFileStore` 的方法，含改名失败清 `.tmp` 的分支），四个存储各自 `read → modify → serde_json → write_replaced`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --lib settings`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Commit: `feat(core): json stores for settings, password record, trusted devices, auth state`

### Task 4: 被控端授权阶梯：AuthHooks 与 accept_controller_auth

设计 7.9 的三条授权路（弹窗、验证码、可信名单）落进被控端握手。阶梯在 codec 校验之后：**可信名单 → 有效票据令牌 → 验证码挑战 → 弹窗**。可信任名单放行不发 `Authorizing`（老朋友秒连，对 M5 有利）；有效票据令牌（扫码配对）直接进弹窗——令牌证明的是"拿到过配对密钥"，权限仍由人定，不需要再考验证码；验证码路径的挑战在握手的同一条双向流上走（最多 `MAX_PASSWORD_ATTEMPTS = 3` 次，每次新 salt/nonce）；都未命中才 `Authorizing` + 弹窗。旧的 `accept_controller*` 入口行为逐字节不变（令牌不符仍 `BadToken` 拒绝），阶梯只从新入口进入——现有测试零改动。

**Files:**
- Modify: `crates/yq-core/src/transport/controlled.rs`
- Create: `crates/yq-core/tests/auth_handshake.rs`（Task 5 一起补端到端；本任务先放"裸对端"测试）

**Interfaces:**
- Consumes: Task 1 的两个变体、Task 2 的 `GraceTrust`（调用方组合进 `trusted`）、`getrandom`（挑战的 nonce）。
- Produces（`yq_core::transport::controlled`）:

```rust
/// 每条连接最多答 3 次挑战（三次机会覆盖"临时验证码 + 访问密码"的两次盐与一次手误）。
pub const MAX_PASSWORD_ATTEMPTS: u32 = 3;
/// 目录/局域网/短 ID 流的 Hello 令牌：全零表示"没有票据"。
pub const ZERO_TOKEN: [u8; 32] = [0u8; 32];

/// 本进程签发的票据令牌（应用在每次换票时 insert；含过期时刻）。
#[derive(Clone, Default)]
pub struct TicketTokens { /* Arc<Mutex<Vec<([u8; 32], u64)>>> */ }
impl TicketTokens {
    pub fn insert(&self, token: [u8; 32], expires_unix_ms: u64);
    /// 顺手剪掉过期项；全零令牌恒为 false。
    pub fn valid(&self, token: &[u8; 32], now_unix_ms: u64) -> bool;
}

pub enum PasswordAttemptError { Wrong, Locked(u64 /*retry_after_ms*/), Internal(String) }
pub trait PasswordVerifier: Send + Sync {
    /// 下一次挑战的盐；None = 未配置任何验证码（跳过挑战直接弹窗）。
    fn challenge_salt(&self) -> Option<[u8; 16]>;
    /// 一次尝试；限流与计数持久化在实现里（Task 9 的装配）。
    fn verify(&self, remote: &EndpointId, server_nonce: &[u8; 32],
              client_nonce: &[u8; 16], proof: &[u8; 32]) -> Result<(), PasswordAttemptError>;
}
pub struct AuthHooks {
    /// 可信名单 + 会话宽限的组合由调用方给出；Some(权限) = 免提示放行。
    pub trusted: std::sync::Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync>,
    pub password: Option<std::sync::Arc<dyn PasswordVerifier>>,
    /// 与既有 Authorizer 同型（boxed FnOnce(ConnectRequest) -> Future<Decision>）。
    pub prompt: Option<crate::transport::controlled::AuthorizerBoxed>,
}
pub async fn accept_controller_auth(
    node: &NodeEndpoint, offer: VideoOffer, busy: bool,
    tokens: TicketTokens, hooks: AuthHooks,
    // 与地基合入后的 `accept_controller_within` 同型：`Welcome` 之后宣告的
    // 特性位。产品装配传 `our_features()`（2A 不加位，值恒为 0），测试传选定的 flags。
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError>;
pub async fn accept_controller_auth_within(
    node: &NodeEndpoint, offer: VideoOffer, busy: bool,
    tokens: TicketTokens, hooks: AuthHooks,
    handshake_timeout: Duration, authorize_timeout: Duration,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError>;
```

（`AuthorizerBoxed` = 既有 `Authorizer` 类型的 re-export 命名；如该类型已 `pub(crate)`，把它升为 `pub`，一行改动。）

- [ ] **Step 1: 写失败的测试**（`tests/auth_handshake.rs`，回环端点 + 裸对端手动说话，样式照 `controller.rs` 的 `loopback_pair`；所有入口调用带选定的 `announce_features`——多数用例传 0，一条传自定义 flags 断言对端 `peer_features()` 读到它，证明参数接通）

- `a_trusted_peer_is_welcomed_without_prompt_or_challenge`：`trusted` 返回 `Some(permission::CONTROL)`；裸对端发 `Hello{token: ZERO_TOKEN,..}`，下一收到的消息是 `Welcome`（不是 `Authorizing`），granted = CONTROL。
- `a_correct_proof_is_welcomed`：`password` 挑战盐 `[7;16]`，对端收到 `PasswordChallenge` 后用 `compute_proof` 算对（两端 id 从连接取），发 `PasswordProof` → `Welcome`，granted = min(requested, CONTROL)；申请 VIEW 的会话 granted 仍是 VIEW（钳制与今日一致）。
- `a_wrong_proof_gets_three_challenges_then_reject`：对端三次各答一个错值 → 第三个错值之后收到 `Reject{Unauthorized}`，且收到的 `PasswordChallenge` 总数恰为 3。
- `a_replayed_proof_is_wrong`：第一次会话答对后记录 proof 与 nonce；新连接（新 nonce）重放同一 proof → `Reject{Unauthorized}`（Review Focus 2）。
- `a_locked_out_peer_is_rejected_without_a_challenge`：本测试的 `verify` 恒 `Err(PasswordAttemptError::Locked(30_000))`；对端发 `Hello` 后第一封回信是 `Reject{Unauthorized}`，一条 `PasswordChallenge` 都没有（Review Focus 1 的行为面）。
- `a_valid_ticket_token_skips_the_password`：`tokens` 里插入 `[42;32]`，对端发 `Hello{token:[42;32]}` → 直接进弹窗路径（`Authorizing`，提示回调被调）——票据证明的是配对，权限仍由人定。
- `an_expired_or_unknown_token_goes_to_the_ladder`：陌生令牌不拒（不再有 `BadToken`），进入挑战路径。
- 所有测试 `tokio::time::timeout(Duration::from_secs(5), ..)` 兜底。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test auth_handshake`
Expected: 编译失败（`accept_controller_auth` 不存在）。

- [ ] **Step 3: 实现**

`accept_inner` 增加一条 `auth: Option<&AuthCtx>` 参数（`AuthCtx = (TicketTokens, AuthHooks, announce_features: u64)`；旧入口传 `None`，`hello_verdict` 在 `None` 时保持今日逐字节行为——`BadToken` 拒绝原样）。`Some` 时 codec 通过后走 `auth_ladder`：trusted 闭包命中 → 钳制 granted（复用现有钳制代码）→ `Welcome`（随后 `announce_features` 照地基的路径发出）；`tokens.valid(Hello 令牌)` 为真 → 既有 `Authorizing` + prompt 路径（票据不考验证码）；`password` 的 `challenge_salt()` 为 `Some(salt)` → 取 32 字节 nonce、写 `PasswordChallenge`、循环读消息（跳过 `Unknown` ≤ 3，同 `MAX_UNKNOWN_HELLOS` 风格）直到 `PasswordProof` → `hooks.password.verify(...)`（`Ok` → granted = min(requested, CONTROL) → `Welcome`；`Err(Wrong)` → 次数未满再来一轮、满了 `reply_and_close(Reject{Unauthorized})`；`Err(Locked)` → 立即 `Reject{Unauthorized}`；`Err(Internal)` → 同 Wrong 计数）；`challenge_salt() == None` 或无 password → 既有 `Authorizing` + prompt 路径。挑战/证明的读循环在 `accept_inner` 既有的 `handshake_timeout` 界内（`auth_ladder` 由 `hello_verdict` 的 Accept 分支内调用，超出界即按现有超时路径关连接）；只有 trusted 放行与票据/无验证码的 `Authorizing`+prompt 臂沿既有代码走出该界，由 `authorize_timeout` 管住。`hello_verdict` 的 `Some(auth)` 分支不再拒 `BadToken`：`token` 原样传给阶梯上下文。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test auth_handshake && cargo test -p yq-core --test controlled_session`
Expected: 两处 PASS（`controlled_session.rs` 的既有断言原样绿——旧入口行为未变）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(transport): authorization ladder with trusted list, password challenge, prompt`

### Task 5: 主控端：按地址连接、验证码应答与目录流的 pin

目录/局域网/短 ID 连接没有票据：`connect_controller_addr` 直接拨 `EndpointAddr`（Hello 令牌 = `ZERO_TOKEN`），收到 `PasswordChallenge` 时用 `PasswordInput`（手写 Debug 的验证码载体，永不 `println`/log）现算 Argon2id + HMAC 回 `PasswordProof`；没带验证码被挑战 → `ConnectError::PasswordRequired`（应用据此提示用户补验证码再连）。pin 保护一字不少地继承：`pins` 传入时首连 TOFU、变键 `IdentityChanged`——目录指向错了机器时拦停（Review Focus 3）。

**Files:**
- Modify: `crates/yq-core/src/transport/controller.rs`、`crates/yq-core/src/transport/endpoint.rs`（`RelayOpt::Custom` 同时 `clear_address_lookup()`——自托管时地址只进自己的目录，不进 n0 的 pkarr/DNS）
- Modify: `crates/yq-core/tests/auth_handshake.rs`（追加端到端用例）、`crates/yq-core/src/transport/endpoint.rs` 的 `#[cfg(test)]`（一条配置测试）

**Interfaces:**
- Consumes: Task 1 变体、Task 2 的 `proof_key`/`compute_proof`、Task 4 的 `ZERO_TOKEN`、既有 `PinStore`/`PinCheck`。
- Produces（`yq_core::transport::controller`）:

```rust
/// 验证码的载体。手写 Debug 打 <redacted>；不实现 Display；不经日志。
pub struct PasswordInput(/* String */);
impl PasswordInput {
    pub fn new(code: String) -> Self;
    pub fn expose(&self) -> &str;
}
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /* 既有变体原样 */
    #[error("the remote requires a verification code")]
    PasswordRequired,   // 新增
}
/// 目录/局域网/短 ID 连接：无票据、无过期检查。`announce_features: u64` 与地基
/// 合入后的 `connect_controller_within` 同型（产品装配传 `our_features()`，
/// 测试传选定的 flags）。`password` 为 None 而对端挑战时以
/// `ConnectError::PasswordRequired` 收场；对端给 `Authorizing` 时回调照旧。
/// pin 语义与票据路径一致。
pub async fn connect_controller_addr(
    node: &NodeEndpoint, addr: &EndpointAddr, caps: Capabilities, permission: u8,
    pins: Option<(&PinStore, &str)>, password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send, announce_features: u64,
) -> Result<ControllerSession, ConnectError>;
pub async fn connect_controller_addr_within(/* 同上 + connect_timeout, authorize_timeout, announce_features */)
    -> Result<ControllerSession, ConnectError>;
```

- [ ] **Step 1: 写失败的测试**（`tests/auth_handshake.rs` 追加；受控端用 Task 4 的 `accept_controller_auth`，主控端用新入口；`announce_features` 两端都传选定的值，一条用例断言对端读到）

- `a_password_connect_through_the_ladder_grants_control`：受控端配 `PasswordRecord::new("82531496")` 的验证器；主控端带 `PasswordInput::new("82531496".into())` → 会话建立、granted = CONTROL、提示回调未被调。
- `a_missing_password_ends_in_password_required`：主控端 `password: None`，受控端配了验证码 → `Err(ConnectError::PasswordRequired)`，连接被主动关闭（受控端读到流关闭）。
- `a_wrong_password_is_rejected_as_unauthorized` → `Err(Rejected(Unauthorized))`。
- `a_changed_key_through_the_directory_still_trips_the_pin_alert`：第一次连接（pin 记键）成功；换受控端密钥重建端点后用同一地址标签再连 → `Err(ConnectError::IdentityChanged{..})`，且 `PinStore` 未被改写（Review Focus 3）。
- `a_first_visit_is_pinned_toFU`：首连成功后 `PinStore::check` 为 `Known`。
- `the_password_input_debug_redacts`：`format!("{input:?}")` 不含验证码内容、含 `<redacted>`（Review Focus 4 的核心之一）。
- `a_custom_relay_clears_the_n0_lookup`（`endpoint.rs` 的模块测试，不连网）：断言 `build_endpoint` 对 `RelayOpt::Custom` 的 builder 配置里地址发现为空——以 `EndpointConfig` 走到 `RelayOpt::Custom` 分支后 builder 的 lookup 集合为空为可观察结果（如需端点起在线，用 `#[cfg(test)]` 现有的回环绑定形态；不起网则直接测分支选择函数）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test auth_handshake`
Expected: 新用例编译失败（`connect_controller_addr` 不存在）。

- [ ] **Step 3: 实现**

`dial_and_handshake` 的拨号目标参数化为 `DialTarget::Ticket(&Ticket) | DialTarget::Addr(&EndpointAddr)`（票据过期检查只在 Ticket 分支；令牌字段 Ticket 用 `ticket.token`、Addr 用 `ZERO_TOKEN`）；首读循环加 `PasswordChallenge` 臂：`password` 为 None → 关连接返回 `PasswordRequired`；否则 `client_nonce` 取 16 字节随机、`key = proof_key(expose(), salt)`、`proof = compute_proof(key, salt, nonce, client_nonce, 本端 endpoint.id(), conn.remote_id())`、写 `PasswordProof`，继续读回复（最多 `PASSWORD_ATTEMPTS = 3` 轮挑战）。`connect_controller*` 既有入口改为委托同一内部函数（签名、行为、错误逐一不变）。`endpoint.rs` 的 `RelayOpt::Custom` 分支补 `.clear_address_lookup()`（`RelayOpt::Default` 的 N0 预设不动——票据流不变）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test auth_handshake --test controller_session --test controlled_session`
Expected: PASS（新旧入口的既有用例全绿）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(transport): connect by address with password answer, pin inheritance, custom relay without n0 lookup`

### Task 6: 目录客户端：trait、签名头协议、HTTP 实现与假件

`yq-core` 里一个 `Directory` trait：注册（挑战 + 签名）、发布地址（心跳同此调用）、按短 ID 查询、设备列表、取中继地址。HTTP 实现用 reqwest（每次调用生成新 nonce 与时间戳）；假件供无网络测试与 app 的单测。

**Files:**
- Create: `crates/yq-core/src/directory/mod.rs`、`crates/yq-core/src/directory/proto.rs`、`crates/yq-core/src/directory/http.rs`、`crates/yq-core/src/directory/fake.rs`、`crates/yq-core/tests/directory_roundtrip.rs`
- Modify: `crates/yq-core/src/lib.rs`（`pub mod directory;`）、`crates/yq-core/Cargo.toml`（reqwest）
- Modify: `Cargo.toml`（工作区 1 行：reqwest）

**Interfaces:**
- Consumes: Task 2 的 `sha2`（工作区依赖）、`iroh::SecretKey`/`PublicKey`（`REG\iroh-base-1.7.0\src\key.rs:323 sign`、`:134 verify`）、`EndpointAddr` 的 serde 形状 `{id, addrs}`（`REG\iroh-base-1.7.0\src\endpoint_addr.rs:41-47`）。
- Produces（`yq_core::directory`）:

```rust
pub const API_PREFIX: &str = "/api/v1";
pub const SIGN_DOMAIN: &[u8] = b"yq-directory1";

// proto.rs —— 请求/响应（serde JSON）
pub struct ChallengeRequest { pub public_key: String }
pub struct ChallengeReply { pub challenge_b64: String, pub expires_unix_ms: u64 }
/// 注册码随挑战请求走：头 `X-YQ-Reg`（正文保持只含公钥）。
/// 服务器对错码与未知公钥返回同一个错误（裁决 R-2A-4）。
pub const REGISTRATION_CODE_HEADER: &str = "X-YQ-Reg";
pub struct RegisterRequest { pub public_key: String, pub name: String, pub platform: String,
                             pub challenge_b64: String, pub signature_b64: String }
pub struct RegisterReply { pub short_id: String }                     // 9 位数字
pub struct PublishRequest { pub endpoint_addr: EndpointAddr }          // 心跳 = 同一调用
pub struct LookupReply { pub public_key: String, pub short_id: String, pub name: String,
                         pub online: bool, pub endpoint_addr: Option<EndpointAddr>,
                         pub last_seen_unix_ms: Option<u64> }
pub struct DeviceRow { pub short_id: String, pub name: String, pub online: bool }
pub struct DevicesReply { pub devices: Vec<DeviceRow> }
pub struct RelayReply { pub relay_url: Option<String> }
/// 签名头：X-YQ-Id（公钥 id 字符串）/ X-YQ-Ts（unix ms）/ X-YQ-Nonce（b64 16B）/ X-YQ-Sig。
pub struct SignedHeaders { pub id: String, pub ts_unix_ms: u64, pub nonce_b64: String, pub signature_b64: String }
/// domain || METHOD || path || sha256(body) || ts || nonce —— 注册的挑战签名同形（body = 挑战字节）。
pub fn signature_input(method: &str, path: &str, body: &[u8], ts_unix_ms: u64, nonce_b64: &str) -> Vec<u8>;
pub fn sign_headers(secret: &SecretKey, method: &str, path: &str, body: &[u8],
                    now_unix_ms: u64, nonce: &[u8; 16]) -> SignedHeaders;
pub struct NonceCache { /* Mutex<HashMap<String, Vec<(String, Instant)>>> */ }   // TTL 60 s
impl NonceCache { pub fn new(ttl: Duration) -> Self; pub fn insert_and_check(&self, id: &str, nonce_b64: &str) -> bool; }
/// 时间窗 ±30 s、nonce 未用过、验签通过——三道都在这里（服务器调用）。
pub fn verify_headers(public: &PublicKey, headers: &SignedHeaders, method: &str, path: &str,
                      body: &[u8], now_unix_ms: u64, nonces: &NonceCache) -> Result<(), VerifyError>;

// mod.rs
#[derive(Debug, thiserror::Error)]
pub enum DirectoryError {
    #[error("config: {0}")] Config(String),
    #[error("http: {0}")] Http(String),
    #[error("server returned {0}")] Status(u16),
    #[error("decode: {0}")] Decode(String),
}
/// 异步 trait（S2）：实现是 reqwest（异步），调用方在 tokio worker 上
/// （`run_presence`、connect 分发）——同步方法两头都不能正确地跑。方法返回
/// boxed future（`Arc<dyn Directory>` 保持对象安全；1.x 的原生 async fn in
/// trait 不成对象安全）。假件返回 `Box::pin(std::future::ready(..))`。
pub trait Directory: Send + Sync {
    /// 挑战注册（幂等：同一公钥返回已有短 ID）。`registration_code` 随挑战请求走；
    /// 错码与未知公钥都是同一个 `Status(401)`（客户端不区分，提示语统一）。
    fn register(&self, secret: &SecretKey, name: &str, platform: &str,
                registration_code: &str)
        -> Pin<Box<dyn Future<Output = Result<String, DirectoryError>> + Send + '_>>;
    /// 发布地址并刷新在线状态（心跳就是每 30 s 调一次本方法）。
    fn publish(&self, secret: &SecretKey, addr: &EndpointAddr)
        -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>>;
    fn lookup(&self, secret: &SecretKey, short_id: &str)
        -> Pin<Box<dyn Future<Output = Result<LookupReply, DirectoryError>> + Send + '_>>;
    fn devices(&self, secret: &SecretKey)
        -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>>;
    fn relay(&self, secret: &SecretKey)
        -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>>;
}
// http.rs
pub struct HttpDirectory { /* base_url, reqwest::Client（10 s 超时）, registration_code: String */ }
impl HttpDirectory { pub fn new(base_url: &str, registration_code: &str) -> Result<Self, DirectoryError>; }
impl Directory for HttpDirectory { /* 每调用新 nonce；签名头照 proto 的形状；register 带 X-YQ-Reg */ }
// fake.rs
pub struct FakeDirectory { /* Mutex<状态> */ }
impl FakeDirectory {
    pub fn new() -> Self;
    pub fn with_relay(self, url: &str) -> Self;
    /// 设置后 register 校验注册码（不设则忽略该参数——假件按用例取其一，裁决 R-2A-4）。
    pub fn with_registration_code(self, code: &str) -> Self;
    pub fn short_id_of(&self, secret: &SecretKey) -> Option<String>;
    pub fn set_offline(&self, secret: &SecretKey);           // 在线窗外的 last_seen
    pub fn set_addr_override(&self, secret: &SecretKey, addr: EndpointAddr);  // 目录投毒用例
}
impl Directory for FakeDirectory { /* 每方法 Box::pin(ready(..)) 包住同步逻辑；register 分配确定性递增短 ID，从 123456789 起 */ }
```

- [ ] **Step 1: 写失败的测试**（`tests/directory_roundtrip.rs`，只用 `FakeDirectory`，无网络）

`register_is_idempotent_per_key`（两次 register 同一短 ID、9 位数字）；`publish_then_lookup_returns_the_address_and_online`；`lookup_of_an_unknown_short_id_is_an_error`；`stale_presence_reads_offline`（`set_offline` 后 `online == false` 且 `endpoint_addr == None`）；`relay_url_round_trips`。trait 层的契约测试——HTTP 特有的行为（状态码、头名）归 Task 7 的服务器测试。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test directory_roundtrip`
Expected: 编译失败。

- [ ] **Step 3: 实现**

`proto.rs` 的 `signature_input` 与 `verify_headers` 先行（`sha2` 求 body 摘要；签名走 `SecretKey::sign` 的字节形式——`Signature::to_bytes`，`key.rs:460`；类型从 `iroh_base::Signature` 取，`key` 模块私有）；`http.rs` 每个方法 = 拼 URL（`API_PREFIX` + 路径）→ JSON body → `sign_headers` → 四个头 → `send`（async）→ 非 2xx 报 `Status`，返回 trait 要求的 boxed future。`http.rs` 不做重试（调用方心跳天然重试）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test directory_roundtrip`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(core): directory client trait with signed headers, http and fake implementations`

### Task 7: yq-server：HTTP API、SQLite 与签名鉴权

新 crate `yq-server`。库形态优先（`run_api` 在进程内起在 127.0.0.1:0——Task 14 的基准与测试都直接调它），`main.rs` 只是 CLI 壳。注册靠挑战签名证明"握有节点私钥"；其余每请求签名头（时间窗 ±30 s、nonce 一次性 60 s——重放与重排都被挡）。短 ID 在 100000000..=999999999 随机分配、唯一索引冲突重试 ≤ 20 次。规模按几千台设备：SQLite 单连接 + `Mutex` 足够。

**Files:**
- Create: `crates/yq-server/Cargo.toml`、`crates/yq-server/src/main.rs`、`crates/yq-server/src/lib.rs`、`crates/yq-server/src/api.rs`、`crates/yq-server/src/auth.rs`、`crates/yq-server/src/db.rs`、`crates/yq-server/tests/api.rs`
- Modify: `Cargo.toml`（工作区 3 行：axum、rusqlite、iroh-relay = { version = "1.7", features = ["server"] }——iroh-relay 在 Task 8 用，这里先加行；`server` 特性必须带上，见 B1）、`tools/check.ps1`、`tools/check.sh`（各 1–2 行，见文件结构）

**注册码（裁决 R-2A-4）**：注册必须持服务器配置的注册码——开放注册会让拿到 URL 的任何人注册进设备列表、看到全部设备再逐个弹窗。来源：`--registration-code <code>` 或 `YQ_SERVER_REGISTRATION_CODE`；两者都没给时**首跑生成**（16 字符，同 Task 9 的 31 字符无易混字符表），库里只存 Argon2id 哈希（`server_config` 表），明文只在启动时打印一次并声明"以后不再显示"。验证在挑战一步（`X-YQ-Reg` 头），错码与未知公钥返回同一个 401（同状态码、同响应体——Review Focus 7），错码按来源 IP 在内存里计数：10 次/10 分钟后该来源在本窗口内一律同样 401。

**Interfaces:**
- Consumes: Task 6 的 `directory::proto`（类型、`verify_headers`、`NonceCache`）、`HttpDirectory`（测试客户端）。
- Produces（`yq_server`）:

```rust
pub struct ServerOpts { pub http_bind: SocketAddr, pub db_path: PathBuf,
                        /// None = 用库里存的哈希（首跑生成并打印一次）；
                        /// Some = 用给定值（哈希随首跑/变更写入库）。
                        pub registration_code: Option<String> }
pub struct RunningServer { pub http_addr: SocketAddr /* + 关闭句柄 */ }
/// 起在给定地址（端口 0 会回填实际端口）。库与 CLI 共用。
/// 注册码 None 且库里没有时在这里生成：返回值带 `registration_code_plaintext:
/// Option<String>`（仅首跑 Some，main.rs 打印并声明不再显示）。
pub async fn run_api(opts: ServerOpts) -> Result<(RunningServer, Option<String>), ServerError>;
impl RunningServer { pub async fn shutdown(self); }

// db.rs
pub struct Db { /* Mutex<rusqlite::Connection> */ }
pub struct DeviceRecord { pub id: i64, pub short_id: String, pub public_key: [u8; 32], pub name: String }
pub struct LookupRow { pub public_key: [u8; 32], pub name: String, pub online: bool,
                       pub addr_json: Option<String>, pub last_seen_unix_ms: Option<u64> }
impl Db {
    pub fn open(path: &Path) -> Result<Self, DbError>;   // 建表（见下）
    /// 同公钥幂等；返回 (短 ID, 是否新注册)。
    pub fn register(&self, public_key: &[u8; 32], name: &str, platform: &str)
        -> Result<(String, bool), DbError>;
    pub fn device_by_key(&self, public_key: &[u8; 32]) -> Result<Option<DeviceRecord>, DbError>;
    pub fn upsert_presence(&self, device_id: i64, addr_json: &str, now_unix_ms: u64) -> Result<(), DbError>;
    pub fn lookup(&self, short_id: &str, now_unix_ms: u64, online_window: Duration)
        -> Result<Option<LookupRow>, DbError>;
    pub fn devices(&self, now_unix_ms: u64, online_window: Duration) -> Result<Vec<directory::DeviceRow>, DbError>;
}
// 建表语句（原样）：
// CREATE TABLE IF NOT EXISTS devices (
//   id INTEGER PRIMARY KEY,
//   short_id TEXT NOT NULL UNIQUE,
//   public_key BLOB NOT NULL UNIQUE,
//   name TEXT NOT NULL DEFAULT '',
//   platform TEXT NOT NULL DEFAULT '',
//   created_unix_ms INTEGER NOT NULL);
// CREATE TABLE IF NOT EXISTS presence (
//   device_id INTEGER PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
//   last_seen_unix_ms INTEGER NOT NULL,
//   addr_json TEXT NOT NULL,
//   updated_unix_ms INTEGER NOT NULL);
// CREATE TABLE IF NOT EXISTS server_config (
//   key TEXT PRIMARY KEY, value TEXT NOT NULL);   -- key 'registration_hash' = Argon2id 哈希
```

路由（axum；`HEARTBEAT_WINDOW = 90 s`、挑战 TTL = 120 s、时间窗 = 30 s、nonce TTL = 60 s、注册码界限 = 每来源 10 次错码/10 分钟，都是 `api.rs` 的常量）：

| 方法与路径 | 鉴权 | 请求 → 响应 |
|---|---|---|
| `POST /api/v1/devices/challenge` | 注册码头 `X-YQ-Reg`（Argon2id 对哈希；错码、未知公钥、超界一律同一个 401——同状态码同响应体） | `ChallengeRequest` → `ChallengeReply`（32 字节随机挑战，内存缓存） |
| `POST /api/v1/devices` | 挑战签名（`signature_input` 对挑战字节） | `RegisterRequest` → `RegisterReply` |
| `POST /api/v1/addresses` | 签名头 | `PublishRequest` → 204（心跳同此） |
| `GET /api/v1/lookup/{short_id}` | 签名头 | → `LookupReply`（不在线：`online=false, endpoint_addr=null`；未知短 ID：404） |
| `GET /api/v1/devices` | 签名头 | → `DevicesReply` |
| `GET /api/v1/relay` | 签名头 | → `RelayReply`（Task 8 之前恒 `null`） |
| `GET /health` | 无 | 200 `"ok"`（compose 的健康检查用） |

- [ ] **Step 1: 写失败的测试**（`tests/api.rs`：`run_api(ServerOpts { http_bind: 127.0.0.1:0, db_path: tempdir, registration_code: Some("注册码".into()) })` + `HttpDirectory::new(base, "注册码")` 打真服务器；每条测试 `timeout(10 s)`）

`register_then_lookup_round_trips`（注册 → 9 位短 ID → 发布 → 查询 online + 地址相等）；`register_is_idempotent`；`a_wrong_code_and_an_unknown_key_fail_identically`（错码 401 与换一个未知公钥 + 错码的 401：状态码与响应体逐字节相等——Review Focus 7）；`too_many_wrong_codes_locks_the_source`（同来源 11 个错码后，正确注册码也被拒，直到计数窗口重置——进程内用注入的窗口起点）；`a_bad_signature_is_unauthorized`（篡改签名头 → `DirectoryError::Status(401)`）；`a_stale_timestamp_is_unauthorized`（ts 挪到 5 分钟前）；`a_replayed_nonce_is_unauthorized`（同一签名头发两遍，第二遍 401）；`unknown_short_id_is_404`；`devices_lists_the_registered_one`；`relay_is_none_before_the_relay_exists`；`first_run_without_a_code_prints_one_once`（`registration_code: None` + 空库 → `run_api` 返回 `Some(明文)`，库里只有哈希；第二次 `run_api` 返回 `None`）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-server`
Expected: 先建 crate 骨架（Cargo.toml、空 `lib.rs`、`[package]` 进工作区成员）让测试能编译，断言因路由未实现而失败。

- [ ] **Step 3: 实现**

`db.rs`（rusqlite bundled；`random_short_id` 用 `getrandom`；`server_config` 的读写 + `registration_hash_matches(code) -> bool`）→ `auth.rs`（axum extractor：读四个头 + body 字节 → `verify_headers`；挑战缓存 `Mutex<HashMap<公钥, (挑战, expires)>>`；`RegistrationGuard`：每来源 IP 的错码计数 `Mutex<HashMap<IpAddr, (u32, Instant)>>`，超界拒绝）→ `api.rs`（Router + `run_api` 的 `axum::serve`；`RunningServer` 存 `http_addr` 与优雅停机句柄；注册码哈希的存取与首跑生成在这里）→ `main.rs`（clap：`--http` 默认 `0.0.0.0:8710`、`--db` 必填、`--registration-code` 或环境变量 `YQ_SERVER_REGISTRATION_CODE`；`run_api` 返回的首跑明文用一行打印：`注册码 <code>（仅显示这一次，之后不再显示）`；中继参数 Task 8 加）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-server`
Expected: PASS（8 条）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-server --all-targets -- -D warnings && cargo test -p yq-server`
Commit: `feat(server): directory api with signed auth and sqlite storage`

### Task 8: yq-server：内嵌中继与部署文件

中继以库形态嵌进同一进程（设计 7.8 "单个二进制"；简报把形态留给本计划，已记 notes）。纯 HTTP 中继（无 TLS）供自托管与测试；`RelayUrls` 接受 `http`/`https`/`ws`/`wss`（`REG\iroh-relay-1.7.0\src\protos\handshake.rs:698-712`），客户端把 `http(s)` 换成 `ws(s)` 连接（`REG\iroh-relay-1.7.0\src\client.rs:341-347`）——明文中继可行，生产建议反代加 TLS。Docker 文件本机没有 docker，只做书面检查（逐行对照端口、卷、健康检查），标"未验证"。

**Files:**
- Create: `crates/yq-server/src/relay.rs`、`crates/yq-server/deploy/Dockerfile`、`crates/yq-server/deploy/docker-compose.yml`
- Modify: `crates/yq-server/src/main.rs`（`--relay-http`、`--relay-quic`（默认**关**，见下）、`--public-host`、`--relay off`）、`crates/yq-server/src/lib.rs`（`pub mod relay;`、`RunningServer` 携带 `RelayHandle`）、`crates/yq-server/tests/api.rs`（`relay_is_none` 换成"开了中继就有 URL"一条）

**Interfaces:**
- Consumes: `iroh_relay::server::{Server, ServerConfig, RelayConfig, QuicConfig, RelayUrls}`（`ServerConfig` 字段 `relay: Option<RelayConfig>`、`quic: Option<QuicConfig>`：`REG\iroh-relay-1.7.0\src\server.rs:113-121`；`RelayConfig::new(http_bind_addr)`：`:173`；`QuicConfig::new(bind_addr)`：`:499`；`relay_urls` 是 `RelayConfig` 的 pub 字段、类型 `RelayUrls`：`:146-158` 与 `protos/handshake.rs:698`）。
- Produces:

```rust
pub struct RelayOpts {
    pub http_bind: Option<SocketAddr>,   // 默认 0.0.0.0:8711
    // 默认 None：纯 HTTP 部署不开 QUIC 中继——QUIC 中继必须带 TLS 证书
    // （`Server::spawn` 对无证书的 QuicConfig 返回 TlsNotConfigured），留给反代加 TLS 的部署
    pub quic_bind: Option<SocketAddr>,
    pub public_host: Option<String>,     // 对外宣告的主机名；None = 取请求 Host（测试用 loopback）
}
pub struct RelayHandle { pub relay_url: Option<String> /* http://<host>:<port> */ }
pub async fn spawn_relay(opts: RelayOpts) -> Result<RelayHandle, ServerError>;
```

- [ ] **Step 1: 写失败的测试**

`tests/api.rs`：`relay_url_is_handed_out_when_enabled`——`run_api`（含 `RelayOpts { http_bind: Some(127.0.0.1:0), public_host: Some("127.0.0.1") }`）后 `HttpDirectory::new(base, "注册码")` 的 `relay()` 返回 `Some(url)` 且 scheme 为 `http`、端口与实际绑定一致。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-server --test api relay_url`
Expected: FAIL（`relay()` 还是 None）。

- [ ] **Step 3: 实现**

用 `let mut config = ServerConfig::default(); config.relay = Some(relay_cfg); config.quic = opts.quic_bind.map(QuicConfig::new);`——`ServerConfig` 是 `#[non_exhaustive]`，结构体表达式（含 `..Default::default()`）在 crate 外编译不过（E0639，B3）。`relay_urls` 填 `http://<public_host>:<port>`；`Limits` 默认；`access` 默认 `AllowAll`——自托管服务器上的准入靠"只有注册设备能查询"，中继本身只转发加密包，不增设准入。`quic` 分支的注意：`QuicConfig::new` 不带 TLS 证书、`RelayConfig::tls` 为 None 时 `Server::spawn` 直接返回 `TlsNotConfigured`（`REG\iroh-relay-1.7.0\src\server.rs:939-947`；`QuicConfig::new` 的文档原话 "the QUIC server will fail to spawn"——B2），所以默认 `quic: None`；纯 HTTP 中继（`quic: None`）已验证可起、`http_addr()` 可读。`Server::spawn` 返回的句柄存进 `RelayHandle`；`Server` 被 drop 即停（`server.rs:704` 的文档）。

- [ ] **Step 4: 写部署文件并书面检查**

`deploy/Dockerfile`：多阶段——`rust:1-slim` 构建（`cargo build --release -p yq-server`），运行层 `debian:bookworm-slim`，`COPY` 二进制，`EXPOSE 8710/tcp 8711/tcp`（v1 无 QUIC 中继监听，见上），`VOLUME /data`，`ENTRYPOINT ["/usr/local/bin/yq-server", "--db", "/data/yq.sqlite"]`。`deploy/docker-compose.yml`：单服务 `yq-server`，卷 `./data:/data`，端口 `8710:8710`、`8711:8711`，`command: --http 0.0.0.0:8710 --relay-http 0.0.0.0:8711 --public-host ${YQ_PUBLIC_HOST}`（`--relay-quic` 不进 compose：需要 TLS 证书，无证书会被拒；要在命令里写明这层含义），`healthcheck` 打 `/health`。检查步骤：通读两个文件，核对端口两处一致、卷路径存在、环境变量名一致；文件头注释写明"未在本机运行过（无 docker），首次部署见计划末尾清单"。

- [ ] **Step 5: 跑测试确认通过、门禁与提交**

Run: `cargo test -p yq-server && cargo fmt --all -- --check && cargo clippy -p yq-server --all-targets -- -D warnings`
Commit: `feat(server): embedded relay server and docker deployment files (unverified)`

### Task 9: 应用：授权装配与本设备卡片

把 Task 2–5 的能力装进被控端（填 UI 外壳的位子）：临时验证码（内存生成、永不落盘）、验证码刷新策略、`AuthHooks` 的三源组合（可信名单 → 宽限 → 验证码 → 弹窗）、`允许他人远程协助` 开关真正关掉接受循环、本设备卡片填数（`device-id`、`device-code`、`code-visible`/`reveal-code`、`edit-code` 跳设置›安全、`copy-and-share`、`set_ticket_qr` 喂外壳的 `ticket-qr`）、窗口级 `being-controlled`（本机被控时置真，外壳修正后的语义：显示在远程协助页）。注释用中文（这些文件本就是中文注释）。

**Files:**
- Create: `crates/yq-app-desktop/src/auth_ui.rs`
- Modify: `crates/yq-app-desktop/src/lib.rs`（`pub mod auth_ui;`）、`crates/yq-app-desktop/src/controlled.rs`（装配 + 卡片喂数 + 接受门 + `being-controlled` 喂数）、`crates/yq-app-desktop/src/ui.rs`（跟随外壳既有 setter：`set_ticket_qr`、`set_being_controlled`）、`crates/yq-app-desktop/Cargo.toml`（qrcodegen）
- Create: `crates/yq-app-desktop/tests/auth_flow.rs`（无头测试）
- 不改 `paths.rs`：四个存储文件与 `node.key`、`pinned_nodes.json` 同级，都在既有数据目录根，目录解析零改动。`ui/main_window.slint` 不改：`ticket-qr` 是外壳已定义的属性。

**Interfaces:**
- Consumes: Task 2/3/4/5 全部 Produces；外壳的 `MainWindow` 属性 `device-id`、`device-code`、`code-visible`、`allow-remote`、`ticket`、`ticket-qr`、`being-controlled`（外壳修正后的语义）与回调 `reveal-code`、`edit-code`、`copy-and-share`、`toggle-allow-remote`、`copy-ticket`、`new-ticket`（以 `p2ui` 实现为准）。
- Produces（`yq_app_desktop::auth_ui`）:

```rust
pub struct AuthState {
    pub temp: yq_core::auth::PasswordRecord,
    /// 临时验证码的明文只活在内存（卡片要显示它）。永不写盘、永不日志。
    pub temp_code: PasswordInput,
    pub limiter: tokio::sync::Mutex<yq_core::auth::RateLimiterState>,
}
/// 生成 8 位临时验证码：字符集 "ABCDEFGHJKMNPQRSTUVWXYZ23456789"（无易混字符），getrandom。
pub fn generate_temp_code() -> Result<(PasswordInput, PasswordRecord), AppError>;
    /// Task 4 的 PasswordVerifier + PasswordAttemptError 实现：
    /// challenge_salt() 严格交替返回 temp.salt / fixed.salt（fixed 未设则只 temp；
    /// 严格交替让 MAX_PASSWORD_ATTEMPTS = 3 恰好覆盖两把盐加一次手误）；
    /// verify() 对两份记录分别 verify_proof；任一通过 = Ok；
    /// 失败记 limiter（snapshot 落盘 auth_state.json）。
pub fn password_verifier(state: Arc<AuthState>, fixed: Option<PasswordRecord>,
                         store_dir: PathBuf) -> Arc<dyn PasswordVerifier>;
/// trusted 闭包：TrustedDevices::permission_of 优先，其次 GraceTrust::granted。
pub fn trusted_closure(trusted: Arc<TrustedDevices>, grace: Arc<GraceTrust>)
    -> Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync>;
/// 验证码刷新策略（Task 11 的设置改它）：AfterSession = 每轮会话结束换新；
/// Daily = 跨天换新；Never = 本进程不换。返回新码并更新 AuthState。
pub fn rotate_temp_code(state: &AuthState, policy: CodeRefresh,
                        now_unix_ms: u64) -> Result<(), AppError>;
```

- [ ] **Step 1: 写失败的测试**（`tests/auth_flow.rs`，无头——只测装配逻辑，不开窗；窗口断言归外壳的 `ui_snapshots`）

`the_temp_code_is_never_written_to_disk`（装配一轮后扫数据目录全部文件字节，不含 temp_code 明文；Review Focus 4）；`rotate_after_session_changes_the_record`（AfterSession 策略 rotate 后 `AuthState.temp` 变了、`temp_code` 变了）；`daily_rotation_only_crosses_a_day`（同天 rotate 不变、次日变）；`the_verifier_accepts_temp_then_fixed`（两份记录都在时，两个码各验一次通过、错误码报 Wrong）；`the_verifier_persists_failures`（错 5 次 → `Locked`，且 `auth_state.json` 里能读到锁定条目）；`trusted_closure_prefers_the_persistent_list`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test auth_flow`
Expected: 编译失败（`auth_ui` 不存在）。

- [ ] **Step 3: 实现**

`auth_ui.rs` 按 Produces 实现；`controlled.rs`：装配 `AuthState`/hooks（fixed 从 `PasswordStoreFile` 读、limiter 从 `AuthStateFile` 恢复）、接受循环改用 `accept_controller_auth`（`announce_features: our_features()`——2A 无位，恒 0；票据令牌每次换票 `TicketTokens::insert`；`allow-remote` 关时循环等待、不接受——读到外壳已接的开关状态即可，外壳若已实现门则复用）、会话结束按策略 `rotate_temp_code`、卡片喂数（`device-id` = 注册短 ID 或 未注册、`device-code` = `temp_code`、`set_ticket_qr` = qrcodegen 渲染当前票据文本为 `slint::Image`：`QrCode::encode_text` → `bool` 矩阵 → 8 px/格的 `SharedPixelBuffer<Rgba8Pixel>`，白底黑点，四周 4 格静区）、窗口级 `being-controlled`（会话接受后置真、结束后置假——外壳修正后的语义：本机被控，显示在远程协助页）。`edit-code` 回调 → `select-settings("security")`（Task 11 填内容）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test auth_flow`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Commit: `feat(app): auth assembly and device card with temp code, qr and reveal`

### Task 10: 应用：注册、在线心跳、设备列表与按 ID 连接

服务器地址与注册码配置后：启动注册（幂等）拿 9 位短 ID，`watch_addr()` 变化即发布 + 每 30 s 心跳；侧栏 `devices` 模型来自 `GET /devices`（设备的在线状态与名称——外壳设备页就是设计 7.10 的"最近连接"面，本计划只喂数据）；远程伙伴设备的 `connect()` 分发：`YQ1.` 前缀走票据（外壳已接）、9 位数字走目录、IP/主机名走局域网（Task 12 接手）；`enter-desktop` 按 short ID 连接。设备别名进 `settings_machine` 分区。注册被拒（401）时 `assist-hint` 写「服务器拒绝了注册：检查服务器地址与注册码」——不区分是哪个错（Review Focus 7 的客户端面）。

**Files:**
- Modify: `crates/yq-app-desktop/src/controlled.rs`（注册与心跳任务；设备页/设备列表与窗口级 `being-controlled` 的喂数）、`crates/yq-app-desktop/src/controller.rs`（拆 `spawn_controller_ui` + `controller_flow`，R-2A-8；connect 分发的连接半边）、`crates/yq-app-desktop/src/ui.rs`、`crates/yq-app-desktop/src/lib.rs`（`pub mod settings_ui;`）、`crates/yq-app-desktop/ui/settings_machine.slint`（别名可编辑行）、`crates/yq-app-desktop/ui/settings_network.slint`（服务器地址行 + 注册码行；局域网发现行 Task 12 填）
- Create: `crates/yq-app-desktop/src/settings_ui.rs`（别名与网络分区的读写装配、`DirectoryHandle`、`run_presence`）、`crates/yq-app-desktop/tests/ui_controller_flow.rs`（无头：软件平台 + 进程内损伤链路会话）

**Interfaces:**
- Consumes: Task 6 的 `Directory` trait 与 `HttpDirectory`/`FakeDirectory`（构造带注册码：`HttpDirectory::new(base, code)`）、Task 5 的 `connect_controller_addr`、Task 3 的 `SettingsStore`（`server_url` + `registration_code`）；外壳的 `devices`（`DeviceItem{id, name, platform, online, controlled}`）、`connect()`、`partner-id`、`partner-code`、`assist-hint`、`enter-desktop(string)`、`select-settings`。
- Produces（`yq_app_desktop::settings_ui` 与 `yq_app_desktop::controller`）:

```rust
// settings_ui.rs
pub struct DirectoryHandle {
    pub dir: std::sync::Arc<dyn Directory>,
    pub secret: iroh::SecretKey,   // 与端点同一把节点私钥
}
/// 配置了 server_url 时构造；每 30 s publish（心跳）+ watch_addr 变化即发。
/// `Directory` 现为异步 trait（S2）：register/publish/lookup 全部 `.await`。
/// 注册结果写回 SettingsStore（short_id 缓存）；devices 列表经回调交 UI。
pub async fn run_presence(handle: DirectoryHandle, endpoint: &Endpoint,
                          settings: SettingsStore, shutdown: watch::Receiver<bool>) -> ();
// controller.rs —— 主进程重构（裁决 R-2A-8）：`controller` 子命令的流程拆成
// 「起界面」与「跑会话」两半，子命令保持两连调，主窗口只调后一半。
pub struct ControllerUi {
    pub host: UiHost,                       // UI 线程 + 事件循环（子命令自起；主窗口用已运行的）
    pub window: StreamWindowHandle,
    pub handoff: UiHandoff,                 // 设备/队列/VideoView（既有类型）
    pub gpu: Gpu,
    pub decoder_build: PrebuiltDecoderHandle,
    pub answers: tokio::sync::mpsc::UnboundedReceiver<PinAnswer>,
}
/// 子命令路径：挑 GPU → 在新 UI 线程上建串流窗口与 pin 告警按钮 → 交回句柄。
pub fn spawn_controller_ui(gpu: &Gpu) -> Result<ControllerUi, AppError>;
/// 主流程：建端点 → 连接 → 解码器/presenter → 接收管线 → 等离开条件。
/// 不建运行时、不开事件循环：调用方带着自己的运行时与已存在的窗口来。
/// `pipeline` 注入接收管线的构造——产品 = MF 解码器 + SlintPresenter；
/// 无头测试 = 假上屏器（同基准的形态）。
pub type PipelineFactory = Box<dyn FnOnce(ControllerSession, Gpu, UiHandoff)
    -> Result<ReceiverHandle, AppError> + Send>;
pub async fn controller_flow(ui: ControllerUi, opts: ControllerOpts,
                             deps: ControllerDeps, pipeline: PipelineFactory)
    -> Result<(), AppError>;
/// `ControllerOpts` 的目标从单一票据文本换成枚举（classify_target 的结果）：
/// pub enum ConnectTarget { Ticket(String), Directory { short_id: String, code: Option<String> }, Lan { addr: String } }
// controller.rs
/// connect() 的分发：
/// partner-id 以 "YQ1." 开头 → 既有票据路径；9 位数字 → 目录 lookup + connect_controller_addr；
/// 其余 → 视为局域网地址（Task 12 接手，之前 assist-hint 提示 未找到局域网设备）。
/// partner-code 非空 → PasswordInput。lookup 失败/离线写 assist-hint：
/// 「对方不在线」/「未找到设备」/「需要对方的验证码」。
pub fn classify_target(partner_id: &str) -> TargetKind;   // Ticket | ShortId | LanAddress | Invalid
```

- [ ] **Step 1: 写失败的测试**

`tests/auth_flow.rs` 追加（用 `FakeDirectory`，无网络、无窗口）：`classify_dispatches_three_forms`（`YQ1.x` → Ticket；`293874622` → ShortId；`192.168.1.20` → LanAddress；`abc` → Invalid）；`presence_publishes_on_addr_change`（`run_presence` 对 fake 跑一个注入的 50 ms 心跳周期，断言 publish 调用计数随 tick 增长、shutdown 后循环退出）；`lookup_offline_writes_the_hint`（`set_offline` 后 connect 分发的 assist-hint 含「对方不在线」）；`registration_refusal_writes_the_combined_hint`（fake `with_registration_code` 设码后用错码，assist-hint 是合并文案，不区分码错与设备不存在——Review Focus 7 的客户端面）。

`tests/ui_controller_flow.rs`（新文件，无头——Slint 软件平台 + 进程内损伤链路的真会话，不开窗、不进真 GPU）：`the_stream_window_rides_the_main_process`——受控端 `accept_controller_auth` 自动放行、主控端 `controller_flow` 用假上屏器的 `PipelineFactory`、`opts.target = Directory`（fake 目录注册过的短 ID）：断言连接建立后串流窗口的 `status` 从「连接中…」变为「已连接…」、首帧把 `frame` 属性置上，全程**没有子进程**（裁决 R-2A-8：被控中信息条、守护重连、网络切换提示、控制中心「安全」行都要读活会话，子进程给不了）。无头构造 `ControllerUi` 的注入点（S5）：`spawn_controller_ui`/`controller_flow` 各留一个 `#[cfg(test)]` 构造路径——串流窗口走 `MinimalSoftwareWindow` 软件平台（同 `tests/ui_stream_headless.rs` 的做法），`handoff` 的 `device`/`queue` 用 wgpu 的 null device（或给 `UiHandoff` 加 `#[cfg(test)]` 构造器），`view` 用空实现——假 `PipelineFactory` 不读它们；断言只走假上屏器写入的 `status`/`frame`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test auth_flow --test ui_controller_flow`
Expected: 新用例编译失败（`spawn_controller_ui`/`controller_flow`/`classify_target` 不存在）。

- [ ] **Step 3: 实现**

`controller.rs` 的拆分按 Produces：`spawn_controller_ui`（子命令用——挑 GPU、`UiHost::spawn` 建窗口与 pin 告警按钮、等 handoff）与 `controller_flow`（原 `flow` 的主体，签名改为 `ControllerOpts.target: ConnectTarget` + `deps: ControllerDeps`（节点密钥、设置、目录句柄、pin 库）+ `pipeline: PipelineFactory`；不建运行时、不开事件循环）；子命令的 `run` 保持「spawn_controller_ui → 运行时 → with_ui_teardown(controller_flow)」。`run_presence`（tokio select：30 s interval + `watch_addr()` changed + shutdown；`register`/`publish` 照异步 trait `.await`）；connect 半边：`classify_target` → lookup（`.await`；`online=false` → `assist-hint`「对方不在线」）→ `EndpointAddr` 反序列化 → `connect_controller_addr(.., password: partner_code, pins: (PinStore, peer_public_key_json 标签), our_features())`；`enter-desktop(id)` 复用同一路径（无验证码）。侧栏 `devices` 每 30 s 刷新一次（与心跳同一个循环），进行中会话的对端设备行 `controlled = true`（外壳设备页的信息条跟它走）。主窗口的 `connect()`/`enter-desktop` 回调（已在 UI 线程上）就地 `StreamWindowHandle::new()` 建窗口、接 pin 告警按钮，再把 `controller_flow` 交给应用的 tokio 运行时——`controller` 子命令路径与主窗口路径共用同一个 `controller_flow`。

`settings_machine.slint` 的别名行（N5 承诺的确切形状，组件内追加）：

```slint
in-out property <string> machine-alias;   // "" = 用主机名（settings.json 的 device_alias）
callback save-alias();                    // 修改 → settings_ui 落盘 + 下次注册带新别名
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test auth_flow --test ui_controller_flow`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Commit: `feat(app): directory presence, device list, in-process stream window and connect by id`

### Task 11: 应用：安全设置、可信设备与提示的信任复选框

设置›安全分区（外壳的 `settings_security.slint` 占位卡，用外壳的 `Card`/`CheckBox`/`ToggleSwitch`/`SecondaryButton`/`LineEdit` 填）：
- `验证码连接`/`免密连接`/`双重验证` 三个复选框（写 auth_mode——三个布尔：code/prompt/dual；dual 为真时 Task 9 的装配要求挑战通过后**再**走弹窗）；
- `验证码更新` 三选（永不/每日/每次被控后 → `CodeRefresh`）；
- `访问密码 [修改]`：两遍输入一致后走 `PasswordRecord::new_fixed`——**至少 12 字符，更短在核心里拒绝**（裁决 R-2A-6）；输入框旁一个「生成」按钮一键给 16 字符；界面一行说明拒绝原因：「至少 12 个字符：短密码会在冒充的机器上被离线猜出来」；修改后清掉 limiter 的成功记录不改失败计数；
- `加入设备列表，可通过设备列表远控` 卡片（可信设备列表 + 每行移除）。

提示对话框的 `trust-offered`/`trust-checked`/`trust-changed(bool)` 接线：允许时勾选则 `TrustedDevices::grant(remote, granted)`。串流窗口控制中心加「安全」行（`center_items` 两个叶子：`已信任此设备`（勾选态 = 对端在名单里；点击切换）、`被控端身份`（note = 对端节点 id 缩写 + pin 状态，只读））。

**Files:**
- Modify: `crates/yq-app-desktop/ui/settings_security.slint`、`crates/yq-app-desktop/src/settings_ui.rs`、`crates/yq-app-desktop/src/controlled.rs`（装配读 auth_mode；提示回调接 trust-changed）、`crates/yq-app-desktop/src/controller.rs`（`center_items` 加「安全」行及其叶子数据）、`crates/yq-app-desktop/src/ui.rs`
- Modify: `crates/yq-app-desktop/tests/auth_flow.rs`（追加用例）

**Interfaces:**
- Consumes: 外壳的 `settings-section`、`settings_security.slint` 的占位 `Card` 与既有控件（`CheckBox`/`ToggleSwitch`/`SecondaryButton`/`LineEdit`、`Theme` 色值）、`trust-offered`/`trust-checked`/`trust-changed`、`center_items(&StreamWindow) -> Vec<CenterItem>`（`CenterItem`/`CenterLeaf`/`center-items` 的形状由 `ui-shell-brief.md` Task S2 定死；**前置：外壳 Task S2 合入后 Task 11 才可开工——当前 `p2ui@5b0aa63` 只有 S1**，`stream_window.slint` 还是旧浮动工具栏）、Task 2 的 `FIXED_PASSWORD_MIN_LEN`/`AuthError::TooShort`。
- Produces（`yq_app_desktop::settings_ui`）:

```rust
pub struct SecuritySettings { pub code: bool, pub prompt: bool, pub dual: bool, pub refresh: CodeRefresh }
/// refresh 的单一事实源在 password.json（Task 3），所以读取要两个存储。
pub fn load_security(settings: &SettingsStore, passwords: &PasswordStoreFile) -> SecuritySettings;
pub fn save_security(settings: &SettingsStore, passwords: &PasswordStoreFile, s: SecuritySettings) -> Result<(), AppError>;
/// 走核心的 `PasswordRecord::new_fixed`：不足 FIXED_PASSWORD_MIN_LEN 返回 TooShort
/// （界面把它翻译成那行说明）。注册码级别的低价值机密不管——这是访问密码。
pub fn set_fixed_password(store_dir: &Path, code: &str) -> Result<(), AppError>;
pub fn clear_fixed_password(store_dir: &Path) -> Result<(), AppError>;
/// 一键生成 16 字符（同临时验证码的 31 字符无易混字符表，getrandom）。
pub fn generate_fixed_password() -> Result<String, AppError>;
pub fn trust_current(store_dir: &Path, remote: &EndpointId, permission: u8, name: &str) -> Result<(), AppError>;
pub fn untrust(store_dir: &Path, remote_json: &str) -> Result<(), AppError>;
```

- [ ] **Step 1: 写失败的测试**（`tests/auth_flow.rs` 追加。**前置：外壳 Task S2 已合入**——本任务的控制中心「安全」行读 `center_items`，那是 S2 的交付；S2 未合入时先做安全分区、访问密码与信任接线，控制中心行留到最后接）

`security_settings_round_trip`（含 `SettingsFile.registration_code` 与服务器地址一起存/读的断言——Task 10 的设置›网络走同一个 store）；`dual_mode_requires_both_steps`（装配层：dual 为真时，答对验证码的连接仍收到 `Authorizing`——提示回调被调、同意后才 `Welcome`；用 Task 4/5 的端到端函数在进程内跑）；`trust_checkbox_adds_the_peer`（提示同意 + trust-checked → `TrustedDevices::list` 多一条、permission = 实际授予的）；`trust_follows_the_node_key_not_the_short_id`（同一节点换注册得到新短 ID 后，仍免提示；Review Focus 6）；`a_fixed_password_is_stored_only_as_a_record`（`password.json` 字节不含明文）；`a_short_fixed_password_is_refused_with_the_explainer`（`set_fixed_password` 11 字符 → `AuthError::TooShort`，UI 层把它翻成那行说明文案常量）；`the_generated_password_is_sixteen_strong_characters`（`generate_fixed_password()` 长度 16、只含 31 字符表、`new_fixed` 接受）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test auth_flow`
Expected: 新用例编译失败。

- [ ] **Step 3: 实现**

`settings_ui.rs` 按 Produces；三个 .slint 分区把占位卡换成真实内容（控件与色值只出自外壳的 `theme.slint`/`widgets.slint`：`Card`、`CheckBox`、`ToggleSwitch`、`SecondaryButton`、`LineEdit`、`Theme` 的 `card-pad`/`text-*`，不自造样式）；提示回调把 `trust-changed` 的值存进装配态、`allow-control`/`allow-view` 时若勾选则 `trust_current`；`center_items` 的「安全」行（叶子 `security-trusted`、`security-identity`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test auth_flow`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Commit: `feat(app): security settings, trusted devices and prompt trust checkbox`

### Task 12: 局域网发现：mDNS 宣告与按地址直连

设计 7.2 的局域网直连。被控端宣告 `_yqdesk._udp.local`（TXT: `id=<节点公钥 base64>`），主控端浏览后按"IP/主机名"输入连接：输入命中本机浏览缓存 → 用缓存里的节点 id + 地址直拨（不经服务器、无中继）；未命中 → `assist-hint`「未找到局域网设备」。`settings_network` 的局域网发现开关控制宣告（关掉即 unregister）。真实组播需要真网卡：进程内用 fake 驱动测试，真发现进清单。

**Files:**
- Create: `crates/yq-core/src/discovery/mod.rs`
- Modify: `crates/yq-core/src/lib.rs`（`pub mod discovery;`）、`crates/yq-core/Cargo.toml`（mdns-sd）、`Cargo.toml`（工作区 1 行）、`crates/yq-app-desktop/src/controlled.rs`（宣告任务）、`crates/yq-app-desktop/src/controller.rs`（LanAddress 分发）、`crates/yq-app-desktop/src/settings_ui.rs`（网络分区的发现开关）、`crates/yq-app-desktop/ui/settings_network.slint`（发现开关 + 状态行）

**Interfaces:**
- Consumes: `mdns_sd::{ServiceDaemon, ServiceInfo, ServiceEvent}`；`Endpoint::watch_addr()`（`REG\iroh-1.7.0\src\endpoint.rs:1348`）取直接地址与端口；Task 3 的 `SettingsFile.lan_discovery`。
- Produces（`yq_core::discovery`）:

```rust
pub const SERVICE_TYPE: &str = "_yqdesk._udp.local.";
pub const SERVICE_PORT_FALLBACK: u16 = 0;   // 拿不到端口就不宣告（addr 为空时）
#[derive(Clone, Debug, PartialEq)]
pub struct LanDevice { pub id_b64: String, pub addr: SocketAddr }
/// 宣告句柄：drop 即 unregister。addr 变化由调用方重新 announce（先停旧的）。
pub struct Announcer { /* daemon + ServiceInfo */ }
impl Announcer {
    /// instance 名 = "YQdesk-<短 ID 或 id 前 6 位>"；TXT: id=<EndpointId 32 字节的 base64（URL_SAFE_NO_PAD）>。
    pub fn announce(instance: &str, id: &EndpointId, addr: SocketAddr) -> Result<Announcer, DiscoveryError>;
    pub fn stop(self) -> Result<(), DiscoveryError>;
}
/// 浏览一个窗口期，去重返回（同一 id 取最新地址）。
pub fn browse(window: Duration) -> Result<Vec<LanDevice>, DiscoveryError>;
/// 输入（IP 或 缓存里的主机名）→ 缓存命中的设备；供 controller 的 LanAddress 分发。
pub fn resolve_input(input: &str, known: &[LanDevice]) -> Option<LanDevice>;
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError { #[error("mdns: {0}")] Mdns(String), #[error("config: {0}")] Config(String) }
/// EndpointAddr 组装：`EndpointAddr::from_parts(id, [TransportAddr::Ip(addr)])`——
/// 变体名是 `Ip` 不是 `ip`；两个结构体都是 `#[non_exhaustive]`，字段构造在
/// crate 外编译不过（E0639），必须走构造器（`EndpointAddr::new(id).with_ip_addr(addr)` 同效）。
pub fn lan_endpoint_addr(device: &LanDevice) -> Result<EndpointAddr, DiscoveryError>;
```

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/src/discovery/mod.rs` 的 `#[cfg(test)]`：`txt_id_round_trips`（announce 用的 TXT 编码 ↔ 解码）；`resolve_input_matches_ip_and_ignores_case_of_host`（IP 精确、主机名不区分大小写）；`lan_endpoint_addr_carries_the_socket`。真实的组播宣告/浏览是 `#[ignore]` 的 `a_real_mdns_round_trip_needs_a_network_interface`（文档注明：需要一块在网网卡，证明"另一进程能 browse 到本进程宣告的 id"）——进清单。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --lib discovery`
Expected: 编译失败。

- [ ] **Step 3: 实现**

`Announcer`/`browse` 用 mdns-sd（`ServiceDaemon` 全局一个；`browse` 里 `timeout(window)` 收事件；TXT 属性用 `HashMap::from([("id".to_string(), …)])`——0.23 的元组数组实现已移除）。app：被控端在 `watch_addr()` 首个带端口的地址出现后宣告（addr 变化 → stop + re-announce）；主控端 `connect()` 的 LanAddress 分发：`browse(Duration::from_secs(2))` → `resolve_input` → `lan_endpoint_addr` → `connect_controller_addr`（阶梯照旧：可信/验证码/弹窗）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --lib discovery`
Expected: PASS（`#[ignore]` 的那条不计）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(core): lan discovery over mdns with announce and browse`

### Task 13: 换网：会话守护、宽限重连与中继限码

设计 7.2 的换网要求：10 s 内恢复的会话必须还在、用户无感。三层：QUIC 层（keep-alive 5 s / 空闲 30 s，已在 `endpoint.rs`，无需改）；监控层——`Connection::path_events()` 的 `PathEvent::Closed/Selected`（`REG\iroh-1.7.0\src\socket\remote_map\remote_state\path_watcher.rs:55`，入口 `endpoint/connection.rs:1232`）驱动状态条「网络切换中…」，不拆管线；守护层——连接真断时 `supervise_sessions` 自动重连：先目录重查地址（地址变了也对上），断开前 120 s 内的会话对象进 `GraceTrust`（Task 2），重连走同一阶梯的 trusted 臂 → 不弹窗。这一切都读**主进程里的活会话**（Task 10 的 R-2A-8 重构是前提）：状态条、守护的重连、设备页的信息条（跟随选中设备的 `controlled` 标志——那台设备正被本机控制，重连期间它不闪断）、窗口级 `being-controlled`（本机被控，远程协助页显示，重连不断它）。中继会话的起步码率封顶 `RELAY_BITRATE_CAP_KBPS = 20_000`（设计 7.2"走中继限码率"；会话建立时按 `path_kind()` 一次性钳制，路径升级回直连不回补——第 3 步的自适应管动态）。

**Files:**
- Modify: `crates/yq-core/src/transport/controller.rs`（`supervise_sessions`/`SessionEvent`）、`crates/yq-core/src/transport/controlled.rs`（`ControlledSession::path_kind()`）
- Modify: `crates/yq-app-desktop/src/controller.rs`（守护驱动 + 状态条 + `capped_bitrate_kbps`）、`crates/yq-app-desktop/src/controlled.rs`（会话结束记住对端进宽限 + 会话码率钳制）
- Create: `crates/yq-core/tests/network_switch.rs`
- Modify: `crates/yq-app-desktop/tests/auth_flow.rs`（中继限码的纯函数断言）

**Interfaces:**
- Consumes: `ImpairNetwork::blackout`（`crates/yq-core/src/transport/impair.rs:504`；恢复 = 再 `blackout(Duration::ZERO)`）、`connected_pair_on_with`、Task 2 的 `GraceTrust`、Task 5 的 `connect_controller_addr`、`Connection::path_events()`。
- Produces:

```rust
// transport/controller.rs
pub const RESUME_GRACE: Duration = Duration::from_secs(120);
pub enum SessionEvent {
    Connected(ControllerSession),            // 首连与每次重连都发
    Down { reason: String },                 // 连接断了；守护正在重试
    GivenUp(ConnectError),                   // 用户主动取消（shutdown）之外的终局
}
/// 循环：connect → Connected → 等 wait_closed → Down → 退避（500 ms 起、翻倍、封顶 5 s、
/// 一次活过 30 s 的会话把退避复位）→ 再 connect，直到 shutdown。重连前做什么（重查目录等）
/// 在 connect 闭包里，守护不关心。
pub fn supervise_sessions<C, F>(connect: C, events: mpsc::Sender<SessionEvent>,
                                shutdown: watch::Receiver<bool>)
where C: FnMut() -> F + Send + 'static, F: Future<Output = Result<ControllerSession, ConnectError>> + Send + 'static;
// transport/controlled.rs
impl ControlledSession {
    /// 选中路径的类型（与 ControllerSession::connection_info 同源：conn.paths() 的 selected）。
    pub fn path_kind(&self) -> PathKind;
}
// app controller.rs
/// 会话起步码率：走中继时钳到 RELAY_BITRATE_CAP_KBPS（20 000 kbps），直连原样。
pub const RELAY_BITRATE_CAP_KBPS: u32 = 20_000;
pub fn capped_bitrate_kbps(requested: u32, path: PathKind) -> u32;
```

- [ ] **Step 1: 写失败的测试**（`tests/network_switch.rs`，`testutil` 特性 + 损伤链路 + `timeout`）

- `an_eight_second_blackout_keeps_the_session_and_shows_no_disconnect`：`connected_pair_on_with(Profile::CLEAN, ..)` 建会话 → `network.blackout(Duration::from_secs(8))` → 8.5 s 后恢复 → **同一个** `ControllerSession` 上再收帧（seq 前进）、`session.wait_closed()` 未完成；期间 `connection_info().path` 的 `rtt_ms` 可能是 None 但会话对象没换（Review Focus 5 的主钉）。
- `a_lost_connection_reconnects_within_the_grace_window_without_a_prompt`：黑掉 35 s（> 30 s 空闲超时）→ 连接断 → 受控端把对端 `GraceTrust::remember(granted, RESUME_GRACE)`（受控端 hooks 的 trusted 闭包查宽限）→ 主控端 `supervise_sessions` 的第二次 `Connected` 事件到达且总耗时 < 45 s；受控端提示回调计数为 0（没弹窗）。
- `a_reconnect_outside_the_grace_window_prompts_again`：宽限过期（测试注入 1 s 的 ttl）后再连 → 提示回调被调（计数 1）。
- 中继限码是纯函数，放 `tests/auth_flow.rs`：`a_relay_session_is_rate_capped_in_the_config`（`capped_bitrate_kbps(80_000, PathKind::Relay) == 20_000`；`capped_bitrate_kbps(8_000, PathKind::Direct) == 8_000`；`capped_bitrate_kbps(15_000, PathKind::Relay) == 15_000`——低于上限不放大）；Debug 构建即跑，无性能界限。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --features testutil --test network_switch`
Expected: 编译失败（`supervise_sessions`/`path_kind` 不存在）。

- [ ] **Step 3: 实现**

`supervise_sessions` 按 Produces 的循环；`path_kind()` 复制 `connection_info()` 的路径判别三分支；app：Task 10 的 `controller_flow` 改为消费 `SessionEvent`（`Connected` → 换新会话对象重建接收管线、状态条恢复；`Down` → 状态条「网络切换中…」，不退出串流窗口；用户点断开 → shutdown）——都在主进程里（R-2A-8），设备行的 `controlled` 标志与窗口级 `being-controlled` 在 Down/Connected 之间不动（重连不闪断被控状态）；`stream()` 的 `SenderConfig.bitrate_kbps` 经 `capped_bitrate_kbps(opts.bitrate_kbps, session.path_kind())` 钳制。受控端在会话结束——`wait_closed()` 返回或连接丢失——时 `grace.remember(session.remote_id(), granted, RESUME_GRACE)`（接受时也记一次，覆盖秒级重连；宽限期从断开起算，S3：按接受时刻计的 TTL 会在长会话断开时早已过期，重连就会弹窗）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --features testutil --test network_switch && cargo test -p yq-app-desktop --test auth_flow`
Expected: PASS（35 s 用例在 debug 下较慢，限时放宽到 60 s 的 `timeout`，断言写明）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets --features testutil -- -D warnings && cargo test -p yq-core`
Commit: `feat(transport): session supervision, grace reconnect and relay bitrate cap`

### Task 14: 基准：directory 场景与 M1/M5 的命令

两个出口条件在这里"欠着数字、备好命令"（简报第 1 节）：**M1 换网保持率 ≥ 99%** 与 **M5 首帧中位数 ≤ 500 ms（跨网络）**。进程内能给的：`yq-server` 起在回环（真 HTTP + 真 SQLite），目录注册/查询走真客户端；媒体走损伤链路（`testutil`，假上屏器，不开窗）。命令与门槛进 `--check`；跨网络的真实数字标"未验证"，进清单。

**Files:**
- Create: `crates/yq-bench/src/directory.rs`
- Modify: `crates/yq-bench/src/lib.rs`（`Command::Directory(DirectoryArgs)` + match 臂）、`crates/yq-bench/Cargo.toml`（依赖 yq-server）、`crates/yq-bench/src/report.rs` 不动（复用）
- Modify: `tools/check.ps1`、`tools/check.sh`（若 Task 7 未加则此处补）

**Interfaces:**
- Consumes: `yq_server::{run_api, ServerOpts, RelayOpts}`、`HttpDirectory`、`connected_pair_on_with`、`ImpairNetwork::blackout`、Task 5 的 `connect_controller_addr`、Task 4 的 `accept_controller_auth`、`yq-bench` 既有的场景线程与报告写盘（`scene.rs`/`report.rs`）。
- Produces（CLI）:

```
cargo run -p yq-bench --release -- directory \
    --runs 20 --keep-runs 20 --cut-secs 8 --report docs/bench/reports/phase2a-directory.json --check
```

- `--runs N`：N 次"注册双方 → 按短 ID 查询 → 连接 → 首帧"的完整流程，每次新进程内服务器与损伤链路；报 `first_frame_ms` 的 p50/p95 与分解（lookup、dial、handshake、first frame）。`--check` 断言：p50 ≤ 500 ms（M5 的绝对值；进程内回环远好于此，这一条是回归地板，标签 `in-process-loopback`，与 M5 的真实"跨网络"判定分开——真实判定进清单）。
- `--keep-runs N`：N 轮"会话建立 → `blackout(8 s)` → 恢复 → 断言同一会话继续出帧、无重连、无提示"（Task 13 的判据）；报 `keep_rate = 通过轮数 / N`。`--check` 断言：`keep_rate ≥ 0.99`（M1；进程内应到 1.0，真实换网进清单）。
- `--cut-secs` 默认 8（< 10 s 的设计要求）；`--keep-runs 0` 跳过 M1 部分。

- [ ] **Step 1: 写失败的测试**（`crates/yq-bench/tests/directory_bench.rs`：`--runs 2 --keep-runs 1 --cut-secs 1` 的小规模运行返回 0 且报告 JSON 里有 `first_frame_p50_ms`、`keep_rate`、`network_label = "in-process-loopback"` 字段；`timeout(120 s)`）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-bench --test directory_bench`
Expected: 编译失败（`Command::Directory` 不存在）。

- [ ] **Step 3: 实现场景**

场景骨架照 `weaknet.rs` 的进程内形态（两管线同进程、假上屏器）；服务器用 `run_api`（tempdir 的 db、中继关）；受控端 hooks：trusted 闭包只认主控端注册的公钥（自动放行，等效今天的 auto-accept）；M1 部分复用 Task 13 的判据（黑 8 s 后 5 s 内恢复出帧）。

- [ ] **Step 4: 跑测试确认通过、跑一次正式场景**

Run: `cargo test -p yq-bench --test directory_bench && cargo run -p yq-bench --release -- directory --runs 20 --keep-runs 20 --cut-secs 8 --report docs/bench/reports/phase2a-directory.json`
Expected: PASS；报告写盘，数字如实记录（不设"必须 ≤500/≥99%"以外的新门槛）。进程内的 `--check` 地板若与实测差一个量级，按实测收紧并在提交信息里写明收紧值与出处（命令与 JSON）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-bench -p yq-server --all-targets -- -D warnings && cargo test -p yq-bench`
Commit: `feat(bench): directory scenario for m1 keep rate and m5 first frame`

## 完成定义

- 14 个任务全部完成，每个任务的门禁（fmt、clippy `-D warnings`、`cargo test` 于所碰 crate）通过后各自提交；分支 `phase2a-connect`（从基分支切出，基分支 = `phase1c-weaknet` + 特性协商地基 + UI 外壳），不推送，由控制者按 2A → 2B → 2C 合入。
- `tools/check.ps1` 与 `tools/check.sh` 全绿（yq-server 已进两个门禁）；CI 文件未改，第一次推送时的行为标"未验证"。
- 协议：两个新变体有快照、有兼容测试；既有快照文件逐字节不变；`PROTOCOL_VERSION` 仍为 2。
- 机密：全仓 `grep` 无验证码/密码明文进日志或 Debug 的路径；`auth_flow.rs` 的不落盘断言在门禁里跑。
- M1/M5：基准命令可跑、`--check` 门槛生效、报告 JSON 落在 `docs/bench/reports/`；文档里凡出现这两个数字处都标 `in-process-loopback` 或"未验证"。
- Docker 文件存在且经书面检查，标注"未验证"。
- 不做的事清单里的每一项确实没做（`git diff --stat` 对得上演示：无 `yq-core/src/file|audio`、无 `stream_window.slint` 的工具栏重排、无遥测代码）。

## 留给正式测量的清单

每一项是一个 `#[ignore]` 测试或一次人工测量，命名要证明的事与需要的条件；都不阻塞任何任务。

- **M1 真实换网**（本机有线 + Wi-Fi 7 双网卡）：`#[ignore]` 的 `a_real_network_switch_keeps_the_session`（`crates/yq-core/tests/network_switch.rs`，文档注明：两块网卡各连一个网络，会话中来回切换，证明"会话保持、无重连弹窗、画面恢复"；对应设计 8 节 M1 的真实口径）。命令：`cargo test -p yq-core --features testutil --test network_switch -- --ignored`。
- **M5 真实跨网络首帧**（第二台 Windows 电脑 + 部署好的 yq-server）：`yq-bench directory --runs 20` 在两台机器上跑，中位数对照 500 ms/95 分位 1.5 s。`#[ignore]` 测试 `a_first_frame_over_the_internet`（需要第二台机器与非回程网络）。
- **端口映射**（真实路由器后面的网络）：`#[ignore]` 的 `a_port_mapping_is_announced`（证明 iroh 的 portmapper 在 NAT 后取得 UPnP/PCP/NAT-PMP 映射并出现在 `watch_addr()`；需要可写映射的路由器）。iroh 1.7 事实：三种都支持且默认开（`REG\iroh-1.7.0\src\endpoint.rs:851-862`、`portmapper.rs:20-33`）。
- **mDNS 真发现**（一块在网网卡）：`#[ignore]` 的 `a_real_mdns_round_trip_needs_a_network_interface`（Task 12）。
- **纯中继稳态吞吐与 20 Mbps 封顶的画质效果**（两台不能直连的机器）：设计 7.2 的"待验证"，第 3 步的吞吐工作项一并测。
- **Docker 部署**（装了 docker 的机器）：`deploy/docker-compose.yml` 第一次真实 `up`；健康检查打 `/health`；然后跑一次 `yq-bench directory` 对着这台服务器。
- **目录与中继的 TLS 终结**（生产部署）：反代 + 证书后重跑注册/连接冒烟。
- **`yq-core` 四目标 `cargo check` 带上 reqwest 的 aws-lc-rs 树**（`x86_64-unknown-linux-gnu`、`x86_64-apple-darwin`、`aarch64-apple-darwin`）：本机只验过 MSVC 构建；aws-lc-sys 声称支持这些目标，CI 的 cross-target 作业是它的第一次证明（N6）。
- **QUIC 中继**（反代加了 TLS 证书的部署）：`--relay-quic` 在有证书时真实启用并跑通一次 QUIC 中继连接（v1 默认关，见 Task 8 的 B2）。
