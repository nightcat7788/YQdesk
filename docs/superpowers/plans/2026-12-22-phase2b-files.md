# 第 2 步计划 B：文件传输（协议、引擎、双向窗口、拖放与 M3 基准）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 按设计 7.7 做基础版文件传输：协议（offer/answer/cancel/done/error、分块帧、远端浏览）、`yq-core/src/file/` 引擎（每文件 4 条并行可靠流、最低优先级、断点续传、取消、磁盘写背压）、按 UU 参考版式的文件传输窗口（本机 | 远程两个浏览器、发送 →/← 发送、传输列表）、三个入口（设备页 文件传输、控制中心 更多 › 文件传输、往串流窗口画面拖文件），以及 `yq-bench file`（两进程回环吞吐 + 限速链路场景，`--check` 编码 M3：≥ 链路带宽的 90%）。M3 的真实数字 owed（需要第二台机器的千兆局域网），命令与门禁本计划交付。

**Architecture:** 文件是会话里的一种新流（`StreamKind::File = 4`）加一组追加到 `ControlMessage` 的控制消息。发送端先整读一遍文件算 SHA-256，发 `FileOffer`；接收端把名字约束在接收目录之内（拒绝逃逸、Windows 保留名）、落盘到 `<name>.part.yq`（带范围记录的 JSON sidecar），答 `FileAnswer`（带 `resume_offset`）；发送端按 4 条流的步长交错发块（每块带绝对偏移，乱序到达也能就地写）；收齐后接收端整读校验哈希，发 `FileDone`。流优先级用现有 `priority::LOW`（-1）：noq 的调度器按优先级组严格排序，文件只拿视频和输入剩下的带宽——Task 7 在进程内限速链路上验证视频不吃亏。引擎不挑会话类型：本地 trait `FileTransport`（`open_stream` + `send_control`）由 `Arc<ControllerSession>` 与 `Arc<ControlledSession>` 各实现一份，控制消息与入站流由应用侧的两个泵喂给引擎。窗口是独立的 Slint 顶级窗口，界面外壳（S1/S2）的属性与回调名是它的接口。

**Tech Stack:** 沿用现有栈（Rust stable MSVC、edition 2024、iroh 1.7、tokio、tracing、thiserror、serde_json、getrandom——全部已在 yq-core）。新增一个依赖：`sha2` 0.11.3（MIT OR Apache-2.0，`cargo info` 核对；计划 2A 列了同一个 crate 同一版本，谁先合并谁加工作区行）。拖放用已启用的 slint 特性 `unstable-winit-030` 的再导出 `slint::winit_030`（Slint 1.19 的 `DropArea` 只处理窗口内拖拽，不收 OS 文件拖放——`REG\i-slint-core-1.19.1\items\drag_n_drop.rs`；winit 钩子在 `REG\i-slint-backend-winit-1.19.1\lib.rs:1169-1260`）。不引入任何 GPL/AGPL 依赖；yq-core 不新增界面或 Windows 依赖。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。直接依据：2.1 的 M3（文件传输速度 ÷ 链路带宽 ≥ 90%）；7.2 的"窗口与吞吐"段与它引的回环事实（`docs/spikes/2026-12-16-spike-b-iroh-transport.md`、`docs/spikes/reports/iroh-tp-loopback-*.json`：256 KB 分块、4 条并行流 p50 1410 Mbps、窗口加大无增益）；7.3 的通道表（文件：每个文件若干条并行流、可靠、最低优先级）与"流优先级"段；7.7 的文件传输行（基础版、双向、多块并行、拖拽、断点）；7.10 的工具栏"文件"入口；7.11 的基准与损伤垫片；7.12 的工程约束（协议只追加、模糊测试、限界）；10 节留给实现者的项。界面版式与用词依据 `.superpowers/sdd/2026-12-22-phase2-plan/ui-reference.md` §5 与 `ui-shell-brief.md`（外壳属性/回调名）。iroh 的事实全部引 1.7 源码（下文 `REG` = `%USERPROFILE%\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\`）。

## Global Constraints

计划 A/B/C 的全局约束原样有效（工具链、最低系统、依赖许可、`yq-core` 不依赖界面与 Windows、clippy 零警告、单文件不超过 2000 行、`tracing` 不用 `println`、类型化错误、网络与解析路径无 `unwrap`、测试是交付物、验证不了的标"未验证"、自动化测试不碰用户的输入和剪贴板）。以下是本计划新增或改动的：

- **协议版本不变，仍是 2。** `ControlMessage` 只在末尾追加本计划"文件结构"列出的 10 个变体（合并时接在 2A 的变体之后）；`stream.rs` 只加 `StreamKind::File = 4`，其余一字不动（`StreamKind::Audio = 5` 是 2C 的）。旧对端靠既有的 `Unknown` 跳过与"停掉未知 kind 的流"保持兼容。
- **写边界是安全边界。** 对端给的文件名只当单个路径成分接受（无分隔符、无 `..`、无盘符、无 Windows 保留设备名、无结尾点/空格、无控制字符、≤ 255 字节），违规一律 `FileReject::NameRejected` 拒绝，绝不静默改写；收到的文件永远不被执行；接收目录之外的任何写入都是缺陷。
- **日志只记用户在界面上选择展示的名字**（文件名与传输状态），不记本机绝对路径；传输列表的路径列是界面显示，不是日志。Debug 输出不含本机绝对路径。
- **上限纪律**：块长上界 `FILE_CHUNK_MAX_LEN`（= `FILE_CHUNK_LEN`）、文件上界 `FILE_MAX_SIZE = 16 GiB`、列表条目上界 `FILE_LIST_MAX_ENTRIES = 224`（实测每个条目 280 B，29 + 233 × 280 = 65,269 B 是 64 KiB 框内的上限；224 给非空 `path`/`error` 留余量）、块偏移上界（`offset + len` 不得超过 offer 的 `size`）、名字上界 255 字节。每个解析入口先查上限再分配（共享 `decode` 的 `Limit` 或手写帧的显式检查）。
- **外壳先行**：应用任务建立在 UI 外壳（`.worktrees/p2ui`，Task S1 已合、S2 按 brief 的属性/回调名）与特性协商地基任务（`Features { flags }`、`protocol/features.rs`、两侧 `peer_features()`）之后的树上。应用任务只往外壳的位子里填东西；S2 未合入时，控制中心的行按 brief 的名字写。
- **特性门**：`FEATURE_FILE_TRANSFER` 的流与消息只对宣告了该位的对端开启（引擎与钩子都查 `peer_features`）；对端什么都没宣告（旧构建）时功能在本端就地拒绝，不开流。本计划在 **Task 8** 把该位加进 `our_features()`——唯一的开关动作，在那之前所有端到端测试都用手工宣告的对端。
- **验证全部无头**：每条测试 `tokio::time::timeout` 兜底；数值门槛区分 debug/release 地板的写明；需要第二台机器、真实路由器或换网操作的一律 `#[ignore]` 并入"留给正式测量的清单"。
- **性能数字的规矩**：吞吐只在 release、`--cap-mbps` 限速链路上判 M3 的 90% 门槛；进程内数字标"in-process"，不与跨网络的数字互比。`yq-bench file` 的 `--check` 没有限速值就报错退出（回环没有"链路带宽"可除）。
- **分支**：`phase2b-files`，从特性地基与外壳合入后的基分支切出（合并次序 2A → 2B → 2C，遵守简报）；并行任务各用 `.worktrees/<任务名>` 工作树。不推送；并入主线前由控制者决定。

## Review Focus

设计隐含、但没有哪个任务的测试会顺带覆盖、最可能伤到使用者的七种情况。每行在拥有那段代码的任务里钉了测试。

1. **对端的名字逃出接收目录**（`..\..\x.exe`、`C:\tmp\x`、`CON`、结尾点、备流 `:`）。应该发生的：不落盘、不分配、回 `NameRejected`、本端传输列表记一行失败。Task 2 的 `a_peer_name_never_leaves_the_directory`、`reserved_device_names_are_rejected`、`a_trailing_dot_or_space_is_rejected` 钉住它；Task 1 的模糊测试守住解析层。
2. **取消之后流还开着、磁盘还在写**（用户点了取消，4 条流和写盘任务继续跑到文件结尾）。应该发生的：取消即刻停写、RESET 流、删 sidecar，本端和对端的状态都变成"已取消"。Task 6 的 `a_cancel_frees_the_streams_and_the_file_handle`、`the_peer_hears_the_cancel` 钉住它。
3. **大文件把视频挤死**（千兆链路上传文件时画面卡成幻灯片）。应该发生的：文件流最低优先级，视频帧间隔与不传文件时几乎一样；测量说优先级不够时才轮到主动暂停。Task 7 的 `video_keeps_its_cadence_while_a_file_crawls` 钉住它（进程内限速链路，release 门槛 0.9×、debug 地板 0.5×）。
4. **续传把半个文件当完整文件**（重连后从 sidecar 续传，块序号对不上、或哈希没过就交了文件）。应该发生的：续传只认 (sha256, size) 相同的 sidecar，收齐后整读校验，不过哈希就 `HashMismatch` 失败，绝不发 `FileDone`。Task 6 的 `a_resumed_transfer_only_fills_the_gaps`、Task 2 的 `a_corrupted_part_file_fails_the_hash` 钉住它。
5. **对端宣告的长度决定内存**（伪造的块长、伪造的条目数、伪造的文件大小）。应该发生的：超上界的块帧被停流、超 `FILE_MAX_SIZE` 的 offer 被拒 `TooLarge`、列表解码受 `CONTROL_MAX_LEN` 限界。Task 1 的 `a_chunk_header_above_the_cap_is_rejected` 与模糊测试、Task 2 的 `an_offer_above_the_size_cap_is_refused` 钉住它。
6. **同名的第二个文件悄悄覆盖第一个**（连传两张 `report.docx`）。应该发生的：第二个落成 `report (2).docx`，第一个原样不动。Task 2 的 `a_second_file_with_the_same_name_is_renamed_not_overwritten` 钉住它。
7. **越界偏移把半个文件写成稀疏大文件**（伪造 offset ≥ size 的块）。应该发生的：`write_chunk` 拒绝越界、流停掉、传输 `Failed`。Task 2 的 `a_chunk_past_the_offered_size_is_rejected` 钉住它。

## 范围

做的：

- 协议（`protocol/file.rs` 新 + 追加）：`StreamKind::File = 4`；`ControlMessage` 末尾 10 个变体（文件结构一节逐字列出）；`FileEntry`/`FileListing`/`FileReject` 线上类型；分块帧 `[8B offset][4B len][bytes]` 的编解码与上限；快照与兼容测试、模糊测试。
- 引擎（`yq-core/src/file/` 新）：`names.rs`（名字安全与重名避让）、`sink.rs`（接收落盘、范围记录、sidecar 续传、整读哈希校验）、`source.rs`（整读哈希、按流步长读块）、`browse.rs`（列目录、建目录）、`engine.rs`（传输状态机、`FileTransport` trait、事件通道、取消/暂停/队列、特性门）。
- 传输钩子（共享文件，逐行见文件结构）：`StreamKind::File` 的流在两个会话里的路由，带特性位检查。
- 应用（填外壳的位子）：`ui/file_window.slint`（参考 §5 的版式：本机 | 远程、发送 →/← 发送、传输列表与四个全部操作）、`src/file_transfer.rs`（`FileWindowHandle`、引擎装配、本地浏览、拖放）、设备页 `file-transfer` 回调接线、控制中心 `more › file-transfer` 叶子、串流窗口画面上的文件拖放（winit 钩子）。
- 被控端接线（共享文件）：入站 File 流与 File* 控制消息喂引擎——自动应答浏览、自动收文件、应答拉取；被控端第一版没有自己的文件窗口界面。
- 基准：`yq-bench file`（两进程回环吞吐场景 + `--cap-mbps` 进程内限速场景）、报告、`--check`（M3 ≥ 90% × 上限）与合成报告的门槛测试。
- M3 的命令交付、数字 owed。

不做的（简报"保持小"与设计 7.7 基础版之外）：

- 文件夹传输（参考截图里有文件夹；7.7 说基础版。拖到文件夹给明确拒绝提示）、增量/差量复制、两台第三方设备经本机中转。
- 独立于桌面会话的"仅文件"会话（权限字节在冻结文件里，见 notes；设备页的文件传输先走"进入桌面 + 文件窗口"）。
- 自动暂停（视频饿死看门狗）：优先级预期够用，Task 7 测不过再立项。
- 接收方逐文件确认弹窗（无人值守收不了答案；见 Review Focus 与 notes 的决定）。
- 远端磁盘空余量检查、盘符枚举（std 没有接口；路径框可以手输 `D:\`）。
- 传输限速、跨进程重启的续传声明（sidecar 落盘、失败与断线都保留它，但本计划只声明"同进程内重连续传"，重启后的续传不测也不承诺）。
- 图片/文件剪贴板（7.7 的"后面做"）。

## 文件结构

```
Cargo.toml                          改（共享）：workspace.dependencies 加 sha2 = "0.11"（若 2A 已加则跳过）
crates/
  yq-core/
    Cargo.toml                      改：dependencies 加 sha2.workspace = true
    src/protocol/stream.rs          改（共享，本计划的份）：StreamKind 加 File = 4
    src/protocol/control.rs         改（共享，追加）：枚举末尾 10 个变体 + impl Debug 十臂
    src/protocol/file.rs            新：FileEntry、FileListing、FileReject、分块帧、上限常量
    src/protocol/mod.rs             改（共享）：pub mod file; pub use 两行
    src/file/mod.rs                 新：模块声明、TransferView/FileEvent/FileEngineConfig 再导出
    src/file/names.rs               新：check_peer_name、collision_free、保留名表
    src/file/sink.rs                新：Sink（落盘、范围、sidecar、finalize 哈希校验）
    src/file/source.rs              新：hash_file、plan_transfer、send_stream（单条流的步长写）
    src/file/browse.rs              新：list_dir、make_dir
    src/file/engine.rs              新：FileEngine、FileTransport trait、FileEvent、TransferState
    src/lib.rs                      改（共享）：pub mod file; 一行
    tests/file_protocol.rs          新：变体快照、分块帧、列表上限
    tests/file_names.rs             新：本文件系统层（Task 2/3）的全部测试
    tests/file_engine.rs            新：端到端（回环会话）、取消、续传
    tests/file_priority.rs          新：限速链路上视频不吃亏（Task 7）
    tests/file_parse_fuzz.rs        新：分块帧与 FileListing 的模糊测试
    tests/snapshots/file_*.bin      新：本计划变体的快照（合并时随枚举次序重生成）
  yq-app-desktop/
    Cargo.toml                      不改（slint 的 unstable-winit-030 工作区已开）
    build.rs                        改（共享）：加一行 slint_build::compile("ui/file_window.slint").unwrap();（与现有两行同形）
    src/ui.rs                       改（本计划的份）：include file_window.rs + FileWindowHandle
    src/file_transfer.rs            新：引擎装配、本地浏览、拖放过滤、窗口接线
    src/controller.rs               改（增量）：center_items 的 more › file-transfer 叶子 + match 臂；
                                    会话接线里起引擎与两个泵
    src/stream_input.rs             改（共享）：既有 winit 钩子加 DroppedFile 一臂（R-2B-5）
    src/controlled.rs               改（共享）：入站循环把 Incoming::File 与 File* 控制消息交给引擎
    ui/file_window.slint            新：FileWindow（参考 §5 版式）
    tests/ui_file_window.rs         新：无头快照与断言
    tests/file_transfer_logic.rs    新：拖放过滤、接收目录解析（纯逻辑）
  yq-bench/
    src/lib.rs                      改（共享，逐行见下）：Command 加 File + 两个隐藏子进程角色
    src/file.rs                     新：两进程回环场景 + 限速场景 + check_file
    tests/file_cli.rs               新：参数解析与合成报告的 --check 测试
```

**本计划追加的 `ControlMessage` 变体**（合并时按 2A → 2B → 2C 的次序接在 2A 的变体之后；各计划相对次序不变）：

```rust
/// 主控端 ↔ 被控端：发起一个文件的传输。sha256 是发送端整读一遍算出的
/// 文件哈希，接收端收齐后整读校验；chunk_len 与 streams 告诉接收端写侧的
/// 形状。transfer_id 只在本会话内路由消息，续传按 (sha256, size) 匹配。
FileOffer { transfer_id: TransferId, name: String, size: u64, sha256: [u8; 32], chunk_len: u32, streams: u8 },
/// 对 FileOffer 的答复。accepted 为假时 reason 必有值；resume_offset 大于
/// 零表示接收端有同 (sha256, size) 的半成品，发送端从该偏移起跳过已有的块。
FileAnswer { transfer_id: TransferId, accepted: bool, resume_offset: u64, reason: Option<FileReject> },
/// 任一方：取消一个传输。双方立刻停写、RESET 自己的流、清状态。
FileCancel { transfer_id: TransferId },
/// 接收端 → 发送端：文件收齐、哈希校验通过、已落盘。
FileDone { transfer_id: TransferId },
/// 传输中途的失败（读写盘、连接、收不齐）。reason 说明原因。
FileError { transfer_id: TransferId, reason: FileReject },
/// 浏览对端的目录。path 为空 = 对端主目录；request_id 用于关联回复。
FileBrowse { request_id: u32, path: String },
/// FileBrowse 的回复：目录本身出错时 error 非空、entries 为空；超过
/// FILE_LIST_MAX_ENTRIES 时 truncated 为真。
FileListing(FileListing),
/// 在对端建目录，FileOpResult 回答。
FileMkdir { request_id: u32, path: String },
/// 请对端把它的一个文件发过来（界面上的 ← 发送）。对端成功时回
/// FileOffer（自己发起的传输），失败时回 FileOpResult。
FilePull { request_id: u32, path: String },
/// FileMkdir / FilePull 的失败回答；error 为空串表示成功。
FileOpResult { request_id: u32, error: String },
```

**需要改动的共享文件**（表外文件的每一处改动，逐行报给控制者；Task 4、Task 11 各自独立成任务，可以单独被否）：

- `Cargo.toml`（工作区）：`[workspace.dependencies]` 加一行 `sha2 = "0.11"`。2A 已加则本计划不再加（Notes 的依赖一节）。
- `crates/yq-core/src/protocol/stream.rs`：`StreamKind` 枚举加 `File = 4` 一个变体（简报指定给 2B 的份）。其余不动。
- `crates/yq-core/src/protocol/control.rs`：枚举末尾追加上面 10 个变体；`impl Debug` 加对应十臂（字段无机密，按 derive 格式打印）；`CONTROL_MAX_LEN`、长度前缀、解码上界全部不动。
- `crates/yq-core/src/protocol/mod.rs`、`src/lib.rs`：`pub mod file;` 与 `pub use file::{FileEntry, FileListing, FileReject, TransferId, …}`、`pub mod file;` 各一行。
- `crates/yq-core/tests/protocol_snapshots.rs`：`cases` 数组追加本计划 10 个变体的条目（快照名 `file_offer_v1.bin` 等），追加次序在 2A 的条目之后；一次性生成测试用完即删（模式同 2A Task 1）。
- `crates/yq-core/src/transport/controller.rs`（Task 4）：`uni_dispatcher_within` 加一个分支——kind 为 `StreamKind::File` 且对端宣告了 `FEATURE_FILE_TRANSFER`（流到达时读地基持有的 peer-features 共享单元的现值）时，把 `RecvStream` 原样投进新加的 `file_rx` 队列（`mpsc::channel(FILE_STREAM_QUEUE = 16)`，与 `clipboard_rx` 同形）；队列满就停流计数，不阻塞分派。`ControllerSession` 加 `pub async fn next_file_stream(&self) -> Option<RecvStream>`（镜像 `next_clipboard`）。不加字段到任何已有变体、不改握手次序。
- `crates/yq-core/src/transport/controlled.rs`（Task 4）：`next_incoming_within` 的 kind 判定加一支——`StreamKind::File` 且 `self.peer_features().has(FEATURE_FILE_TRANSFER)` 且 `self.granted == permission::CONTROL`（与输入/剪贴板同闸）时返回新变体 `Incoming::File(RecvStream)`；条件不满足时照旧停流计数。`Incoming` 枚举加一个变体（追加在末尾）。
- `crates/yq-app-desktop/build.rs`：加一行 `slint_build::compile("ui/file_window.slint").unwrap();`（与现有两行同形）。
- `crates/yq-app-desktop/src/stream_input.rs`（Task 10）：既有的 `on_winit_window_event` 钩子（:802，全窗口唯一一个槽）加一臂 `WindowEvent::DroppedFile(p)`，把路径交给注入的拖放处理器（不注册第二个钩子——槽是 `Cell<Option<…>>`，后注册者整体顶掉前者，输入钩子会失效）。裁决 R-2B-5：一个串流窗口只有一个 winit 事件钩子；文件拖放走输入钩子。
- `crates/yq-app-desktop/src/controlled.rs`（Task 11）：入站流循环加 `Some(Incoming::File(recv)) => engine.on_stream(recv)` 一臂；控制订阅循环把 `File*` 变体转发给 `engine.on_control(&msg)`。不改 2A 的授权与连接流程。
- `crates/yq-app-desktop/src/controller.rs`（Task 10）：`center_items` 的 `more` 行 children 加 `CenterLeaf { id: "file-transfer", label: "文件传输", … }`；id→动作的 match 加 `("more", "file-transfer")` 一臂。设备页 `file-transfer(device-id)` 回调的接线在 2A 接 `enter-desktop` 的同一函数里（grep `enter-desktop`），紧随其后。不版式改动。
- `tools/check.ps1`、`tools/check.sh`：**不改**（没有新 crate；`cargo test -p yq-core` / `-p yq-app-desktop` / `-p yq-bench` 已覆盖新测试文件）。

## 并行分组

任务编号不等于执行顺序；本文档的任务已按执行顺序排好，从头到尾做就是对的。前置：特性协商地基（`Features`、`protocol/features.rs`、`peer_features()`）与 UI 外壳（S1/S2）已在基分支上；2A 先于本计划合并。

- **Task 1 最先，单独做**：协议是一切的地基，只碰 `protocol/` 与新测试文件。
- Task 1 之后两条车道并行：**核心车道** Task 2（`names.rs` + `sink.rs`，纯本地文件逻辑）→ Task 3（`source.rs` + `browse.rs`）→ Task 4（传输钩子，共享文件，等控制者批准）→ Task 5（引擎端到端）→ Task 6（暂停/取消/续传/队列）→ Task 7（优先级验证）→ Task 8（打开特性位）。**界面车道**在 Task 8 合入后起步：Task 9（文件窗口）→ Task 10（接线与拖放）；Task 11（被控端接线，共享文件）在 Task 6 之后随时可做，与界面车道并行。**基准车道** Task 12 依赖 Task 8，与界面车道并行。
- Task 2 与 Task 3 都不碰网络，可同时开两个工作树。
- Task 10 与 Task 12 都只依赖 8 及各自的车道前置，互不依赖。

---

### Task 1: 协议：File 流种类、10 个变体与分块帧

文件在线上由两种东西组成：控制消息（offer/answer/cancel/done/error 与浏览）走控制流，块走 `StreamKind::File` 的单向流。本任务把两样的字节定死并钉住：变体追加在枚举末尾，块帧是手写的小端布局（与帧头同一风格），每个解析入口的上限先于任何分配。

**Files:**
- Modify（共享）: `crates/yq-core/src/protocol/stream.rs`（`File = 4` 一个变体）
- Modify（共享）: `crates/yq-core/src/protocol/control.rs`（枚举末尾 10 变体 + Debug 十臂）
- Create: `crates/yq-core/src/protocol/file.rs`
- Modify（共享）: `crates/yq-core/src/protocol/mod.rs`（`pub mod file;` + re-export）
- Create: `crates/yq-core/tests/file_protocol.rs`、`crates/yq-core/tests/file_parse_fuzz.rs`、`crates/yq-core/tests/snapshots/file_*.bin`
- Modify（共享）: `crates/yq-core/tests/protocol_snapshots.rs`（cases 数组追加 10 条）

**Interfaces:**
- Consumes: `encode`/`decode::<LIMIT, T>`（`wire.rs` 的限界解码）、`encode_control`/`decode_control`、手写 `Debug` 的既有格式、`StreamKind` 的追加规则。
- Produces（`yq_core::protocol`，全部 re-export）:

```rust
pub type TransferId = [u8; 16];
pub const FILE_CHUNK_LEN: u32 = 256 * 1024;      // 探针测得最优的分块
pub const FILE_STREAMS: u8 = 4;                  // 每个传输的并行流数
pub const FILE_MAX_SIZE: u64 = 16 * 1024 * 1024 * 1024;
pub const FILE_NAME_MAX: usize = 255;
pub const FILE_LIST_MAX_ENTRIES: usize = 224;    // 233 是 64 KiB 框的实测上限；224 留路径余量
pub const FILE_CHUNK_HEADER_LEN: usize = 12;     // offset u64 le + len u32 le
pub const FILE_CHUNK_MAX_LEN: u32 = FILE_CHUNK_LEN;   // 别名：语义是上界，实现与分块同值
pub enum FileReject { Busy, TooLarge, NameRejected, IoFailed, Incomplete, HashMismatch, Cancelled }
pub struct FileEntry { pub name: String, pub is_dir: bool, pub size: u64, pub modified_ms: u64 }
pub struct FileListing { pub path: String, pub error: String, pub truncated: bool, pub entries: Vec<FileEntry> }
pub enum ChunkHeaderError { TooLarge }
pub fn encode_chunk_header(offset: u64, len: u32) -> [u8; FILE_CHUNK_HEADER_LEN]
pub fn decode_chunk_header(bytes: &[u8; FILE_CHUNK_HEADER_LEN]) -> Result<(u64, u32), ChunkHeaderError>
```

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_protocol.rs`：快照表（10 个变体各一条，值随意但固定）、布局断言、上限断言：

```rust
#[test]
fn control_file_variants_match_their_snapshots() { /* 模式同 protocol_snapshots：encode_control 后与 tests/snapshots/file_*.bin 比对 */ }

#[test]
fn the_chunk_header_layout_is_frozen() {
    let bytes = encode_chunk_header(0x0102_0304_0506_0708, FILE_CHUNK_LEN);
    let mut expected = 0x0102_0304_0506_0708u64.to_le_bytes().to_vec();
    expected.extend_from_slice(&FILE_CHUNK_LEN.to_le_bytes());
    assert_eq!(bytes, expected.as_slice());
    assert_eq!(decode_chunk_header(&bytes).unwrap(), (0x0102_0304_0506_0708, FILE_CHUNK_LEN));
}

#[test]
fn a_chunk_header_above_the_cap_is_rejected() {
    let bytes = encode_chunk_header(0, FILE_CHUNK_LEN + 1);
    assert!(matches!(decode_chunk_header(&bytes), Err(ChunkHeaderError::TooLarge)));
}

#[test]
fn a_full_listing_stays_inside_one_control_frame() {
    // 233 是 64 KiB 框内的实测上限（每个条目 280 B，29 + 233 × 280 = 65,269 B；234 起 65,549 B 超界）；
    // 常量取 224 留非空 path/error 的余量。
    let entries: Vec<FileEntry> = (0..FILE_LIST_MAX_ENTRIES)
        .map(|i| FileEntry { name: "n".repeat(FILE_NAME_MAX), is_dir: false, size: 1, modified_ms: 0 })
        .collect();
    let frame = encode_control(&ControlMessage::FileListing(FileListing {
        path: String::new(), error: String::new(), truncated: false, entries,
    })).unwrap();
    assert!(frame.len() <= CONTROL_MAX_LEN, "frame is {} bytes", frame.len());
}
```

`crates/yq-core/tests/file_parse_fuzz.rs`（照 `parse_fuzz.rs` 的 `fuzz` 骨架与四种变异）：`decode_chunk_header` 喂随机 12 字节、`decode::<CONTROL_MAX_LEN, ControlMessage>` 喂含 `FileOffer`/`FileListing` 的诚实帧及其变异。断言只有一个：不 panic、不挂（外层 `tokio::time::timeout` 不需要——它们是同步函数；卡死由门禁超时暴露）。

同文件一个临时测试 `dump_file_snapshots_once`（生成 10 个 `.bin` 后删除）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_protocol --test file_parse_fuzz`
Expected: 编译失败——`FILE_CHUNK_LEN`、`FileListing`、`FileReject` 等尚不存在。

- [ ] **Step 3: 实现**

`protocol/file.rs`：常量与类型按上面的形状；`encode_chunk_header`/`decode_chunk_header` 手写小端（`len > FILE_CHUNK_LEN` 回 `TooLarge`，分配发生在调用方）。`control.rs`：10 个变体追加在末尾（文档注释用文件结构一节的原文），`impl Debug` 十臂（derive 格式）。`stream.rs`：`File = 4`。`mod.rs` re-export。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_protocol --test file_parse_fuzz --test protocol_snapshots --test protocol_compat`
Expected: PASS（protocol_compat 证明旧前缀对端跳过新变体的机制未被破坏；`dump_file_snapshots_once` 生成的快照入库，临时测试删除）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): file transfer wire types, chunk frames and control variants"
```

---

### Task 2: 接收侧：名字安全与落盘（Sink）

Review Focus 第 1、6 行的家。名字安全是纯函数；Sink 管"一个进站传输的磁盘状态"：打开半成品（或续传已有的）、按偏移写块并合并范围、收齐后整读校验哈希、改名落定。它不知道网络的存在。

**Files:**
- Create: `crates/yq-core/src/file/mod.rs`（模块声明与再导出）、`crates/yq-core/src/file/names.rs`、`crates/yq-core/src/file/sink.rs`
- Create: `crates/yq-core/tests/file_names.rs`
- Modify: `crates/yq-core/src/lib.rs`（`pub mod file;`，共享清单里的一行）

**Interfaces:**
- Consumes: Task 1 的 `FileReject`、`FILE_NAME_MAX`、`FILE_MAX_SIZE`；`sha2::Sha256`；`serde_json`（sidecar）。
- Produces:

```rust
// names.rs
pub fn check_peer_name(name: &str) -> Result<(), FileReject>;   // NameRejected 或 Ok
pub fn collision_free(dir: &Path, name: &str) -> PathBuf;        // "a.txt" 存在 → "a (2).txt"

// sink.rs
pub struct OfferMeta { pub id: TransferId, pub name: String, pub size: u64, pub sha256: [u8; 32], pub chunk_len: u32, pub streams: u8 }
pub struct Sink { /* ... */ }
pub enum SinkError { Io(std::io::Error), Rejected(FileReject) }
impl Sink {
    pub fn open(receive_dir: &Path, meta: &OfferMeta) -> Result<Sink, SinkError>;
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), SinkError>;
    pub fn bytes_done(&self) -> u64;
    pub fn complete(&self) -> bool;              // 覆盖 [0, size)
    pub fn resume_offset(&self) -> u64;          // 半成品里已覆盖的前缀长度
    pub fn finalize(self) -> Result<PathBuf, SinkError>;  // 整读校验 + 改名落定
    pub fn discard(self);                        // 删半成品与 sidecar
}
```

名字规则（`check_peer_name` 全部拒绝，顺序即实现顺序）：空名；超过 255 字节（按字节）；含 `/`、`\`、`:` 或 < 0x20 的控制字符；为 `.` 或 `..`；Windows 保留设备名（大小写不敏感，带不带扩展名都算）：`CON`、`PRN`、`AUX`、`NUL`、`COM1..COM9`、`LPT1..LPT9`；结尾是 `.` 或空格。Windows 之外同样生效（对端可能把 Windows 的名字发给任何平台的接收端）。

sidecar：数据 `<name>.part.yq`、状态 `<name>.part.yq.json`（`{ name, size, sha256: [u8;32], ranges: Vec<(u64, u64)> }`，ranges 已合并、互不重叠、按起点排序）。`Sink::open` 在目录里扫 `*.part.yq.json`，找到 `sha256` 与 `size` 都相等的就复用（续传）；找不到就新建。写块用 `seek` + `write_all` 到偏移处，写完合并范围；`write_chunk` 先校验 `offset + data.len() <= size`（以 offer 的 `size` 为界），越界回 `Rejected(TooLarge)`——偏移是对端输入，先查上限再落盘（Windows 上越过 EOF 的写会零填，绝不能放，绝不零填 past EOF）。`finalize`：范围未覆盖 `[0, size)` 时回 `Incomplete`（不该发生，防御）；否则从盘上整读、流式 SHA-256，与 offer 的不符回 `HashMismatch` 并**删除半成品**（坏数据不留着害下一次续传）；相符则 `rename` 到 `collision_free` 的最终名并删 sidecar。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_names.rs`：

```rust
#[test]
fn a_peer_name_never_leaves_the_directory() {
    for bad in ["..\\x", "../x", "a/b", "a\\b", "C:\\x", "C:x", "..", ".", "", "a:x", "\u{0}a"] {
        assert_eq!(check_peer_name(bad), Err(FileReject::NameRejected), "{bad:?}");
    }
}

#[test]
fn reserved_device_names_are_rejected() {
    for bad in ["CON", "con.txt", "Nul", "COM1", "lpt9.TXT", "aux"] {
        assert_eq!(check_peer_name(bad), Err(FileReject::NameRejected), "{bad:?}");
    }
    assert_eq!(check_peer_name("console.txt"), Ok(())); // 前缀不算
}

#[test]
fn a_trailing_dot_or_space_is_rejected() {
    assert_eq!(check_peer_name("a.txt."), Err(FileReject::NameRejected));
    assert_eq!(check_peer_name("a.txt "), Err(FileReject::NameRejected));
    assert_eq!(check_peer_name("a.txt"), Ok(()));
}

#[test]
fn a_second_file_with_the_same_name_is_renamed_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"first").unwrap();
    assert_eq!(collision_free(dir.path(), "a.txt"), dir.path().join("a (2).txt"));
    std::fs::write(dir.path().join("a (2).txt"), b"second").unwrap();
    assert_eq!(collision_free(dir.path(), "a.txt"), dir.path().join("a (3).txt"));
    assert_eq!(collision_free(dir.path(), "b.txt"), dir.path().join("b.txt"));
}
```

Sink 的测试放在同文件（`file_names.rs` 承载整个 Task 2 的测试）：

```rust
fn meta(size: u64) -> OfferMeta { /* id [7;16]、name "f.bin"、sha256 先算好、chunk_len = FILE_CHUNK_LEN、streams = 4 */ }

#[test]
fn a_transfer_writes_out_of_order_and_finalizes() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![7u8; 1000];
    let mut m = meta(1000); m.sha256 = hash_of(&data);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    assert!(!sink.complete());
    sink.write_chunk(500, &data[500..]).unwrap();       // 先到后半
    sink.write_chunk(0, &data[..500]).unwrap();          // 再到前半
    assert!(sink.complete());
    let path = sink.finalize().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert!(!dir.path().join("f.bin.part.yq").exists(), "sidecar data must be gone");
}

#[test]
fn a_resume_only_accepts_the_same_content() {
    // 造一个写了一半的 Sink，discard 之前手动留半成品；再 open：
    // sha256 相同 → resume_offset > 0；sha256 不同 → 新起炉灶 resume_offset == 0。
}

#[test]
fn a_corrupted_part_file_fails_the_hash() {
    // 半成品里翻转一个字节，补齐其余范围后 finalize 必须回
    // HashMismatch，且半成品与 sidecar 都被删除。
}

#[test]
fn an_offer_above_the_size_cap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(Sink::open(dir.path(), &meta(FILE_MAX_SIZE + 1)), Err(SinkError::Rejected(FileReject::TooLarge))));
}

#[test]
fn a_chunk_past_the_offered_size_is_rejected() {
    // offset + len 超过 offer 的 size：write_chunk 回 Rejected(TooLarge)，
    // part 文件的长度不增长（Windows 的 seek+write 越过 EOF 会零填，
    // 这里断言它从未发生）。
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_names`
Expected: 编译失败——`file` 模块不存在。

- [ ] **Step 3: 实现 `names.rs` 与 `sink.rs`**

规则表与 sidecar 结构按上文。写路径全部 `File::options().read(true).write(true).create(true).open`，没有 `unwrap`。`file/mod.rs` 只有模块声明与 `pub use`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_names`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): peer-name safety and the receiving sink with resume sidecar"
```

---

### Task 3: 发送侧与目录浏览（Source、Browse）

发送端的两件事：整读算哈希（offer 需要），按流的步长读块写流（传输中）。浏览是纯本地文件系统：列目录成 `FileListing`、建目录。都不知道网络。

**Files:**
- Create: `crates/yq-core/src/file/source.rs`、`crates/yq-core/src/file/browse.rs`
- Modify: `crates/yq-core/src/file/mod.rs`（re-export）

**Interfaces:**
- Consumes: Task 1 的 `FileEntry`/`FileListing`/`FILE_*` 常量；Task 2 的 `OfferMeta`。
- Produces:

```rust
// source.rs
pub fn hash_file(path: &Path) -> std::io::Result<[u8; 32]>;       // 流式 SHA-256，8 MiB 缓冲
pub fn plan_transfer(path: &Path, id: TransferId) -> std::io::Result<OfferMeta>;
    // metadata → size；size > FILE_MAX_SIZE 回 Io(ErrorKind::FileTooLarge 映射的 InvalidData)
    // name = file_name()（本端自己的名字不做安全检查——它来自本机文件系统）
pub async fn send_stream(
    path: &Path, meta: &OfferMeta, stream_index: u8,
    paused: tokio::sync::watch::Receiver<bool>,
    cancelled: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<u64>;
    // 这条流的步长块：offset = stream_index*chunk, +streams*chunk …
    // 每块前查 cancelled（回 Cancelled 的 Io 错）与 paused（等恢复再继续）。
    // 返回发出的字节数（> resume_offset 的部分）。

// browse.rs
pub fn list_dir(path: &Path) -> FileListing;   // 永不 panic；错误进 error 字段；目录在前、按名排序
pub fn make_dir(path: &Path) -> Result<(), std::io::Error>;
```

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_names.rs` 追加（同文件，模式一致）：

```rust
#[test]
fn hash_file_matches_sha256_of_the_whole_file() { /* 1.5 个缓冲大小以上的文件，与一次性 digest 比对 */ }

#[test]
fn a_transfer_above_the_size_cap_is_not_planned() {
    assert!(plan_transfer(&big_file, [0u8; 16]).is_err()); // FILE_MAX_SIZE + 1
}

#[test]
fn each_stream_sends_its_own_stride() {
    // 4 条流 × 1 MiB 文件 × 256 KiB 块：每条流单独跑 send_stream，
    // 收集 (offset, bytes)，按偏移拼回原文件必须逐字节相等；
    // cancelled 置真时下一条流立刻回错。
}

#[test]
fn list_dir_never_panics_and_sorts_dirs_first() {
    let listing = list_dir(Path::new("Z:\\definitely\\missing"));
    assert!(!listing.error.is_empty() && listing.entries.is_empty());
    // 真目录：子目录排前、名字升序、目录 size == 0、is_dir 正确。
    // 建一个含中文与超 FILE_LIST_MAX_ENTRIES 条目的目录：断言
    // entries.len() == 常量、truncated == true、中文名原样在 entries 里。
}

#[test]
fn make_dir_creates_and_reports() { /* 新建成功；再建一次报 AlreadyExists */ }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_names`
Expected: 编译失败——`source`、`browse` 不存在。

- [ ] **Step 3: 实现 `source.rs` 与 `browse.rs`**

`send_stream` 的暂停/取消用 `watch::Receiver`（Task 6 的引擎持有发送端）。`list_dir` 的 `modified_ms` 取 `metadata.modified()` 的 Unix 毫秒（取不到就 0）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_names`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): transfer source (hash, stride reads) and directory browsing"
```

---

### Task 4: 传输钩子：File 流在两个会话里的路由（共享文件）

没有这个钩子，`StreamKind::File` 的流在两端都会被"未知 kind，停掉"。改动是两个文件各一处、都在特性位之后，逐行如下（控制者批准的清单在"文件结构"）。

**Files:**
- Modify（共享）: `crates/yq-core/src/transport/controller.rs`（`uni_dispatcher_within` 的 File 分支 + `file_rx` 队列 + `next_file_stream`）
- Modify（共享）: `crates/yq-core/src/transport/controlled.rs`（`next_incoming_within` 的 `Incoming::File` 分支）

**Interfaces:**
- Consumes: 地基任务的 `PeerFeatures`（两侧会话已持有并在 `Features` 到达时写入；本任务只读它）；Task 1 的 `StreamKind::File`。
- Produces:

```rust
// controller.rs
impl ControllerSession {
    /// 被控端发来的文件流，队列由 uni dispatcher 填充；None = 会话结束。
    pub async fn next_file_stream(&self) -> Option<RecvStream>;
}

// controlled.rs
pub enum Incoming {
    Input(RecvStream),
    Clipboard(RecvStream),
    /// 控制端发来的文件流；仅当对端宣告了 FEATURE_FILE_TRANSFER
    /// 且本会话授予的是 CONTROL（与输入/剪贴板同闸）。
    File(RecvStream),
}
```

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_engine.rs`（本任务先建文件，放钩子的两条；后续任务往里加）：

```rust
// 两个手工宣告特性位的回环会话：ControlMessage::Features { flags: FEATURE_FILE_TRANSFER }
// 在 Hello 之后由双方各发一条（与地基任务的约定一致）。用
// connected_pair_with_permission(permission::CONTROL)：被控端侧的
// Incoming::File 有 granted == CONTROL 的闸（Task 4 Step 3），VIEW 对交不出文件流。
async fn feature_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) { /* connected_pair_with_permission(permission::CONTROL) + 两侧 send_control(Features) 各一条、等订阅者收到 */ }

#[tokio::test]
async fn a_file_stream_reaches_the_controller_when_the_feature_is_on() {
    let (controlled, controller) = feature_pair().await;
    let mut send = controlled.open_raw_uni(StreamKind::File as u8).await.unwrap();
    send.write_all(&[1, 2, 3]).await.unwrap();
    send.finish().unwrap();
    let mut recv = tokio::time::timeout(Duration::from_secs(5), controller.next_file_stream()).await.unwrap().unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(&mut got)).await.unwrap().unwrap();
    assert_eq!(got, [1, 2, 3]);
}

#[tokio::test]
async fn a_file_stream_from_a_silent_peer_is_stopped() {
    // 不发 Features 的普通 connected_pair()：controlled 侧开 File 流，
    // controller.next_file_stream() 在 1 s 内必须没有结果（流被停了），
    // 且 refused/停流计数前进（受控端的对侧同理，用 next_incoming 验证 Incoming::File 不出现）。
}

#[tokio::test]
async fn the_controlled_side_hands_out_incoming_file_streams() {
    let (controlled, controller) = feature_pair().await;
    let mut send = controller.open_raw_uni(StreamKind::File as u8).await.unwrap();
    send.write_all(&[9]).await.unwrap();
    send.finish().unwrap();
    match tokio::time::timeout(Duration::from_secs(5), controlled.next_incoming()).await.unwrap().unwrap() {
        Some(Incoming::File(mut recv)) => { /* 读到 [9] */ }
        other => panic!("expected Incoming::File, got {other:?}"),
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_engine`
Expected: 编译失败——`next_file_stream`、`Incoming::File` 不存在。

- [ ] **Step 3: 实现**

`controller.rs`：`ControllerSession` 加 `file_rx: tokio::sync::Mutex<mpsc::Receiver<RecvStream>>`（容量 16）；`dial_and_handshake` 建队列、`uni_dispatcher_within` 加参数 `file_tx: mpsc::Sender<RecvStream>` 与 `peer: Arc<AtomicU64>`（地基任务存 `peer_features` 的共享单元——`Features` 在会话建立之后才到，分派器生成时拿不到值，必须在流到达时读现值），在 Clipboard 分支之后加：

```rust
} else if kind[0] == StreamKind::File as u8
    && peer.load(Ordering::Relaxed) & FEATURE_FILE_TRANSFER != 0
{
    // 队列满 = 接收端不在收：停流计数，不阻塞分派（剪贴板同款取舍）。
    match file_tx.try_send(recv) { Err(_) => { let _ = recv.stop(0u32.into()); } Ok(()) => {} }
}
```

`controlled.rs`：`next_incoming_within` 的判定改为三分支，`Incoming::File` 只在 `self.peer_features().has(FEATURE_FILE_TRANSFER)` **且 `self.granted == permission::CONTROL`** 时交出（与输入/剪贴板同闸——核心里这道条件让只读会话无论应用做什么都拿不到文件流），否则照旧 `stop` + `refused` 计数。两处注释各一句"为什么在钩子上查特性位"。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_engine --test controller_session --test controlled_session --test controller_input`
Expected: PASS（既有会话测试证明非 File 路径逐字节未变）。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): route StreamKind::File through both sessions behind the feature flag"
```

---

### Task 5: 引擎：一次端到端的传输

状态机把前面三块接起来：offer → answer → 4 条流 → 块 → 收齐 → 哈希 → done。引擎不挑会话：`FileTransport` 由两个会话类型各实现一份；控制消息与入站流由调用方喂进来。特性门在这里实现（对端没宣告就本地拒绝）。

**Files:**
- Create: `crates/yq-core/src/file/engine.rs`；Modify: `crates/yq-core/src/file/mod.rs`
- Modify: `crates/yq-core/tests/file_engine.rs`（追加）

**Interfaces:**
- Consumes: Task 1–4 的全部 Produces；地基的 `PeerFeatures`/`FEATURE_FILE_TRANSFER`；`Session::open_raw_uni`/`send_control`/`subscribe_control`（两个会话的同名方法）；`priority::{LOW, apply}`。
- Produces:

```rust
// engine.rs
pub trait FileTransport: Send + Sync + 'static {
    fn open_stream(&self)
        -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<SendStream, SessionError>> + Send + '_>>;
    fn send_control(&self, msg: ControlMessage)
        -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), SessionError>> + Send + '_>>;
}
// 两个 impl 块：Arc<ControllerSession> 与 Arc<ControlledSession>，
// open_stream = open_raw_uni(StreamKind::File as u8)。两个 impl 用
// `Box::pin(async { … })` 返回（原生 `impl Future` 返回位置的 trait 不能作
// `dyn` 用，E0038）。

pub enum Direction { Send, Recv }
pub enum TransferState { Waiting, Transferring, Paused, Done, Failed }
pub struct TransferView {
    pub id: TransferId, pub name: String, pub dir: Direction,
    pub size: u64, pub done: u64, pub state: TransferState,
    pub error: Option<String>, pub local_path: Option<String>,
}
pub enum FileEvent { Update(TransferView), Listing(FileListing), OpResult { request_id: u32, error: String }, Notice(String) }
pub struct FileEngineConfig { pub receive_dir: PathBuf, pub browse_root: PathBuf }
pub enum FileError { FeatureOff, Closed, Io(std::io::Error), Rejected(FileReject) }

pub struct FileEngine { /* ... */ }
impl FileEngine {
    pub fn new(
        transport: std::sync::Arc<dyn FileTransport>,
        peer: PeerFeatures,
        cfg: FileEngineConfig,
        events: tokio::sync::mpsc::Sender<FileEvent>,
    ) -> std::sync::Arc<Self>;
    pub async fn offer(&self, path: PathBuf) -> Result<TransferId, FileError>;
    pub async fn pull(&self, remote_path: String) -> Result<(), FileError>;      // ← 发送
    pub async fn browse(&self, path: String) -> Result<(), FileError>;           // 回复走 events
    pub async fn mkdir(&self, path: String) -> Result<(), FileError>;            // 回复走 events
    pub fn on_control(&self, msg: &ControlMessage);       // 应用泵：订阅到的每条消息
    pub fn on_stream(&self, recv: RecvStream);            // 应用泵：钩子交来的每条流
    pub fn cancel(&self, id: TransferId);
    pub fn set_paused(&self, id: Option<TransferId>, paused: bool);
    pub fn clear_finished(&self);
    pub fn snapshot(&self) -> Vec<TransferView>;
}
```

行为要点（实现与测试共同钉住）：`offer` 先查 `peer.has(FEATURE_FILE_TRANSFER)`（否则 `FeatureOff`），再 `plan_transfer`（哈希在此刻算），发 `FileOffer`，状态 `Waiting`；`FileAnswer.accepted` 为真 → 起 `FILE_STREAMS` 个 `send_stream` 任务（每条 `priority::apply(LOW)`），状态 `Transferring`；收到 `FileDone` → `Done`。入站 `FileOffer`：特性位没开忽略；已有进站传输 → `FileAnswer` 否 + `Busy`；名字/大小不过关 → 否 + 对应 `FileReject`；过关 → `Sink::open`（续传时 `resume_offset` 进答复），回 `FileAnswer`，`on_stream` 的每条流读 transfer_id + 块帧写入 sink，流读完若 `complete` → `finalize` → `FileDone` → `Done`；`write_chunk` 校验 `offset + data.len() <= size`（以 offer 的 `size` 为界），越界回 `Rejected(TooLarge)` 并停流——偏移与块长一样是对端输入，先查上限再落盘（Windows 上 seek + write 越过 EOF 会零填，绝不能放）。`FileCancel` 双向生效（发侧 abort 任务，收侧 `Sink::discard`）。进站传输两条收尾规则：数齐 `offer.streams` 条流后 `complete` 仍为假 → `FileError{Incomplete}`；连接断开使任何流读出错 → 同样 `Failed(Incomplete)`。两条失败路径都保留 sidecar（断线是续传的正路，只有 `FileCancel` 与哈希不符才删）。`list_dir` 应答前先 `encode_control` 量长，超过 `CONTROL_MAX_LEN` 就按 `entries` 尾部裁剪并置 `truncated`——发送侧从不发出会被对端 `TooLarge` 拒收的帧。浏览类消息按 `request_id` 回 `FileListing`/`FileOpResult`；pending map 的每个 `request_id` 带 10 s 超时（`tokio::time::sleep` 推进或惰性过期）：超时发 `FileEvent::OpResult{ request_id, error: "对端未应答" }` 并清出 map。所有事件经 `events` 通道（容量 64，满则丢最旧的 Update，保 Listing/OpResult——用 `try_send`，失败仅 `debug!`）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_engine.rs` 追加（复用 Task 4 的 `feature_pair`；`connected_pair` 的两端在测试进程里天然同盘，`receive_dir` 用 tempdir）：

```rust
#[tokio::test]
async fn a_file_travels_end_to_end_and_verifies() {
    let (controlled, controller) = feature_pair().await;
    // 两台引擎：controller 发、controlled 收（收目录 = tempdir）。
    // 写一个 3 MiB + 137 字节的源文件（跨块、跨流、带尾巴），
    // controller.offer(path) → 等 FileEvent::Update{state: Done}（2 s 超时），
    // 断言：接收目录出现同名文件且逐字节相等；两侧 snapshot 各有一条
    // Done 的 TransferView；期间收到 FileOffer/FileAnswer/FileDone。
}

#[tokio::test]
async fn an_offer_without_the_feature_is_refused_locally() {
    // 普通 connected_pair()（无 Features）：engine.offer 回 FileError::FeatureOff，
    // 网络上没有任何 FileOffer（订阅不到）。
}

#[tokio::test]
async fn an_offer_with_a_bad_name_is_answered_name_rejected() {
    // 直接 on_control 一个 name = "../x" 的 FileOffer：
    // 对端收到 FileAnswer{accepted: false, reason: Some(NameRejected)}，
    // 接收目录里没有任何新文件。
}

#[tokio::test]
async fn a_second_offer_while_one_runs_is_busy() {
    // 第一个传输进行中再 offer 第二个（收端）：FileAnswer 否 + Busy，
    // 第一个传输照常完成，第二个在发送端 Failed(Busy)。
}

#[tokio::test]
async fn browse_answers_with_a_listing() {
    // tempdir 里建两个文件，engine.browse("") → events 里 FileListing
    // 按 Task 3 的排序；再 browse 一个不存在的路径 → error 非空。
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_engine`
Expected: 编译失败——`FileEngine` 不存在。

- [ ] **Step 3: 实现 `engine.rs`**

内部：`Mutex<HashMap<TransferId, TransferRecord>>`（outgoing 与 incoming 各一）；出站任务组挂在 `tokio::task::JoinSet`，取消/暂停用 `watch`；进站流的读取任务每条流一个（照 uni 分派器的 spawned-reader 模式，读块帧上限 `FILE_CHUNK_HEADER_LEN + FILE_CHUNK_MAX_LEN`，超限停流）。发侧任务收尾后等 `FileDone`（上界是一个模块常量，30 s；超时转 `Failed(Incomplete)`）。`tracing` 只记 `name` 与状态，不记绝对路径。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_engine`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): the file transfer engine over a loopback session"
```

---

### Task 6: 引擎：暂停、取消、队列与断线续传

Review Focus 第 2、4 行的家。暂停/取消是会话内的（流活着）；续传是重连后的（新连接、同一收目录的 sidecar）。

**Files:**
- Modify: `crates/yq-core/src/file/engine.rs`
- Modify: `crates/yq-core/tests/file_engine.rs`（追加）

**Interfaces:**
- Consumes: Task 5 的全部 Produces。
- Produces: `FileEngine` 的既有方法语义补全（签名不变）：`set_paused(None, true)` 暂停全部出站；`cancel` 双向；出站队列顺序发送（同一时刻每方向一个 `Transferring`，其余 `Waiting`）；重连后对新会话重建的引擎靠 sidecar 续传。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/file_engine.rs` 追加：

```rust
#[tokio::test]
async fn a_cancel_frees_the_streams_and_the_file_handle() {
    // 8 MiB 的传输进行到一半 controller.cancel(id)：
    // 断言（全部 5 s 超时内）：两侧 snapshot 的传输状态都是 Failed
    // 且 error 里带 Cancelled；接收目录的 .part.yq 与 sidecar 都没了；
    // 接收端进程里已无打开的 part 文件句柄（Windows 上用删除 part
    // 文件成功来证明句柄已放）。
}

#[tokio::test]
async fn the_peer_hears_the_cancel() {
    // 接收端主动 cancel：发送端收到 FileCancel，发送任务停，
    // 发送端状态 Failed 且 error 带 Cancelled，网络上不再有块（链路静默）。
}

#[tokio::test]
async fn pause_holds_and_resume_continues() {
    // 1 MiB、set_paused(Some(id), true) 后 500 ms 内 done 字节不再前进，
    // resume 后传输完成；暂停期间流保持打开（没有 FileError）。
}

#[tokio::test]
async fn the_queue_sends_one_at_a_time() {
    // 三个小文件依次 offer：任一时刻 snapshot 里 Transferring 的发送
    // 传输最多一条，三个最终都 Done，顺序按 offer 次序。
}

#[tokio::test]
async fn a_resumed_transfer_only_fills_the_gaps() {
    // 会话 A：offer 2 MiB，传到 ~1/4 时断开连接（不发 FileCancel）：
    // 接收端快照是 Failed(Incomplete)（限时收尾，不是永远 Transferring），
    // 且半成品与 sidecar 都还在目录里。
    // 会话 B（同一测试进程里重新 accept/connect 的新会话、收目录同一个）：
    // 重新 offer 同一文件 → FileAnswer.resume_offset 在 (0, size/2) 区间，
    // 完成后文件逐字节相等。
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_engine`
Expected: 新增用例 FAIL（取消清不掉文件 / 队列并发 / 续传逻辑缺失）。

- [ ] **Step 3: 实现**

引擎补全：`JoinSet` 的 abort 路径与 `Sink::discard`；出站队列（`VecDeque<TransferId>`）；重连续传不需要新消息——`Sink::open` 的 sidecar 扫描就是机制，测试断言 `resume_offset` 落在区间。注意：`Sink::open` 对"cancel 留下的半成品"与"断线留下的半成品"目前一视同仁地续传——cancel 的 discard 在引擎层做，Sink 层保持可续传（这是两个测试差异的出处）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-core --test file_engine`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "feat(core): transfer pause, cancel, queue and reconnect resume"
```

---

### Task 7: 优先级：限速链路上文件不饿死视频

7.3 的"流优先级"要数字。预期：`priority::LOW` 够——noq 的调度器按优先级组严格排序（高组先发、组内轮转：`REG\noq-proto-1.7.0\src\config\transport.rs:166`、`…\connection\streams\mod.rs:398`），文件只拿视频剩下的带宽；Task 7 在进程内损伤链路上量出来，测的是 **pull 方向**（被控端发文件），因为视频帧也由被控端发送，`set_priority` 只仲裁同一个发送端的队列。**若门槛过不了，停下报告，不擅自加自动暂停**（看门狗是 notes 决定 11 里的备用方案，等控制者立项）。

**Files:**
- Create: `crates/yq-core/tests/file_priority.rs`

**Interfaces:**
- Consumes: `testutil::connected_pair_on_with`（`Profile::capped(4, seed)`）、`FakeCapture`/`FakeEncoder`/`FakePresenter`、`media::{run_sender, run_receiver}`、Task 5 的引擎与 `feature_pair_on`（本任务在测试里写一个跑在损伤链路上的特性对，模式同 Task 4 的 `feature_pair`，用 `connected_pair_on_with` 代替）。
- Produces: 一个测试，产出本计划在 notes 里引用的进程内数字。

- [ ] **Step 1: 写失败的测试（同一测试里先量基线再上门槛）**

`crates/yq-core/tests/file_priority.rs`：

```rust
/// 视频 + 文件挤同一条 4 Mbps 限速链路：视频需求 ~2 Mbps（FakeEncoder
/// frame_bytes = 4167，60 fps 节拍），文件 2 MiB 想吃掉剩下的 ~2 Mbps。
/// 传输走 ← 方向：由被控端作发送端（pull），使视频帧与文件块同属一个
/// 发送端的调度器——`set_priority` 只在本端发送队列里生效，push 方向测的
/// 是两端 CC 公平而不是优先级。
/// 同一次测试跑两段：先 10 s 只开视频管线量基线 fps，再发起 2 MiB 的
/// 传输量传输中的 fps。门槛是比值，不写死绝对数：
/// fps_with >= 0.9 × fps_without（release 档，`--release` 下判）；
/// debug 构建的 CPU 慢，地板放宽到 0.5 ×（`cfg!(debug_assertions)` 选档）。
/// 另两个断言不分档：传输必须完成（120 s 上界）；传输期间相邻两次上屏
/// 的间隔没有超过 5 s 的空洞（视频从未停摆）。
#[tokio::test]
async fn video_keeps_its_cadence_while_a_file_crawls() { /* 150 s timeout 包住全程 */ }
```

- [ ] **Step 2: 跑测试确认 release 档成立**

Run: `cargo test -p yq-core --release --test file_priority`
Expected: PASS（量出的两个 fps 与比值打印进注释，作为 notes 引用的进程内数字）。

- [ ] **Step 3: 跑 debug 地板档**

Run: `cargo test -p yq-core --test file_priority`
Expected: PASS（0.5× 地板档）。

- [ ] **Step 4: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings && cargo test -p yq-core`
Expected: 全绿。

```bash
git add -A crates/yq-core
git commit -m "test(core): files never starve video on a rate-capped in-process link"
```

---

### Task 8: 打开 FEATURE_FILE_TRANSFER

特性端到端成立（Task 5–7 全绿）之后的唯一开关动作。此前的测试全靠手工宣告特性位；此后产品构建对每个会话宣告本位。

**Files:**
- Modify: `crates/yq-core/src/protocol/features.rs`（地基任务的文件，只动 `our_features` 一行——共享文件，逐行报备）

**Interfaces:**
- Consumes: 地基的 `FEATURE_FILE_TRANSFER`、`our_features()`。
- Produces: `our_features()` 返回值含 `FEATURE_FILE_TRANSFER`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/src/protocol/features.rs` 的 `#[cfg(test)]`（或 `tests/file_protocol.rs`）：

```rust
#[test]
fn this_build_announces_file_transfer() {
    assert_ne!(our_features() & FEATURE_FILE_TRANSFER, 0);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-core --test file_protocol`
Expected: FAIL——`our_features()` 尚不含本位。

- [ ] **Step 3: 打开**

`our_features()` 加 `| FEATURE_FILE_TRANSFER` 一项（保留地基已有的位）。

- [ ] **Step 4: 全量回归**

Run: `cargo test -p yq-core`
Expected: 全绿。
勘误（执行时发现）：原稿写"Task 4 的『静默对端停流』测试不受影响——它手工构造无宣告的对端"，这是错的。`connected_pair()` 的两端都宣告 `our_features()`，位一打开，`a_file_stream_from_a_silent_peer_is_stopped`（Task 4）与 `a_session_without_the_feature_starts_no_engine`（Task 11）就红了，`an_offer_without_the_feature_is_refused_locally` 只是碰巧在宣告被记下之前读了位才过。执行时给 `testutil` 加了 `connected_pair_announcing(permission, controller_flags, controlled_flags)`（共享测试模块的加性改动），`connected_pair_with_permission` 委托给它并带产品的宣告，前两个测试用两个零构造真正静默的一对。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-core --all-targets -- -D warnings`
Expected: 干净。

```bash
git add -A crates/yq-core
git commit -m "feat(core): announce FEATURE_FILE_TRANSFER in our_features"
```

---

### Task 9: 界面：文件传输窗口

参考 §5 的版式，外壳的色板与组件。两个浏览器（本机 | 远程）、中间两个发送按钮、下方传输列表。所有状态由 Rust 供给（数据驱动，无网络逻辑在 .slint 里）。

**Files:**
- Create: `crates/yq-app-desktop/ui/file_window.slint`
- Modify: `crates/yq-app-desktop/src/ui.rs`（include! 一行 + `FileWindowHandle`，本计划的份——共享清单已列）
- Modify（共享）: `crates/yq-app-desktop/build.rs`（一行 `slint_build::compile`）
- Create: `crates/yq-app-desktop/tests/ui_file_window.rs`

**Interfaces:**
- Consumes: 外壳的 `ui/theme.slint`（`Theme` 全局色板）与 `ui/widgets.slint`（`Card`、`PrimaryButton`、`SecondaryButton`、`TitleBarButton` 等，按 p2ui 已合入的名字）；参考 §5/§7 的用词与色值（✓ 已发送 = `Theme.primary`、✓ 已接收 = `Theme.online`）。
- Produces（`ui/file_window.slint` 导出）:

```slint
export struct BrowserEntry { name: string, is-dir: bool, size: string, modified: string, selected: bool }
export struct TransferRow {
    name: string, state: string,          // "等待中"|"传输中"|"已暂停"|"已发送"|"已接收"|"失败"
    progress: float,                       // 0..1；Done 时不用
    done: bool, ok: bool,                  // done 决定画 ✓，ok 选蓝/绿
    size: string, send-path: string, recv-path: string,
    running: bool,                         // 行内 暂停/取消 可用
    has-location: bool,                    // 行内 打开位置 可用
}
export component FileWindow inherits Window {
    in property <string> title-text;
    in property <[BrowserEntry]> local-entries;
    in property <string> local-path;
    in property <bool> local-loading;
    in property <[BrowserEntry]> remote-entries;
    in property <string> remote-path;
    in property <bool> remote-loading;
    in property <[TransferRow]> transfers;
    in property <string> transfer-summary;      // "已发送 N 个文件"
    in property <bool> sending-possible;        // 本机有勾选
    in property <bool> pulling-possible;        // 远程有勾选
    callback local-refresh(); local-up(); local-enter(int); local-path-edited(string); local-new-folder(); local-toggle(int);
    callback remote-refresh(); remote-up(); remote-enter(int); remote-path-edited(string); remote-new-folder(); remote-toggle(int);
    callback send-to-remote(); send-to-local();
    callback transfer-pause(int); transfer-cancel(int); transfer-open-location(int); transfer-clear-done();
    callback pause-all(); resume-all(); cancel-all();
    callback close-requested();
}
```

版式（参考 §5）：上区一行两个 `Card`（左标签 本机、右标签 远程），每张卡内一行工具栏（← 上一级、↑ 上级、⟳ 刷新、新建文件夹、路径输入框）加一张四列表（勾选、名称、修改日期、类型、大小）；两卡之间竖排 `发送 →`、`← 发送`（`PrimaryButton`，无勾选时禁用态）；下区一张 `Card`：标题行"传输列表"+ `transfer-summary` + 右侧 全部开始 / 全部暂停 / 全部取消 / 清除完任务；表列：名称、状态（进度条或 ✓ 文字，颜色按 `ok`）、大小、发送路径、接收路径、操作（行内图标按钮）。中文注释；不碰外壳文件。

`FileWindowHandle`（`src/ui.rs`）：照 `StreamWindowHandle` 的 `dispatch`/`register` 与 keep-alive thread-local 模式，为每个 `in` 属性一个 setter、每个 callback 一个 `on_*`；`show()`/`hide()`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/ui_file_window.rs`（软件渲染器 + `MinimalSoftwareWindow`，模式同外壳的无头界面测试）：构建 `FileWindow`，喂样例数据（3 个本机条目、2 个远程条目、4 行传输：传输中 40%、已发送、已接收、失败），在 `YQ_UI_SNAPSHOT_DIR` 指定的目录写出 1000×700 PNG（变量未设时只断言）。断言：传输中那行的进度条区域有非背景像素；已发送行的 ✓ 用 `Theme.primary`、已接收行的 ✓ 用 `Theme.online`（断言对应行区域的主色像素计数 > 0）；`sending-possible` 为假时 `send-to-remote` 按钮区域画的是禁用底色（`Theme.primary-disabled-bg`）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test ui_file_window`
Expected: 编译失败——`FileWindow` 未编译进 crate。

- [ ] **Step 3: 实现**

`ui/file_window.slint` + `build.rs` 一行（`slint_build::compile("ui/file_window.slint").unwrap();`，生成模块名由文件名派生）+ `ui.rs` 的 include 与句柄。图标用 Slint 基本图形画（参考 §1 的边界：不复制素材）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test ui_file_window`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Expected: 全绿（外壳既有无头测试不动）。

```bash
git add -A crates/yq-app-desktop
git commit -m "feat(app): the file transfer window laid out as the reference's section 5"
```

---

### Task 10: 接线：三个入口与拖放

窗口有了，把它接进会话与外壳：设备页回调、控制中心叶子、串流画面拖放。本地浏览走 `browse::list_dir`（不走网络），远程浏览走引擎；传输列表由引擎事件驱动。拖放的过滤逻辑是纯函数（无头可测）；winit 钩子注册在串流窗口的接线处。

**Files:**
- Create: `crates/yq-app-desktop/src/file_transfer.rs`、`crates/yq-app-desktop/tests/file_transfer_logic.rs`
- Modify: `crates/yq-app-desktop/src/controller.rs`（增量：`center_items` 叶子 + match 臂 + 会话接线；设备页回调接线在 2A 接 `enter-desktop` 的同一函数）
- Modify（共享）: `crates/yq-app-desktop/src/stream_input.rs`（既有钩子加 `DroppedFile` 一臂，见共享清单）
- Modify: `crates/yq-app-desktop/src/lib.rs`（`mod file_transfer;` 一行）

**Interfaces:**
- Consumes: Task 8 之后的 `FileEngine` 全套与 `ControllerSession::peer_features()`（地基任务的方法）；Task 9 的 `FileWindowHandle`；外壳 brief 的 `CenterLeaf`/`center_items`/`center-action`；`MainWindow` 的 `file-transfer(device-id)` 回调（S1 已有）；`stream_input.rs` 既有钩子里的 `slint::winit_030::winit::event::WindowEvent::DroppedFile`（`EventResult::Propagate`）。
- 设计 7.10 工具栏的"文件"入口按外壳 3a 的读法落在控制中心：`more › file-transfer` 叶子就是它（外壳的行表见 ui-shell-brief Task S2），不再单独改 `ui/stream_window.slint`。
- Produces:

```rust
// file_transfer.rs
/// 纯函数（测试不碰环境变量，模式同 paths::data_dir_from）：
/// YQDESK_DOWNLOAD_DIR 优先，否则 home 下的 Downloads\YQdesk；两者皆缺是 None。
pub fn receive_dir_from(home: Option<PathBuf>, override_dir: Option<OsString>) -> Option<PathBuf>;
/// 读 %USERPROFILE% 与 YQDESK_DOWNLOAD_DIR 再调上面的纯函数；目录不存在就建。
pub fn receive_dir() -> std::io::Result<PathBuf>;
/// 从一次拖放的路径里挑出可发送的普通文件（目录与不存在项剔除，去重）。
pub fn droppable_files(paths: &[PathBuf]) -> Vec<PathBuf>;
/// 把窗口、引擎与三个泵接到一起（会话建立后在运行时线程调用）：
/// 起引擎、两个泵任务（控制订阅 → on_control；next_file_stream → on_stream）、
/// 事件泵（FileEvent → 窗口模型）、并在界面线程上建/显窗口、注册回调。
pub fn attach_file_session(
    session: std::sync::Arc<ControllerSession>,
    peer: PeerFeatures,
    window: crate::ui::StreamWindowHandle,   // 只用于把拖放处理器挂进 stream_input 的既有钩子
) -> Result<FileSessionHandle, String>;
pub struct FileSessionHandle { /* close(): abort 泵、清窗口、摘掉拖放处理器 */ }
```

`center_items` 的叶子（controller.rs）：`more` 行的 children 追加 `CenterLeaf { id: "file-transfer", label: "文件传输", enabled: session.peer_features().has(FEATURE_FILE_TRANSFER), checked: false, shortcut: "", note: "" }`；match 臂 `("more", "file-transfer") => attach_file_session(...)` 并打开窗口。设备页回调：`file-transfer(device-id)` 与 `enter-desktop(device-id)` 同路（连接成功后多调 `attach_file_session` 并显文件窗口）。

拖放接收（`attach_file_session` 内）：不注册新的 `on_winit_window_event`——`stream_input.rs` 的既有钩子是唯一注册点（裁决 R-2B-5），新增 `DroppedFile(p)` 一臂转发到 `attach_file_session` 交入的处理器（`mpsc` 或 `watch` 通道），在运行时线程里走 `droppable_files` → 逐个 `engine.offer`（目录、不存在项给 `Notice` 事件）。原钩子的返回值不变（`EventResult::Propagate`）。事件泵每 500 ms 拉一次 `engine.snapshot()` 对账窗口模型（`Update` 被丢时自愈）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/file_transfer_logic.rs`（纯逻辑，无窗口）：

```rust
#[test]
fn the_receive_dir_follows_the_override() {
    // 纯函数（不碰环境变量）：override 在 → 就是它；否则 home\Downloads\YQdesk；
    // 两个都没有 → None。与 paths::data_dir_from 的测试同一形状。
}

#[test]
fn drops_pick_only_real_files() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt"); std::fs::write(&f, b"x").unwrap();
    let d = dir.path().join("sub"); std::fs::create_dir(&d).unwrap();
    assert_eq!(droppable_files(&[f.clone(), d, dir.path().join("missing")]), vec![f]);
    assert!(droppable_files(&[f.clone(), f]).len() == 1, "duplicates removed");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test file_transfer_logic`
Expected: 编译失败——`file_transfer` 模块不存在。

- [ ] **Step 3: 实现**

按 Produces 的形状。`controller.rs` 的两处增量各几行；`attach_file_session` 的泵任务全部 `tokio::spawn`，`FileSessionHandle::close` abort 并清窗口。注释中文。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test file_transfer_logic --test ui_file_window`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Expected: 全绿。

```bash
git add -A crates/yq-app-desktop
git commit -m "feat(app): wire the file window into the device page, control center and drop target"
```

---

### Task 11: 被控端接线（共享文件）：应答浏览、收文件、供文件

被控端在已授予的桌面会话里自动当三重角色：收文件（无人值守也收）、答浏览、按 `FilePull` 发文件。没有界面；全部日志走 `tracing`（只记名字）。授权边界不变：只在 `granted == CONTROL` 的会话里起引擎（与输入/剪贴板同一道闸）。

**Files:**
- Modify（共享）: `crates/yq-app-desktop/src/controlled.rs`（入站循环一臂 + 控制泵一臂 + 引擎装配）

**Interfaces:**
- Consumes: Task 4 的 `Incoming::File`；Task 5 的 `FileEngine`（`Arc<ControlledSession>` 的 `FileTransport` impl）；Task 10 的 `receive_dir`。
- Produces: 被控端行为——桌面会话建立且 `granted == CONTROL` 且对端宣告特性位时，起 `FileEngine`（`receive_dir()`，`browse_root` = 用户主目录），入站流与控制消息照 Produces 喂入；会话结束随会话收（abort 泵、清引擎）。只读会话不起引擎（`FileOffer`/`FileBrowse` 等控制消息被忽略，不回任何答复——与"只读不开剪贴板"同一语义）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/file_transfer_logic.rs` 追加（用 `yq_core::testutil::connected_pair_with_permission` 的真会话跑装配函数；被测函数从 `controlled.rs` 提出的最小纯装配 `attach_controlled_files(session, granted, cfg) -> Option<FileEngine>`）：

```rust
#[tokio::test]
async fn a_controlled_session_answers_browse_and_pull() {
    // granted == CONTROL、双方宣告特性位：controller 引擎 browse(tempdir 里的路径)
    // → 收到 FileListing；pull(该文件) → 收到 FileOffer → 传输完成，文件落地。
}

#[tokio::test]
async fn a_view_only_session_starts_no_engine() {
    // granted == VIEW 的对：同样的 pull 请求没有任何答复（1 s 内订阅不到
    // FileOffer/FileOpResult），接收目录无新文件。
}

#[tokio::test]
async fn a_session_without_the_feature_starts_no_engine() {
    // 不宣告特性位的 CONTROL 对：FileBrowse 无答复。
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-app-desktop --test file_transfer_logic`
Expected: 新增用例 FAIL——装配函数不存在。

- [ ] **Step 3: 实现**

`controlled.rs` 的会话接线处（2A 合并后以现场为准；入站流循环与控制订阅循环已有）各加一臂；引擎随会话结束收尾（与剪贴板三件套的 abort 模式一致）。注释中文，说明"为什么只读会话连答复都不回"。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-app-desktop --test file_transfer_logic`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-app-desktop --all-targets -- -D warnings && cargo test -p yq-app-desktop`
Expected: 全绿。

```bash
git add -A crates/yq-app-desktop
git commit -m "feat(app): the controlled side answers file browse, pull and offers within a granted session"
```

---

### Task 12: 基准：yq-bench file 与 M3 的 --check

M3（文件传输速度 ÷ 链路带宽 ≥ 90%）的命令与门禁。两个场景：两进程回环（记录，不设门槛——回环没有"链路带宽"）；`--cap-mbps` 进程内限速链路（`Profile::capped`，`--check` 判 p50 ≥ 90% × 上限）。真实跨网络的数字 owed（见最后一节）。

**Files:**
- Create: `crates/yq-bench/src/file.rs`、`crates/yq-bench/tests/file_cli.rs`
- Modify（共享，逐行）: `crates/yq-bench/src/lib.rs`（`Command` 加 `File(FileArgs)` 与两个隐藏子进程角色 + `run_command` 两臂 + `pub mod file;`）

**Interfaces:**
- Consumes: Task 8 之后的引擎与 `testutil`（`connected_pair_on`、`Profile::capped`）；`report::{Report, write_json, collect_env}`、`stream.rs` 的子进程骨架（`CHILD_GRACE`、子进程守护、`print_table`）。
- Produces:

```rust
// lib.rs
File(FileArgs),                       // yq-bench file
#[command(name = "_file_controlled", hide = true)] FileControlled(FileChildArgs),
#[command(name = "_file_controller", hide = true)] FileController(FileChildArgs),

// file.rs
#[derive(Debug, Clone)]
pub struct FileOpts { pub seconds: u64, pub size_mb: u64, pub cap_mbps: Option<u64>, pub out: PathBuf, pub check: bool }
pub fn run_file(opts: &FileOpts) -> Result<Report, String>;
    // cap_mbps == None：两进程场景（父进程起 _file_controlled / _file_controller，
    // 票据经 --ticket-file 交接；controller 子进程发送一个 size_mb 的确定性
    // 合成文件，controlled 子进程收进临时目录；控制器侧的吞吐采样进中间
    // 报告，父进程汇总写最终 JSON，network_label = "loopback"）。
    // cap_mbps == Some(n)：进程内场景（connected_pair_on(Profile::capped(n, seed))，
    // 同进程两端、特性宣告、传 size_mb，逐秒采样吞吐，
    // network_label = "in-process-capped"）。
pub fn check_file(report: &Report, cap_mbps: u64) -> Result<(), Vec<String>>;
    // 门槛（M3）：stages 里 throughput_mbps 的 p50 >= 0.9 * cap_mbps；
    // 且 extra.bytes >= 期望字节数（传输没完成就没有门槛可判）。
```

报告：`stages = [StageStat { name: "throughput_mbps", unit: "Mbps", count: 采样数, p50/p95/max }]`；`extra = { bytes, seconds, cap_mbps }`；notes 记场景与路径。命令行：`--seconds`（默认 10）、`--size-mb`（默认 256）、`--cap-mbps`、`--out`（默认 `docs/bench/reports/file-<loopback|capped-N>.json`）、`--check`（无 `--cap-mbps` 时报错退出）。`FileChildArgs`：`--ticket-file`、`--seconds`、`--size-mb`、`--report`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-bench/tests/file_cli.rs`：

```rust
#[test]
fn file_defaults_match_the_plan() {
    // file 子命令解析：seconds 10、size_mb 256、无 cap、check 关、
    // out = docs/bench/reports/file-loopback.json。
}

#[test]
fn file_cap_checks_need_a_cap() {
    // `file --check`（无 --cap-mbps）解析后 run_command 返回 Err。
}

#[test]
fn hidden_file_child_roles_parse_but_are_not_listed() { /* 两个隐藏角色各一条 */ }

#[test]
fn the_m3_gate_passes_and_fails_on_synthetic_reports() {
    // 合成 Report（stages 一个 throughput_mbps，p50 95 / 85，cap 100）：
    // check_file(95) == Ok；check_file(85) 回 Err 且 miss 里写明 90 的线；
    // bytes 不足的合成报告也回 Err。
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p yq-bench --test file_cli`
Expected: 编译失败——`File` 子命令不存在。

- [ ] **Step 3: 实现**

`file.rs` 按Produces；两进程场景照 `stream.rs` 的子进程骨架（同一可执行、守护、限时等待），进程内场景照 `weaknet.rs` 的形状。测试数据文件写进 `std::env::temp_dir()` 下的场景子目录，跑完删除。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p yq-bench --test file_cli`
Expected: PASS。

- [ ] **Step 5: 门禁与提交**

Run: `cargo fmt --all -- --check && cargo clippy -p yq-bench --all-targets -- -D warnings && cargo test -p yq-bench`
Expected: 全绿。

```bash
git add -A crates/yq-bench
git commit -m "feat(bench): the file scenario with the M3 gate"
```

---

## 完成定义

- `cargo fmt --all -- --check`、`cargo clippy -p yq-core -p yq-app-desktop -p yq-bench --all-targets -- -D warnings`、`cargo test -p yq-core -p yq-app-desktop -p yq-bench` 全绿；`cargo test -p yq-core --release` 里 Task 7 的 0.9× 档全绿。
- `our_features()` 含 `FEATURE_FILE_TRANSFER`（Task 8），全工作区只有这一处开关。
- 回环端到端成立：进程内两个特性宣告的会话之间，文件双向传输、哈希校验、取消、暂停、队列、断线续传各有测试钉住（`tests/file_engine.rs`）。
- 限速链路上视频不吃亏有数字（`tests/file_priority.rs`，进程内）；文件独占链路的 M3 门槛在 `yq-bench file --cap-mbps N --check` 里（合成报告的门槛测试交付，真实数字 owed）。
- M3 的真实数字标"未验证/owed"：命令在（`yq-bench file --cap-mbps 100 --size-mb 256 --seconds 10 --check` 量 100 Mbps 进程内；千兆局域网的命令见最后一节），跨两台机器的测量不阻塞任何任务。
- 界面在无头测试里有快照与像素断言（`tests/ui_file_window.rs`）；控制中心叶子、拖放过滤与被控端装配有测试（`tests/file_transfer_logic.rs`）；设备页回调复用 2A 已接好的 `enter-desktop` 同一路径，其端到端（真实连接后开窗口）归入正式测量清单。
- 安全边界逐条有测试：名字逃逸、保留名、重名避让、超大小、超块长、只读会话无引擎、无特性位无引擎、日志不含绝对路径（`tests/file_names.rs`、`tests/file_engine.rs`、`tests/file_parse_fuzz.rs`、`tests/file_transfer_logic.rs`）。

## 留给正式测量的清单

- **M3 主数字**：千兆有线局域网两台 Windows 机器，`yq-bench file`（或界面上传一个 ≥ 1 GiB 文件计时），吞吐 ÷ 940 Mbps ≥ 90%。需要第二台机器（设计第 8 节"验证硬件的限制"，标"未验证"）。
- 跨网络（Wi-Fi ↔ 有线、互联网经中继）的文件吞吐与 M3 复核。
- 换网（拔插网线/切 Wi-Fi）中断 ≤ 10 s 的传输续传实测（进程内重连续传已测，真实路径迁移是另一回事）。
- 高带宽时延积链路上的窗口与流数复核（设计 7.2 的"待验证"；`--cap-mbps` + 人为延迟需要真实长肥管道）。
- 走自托管中继的稳态文件吞吐（同机测不到纯中继路径，见 spike B 第 3 节的口径）。
- 真实窗口里的拖放（无头测试只盖 `droppable_files` 的过滤逻辑；winit 钩子要真窗口）、设备页文件传输的端到端（真实连接后开窗传输）。
