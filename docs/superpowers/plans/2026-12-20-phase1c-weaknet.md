# 第 1 步计划 C：弱网与收尾（损伤链路、自适应、4K、基准门禁、模糊测试、CI）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让计划 A、B 交付的串流在差网络里站得住，并给第 1 步收尾。进程内的损伤链路（固定种子的丢包、抖动、限速、断流）进 `yq-core`，2% 丢包下的迟到作废与按需关键帧第一次有了数字；本机编码器的码率控制量清楚并有显卡测试钉住（它只在构造时读码率；构造码率是码控目标），运行中可以请求改码率、可以重建；帧率上限、冻结计量和自适应控制器 v1 让发送端按网络降帧率和码率而不堆积；接收端不再因为关键帧大就把它作废；解析器不按对端声明的长度分配内存；4K 合成源走通全链；`yq-bench` 有损伤场景、拥塞控制开关和回归阈值门禁；所有解析网络数据的入口有模糊测试；有 CI 工作流和跨平台的本地检查；结果与设计文档回写。出口条件（设计 314）：进程内 2% 丢包下不出现跨帧阻塞；4K60 画面延迟 ≤ 35ms（合成源）；所有指标有脚本可复现。

**Architecture:** 损伤链路是 iroh 1.7 的自定义传输：同一进程里的两个端点只挂这一条传输，包不进 socket，由一条链路按规则扣、延迟、限速或断流后投进对端的收件箱。链路的规则是纯函数，投递由一个专用线程按精确时间做（tokio 的定时器在本机晚一个系统节拍才触发）。自适应是发送端本地的一个闭环：每收到一份接收端报告，控制器拿"已写出 − 已收到"的积压判断链路是否落后，给出帧率上限和码率目标；帧率上限经一个原子量交给采集线程的节拍器（本机上唯一即时有效的杠杆），码率经 `Encoder::set_bitrate_kbps` 交给编码线程——跟不跟由编码器说了算，不跟而按码率填充的只在目标持久地低很多时重建一次。接收端给关键帧自己的时限（跨帧阻塞的上界），普通帧仍是 60ms。共享的 bincode 解码入口带上按报文种类的上界，对端声明的长度不能决定分配。基准在 `stream` 场景上加损伤链路、拥塞控制和这些计数：损伤场景在一个进程里跑（发送与接收管线同进程，上屏用零延迟的假上屏器，不开窗），拍的是逐帧在显卡侧生成的 4K 合成源；`first-frame` 不动。协议不变（版本仍是 2）：新增的计数都留在本端的快照里，自适应不靠新的线上消息。

**Tech Stack:** Rust stable（MSVC，2024 版）；`iroh` 1.7（`unstable-custom-transports` 特性、`QuicTransportConfig`）；`noq-proto` 1.7（`Bbr3Config`、`CubicConfig`，成为 `yq-core` 的直接依赖）；`windows` 0.101（Media Foundation 的 `ICodecAPI`）；`serde` + `bincode` 2（解码带 `with_limit` 上界）；`tokio`；`tracing`、`thiserror`、`clap` 4。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。直接依据是第 8 节"1. Windows 对 Windows"一行的出口条件和计划 A 给本计划划的范围（`docs/superpowers/plans/2026-12-17-phase1a-stream.md` 的三计划表），细节在 2.2 的 M4，7.3 的"迟到作废""关键帧按需立刻发"，7.4，7.9 的模糊测试，7.11 的"网络损伤""回归门槛"，7.12 的 CI（测试、模糊测试、损伤垫片、CI 都在"工程约束"一节）。计划 A 的结果和它留给本计划的输入在 `docs/bench/phase1a-results.md`（第五、六节）。本计划引用的库接口和每一个新模块都先在仓库外的草稿工程里编译、运行过，出处记在工作区的 `planc-probe-facts.md`。

## 范围

做的：

- 进程内损伤链路：`Profile`（丢包、单程延迟、抖动、限速与缓冲区、断流）、固定种子、规则单元测试、经链路的端到端探针；`connected_pair_on(profile)` 让现有管线上链路；`EndpointConfig.cc` 选拥塞控制（CUBIC 默认，BBR3 可选）。
- 2% 丢包下的全链验证与计数：关键帧请求数、作废到恢复的间隔，写进发送端与接收端的快照；假平台的集成测试和硬件编码的进程内回环各一份。
- 帧率上限：采集线程里的节拍器（扣住最新的一帧，到点再交），上限可在运行中改，默认不设限。
- 编码器的码率：把本机 Quick Sync 的码率控制量清楚（构造时读一次、运行中改不动；构造码率是码控目标——预算以下垫、预算以上压，探针里压不下去的那类内容除外），显卡测试钉住；`Encoder::set_bitrate_kbps`（返回编码器跟不跟）与 `rebuild_at`；`RateControl`（CBR 填充 / UnconstrainedVBR 不填充），默认不变。
- 接收端的冻结计量（单次超过 50ms 算一次冻结，口径同 M4）和恢复计数。
- 关键帧的时限：接收端给关键帧自己的时限（跨帧阻塞的上界，暂定 1 秒），不再因为大就作废。
- 自适应控制器 v1（纯逻辑，带仿真测试）和它在发送端的接线：帧率上限为主、码率目标为辅；分辨率缩放不做。默认关着（`SenderConfig::adapt`），基准用 `--adapt` 打开；产品里默认开不开留给用户定。Task 8 的车道实测：不带自适应时，一条只有流的一半带宽的限速链路上画面是死的（30 秒 0 帧上屏）；开着能救回来，稳在 21–60 帧/秒，探测每隔约十秒超调一次。
- `yq-bench`：`--impaired`、`--cc`、`--fps-cap`、`--adapt`、`--rc`、`--seed`，弱网一节的报告，`--check` 的弱网门槛；`--source synth` 的 4K 合成源全链场景和它自己的门槛（p50、p99、帧率）。
- 解析器的上界：共享的 bincode 解码入口不再按对端声明的长度分配（修一条对端不经验令牌核对就能让进程中止的路径）；协议解析的模糊测试（固定种子的结构化随机输入，门禁里每次都跑）；CI 工作流（三个系统构建、测试、clippy；Ubuntu 上跑更长的模糊）和 `tools/check.sh`；`yq-core` 的跨目标 `cargo check`。
- 结果文档与设计文档回写。

不做的（属于第 3 步"弱网调优"或更后）：

- 冗余纠错（里德-所罗门）、渐进刷新、帧节奏的细调、正式对比 CrossDesk 基线（设计第 8 节第 3 步）。
- 分辨率缩放档位（设计 7.4；v1 只调码率和帧率）。
- 保守起步档位（1080p30、6 Mbps 起步）：控制器有起始码率这一个参数，但没有"先低后高"的探测档位。
- 静止画面不编码（结果文档第六节第 4 条，第 3 步）。
- 默认拥塞控制换不换：本计划把它做成可选并量出对比，默认值留给用户定。
- 真实网络的 netem 损伤和换网测试（两台机器，第 2 步的工具与第 3 步的验证）。

---

## Global Constraints

计划 A、B 的全局约束原样有效（工具链、最低系统、依赖许可、`yq-core` 不依赖界面和 Windows、clippy 零警告、单文件不超过 2000 行、`tracing` 与类型化错误、时间戳一律 `yq_core::clock::monotonic_ns()`、测试是交付物、验证不了的标"未验证"、自动化测试不碰用户的输入和剪贴板）。以下是本计划新增或改动的：

- **协议版本不变，仍是 2。** 本计划不加线上消息、不改任何序列化结构：计数进本端的快照（`SenderSnapshot`、`ReceiverSnapshot`），自适应的输入是发送端本来就收得到的 `ReceiverReport` 和它自己的统计。新增字段只出现在 Rust 结构体里。
- **损伤链路只在 `testutil` 里。** `impair` 模块和 `connected_pair_on` 都在 `#[cfg(feature = "testutil")]` 下；产品二进制不链自定义传输。只有 `yq-bench` 为了进程内的损伤场景打开这个特性（它是量测工具，不是产品二进制）；应用和平台 crate 自己不打开。整工作区一次构建时 Cargo 会把特性叠加，那一次构建出来的应用是带着 `testutil` 的 `yq-core` 编的——产品模块没有按这个特性分支，发布用的应用二进制按 crate 单独构建。`testutil` 特性改为带出 `iroh/unstable-custom-transports` 和三个直接依赖（`iroh-base`、`noq-udp`、`n0-watcher`，锁文件里都已有，不新增包）。`iroh` 的这个特性名带 `unstable`：升级 iroh 时这一块要先编译。
- **链路的投递不用 tokio 的定时器。** 本机 tokio 的定时器晚一个系统节拍（p50 8–9ms、最大 17ms）才触发；用 `tokio::time::sleep_until` 投递时 15ms 的单程量出来 33–44ms，限速链路按 15ms 一簇放包，拥塞控制的对比全是假象。投递线程是普通线程，1ms 一片地睡、离到点 0.5ms 内自旋；到期且队列为空的包直接入收件箱。帧级节奏同理只能用 `std::thread` 睡到点前再自旋；接收端的 60ms 帧时限实际在 60–77ms 之间生效，结果文档要写明。
- **票据里的链路地址由调用方拼。** 只挂自定义传输的端点 `Endpoint::addr()` 不报地址；`connected_pair_on` 返回的 `NodeEndpoint.addr` 是"端点 id + 自定义地址"。
- **QUIC 的丢包计数不是丢包率。** ±30ms 的逐包抖动下，链路一个包没丢，QUIC 也报 25–33% 的包"丢了"。控制器不读 `lost_packets`，也不读迟到和丢弃：丢包造成的迟到和排队造成的迟到分不开（2% 丢包下一帧 14 个包，21.5% 的帧要等一次重传，与发多少无关）。控制器只读积压——写出的帧数减接收端报告的收到帧数——和关键帧请求数。接收端是取到包头时计"收到"的，负载之下成批到达，一步里能量出 60 帧/秒而链路只装得下 30：链路的容量按整段积压期累计着读，不按单步。
- **帧率上限不丢帧。** 采集线程照常轮询采集（结果文档第六节第 13 条、裁定 R36），最新的一帧扣在手里，节拍器的格子到了才交出去；格子错过超过两个间隔算停顿，补交一帧后把格子重定到"现在 + 间隔"，不连发。上限为零就是不设限，行为与今天逐字节相同。
- **本机编码器的码率在构造时定下，运行中改不动；构造码率是编码器的码控目标。** Quick Sync H.264 MFT 在现有构造顺序下，运行中改码率的 `SetValue` 回 Ok 却被忽略（`planc-probe-facts.md` 第三节）。探针当初据此写下"只管填充、复杂内容不受约束"——**Task 8 的车道实测把它订正了**：同一个 1080p 合成源过 4 Mbit/s 的限速链路、不带自适应，编码器按 2000 kbps 构造时输出 2.2 Mbit/s、60 帧/秒全程流畅、0 帧作废（CBR 与不垫的 UnconstrainedVBR 一样），按 4000 kbps（正好等于链路）或 8000 kbps 构造时是死流。也就是说预算以下的内容被垫上去、预算以上的被压下来；探针里"2000 kbps 照样 9.1 Mbit/s"的内容是压到量化上限也压不下去的一类。本计划的控制器 v1 不为此改：它以帧率上限为主、码率目标为辅（码率目标照样交给 `set_bitrate_kbps`，别的编码器可能跟；不跟而填充的只在目标持久地低很多时重建一次编码器），在限速链路上把死流救成 21–60 帧/秒的可用流；但"按链路容量提前重建编码器"是更有效的杠杆（Task 8 的车道里触发重建的那一次直接回到 60 帧/秒、积压为零），v2 以码率先行与按需关键帧的请求节流并列为第 3 步的头两件事，要不要提前由用户定。构造码率的测试带宽（1200–36000 kbps）保持不动。4K 上这台机器的 H.264 编码环 p50 12.9 ms（Task 9 实测；设计 7.5 给 4K60 的预算是转换 1–3 ms 加编码 3–8 ms，高约 2 ms，仍在 16.7 ms 的帧预算内）；HEVC 的 4K 编码环约 20 ms，编不进 60 fps，所以 4K 合成链只走 H.264。
- **按需关键帧在过载时是放大器。** 每个迟到帧触发一次按需关键帧，发送端立刻回一个（计划 A 的规则）。真实 1080p 帧上一条装不下流的链路里，30 秒会有 298–319 次请求、发出 300 多个关键帧，解码为零——流一旦失步就再也回不来（Task 8 的车道实测，进程内）；2% 丢包下 10 秒也有 88–93 次。本计划不改这条规则：请求节流与自适应以码率先行并列为第 3 步的头两件事，结果文档把它列在给第 3 步的输入里。
- **关键帧不因大而作废。** 一帧 96KB 的 H.264 关键帧在慢于约 13Mbit/s 的链路上不可能在 60ms 内到齐；作废它再要一条，来的同样大，失步之后就再也回不来（损伤链路上实测：解码数为零）。关键帧用自己的时限，取跨帧阻塞的上界；普通帧仍是 60ms。这条改了计划 A 的接收规则，留给用户确认。
- **堆积先表现为延迟，不是停顿。** 写端只在单向流并发数用尽时才阻塞，QUIC 缓冲区里能堆下上百帧；先进先出之下接收端的时限不触发，画面只是越来越旧。所以基准同时报最长上屏间隔、玻璃到玻璃的 p50/p99 和发送端的积压，门禁三条都要。
- **拥塞控制是配置，不是结论。** `EndpointConfig.cc` 默认 `Cubic`（与今天相同）；`Bbr3` 由基准的 `--cc bbr3` 打开。同一条 2% 丢包、30ms 往返的链路上，4 MiB 的回声 CUBIC 用 13.1 秒、BBR3 用 0.80 秒；限速链路上两者都跑满，BBR3 缓冲区丢包少、最大排队延迟小。接到真实管线之后（Task 8 的车道，进程内，1080p 合成源）：2% 丢包下 CUBIC 10 秒解码数为零（93 次关键帧请求），BBR3 上屏 312 帧、最长间隔 533 ms、首帧 152 ms。换不换默认值由用户定（结果文档把它列成待决）。
- **冻结的口径同 M4。** 相邻两次上屏的间隔超过 max(3 × 帧间隔, 50ms) 算一次冻结，冻结时长记整个间隔；首帧之前和关闭之后不计。
- **"跨帧阻塞"的可操作定义。** 一帧迟到被作废后，它不挡住后面的帧：从作废到下一帧解码成功的间隔有上界（时限 60ms + 一次 STOP 往返 + 等到一条关键帧，另留余量），整段运行里相邻两次上屏的最长间隔不超过这个上界。上界的数值先取 1 秒（暂定），关键帧的时限取同一个数；第一次在损伤链路上量出分布后由基准收紧并钉进门禁；阈值怎么来的写进结果文档。Task 2 的集成测试已经量到一半：流稳定之后间隔都在 0.3 秒以内，但 CUBIC 的慢启动超调会让 16 次运行里的 6 次在前两秒超过 1 秒——正式的基准运行（Task 13）拿量出的分布判这条上界定在哪，达不到就如实记"未达标"，不调门槛。设计第 211 条自己算过：2% 丢包下只靠重传达不到 M4，冗余纠错是第 3 步的事——本计划只保证这个上界，不保证冻结时长。
- **对端声明的长度不决定分配。** bincode 解码 `String` 时按长度前缀先分配再填充，不设上界时一个二十字节的帧能让进程中止（实测）。共享的解码入口带上按报文种类的上界（常量泛型），每个调用点写明自己那种报文的上限；新的解析入口一律经它。
- **性能数字的规矩不变。** 只在 release 构建、安静窗口、显示器点亮、合成器按刷新率、主控窗口隐匿的运行里采；损伤链路上的数字是"进程内"，不是网络，报告的 `network_label` 写 `in-process-<profile>`，它的"玻璃到玻璃"止于解码完成、交给假上屏器，不与二进程的数字相比；会开窗口的测量（4K 合成源的二进程运行）只在用户离开时跑，损伤场景不开窗、随时可以跑，但同样要安静窗口。接收端报告和统计任务的节拍是 tokio 的 100ms 定时器，本机上实际是 100–117ms。
- **依赖版本不动**：iroh 1.7.0、Slint 1.19.1、winit 0.30.13、windows 0.101.0。新增的直接依赖只有 `noq-proto = "1.7"`（`yq-core`，选拥塞控制用）和 `testutil` 下的 `iroh-base`、`noq-udp`、`n0-watcher`。模糊测试不引入 `libfuzzer-sys`、`arbitrary`、`cargo-fuzz`：门禁里跑的是固定种子的结构化随机输入，CI 的 Ubuntu 上另有一门更长的同样输入。
- **分支**：在分支 `phase1c-weaknet` 上本地提交（计划 B 并入 `main` 之后从 `main` 切出），不推送。并行任务各用一个 `.worktrees/<任务名>` 工作树和分支 `phase1c-<任务名>`，由控制者合入 `phase1c-weaknet`；并入 `main` 前先问用户。
- **跨目标和 CI 验不了的就说验不了。** 本机只有 `x86_64-pc-windows-msvc` 一个目标、没有远程；`yq-core` 的跨目标 `cargo check` 放在 CI 里，本地只在不装新目标的前提下跑 `tools/check.sh`。CI 文件以 GitHub Actions 为假设写出，第一次推送前标"未验证"。

---

## Review Focus

设计文档隐含、但没有哪个任务的测试会顺带覆盖、最可能伤到使用者的八种情况。每一行在拥有那段代码的任务里都有测试钉住。

1. **对端不经验令牌核对就能让被控端进程中止**（声明的长度是伪造的）。bincode 解码 `String` 时按长度前缀先分配再填充：一个二十字节的帧写上 2^45 的长度，进程中止，而 `Hello` 是在验令牌之前解码的。应该发生的：不分配、报错、会话照常。Task 10 的 `an_input_event_whose_text_lies_is_unknown`、`a_clipboard_message_whose_text_lies_is_unknown`、`a_body_that_fills_its_limit_still_decodes` 钉住它，`parse_fuzz.rs` 的八项模糊测试守着每一个解析入口。所以 Task 10 排在第一个执行。
2. **损伤链路量出来的不是弱网**。tokio 的定时器在本机晚一个系统节拍才触发：用它投递，15ms 的单程量出 33–44ms，限速链路成簇放包，拥塞控制的对比全是假象。应该发生的：延迟就是往返的一半，限速就是那个速率，同一个种子做同样的决定。Task 1 的 `the_delay_is_the_round_trip`、`the_rate_cap_holds_the_link_to_its_rate`、`the_same_seed_makes_the_same_decisions` 钉住它。
3. **流一旦失步就回不来**。一帧 96KB 的关键帧在慢于约 13Mbit/s 的链路上 60ms 内到不齐，作废它再要一条，来的同样大。应该发生的：关键帧等到自己的时限，后面的帧跟着解出来；普通帧照旧作废；超过自己时限的关键帧也作废。Task 12 的 `a_keyframe_too_big_for_the_frame_deadline_still_decodes`、`an_ordinary_frame_past_its_deadline_is_still_abandoned`、`a_keyframe_past_its_own_deadline_is_abandoned` 钉住它。
4. **链路慢了，画面只是越来越旧**。发送端的 QUIC 缓冲区能堆下上百帧而写端毫无感觉，先进先出之下接收端的时限不触发。应该发生的：上限跟着链路落下去，积压排空，之后发出去的帧几乎都上屏。Task 6 的仿真 `a_slow_link_is_capped_to_what_it_delivers`、`a_link_that_collapses_is_handled_without_a_long_backlog`、`a_link_that_slows_gradually_is_followed_down` 钉住控制律，Task 7 的 `a_slow_link_is_followed_down` 钉住它在真实管线上的效果（同一任务里自适应关着的那条是对照：同样的链路只解 3–5 帧）。
5. **自适应在好链路上乱动**：把关键帧出门当成超载，把成批到达的报告读成更快的链路，探测超调之后砍得太深。应该发生的：干净链路零刀零探测，容量按整段积压期读，失败的探测只退回原处。Task 6 的 `a_keyframe_going_out_is_not_overuse`、`a_clean_link_is_never_cut_or_measured`、`a_bunched_report_does_not_read_as_a_faster_link`、`a_failed_probe_falls_back_to_where_it_started`，Task 7 的 `a_clean_link_is_left_alone` 钉住它。
6. **帧率上限丢帧或者连发**。应该发生的：最新的一帧扣在手里到点再交，格子错过超过两个间隔算停顿、补一帧后重定格子，上限为零时逐字节回到原来的行为。Task 3 的 `the_newest_frame_is_the_one_delivered`、`no_burst_after_500ms_stall`、`grid_never_discharges_a_backlog`、`zero_interval_means_no_cap` 钉住它。
7. **码率请求和重建到了编码器却不是那个意思**：重建后第一帧不是关键帧，接收端重同步不了；一次重建的请求被送了两遍。应该发生的：重建后的那一帧带关键帧标记，控制器数的重建数与编码器收到的一样多，关着的时候一个请求都没有。Task 7 的 `the_bitrate_and_the_rebuild_reach_the_encoder`、`without_the_controller_nothing_is_asked_of_the_encoder`，Task 4 的 `rebuild_at_moves_the_padding_budget_and_starts_on_a_keyframe` 钉住它。
8. **基准和门禁说的是 debug 里过得了的数字，CI 文件一次没跑过**。应该发生的：只在 release 里断言的界限写明是哪些套件，门禁脚本在 release 里跑它们；工作流在没有远程之前一律标"未验证"，第一次推送时失败就修，不藏。Task 11 的 `tools/check.sh`（集成副本上从头跑过）与 Task 13 的结果文档第五节钉住口径。

## 文件结构

```
Cargo.toml                          改：工作区依赖加 noq-proto
Cargo.lock                          改：yq-core 的依赖列表
crates/
  yq-core/
    Cargo.toml                      改：依赖加 noq-proto；testutil 特性带出 iroh 的自定义传输与三个直接依赖
    src/protocol/wire.rs            改：decode 带上界（常量泛型）
    src/protocol/{control,frame,input}.rs   改：各调用点写明自己那种报文的上限
    src/ticket.rs                   改：TICKET_MAX_LEN，解码带上界
    src/platform.rs                 改：RateControl；Encoder 加 set_bitrate_kbps、rebuild_at
    src/transport/endpoint.rs       改：EndpointConfig.cc
    src/transport/impair.rs         新：损伤链路（Profile、规则、投递线程）
    src/transport/{mod,controlled}.rs   改：模块声明；ControlledSession::rtt
    src/media/pacer.rs              新：帧率上限的节拍器
    src/media/freeze.rs             新：冻结计量
    src/media/control.rs            新：自适应控制器
    src/media/send.rs               改：关键帧请求计数、帧率上限、自适应的接线（第六个单元）
    src/media/recv.rs               改：冻结计量与四个计数、关键帧的时限
    src/media/mod.rs                改：模块声明
    src/testutil.rs                 改：connected_pair_on、connected_pair_on_with；FakeEncoder 跟随码率请求
    tests/{end_to_end_loopback,receiver_pipeline,sender_pipeline,protocol_compat}.rs   改
    tests/{impair_link,impaired_stream,control_sim,adaptation,keyframe_patience}.rs   新
    tests/{lying_lengths,parse_fuzz}.rs   新
  yq-platform-windows/
    src/encoder.rs                  改：with_rate_control、set_bitrate_kbps、rebuild_at
    src/{lib,media}.rs              改：模块声明；controlled_media_synth 与两个 _with_rate_control 入口
    src/synth_capture.rs            新：合成采集源（逐帧在显卡侧生成，不开窗）
    tests/in_process_loop.rs        改：2% 丢包下的一条
    tests/{encoder_rate,synth_capture}.rs   新：显卡测试，默认不跑
  yq-bench/
    Cargo.toml                      改：yq-core 带 testutil 特性
    src/{lib,stream,first_frame,controller,report}.rs   改：新参数与两条校验、Report.extra、合成源、门槛
    src/controlled.rs               改：场景线程的两个项改 pub(crate)
    src/weaknet.rs                  新：进程内的损伤场景、门槛、报告的弱网一节
    tests/{cli,report,bench_loopback}.rs   改：新参数的测试；Report 字面量
  yq-app-desktop/
    src/controlled.rs               改：SenderConfig 字面量补三个字段
docs/bench/phase1c-results.md       新：计划 C 的结果与结论
docs/bench/reports/                 改：计划 A、B 的报告在计划 C 的代码上重出；新：phase1c-*.json
docs/superpowers/specs/2026-12-16-yqdesk-design.md   改：计划 C 落地的内容回写
tools/check.ps1                     改：两遍 clippy、四个 release 套件、模糊测试
tools/check.sh                      新：yq-core 在哪都能跑的门禁
.github/workflows/ci.yml            新：三个作业（未验证）
```

## 并行分组

任务编号是写草稿时的编号，**不等于执行顺序**；本文档里的任务已经按执行顺序排好，从头到尾做就是对的。Plan C 建立在计划 B 并入 `main` 之后的树上（Task 10 的输入帧和剪贴板帧、流优先级都是计划 B 的）。下文不带"计划 B"三个字的 Task N 都指计划 C 的任务。

- **Task 10 最先做，单独做**：它修的是对端不经验令牌核对就能让进程中止的路径，只碰 `protocol/`、`ticket.rs` 和它们的新测试，谁都不依赖它、它也不依赖谁。
- Task 1（损伤链路）是后面一半任务的地基，在 Task 10 之后先做；它做的时候两条车道可以同时开工：Task 3（节拍器，只碰 `send.rs` 的采集循环、一个新的 `pacer.rs` 和两个下游的 `SenderConfig` 字面量）与 Task 4（编码器的码率接口，只碰 `platform.rs`、`testutil.rs` 的 `FakeEncoder` 和平台 crate）。
- Task 1 合入之后三条车道同时开工：Task 2（`send.rs` 的计数、`controlled.rs` 的 `rtt`、损伤链路上的集成测试）、Task 5（`recv.rs` 的冻结计量）、Task 6（`control.rs`，一个新文件加 `mod.rs` 一行）。
- Task 12（关键帧的时限）在 Task 5 和 Task 2 之后：它改的是 Task 5 之后的 `recv.rs`，测试读 Task 2 加的计数。
- Task 7（接线）在 Task 2、3、4、6、12 都合入之后：它改 `send.rs`、用 Task 6 的控制器和 Task 4 的接口，集成测试走 Task 1 的链路。
- Task 9（4K 合成源）、Task 8（基准的损伤场景）、Task 11（CI 与门禁）在 Task 7 之后同时开工：基准车道先做 Task 9 再做 Task 8（同一个 crate；Task 8 的损伤场景拍的是 Task 9 的合成源，全程不开窗），Task 11 只碰 `tools/` 和 `.github/`。Task 11 的门禁脚本点名了到 Task 12 为止的全部 release 套件，所以它排在那些套件都有了之后。
- Task 13 最后。
- 文件归属：每个任务只改自己列出的文件。`crates/yq-core/src/media/mod.rs` 被 Task 3、5、6 各加一行模块声明，按字母序插入，合并时由控制者取排序后的并集。`crates/yq-core/src/media/send.rs` 被 Task 3（节拍器）、Task 2（关键帧请求计数）、Task 7（接线）先后修改，每个都在前一个合入之后才开始；`recv.rs` 被 Task 5、Task 12 先后修改；`tests/receiver_pipeline.rs` 被 Task 5、Task 12 先后修改；`tests/protocol_compat.rs` 被 Task 10 改、计划 B 也改过，Task 10 的锚点以计划 B 之后的文本为准。`crates/yq-app-desktop/src/controlled.rs` 与 `crates/yq-bench/src/controlled.rs` 里的 `SenderConfig` 字面量被 Task 3 和 Task 7 先后各补字段。`crates/yq-bench` 的 `src/{lib,stream,controlled,first_frame,report}.rs` 与 `tests/{cli,report,bench_loopback}.rs` 被 Task 9、Task 8 先后修改；`crates/yq-core/src/testutil.rs` 被 Task 1、Task 4、Task 8 先后修改。**计划 B 先于计划 C 落地**：两份计划共改的文件里，计划 B 加的字段、`.args` 行、模块与分支在计划 C 的每一处编辑里都原样保留，各任务在自己的编辑点写明了保留什么、跳过什么（Task 9 与 Task 8 在基准 crate 上与计划 B 的 Task 16 重叠最多）。

### 测试约定

- 沿用计划 A、B 的：单元测试写在模块里，集成测试放 `crates/<crate>/tests/`；`yq-core` 的测试不带 `--features`（crate 自带的 dev-dependency 已打开 `testutil`），clippy 要带 `--features testutil` 才扫得到损伤链路那部分代码。
- 上了损伤链路的测试用 `yq_core::testutil::connected_pair_on(profile)`，两个端点只挂这一条传输；链路的规则由 Task 1 的 `Profile::{CLEAN, m4, capped}` 给，种子固定。要选拥塞控制器的用 Task 8 加的 `connected_pair_on_with(profile, cc)`。
- **只在 release 里断言的界限**：跟管线跑得多快有关的数字（排空之后多少帧解码、上限跟到哪里、首帧在多少毫秒内上屏、恢复用了几秒）只在 release 构建里断言，debug 构建里要么不断言、要么整条测试不编译（R47：debug 的管线慢一个数量级，量的是机器）。计数类的断言在每个构建里都成立。门禁脚本在 release 里再跑一遍这些套件：`end_to_end_loopback`、`impaired_stream`、`adaptation`、`keyframe_patience`。
- 每个启动管线、链路或子进程的套件都包在 `timeout <秒> cargo test …` 里跑，卡死要表现为可报告的失败；整 crate 用 `--no-fail-fast`，不在第一个失败的套件处停下。发送端压垮链路之后写端可能停在流控上，这类测试的收尾是有界的等待、不断言结果。
- 模糊测试不引入 `libfuzzer-sys`、`arbitrary`、`cargo-fuzz`：`tests/parse_fuzz.rs` 是固定种子的结构化随机输入，轮数由 `YQ_FUZZ_ROUNDS` 给（默认 50 000，门禁里一百万，CI 的 Ubuntu 上一千万）。
- 控制器的仿真由 `YQ_SIM_TRACE=1` 打印每一步的状态，调参时用 `--exact <场景名>` 单独跑一条，否则几条测试的输出会交错。
- 显卡测试标 `#[ignore = "需要桌面会话和显卡"]`，一条一条单独跑（`-- --ignored --nocapture`）；不开窗口的可以随时跑，会开窗口的（基准本体、`AnimWindow`、界面测试）只在用户离开时跑。

---

### Task 10: 解析器的上界与模糊测试

每一个吃对端字节的解析器，都要能吃下任意字节而不慌：不 panic、不挂起、也不按对端说的数字去分配内存。这个任务先给共享的 bincode 解码入口加上上界，再用固定种子的结构化随机输入把所有解析器过一遍。上界不是假想的：把计划 B 的输入帧里字符串的长度前缀改成 2^45，进程中止（`memory allocation of 35184372088832 bytes failed`，退出码 0xC0000409）。bincode 2.0.1 解码 `String` 时先 `vec![0u8; len]` 再填充，而 `len` 就是刚读到的长度前缀；它的上界只在配置了 `with_limit` 时才检查，且是常量泛型。`ControlMessage::Hello` 在验令牌之前解码，同一个入口。

**这个任务没有前置依赖，建议整个计划第一个执行**：它修的是计划 A 留下的、对端不经令牌核对就能触发的路径；计划 B 合入后多出的两个调用点（`decode_input`、`decode_clipboard`）也在这里一并改掉。

**Files:**
- Modify: `crates/yq-core/src/protocol/wire.rs`、`crates/yq-core/src/protocol/control.rs`、`crates/yq-core/src/protocol/frame.rs`、`crates/yq-core/src/protocol/input.rs`、`crates/yq-core/src/ticket.rs`、`crates/yq-core/tests/protocol_compat.rs`
- Create: `crates/yq-core/tests/lying_lengths.rs`、`crates/yq-core/tests/parse_fuzz.rs`

**Interfaces:**
- Consumes: 计划 A、B 的解析入口（`wire::decode`、`decode_control`、`FrameHeader::decode`、`Ticket::decode_from_string`、`Codec::from_u8`、`decode_input`、`decode_clipboard`、`decode_move_datagram`）；bincode 2.0.1 的 `Configuration<LittleEndian, Fixint, Limit<N>>`。
- Produces（`yq_core::protocol::wire`）: `pub fn decode<const LIMIT: usize, T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError>`——不相信任何超出 `LIMIT` 字节的长度前缀；线上字节与原来逐字节相同（编码不受影响，`encode` 和 `wire_config` 不变）。
- Produces（`yq_core::ticket`）: `pub const TICKET_MAX_LEN: usize = 4096;`
- 测试读的环境变量: `YQ_FUZZ_ROUNDS`（每个解析器的轮数，默认 50 000；CI 用 1 000 000）。
- 各调用点的上限（都是协议里已经写明的数）：控制帧正文 `CONTROL_MAX_LEN`（64 KiB）、包头 `FRAME_HEADER_LEN`（27）、票据 `TICKET_MAX_LEN`（4 KiB）、输入帧正文 `INPUT_MAX_LEN`（4 KiB）、剪贴板帧正文 `CLIPBOARD_MAX_LEN`（1 MiB）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/src/ticket.rs`：先只加常量（`TICKET_TTL` 之后），否则新测试编不过:

```rust
/// The most bytes a ticket's body may take: a public key, a handful of
/// addresses and a relay URL come to a few hundred.
pub const TICKET_MAX_LEN: usize = 4096;
```

`crates/yq-core/tests/lying_lengths.rs`（新文件）:

```rust
//! A length prefix that comes from the peer bounds what a parser reads,
//! never what it allocates.
//!
//! Every body below is honest except for one inner length that claims
//! 32 TiB. bincode sizes a vector or a string from the length prefix it has
//! just read and only then fills it, so a decoder without a limit hands that
//! claim straight to the allocator and the process aborts. These parsers
//! run on both ends before any token is checked.

use base64::Engine as _;
use iroh::{EndpointAddr, RelayUrl, SecretKey, TransportAddr};
use yq_core::protocol::{
    CLIPBOARD_MAX_LEN, CONTROL_MAX_LEN, Capabilities, ClipboardMessage, ControlMessage,
    INPUT_MAX_LEN, InputEvent, InputKind, PROTOCOL_VERSION, decode_clipboard, decode_control,
    decode_input, encode_clipboard, encode_control, encode_input,
};
use yq_core::ticket::{TICKET_MAX_LEN, TICKET_PREFIX, TICKET_TTL, Ticket, new_ticket};

/// 2^45, little endian: what bincode's fixed-int mode reads a length as.
const HUGE: [u8; 8] = [0, 0, 0, 0, 0, 0x20, 0, 0];
const TEXT: &str = "来自对端的文字";

fn at(needle: &[u8], haystack: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the honest frame contains the marker")
}

/// `frame` with the length prefix that follows `marker` made huge.
fn lying_after(marker: &[u8], frame: &[u8]) -> Vec<u8> {
    let mut lied = frame.to_vec();
    let start = at(marker, frame) + marker.len();
    lied[start..start + 8].copy_from_slice(&HUGE);
    lied
}

/// `frame` with the length prefix that precedes `marker` made huge.
fn lying_before(marker: &[u8], frame: &[u8]) -> Vec<u8> {
    let mut lied = frame.to_vec();
    let start = at(marker, frame) - 8;
    lied[start..start + 8].copy_from_slice(&HUGE);
    lied
}

#[test]
fn a_hello_whose_capability_list_lies_is_unknown() {
    let token = [0xA5u8; 32];
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token,
        capabilities: Capabilities {
            codecs: vec![0, 1],
            max_width: 3840,
            max_height: 2160,
        },
        permission: 0,
    };
    let frame = encode_control(&hello).expect("a test message encodes");
    assert_eq!(decode_control(&frame).ok(), Some(hello));
    let lied = lying_after(&token, &frame);
    assert!(decode_control(&lied).is_err());
}

#[test]
fn an_input_event_whose_text_lies_is_unknown() {
    let event = InputEvent {
        seq: 7,
        t_ns: 9,
        kind: InputKind::Text(TEXT.into()),
    };
    let frame = encode_input(&event).expect("a test event encodes");
    assert_eq!(decode_input(&frame).ok().as_ref(), Some(&event));
    let lied = lying_before(TEXT.as_bytes(), &frame);
    assert!(decode_input(&lied).is_err());
}

#[test]
fn a_clipboard_message_whose_text_lies_is_unknown() {
    let message = ClipboardMessage::Text(TEXT.into());
    let frame = encode_clipboard(&message).expect("a test message encodes");
    assert_eq!(decode_clipboard(&frame).ok().as_ref(), Some(&message));
    let lied = lying_before(TEXT.as_bytes(), &frame);
    assert!(decode_clipboard(&lied).is_err());
}

#[test]
fn a_ticket_whose_relay_url_lies_is_an_error() {
    let mut addr = EndpointAddr::new(SecretKey::from([9u8; 32]).public());
    let url: RelayUrl = "https://example.com".parse().expect("a test URL parses");
    addr.addrs.insert(TransportAddr::Relay(url));
    let ticket = new_ticket(addr, [3; 32], TICKET_TTL).expect("a test ticket is created");
    let text = ticket.encode_to_string();
    assert!(Ticket::decode_from_string(&text).is_ok());
    // A real ticket is a few hundred bytes; the limit leaves room to grow.
    assert!(text.len() * 4 < TICKET_MAX_LEN);

    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&text[TICKET_PREFIX.len()..])
        .expect("the ticket body is base64");
    let lied = lying_before(b"https://example.com/", &bytes);
    let mut text = String::from(TICKET_PREFIX);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode_string(&lied, &mut text);
    assert!(Ticket::decode_from_string(&text).is_err());
}

#[test]
fn a_body_that_fills_its_limit_still_decodes() {
    // An input body is a variant, a sequence number, a timestamp and the
    // text's length before the text itself.
    let event = InputEvent {
        seq: 1,
        t_ns: 1,
        kind: InputKind::Text("x".repeat(INPUT_MAX_LEN - 24)),
    };
    let frame = encode_input(&event).expect("a test event encodes");
    assert_eq!(frame.len(), INPUT_MAX_LEN + 4);
    assert_eq!(decode_input(&frame).ok().as_ref(), Some(&event));

    // A control body is a variant, a version, the token, the list's length,
    // two extents and a permission byte before the list itself ends.
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token: [7; 32],
        capabilities: Capabilities {
            codecs: vec![0; CONTROL_MAX_LEN - 51],
            max_width: 0,
            max_height: 0,
        },
        permission: 0,
    };
    let frame = encode_control(&hello).expect("a test message encodes");
    assert_eq!(frame.len(), CONTROL_MAX_LEN + 4);
    assert_eq!(decode_control(&frame).ok(), Some(hello));

    let message = ClipboardMessage::Text("y".repeat(CLIPBOARD_MAX_LEN - 12));
    let frame = encode_clipboard(&message).expect("a test message encodes");
    assert_eq!(frame.len(), CLIPBOARD_MAX_LEN + 4);
    assert_eq!(decode_clipboard(&frame).ok().as_ref(), Some(&message));
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test lying_lengths -j 6 -- --exact an_input_event_whose_text_lies_is_unknown --nocapture`
Expected: 进程中止，输出 `memory allocation of 35184372088832 bytes failed`，cargo 报退出码 `0xc0000409`（或 127）。`a_clipboard_message_whose_text_lies_is_unknown` 同样中止；`a_hello_whose_capability_list_lies_is_unknown` 和 `a_ticket_whose_relay_url_lies_is_an_error` 在修之前就能过——`Vec<u8>` 走 serde 的逐元素路径不预分配，iroh 把 `EndpointAddr` 整个序列成一个字符串、改中继网址的长度只是让地址解不出——它们留在文件里钉住这两条路径不退化。`a_body_that_fills_its_limit_still_decodes` 此时也过，它钉的是修完后上界不误伤。

- [ ] **Step 3: 实现**

- `crates/yq-core/src/protocol/wire.rs`（完整文件）:

```rust
//! Wire encoding: one bincode configuration for every byte YQdesk puts on the wire.

use bincode::config::{Configuration, Fixint, Limit, LittleEndian};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The one and only bincode configuration: little endian, fixed-width integers.
///
/// Changing any part of this changes the wire format for every peer ever built.
pub fn wire_config() -> impl bincode::config::Config {
    bincode::config::standard()
        .with_fixed_int_encoding()
        .with_little_endian()
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("encode: {0}")]
    Encode(#[source] bincode::error::EncodeError),
    #[error("decode: {0}")]
    Decode(#[source] bincode::error::DecodeError),
}

pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
    bincode::serde::encode_to_vec(v, wire_config()).map_err(WireError::Encode)
}

/// The same configuration with a byte limit, which only the decoder reads.
fn bounded<const LIMIT: usize>() -> Configuration<LittleEndian, Fixint, Limit<LIMIT>> {
    bincode::config::standard()
        .with_fixed_int_encoding()
        .with_little_endian()
        .with_limit::<LIMIT>()
}

/// Decodes one value from `bytes`, trusting no length prefix beyond
/// `LIMIT` bytes — the most a body of this kind may hold.
///
/// The limit is what stands between a hostile frame and the allocator.
/// bincode sizes a vector or a string from the length prefix it has just
/// read and only then fills it, so without a limit a twenty-byte frame can
/// ask for terabytes and the process aborts. With the limit, a container
/// that claims more than `LIMIT` has room for is an error before anything
/// is allocated for it. The wire bytes are the same with or without it.
pub fn decode<const LIMIT: usize, T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    let (value, read) =
        bincode::serde::decode_from_slice(bytes, bounded::<LIMIT>()).map_err(WireError::Decode)?;
    if read != bytes.len() {
        // bincode 2 ignores trailing bytes; the protocol does not.
        return Err(WireError::Decode(bincode::error::DecodeError::OtherString(
            "trailing bytes".into(),
        )));
    }
    Ok(value)
}
```

  `decode` 多了一个常量泛型参数，编译器会指出每一个调用点：
- `crates/yq-core/src/protocol/control.rs`：`decode_control` 里改成 `decode::<CONTROL_MAX_LEN, _>(body).map_err(|_| ControlReadError::Unknown)`，`read_control` 里改成 `decode::<CONTROL_MAX_LEN, _>(&body).map_err(|_| ControlReadError::Unknown)`。
- `crates/yq-core/src/protocol/frame.rs`：`FrameHeader::decode` 里改成 `decode::<FRAME_HEADER_LEN, _>(bytes)`。
- `crates/yq-core/src/ticket.rs`：`decode_from_string` 里改成 `let ticket: Ticket = decode::<TICKET_MAX_LEN, _>(&bytes).map_err(|error| match error {`（其余不动）。
- `crates/yq-core/src/protocol/input.rs`（计划 B 的）：上限必须是 `const` 才能传给 `decode`，所以私有拆帧函数的上限从运行时参数改成常量泛型。函数叫什么不要紧，三个函数的最终形状是:

```rust
fn unframe<const MAX_LEN: usize, T: DeserializeOwned>(frame: &[u8]) -> Result<T, FrameError> {
    let Some((len_bytes, body)) = frame.split_first_chunk::<4>() else {
        return Err(FrameError::Closed);
    };
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len > MAX_LEN {
        return Err(FrameError::TooLarge);
    }
    if body.len() != len {
        return Err(FrameError::Closed);
    }
    decode::<MAX_LEN, _>(body).map_err(|_| FrameError::Unknown)
}

pub fn decode_input(frame: &[u8]) -> Result<InputEvent, FrameError> {
    unframe::<INPUT_MAX_LEN, _>(frame)
}

pub fn decode_clipboard(frame: &[u8]) -> Result<ClipboardMessage, FrameError> {
    unframe::<CLIPBOARD_MAX_LEN, _>(frame)
}
```

- `crates/yq-core/tests/protocol_compat.rs`：`trailing_bytes_are_rejected` 里两处 `decode::<ControlMessage>(&bytes)` 改成 `decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes)`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test lying_lengths -j 6`
Expected: 5 项通过。四个说谎的长度都变成错误而不是中止；顶格的输入帧、控制帧、剪贴板帧仍解得出来（上界按"不超过"判，不误伤正好填满的正文）。

- [ ] **Step 5: 写模糊测试**

`crates/yq-core/tests/parse_fuzz.rs`（新文件；随机数是 SplitMix64，损伤链路用的同一个，固定种子、逐平台相同）:

```rust
//! Every parser of network data, fed random and mutated input from a fixed
//! seed: none of them may panic, hang or allocate by an attacker's say-so.
//!
//! The default round count keeps the whole file under two seconds in the
//! gate; CI raises it with `YQ_FUZZ_ROUNDS` (see `.github/workflows/ci.yml`).
//! Each parser gets pure random bytes and honest messages that are mutated
//! in the ways a broken or hostile peer produces: a flipped bit, a
//! truncation, trailing bytes, and a length prefix that lies in either
//! direction.
use std::time::Instant;

use iroh::SecretKey;
use yq_core::protocol::{
    CONTROL_MAX_LEN, ClipboardMessage, Codec, ControlMessage, FRAME_HEADER_LEN, FrameHeader,
    InputEvent, InputKind, MouseButton, MoveDatagram, ReceiverReport, SenderStats,
    decode_clipboard, decode_control, decode_input, decode_move_datagram, encode_clipboard,
    encode_control, encode_input, encode_move_datagram, wire::decode,
};
use yq_core::ticket::{TICKET_TTL, Ticket, new_ticket};

/// Rounds per parser in this run: the default, or `YQ_FUZZ_ROUNDS` when it
/// parses to a positive number.
fn rounds() -> usize {
    std::env::var("YQ_FUZZ_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|rounds: &usize| *rounds > 0)
        .unwrap_or(50_000)
}

/// SplitMix64: tiny, public domain, the same on every platform — the
/// generator the impaired link uses too.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0x0BF5_8476_D1CE_4E5B);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() >> 24) as u8
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        (0..self.below(max_len + 1)).map(|_| self.byte()).collect()
    }

    /// One of the four mutations, applied in place.
    fn mutate(&mut self, bytes: &mut Vec<u8>) {
        match self.below(5) {
            0 if !bytes.is_empty() => {
                let at = self.below(bytes.len());
                bytes[at] ^= 1 << self.below(8);
            }
            1 => bytes.truncate(self.below(bytes.len() + 1)),
            2 => bytes.extend(self.bytes(64)),
            // A length prefix that lies: far too large, or short of the body.
            3 if bytes.len() >= 4 => {
                let lie: [u8; 4] = if self.below(2) == 0 {
                    u32::MAX.to_le_bytes()
                } else {
                    (self.below(1 << 20) as u32).to_le_bytes()
                };
                bytes[..4].copy_from_slice(&lie);
            }
            _ => {}
        }
    }
}

/// Runs `probe` for `rounds` rounds from `seed`; the clock only reports.
fn fuzz<T>(name: &str, seed: u64, mut probe: impl FnMut(&mut Rng) -> T) {
    let rounds = rounds();
    let mut rng = Rng(seed);
    let started = Instant::now();
    for _ in 0..rounds {
        probe(&mut rng);
    }
    let per_micros = started.elapsed().as_micros() as f64 / rounds as f64;
    println!("{name}: {rounds} rounds, {per_micros:.2} µs per round");
}

/// One length-prefixed frame to hand a parser: pure random bytes, an honest
/// one, or an honest one with trailing bytes — and half the time mutated.
fn mixed_frame(rng: &mut Rng, honest: &[Vec<u8>]) -> Vec<u8> {
    let mut frame = match rng.below(3) {
        0 => rng.bytes(80),
        1 => honest[rng.below(honest.len())].clone(),
        _ => {
            let mut frame = honest[rng.below(honest.len())].clone();
            frame.extend(rng.bytes(200));
            frame
        }
    };
    if rng.below(2) == 0 {
        rng.mutate(&mut frame);
    }
    frame
}

#[test]
fn control_messages_take_any_bytes() {
    fuzz("wire::decode::<ControlMessage>", 0x5951_0001, |rng| {
        let bytes = rng.bytes(200);
        let _ = decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes);
    });
}

#[test]
fn control_frames_take_broken_and_lying_input() {
    let messages = [
        ControlMessage::Ping { t1: 7 },
        ControlMessage::KeyframeRequest { after_seq: 99 },
        ControlMessage::ReceiverReport(ReceiverReport {
            received: 300,
            decoded: 290,
            dropped_stale: 2,
            late: 8,
            last_decoded_seq: 299,
        }),
        ControlMessage::SenderStats(SenderStats {
            target_bitrate_kbps: 8000,
            encode_us_p50: 8000,
            queue_us_p50: 1200,
            sent_fps: 59.5,
            dropped_unsent: 1,
            uni_open_waits: 0,
        }),
    ];
    let honest: Vec<Vec<u8>> = messages
        .iter()
        .map(|message| encode_control(message).expect("a test message encodes"))
        .collect();
    // "Never panics" is only worth something for a parser that is not simply
    // refusing everything: the honest frames must come back as sent.
    for (message, frame) in messages.iter().zip(&honest) {
        assert_eq!(decode_control(frame).ok().as_ref(), Some(message));
    }
    fuzz("decode_control", 0x5951_0002, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_control(&frame);
    });
}

#[test]
fn frame_headers_take_any_27_bytes() {
    fuzz("FrameHeader::decode", 0x5951_0003, |rng| {
        let mut bytes = [0u8; FRAME_HEADER_LEN];
        for byte in &mut bytes {
            *byte = rng.byte();
        }
        let _ = FrameHeader::decode(&bytes);
    });
}

#[test]
fn tickets_take_random_text_and_mutated_tickets() {
    let alphabet: &[u8] =
        b"YQ1.0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_=/+ ";
    let honest = [
        new_ticket(
            iroh::EndpointAddr::new(SecretKey::from([9u8; 32]).public()),
            [3; 32],
            TICKET_TTL,
        ),
        new_ticket(
            iroh::EndpointAddr::new(SecretKey::from([7u8; 32]).public()),
            [5; 32],
            TICKET_TTL,
        ),
    ]
    .into_iter()
    .map(|ticket| ticket.expect("a test ticket is created").encode_to_string())
    .collect::<Vec<_>>();
    fuzz("Ticket::decode_from_string", 0x5951_0004, |rng| {
        let text = match rng.below(3) {
            0 => (0..rng.below(400))
                .map(|_| alphabet[rng.below(alphabet.len())] as char)
                .collect::<String>(),
            1 => {
                let ticket = &honest[rng.below(honest.len())];
                ticket[..rng.below(ticket.len())].to_string()
            }
            _ => {
                let mut text = honest[rng.below(honest.len())].clone();
                if !text.is_empty() {
                    let at = rng.below(text.len());
                    let one = (alphabet[rng.below(alphabet.len())] as char).to_string();
                    text.replace_range(at..=at, &one);
                }
                text
            }
        };
        let _ = Ticket::decode_from_string(&text);
    });
}

#[test]
fn every_codec_byte_has_a_defined_answer() {
    for byte in 0..=255u8 {
        let _ = Codec::from_u8(byte);
    }
}

fn event(seq: u32, t_ns: u64, kind: InputKind) -> InputEvent {
    InputEvent { seq, t_ns, kind }
}

#[test]
fn input_frames_take_broken_and_lying_input() {
    let events = [
        event(
            1,
            2,
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
        ),
        event(
            2,
            3,
            InputKind::KeyUp {
                scan: 0x1E,
                extended: true,
            },
        ),
        event(3, 4, InputKind::MouseMove { x: 32768, y: 65535 }),
        event(
            4,
            5,
            InputKind::MouseButton {
                button: MouseButton::X2,
                down: true,
                x: 0,
                y: 1,
            },
        ),
        event(
            5,
            6,
            InputKind::Wheel {
                dx: -120,
                dy: 240,
                x: 9,
                y: 10,
            },
        ),
        event(6, 7, InputKind::Text("你好，YQdesk".into())),
        event(7, 8, InputKind::ReleaseAll),
    ];
    let honest: Vec<Vec<u8>> = events
        .iter()
        .map(|event| encode_input(event).expect("a test event encodes"))
        .collect();
    for (event, frame) in events.iter().zip(&honest) {
        assert_eq!(decode_input(frame).ok().as_ref(), Some(event));
    }
    fuzz("decode_input", 0x5951_0005, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_input(&frame);
    });
}

#[test]
fn clipboard_frames_take_broken_and_lying_input() {
    let messages = [
        ClipboardMessage::Text(String::new()),
        ClipboardMessage::Text("来自被控端".into()),
        ClipboardMessage::Text("x".repeat(2000)),
    ];
    let honest: Vec<Vec<u8>> = messages
        .iter()
        .map(|message| encode_clipboard(message).expect("a test message encodes"))
        .collect();
    for (message, frame) in messages.iter().zip(&honest) {
        assert_eq!(decode_clipboard(frame).ok().as_ref(), Some(message));
    }
    fuzz("decode_clipboard", 0x5951_0006, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_clipboard(&frame);
    });
}

#[test]
fn move_datagrams_take_any_bytes() {
    let honest = encode_move_datagram(0x0102_0304, 0x0102_0304_0506_0708, 0x1122, 0x3344);
    assert_eq!(
        decode_move_datagram(&honest),
        Some(MoveDatagram {
            seq: 0x0102_0304,
            t_ns: 0x0102_0304_0506_0708,
            x: 0x1122,
            y: 0x3344,
        })
    );
    fuzz("decode_move_datagram", 0x5951_0007, |rng| {
        let mut bytes = match rng.below(3) {
            0 => rng.bytes(40),
            1 => honest.to_vec(),
            _ => {
                // A datagram of another kind: the marker byte is not ours.
                let mut bytes = honest.to_vec();
                bytes[0] = rng.byte();
                bytes
            }
        };
        if rng.below(2) == 0 {
            rng.mutate(&mut bytes);
        }
        let _ = decode_move_datagram(&bytes);
    });
}
```

- [ ] **Step 6: 跑模糊测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test parse_fuzz -j 6 -- --nocapture && YQ_FUZZ_ROUNDS=1000000 timeout 900 cargo test -p yq-core --test parse_fuzz -j 6 && timeout 1800 cargo test -p yq-core -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: 8 项通过；默认 5 万轮全文件约 0.6 秒（每个解析器 0.4–12 微秒一轮，`Ticket::decode_from_string` 最慢），100 万轮约 12 秒；每个测试先确认规矩的帧原样解回（"从不 panic"只对不是一律报错的解析器有意义）。`yq-core` 原有套件不受影响（快照逐字节不变：上界不改线上格式）；clippy 无警告。这一步没有"先失败"的状态——模糊测试钉的是现状，它查到的问题在 Step 1–4 里修。

- [ ] **Step 7: Commit**

```bash
git add crates/yq-core
git commit -m "fix(core): no wire decode trusts a length prefix past its limit, and seeded fuzz for every parser"
```

---

### Task 1: 进程内损伤链路与拥塞控制选项

出口条件"进程内 2% 丢包下不出现跨帧阻塞"需要一个可复现的差网络。本任务把它做进 `yq-core` 的 `testutil`：一条进程内的链路，按固定种子的规则丢包、延迟加抖动、限速、断流；两端是只挂这条链路的 iroh 端点，QUIC 的丢包恢复和拥塞控制看到的是真实的数据报传输，不是对协议行为的模拟。规则是纯函数，有单元测试；投递由一个专用线程按精确时间做，因为 tokio 的定时器在本机晚一个系统节拍才触发。同一个任务把拥塞控制做成端点的配置：默认不变，但基准可以选 BBR3——同一条 2% 丢包、30ms 往返的链路上两者差一个数量级（`planc-probe-facts.md` 第一节）。管线过链路的测试是 Task 2，基准的场景是 Task 8。

**Files:**
- Modify: `Cargo.toml`（工作区依赖表）、`Cargo.lock`、`crates/yq-core/Cargo.toml`、`crates/yq-core/src/transport/endpoint.rs`、`crates/yq-core/src/transport/mod.rs`、`crates/yq-core/src/testutil.rs`
- Create: `crates/yq-core/src/transport/impair.rs`、`crates/yq-core/tests/impair_link.rs`

**Interfaces:**
- Consumes: iroh 1.7.0 的自定义传输（特性 `unstable-custom-transports`）：`iroh::endpoint::transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit}`、`iroh::endpoint::{Preset, QuicTransportConfig}`、`iroh::Endpoint::builder(presets::N0)…{preset, clear_ip_transports, clear_relay_transports, clear_address_lookup, alpns, transport_config}`；`iroh_base::CustomAddr::{from_parts, id, data}`；`noq_udp::RecvMeta`；`n0_watcher::{Direct, Watchable}`；`noq_proto::congestion::{Bbr3Config, ControllerFactory, CubicConfig}`；计划 B 加进 `yq-core` 的 `bytes` 依赖。全部先在草稿工程里编译、运行过（`planc-probe-facts.md` 第一节"iroh 1.7 的接口"）。
- Produces（`yq_core::transport::impair`，整个模块在 `#[cfg(feature = "testutil")]` 下）:
  - `pub const IMPAIR_TRANSPORT_ID: u64 = 0x5951;`（`YQ`，iroh 自定义地址里这条链路的传输号）
  - `#[derive(Debug, Clone, Copy, PartialEq)] pub struct Profile { pub loss: f64, pub delay: Duration, pub jitter: Duration, pub rate_bps: Option<u64>, pub buffer_bytes: usize, pub seed: u64, pub correlated_jitter: bool }`，带 `CLEAN`、`m4(seed)`（2% 丢包、15ms 单程、±30ms 逐包抖动）、`m4_correlated(seed)`（抖动随时间走）、`capped(mbps, seed)`（缓冲区 100ms，按 1200 字节整包）
  - `pub enum DropReason { Loss, BufferFull, Blackout }`；`#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub struct LinkStats { sent, dropped_loss, dropped_buffer, dropped_blackout, dropped_inbox, delivered, sent_bytes, delivered_bytes, longest_wait, peak_buffer_bytes }`
  - `pub struct Rng(u64)`（SplitMix64：`new`、`next_u64`、`next_f64`）；`pub enum Admission { Drop(DropReason), At(Instant) }`；`pub struct Pending`；`pub struct Link`（规则：`new`、`profile`、`blackout`、`is_blacked_out`、`next_release`、`release_due`、`admit`、`hold`）
  - `#[derive(Debug)] pub struct ImpairNetwork`：`pub fn new(profile: Profile) -> Arc<Self>`、`pub fn create_transport(self: &Arc<Self>, id: EndpointId) -> io::Result<Arc<ImpairTransport>>`、`pub fn start(self: &Arc<Self>)`（起投递线程 `yq-impair-link`，端点绑定前调一次）、`pub fn blackout(&self, for_time: Duration)`、`pub fn stats(&self) -> LinkStats`
  - `pub fn addr_of(id: EndpointId) -> CustomAddr`；`pub fn link_address(endpoint: &iroh::Endpoint) -> iroh::EndpointAddr`（票据里的地址：端点 id + 链路地址——只挂自定义传输的端点 `Endpoint::addr()` 不报地址）
  - `pub struct ImpairPreset(pub Arc<ImpairTransport>)`（新类型：外来的 `Preset` 不能给 `Arc<本地类型>` 实现）
- Produces（`yq_core::transport`）: `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub enum CongestionControl { #[default] Cubic, Bbr3 }`；`EndpointConfig` 加 `pub cc: CongestionControl`；`pub(crate) fn transport_config(cfg: &EndpointConfig) -> Result<QuicTransportConfig, TransportError>`（`build_endpoint` 和 `testutil` 共用）
- Produces（`yq_core::testutil`，`testutil` 特性下）: `pub async fn endpoint_on(network: &Arc<ImpairNetwork>, key: SecretKey, accept: bool) -> NodeEndpoint`；`pub async fn connected_pair_on(profile: Profile) -> (Arc<ControlledSession>, Arc<ControllerSession>, Arc<ImpairNetwork>)`
- 链路的规则（都在 `Link::admit` / `release_due`，单元测试钉住）：先看断流（窗口里的包当场丢，已排队、到点落在窗口里的也丢），再抽随机丢包，再过限速——`on_wire = max(now, last finish)`，`finish = on_wire + len × 8 / rate`，包在最后一个比特离开时到达，缓冲区满（按字节）就丢；最后加抖动（均匀 `-jitter..=jitter`，延迟不为负）。`correlated_jitter` 为真时抖动是随时间走的折线（每 20ms 一个新目标），相邻的包拿到几乎一样的延迟。种子只决定随机数：同种子同决定。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/impair_link.rs`（链路在真实 QUIC 上的行为；回声大于 1MiB 时写端必须单独起任务，否则流控窗口一满就死锁——文件里的 `echo_round_trip` 就是这么写的）:

```rust
//! The impaired link under real QUIC: two endpoints in this process talk
//! through it by address, a ticket and a handshake cross it, and the link's
//! rules show up as the numbers they claim. Nothing here opens a socket.
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::{Endpoint, SecretKey};
use yq_core::clock::monotonic_ns;
use yq_core::protocol::{ALPN, ControlMessage};
use yq_core::testutil::{connected_pair_on, endpoint_on};
use yq_core::transport::impair::{ImpairNetwork, Profile, link_address as link_addr};

/// A link with the profile, its delivery thread, and two endpoints on it:
/// `a` accepts, `b` connects.
async fn pair(profile: Profile) -> (Endpoint, Endpoint, Arc<ImpairNetwork>) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let a = endpoint_on(&network, SecretKey::from([1u8; 32]), true)
        .await
        .endpoint;
    let b = endpoint_on(&network, SecretKey::from([2u8; 32]), false)
        .await
        .endpoint;
    (a, b, network)
}

/// Echoes every accepted stream back.
fn echo(a: Endpoint) {
    tokio::spawn(async move {
        while let Some(incoming) = a.accept().await {
            let conn = incoming.accept().unwrap().await.unwrap();
            tokio::spawn(async move {
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    tokio::spawn(async move {
                        tokio::io::copy(&mut recv, &mut send).await.unwrap();
                        send.finish().unwrap();
                    });
                }
            });
        }
    });
}

/// Sends `payload` on one stream and returns the echo.  The writing runs in
/// its own task: an echo larger than the flow-control windows deadlocks
/// otherwise, because the echoer cannot read while its writing is blocked on
/// credit that only a reader grants.
async fn echo_round_trip(conn: &iroh::endpoint::Connection, payload: &[u8]) -> Vec<u8> {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let bytes = payload.to_vec();
    let writer = tokio::spawn(async move {
        send.write_all(&bytes).await.unwrap();
        send.finish().unwrap();
    });
    let echoed = recv.read_to_end(payload.len() + 1024).await.unwrap();
    writer.await.unwrap();
    echoed
}

/// The tests of the link's rules under real QUIC come from the probe that
/// established them; only the names of the link's items changed.
#[tokio::test]
async fn endpoints_talk_through_the_link_by_address() {
    let (a, b, link) = pair(Profile::CLEAN).await;
    echo(a.clone());
    // The endpoint itself advertises nothing: a ticket carries the address
    // `link_addr` builds instead.
    assert!(a.addr().addrs.is_empty(), "{:?}", a.addr());
    let addr = link_addr(&a);

    let conn = b.connect(addr, ALPN).await.unwrap();
    let payload = vec![7u8; 1 << 20];
    assert_eq!(echo_round_trip(&conn, &payload).await, payload);
    let stats = link.stats();
    assert!(stats.delivered > 0 && stats.dropped_loss == 0, "{stats:?}");
    println!("clean link, 1 MiB and back: {stats:?}");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_delay_is_the_round_trip() {
    let (a, b, _link) = pair(Profile {
        delay: Duration::from_millis(15),
        ..Profile::CLEAN
    })
    .await;
    echo(a.clone());
    let conn = b.connect(link_addr(&a), ALPN).await.unwrap();
    for _ in 0..10 {
        let started = Instant::now();
        assert_eq!(echo_round_trip(&conn, &[1u8]).await, [1u8]);
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(29), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
    }
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn a_clean_link_carries_four_mebibytes() {
    let (a, b, link) = pair(Profile::CLEAN).await;
    echo(a.clone());
    let conn = b.connect(link_addr(&a), ALPN).await.unwrap();
    let payload = vec![8u8; 4 << 20];
    let started = Instant::now();
    let echoed = tokio::time::timeout(Duration::from_secs(20), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| panic!("clean link: 4 MiB did not come back: {:?}", link.stats()));
    assert_eq!(echoed.len(), payload.len());
    println!("clean link, 4 MiB and back in {:?}", started.elapsed());
    conn.close(0u32.into(), b"done");
}

/// M4's network for a QUIC stream: the link loses 2 % of the packets and
/// the stream still completes.  The share itself is pinned by the link's
/// unit test; here there are too few packets for a tight band.  The payload
/// is small on purpose: CUBIC makes about 2 Mbit/s of this network.
#[tokio::test]
async fn two_percent_loss_leaves_the_stream_completing() {
    let (a, b, link) = pair(Profile::m4(7)).await;
    echo(a.clone());
    let conn = b.connect(link_addr(&a), ALPN).await.unwrap();
    let payload = vec![9u8; 256 << 10];
    let started = Instant::now();
    let echoed = tokio::time::timeout(Duration::from_secs(30), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "M4 link: 256 KiB did not come back in 30 s: link {:?}, quic {:#?}",
                link.stats(),
                conn.stats()
            )
        });
    assert_eq!(echoed, payload);
    let elapsed = started.elapsed();
    let stats = link.stats();
    let loss = stats.dropped_loss as f64 / stats.sent as f64;
    assert!(stats.dropped_loss >= 2, "{stats:?}");
    assert!(loss < 0.1, "{loss:.4} of {} packets", stats.sent);
    let quic = conn.stats();
    assert!(quic.lost_packets > 0, "QUIC saw no loss");
    println!(
        "256 KiB and back in {elapsed:?}; {} packets, {loss:.4} lost, QUIC lost {}",
        stats.sent, quic.lost_packets
    );
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_rate_cap_holds_the_link_to_its_rate() {
    let (a, b, link) = pair(Profile::capped(4, 3)).await;
    echo(a.clone());
    let conn = b.connect(link_addr(&a), ALPN).await.unwrap();
    let payload = vec![5u8; 400 * 1024];
    let started = Instant::now();
    assert_eq!(echo_round_trip(&conn, &payload).await, payload);
    let elapsed = started.elapsed();
    let stats = link.stats();
    let mbps = stats.delivered_bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1e6;
    println!(
        "400 KiB and back in {elapsed:?}; {} KiB delivered at {mbps:.2} Mbit/s; {stats:?}",
        stats.delivered_bytes / 1024
    );
    assert!(
        elapsed >= Duration::from_millis(1500),
        "{elapsed:?}: 800 KiB at 4 Mbit/s is 1.6 s"
    );
    assert!(mbps <= 4.6, "{mbps:.2} Mbit/s through a 4 Mbit/s link");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn a_blackout_drops_everything_in_its_window_and_the_session_survives() {
    let (a, b, link) = pair(Profile::m4(11)).await;
    echo(a.clone());
    let conn = b.connect(link_addr(&a), ALPN).await.unwrap();
    let payload = vec![3u8; 256 * 1024];
    // The transfer runs while the link goes away for 300 ms.
    let stream = {
        let (send, recv) = conn.open_bi().await.unwrap();
        (send, recv)
    };
    let (mut send, mut recv) = stream;
    let bytes = payload.clone();
    let writer = tokio::spawn(async move {
        send.write_all(&bytes).await.unwrap();
        send.finish().unwrap();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    link.blackout(Duration::from_millis(300));
    let echoed = tokio::time::timeout(Duration::from_secs(30), recv.read_to_end(1 << 20))
        .await
        .unwrap()
        .unwrap();
    writer.await.unwrap();
    assert_eq!(echoed, payload);
    let stats = link.stats();
    assert!(stats.dropped_blackout > 0, "{stats:?}");
    println!("after a 300 ms blackout: {stats:?}");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_handshake_and_the_ping_cross_the_link() {
    let (_controlled, controller, link) = connected_pair_on(Profile::m4(3)).await;
    for _ in 0..10 {
        controller
            .send_control(ControlMessage::Ping { t1: monotonic_ns() })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 每个 Ping 都要过链路到被控端，Pong 要回来：回来的 Pong 给主控端时钟。
    let clock = controller.clock();
    println!("clock after ten pings over M4: {:?}", clock.rtt_ns);
    assert!(clock.rtt_ns.is_some(), "no Pong came back: {clock:?}");
    assert!(link.stats().sent > 0, "{:?}", link.stats());
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test impair_link -j 6`
Expected: 编译失败，报 `yq_core::transport::impair` 和 `yq_core::testutil::{endpoint_on, connected_pair_on}` 不存在。

- [ ] **Step 3: 实现**

- 工作区根 `Cargo.toml` 的 `[workspace.dependencies]`，在 `iroh = "1.7"` 之后加四行（三个是自定义传输要用到的 iroh 自己的依赖，一个是选拥塞控制器用的；锁文件里都已有，不新增包）:

```toml
iroh-base = "1.7"
noq-udp = "1.7"
noq-proto = "1.7"
n0-watcher = "1"
```

- `crates/yq-core/Cargo.toml`（`testutil` 特性带出 iroh 的特性和三个可选依赖；`noq-proto` 和 `bytes` 是普通依赖）:

```toml
[package]
name = "yq-core"
version = "0.1.0"
edition.workspace = true
publish = false

[features]
# The impaired link is an iroh custom transport: three of iroh's own
# dependencies become ours, to name its types. All are in the lock file.
testutil = [
    "iroh/unstable-custom-transports",
    "dep:iroh-base",
    "dep:noq-udp",
    "dep:n0-watcher",
]

[dependencies]
iroh.workspace = true
iroh-base = { workspace = true, optional = true }
noq-udp = { workspace = true, optional = true }
n0-watcher = { workspace = true, optional = true }
# Only to choose the congestion controller (`CongestionControl`).
noq-proto.workspace = true
bytes.workspace = true
tokio.workspace = true
serde.workspace = true
serde_json.workspace = true
bincode.workspace = true
thiserror.workspace = true
tracing.workspace = true
base64.workspace = true
getrandom.workspace = true

[dev-dependencies]
tokio = { workspace = true, features = ["test-util"] }
tracing-subscriber.workspace = true
tempfile.workspace = true
# Lets integration tests under tests/ use yq_core::testutil without --features.
yq-core = { path = ".", features = ["testutil"] }
```

- `crates/yq-core/src/transport/impair.rs`（完整文件；模块里的 `tests` 是规则的五条单元测试）:

```rust
//! An in-process network link that impairs packets on purpose: seeded loss,
//! delay with jitter, a rate cap with a finite buffer, and blackout windows.
//!
//! Both endpoints run in this process on a custom transport; no packet
//! reaches a socket.  QUIC's loss recovery and congestion control see a real
//! datagram transport, so what a test observes is what the protocol does
//! under the profile, not a simulation of its behaviour.
//!
//! Only in builds with the `testutil` feature; the product never links a
//! custom transport.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, VecDeque},
    io,
    sync::{Arc, Mutex, MutexGuard},
    task::Poll,
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::{
    EndpointId,
    endpoint::{
        Builder,
        presets::Preset,
        transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit},
    },
};
use iroh_base::CustomAddr;
use n0_watcher::{Direct, Watchable};
use tokio::sync::mpsc;

/// The transport id of this link in iroh's custom addresses (`YQ`).
pub const IMPAIR_TRANSPORT_ID: u64 = 0x5951;

/// How long one target of the walking jitter lasts.
const JITTER_STEP: Duration = Duration::from_millis(20);

/// The jitter target of step `k`.
fn shift_at(k: i128, span: Duration, seed: u64) -> i128 {
    Rng::new(seed.rotate_left(32) ^ (k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .signed_nanos(span)
}

/// How many packets an endpoint's inbox holds; a burst that overflows it is
/// dropped, as a real receive queue would.
const INBOX_CAPACITY: usize = 4096;

/// How long the delivery thread sleeps between looks while a release is
/// further off: an earlier packet may join the queue meanwhile.
const SLICE: Duration = Duration::from_millis(1);

/// The last stretch before a release time is spun, not slept: a plain
/// sleep lands a few tenths of a millisecond late, with spikes.
const SPIN_AHEAD: Duration = Duration::from_micros(500);

/// What the link does to packets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Profile {
    /// The fraction of packets dropped at random, each on its own.
    pub loss: f64,
    /// The one-way delay every packet gets before jitter is applied.
    pub delay: Duration,
    /// Every packet's delay moves by a uniform amount in `-jitter..=jitter`
    /// (never below zero).
    pub jitter: Duration,
    /// The link's rate in bits per second; `None` is unlimited.
    pub rate_bps: Option<u64>,
    /// The link's buffer in bytes with a rate cap: a packet that arrives at a
    /// full buffer is dropped.  `usize::MAX` without one.
    pub buffer_bytes: usize,
    /// The seed of the loss and jitter decisions.
    pub seed: u64,
    /// Whether the jitter is a shift that moves with time, so that packets
    /// close together get nearly the same delay, as they do behind one
    /// queue.  `false`: every packet draws its own shift.
    pub correlated_jitter: bool,
}

impl Profile {
    /// A clean link: nothing is impaired.
    pub const CLEAN: Profile = Profile {
        loss: 0.0,
        delay: Duration::ZERO,
        jitter: Duration::ZERO,
        rate_bps: None,
        buffer_bytes: usize::MAX,
        seed: 0,
        correlated_jitter: false,
    };

    /// M4's network: 2 % loss, a 30 ms round trip, ± 30 ms of jitter.
    pub const fn m4(seed: u64) -> Profile {
        Profile {
            loss: 0.02,
            delay: Duration::from_millis(15),
            jitter: Duration::from_millis(30),
            rate_bps: None,
            buffer_bytes: usize::MAX,
            seed,
            correlated_jitter: false,
        }
    }

    /// M4's network with a jitter that moves with time instead of per packet.
    pub const fn m4_correlated(seed: u64) -> Profile {
        Profile {
            correlated_jitter: true,
            ..Self::m4(seed)
        }
    }

    /// A link capped at `mbps` megabits per second, nothing else impaired,
    /// with a buffer of 100 ms of the link.
    pub const fn capped(mbps: u64, seed: u64) -> Profile {
        let rate_bps = mbps * 1_000_000;
        Profile {
            loss: 0.0,
            delay: Duration::ZERO,
            jitter: Duration::ZERO,
            rate_bps: Some(rate_bps),
            // 100 ms of the link, in whole packets.
            buffer_bytes: (rate_bps / 10 / 8 / 1200 + 1) as usize * 1200,
            seed,
            correlated_jitter: false,
        }
    }
}

/// Why the link dropped a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The random loss of the profile.
    Loss,
    /// The link's buffer was full (only with a rate cap).
    BufferFull,
    /// A blackout window was on.
    Blackout,
}

/// What the link did, for a test or a report to assert on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStats {
    /// Packets handed to the link.
    pub sent: u64,
    /// Packets dropped by the random loss of the profile.
    pub dropped_loss: u64,
    /// Packets dropped at a full buffer.
    pub dropped_buffer: u64,
    /// Packets dropped in a blackout window.
    pub dropped_blackout: u64,
    /// Packets that found the receiving endpoint's inbox full or the
    /// endpoint gone.
    pub dropped_inbox: u64,
    /// Packets that reached an endpoint's inbox.
    pub delivered: u64,
    /// Bytes handed to the link, and bytes that reached an inbox.
    pub sent_bytes: u64,
    pub delivered_bytes: u64,
    /// The longest a packet waited for the rate cap.
    pub longest_wait: Duration,
    /// The most bytes waiting for the rate cap at once.
    pub peak_buffer_bytes: usize,
}

/// SplitMix64: tiny, public domain, and the same on every platform.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0x0BF5_8476_D1CE_4E5B);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0.0..1.0`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `-span..=span`, in whole nanoseconds.
    fn signed_nanos(&mut self, span: Duration) -> i128 {
        ((self.next_f64() * 2.0 - 1.0) * span.as_nanos() as f64).round() as i128
    }
}

/// What the link decided about one packet.
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// Drop it, for this reason.
    Drop(DropReason),
    /// Deliver it at this time.
    At(Instant),
}

/// A packet the link holds until its release time.
#[derive(Debug)]
pub struct Pending {
    release_at: Instant,
    seq: u64,
    data: Bytes,
    from: EndpointId,
    to: EndpointId,
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.release_at == other.release_at && self.seq == other.seq
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Pending {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // The earliest release comes out first; the sequence keeps two
        // packets with the same time in the order they arrived.
        self.release_at
            .cmp(&other.release_at)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

/// The link's decisions, apart from any runtime: every rule is a function of
/// this and the clock, so the rules have plain unit tests.
#[derive(Debug)]
pub struct Link {
    profile: Profile,
    rng: Rng,
    /// In order of transmission: when each packet waiting for the rate cap
    /// is on the wire, and how big it is.
    waiting: VecDeque<(Instant, usize)>,
    queue: BinaryHeap<Reverse<Pending>>,
    blackout_until: Option<Instant>,
    seq: u64,
    pub stats: LinkStats,
}

impl Link {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            rng: Rng::new(profile.seed),
            waiting: VecDeque::new(),
            queue: BinaryHeap::new(),
            blackout_until: None,
            seq: 0,
            stats: LinkStats::default(),
        }
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Black out the link from `now` until `now + for_time`: nothing is
    /// delivered in the window, not even what was already queued.
    pub fn blackout(&mut self, now: Instant, for_time: Duration) {
        self.blackout_until = Some(now + for_time);
    }

    /// Whether a blackout is on at `now`.
    pub fn is_blacked_out(&self, now: Instant) -> bool {
        self.blackout_until.is_some_and(|until| now < until)
    }

    /// The next time the link has something to deliver, if anything.
    pub fn next_release(&self) -> Option<Instant> {
        self.queue.peek().map(|Reverse(pending)| pending.release_at)
    }

    /// The shift at `now` when the jitter moves with time: a new target
    /// every `JITTER_STEP`, reached by a straight line, so the delay moves
    /// by at most `2 * span` per step.
    fn walking_shift(&self, now: Instant, span: Duration) -> i128 {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let step = JITTER_STEP.as_nanos() as i128;
        let at = now
            .duration_since(*BASE.get_or_init(Instant::now))
            .as_nanos() as i128;
        let (k, part) = (at / step, (at % step) as f64 / step as f64);
        let (from, to) = (
            shift_at(k, span, self.profile.seed),
            shift_at(k + 1, span, self.profile.seed),
        );
        from + ((to - from) as f64 * part).round() as i128
    }

    /// Take the next packet to deliver at or before `now`.  A packet whose
    /// release falls in a blackout is dropped there.
    pub fn release_due(&mut self, now: Instant) -> Option<Pending> {
        loop {
            let due = match self.queue.peek() {
                Some(Reverse(pending)) => pending.release_at <= now,
                None => false,
            };
            if !due {
                return None;
            }
            let Reverse(pending) = self.queue.pop().expect("peeked");
            if self.is_blacked_out(now) {
                self.stats.dropped_blackout += 1;
                continue;
            }
            return Some(pending);
        }
    }

    /// Decide what happens to a packet of `len` bytes that arrives at `now`.
    pub fn admit(&mut self, now: Instant, len: usize) -> Admission {
        self.stats.sent += 1;
        self.stats.sent_bytes += len as u64;
        if self.is_blacked_out(now) {
            self.stats.dropped_blackout += 1;
            return Admission::Drop(DropReason::Blackout);
        }
        if self.profile.loss > 0.0 && self.rng.next_f64() < self.profile.loss {
            self.stats.dropped_loss += 1;
            return Admission::Drop(DropReason::Loss);
        }
        // The rate cap: the packet goes on the wire once the wire is free,
        // and arrives when its last bit has left it.
        let (mut on_wire, mut arrival) = (now, now);
        if let Some(rate) = self.profile.rate_bps {
            self.expire_finished(now);
            let queued: usize = self.waiting.iter().map(|(_, bytes)| bytes).sum();
            if queued + len > self.profile.buffer_bytes {
                self.stats.dropped_buffer += 1;
                return Admission::Drop(DropReason::BufferFull);
            }
            if let Some(&(finish, _)) = self.waiting.back() {
                on_wire = on_wire.max(finish);
            }
            let finish = on_wire + Duration::from_secs_f64(len as f64 * 8.0 / rate as f64);
            arrival = finish;
            self.waiting.push_back((finish, len));
            let wait = on_wire.duration_since(now);
            self.stats.longest_wait = self.stats.longest_wait.max(wait);
            self.stats.peak_buffer_bytes = self.stats.peak_buffer_bytes.max(queued + len);
        }
        Admission::At(arrival + self.jittered_delay(now))
    }

    /// Put an admitted packet in the queue.
    pub fn hold(&mut self, pending: Pending) {
        self.seq += 1;
        let mut pending = pending;
        pending.seq = self.seq;
        self.queue.push(Reverse(pending));
    }

    fn expire_finished(&mut self, now: Instant) {
        while self
            .waiting
            .front()
            .is_some_and(|&(finish, _)| finish <= now)
        {
            self.waiting.pop_front();
        }
    }

    /// The profile's delay moved by its jitter, never below zero.
    fn jittered_delay(&mut self, now: Instant) -> Duration {
        let span = self.profile.jitter;
        let shift = if self.profile.correlated_jitter {
            self.walking_shift(now, span)
        } else {
            self.rng.signed_nanos(span)
        };
        if shift >= 0 {
            self.profile.delay + Duration::from_nanos(shift.min(u64::MAX as i128) as u64)
        } else {
            self.profile
                .delay
                .saturating_sub(Duration::from_nanos((-shift).min(u64::MAX as i128) as u64))
        }
    }
}

/// A packet on its way to an endpoint's inbox.
struct Packet {
    data: Bytes,
    from: EndpointId,
}

#[derive(Debug)]
struct NetworkInner {
    senders: BTreeMap<EndpointId, mpsc::Sender<Packet>>,
    /// Each endpoint's inbox until its transport binds.
    receivers: BTreeMap<EndpointId, mpsc::Receiver<Packet>>,
    link: Link,
}

/// The impaired link between the endpoints of this process that join it.
#[derive(Debug)]
pub struct ImpairNetwork {
    inner: Mutex<NetworkInner>,
}

impl ImpairNetwork {
    pub fn new(profile: Profile) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(NetworkInner {
                senders: BTreeMap::new(),
                receivers: BTreeMap::new(),
                link: Link::new(profile),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, NetworkInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers `id` on the link and returns the transport to give that
    /// endpoint's builder.  Fails if the id is already on the link.
    pub fn create_transport(self: &Arc<Self>, id: EndpointId) -> io::Result<Arc<ImpairTransport>> {
        let mut inner = self.lock();
        if inner.senders.contains_key(&id) {
            return Err(io::Error::other("endpoint id already on the link"));
        }
        let (sender, receiver) = mpsc::channel(INBOX_CAPACITY);
        inner.senders.insert(id, sender);
        inner.receivers.insert(id, receiver);
        drop(inner);
        Ok(Arc::new(ImpairTransport {
            id,
            network: Arc::clone(self),
            local: Watchable::new(vec![addr_of(id)]),
        }))
    }

    /// Starts the thread that moves held packets to their inboxes when
    /// their time comes.  Call once, before the endpoints bind.  A plain
    /// thread and plain sleeps on purpose: tokio's timers fire one system
    /// tick late on Windows, which made every delay longer and a rate cap
    /// release in bursts.
    pub fn start(self: &Arc<Self>) {
        let network = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("yq-impair-link".into())
            .spawn(move || {
                while let Some(network) = network.upgrade() {
                    // The guard ends with the statement.
                    let next = network.lock().link.next_release();
                    if let Some(at) = next {
                        wait_until(at);
                    } else {
                        std::thread::sleep(SLICE);
                    }
                    network.deliver_due();
                }
            })
            .expect("the link's thread starts");
    }

    fn deliver_due(&self) {
        loop {
            let mut inner = self.lock();
            let Some(pending) = inner.link.release_due(Instant::now()) else {
                return;
            };
            deliver(&mut inner, pending);
        }
    }

    /// Hands one packet to the link.  A packet that is due at once on an
    /// empty queue goes straight to its inbox, so a clean link has no thread
    /// in its path; anything else is queued for the delivery thread.
    fn send(&self, from: EndpointId, to: EndpointId, slice: &[u8]) {
        let now = Instant::now();
        let mut inner = self.lock();
        let Admission::At(release_at) = inner.link.admit(now, slice.len()) else {
            return;
        };
        let pending = Pending {
            release_at,
            seq: 0,
            data: Bytes::copy_from_slice(slice),
            from,
            to,
        };
        if release_at <= now && inner.link.next_release().is_none() {
            deliver(&mut inner, pending);
        } else {
            inner.link.hold(pending);
        }
    }

    /// Black out the link now, for `for_time`.
    pub fn blackout(&self, for_time: Duration) {
        self.lock().link.blackout(Instant::now(), for_time);
    }

    pub fn stats(&self) -> LinkStats {
        self.lock().link.stats
    }
}

/// Puts one released packet in its endpoint's inbox, or counts why not.
fn deliver(inner: &mut NetworkInner, pending: Pending) {
    let delivered = match inner.senders.get(&pending.to) {
        Some(inbox) => inbox
            .try_send(Packet {
                data: pending.data.clone(),
                from: pending.from,
            })
            .is_ok(),
        None => false,
    };
    if delivered {
        inner.link.stats.delivered += 1;
        inner.link.stats.delivered_bytes += pending.data.len() as u64;
    } else {
        inner.link.stats.dropped_inbox += 1;
    }
}

/// Sleeps until `at` is at hand, then spins: in slices, because a packet may
/// join the queue with an earlier release time.
fn wait_until(at: Instant) {
    loop {
        let left = at.saturating_duration_since(Instant::now());
        if left <= SPIN_AHEAD {
            while Instant::now() < at {
                std::hint::spin_loop();
            }
            return;
        }
        std::thread::sleep(left.min(SLICE));
    }
}

/// The address a ticket carries for an endpoint that sits on a link: its
/// id and the link's address.  `Endpoint::addr` lists no custom addresses.
pub fn link_address(endpoint: &iroh::Endpoint) -> iroh::EndpointAddr {
    let id = endpoint.addr().id;
    iroh::EndpointAddr {
        id,
        addrs: [iroh::TransportAddr::Custom(addr_of(id))]
            .into_iter()
            .collect(),
    }
}

/// The transport one endpoint registers: it names the endpoint on the link.
#[derive(Debug)]
pub struct ImpairTransport {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
    local: Watchable<Vec<CustomAddr>>,
}

/// The endpoint's address on the link: its id under this transport's id.
pub fn addr_of(id: EndpointId) -> CustomAddr {
    CustomAddr::from_parts(IMPAIR_TRANSPORT_ID, id.as_bytes())
}

fn id_of(addr: &CustomAddr) -> Option<EndpointId> {
    if addr.id() != IMPAIR_TRANSPORT_ID {
        return None;
    }
    let bytes: [u8; 32] = addr.data().try_into().ok()?;
    EndpointId::from_bytes(&bytes).ok()
}

/// What the endpoint's builder gets: the transport, and nothing to look
/// addresses up with (a ticket carries the custom address itself).
/// A new type, because a foreign trait cannot be implemented for
/// `Arc` of a local type.
#[derive(Debug)]
pub struct ImpairPreset(pub Arc<ImpairTransport>);

impl Preset for ImpairPreset {
    fn apply(self, builder: Builder) -> Builder {
        builder.add_custom_transport(self.0.clone())
    }
}

#[derive(Debug)]
struct ImpairEndpoint {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
    receiver: mpsc::Receiver<Packet>,
    local: Watchable<Vec<CustomAddr>>,
}

#[derive(Debug)]
struct ImpairSender {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
}

impl CustomTransport for ImpairTransport {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        let receiver = self
            .network
            .lock()
            .receivers
            .remove(&self.id)
            .ok_or_else(|| io::Error::other("endpoint not on the link, or bound twice"))?;
        Ok(Box::new(ImpairEndpoint {
            id: self.id,
            network: Arc::clone(&self.network),
            receiver,
            local: self.local.clone(),
        }))
    }
}

impl CustomEndpoint for ImpairEndpoint {
    fn watch_local_addrs(&self) -> Direct<Vec<CustomAddr>> {
        self.local.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(ImpairSender {
            id: self.id,
            network: Arc::clone(&self.network),
        })
    }

    fn poll_recv(
        &mut self,
        cx: &mut std::task::Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        recv_infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        assert_eq!(bufs.len(), metas.len(), "non matching bufs & metas");
        assert_eq!(
            bufs.len(),
            recv_infos.len(),
            "non matching bufs & recv_infos"
        );
        let n = bufs.len();
        if n == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut packets = Vec::with_capacity(n);
        match self.receiver.poll_recv_many(cx, &mut packets, n) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(0) => return Poll::Ready(Err(io::Error::other("link closed"))),
            Poll::Ready(count) => count,
        };
        let mut filled = 0;
        for (i, packet) in packets.into_iter().enumerate() {
            let Some(buf) = bufs.get_mut(i) else { break };
            if buf.len() < packet.data.len() {
                break;
            }
            buf[..packet.data.len()].copy_from_slice(&packet.data);
            recv_infos[i] = RecvInfo::new(addr_of(packet.from), Some(addr_of(self.id)));
            metas[i].len = packet.data.len();
            metas[i].stride = packet.data.len();
            filled += 1;
        }
        if filled > 0 {
            Poll::Ready(Ok(filled))
        } else {
            Poll::Pending
        }
    }
}

impl CustomSender for ImpairSender {
    fn is_valid_send_addr(&self, addr: &CustomAddr) -> bool {
        addr.id() == IMPAIR_TRANSPORT_ID
    }

    fn poll_send(
        &self,
        _cx: &mut std::task::Context<'_>,
        dst: &CustomAddr,
        _src: Option<&CustomAddr>,
        transmit: &Transmit<'_>,
    ) -> Poll<io::Result<()>> {
        let Some(to) = id_of(dst) else {
            return Poll::Ready(Err(io::Error::other("not an address on this link")));
        };
        // One transmit is one packet: the endpoint does not batch (the
        // default `max_transmit_segments` is 1), but GSO slices are honoured.
        let segment = transmit.segment_size.unwrap_or(transmit.contents.len());
        for slice in transmit.contents.chunks(segment.max(1)) {
            self.network.send(self.id, to, slice);
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: u8) -> EndpointId {
        // An endpoint id is a public key: any 32 bytes are not one.
        iroh::SecretKey::from([byte; 32]).public()
    }

    #[test]
    fn the_same_seed_makes_the_same_decisions() {
        let now = Instant::now();
        let run = |seed: u64| {
            let mut link = Link::new(Profile::m4(seed));
            (0..2000)
                .map(|i| link.admit(now, 1200 + (i % 3) * 37))
                .collect::<Vec<_>>()
        };
        assert_eq!(run(42), run(42));
        assert_ne!(run(42), run(43));
    }

    #[test]
    fn two_percent_loss_is_two_percent_over_many_packets() {
        let mut link = Link::new(Profile::m4(1));
        let now = Instant::now();
        for _ in 0..100_000 {
            link.admit(now, 1200);
        }
        let loss = link.stats.dropped_loss as f64 / link.stats.sent as f64;
        assert!((0.018..=0.022).contains(&loss), "{loss:.4}");
    }

    #[test]
    fn jitter_stays_in_its_span_and_never_below_zero() {
        let mut link = Link::new(Profile::m4(5));
        let now = Instant::now();
        let (mut seen_low, mut seen_high) = (false, false);
        for _ in 0..4000 {
            match link.admit(now, 1200) {
                Admission::At(at) => {
                    // 15 ms minus up to 30 (so zero) up to 15 plus 30.
                    let delay = at - now;
                    assert!(delay <= Duration::from_millis(45), "{delay:?}");
                    seen_low |= delay < Duration::from_millis(5);
                    seen_high |= delay > Duration::from_millis(40);
                }
                Admission::Drop(DropReason::Loss) => {}
                other => panic!("{other:?}"),
            }
        }
        assert!(seen_low && seen_high, "the jitter never reached both ends");
    }

    #[test]
    fn a_rate_cap_queues_packets_and_a_full_buffer_drops() {
        // 1 Mbit/s: a 1200-byte packet is 9.6 ms on the wire; the buffer is
        // 100 ms of the link, which is eleven such packets.
        let mut link = Link::new(Profile::capped(1, 0));
        let now = Instant::now();
        assert_eq!(
            link.admit(now, 1200),
            Admission::At(now + Duration::from_micros(9600))
        );
        assert_eq!(
            link.admit(now, 1200),
            Admission::At(now + Duration::from_micros(19200))
        );
        for _ in 0..9 {
            assert!(matches!(link.admit(now, 1200), Admission::At(_)));
        }
        assert_eq!(
            link.admit(now, 1200),
            Admission::Drop(DropReason::BufferFull)
        );
        assert_eq!(link.stats.dropped_buffer, 1);
        assert_eq!(link.stats.peak_buffer_bytes, 13200);
        assert_eq!(link.stats.longest_wait, Duration::from_millis(96));
        // Once the wire is free again there is room.
        assert!(matches!(
            link.admit(now + Duration::from_millis(200), 1200),
            Admission::At(_)
        ));
    }

    #[test]
    fn a_blackout_drops_arrivals_and_releases_falling_inside_it() {
        let mut link = Link::new(Profile {
            delay: Duration::from_millis(50),
            ..Profile::CLEAN
        });
        let now = Instant::now();
        let Admission::At(release) = link.admit(now, 1200) else {
            panic!("a clean link drops nothing");
        };
        link.hold(Pending {
            release_at: release,
            seq: 0,
            data: Bytes::from_static(&[1]),
            from: id(1),
            to: id(2),
        });
        link.blackout(now + Duration::from_millis(10), Duration::from_millis(100));
        // Arriving in the window: dropped on the spot.
        assert_eq!(
            link.admit(now + Duration::from_millis(20), 1200),
            Admission::Drop(DropReason::Blackout)
        );
        // Queued before the window but due inside it: dropped when due.
        assert!(link.release_due(now + Duration::from_millis(60)).is_none());
        assert_eq!(link.stats.dropped_blackout, 2);
        assert!(!link.is_blacked_out(now + Duration::from_millis(111)));
    }
}
```

- `crates/yq-core/src/transport/endpoint.rs`：`use` 那行改成 `use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};`，在它后面加 `use noq_proto::congestion::{Bbr3Config, ControllerFactory, CubicConfig};`（两组 `use` 之间空一行）；`RelayOpt` 之后、`EndpointConfig` 之前加：

```rust
/// Which congestion controller the endpoint's connections use.
///
/// CUBIC is iroh's default. It takes every lost packet for congestion, so
/// on a path with random loss it collapses: with 2 % loss and a 30 ms
/// round trip a bulk stream gets about 5 Mbit/s (plan C's measurements).
/// BBR3 estimates the path's bandwidth instead and gets about 42 Mbit/s
/// there; on a rate-capped path both fill the link and BBR3 queues less.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CongestionControl {
    #[default]
    Cubic,
    Bbr3,
}

impl CongestionControl {
    fn factory(self) -> Arc<dyn ControllerFactory + Send + Sync + 'static> {
        match self {
            Self::Cubic => Arc::new(CubicConfig::default()),
            Self::Bbr3 => Arc::new(Bbr3Config::default()),
        }
    }
}
```

  `EndpointConfig` 的最后（计划 B 加的 `secret_key` 之后）加字段：

```rust
    /// The congestion controller of this endpoint's connections. The
    /// default is iroh's own choice.
    pub cc: CongestionControl,
```

  `build_endpoint` 里原来的 `let transport = QuicTransportConfig::builder()…build();`（六行）换成一行 `let transport = transport_config(cfg)?;`，文件末尾加：

```rust
/// The transport settings of every endpoint the product builds: iroh's
/// defaults, the two values of design 7.2, and the configured congestion
/// controller. `yq_core::testutil` builds the endpoints of an impaired
/// link with the same function.
pub(crate) fn transport_config(
    cfg: &EndpointConfig,
) -> Result<QuicTransportConfig, TransportError> {
    let idle = IdleTimeout::try_from(Duration::from_secs(30))
        .map_err(|e| TransportError::Iroh(e.to_string()))?;
    Ok(QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_idle_timeout(Some(idle))
        .congestion_controller_factory(cfg.cc.factory())
        .build())
}
```

- `crates/yq-core/src/transport/mod.rs`：`pub mod controlled;` 之后加 `#[cfg(feature = "testutil")]` 和 `pub mod impair;`（各一行）；重导出改成：

```rust
//! Endpoint construction shared by the controlled and controller sides.

pub mod controlled;
pub mod controller;
pub mod endpoint;
#[cfg(feature = "testutil")]
pub mod impair;

pub use endpoint::{
    CongestionControl, EndpointConfig, NodeEndpoint, ONLINE_TIMEOUT, RelayOpt, TransportError,
    build_endpoint,
};
```

- `crates/yq-core/src/testutil.rs`：`use crate::transport::{EndpointConfig, build_endpoint};` 所在的 `use` 区换成下面这一组（四条带 `cfg`、一条不带，按块原样；带 `cfg` 的只在 `testutil` 特性下编译，因为这个模块也在 `cfg(test)` 下编译，而那时没有这个特性）；文件里 `connected_pair_with_permission`（计划 B 的）之后、`settle_clock` 之前加两个函数：

```rust
#[cfg(feature = "testutil")]
use crate::protocol::ALPN;
#[cfg(feature = "testutil")]
use crate::transport::endpoint::transport_config;
#[cfg(feature = "testutil")]
use crate::transport::impair::{ImpairNetwork, ImpairPreset, Profile, link_address};
use crate::transport::{EndpointConfig, NodeEndpoint, build_endpoint};
#[cfg(feature = "testutil")]
use iroh::{Endpoint, SecretKey, endpoint::presets};
```

```rust
/// 一个只挂在损伤链路上的端点：不绑地址、不走中继、不查地址，包不进
/// socket。`NodeEndpoint.addr` 是拼出来的"端点 id + 链路地址"，票据靠它——
/// 只挂自定义传输的端点自己不报地址。
#[cfg(feature = "testutil")]
pub async fn endpoint_on(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
) -> NodeEndpoint {
    let transport = network
        .create_transport(key.public())
        .expect("testutil: the endpoint id is already on the link");
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(key)
        .transport_config(
            transport_config(&EndpointConfig::default())
                .expect("testutil: 30 s is a valid idle timeout"),
        )
        .preset(ImpairPreset(transport))
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup();
    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .expect("testutil: binding an endpoint on the link");
    let addr = link_address(&endpoint);
    NodeEndpoint { endpoint, addr }
}

/// 一条跑在进程内损伤链路上的完整会话，规则见
/// `transport::impair::Profile`。返回（被控端, 主控端, 链路）；链路留着是为了
/// 读它的统计、让它断流。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on(
    profile: Profile,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let controlled = endpoint_on(&network, SecretKey::from([1u8; 32]), true).await;
    let controller = endpoint_on(&network, SecretKey::from([2u8; 32]), false).await;
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller(&controlled, PAIR_TOKEN, pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the controller on the link was refused"),
            Err(err) => panic!("testutil: the accept on the link failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller(&controller, &ticket, pair_caps(), permission::VIEW, None)
        .await
        .expect("testutil: the connect on the link failed");
    let remote = accept
        .await
        .expect("testutil: the accept task on the link panicked");
    (remote, Arc::new(session), network)
}
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test impair_link -j 6 -- --nocapture && timeout 900 cargo test -p yq-core --lib impair -j 6 && timeout 1200 cargo test -p yq-core -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: `impair_link` 七项通过（干净链路 1MiB 往返、往返 ≥ 29ms、干净链路 4MiB 约 0.5 秒、M4 下 256KiB 约 3 秒且 QUIC 计到丢包、`capped(4)` 约 1.8 秒且不超过 4.6Mbit/s、300ms 断流后会话存活、握手与 Ping 过链路后主控端有时钟）；`impair` 的五条单元测试通过；`yq-core` 原有套件不受影响（`EndpointConfig { ..Default::default() }` 的构造处不用改）；clippy 无警告。

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/yq-core
git commit -m "feat(core): an in-process impaired link on an iroh custom transport, and the congestion controller as a choice"
```

---

### Task 3: 帧率上限：采集线程里的节拍器

设计 7.4 的三档帧率上限（120/60/30）按结果文档第六节第 13 条与裁定 R36 的做法落进采集线程：采集照常轮询（DXGI 的 `next_frame` 本来就是零超时轮询加短睡等，扣帧不丢帧），最新的一帧扣在手里，节拍器的格子到了才交出去；格子错过超过一个间隔算停顿，补交一帧后把格子重定到"现在 + 间隔"，不连发。上限经一个原子量交给采集线程，运行中可以改——自适应控制器（Task 7）与基准的 `--fps-cap`（Task 8）从这里接。上限为零（默认）就是不设限，行为与今天逐字节相同。节拍器已在草稿工程里编译、量过：144 fps 的源限到 30/60/120 时 10 秒各放 300/600/1200 帧（±1），见 `planc-probe-facts.md` 第二节。

**Files:**
- Modify: `crates/yq-core/src/media/send.rs`、`crates/yq-core/src/media/mod.rs`、`crates/yq-core/tests/sender_pipeline.rs`、`crates/yq-app-desktop/src/controlled.rs`、`crates/yq-bench/src/controlled.rs`
- Create: `crates/yq-core/src/media/pacer.rs`

**Interfaces:**
- Consumes: `yq_core::clock::monotonic_ns`（`u64` 纳秒时间线，`now_ns` 每次调用注入，下面的行为全部可确定性测试）；`std::time::Duration`。
- Produces（`yq_core::media::pacer`，`media/mod.rs` 加 `pub mod pacer;`）:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum PacerDecision { Release, Wait(Duration) }`
  - `#[derive(Debug)] pub struct FramePacer`：
    - `pub fn new(interval: Duration) -> Self`：`Duration::ZERO` 是不设限
    - `pub fn set_interval(&mut self, interval: Duration)`：改上限在下一次判定生效，已排好的格子保留——改上限不引发连发
    - `pub fn due(&mut self, now_ns: u64) -> bool`：扣着的帧现在能不能交。格子逻辑全在这里：不设限 true；首帧放行并把格子定在 `now + interval`；没到下一格 false；格子被错过超过一个间隔（距上次放行已过两个以上间隔）→ 重定到 `now + interval`，只补这一帧；否则格子前进一个间隔。格子只在回答 `true` 的那次调用里移动——手里没帧就不要问它
    - `pub fn wait_from(&self, now_ns: u64) -> Option<Duration>`：距下一格还有多久；不设限或首帧之前是 `None`
    - `pub fn on_frame(&mut self, now_ns: u64) -> PacerDecision`：建在 `due`/`wait_from` 之上（`due` 则 `Release`，否则 `Wait(wait_from)`）；草稿里的十条单元测试一字不改地搬进模块的 `#[cfg(test)] mod tests`，另加一条钉住 `due`/`wait_from` 与 `on_frame` 答案一致的测试
- Produces（`yq_core::media::send`）:
  - `SenderConfig` 加 `pub max_fps: u32`：0 = 不设限，默认 0，今天的行为逐字节不变
  - `Pipeline` 加 `fps_cap_ns: AtomicU64`（0 = 不设限，存节拍器的间隔纳秒）；`run_sender` 用 `cfg.max_fps` 初始化
  - `SenderHandle` 加 `pub fn set_fps_cap(&self, fps: u32)`：0 = 不设限；存 `1_000_000_000 / fps`；采集线程下一轮取用
  - `capture_loop`（整函数替换）扣最新帧：每轮先从原子量读上限设进节拍器，再以"距下一格的时间（钳到 `POLL`；手里没帧或不设限时就是 `POLL`）"为超时轮询 `capture.next_frame`，轮询回来的帧顶掉扣着的帧，恰在 `pacer.due(now)` 为真时把扣着的帧交给 `captured.put(..)`。不设限时每个轮询到的帧当场交出，与今天相同。

- [ ] **Step 1: 写失败的测试**

带宽为什么这么宽，先记实测与本机精度：`FakeCapture::next_frame` 的等待是 Windows 条件变量的 `wait_timeout`，粒度约 1 ms；推送节奏由 tokio 的 `sleep` 给出，本机实际 8-25 ms 才返回（探针实测：平均偏差 8-9 ms、最大 17 ms，`planc-probe-facts.md` 第一节的定时器表）；调试构建里管线各线程的调度延迟再加几十 ms。上限 30 的 2 秒窗口三次实测 61/61/61 帧；上限 60 与 30 各一秒的对比实测 60-61 → 31-32 帧（改上限后 16.7 ms 的旧格子先走一步，31 而不是恰好 30）；扣帧实验里推 58 帧只到 26 帧。

`crates/yq-core/tests/sender_pipeline.rs` 末尾追加：

```rust
/// 读取 `window` 时间内到达的帧的 marker：deadline 到点或连接结束就收手，
/// 到点绝不 panic。假编码器把采集侧的 marker 写进负载，所以这里跟着的是
/// "采集到的帧"（上限扣帧、最新帧胜出都在 marker 序列里可见），而不是
/// 假设每一帧采集都会被编码一次。
async fn read_markers(
    session: &yq_core::transport::controller::ControllerSession,
    window: Duration,
) -> Vec<u64> {
    let deadline = tokio::time::Instant::now() + window;
    let mut markers = Vec::new();
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, session.next_frame_stream()).await {
            Ok(Ok(Some(stream))) => {
                let (_header, data) = read_frame(stream).await;
                markers.push(marker_of(&data));
            }
            // 连接结束或 deadline 到点：读到多少算多少
            _ => break,
        }
    }
    markers
}

/// 上限 30 扣住约 120 fps 的源：2 秒里发出 55..=70 帧。带的宽裕量是实测
/// 出来的：tokio 的 sleep(8ms) 在本机实际 8-25ms 才返回（源节奏本身有
/// 抖动），FakeCapture 的 condvar 等待有约 1ms 的粒度，调试构建里管线的
/// 调度延迟（几十 ms）再把首尾的格子抹开一点。
#[tokio::test]
async fn a_cap_of_30_holds_back_a_120_fps_source_to_about_30() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 30,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    // 以 ~8ms 的节奏推 2 秒：窗口用 deadline 控制，不数帧数——tokio 的
    // 定时器有迟到，数固定帧数会把 2 秒拉长，上限的读数就跟着变。
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    let markers = read_markers(&session, Duration::from_secs(1)).await;
    sender.stop();
    sender.join().await.unwrap();
    println!("2s at a 30 fps cap: {} frames sent", markers.len());
    assert!(
        (55..=70).contains(&markers.len()),
        "2s at a 30 fps cap sent {} frames: {markers:?}",
        markers.len()
    );
    for pair in markers.windows(2) {
        assert!(pair[1] > pair[0], "markers must increase: {markers:?}");
    }
}

/// 扣帧时交出去的是最新的那一帧（marker 序列严格递增、发出去的少于推的），
/// 而且源停下来之后，扣在手里的最后一帧也会交出去——绝不扣住不放。
#[tokio::test]
async fn the_newest_frame_is_the_one_delivered() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 30,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut pushed = 0u64;
    // 一段上限之下的慢流（正常交帧），随后一小串不睡等的快帧把扣着的帧
    // 一路顶到最新
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_millis(800) {
        control.push_frame();
        pushed += 1;
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    for _ in 0..5 {
        control.push_frame();
        pushed += 1;
    }
    // 源停了：扣着的帧到点（至多一个间隔 + POLL）后必须交出去
    let markers = read_markers(&session, Duration::from_secs(2)).await;
    sender.stop();
    sender.join().await.unwrap();
    assert!(
        markers.len() < pushed as usize,
        "a 30 fps cap must hold frames back: {} of {pushed} pushed arrived",
        markers.len()
    );
    println!(
        "newest-wins: {} of {pushed} pushed frames arrived",
        markers.len()
    );
    for pair in markers.windows(2) {
        assert!(
            pair[1] > pair[0],
            "markers must increase (newest wins): {markers:?}"
        );
    }
    assert_eq!(
        markers.last().copied(),
        Some(pushed),
        "the last captured frame must be the one delivered after the source stops"
    );
}

/// 跑动中改上限：60 → 30 之后，发出速率在一秒内减半。两段用 marker 的值
/// 分段（第一段推的 marker 都小于第二段的），避开 tokio 定时器的迟到给
/// "到达时刻"带来的模糊。
#[tokio::test]
async fn the_cap_can_change_while_running() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 60,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut pushed = 0u64;
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        control.push_frame();
        pushed += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let first_phase = pushed;
    sender.set_fps_cap(30);
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // 收割窗 1.5 秒：把两段各自欠着的交帧都收进来（段界按 marker 值切，
    // 迟到的交帧仍算回它被采集的那一段）
    let markers = read_markers(&session, Duration::from_millis(1500)).await;
    sender.stop();
    sender.join().await.unwrap();
    assert!(
        first_phase >= 55,
        "the source must roughly outrun the 60 fps cap: only {first_phase} frames pushed in 1s"
    );
    for pair in markers.windows(2) {
        assert!(pair[1] > pair[0], "markers must increase: {markers:?}");
    }
    let split = markers.partition_point(|m| *m <= first_phase);
    let first = split;
    let second = markers.len() - split;
    println!(
        "cap 60 then 30: first second {first} frames, second {second} frames (source pushed {first_phase} in the first second)"
    );
    assert!(
        (50..=70).contains(&first),
        "the first second at a 60 fps cap sent {first} frames: {markers:?}"
    );
    assert!(
        (22..=40).contains(&second),
        "the second after set_fps_cap(30) sent {second} frames: {markers:?}"
    );
    assert!(
        second < first,
        "halving the cap must halve the rate: first {first}, second {second}"
    );
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --test sender_pipeline`
Expected: 编译失败，报 `SenderConfig` 没有字段 `max_fps`、`SenderHandle` 没有方法 `set_fps_cap`。

- [ ] **Step 3: 实现**

- `crates/yq-core/src/media/pacer.rs`（整个文件；草稿 `scratch-pure/yq-pure/src/pacer.rs` 的内容，加 `due`、`wait_from`，`on_frame` 改建在这两个方法之上）:

```rust
//! Frame pacing for the capture thread: hold the newest frame until the
//! interval has elapsed, then hand it over. The pacer never queues — the
//! caller owns the frame and the one-slot handoff; the pacer only decides
//! when the handover happens. All instants are `u64` nanoseconds on the
//! `yq_core::clock::monotonic_ns` timeline; `now_ns` is injected per call,
//! which makes every behavior below deterministically testable.
//!
//! Rules (the caps are the design's 120/60/30 fps levels):
//! - Zero interval means no cap: every frame releases at once.
//! - The first frame releases at once and anchors the release grid at
//!   `now + interval`.
//! - A frame whose slot is missed by at most one interval releases late
//!   and the grid stays put (`next += interval`), so steady cadence never
//!   drifts.
//! - A slot missed by more than one interval means more than two intervals
//!   have passed since the previous release: a stall. It resynchronises —
//!   exactly one catch-up release now, the grid re-anchored at
//!   `now + interval` — so a stall never turns into a burst of handovers.

use std::time::Duration;

/// What the capture thread should do with the freshly captured frame it
/// holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacerDecision {
    /// Hand the frame to the captured slot now.
    Release,
    /// Hold the frame (newest wins) and hand it over after this long.
    Wait(Duration),
}

/// Paces frame handovers to at most one per `interval`.
#[derive(Debug)]
pub struct FramePacer {
    interval_ns: u64,
    /// Next scheduled release instant; `None` before the first frame.
    next_release_ns: Option<u64>,
}

impl FramePacer {
    /// A pacer releasing at most one frame per `interval`; `Duration::ZERO`
    /// removes the cap entirely.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval_ns: interval.as_nanos() as u64,
            next_release_ns: None,
        }
    }

    /// Changes the cap mid-stream (the adaptation controller steps between
    /// 120, 60 and 30 fps). Takes effect at the next decision; the slot
    /// already scheduled is kept, so a cap change never causes a burst.
    pub fn set_interval(&mut self, interval: Duration) {
        self.interval_ns = interval.as_nanos() as u64;
    }

    /// May a held frame be handed over now? Carries the release grid:
    /// without a cap yes; the first frame anchors the grid at
    /// `now + interval`; before the next slot no; a slot missed by more
    /// than one interval re-anchors at `now + interval` (one catch-up
    /// release, never a burst); otherwise the grid advances by one
    /// interval. The grid moves exactly when this answers `true`, so the
    /// caller must only ask while it actually holds a frame.
    pub fn due(&mut self, now_ns: u64) -> bool {
        if self.interval_ns == 0 {
            return true;
        }
        let Some(next) = self.next_release_ns else {
            // First frame: release at once and anchor the grid.
            self.next_release_ns = Some(now_ns.saturating_add(self.interval_ns));
            return true;
        };
        if now_ns < next {
            return false;
        }
        if now_ns - next > self.interval_ns {
            // More than two intervals since the previous release: a stall.
            // One catch-up release now, then re-anchor at now.
            self.next_release_ns = Some(now_ns.saturating_add(self.interval_ns));
        } else {
            // At most one interval late: keep the grid cadence.
            self.next_release_ns = Some(next.saturating_add(self.interval_ns));
        }
        true
    }

    /// How long until the next slot for a frame held back; `None` without
    /// a cap or before the first frame.
    pub fn wait_from(&self, now_ns: u64) -> Option<Duration> {
        let next = self.next_release_ns?;
        Some(Duration::from_nanos(next.saturating_sub(now_ns)))
    }

    /// Called once per freshly captured frame, with the frame still in the
    /// caller's hands and `now_ns` from `monotonic_ns()`. On
    /// [`PacerDecision::Release`] the caller puts the frame it holds into
    /// the captured slot (newest wins); on [`PacerDecision::Wait`] it sleeps
    /// that long first — nothing is queued, so a stalled encoder cannot
    /// build a backlog here either.
    pub fn on_frame(&mut self, now_ns: u64) -> PacerDecision {
        if self.due(now_ns) {
            PacerDecision::Release
        } else {
            PacerDecision::Wait(self.wait_from(now_ns).unwrap_or_default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 1/30 s cap interval in ns (integer division, like every timestamp
    /// math in this crate).
    const CAP_30_NS: u64 = 1_000_000_000 / 30;
    /// 1/60 s cap interval in ns.
    const CAP_60_NS: u64 = 1_000_000_000 / 60;
    /// 1/120 s cap interval in ns.
    const CAP_120_NS: u64 = 1_000_000_000 / 120;
    /// One frame of a 144 fps source, in ns.
    const STEP_144_NS: u64 = 1_000_000_000 / 144;
    /// One frame of a 60 fps source, in ns.
    const STEP_60_NS: u64 = 1_000_000_000 / 60;

    /// Drives the pacer with a synthetic source at `source_hz` for
    /// `seconds` and returns the instants (ns) at which it said Release.
    fn release_times(source_hz: u64, cap: Duration, seconds: u64) -> Vec<u64> {
        let step_ns = 1_000_000_000 / source_hz;
        let total_ns = seconds * 1_000_000_000;
        let mut pacer = FramePacer::new(cap);
        let mut times = Vec::new();
        let mut now = 0u64;
        while now < total_ns {
            if pacer.on_frame(now) == PacerDecision::Release {
                times.push(now);
            }
            now += step_ns;
        }
        times
    }

    #[test]
    fn first_frame_releases_immediately() {
        let mut pacer = FramePacer::new(Duration::from_millis(33));
        // The clock origin is arbitrary: the first frame is never delayed.
        assert_eq!(pacer.on_frame(5_000_000), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(6_000_000),
            PacerDecision::Wait(Duration::from_nanos(32_000_000))
        );
    }

    #[test]
    fn source_144hz_capped_at_30_releases_300_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_30_NS), 10);
        assert!(
            (299..=301).contains(&times.len()),
            "144 fps source capped at 30 must release 300 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn source_144hz_capped_at_60_releases_600_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_60_NS), 10);
        assert!(
            (599..=601).contains(&times.len()),
            "144 fps source capped at 60 must release 600 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn source_144hz_capped_at_120_releases_1200_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_120_NS), 10);
        assert!(
            (1199..=1201).contains(&times.len()),
            "144 fps source capped at 120 must release 1200 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn zero_interval_means_no_cap() {
        let times = release_times(144, Duration::ZERO, 10);
        // 1441 admits land before the 10 s mark (t=0 through t=9.99999 s);
        // with no cap every single one of them releases at once.
        assert_eq!(
            times.len(),
            1441,
            "with no cap every captured frame must release at once"
        );
    }

    #[test]
    fn grid_never_discharges_a_backlog() {
        // Latest-frame-wins observable: consecutive releases sit one cap
        // interval apart (± one source step of admit jitter). A queue that
        // discharged a backlog would show releases at the source cadence
        // (6.9 ms apart) instead.
        let times = release_times(144, Duration::from_nanos(CAP_30_NS), 3);
        assert_eq!(times.len(), 90, "3 s at a 30 fps cap");
        for pair in times.windows(2) {
            let delta = pair[1] - pair[0];
            assert!(
                (CAP_30_NS - STEP_144_NS..=CAP_30_NS + STEP_144_NS).contains(&delta),
                "releases {} ns apart: neither a burst nor a drift is allowed",
                delta
            );
        }
    }

    #[test]
    fn miss_by_one_frame_stays_on_the_grid() {
        // A source one admit late misses its slot by 10 ms ≤ one interval:
        // the release happens now, but the next slot stays where the grid
        // put it (33.3 ms after the missed slot), not a full interval after
        // now — otherwise every late frame would push the cadence forward.
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        assert_eq!(pacer.on_frame(0), PacerDecision::Release);
        assert_eq!(pacer.on_frame(43_333_333), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(50_277_777),
            PacerDecision::Wait(Duration::from_nanos(66_666_666 - 50_277_777))
        );
    }

    #[test]
    fn stall_beyond_two_intervals_releases_one_frame_and_reanchors() {
        // Stall release-to-release: the previous release was at ~0, the
        // slot at 33_333_333 is missed by 49_999_999 ns, so 83.3 ms have
        // passed since the last release — more than two intervals. Exactly
        // one catch-up release, then the cadence restarts from now.
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        assert_eq!(pacer.on_frame(0), PacerDecision::Release);
        assert_eq!(pacer.on_frame(83_333_332), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(90_277_776),
            PacerDecision::Wait(Duration::from_nanos(116_666_665 - 90_277_776)),
            "the next slot must be a full interval after the catch-up, not on the stale grid"
        );
    }

    #[test]
    fn no_burst_after_500ms_stall() {
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut now = 0u64;
        let mut last_release = 0u64;
        while now < 1_000_000_000 {
            if pacer.on_frame(now) == PacerDecision::Release {
                last_release = now;
            }
            now += STEP_60_NS;
        }
        // 500 ms with no frames at all.
        now += 500_000_000;
        // The first frame after the stall releases at once (latency first),
        // never as part of a burst.
        assert_eq!(
            pacer.on_frame(now),
            PacerDecision::Release,
            "the first frame after a 500 ms stall must release immediately"
        );
        let catch_up = now;
        // No discharge follows: the next release is a full interval away.
        let mut second_release = None;
        for _ in 0..10 {
            now += STEP_60_NS;
            match pacer.on_frame(now) {
                PacerDecision::Wait(_) if second_release.is_none() => {}
                PacerDecision::Release if second_release.is_none() => {
                    second_release = Some(now);
                }
                _ => {}
            }
        }
        let second_release = second_release.expect("the cadence must resume after the catch-up");
        assert!(
            second_release - catch_up >= 2 * STEP_60_NS,
            "the release after the catch-up came {} ns later: a burst",
            second_release - catch_up
        );
        assert!(
            last_release > 0,
            "sanity: the pre-stall run released frames"
        );
    }

    #[test]
    fn interval_change_mid_stream_halves_the_rate() {
        // 10 s at 144 fps: capped at 60 for the first 5 s, at 30 after.
        let step_ns = STEP_144_NS;
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_60_NS));
        let mut first_half = 0u64;
        let mut second_half = 0u64;
        let mut now = 0u64;
        while now < 10_000_000_000 {
            if now >= 5_000_000_000 {
                pacer.set_interval(Duration::from_nanos(CAP_30_NS));
            }
            match pacer.on_frame(now) {
                PacerDecision::Release if now < 5_000_000_000 => first_half += 1,
                PacerDecision::Release => second_half += 1,
                PacerDecision::Wait(_) => {}
            }
            now += step_ns;
        }
        assert!(
            (298..=302).contains(&first_half),
            "first half at 60 fps cap: 300 ±2, got {first_half}"
        );
        assert!(
            (148..=152).contains(&second_half),
            "second half at 30 fps cap: 150 ±2, got {second_half}"
        );
    }

    #[test]
    fn due_and_wait_from_match_on_frame() {
        // The capture thread decides with due()/wait_from(); they must
        // answer exactly what on_frame() answers for the same instant.
        let step_ns = STEP_144_NS;
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut mirror = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut now = 0u64;
        while now < 3_000_000_000 {
            let decision = mirror.on_frame(now);
            if pacer.due(now) {
                assert_eq!(decision, PacerDecision::Release);
            } else {
                let PacerDecision::Wait(wait) = decision else {
                    panic!("on_frame said Release where due() said no, at {now}");
                };
                assert_eq!(Some(wait), pacer.wait_from(now), "at {now}");
            }
            now += step_ns;
        }
    }
}
```

- `crates/yq-core/src/media/mod.rs`：按字母序加一行，变成:

```rust
pub mod pacer;
pub mod recv;
pub mod send;
pub mod slot;
```

- `crates/yq-core/src/media/send.rs`，五处:
  - 模块注释里单元 1 的那段（`//! 1. **capture thread**` 起、`//! 2. **encode thread**` 止）换成:

```rust
//! 1. **capture thread** (`std::thread`): polls `capture.next_frame` into
//!    the captured slot. With a fps cap set (`SenderConfig::max_fps`,
//!    `SenderHandle::set_fps_cap`) it holds the newest frame and hands it
//!    over when the pacer's grid is due — capture keeps polling, nothing
//!    is dropped; without a cap (the default) every polled frame is handed
//!    over at once. Capture errors are logged and the loop continues;
//!    `DeviceLost` stops the pipeline.
```

  - imports 加一行（`use crate::media::pacer::FramePacer;`，在 `slot` 之前）:

```rust
use crate::clock::monotonic_ns;
use crate::media::pacer::FramePacer;
use crate::media::slot::LatestSlot;
use crate::platform::{Capture, CapturedFrame, CodedFrame, Encoder, PlatformError};
```

  - `SenderConfig`、它的 `Default` 整块替换，并在其后加换算函数（`run_sender` 与 `set_fps_cap` 共用，不重复除法）:

```rust
/// Sender configuration; see [`SenderConfig::default`] for the shipped values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderConfig {
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub keyframe_interval: u64,
    /// Upper bound on the frames the capture thread hands over, in fps
    /// (the design's 120/60/30 levels); `0` — the default — means no cap
    /// and today's behavior.
    pub max_fps: u32,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            bitrate_kbps: 8000,
            keyframe_interval: 120,
            max_fps: 0,
        }
    }
}

/// A fps cap as the pacer's interval in ns; `0` fps means no cap and
/// stores `0`.
fn fps_cap_interval_ns(fps: u32) -> u64 {
    if fps == 0 {
        0
    } else {
        1_000_000_000 / u64::from(fps)
    }
}
```

  - `Pipeline` 的字段表整块替换（`fps_cap_ns` 加在 `uni_open_waits` 之后）:

```rust
/// State shared by the five execution units.
struct Pipeline {
    stop_tx: watch::Sender<bool>,
    snapshot_tx: watch::Sender<SenderSnapshot>,
    /// Encoded frames waiting for the writer; capacity 1, newest wins. Its
    /// eviction counter IS the `dropped_unsent` statistic.
    encoded: Arc<LatestSlot<CodedFrame>>,
    /// First sequence number that must be encoded as a keyframe because the
    /// controller asked for it; `u64::MAX` while no request is pending.
    force_key_from: AtomicU64,
    keyframes: AtomicU64,
    last_seq_sent: AtomicU64,
    uni_open_waits: AtomicU64,
    /// The capture pacer's interval in ns; `0` = no cap. Written by
    /// [`SenderHandle::set_fps_cap`], read by the capture loop every turn.
    fps_cap_ns: AtomicU64,
    /// `monotonic_ns` of frames written, pruned by the stats task.
    write_times: Mutex<Vec<u64>>,
    /// One sample per encoded frame, pruned by the stats task.
    stage: Mutex<Vec<StageSample>>,
    /// Why a unit gave up, surfaced by [`SenderHandle::join`].
    fatal: Mutex<Option<String>>,
}
```

  - `run_sender` 里构造 `Pipeline` 的字面量整块替换（加 `fps_cap_ns` 一行；`cfg.max_fps` 是上限的初值）:

```rust
    let pipeline = Arc::new(Pipeline {
        stop_tx,
        snapshot_tx,
        encoded: Arc::clone(&encoded),
        force_key_from: AtomicU64::new(u64::MAX),
        keyframes: AtomicU64::new(0),
        last_seq_sent: AtomicU64::new(0),
        uni_open_waits: AtomicU64::new(0),
        fps_cap_ns: AtomicU64::new(fps_cap_interval_ns(cfg.max_fps)),
        write_times: Mutex::new(Vec::new()),
        stage: Mutex::new(Vec::new()),
        fatal: Mutex::new(None),
    });
```

  - `SenderHandle::stop` 之后加方法:

```rust
    /// Sets the capture thread's fps cap (the design's 120/60/30 levels);
    /// `0` removes the cap. The capture loop picks the new interval up at
    /// its next turn; the pacer keeps the slot already scheduled, so a cap
    /// change never causes a burst.
    pub fn set_fps_cap(&self, fps: u32) {
        self.pipeline
            .fps_cap_ns
            .store(fps_cap_interval_ns(fps), Ordering::Relaxed);
    }
```

  - `capture_loop` 整函数替换（`/// Unit 1:` 到 `/// Unit 2:` 之前的那一段）:

```rust
/// Unit 1: polls the capture into the captured slot, newest wins. With a
/// cap the loop holds the newest frame and hands it over on a due slot of
/// the pacer's grid — capture keeps polling, nothing is dropped (R36);
/// without a cap every polled frame is handed over at once, as before.
fn capture_loop<C: Capture>(
    mut capture: C,
    captured: Arc<LatestSlot<CapturedFrame>>,
    pipeline: Arc<Pipeline>,
    stop_rx: watch::Receiver<bool>,
) {
    let mut pacer = FramePacer::new(Duration::ZERO);
    let mut held: Option<CapturedFrame> = None;
    loop {
        if *stop_rx.borrow() {
            return;
        }
        // The cap can change mid-run: pick it up every turn.
        pacer.set_interval(Duration::from_nanos(
            pipeline.fps_cap_ns.load(Ordering::Relaxed),
        ));
        // A held frame only waits for its next slot, and never longer than
        // POLL: the stop flag and a cap change stay one poll away.
        let timeout = match held.as_ref() {
            Some(_) => pacer.wait_from(monotonic_ns()).unwrap_or(POLL).min(POLL),
            None => POLL,
        };
        match capture.next_frame(timeout) {
            Ok(Some(frame)) => {
                // Newest wins: the frame held back so far is dropped.
                held = Some(frame);
            }
            Ok(None) => {}
            // 采集错误只记日志，下一轮继续；设备丢了才有止损的意义
            Err(err @ PlatformError::DeviceLost(_)) => {
                pipeline.give_up(format!("capture device lost: {err}"));
                return;
            }
            Err(err) => warn!(error = %err, "capture failed; skipping this cycle"),
        }
        // Hand the held frame over only on a due slot; asking the pacer
        // with nothing held would move the grid for nothing.
        if let Some(frame) = held.take_if(|_| pacer.due(monotonic_ns())) {
            let _ = captured.put(frame);
        }
    }
}
```

- 下游两处 `SenderConfig` 字面量补 `max_fps: 0`（少一个字段就编不过；本任务的验证车道只有 `yq-core`，这两处在实施树上由 Step 4 的 `cargo check` 验）:
  - `crates/yq-app-desktop/src/controlled.rs`，`run_sender` 的实参:

```rust
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: opts.bitrate_kbps,
            keyframe_interval: 120,
            max_fps: 0,
        },
```

  - `crates/yq-bench/src/controlled.rs`，同样:

```rust
            SenderConfig {
                codec: Codec::H264,
                bitrate_kbps: args.bitrate_kbps,
                keyframe_interval: 120,
                max_fps: 0,
            },
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --test sender_pipeline -- --nocapture && timeout 900 cargo test -p yq-core -j 6 --lib pacer && timeout 2400 cargo test -p yq-core -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all && timeout 900 cargo check -p yq-app-desktop -p yq-bench -j 6`
Expected: 三条新测试通过（2 秒 55-70 帧；最新帧胜出、源停后最后一帧必达；改上限一秒内 60→30 一带）+ `sender_pipeline` 原有七条不受影响（无上限时行为逐字节不变）；`pacer` 的十一条单元测试通过；`yq-core` 整 crate 原有套件不受影响；clippy 无警告；下游两个 crate 编译通过。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core crates/yq-app-desktop crates/yq-bench
git commit -m "feat(core): an fps cap that holds the newest frame, never dropping one"
```

---

### Task 4: 码率变成运行时的请求：问一问、原地重建、码控模式

**订正（Task 8 的车道实测，2026-12-20 晚；`planc-probe-facts.md` 第三节末尾）**：下面说的"丰富内容根本不被码率约束"只对探针那一种压到量化上限也压不下去的内容成立。同一个 1080p 合成源过 4 Mbit/s 的链路，编码器按 2000 kbps 构造时输出 2.2 Mbit/s（CBR 与 UnconstrainedVBR 都是），按 8000 kbps 构造时过载——构造码率是码控目标：预算以下垫、预算以上压。本任务的五条测试钉住的行为（构造时读一次、运行中改不动、朴素内容垫到预算、`rebuild_at` 换预算）不受影响；受影响的是对它的解读，见头部"本机编码器的码率"一条。

探针把这台机器的硬件编码器量透了（`planc-probe-facts.md` 第三节）：Intel 的 H.264/HEVC MFT **只在构造时读一次码率，而且只把它当填充预算**——构造在 8000 kbps 时朴素内容每帧被垫到正好 16666 字节（≈5.33 Mbit/s），构造在 2000 kbps 时垫到 4166 字节；运行中 `SetValue(CODECAPI_AVEncCommonMeanBitRate)` 返回 Ok（16–20 µs）却被忽略，什么顺序、什么码控模式、有没有 IDR 都一样；丰富内容（需要 9–10 Mbit/s 的源）根本不被码率约束，2000 kbps 的构造照样 9.1 Mbit/s。所以自适应控制器（Task 6 的控制器、Task 7 的接线）需要的不是"改码率"，而是三件事，全部放进 `Encoder` trait 并带默认实现，任何现有实现者一行不改就能编译（`FakeEncoder` 与 `MfEncoder` 的覆写也在本任务里给出）：`set_bitrate_kbps` 问一句"新的目标你跟不跟"（`Ok(true)` 跟、`Ok(false)` 接受了但不跟——调用方据此知道该重建）；`rebuild_at` 按新码率原地重建，新流第一帧是关键帧，接收端就地重同步；`RateControl` + `MfEncoder::with_rate_control` 把"CBR 填充还是 UnconstrainedVBR 不填充"变成构造时的显式选择（`MfEncoder::new` 的签名与行为逐字节不变，就是 CBR 那一档——默认模式是用户的决定，不是我们的）。`tests/encode.rs` 里 1200–36000 kbps 的带宽**保持不动**，也收不紧：这台编码器不守码率——丰富内容在 2000 kbps 的构造下跑 9.1 Mbit/s（上限形同虚设），朴素内容又被精确垫到构造预算（下限同样形同虚设）——能把"编码器没坏"钉住的只有这条宽的健全性带，守码率的真相由本任务的五条新 GPU 测试逐条钉住。

**Files:**
- Modify: `crates/yq-core/src/platform.rs`、`crates/yq-core/src/testutil.rs`、`crates/yq-platform-windows/src/encoder.rs`
- Create: `crates/yq-platform-windows/tests/encoder_rate.rs`

**Interfaces:**
- Consumes: `planc-probe-facts.md` 第三节的全部测量（码率只在构造时读一次、只是填充预算；运行中 `SetValue` 被接受但被忽略；模式表 CBR(0) 填充、UnconstrainedVBR(2) 不填充、两种模式都不约束丰富内容；`MfEncoder::new` 冷 209–215 ms、热 102–114 ms；新流第一帧是关键帧，H.264 ~96 KB、HEVC ~265 KB）；`windows` 0.101 的 `ICodecAPI::SetValue` 与 `CODECAPI_AVEncCommonRateControlMode`、`CODECAPI_AVEncCommonMeanBitRate`、`CODECAPI_AVEncVideoForceKeyFrame`、`eAVEncCommonRateControlMode_{CBR,UnconstrainedVBR}`（特性表已有，不加）；`crate::gpu::Gpu`（`Clone`，`MfEncoder` 存一份供重建在同一设备上进行）。
- Produces（`yq_core::platform`）:
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub enum RateControl { #[default] Cbr, UnconstrainedVbr }`：枚举文档写明两种模式在这块硬件上的实测行为——`Cbr` 把便宜内容垫到构造码率的每帧预算（8000 kbps → 16666 B/帧，2000 kbps → 4166 B/帧，预算窗口约 1–1.5 s 填满），`UnconstrainedVbr` 完全不填充（朴素内容 0.15–0.25 Mbit/s）；两种模式都不把丰富内容压到码率上
  - `Encoder` 加两个带默认实现的方法：
    - `fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<bool, PlatformError>`：`Ok(true)` = 从下一帧起跟随新目标；`Ok(false)` = 接受了但不跟随，旧码率仍然有效。默认 `Ok(false)`
    - `fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError>`：原地按新码率重建，编解码器/尺寸/码控模式不变，下一帧是关键帧，旧实例还没交出的输出随它丢弃。默认 `Err(PlatformError::Unsupported)`
- Produces（`yq_core::testutil`）: `FakeEncoder` 覆写两个方法——`set_bitrate_kbps -> Ok(true)`、`rebuild_at -> Ok(())`（管线测试里走"编码器肯跟"的路径）
- Produces（`yq_platform_windows::encoder`）:
  - `pub fn with_rate_control(gpu: &Gpu, codec: Codec, width: u16, height: u16, bitrate_kbps: u32, gop: u32, rate_control: RateControl) -> Result<MfEncoder, PlatformError>`：除码控模式外与 `new` 逐字节相同（旋钮、顺序、低延迟、60 fps 名义节奏）
  - `MfEncoder::new` 保持签名与行为不变：实现为 `with_rate_control(…, RateControl::Cbr)`
  - trait 方法：`set_bitrate_kbps` 做 `SetValue` 并**返回 `Ok(false)`**（本 MFT 忽略它——文档注释带测量：16–20 µs、返回 Ok、读得回、输出逐字节不变；`self.bitrate_kbps` 保持构造值，输出类型重协商还要用它）；`rebuild_at` 丢弃 MFT、在同一 GPU 设备上按新码率构造新 MFT（`Gpu` 存在实例里），并给新流第一帧强制关键帧（`CODECAPI_AVEncVideoForceKeyFrame`；探针另证了新 MFT 自然也会发）

测试约定：五条 GPU 测试都标 `#[ignore = "需要桌面会话和显卡"]`，**一条一条单独跑**（`-- --ignored --nocapture`），每条钉一个事实，容差带取自探针与草稿车道的多次实测：够稳，又与要钉的值相距甚远。_plain_ 源是仓库的 `synth::make_nv12_pattern`（便宜：稳定后的 CBR 帧正好落在预算上，预算直接从帧大小读出来）；_rich_ 源是测试自带的确定性滚动棋盘 + LCG 噪声图案（1080p60 需要 ~9–10 Mbit/s）。HEVC 探针里行为相同，但测试只钉 H.264（本机的 H.264 MFT）。

- [ ] **Step 1: 写失败的测试**

下面的块以本仓库计划 A 状态的文件区域为准：`platform.rs` 只动 `Encoder` trait 那一段（计划 B 在同一文件加的 `InputInjector`/`Clipboard` 等 trait 不在块内，不受影响），`testutil.rs` 只动 `FakeEncoder` 的 impl 那一段，两个单元测试模块都是文件末尾追加；`encoder.rs` 的块在本文件内自成一节（计划 B 没碰它）。

`crates/yq-core/src/platform.rs` 末尾追加（默认实现的钉子——Step 1 时 trait 还没有这两个方法，编译失败是预期的红）:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// An implementor that overrides nothing: it must inherit the defaults
    /// (the bitrate request is not followed, the rebuild is unsupported) so
    /// the adaptation controller can rely on those answers for any encoder.
    struct MinimalEncoder;

    impl Encoder for MinimalEncoder {
        fn encode(
            &mut self,
            _frame: CapturedFrame,
            _force_keyframe: bool,
        ) -> Result<EncodedBytes, PlatformError> {
            Err(PlatformError::Unsupported("not a real encoder".into()))
        }
    }

    #[test]
    fn the_default_encoder_does_not_follow_a_bitrate_request() {
        let mut enc = MinimalEncoder;
        assert!(
            !enc.set_bitrate_kbps(2000).unwrap(),
            "the default must answer Ok(false): accepted but not followed"
        );
    }

    #[test]
    fn the_default_encoder_cannot_be_rebuilt() {
        let mut enc = MinimalEncoder;
        let err = enc.rebuild_at(2000).unwrap_err();
        assert!(
            matches!(err, PlatformError::Unsupported(_)),
            "the default rebuild must be Unsupported, got: {err}"
        );
    }
}
```

`crates/yq-core/src/testutil.rs` 末尾追加:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_encoder_follows_bitrate_requests_and_rebuilds() {
        let mut enc = FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 64,
        };
        assert!(
            enc.set_bitrate_kbps(2000).unwrap(),
            "the fake encoder must follow bitrate requests"
        );
        enc.rebuild_at(2000).unwrap();
    }
}
```

`crates/yq-platform-windows/tests/encoder_rate.rs`（新文件）:

```rust
//! Rate-control facts for [`MfEncoder`], pinned one per test (plan C Task 4).
//! All ignored by default; run one at a time on a desktop session with a
//! GPU: `cargo test -p yq-platform-windows --test encoder_rate <name> -- \
//! --ignored --nocapture`.
//!
//! Everything below was measured on the reference machine (Intel Arc 130T,
//! H.264 MFT "Intel® Quick Sync Video H.264 Encoder MF") in the plan C
//! probe; the assertions pin those numbers with bands wide enough to be
//! stable and tight enough to mean something. The plain source is the
//! repository's `synth::make_nv12_pattern` (cheap: its settled CBR frames
//! sit exactly on the padding budget, which makes the budget readable
//! straight off the frame sizes); the rich source is the deterministic
//! scrolling checker + LCG noise pattern below (demands ~9-10 Mbit/s at
//! 1080p60, far above both test targets). HEVC behaves the same in the
//! probe but is not pinned here.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use yq_core::platform::{Encoder, RateControl};
use yq_core::protocol::Codec;
use yq_platform_windows::encoder::{EncodedFrame, MfEncoder};
use yq_platform_windows::gpu::{
    Gpu, adapter_name, create_nv12_texture, pick_render_gpu, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;
use yq_platform_windows::synth::make_nv12_pattern;

/// Segment length: 180 frames = 3 s at the 60 fps cadence the encoder is
/// configured for.
const SEGMENT: u64 = 180;
/// Encoder GOP (2 s at 60 fps).
const GOP: u32 = 120;
const W: u32 = 1920;
const H: u32 = 1080;
/// Rotating encode-input textures, one more than the encoder's own pool, so
/// an upload never overwrites a texture the MFT may still be reading.
const POOL: usize = 4;

/// A rich 1080p NV12 test frame: unlike `synth::make_nv12_pattern` (a static
/// gradient plus one 64x64 moving block - far below both test targets), this
/// scrolls a 2x2 checkerboard over the whole frame, moves two per-frame LCG
/// noise blocks (incompressible) and a chroma noise band through the picture,
/// so the encoder really has motion and texture to spend a target on.
/// Deterministic in `frame_no`.
fn rich_nv12(w: u32, h: u32, frame_no: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let f = frame_no as usize;
    let mut buf = vec![0u8; w * h * 3 / 2];
    // Y plane: horizontal gradient plus a diagonally scrolling 4x4 checker.
    for (y, row) in buf[..w * h].chunks_exact_mut(w).enumerate() {
        for (x, px) in row.iter_mut().enumerate() {
            let grad = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            let checker = ((((x >> 2) + f) ^ ((y >> 2) + f)) & 1) * 40;
            *px = grad.saturating_add(checker as u8);
        }
    }
    // Two moving noise blocks: fresh LCG noise on every frame.
    let noise = |bx: usize, by: usize, bw: usize, bh: usize, mut s: u64, out: &mut [u8]| {
        for yy in by..(by + bh).min(h) {
            let row = yy * w;
            for xx in bx..(bx + bw).min(w) {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                out[row + xx] = (s >> 33) as u8;
            }
        }
    };
    let (bw1, bh1) = (96, 54);
    let bx1 = (f * 37) % (w - bw1).max(1);
    let by1 = (f * 23) % (h - bh1).max(1);
    noise(bx1, by1, bw1, bh1, (f as u64) | 1, &mut buf[..w * h]);
    let (bw2, bh2) = (56, 56);
    let bx2 = (w - bw2).saturating_sub((f * 19) % (w - bw2).max(1));
    let by2 = (h - bh2).saturating_sub((f * 29) % (h - bh2).max(1));
    noise(
        bx2,
        by2,
        bw2,
        bh2,
        (f as u64) ^ 0x5DEECE66D,
        &mut buf[..w * h],
    );
    // UV plane: per-frame shifting gradient plus a moving noise band.
    let (uw, uh) = (w, h / 2);
    let uv = &mut buf[w * h..];
    for (y, row) in uv.chunks_exact_mut(uw).enumerate() {
        for (x, px) in row.iter_mut().enumerate() {
            *px = (((x * 255) / uw.saturating_sub(1).max(1)) as u8).wrapping_add((y + f) as u8);
        }
    }
    let band_w = 32usize;
    let band_x = (f * 53) % (uw - band_w).max(1);
    let mut s = (f as u64).wrapping_mul(0x2545F4914F6CDD1D) | 1;
    for y in 0..uh {
        let row = y * uw;
        for x in band_x..band_x + band_w {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            uv[row + x] = (s >> 33) as u8;
        }
    }
    buf
}

/// Test rig: the render GPU plus the rotating NV12 input textures.
struct Rig<'a> {
    gpu: &'a Gpu,
    pool: [ID3D11Texture2D; POOL],
}

impl<'a> Rig<'a> {
    fn new(gpu: &'a Gpu) -> Rig<'a> {
        Self {
            gpu,
            pool: core::array::from_fn(|_| {
                create_nv12_texture(
                    &gpu.device,
                    W,
                    H,
                    D3D11_BIND_FLAG(0),
                    D3D11_RESOURCE_MISC_FLAG(0),
                )
                .unwrap()
            }),
        }
    }

    /// Feeds `range` frames of the plain synthetic source (`make_nv12_pattern`)
    /// and collects the outputs that come back, tagged with the stream frame
    /// number the MFT echoes (`seg_base + EncodedFrame::frame_no`; a rebuilt
    /// encoder numbers its stream from 0 again).
    fn feed_plain(
        &self,
        enc: &mut MfEncoder,
        range: core::ops::Range<u64>,
        seg_base: u64,
        out: &mut Vec<(u64, EncodedFrame)>,
    ) {
        for i in range {
            let tex = &self.pool[(i as usize) % POOL];
            upload_bytes(
                &self.gpu.context,
                tex,
                &make_nv12_pattern(W, H, i as u32),
                W as usize,
            )
            .unwrap();
            gpu_flush_and_wait(&self.gpu.context).unwrap();
            if let Some(frame) = enc.encode_nv12(tex, false).unwrap() {
                out.push((seg_base + frame.frame_no, frame));
            }
        }
    }

    /// Feeds `range` frames of the rich pattern, otherwise like
    /// [`Rig::feed_plain`].
    fn feed_rich(
        &self,
        enc: &mut MfEncoder,
        range: core::ops::Range<u64>,
        seg_base: u64,
        out: &mut Vec<(u64, EncodedFrame)>,
    ) {
        for i in range {
            let tex = &self.pool[(i as usize) % POOL];
            upload_bytes(
                &self.gpu.context,
                tex,
                &rich_nv12(W, H, i as u32),
                W as usize,
            )
            .unwrap();
            gpu_flush_and_wait(&self.gpu.context).unwrap();
            if let Some(frame) = enc.encode_nv12(tex, false).unwrap() {
                out.push((seg_base + frame.frame_no, frame));
            }
        }
    }

    /// Drains every outstanding output of `enc` into `out`.
    fn drain(enc: &mut MfEncoder, seg_base: u64, out: &mut Vec<(u64, EncodedFrame)>) {
        while let Some(frame) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
            out.push((seg_base + frame.frame_no, frame));
        }
    }
}

/// Mean size of the non-keyframe outputs whose stream numbers fall in `lo..hi`
/// (the padding budget reads directly off the plain content's settled frame
/// sizes).
fn mean_p_bytes(all: &[(u64, EncodedFrame)], lo: u64, hi: u64) -> usize {
    let p: Vec<usize> = all
        .iter()
        .filter(|(no, f)| *no >= lo && *no < hi && !f.keyframe)
        .map(|(_, f)| f.data.len())
        .collect();
    assert!(
        !p.is_empty(),
        "no non-keyframe outputs in {lo}..{hi} (collected {} frames)",
        all.len()
    );
    p.iter().sum::<usize>() / p.len()
}

/// Total bytes over `lo..hi` converted to an implied bitrate in Mbit/s at the
/// 60 fps cadence.
fn implied_mbit(all: &[(u64, EncodedFrame)], lo: u64, hi: u64) -> f64 {
    let frames: Vec<&(u64, EncodedFrame)> =
        all.iter().filter(|(no, _)| *no >= lo && *no < hi).collect();
    assert_eq!(
        frames.len() as u64,
        hi - lo,
        "missing outputs in {lo}..{hi}"
    );
    let bytes: usize = frames.iter().map(|(_, f)| f.data.len()).sum();
    bytes as f64 * 8.0 / ((hi - lo) as f64 / 60.0) / 1_000_000.0
}

/// (a) A mid-stream `set_bitrate_kbps(2000)` on an encoder built at 8000 kbps
/// is *accepted but not followed*: the trait contract answers `Ok(false)` and
/// the plain frames keep being padded to the constructed budget (8000 kbps at
/// 60 fps = 16666 B/frame). Probe measured 16664/16666 B on every frame of
/// the switched segment; the pinned band is 16666 ±1.6% mean, far from the
/// 4166 B the requested budget would produce.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn set_bitrate_kbps_is_accepted_but_not_followed() {
    let gpu = pick_render_gpu().unwrap();
    println!("render adapter: {}", adapter_name(&gpu.adapter));
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut all: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut all);

    let followed = enc.set_bitrate_kbps(2000).unwrap();
    assert!(
        !followed,
        "the reference MFT reads its bitrate only at construction, so the \
         contract must answer Ok(false)"
    );
    rig.feed_plain(&mut enc, SEGMENT..2 * SEGMENT, 0, &mut all);
    Rig::drain(&mut enc, 0, &mut all);

    let mean = mean_p_bytes(&all, SEGMENT, 2 * SEGMENT);
    println!(
        "mid-stream 8000 -> 2000 kbps request: non-keyframe frames of the \
         switched segment average {mean} B (constructed budget 16666 B, \
         requested budget would be 4166 B)"
    );
    assert!(
        (16300..=17000).contains(&mean),
        "the padding budget must stay at the constructed 16666 B/frame after a \
         mid-stream 2000 kbps request, got a mean of {mean} B"
    );
}

/// (b) `rebuild_at(2000)` moves the padding budget: the plain frames of the
/// fresh stream settle on the 2000 kbps budget (4166 B/frame; probe measured
/// 4166/4168 B), and the first frame of the fresh stream is a keyframe
/// (`rebuild_at` forces it; the probe additionally saw the fresh MFT emit
/// it unprompted). The settled band is pinned on the last full GOP of the
/// fresh stream, well past the ~1.5 s the budget window needs to fill.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn rebuild_at_moves_the_padding_budget_and_starts_on_a_keyframe() {
    let gpu = pick_render_gpu().unwrap();
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut before: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut before);
    Rig::drain(&mut enc, 0, &mut before);

    enc.rebuild_at(2000).unwrap();
    // The rebuilt encoder numbers its stream from 0 again, so its outputs
    // are collected apart from the old stream's (both use the numbers
    // 0..; outputs may lag a frame or two behind the feed).
    let mut after: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..2 * SEGMENT, 0, &mut after);
    Rig::drain(&mut enc, 0, &mut after);

    let first = after
        .iter()
        .find(|(no, _)| *no == 0)
        .expect("the rebuilt stream's frame 0 must come back");
    assert!(
        first.1.keyframe,
        "the first frame after the rebuild must be a keyframe (its size was \
         {} B)",
        first.1.data.len()
    );
    println!(
        "first frame after rebuild_at(2000): keyframe, {} B",
        first.1.data.len()
    );

    // The budget window fills over the first ~100 frames; the settled band
    // is pinned on the last full GOP of the fresh stream, with the whole
    // tail printed for the record.
    let (lo, hi) = (2 * GOP as u64 + 1, 2 * SEGMENT);
    let mean = mean_p_bytes(&after, lo, hi);
    println!(
        "after rebuild_at(2000): non-keyframe frames of the settled last GOP \
         ({lo}..{hi}) average {mean} B (new budget 4166 B, old budget would \
         be 16666 B)"
    );
    assert!(
        (3950..=4400).contains(&mean),
        "the rebuilt encoder must pad to the 2000 kbps budget (4166 B/frame), \
         got a settled mean of {mean} B"
    );
}

/// (c) `RateControl::UnconstrainedVbr` pads nothing: the plain frames stay at
/// their coded size (a few hundred bytes) at both constructions. Probe
/// measured a non-keyframe mean of 445 B at 8000 kbps (implied 0.245 Mbit/s)
/// and 301 B at 2000 kbps (0.151 Mbit/s); both bands are pinned far below the
/// CBR budgets (16666/4166 B).
#[test]
#[ignore = "需要桌面会话和显卡"]
fn unconstrained_vbr_pads_nothing_at_either_bitrate() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);

    let mut all8k: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut enc8k = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        8000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_plain(&mut enc8k, 0..SEGMENT, 0, &mut all8k);
    Rig::drain(&mut enc8k, 0, &mut all8k);
    drop(enc8k);
    let mean8k = mean_p_bytes(&all8k, 0, SEGMENT);
    println!(
        "UnconstrainedVbr @ 8000 kbps, plain source: non-keyframe frames \
         average {mean8k} B (CBR budget would be 16666 B)"
    );
    assert!(
        (100..=900).contains(&mean8k),
        "UnconstrainedVbr must not pad (measured mean 445 B), got {mean8k} B"
    );

    let mut all2k: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut enc2k = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        2000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_plain(&mut enc2k, 0..SEGMENT, 0, &mut all2k);
    Rig::drain(&mut enc2k, 0, &mut all2k);
    drop(enc2k);
    let mean2k = mean_p_bytes(&all2k, 0, SEGMENT);
    println!(
        "UnconstrainedVbr @ 2000 kbps, plain source: non-keyframe frames \
         average {mean2k} B (CBR budget would be 4166 B)"
    );
    assert!(
        (100..=700).contains(&mean2k),
        "UnconstrainedVbr must not pad (measured mean 301 B), got {mean2k} B"
    );
}

/// (d) Neither rate-control mode holds rich content to the bitrate: the same
/// ~9-10 Mbit/s-demanding source comes out at ~9.1 Mbit/s through a 2000 kbps
/// construction, in CBR (padding budget is no cap) and in UnconstrainedVBR
/// (nothing constrains anything). Probe measured 9.120 and 9.104 Mbit/s;
/// pinned at >= 7.5 Mbit/s, i.e. 3.75x the requested target.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn rich_content_is_not_held_to_the_bitrate_in_either_mode() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);

    let mut all: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut cbr = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 2000, GOP).unwrap();
    rig.feed_rich(&mut cbr, 0..SEGMENT, 0, &mut all);
    Rig::drain(&mut cbr, 0, &mut all);
    drop(cbr);
    let mbit_cbr = implied_mbit(&all, 0, SEGMENT);
    println!("rich source, Cbr @ 2000 kbps: implied {mbit_cbr:.3} Mbit/s");

    let base = SEGMENT;
    let mut vbr = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        2000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_rich(&mut vbr, 0..SEGMENT, base, &mut all);
    Rig::drain(&mut vbr, base, &mut all);
    let mbit_vbr = implied_mbit(&all, base, base + SEGMENT);
    println!("rich source, UnconstrainedVbr @ 2000 kbps: implied {mbit_vbr:.3} Mbit/s");

    for (what, mbit) in [("Cbr", mbit_cbr), ("UnconstrainedVbr", mbit_vbr)] {
        assert!(
            mbit >= 7.5,
            "rich content must not be held to the 2000 kbps target in {what} \
             mode (measured ~9.1 Mbit/s), got {mbit:.3} Mbit/s"
        );
    }
}

/// (e) `MfEncoder::new` and `MfEncoder::with_rate_control(RateControl::Cbr)`
/// are byte-identical: same knobs in the same order, deterministic hardware,
/// so the same 120 plain frames come out with identical bytes, keyframe flags
/// and frame numbers through both constructors (the default-mode choice stays
/// with the user, not with a behaviour difference hidden in `new`).
#[test]
#[ignore = "需要桌面会话和显卡"]
fn new_and_with_rate_control_cbr_produce_identical_output() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);
    let mut enc_a = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let mut enc_b = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        8000,
        GOP,
        RateControl::Cbr,
    )
    .unwrap();

    let mut outs_a: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut outs_b: Vec<(u64, EncodedFrame)> = Vec::new();
    for i in 0..120u64 {
        let tex = &rig.pool[(i as usize) % POOL];
        upload_bytes(
            &gpu.context,
            tex,
            &make_nv12_pattern(W, H, i as u32),
            W as usize,
        )
        .unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        if let Some(f) = enc_a.encode_nv12(tex, false).unwrap() {
            outs_a.push((f.frame_no, f));
        }
    }
    Rig::drain(&mut enc_a, 0, &mut outs_a);
    for i in 0..120u64 {
        let tex = &rig.pool[(i as usize) % POOL];
        upload_bytes(
            &gpu.context,
            tex,
            &make_nv12_pattern(W, H, i as u32),
            W as usize,
        )
        .unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        if let Some(f) = enc_b.encode_nv12(tex, false).unwrap() {
            outs_b.push((f.frame_no, f));
        }
    }
    Rig::drain(&mut enc_b, 0, &mut outs_b);

    assert_eq!(outs_a.len(), 120, "encoder A must deliver all 120 outputs");
    assert_eq!(outs_b.len(), 120, "encoder B must deliver all 120 outputs");
    for (i, (no_a, a)) in outs_a.iter().enumerate() {
        let (no_b, b) = &outs_b[i];
        assert_eq!(
            no_a, no_b,
            "output {i} came from different input frames \
             ({no_a} vs {no_b})"
        );
        assert_eq!(
            a.keyframe, b.keyframe,
            "output {i} (frame {no_a}) has different keyframe flags"
        );
        assert!(
            a.data == b.data,
            "output {i} (frame {no_a}) differs between MfEncoder::new and \
             with_rate_control(Cbr): {} vs {} bytes",
            a.data.len(),
            b.data.len()
        );
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo check -p yq-core -p yq-platform-windows --all-targets -j 6`
Expected: 编译失败——`yq_core::platform` 没有 `RateControl`，`Encoder` 没有 `set_bitrate_kbps`/`rebuild_at`，`MfEncoder` 没有 `with_rate_control`（测试里的调用点逐一报"找不到"）。

- [ ] **Step 3: 实现 yq-core**

- `platform.rs`：`Encoder` trait 上方加 `RateControl`（文档带两种模式的实测数字），trait 加两个带默认实现的方法（默认即"不跟随 / 不能重建"，任何第三方实现者不用改）:

```rust
/// The rate-control mode an encoder is constructed with.
///
/// Measured on the reference machine's Intel hardware H.264 MFT ("Intel®
/// Quick Sync Video H.264 Encoder MF") on synthetic 1080p60 NV12 content
/// (plan C probe, 180-frame segments at the 60 fps cadence):
///
/// - `Cbr` pads every frame up to the per-frame budget the construction
///   bitrate implies (8000 kbps → exactly 16666 B/frame once the budget
///   window fills, 2000 kbps → exactly 4166 B/frame). The padding is a
///   budget for *cheap* content, not a cap for expensive content: a rich
///   source that demands ~9-10 Mbit/s is emitted at ~9.1-10.0 Mbit/s
///   regardless of a 2000 kbps construction.
/// - `UnconstrainedVbr` pads nothing: the same plain content comes out at
///   0.15-0.25 Mbit/s (frames of a few hundred bytes) and the rich source
///   still at ~9.1-9.8 Mbit/s — the construction bitrate changes neither.
///
/// Neither mode holds rich content to the bitrate; the choice between
/// padding (steady filler bytes, steady decoder load) and no padding
/// (small quiet-screen output) is the user's, made at construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RateControl {
    /// Constant bitrate: the encoder pads cheap frames up to the per-frame
    /// budget implied by the construction bitrate; expensive content is not
    /// capped (see the enum docs for the measurements).
    #[default]
    Cbr,
    /// Unconstrained VBR: no padding at all, output follows the content's
    /// entropy; the construction bitrate is recorded but never clamps
    /// anything (see the enum docs for the measurements).
    UnconstrainedVbr,
}

/// Turns captured frames into [`EncodedBytes`].
///
/// The construction bitrate is the only bitrate most encoders act on; the
/// runtime knobs below exist so the adaptation controller can *ask* and
/// fall back to [`Encoder::rebuild_at`] when the answer is "accepted but
/// not followed".
pub trait Encoder: Send {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError>;

    /// Asks for a new target bitrate, in effect from the next frame on.
    /// `Ok(true)`: the encoder will follow the new target. `Ok(false)`: the
    /// request was accepted but the encoder will *not* follow it — callers
    /// must treat the old bitrate as still in force. A hard failure of the
    /// request itself is an `Err`.
    ///
    /// The default is `Ok(false)`: an encoder that reads its bitrate only at
    /// construction cannot follow, and implementors that can should
    /// override.
    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) -> Result<bool, PlatformError> {
        Ok(false)
    }

    /// Rebuilds the encoder in place at `bitrate_kbps`, keeping codec,
    /// resolution and rate-control mode. The next frame is a keyframe, so
    /// the receiver can resynchronize on it. Frames the old instance still
    /// had queued internally are dropped.
    ///
    /// The default fails with [`PlatformError::Unsupported`]: implementors
    /// that can reconstruct their hardware encoder should override.
    fn rebuild_at(&mut self, _bitrate_kbps: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "this encoder cannot be rebuilt at a new bitrate".into(),
        ))
    }
}
```

- `testutil.rs`：`FakeEncoder` 覆写两个方法——它是"肯跟的编码器"，管线测试据此走控制器的跟随路径:

```rust
/// Fake [`Encoder`]: marker as little-endian `u64` plus zero padding. It
/// follows bitrate requests (`Ok(true)`) and rebuilds without error, so the
/// sender-pipeline tests exercise the controller paths that a real
/// cooperative encoder would take.
pub struct FakeEncoder {
    pub delay: Duration,
    pub frame_bytes: usize,
}

impl Encoder for FakeEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        std::thread::sleep(self.delay);
        let marker = frame
            .texture
            .downcast_ref::<FakeFrame>()
            .map_or(0, |payload| payload.marker);
        let bytes = marker.to_le_bytes();
        let mut data = vec![0u8; self.frame_bytes];
        let head = self.frame_bytes.min(bytes.len());
        data[..head].copy_from_slice(&bytes[..head]);
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data,
            encode_done_ns: monotonic_ns(),
        })
    }

    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) -> Result<bool, PlatformError> {
        Ok(true)
    }

    fn rebuild_at(&mut self, _bitrate_kbps: u32) -> Result<(), PlatformError> {
        Ok(())
    }
}
```

- [ ] **Step 4: 实现 MfEncoder（`crates/yq-platform-windows/src/encoder.rs`）**

- 模块头第三段整段替换（原文写着 "there is deliberately no runtime bitrate change in this plan"）:

```rust
//! The bitrate is read once by the MFT at construction
//! (`CODECAPI_AVEncCommonMeanBitRate` in [`MfEncoder::new`]). At runtime the
//! [`Encoder`] trait can *ask* for a new target
//! ([`Encoder::set_bitrate_kbps`], which this MFT accepts and silently
//! ignores - measured) or rebuild the encoder in place at the new target
//! ([`Encoder::rebuild_at`]); the rate-control mode is a construction-time
//! choice ([`MfEncoder::with_rate_control`]).
```

- 导入三处：Direct3D11 的 `ID3D11DeviceContext` 删掉（`context` 字段被 `gpu: Gpu` 取代）；MediaFoundation 加 `eAVEncCommonRateControlMode_UnconstrainedVBR`；`yq_core::platform` 加 `RateControl`:

```rust
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
```

```rust
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR,
    eAVEncCommonRateControlMode_UnconstrainedVBR,
};
```

```rust
use yq_core::platform::{CapturedFrame, EncodedBytes, Encoder, PlatformError, RateControl};
```

- 结构体：`bitrate_kbps` 之后加 `gop`、`rate_control`、`gpu: Gpu`（原来的 `context: ID3D11DeviceContext` 字段删掉），`poisoned` 之后加 `force_next_keyframe`；整块替换:

```rust
pub struct MfEncoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    /// GOP size the encoder was constructed with; kept so [`Encoder::rebuild_at`]
    /// can reconstruct an identical encoder at a new bitrate.
    gop: u32,
    /// Rate-control mode the encoder was constructed with; kept for
    /// [`Encoder::rebuild_at`].
    rate_control: RateControl,
    /// The render GPU this encoder runs on; kept for [`Encoder::rebuild_at`]
    /// (a rebuild constructs a fresh MFT on the same device).
    gpu: Gpu,
    converter: ColorConverter,
    nv12_pool: [ID3D11Texture2D; NV12_POOL_SIZE],
    nv12_slot: usize,
    // Held (not read) to keep the D3D device manager and the negotiated
    // output media type alive for the encoder's lifetime.
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    #[allow(dead_code)]
    output_type: IMFMediaType,
    codec_api: Option<ICodecAPI>,
    frame_ticks: i64,
    sample_time: i64,
    /// Count of outputs produced so far; the fallback identity for
    /// [`EncodedFrame::frame_no`] when the MFT echoes no timestamp.
    output_seq: u64,
    /// Frames already pulled out of the MFT but not yet returned to the
    /// caller; served before new output so none is ever lost.
    pending: VecDeque<EncodedFrame>,
    need_input: bool,
    have_output: bool,
    drain_complete: bool,
    drain_started: bool,
    mft_provides_output_samples: bool,
    output_cb_size: u32,
    /// Set once the input/output pairing broke (see the module header's
    /// poisoning paragraph): the reason is named in every later error. Never
    /// cleared — the misalignment is not recoverable mid-stream.
    poisoned: Option<String>,
    /// Set by [`Encoder::rebuild_at`]: the first submission of the fresh
    /// stream forces a keyframe so the receiver can resynchronize.
    force_next_keyframe: bool,
}
```

- 函数头整块替换（从 `new` 的文档到 `with_rate_control` 的 `init_mf();`——`new` 变成一行委托，主体原样搬进 `with_rate_control`）:

```rust
    /// Activates the first hardware encoder of `codec` on the render GPU's
    /// adapter and configures it: D3D11-aware, async-unlocked, CBR at
    /// `bitrate_kbps`, no B-frames, low-latency, GOP as requested. The
    /// bitrate is read by the MFT at construction only; mid-stream, callers
    /// can ask through [`Encoder::set_bitrate_kbps`] (this MFT ignores the
    /// request - measured) or rebuild through [`Encoder::rebuild_at`]. The
    /// nominal cadence is 60 fps (the MFT only needs monotonic timestamps).
    pub fn new(
        gpu: &Gpu,
        codec: Codec,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
    ) -> Result<Self, PlatformError> {
        Self::with_rate_control(
            gpu,
            codec,
            width,
            height,
            bitrate_kbps,
            gop,
            RateControl::Cbr,
        )
    }

    /// Like [`MfEncoder::new`], but picks the rate-control mode; see
    /// [`RateControl`] for what each mode does on this hardware (padding
    /// budget vs no padding, and neither holds rich content to the
    /// bitrate). Everything else - the knobs, their order, low latency,
    /// the 60 fps cadence - is identical, and [`MfEncoder::new`] is exactly
    /// this function with `RateControl::Cbr`.
    pub fn with_rate_control(
        gpu: &Gpu,
        codec: Codec,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
        rate_control: RateControl,
    ) -> Result<Self, PlatformError> {
        init_mf();
```

- 码控旋钮块整块替换（模式按 `rate_control` 选，其余旋钮与顺序不动；`new` 的行为因此逐字节不变）:

```rust
            // Rate control and latency knobs. The MFT reads the bitrate and
            // the rate-control mode once, here, before streaming starts;
            // runtime SetValue calls on the same knobs are accepted but
            // ignored (measured), which is why [`Encoder::rebuild_at`]
            // constructs a fresh MFT instead.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                let (rc_mode, rc_mode_what) = match rate_control {
                    RateControl::Cbr => (eAVEncCommonRateControlMode_CBR, "CBR rate control"),
                    RateControl::UnconstrainedVbr => (
                        eAVEncCommonRateControlMode_UnconstrainedVBR,
                        "UnconstrainedVBR rate control",
                    ),
                };
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonRateControlMode,
                    rc_mode.0 as u32,
                    rc_mode_what,
                );
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    bitrate_kbps * 1000,
                    "mean bitrate",
                );
                codec_set_ui4(api, &CODECAPI_AVEncMPVGOPSize, gop, "GOP size");
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    0,
                    "no B-frames",
                );
                codec_set_bool(api, &CODECAPI_AVLowLatencyMode, true, "low latency mode");
            }
```

- 构造字面量整块替换（`context: gpu.context.clone()` 换成 `gpu: gpu.clone()`，加 `gop`、`rate_control`、`force_next_keyframe: false`）:

```rust
            Ok(Self {
                transform,
                events,
                codec,
                width,
                height,
                bitrate_kbps,
                gop,
                rate_control,
                gpu: gpu.clone(),
                converter,
                nv12_pool,
                nv12_slot: 0,
                device_manager,
                output_type,
                codec_api,
                frame_ticks: 10_000_000i64 / 60,
                sample_time: 0,
                output_seq: 0,
                pending: VecDeque::new(),
                need_input: false,
                have_output: false,
                drain_complete: false,
                drain_started: false,
                mft_provides_output_samples,
                output_cb_size: stream_info.cbSize,
                poisoned: None,
                force_next_keyframe: false,
            })
        }
    }
```

- `encode_nv12` 与 `submit` **两处同改**：入口把"要不要强制关键帧"合成一个 `force`（请求的或 `rebuild_at` 留下的标记），等到 `METransformNeedInput`、提交之前清标记并按需 `SetValue`。第一处（`encode_nv12` 入口）:

```rust
        // This is a public entry point too: it must work on a pipeline thread
        // that never ran init_mf, so join the MTA before touching COM.
        ensure_mta();
        let force = force_keyframe || self.force_next_keyframe;
        let deadline = Instant::now() + Duration::from_secs(2);
```

  等待循环结束后、`ProcessInput` 之前（`encode_nv12` 与 `submit` 的这两段文本相同）:

```rust
        self.need_input = false;
        self.force_next_keyframe = false;
        if force && let Some(api) = &self.codec_api {
            codec_set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1, "force keyframe");
        }
```

- `Encoder::encode` 里两处 `self.context` 改成 `self.gpu.context`（字段挪进了 `Gpu`）:

```rust
        // Capture delivers BGRA: convert to the encoder's NV12 (scaling the
        // full source onto the encode resolution on the way).
        self.converter
            .bgra_to_nv12(&self.gpu.context, bgra, &nv12, w, h)?;
        // The encode timestamp must reflect finished GPU work, so wait for
        // the conversion before entering the MFT path; encode_done_ns below
        // is only taken after this wait.
        gpu_flush_and_wait(&self.gpu.context)?;
```

- `impl Encoder for MfEncoder` 的 `encode` 之后追加两个 trait 方法（文档注释带测量，调用方靠 `Ok(false)` 决定重建）:

```rust
    /// Asks the running MFT for a new target bitrate and returns
    /// `Ok(false)`: the write goes through the same
    /// `CODECAPI_AVEncCommonMeanBitRate` SetValue the construction uses and
    /// is *accepted but ignored* on the reference machine's Intel MFTs -
    /// measured (plan C probe) at 16-20 µs per call, returning Ok, readable
    /// back, with the output byte-identical in every order, rate-control
    /// mode and with/without an IDR in between, on H.264 ("Intel® Quick
    /// Sync Video H.264 Encoder MF") and HEVC ("Intel® Hardware H265
    /// Encoder MF") alike. `self.bitrate_kbps` therefore keeps the
    /// construction value (the MFT still honours it on output-type
    /// renegotiation), and the `false` return tells the caller to fall back
    /// to [`Encoder::rebuild_at`].
    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<bool, PlatformError> {
        let Some(api) = &self.codec_api else {
            return Err(PlatformError::Other(
                "encoder has no codec API: the bitrate cannot be changed".into(),
            ));
        };
        codec_set_ui4(
            api,
            &CODECAPI_AVEncCommonMeanBitRate,
            bitrate_kbps * 1000,
            "mean bitrate (runtime request, expected to be ignored)",
        );
        Ok(false)
    }

    /// Drops the MFT and constructs a fresh one at `bitrate_kbps`, keeping
    /// codec, resolution, GOP and rate-control mode, on the same GPU device
    /// (measured cost on the reference machine: ~210 ms cold, ~102-114 ms
    /// warm). The first frame of the fresh stream is a keyframe (measured,
    /// and additionally forced here through
    /// `CODECAPI_AVEncVideoForceKeyFrame` so the contract holds without
    /// relying on the MFT's stream-start behaviour). Frames the old MFT
    /// still had queued are dropped with it, and a poisoned encoder is
    /// replaced like any other - nothing touches the broken MFT on the way,
    /// so this is also the "restart the stream" recovery path the poisoning
    /// contract names.
    fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
        let rebuilt = Self::with_rate_control(
            &self.gpu,
            self.codec,
            self.width,
            self.height,
            bitrate_kbps,
            self.gop,
            self.rate_control,
        )?;
        *self = rebuilt;
        self.force_next_keyframe = true;
        Ok(())
    }
}
```

- [ ] **Step 5: 验证：先静态，再一条一条跑 GPU 测试**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo check -p yq-core -p yq-platform-windows --all-targets -j 6`
Expected: 通过；`tests/encode.rs` 一行不用改（默认实现让它照旧编译），1200–36000 kbps 的带宽原样。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo clippy -p yq-core -p yq-platform-windows --all-targets -j 6 -- -D warnings`
Expected: 零警告。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo fmt --all --check`
Expected: 干净。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6`
Expected: 全过，含三条新单元测试 `platform::tests::the_default_encoder_does_not_follow_a_bitrate_request`、`platform::tests::the_default_encoder_cannot_be_rebuilt`、`testutil::tests::the_fake_encoder_follows_bitrate_requests_and_rebuilds`，以及全部 FakeEncoder 管线测试（默认实现与覆写不改变既有行为）。

GPU 测试逐条跑（本机 Intel Arc 130T，H.264 MFT "Intel® Quick Sync Video H.264 Encoder MF"；数字为两次独立运行的实测值，两次一致）:

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test encoder_rate set_bitrate_kbps_is_accepted_but_not_followed -j 6 -- --ignored --nocapture`
Expected: 通过。打印 switched 段非关键帧平均 **16665 B**（构造预算 16666，请求的 2000 kbps 预算应为 4166）；断言带 16300..=17000。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test encoder_rate rebuild_at_moves_the_padding_budget_and_starts_on_a_keyframe -j 6 -- --ignored --nocapture`
Expected: 通过。打印 "first frame after rebuild_at(2000): keyframe, **780 B**"，重建后新流最后一个完整 GOP 的非关键帧平均 **4106 B**（新预算 4166；断言带 3950..=4400——远处的 16666 B 是重建前旧预算，一混进来就出带）。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test encoder_rate unconstrained_vbr_pads_nothing_at_either_bitrate -j 6 -- --ignored --nocapture`
Expected: 通过。8000 kbps 构造非关键帧平均 **455 B**（断言带 100..=900），2000 kbps 构造 **309 B**（断言带 100..=700）；CBR 预算本应分别是 16666/4166 B。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test encoder_rate rich_content_is_not_held_to_the_bitrate_in_either_mode -j 6 -- --ignored --nocapture`
Expected: 通过。rich 源在 2000 kbps 构造下 Cbr 实测 **9.106 Mbit/s**、UnconstrainedVbr **9.123 Mbit/s**（断言 ≥7.5，即目标的 3.75 倍）。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test encoder_rate new_and_with_rate_control_cbr_produce_identical_output -j 6 -- --ignored --nocapture`
Expected: 通过。同一个 120 帧朴素序列经 `MfEncoder::new` 与 `with_rate_control(RateControl::Cbr)` 的输出**逐字节相同**（帧号、关键帧旗标、全部字节；硬件是确定性的，两次运行亦然）。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-core/src/platform.rs crates/yq-core/src/testutil.rs crates/yq-platform-windows/src/encoder.rs crates/yq-platform-windows/tests/encoder_rate.rs
git commit -m "feat(encoder): bitrate becomes a runtime request - ask, rebuild, rate-control mode"
```

---

### Task 2: 2% 丢包下的全链验证与计数

弱网出口条件（设计 314：进程内 2% 丢包下不出现跨帧阻塞）在本任务第一次有数字：假平台经 Task 1 的损伤链路跑通全链，量出迟到作废与按需关键帧的第一份分布，这些数字需要的计数进发送端快照。"跨帧阻塞"按全局约束的操作性定义：一帧迟到被作废后不挡住后面的帧——每个被作废的帧之后一个上界内必有解码帧，整段运行里相邻两次上屏的最长间隔不超过这个上界；上界暂定 1 秒。本任务先量、再按量测值钉界限，量出来的事实是：CUBIC 在丢包链路上的慢启动超调会在运行早期造成一次 0.4-1.8 s 的长间隔（下一次上屏的序号 41-116；十六次 release 运行里这些超调都在前两秒内结束，其中六次超过暂定的 1 秒），第十七次运行更是在"在等关键帧"的状态里停了 6 秒以上没有恢复。在这条负载下，CUBIC 守不住任何低于停顿时长的固定界限，所以测试把界限钉在 10 秒、当"管线没有死"的哨兵用；真正的交付物是每次运行打印的间隔分布（p50 ~15 ms、p99 ~100-400 ms、偶发的启动超调 0.4-1.8 s、以及那次 6 秒的停顿），交结果文档，门禁等 Task 8 在有自适应（Task 7）之后按守得住的数值钉。帧大小也是量出来定的：16 KiB × 60 fps（约 8 Mbit/s）会灌满 CUBIC，发送队列深过一个帧时限，几乎每帧都迟到（量测值 decoded 0-2）；出口条件要的是"帧还在继续解码"，所以 loss2 上的负载取 4 KiB（约 4 个 QUIC 包、约 2 Mbit/s，约为链路容量的一半），2 Mbit/s 限速那条取 8 KiB——16 KiB 下发送端的写任务要么连吃 30 次写失败收工、要么停在流控上（量测值），"发送端还活着"那条断言就失去意义。testutil 不用加任何东西：`FrameTrace.submitted_ns` 给了每次上屏的时刻，`ReceiverSnapshot` 给了在等关键帧的标志。

**Files:**
- Modify: `crates/yq-core/src/media/send.rs`、`crates/yq-core/src/transport/controlled.rs`、`crates/yq-platform-windows/tests/in_process_loop.rs`
- Create: `crates/yq-core/tests/impaired_stream.rs`

**Interfaces:**
- Consumes: Task 1 的 `yq_core::testutil::connected_pair_on(profile) -> (Arc<ControlledSession>, Arc<ControllerSession>, Arc<ImpairNetwork>)` 与 `yq_core::transport::impair::{Profile, ImpairNetwork, LinkStats}`（`Profile::CLEAN`、`Profile::m4(seed)`、`Profile::capped(mbps, seed)`，字段 `loss`、`delay`、`jitter`、`rate_bps`、`buffer_bytes`、`seed`、`correlated_jitter`，`ImpairNetwork::{blackout(for_time), stats()}`）；假平台 `FakeCapture::new(w, h) -> (FakeCapture, FakeCaptureControl)`（`push_frame()`、`polls()`）、`FakeEncoder { delay, frame_bytes }`、`FakeDecoder { delay }`、`FakePresenter::default()`；iroh 1.7 的 `Connection::paths()` 与 `Path::{is_selected, rtt}`（`rtt()` 返回 `Duration`；计划 B 的 Task 7 已在主控端 `ControllerSession::connection_info()` 里读过这一组，这里是同一组 API 在被控端会话上的对应物）；`tokio::sync::broadcast`（在控制流上另开一路订阅数请求）；`yq_core::stats::Samples`（间隔分布的百分位）。
- Produces:
  - `SenderSnapshot` 加 `pub keyframe_requests: u64`（`Default` 里 0，统计任务每 100 ms 从 `Pipeline.keyframe_requests` 填充；`Pipeline` 加 `keyframe_requests: AtomicU64`，keyframe_task 每次写入 `force_key_from` 时 +1）。
  - `impl ControlledSession { pub fn rtt(&self) -> Option<Duration> }`：所选路径的往返时间，握手完成前与连接结束后是 `None`。
  - `crates/yq-core/tests/impaired_stream.rs`：四条测试，每条打印 captured、sent、decoded、late、dropped_stale、keyframe_requests 与上屏间隔的 p50/p99/longest。
  - `crates/yq-platform-windows/tests/in_process_loop.rs` 加 `in_process_loop_survives_two_percent_loss`（release、ignored；未验证，见 Step 3 的说明）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/impaired_stream.rs`（新文件，全文件如下）。此刻它读的 `keyframe_requests` 与 `rtt()` 都还不存在，Step 2 应当编译失败。文件头的注释写明了它与计划 B 的两处交界：`connected_pair` 已被计划 B 改成 `connected_pair_with_permission`（`connected_pair_on` 是 Task 1 自己的构造器，签名不受影响）；`ReceiverSnapshot` 这里是计划 B 的 Task 7 加过四个分环延迟字段之后的样子，本文件只读 `report` 与 `awaiting_keyframe`，两者不变。

```rust
//! The full pipeline over the impaired link: the fake platform streams
//! through `connected_pair_on`, and the numbers behind plan C's exit
//! criterion (no cross-frame blocking under 2 % loss) come out of the
//! snapshots and the traces.
//!
//! The provisional definition of cross-frame blocking: after a frame is
//! abandoned as late, it never holds later frames back — every abandoned
//! frame is followed by a decoded frame within a bound (the 60 ms frame
//! deadline + one STOP round trip + one keyframe round trip, with margin),
//! and the longest gap between two consecutive presentations in a run
//! stays under that bound. The bound starts at 1 s; this file measures the
//! distribution, the bench task tightens it into a gate.
//!
//! Counts assert in every build. The timing bounds (frames after the first
//! second, the gap bound, the recovery window) assert only in release: a
//! debug build runs the pipeline an order of magnitude slower and would
//! measure the machine's scheduling, not the pipeline (R47).
//!
//! Plan B note: by the time this task runs, plan B has turned
//! `connected_pair` into `connected_pair_with_permission` in `testutil`;
//! `connected_pair_on` below is Task 1's own constructor and its signature
//! is unaffected. `ReceiverSnapshot` here is what plan B's Task 7 left
//! behind, with its four new per-stage fields; the `report` and
//! `awaiting_keyframe` this file reads are unchanged.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use yq_core::clock::monotonic_ns;
use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::protocol::{ControlMessage, ReceiverReport};
use yq_core::stats::Samples;
use yq_core::testutil::*;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::impair::{ImpairNetwork, Profile};

/// One encoded frame of the fake source over the lossy networks: about four
/// QUIC packets, so a single lost packet breaks a frame. Sixty of these per
/// second offer about 2 Mbit/s — half of what the link carries under CUBIC
/// at 2 % loss (measured: about 4.4 Mbit/s of frame data) — so the sender's
/// queue stays shorter than the 60 ms frame deadline and what makes a frame
/// late is a lost packet's retransmission, not a saturated link. At 16 KiB
/// per frame the offered 7.9 Mbit/s saturate CUBIC instead: the send queue
/// grows past one deadline and nearly every frame is abandoned late
/// (measured); that overload is (d)'s on purpose.
const FRAME_BYTES: usize = 4 * 1024;

/// (d)'s source: 8 KiB frames, about 4 Mbit/s offered against the 2 Mbit/s
/// cap. A frame is about 33 ms of wire time, so frames still complete —
/// what the cap makes late are the frames whose packet the full buffer
/// dropped (a retransmission puts them past the 60 ms deadline). At 16 KiB
/// per frame the whole source is late by construction (one frame alone is
/// 65 ms of wire) and the sender's writer gives up or parks on flow
/// control — measured, and useless as a survival test.
const CAPPED_FRAME_BYTES: usize = 8 * 1024;

/// Frames pushed per run, at 60 fps.
const FRAMES: u64 = 300;

/// Frames pushed over the M4 network, at 60 fps.
const M4_FRAMES: u64 = 150;

/// The presentation gap this file guards. Plan C's provisional bound is
/// 1 s, and the first measurements on this machine do not hold it under
/// CUBIC: across seventeen release runs the longest gap lay between
/// 0.15 s and 1.8 s in sixteen of them (one slow-start overshoot early in
/// the run, always shedding inside the first two seconds), and one run sat
/// in the wait-for-a-keyframe state past the 6 s liveness poll. No fixed
/// bound below the stall length holds under CUBIC at this load, so the
/// guard here is a stall sentinel, not the exit criterion: the printed
/// distribution is the deliverable, and Task 8's gate pins what holds
/// once the sender adapts (its Task 7).
const GAP_BOUND_NS: u64 = 10_000_000_000;

/// How long a liveness poll may wait for a recovery before it gives up
/// and fails. Release asserts the blackout recovery bound itself (3 s);
/// this window only tells a dead pipeline from a slow one, in both
/// builds.
const LIVENESS_WINDOW: Duration = Duration::from_secs(30);

/// The exit criterion's network: 2 % packet loss, a 30 ms round trip, no
/// jitter.
fn loss2() -> Profile {
    Profile {
        loss: 0.02,
        delay: Duration::from_millis(15),
        jitter: Duration::ZERO,
        ..Profile::CLEAN
    }
}

/// The whole fake platform over one impaired link: the capture control,
/// both pipelines, the controlled session (for subscriptions and `rtt`),
/// and a snapshot handle cloned out for samplers.
struct Stream {
    remote: Arc<ControlledSession>,
    control: FakeCaptureControl,
    sender: SenderHandle,
    receiver: ReceiverHandle,
    snap: tokio::sync::watch::Receiver<ReceiverSnapshot>,
}

async fn stream_on(profile: Profile, frame_bytes: usize) -> (Stream, Arc<ImpairNetwork>) {
    let (remote, session, network) = connected_pair_on(profile).await;
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::ZERO;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        Arc::clone(&remote),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes,
        },
        SenderConfig::default(),
    )
    .unwrap();
    let snap = receiver.snapshot.clone();
    (
        Stream {
            remote,
            control,
            sender,
            receiver,
            snap,
        },
        network,
    )
}

/// Pushes `count` frames, each into its 16 ms slot on `start`'s absolute
/// timeline: a plain sleep lands one system tick late per frame; against
/// the absolute slot the average stays 60 fps.
async fn push_at_60_fps(
    control: &FakeCaptureControl,
    start: tokio::time::Instant,
    from: u64,
    count: u64,
) {
    for i in from..from + count {
        control.push_frame();
        tokio::time::sleep_until(start + Duration::from_millis(16) * (i as u32 + 1)).await;
    }
}

/// One measured run: `count` frames at 60 fps, a 500 ms drain for the
/// frames in flight, then the counters and the traces, printed. Returns
/// the counters and the longest presentation gap (`None` when fewer than
/// two frames were presented); the traces are drained once, here.
async fn measure(
    stream: &Stream,
    count: u64,
    label: &str,
) -> (ReceiverReport, SenderSnapshot, Option<u64>) {
    let start = tokio::time::Instant::now();
    push_at_60_fps(&stream.control, start, 0, count).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let report = stream.snap.borrow().report.clone();
    let sender_snap = stream.sender.snapshot.borrow().clone();
    let traces = stream.receiver.drain_traces();
    let gaps = presentation_gaps(&traces);
    print_run(label, count, &sender_snap, &report, &gaps);
    (report, sender_snap, gaps.iter().max().copied())
}

/// Asserts the gap bound on the longest presentation gap. Release only:
/// a debug build runs the pipeline an order of magnitude slower and the
/// bound there would measure the machine's scheduling, not the pipeline
/// (R47); debug prints the number instead.
#[cfg(not(debug_assertions))]
fn assert_gap_bound(longest: Option<u64>) {
    if let Some(longest) = longest {
        assert!(
            longest < GAP_BOUND_NS,
            "longest presentation gap {longest} ns reaches the bound"
        );
    }
}

#[cfg(debug_assertions)]
fn assert_gap_bound(_longest: Option<u64>) {}

/// The gaps (ns) between consecutive presentations, in submission order.
fn presentation_gaps(traces: &[FrameTrace]) -> Vec<u64> {
    let mut times: Vec<u64> = traces.iter().map(|t| t.submitted_ns).collect();
    times.sort_unstable();
    times.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

/// p50/p99/longest of the gaps, in milliseconds, through the crate's
/// `Samples` (0.0 when fewer than two frames were presented).
fn gap_summary(gaps_ns: &[u64]) -> (f64, f64, f64) {
    let mut samples = Samples::new();
    for gap in gaps_ns {
        samples.push(*gap as f64);
    }
    let ms = |value: Option<f64>| value.unwrap_or(0.0) / 1e6;
    (
        ms(samples.percentile(50.0)),
        ms(samples.percentile(99.0)),
        ms(samples.max()),
    )
}

/// Prints one run's numbers: both snapshots' counters and the gap
/// distribution this file measures.
fn print_run(
    label: &str,
    captured: u64,
    sender: &SenderSnapshot,
    report: &ReceiverReport,
    gaps_ns: &[u64],
) {
    let (p50, p99, longest) = gap_summary(gaps_ns);
    let sent = sender.last_seq_sent + 1;
    println!(
        "{label}: captured {captured}, sent {sent}, decoded {}, late {}, dropped_stale {}, keyframe_requests {}; gaps ms p50 {p50:.1} p99 {p99:.1} longest {longest:.1} (bound {})",
        report.decoded,
        report.late,
        report.dropped_stale,
        sender.keyframe_requests,
        GAP_BOUND_NS / 1_000_000,
    );
}

/// Stops both pipelines and waits, bounded, for them to end.
async fn stop_and_join(sender: SenderHandle, receiver: ReceiverHandle) {
    sender.stop();
    receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        sender.join().await.unwrap();
        receiver.join().await.unwrap();
    })
    .await;
    assert!(stopped.is_ok(), "the pipelines did not stop within 10 s");
}

/// (a) 300 frames at 60 fps over 2 % loss: frames keep decoding after the
/// first second, no presentation gap reaches the bound, and every wait
/// for a keyframe is followed by a presentation within it. The same numbers
/// are then measured over the M4 network, the design's reference weak
/// network (2 % loss, ± 30 ms of jitter); there the counts and the printed
/// distribution are the deliverable, the exit criterion itself is defined
/// on the jitter-free loss2 above.
#[tokio::test]
async fn two_percent_loss_never_blocks_later_frames() {
    let (stream, _network) = stream_on(loss2(), FRAME_BYTES).await;
    let run_started_ns = monotonic_ns();

    // Sampling between pushes: when the snapshot's `awaiting_keyframe` flag
    // turns on, the receiver waits for a keyframe — record when it began.
    // Seeded `true`: the startup wait for the very first keyframe is not an
    // abandonment.
    let mut was_awaiting = true;
    let mut awaiting_begins: Vec<u64> = Vec::new();
    let start = tokio::time::Instant::now();
    for i in 0..FRAMES {
        stream.control.push_frame();
        let awaiting = stream.snap.borrow().awaiting_keyframe;
        if awaiting && !was_awaiting {
            awaiting_begins.push(monotonic_ns());
        }
        was_awaiting = awaiting;
        tokio::time::sleep_until(start + Duration::from_millis(16) * (i as u32 + 1)).await;
    }
    // The last pushes' recoveries land after the loop: wait, bounded, for
    // the receiver to leave the wait-for-a-keyframe state before the
    // counters are read. A run that never settles fails here — that is the
    // finding the exit criterion talks about.
    let settled = tokio::time::timeout(LIVENESS_WINDOW, async {
        loop {
            if !stream.snap.borrow().awaiting_keyframe {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "the receiver never left its keyframe wait: {:?}",
        stream.snap.borrow().report
    );
    tokio::time::sleep(Duration::from_millis(500)).await;

    let report = stream.snap.borrow().report.clone();
    let sender_snap = stream.sender.snapshot.borrow().clone();
    let traces = stream.receiver.drain_traces();
    let gaps = presentation_gaps(&traces);
    print_run("loss2 300 frames", FRAMES, &sender_snap, &report, &gaps);
    println!(
        "loss2: {} waits for a keyframe sampled; rtt on the selected path {:?}",
        awaiting_begins.len(),
        stream.remote.rtt()
    );
    // The long gaps, for the results document: when they end, and what seq
    // broke the gap.
    let mut by_time: Vec<&FrameTrace> = traces.iter().collect();
    by_time.sort_unstable_by_key(|t| t.submitted_ns);
    for pair in by_time.windows(2) {
        let gap = pair[1].submitted_ns - pair[0].submitted_ns;
        if gap > 300_000_000 {
            println!(
                "loss2: gap {} ms ends {} ms into the run, next presented seq {}",
                gap / 1_000_000,
                (pair[1].submitted_ns - run_started_ns) / 1_000_000,
                pair[1].seq,
            );
        }
    }

    // Any build: frames crossed and the counters moved. Presentation order
    // is not asserted here: under loss, a frame whose packet needed a
    // retransmission completes after a newer one and both present — the
    // loopback test owns the order invariant on a clean link.
    assert!(!traces.is_empty(), "no frame was presented");
    assert!(report.decoded > 0, "nothing decoded: {report:?}");
    assert!(
        report.late > 0,
        "2 % loss over {FRAMES} frames never made a late frame: {report:?}"
    );
    assert!(
        sender_snap.keyframe_requests >= 1,
        "the receiver saw {} late frames but the sender counted no request",
        report.late
    );
    assert!(
        stream.remote.rtt().is_some(),
        "the selected path has no measured rtt"
    );
    // Every wait for a keyframe was followed by a presentation (that a
    // presentation follows is a count; how fast is release-only below).
    for begin in &awaiting_begins {
        assert!(
            traces.iter().any(|t| t.submitted_ns >= *begin),
            "a wait that began at {begin} was never followed by a presentation"
        );
    }

    #[cfg(not(debug_assertions))]
    {
        // Frames keep decoding after the first second.
        let after = traces
            .iter()
            .filter(|t| t.submitted_ns >= run_started_ns + 1_000_000_000)
            .count();
        println!("loss2: {after} frames presented after the first second");
        // Measured 155-200 in release; 100 covers the worst run.
        assert!(
            after >= 100,
            "only {after} frames presented after the first second"
        );
        // The bound: no gap between consecutive presentations reaches it.
        let longest = gaps.iter().max().copied().unwrap_or(0);
        assert!(
            longest < GAP_BOUND_NS,
            "longest presentation gap {longest} ns reaches the bound"
        );
        // And every wait for a keyframe ended within it.
        for begin in &awaiting_begins {
            let next = traces
                .iter()
                .find(|t| t.submitted_ns >= *begin)
                .map(|t| t.submitted_ns)
                .expect("checked above: a presentation follows");
            assert!(
                next - begin < GAP_BOUND_NS,
                "a wait begun at {begin} held the stream for {} ms",
                (next - begin) / 1_000_000
            );
        }
    }
    stop_and_join(stream.sender, stream.receiver).await;

    // The same numbers over the M4 network.
    let (stream, _network) = stream_on(Profile::m4(7), FRAME_BYTES).await;
    let (m4_report, m4_sender, _longest) = measure(&stream, M4_FRAMES, "m4(7) 150 frames").await;
    println!("m4(7): rtt on the selected path {:?}", stream.remote.rtt());
    assert!(
        m4_report.late > 0,
        "M4's jitter never made a late frame: {m4_report:?}"
    );
    assert!(
        m4_sender.keyframe_requests >= 1,
        "the receiver lost sync on M4 but the sender counted no request"
    );
    assert!(m4_sender.running, "the sender did not survive M4");
    stop_and_join(stream.sender, stream.receiver).await;
}

/// (b) Under 2 % loss the receiver asks for keyframes when it loses sync,
/// and the sender's counter agrees with the control stream: it equals the
/// number of requests that crossed, is at least 1, and stays within the
/// receiver's request floor (at most one per 50 ms after its first).
#[tokio::test]
async fn keyframe_requests_are_counted() {
    let (stream, _network) = stream_on(loss2(), FRAME_BYTES).await;

    // The receiver's report task is the only sender of `KeyframeRequest`;
    // count what crosses the control stream, beside what the keyframe task
    // counts.
    let wire_requests = Arc::new(AtomicU64::new(0));
    let wire_lagged = Arc::new(AtomicU64::new(0));
    {
        let (wire, lagged) = (Arc::clone(&wire_requests), Arc::clone(&wire_lagged));
        let mut messages = stream.remote.subscribe_control();
        tokio::spawn(async move {
            loop {
                match messages.recv().await {
                    Ok(ControlMessage::KeyframeRequest { .. }) => {
                        wire.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                        lagged.fetch_add(missed, Ordering::Relaxed);
                    }
                    Err(_) => return,
                }
            }
        });
    }

    let started = tokio::time::Instant::now();
    push_at_60_fps(&stream.control, started, 0, FRAMES).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let report = stream.snap.borrow().report.clone();
    let run = started.elapsed();

    // Stop the receiver first: no request can follow. 300 ms let the last
    // one cross the link and reach the stats task's next refresh.
    stream.receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), stream.receiver.join()).await;
    assert!(stopped.is_ok(), "the receiver did not stop within 10 s");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let sender_snap = stream.sender.snapshot.borrow().clone();
    let wire = wire_requests.load(Ordering::Relaxed);
    let lagged = wire_lagged.load(Ordering::Relaxed);
    println!(
        "loss2 300 frames, counted: late {}, awaiting at the end {}, keyframe_requests {}, on the wire {}, run {run:?}",
        report.late,
        stream.snap.borrow().awaiting_keyframe,
        sender_snap.keyframe_requests,
        wire,
    );

    assert_eq!(lagged, 0, "the wire counter fell behind the broadcast");
    assert_eq!(
        sender_snap.keyframe_requests, wire,
        "the counter disagrees with what crossed the control stream"
    );
    assert!(
        report.late > 0,
        "2 % loss over {FRAMES} frames never made a late frame: {report:?}"
    );
    assert!(
        sender_snap.keyframe_requests >= 1,
        "the receiver lost sync (late = {}) but the sender counted no request",
        report.late
    );
    // The receiver asks at most once per 50 ms (its request floor) after
    // its first request: the total cannot exceed this over the run.
    let bound = 1 + run.as_millis() / 50;
    assert!(
        sender_snap.keyframe_requests as u128 <= bound,
        "{} requests exceed the receiver's floor bound of {bound}",
        sender_snap.keyframe_requests
    );

    stream.sender.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), stream.sender.join()).await;
    assert!(stopped.is_ok(), "the sender did not stop within 10 s");
}

/// (c) A 300 ms blackout mid-stream: frames decode again after the link
/// comes back, within the recovery bound, and the sender never stopped.
#[tokio::test]
async fn a_blackout_recovers_without_restarting() {
    let (stream, network) = stream_on(loss2(), FRAME_BYTES).await;
    let start = tokio::time::Instant::now();

    push_at_60_fps(&stream.control, start, 0, 90).await;
    network.blackout(Duration::from_millis(300));
    // Frames pushed into the window are lost; stream through it.
    push_at_60_fps(&stream.control, start, 90, 20).await;

    // The window is over: decoded must climb again. The watcher runs beside
    // the remaining pushes.
    let decoded_before = stream.snap.borrow().report.decoded;
    let watch = {
        let snap = stream.snap.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            while started.elapsed() <= LIVENESS_WINDOW {
                if snap.borrow().report.decoded >= decoded_before + 5 {
                    return Some(started.elapsed());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            None
        })
    };
    push_at_60_fps(&stream.control, start, 110, FRAMES - 110).await;
    let recovered =
        match tokio::time::timeout(LIVENESS_WINDOW + Duration::from_secs(6), watch).await {
            Ok(Ok(recovered)) => recovered,
            Ok(Err(err)) => panic!("the recovery watcher panicked: {err}"),
            Err(_) => panic!("the recovery watcher hung past {LIVENESS_WINDOW:?}"),
        };
    let recovered = recovered.unwrap_or_else(|| {
        panic!(
            "no frame decoded in {LIVENESS_WINDOW:?} after the blackout: {:?}",
            stream.snap.borrow().report
        )
    });

    let stats = network.stats();
    let report = stream.snap.borrow().report.clone();
    let sender_snap = stream.sender.snapshot.borrow().clone();
    let traces = stream.receiver.drain_traces();
    let gaps = presentation_gaps(&traces);
    println!(
        "blackout: back in {recovered:?} after the window; dropped_blackout {}",
        stats.dropped_blackout
    );
    print_run(
        "loss2 300 frames with a 300 ms blackout",
        FRAMES,
        &sender_snap,
        &report,
        &gaps,
    );

    assert!(
        stats.dropped_blackout > 0,
        "the link never dropped a blackout packet: {stats:?}"
    );
    assert!(
        stream.sender.snapshot.borrow().running,
        "the sender stopped during the blackout"
    );

    // Frames decode again within the recovery bound. Measured 0.6-2.1 s
    // across seven release runs (debug up to 2.5 s): after the blackout
    // CUBIC ramps back over roughly a dozen round trips, and a loss during
    // the ramp adds one more; 3 s covers the worst observed run with
    // margin.
    #[cfg(not(debug_assertions))]
    assert!(
        recovered < Duration::from_secs(3),
        "frames took {recovered:?} after the window to decode again"
    );

    stop_and_join(stream.sender, stream.receiver).await;
}

/// (d) A 2 Mbit/s cap carrying a 8 KiB × 60 fps source (about 4 Mbit/s
/// offered): the cap's buffer overflows, a lost packet's retransmission
/// puts its frame past the 60 ms deadline, and those frames are abandoned
/// late while the rest keep decoding. The sender is still running at the
/// end and no presentation gap reaches the bound.
#[tokio::test]
async fn a_rate_cap_makes_late_frames_that_are_abandoned() {
    let (stream, _network) = stream_on(Profile::capped(2, 3), CAPPED_FRAME_BYTES).await;
    let (report, sender_snap, longest) =
        measure(&stream, FRAMES, "capped 2 Mbit/s, 300 frames").await;

    assert!(
        report.late > 0,
        "a 2 Mbit/s link against a 4 Mbit/s source made nothing late: {report:?}"
    );
    assert!(
        sender_snap.running,
        "the sender did not survive the rate cap"
    );
    assert_gap_bound(longest);
    stop_and_join(stream.sender, stream.receiver).await;
}
```

四条测试钉住的行为：(a) loss2 上 300 帧 60 fps——第一秒之后帧还在继续解码（量测 155-200 帧，钉 100）、每个"在等关键帧"的抽样之后都有上屏、最长上屏间隔不触 10 秒的哨兵界限（暂定 1 秒在 CUBIC 下量测不过，见开头的量测事实）；(b) 发送端计的请求数与控制流上实际过线的条数相等（每一轮运行都相等）、至少 1、且不超过接收端请求下限给的上界（首发之后每 50 ms 至多一条）；(c) 300 ms 断流后帧在恢复界限内重新解码（量测 0.6-2.2 s，release 钉 3 秒），发送端全程在跑；(d) 2 Mbit/s 限速对 8 KiB × 60 fps 的源（约 4 Mbit/s）：缓冲区溢出加重传把一批帧推过 60 ms 时限，它们被作废（量测 late 167-190），发送端活到收尾。计数断言任何构建都查；计时界限只在 release 查（R47）。

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test impaired_stream -j 6`
Expected: 编译失败，报 `SenderSnapshot` 没有字段 `keyframe_requests`、`ControlledSession` 没有方法 `rtt`。

- [ ] **Step 3: 实现**

`crates/yq-core/src/media/send.rs`（计划 B 没有动过这些位置；锚点全在符号名上）：

模块注释第 5 单元补一句计数：

```rust
//! 5. **keyframe task** (`tokio::spawn`): applies the controller's
//!    `KeyframeRequest { after_seq }` as `force_key_from = after_seq + 1`.
//!    Every applied request is counted in `keyframe_requests`.
```

`SenderSnapshot`（在 `keyframes` 与 `running` 之间插入新字段）：

```rust
pub struct SenderSnapshot {
    pub stats: SenderStats,
    pub last_seq_sent: u64,
    pub keyframes: u64,
    /// `KeyframeRequest`s the keyframe task applied; the receiver asks for
    /// one every time it loses sync, so this counts that.
    pub keyframe_requests: u64,
    pub running: bool,
}
```

`Default` 实现里补一行：

```rust
            last_seq_sent: 0,
            keyframes: 0,
            keyframe_requests: 0,
            running: false,
```

`Pipeline` 的字段组里补一个原子量：

```rust
    force_key_from: AtomicU64,
    keyframes: AtomicU64,
    keyframe_requests: AtomicU64,
    last_seq_sent: AtomicU64,
```

`run_sender` 的初始快照里补一行：

```rust
        last_seq_sent: 0,
        keyframes: 0,
        keyframe_requests: 0,
        running: true,
    };
```

`Pipeline` 的构造里补一行：

```rust
        force_key_from: AtomicU64::new(u64::MAX),
        keyframes: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        last_seq_sent: AtomicU64::new(0),
```

统计任务的快照刷新里填充它：

```rust
        pipeline.snapshot_tx.send_replace(SenderSnapshot {
            stats,
            last_seq_sent: pipeline.last_seq_sent.load(Ordering::Relaxed),
            keyframes: pipeline.keyframes.load(Ordering::Relaxed),
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            running: !closed && !stopping,
        });
```

keyframe_task 每次写入 `force_key_from` 时计数（注意：同一条 `KeyframeRequest` 每次送达都计一次，接收端对同一断点的重试也计入——所以 (b) 对总数只钉上界，不把它跟 late 的条数画等号）：

```rust
            Ok(ControlMessage::KeyframeRequest { after_seq }) => {
                debug!(after_seq, "the controller asked for a keyframe");
                pipeline
                    .force_key_from
                    .store(after_seq.saturating_add(1), Ordering::Relaxed);
                pipeline.keyframe_requests.fetch_add(1, Ordering::Relaxed);
            }
```

`crates/yq-core/src/transport/controlled.rs`：方法放在 `permission()` 之后。计划 B 的 Task 7 已在 `transport/controller.rs` 里读过 `paths()`，那是主控端会话；这里是被控端会话上的对应物，互不影响：

```rust
    /// The round trip time the transport measures on the selected path;
    /// `None` while there is none (the handshake is still running, or the
    /// connection has ended). Plan C's adaptation (its Task 7) reads this as
    /// one of its inputs.
    pub fn rtt(&self) -> Option<Duration> {
        self.conn
            .paths()
            .iter()
            .find(|path| path.is_selected())
            .map(|path| path.rtt())
    }
```

`crates/yq-platform-windows/tests/in_process_loop.rs`：把 `use yq_core::testutil::{FakePresenter, connected_pair, settle_clock};` 改成 `use yq_core::testutil::{FakePresenter, connected_pair, connected_pair_on, settle_clock};`，加 `use yq_core::transport::impair::Profile;`，文件末尾追加（`controlled_media` 的实参表计划 B 没有动过，照抄文件里现成的调用）：

```rust
/// The exit criterion's network (`yq-core`'s `impaired_stream.rs`): 2 %
/// packet loss, a 30 ms round trip, no jitter.
fn loss2() -> Profile {
    Profile {
        loss: 0.02,
        delay: Duration::from_millis(15),
        jitter: Duration::ZERO,
        ..Profile::CLEAN
    }
}

/// The whole media path over the impaired link: 2 % loss, a 30 ms round
/// trip. Same release numbers as the sibling test: in a debug build the
/// hardware encoder takes 35-80 ms per 1080p frame and no pipeline reaches
/// them. The gap bound is the same 10 s stall sentinel the `yq-core`
/// suite pinned: under CUBIC on a lossy link the slow-start overshoot
/// costs a 0.4-1.8 s gap early in the run and 1 s did not hold there.
///
/// 未验证：本任务的验证车道只有 `yq-core`，这条测试没有编译过、没有跑过。
/// 实现后先 `cargo test -p yq-platform-windows --test in_process_loop -j 6`
/// 证明编译并确认两条都 ignored；硬件的正式运行按本文件头的跑法、用户离开
/// 时执行。若真实桌面编码出来的码率灌满了链路导致 10 s 内到不了 100 帧，
/// 这是"源码率超出弱网链路容量"的量测发现，按发现上报，不得悄悄放宽阈值。
#[tokio::test]
#[ignore = "需要桌面会话和显卡"]
async fn in_process_loop_survives_two_percent_loss() {
    let mut anim = AnimWindow::new(320, 240).unwrap();
    let (remote, session, _link) = connected_pair_on(loss2()).await;
    settle_clock(&session).await;

    // 被控端：真实抓屏 + 硬件编码；主控端：硬件解码 + 零延迟假呈现器。
    let media = controlled_media(Codec::H264, 1920, 1080, 8000, 120, 0, false).unwrap();
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig::default(),
    )
    .unwrap();
    let (_gpu, decoder) = controller_decoder(Codec::H264, 1920, 1080).unwrap();
    let receiver = run_receiver(
        session,
        decoder,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();

    // 跑 10 秒，同兄弟测试：对着第 n 个 16 ms 时刻等待，长期平均 60 Hz。
    let start = tokio::time::Instant::now();
    let mut frame_no = 0u32;
    while start.elapsed() < Duration::from_secs(10) {
        anim.tick(frame_no);
        anim.pump_events();
        frame_no += 1;
        let next = start + Duration::from_millis(16) * frame_no;
        tokio::time::sleep_until(next).await;
    }

    let report = receiver.snapshot.borrow().report.clone();
    let sender_snap = sender.snapshot.borrow().clone();
    let traces = receiver.drain_traces();
    let mut times: Vec<u64> = traces.iter().map(|t| t.submitted_ns).collect();
    times.sort_unstable();
    let longest = times.windows(2).map(|p| p[1] - p[0]).max().unwrap_or(0);
    eprintln!(
        "in-process loop over loss2: {} ticks, {} frames presented, decoded {}, late {}, dropped_stale {}, keyframe_requests {}; longest presentation gap {:.1} ms (bound 10000)",
        frame_no,
        traces.len(),
        report.decoded,
        report.late,
        report.dropped_stale,
        sender_snap.keyframe_requests,
        longest as f64 / 1e6,
    );
    assert!(
        report.decoded >= 100,
        "only {} frames decoded in 10 s",
        report.decoded
    );
    assert!(
        longest < 10_000_000_000,
        "longest presentation gap {longest} ns reaches the stall sentinel"
    );

    // 有界收尾：请求两条管线停下并限时等待它们结束；不 unwrap 超时结果。
    receiver.stop();
    sender.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        if let Err(why) = sender.join().await {
            eprintln!("sender pipeline ended with: {why}");
        }
        if let Err(why) = receiver.join().await {
            eprintln!("receiver pipeline ended with: {why}");
        }
    })
    .await;
    assert!(stopped.is_ok(), "the pipelines did not stop within 10 s");
}
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test impaired_stream -j 6 -- --nocapture && timeout 2400 cargo test -p yq-core -j 6 && timeout 900 cargo test -p yq-platform-windows --test in_process_loop -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: 四条新测试通过（release 构建另跑一遍 `cargo test -p yq-core --release --test impaired_stream -j 6 -- --nocapture`，计时界限只在 release 里生效）；原有套件不受影响（`SenderSnapshot` 的构造都在本任务改过的地方，应用与基准只读字段）；平台 crate 的 `in_process_loop.rs` 编译通过、两条测试都标 ignored（0 运行）；clippy 零警告。测试每次打印一行计数与间隔分布，形如 `loss2 300 frames: captured 300, sent 300, decoded 189, late 52, dropped_stale 14, keyframe_requests 27; gaps ms p50 15.2 p99 172.3 longest 541.1 (bound 10000)`——这些行是结果文档的原料，原样收进 `docs/bench/` 的量测记录（Task 13）。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core crates/yq-platform-windows
git commit -m "feat(core): loss numbers for the media path, with the keyframe request counter and the controlled rtt"
```

---

### Task 5: 接收端的冻结计量与恢复计数

M4 的量（相邻两次上屏的间隔超过 max(3 × 帧间隔, 50 ms) 算一次冻结，冻结时长记整个间隔）和"跨帧阻塞"的数（整段运行里相邻两次上屏的最长间隔，上界暂定 1 秒，第一次在损伤链路上量出分布后由基准收紧钉进门禁）都落在接收端的快照上。解码线程的渲染回收（`take_rendered` 循环）喂计量器：确认了的上屏记在 `render_done_ns`；200 ms 内没有确认的帧按它的 `submitted_ns` 计（约定写在代码注释里）。计量器从第一次上屏活到管线停（第一次喂时武装）；冻结阈值跟着报告任务上一秒的 `fps` 走（1 / fps；还没有帧率时按 60 fps 的 16.7 ms）；`request_keyframes` 把它发出的每一条关键帧请求计数。注意：计划 B 已在本任务之前给 `ReceiverSnapshot` 加过另外四个字段（`capture_to_recv_p50_ns`、`decode_p50_ns`、`render_p50_ns`、`decoded_bytes_per_sec`，分环延迟与接收码率），`report_task` 里也已有 B 的解码字节折算与三个分环中位数；下面所有锚点按符号名，引用的代码块是计划 B 合入之前的形态——实施时 B 的字段与逻辑保持不动，只加这里写的东西。

**Files:**
- Modify: `crates/yq-core/src/media/recv.rs`、`crates/yq-core/src/media/mod.rs`、`crates/yq-core/tests/receiver_pipeline.rs`
- Create: `crates/yq-core/src/media/freeze.rs`

**Interfaces:**
- Consumes: `yq_core::clock::monotonic_ns`（`u64` 纳秒时间线，注入）；`Presenter::take_rendered` 的 `(submitted_ns, render_done_ns)` 对；`recv.rs` 既有的 `RENDER_CONFIRM_TIMEOUT_NS`（200 ms）与报告任务的 `fps`。计量器已在草稿工程里编译、量过（`planc-probe-facts.md` 第二节）。
- Produces（`yq_core::media::freeze`，`media/mod.rs` 加 `pub mod freeze;`）:
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct FreezeReport { pub freeze_count: u64, pub frozen_ms: u64, pub longest_freeze_ms: u64 }`——快照持的就是这个类型，装的是全会话的累计值（每个报告周期 `take()` 的读数折进去）
  - `#[derive(Debug)] pub struct FreezeMeter`：
    - `pub fn new(interval: Duration) -> Self`（下限默认 50 ms）、`pub fn with_floor(interval: Duration, floor: Duration) -> Self`
    - `pub fn set_interval(&mut self, interval: Duration)`：阈值跟流率走，下一次 `feed` 生效
    - `pub fn set_live(&mut self, live: bool)`：武装/关闭；关闭丢弃在途基线（关闭解释得了的间隔不算冻结）
    - `pub fn feed(&mut self, presentation_ns: u64)`：记一次上屏；没武装时忽略，时间戳倒退的忽略（间隔不为负）
    - `pub fn take(&mut self) -> FreezeReport`：读走本报告周期的读数并清零
    - `pub fn longest_gap_ns(&self) -> u64`：全会话相邻上屏的最长间隔，`take` 不清——"跨帧阻塞"的上界核对它，不构成冻结的间隔也记
  - 冻结 = 相邻上屏间隔 > max(3 × 帧间隔, 50 ms)，冻结时长记整个间隔；首帧之前与关闭之后不计
  - 草稿里的十一条单元测试原样搬进模块，另加一条钉住 `longest_gap_ns` 记不构成冻结的间隔、`take` 不清它
- Produces（`yq_core::media::recv`）:
  - `ReceiverSnapshot` 加四个字段：`pub freeze: FreezeReport`（累计）、`pub longest_gap_ns: u64`、`pub keyframe_requests: u64`、`pub presented: u64`（确认的上屏加超时无确认按提交计的帧）
  - `Pipeline` 加 `freeze_meter: Mutex<FreezeMeter>`、`freeze_totals: Mutex<FreezeReport>`、`presented: AtomicU64`、`keyframe_requests: AtomicU64`
  - 接线：`reclaim_rendered` 的确认分支喂 `render_done_ns`、200 ms 超时分支喂 `submitted_ns`，两处都过同一个 `feed_freeze`（计数、武装、喂）；`report_task` 每拍按 `fps` 设间隔、`take()` 折进累计，快照带累计值与 `longest_gap_ns`；`request_keyframes` 发送成功才计数

- [ ] **Step 1: 写失败的测试**

带宽为什么这么宽，先记实测（四次运行）：250 ms 的断流，上屏间隔量出 266-282 ms——间隔是"闭合断流那一帧的上屏时刻差"，含它的发送与解码延迟；350 ms 的断流量出 378-380 ms。调试构建里调度延迟有几十 ms，带宽按此放大：间隔带 [230, 700] ms、[320, 900] ms。两个坑都踩过：(1) 读快照必须插在第二次断流的静默里——断流之间的任何长等待自己就是一个上屏间隔，会被计成多余的冻结；(2) 测试的每一帧都带关键帧标志——容量 1 的槽在机器忙时有挤帧竞态，被挤掉的帧记断点、其后的 P 帧全部被跳过（实测踩过一次：一次挤帧让断流闭合帧之后的所有帧不解码、计量器再无喂入）；全是关键帧时下一帧立刻重新同步，上屏节奏不受影响。`keyframe_requests` 与广播里能看到的条数必须完全相等（实测 4-5 条）。

`crates/yq-core/tests/receiver_pipeline.rs` 末尾追加：

```rust
/// 断流在接收端计一次冻结（M4 的口径：相邻两次上屏的间隔超过阈值，冻结
/// 时长记整个间隔）：250ms 的断流报出一次冻结，之后的第二次（350ms）继续
/// 计入——计数不会停。测试里读快照必须插在第二次断流的静默中：断流之间
/// 的任何长等待本身就是一个新的上屏间隔，会被计成多余的冻结。每一帧都带
/// 关键帧标志：容量 1 的槽在机器忙时有挤帧竞态，被挤掉的帧记断点、让后面
/// 的 P 帧全部跳过——全是关键帧时下一帧立刻重新同步，上屏节奏不受影响。
/// 阈值的下限是 50ms，调试构建里发送与解码的调度延迟有几十 ms，带的宽裕
/// 量按实测（250ms 的间隔量出 266-282ms）放大。
#[tokio::test]
async fn a_stall_in_the_stream_counts_as_a_freeze() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 稳定段：约 10ms 一帧推 27 帧（实际 18-33ms 一帧），上一秒的帧率把
    // 冻结阈值压在 max(3 × 帧间隔, 50ms) 的低位；序号连续，不触发关键帧
    // 请求（挤帧竞态例外，见上）
    for seq in 0..27u64 {
        send(&remote, seq, true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 第一次断流 250ms；闭合后立刻续一小段常速流——两次断流之间不留
    // 静默，否则它自己会变成第三个间隔
    tokio::time::sleep(Duration::from_millis(250)).await;
    for seq in 27..41u64 {
        send(&remote, seq, true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 第二次断流开始；第一个冻结的折叠发生在断流 1 闭合后的第一个报告拍
    // 上，此刻必然已在快照里——在静默中段读快照，恰好看"报一次冻结"
    tokio::time::sleep(Duration::from_millis(350)).await;
    let snap = receiver.snapshot.borrow().clone();
    println!(
        "mid second stall: freeze {:?}, longest_gap {} ms, presented {}",
        snap.freeze,
        snap.longest_gap_ns / 1_000_000,
        snap.presented
    );
    assert_eq!(
        snap.freeze.freeze_count, 1,
        "exactly the 250ms stall counts: {:?}",
        snap.freeze
    );
    assert!(
        (230..=700).contains(&snap.freeze.frozen_ms),
        "the whole gap counts as frozen time: {:?}",
        snap.freeze
    );
    assert!(
        (230..=700).contains(&(snap.longest_gap_ns / 1_000_000)),
        "longest_gap_ns = {}",
        snap.longest_gap_ns
    );
    // 断流 2 闭合：计数继续到 2，最长的间隔跟着更新
    send(&remote, 41, true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let snap = receiver.snapshot.borrow().clone();
    println!(
        "after second stall closed: freeze {:?}, longest_gap {} ms, presented {}",
        snap.freeze,
        snap.longest_gap_ns / 1_000_000,
        snap.presented
    );
    assert_eq!(
        snap.freeze.freeze_count, 2,
        "the meter must keep counting after the first freeze: {:?}",
        snap.freeze
    );
    assert!(
        (320..=900).contains(&(snap.longest_gap_ns / 1_000_000)),
        "longest_gap_ns = {} must track the 350ms stall",
        snap.longest_gap_ns
    );
    assert!(
        snap.presented >= 38,
        "presented = {}, every presented frame must be counted",
        snap.presented
    );
    receiver.stop();
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}

/// 接收端把自己发出的关键帧请求计数：快照的 keyframe_requests 与控制广播
/// 里能看到的请求条数完全一致。开头无关键帧（断点 0）加上序号缺口（断点
/// 1），等待期间同点按重试节奏反复要——计数把每一条都算上。
#[tokio::test]
async fn keyframe_requests_are_counted_at_the_receiver() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再启动接收端
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, false).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    send(&remote, 1, false).await;
    send(&remote, 3, false).await; // 1→3 缺口：断点 1
    // 收 700ms：下限 50ms、同点重试 200ms，能攒出好几条请求
    tokio::time::sleep(Duration::from_millis(700)).await;
    receiver.stop();
    // 单元至多一个 POLL 周期内停工，之后不再有新的请求发出
    tokio::time::sleep(Duration::from_millis(250)).await;
    // join 会拿走句柄：先比对计数与广播，再收尾。stop 之后两边都停稳，
    // 计数与广播里看到的条数必须完全一致
    let mut seen = 0u64;
    loop {
        match requests.try_recv() {
            Ok(ControlMessage::KeyframeRequest { .. }) => seen += 1,
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    let snap = receiver.snapshot.borrow();
    println!(
        "keyframe_requests {} ({} seen on the wire)",
        snap.keyframe_requests, seen
    );
    assert!(
        snap.keyframe_requests >= 2,
        "keyframe_requests = {}, expected at least the two break points' requests",
        snap.keyframe_requests
    );
    assert_eq!(
        snap.keyframe_requests, seen,
        "the counter must equal the requests that left the receiver"
    );
    drop(snap);
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --test receiver_pipeline`
Expected: 编译失败，报 `ReceiverSnapshot` 没有 `freeze`、`longest_gap_ns`、`keyframe_requests`、`presented` 这四个字段。

- [ ] **Step 3: 实现**

- `crates/yq-core/src/media/freeze.rs`（整个文件；草稿 `scratch-pure/yq-pure/src/freeze.rs` 的内容，`FreezeMeter` 加 `longest_gap_ns` 的跟踪与 `longest_gap_ns()`）:

```rust
//! Freeze accounting from presentation timestamps: how long the picture
//! stood still, measured where frames are presented. The meter is fed once
//! per presented frame and read-and-reset once per reporting interval (the
//! receiver reports every 100 ms). All instants are `u64` nanoseconds on
//! the `yq_core::clock::monotonic_ns` timeline, injected per call.

use std::time::Duration;

/// A gap shorter than this is never a freeze, whatever the stream rate:
/// three intervals at 120 fps are only 25 ms, and encoder or decode
/// hiccups of a few tens of ms are routine. Humans start reading a still
/// picture as frozen at roughly 50-100 ms, so 50 ms keeps single-frame
/// hiccups out at every rate while catching real stalls.
const DEFAULT_FLOOR: Duration = Duration::from_millis(50);

/// One reporting interval's freeze statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreezeReport {
    /// Completed freezes since the last read.
    pub freeze_count: u64,
    /// Total frozen time over those freezes, in ms (whole gaps, truncated).
    pub frozen_ms: u64,
    /// The longest single freeze, in ms (truncated).
    pub longest_freeze_ms: u64,
}

/// Counts frozen time from presentation timestamps.
///
/// A freeze is a gap between consecutive presentations longer than three
/// frame intervals of the current stream rate, but never shorter than the
/// floor (see [`DEFAULT_FLOOR`]). The frozen time of a freeze is the whole
/// gap: frames were due every interval throughout it, so the viewer saw a
/// still picture for all of it. Counting starts when the session goes live
/// and stops at a close — nothing before the first presentation or after
/// the close counts.
#[derive(Debug)]
pub struct FreezeMeter {
    threshold_ns: u64,
    floor_ns: u64,
    live: bool,
    last_present_ns: Option<u64>,
    freeze_count: u64,
    frozen_ns: u64,
    longest_freeze_ns: u64,
    /// Longest interval between consecutive in-order presentations since
    /// going live, whether or not it counts as a freeze; never reset by
    /// [`FreezeMeter::take`].
    longest_gap_ns: u64,
}

impl FreezeMeter {
    /// A meter for a stream whose frames are `interval` apart, with the
    /// default floor. The session starts not live.
    pub fn new(interval: Duration) -> Self {
        Self::with_floor(interval, DEFAULT_FLOOR)
    }

    /// The same, with an explicit floor: a gap below the floor is never a
    /// freeze, whatever the rate.
    pub fn with_floor(interval: Duration, floor: Duration) -> Self {
        let floor_ns = floor.as_nanos() as u64;
        Self {
            threshold_ns: threshold_ns(floor_ns, interval),
            floor_ns,
            live: false,
            last_present_ns: None,
            freeze_count: 0,
            frozen_ns: 0,
            longest_freeze_ns: 0,
            longest_gap_ns: 0,
        }
    }

    /// Updates the stream rate (the controller steps between 120, 60 and
    /// 30 fps); the threshold follows at the next [`FreezeMeter::feed`].
    pub fn set_interval(&mut self, interval: Duration) {
        self.threshold_ns = threshold_ns(self.floor_ns, interval);
    }

    /// Marks the session live or closed. Going live arms the meter: the
    /// next presentation baselines it. Closing discards the open baseline,
    /// so a gap that the close explains is never counted as frozen.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
        if !live {
            self.last_present_ns = None;
        }
    }

    /// Records one presentation at `presentation_ns`. While the session is
    /// not live the presentation is ignored; timestamps behind the previous
    /// one are ignored too, so no gap can go negative.
    pub fn feed(&mut self, presentation_ns: u64) {
        if !self.live {
            return;
        }
        let Some(last) = self.last_present_ns else {
            // First presentation since going live: baseline only.
            self.last_present_ns = Some(presentation_ns);
            return;
        };
        let Some(gap_ns) = presentation_ns.checked_sub(last) else {
            return;
        };
        self.last_present_ns = Some(presentation_ns);
        self.longest_gap_ns = self.longest_gap_ns.max(gap_ns);
        if gap_ns > self.threshold_ns {
            self.freeze_count += 1;
            self.frozen_ns += gap_ns;
            self.longest_freeze_ns = self.longest_freeze_ns.max(gap_ns);
        }
    }

    /// Reads the statistics for this reporting interval and resets them;
    /// the next read covers only what happens after this call. The
    /// longest presentation gap is session-wide and survives the read.
    pub fn take(&mut self) -> FreezeReport {
        let report = FreezeReport {
            freeze_count: self.freeze_count,
            frozen_ms: self.frozen_ns / 1_000_000,
            longest_freeze_ms: self.longest_freeze_ns / 1_000_000,
        };
        self.freeze_count = 0;
        self.frozen_ns = 0;
        self.longest_freeze_ns = 0;
        report
    }

    /// The longest interval between consecutive in-order presentations of
    /// the whole live span; the cross-frame blocking bound is checked
    /// against this number.
    pub fn longest_gap_ns(&self) -> u64 {
        self.longest_gap_ns
    }
}

/// A gap longer than this many ns between presentations is a freeze: three
/// frame intervals of the stream, but never below the floor.
fn threshold_ns(floor_ns: u64, interval: Duration) -> u64 {
    (interval.as_nanos() as u64).saturating_mul(3).max(floor_ns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 1/60 s stream interval in ns.
    const RATE_60_NS: u64 = 1_000_000_000 / 60;
    /// 1/120 s stream interval in ns.
    const RATE_120_NS: u64 = 1_000_000_000 / 120;
    /// 1/20 s stream interval in ns.
    const RATE_20_NS: u64 = 1_000_000_000 / 20;

    /// Feeds `count` presentations spaced one 60 fps interval apart,
    /// starting at `start_ns`; returns the instant of the LAST one, so a
    /// gap injected after it is measured from a real presentation.
    fn feed_steady_60(meter: &mut FreezeMeter, start_ns: u64, count: u64) -> u64 {
        let mut now = start_ns;
        for _ in 0..count {
            meter.feed(now);
            now += RATE_60_NS;
        }
        now - RATE_60_NS
    }

    #[test]
    fn steady_60fps_is_never_frozen() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        feed_steady_60(&mut meter, 0, 600);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn single_250ms_gap_is_one_freeze_of_the_whole_gap() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let after_1s = feed_steady_60(&mut meter, 0, 60);
        // The picture resumes 250 ms later: one freeze, and the frozen time
        // is the WHOLE gap — frames were due every 16.7 ms throughout, so
        // the viewer saw a still picture for all 250 ms.
        feed_steady_60(&mut meter, after_1s + 250_000_000, 10);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            }
        );
    }

    #[test]
    fn keyframe_wait_of_400ms_then_recovery_is_one_freeze() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let after_1s = feed_steady_60(&mut meter, 0, 60);
        // Decoder stalls on a keyframe wait: 400 ms with no presentation,
        // then the stream recovers and stays steady for another second.
        let after_gap = feed_steady_60(&mut meter, after_1s + 400_000_000, 60);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 400,
                longest_freeze_ms: 400,
            },
            "the wait is one freeze; the recovery itself adds nothing"
        );
        feed_steady_60(&mut meter, after_gap + RATE_60_NS, 60);
        assert_eq!(meter.take(), FreezeReport::default(), "recovered: steady");
    }

    #[test]
    fn slow_20fps_stream_is_not_frozen() {
        // 50 ms spacing is the stream's own rate: threshold rises to
        // max(3 x 50 ms, floor) = 150 ms, so nothing freezes.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_20_NS));
        meter.set_live(true);
        let mut now = 0u64;
        for _ in 0..200 {
            meter.feed(now);
            now += RATE_20_NS;
        }
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn floor_keeps_high_rate_hiccups_out() {
        // A 120 fps stream: 3 x interval is only 25 ms — without the 50 ms
        // floor every encoder hiccup would count as a freeze.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_120_NS));
        meter.set_live(true);
        let mut now = 0u64;
        for _ in 0..100 {
            meter.feed(now);
            now += RATE_120_NS;
        }
        let last = now - RATE_120_NS; // the instant of the last presentation
        meter.feed(last + 40_000_000); // 40 ms hiccup: below the floor
        now = last + 40_000_000;
        for _ in 0..50 {
            meter.feed(now);
            now += RATE_120_NS;
        }
        let last = now - RATE_120_NS;
        meter.feed(last + 60_000_000); // 60 ms stall: a real freeze
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 60,
                longest_freeze_ms: 60,
            }
        );
    }

    #[test]
    fn lowering_the_rate_raises_the_threshold() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 60_000_000); // 60 ms gap: freezes at 60 fps
        assert_eq!(meter.take().freeze_count, 1);
        // The controller steps the stream down to 20 fps: 100 ms gaps are
        // normal spacing now, not freezes.
        meter.set_interval(Duration::from_nanos(RATE_20_NS));
        let mut now = RATE_60_NS + 60_000_000;
        for _ in 0..20 {
            meter.feed(now);
            now += RATE_20_NS;
        }
        meter.feed(now + 100_000_000); // 100 ms gap: below the new threshold
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn take_resets_the_counters() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 250_000_000);
        let report = meter.take();
        assert_eq!(report.freeze_count, 1);
        assert_eq!(meter.take(), FreezeReport::default(), "read-and-reset");
    }

    #[test]
    fn time_before_the_first_frame_does_not_count() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        // The first presentation after going live baselines the meter, no
        // matter how far into the monotonic timeline it lands.
        meter.feed(5_000_000_000);
        meter.feed(5_000_000_000 + RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn nothing_counts_after_a_close() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 250_000_000); // one freeze before the close
        meter.set_live(false); // the session closes
        meter.feed(RATE_60_NS + 266_666_666); // a straggler must not count
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            },
            "only the pre-close freeze is reported"
        );
        assert_eq!(meter.take(), FreezeReport::default());
        // A fresh session on the same meter starts counting from scratch.
        meter.set_live(true);
        meter.feed(1_000_000_000_000);
        meter.feed(1_000_000_000_000 + RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn pending_gap_is_discarded_by_a_close() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        // The session closes while a gap is open: there is no presentation
        // to end it, so the gap never becomes a freeze — and the stale
        // baseline must not leak into the next session.
        meter.set_live(false);
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn out_of_order_presentation_is_ignored() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(1_000_000);
        meter.feed(900_000); // behind the baseline: ignored, no negative gap
        meter.feed(1_000_000 + RATE_60_NS); // measured from the baseline
        meter.feed(1_000_000 + RATE_60_NS + 250_000_000);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            }
        );
    }

    #[test]
    fn longest_gap_tracks_sub_threshold_gaps_too() {
        // The longest gap is session-wide and counts gaps the freeze
        // threshold never calls frozen; take() must not clear it.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(40_000_000); // 40 ms gap: below the floor
        assert_eq!(meter.take(), FreezeReport::default());
        assert_eq!(meter.longest_gap_ns(), 40_000_000);
        meter.feed(40_000_000 + RATE_60_NS); // a steady 16.7 ms gap
        meter.take();
        assert_eq!(meter.longest_gap_ns(), 40_000_000, "take must not reset it");
    }
}
```

- `crates/yq-core/src/media/mod.rs`：按字母序加一行，变成:

```rust
pub mod freeze;
pub mod pacer;
pub mod recv;
pub mod send;
pub mod slot;
```

- `crates/yq-core/src/media/recv.rs`，七处:
  - imports 加一行（`use crate::media::freeze::{FreezeMeter, FreezeReport};`，在 `slot` 之前）:

```rust
use crate::clock::monotonic_ns;
use crate::media::freeze::{FreezeMeter, FreezeReport};
use crate::media::slot::LatestSlot;
use crate::platform::{CodedFrame, Decoder, Presenter};
use crate::protocol::{ControlMessage, ReceiverReport};
use crate::stats::Samples;
```

  - `ReceiverSnapshot` 整块替换（四个新字段加在 `last_seq` 之后；计划 B 的 `capture_to_recv_p50_ns`、`decode_p50_ns`、`render_p50_ns`、`decoded_bytes_per_sec` 已在结构体里，下面的块没有画出它们，整块替换时原样保留在结构体里）:

```rust
/// A point-in-time view of the receiver, refreshed every `report_interval`.
///
/// `Clone` but not `Copy`: [`ReceiverReport`] (Task 2's protocol type) does
/// not implement `Copy`, matching what Task 9 did for `SenderSnapshot`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiverSnapshot {
    pub report: ReceiverReport,
    /// Median glass-to-glass over the most recent [`SNAPSHOT_TRACE_WINDOW`]
    /// traces; `None` until confirmed frames exist.
    pub glass_to_glass_p50_ns: Option<u64>,
    /// Frames submitted to the presenter in the trailing second.
    pub fps: f32,
    /// True from [`run_receiver`] on: every non-keyframe is skipped (not
    /// decoded, not counted) until a keyframe newer than the last break point
    /// is decoded.
    pub awaiting_keyframe: bool,
    pub last_seq: u64,
    /// Cumulative freeze statistics of the session: a freeze is a gap
    /// between consecutive presentations over max(3 × frame interval,
    /// 50 ms), and the frozen time is the whole gap (M4's quantity). Fed
    /// from the meter's read-and-reset once per report.
    pub freeze: FreezeReport,
    /// The longest interval between consecutive presentations of the whole
    /// session, whether or not it counts as a freeze — the number the
    /// cross-frame blocking bound is checked against.
    pub longest_gap_ns: u64,
    /// Keyframe requests the report task actually sent.
    pub keyframe_requests: u64,
    /// Frames counted as presented: confirmed renders, plus frames whose
    /// confirmation never came (counted at their submission instead).
    pub presented: u64,
}
```

  - `Pipeline` 的字段（`submitted_times` 之后加四个）:

```rust
    /// Submission timestamps of presented frames, pruned by the report task.
    submitted_times: Mutex<Vec<u64>>,
    /// Freeze meter, fed by the decode thread's render reclaim (confirmed
    /// renders at `render_done_ns`, unconfirmed frames at `submitted_ns`).
    freeze_meter: Mutex<FreezeMeter>,
    /// Cumulative session totals, folded from each report's read-and-reset
    /// of the meter.
    freeze_totals: Mutex<FreezeReport>,
    /// Frames counted as presented (see [`ReceiverSnapshot::presented`]).
    presented: AtomicU64,
    /// Keyframe requests the report task actually sent.
    keyframe_requests: AtomicU64,
```

  - `run_receiver` 构造 `Pipeline` 的字面量（`submitted_times` 行之后加四行）:

```rust
        submitted_times: Mutex::new(Vec::new()),
        freeze_meter: Mutex::new(FreezeMeter::new(Duration::from_nanos(1_000_000_000 / 60))),
        freeze_totals: Mutex::new(FreezeReport::default()),
        presented: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        traces: Mutex::new(VecDeque::new()),
        pending: Mutex::new(Vec::new()),
        reads: Mutex::new(Vec::new()),
```

  - `reclaim_rendered` 整函数替换，其后加 `feed_freeze`（计量器从第一次上屏武装起，活到管线停——停了就没有喂入，`set_live(false)` 不必另找地方调）:

```rust
/// Unit 4: pairs render confirmations with their traces, records them in the
/// ring buffer, and expires the ones no confirmation reached in time.
fn reclaim_rendered<P: Presenter>(
    session: &ControllerSession,
    presenter: &mut P,
    pipeline: &Pipeline,
) {
    while let Some((submitted_ns, render_done_ns)) = presenter.take_rendered() {
        let trace = {
            let mut pending = lock_shared(&pipeline.pending);
            pending
                .iter()
                .position(|trace| trace.submitted_ns == submitted_ns)
                .map(|pos| pending.remove(pos))
        };
        // 没有记录与之配对：那条记录早已按超时入缓冲、按约定不再更新
        if let Some(mut trace) = trace {
            trace.render_done_ns = Some(render_done_ns);
            trace.glass_to_glass_ns = glass_to_glass(session, trace.capture_ns, render_done_ns);
            feed_freeze(pipeline, render_done_ns);
            record_rendered(pipeline, trace);
        }
    }
    let now_ns = monotonic_ns();
    let mut expired = Vec::new();
    {
        let mut pending = lock_shared(&pipeline.pending);
        pending.retain(|trace| {
            if now_ns.saturating_sub(trace.submitted_ns) > RENDER_CONFIRM_TIMEOUT_NS {
                expired.push(*trace);
                return false;
            }
            true
        });
    }
    for trace in expired {
        debug!(
            seq = trace.seq,
            "no render confirmation; recording the trace without one"
        );
        // A frame without a confirmation within 200 ms counts as presented
        // at its submitted_ns: nothing more precise will ever arrive for
        // it, and the picture did change at the submission.
        feed_freeze(pipeline, trace.submitted_ns);
        record_rendered(pipeline, trace);
    }
}

/// Feeds the freeze meter for one presented frame; the first presentation
/// arms the meter, so it is live from the first presentation until the
/// pipeline stops. Also counts the frame as presented and advances the
/// session-wide longest-gap tracking (inside the meter).
fn feed_freeze(pipeline: &Pipeline, presented_ns: u64) {
    pipeline.presented.fetch_add(1, Ordering::Relaxed);
    let mut meter = lock_shared(&pipeline.freeze_meter);
    meter.set_live(true);
    meter.feed(presented_ns);
}
```

  - `report_task` 里构建快照之前插入 freeze 段，快照字面量补四个字段（计划 B 的解码字节折算、三个分环中位数已在同函数里，它的 `capture_to_recv_p50_ns`、`decode_p50_ns`、`render_p50_ns`、`decoded_bytes_per_sec` 四个字段已在同一个 `send_replace` 字面量里，下面的块没有画出，实施时保持不动）:

```rust
        // The freeze threshold follows the trailing second's presentation
        // rate (1 / fps; 16.7 ms of 60 fps before any rate exists). The
        // interval report is read-and-reset and folded into the session
        // totals the snapshot carries.
        let interval = if fps > 0.0 {
            Duration::from_nanos((1_000_000_000.0 / f64::from(fps)) as u64)
        } else {
            Duration::from_nanos(1_000_000_000 / 60)
        };
        let (longest_gap_ns, interval_report) = {
            let mut meter = lock_shared(&pipeline.freeze_meter);
            meter.set_interval(interval);
            let interval_report = meter.take();
            (meter.longest_gap_ns(), interval_report)
        };
        {
            let mut totals = lock_shared(&pipeline.freeze_totals);
            totals.freeze_count += interval_report.freeze_count;
            totals.frozen_ms += interval_report.frozen_ms;
            totals.longest_freeze_ms = totals
                .longest_freeze_ms
                .max(interval_report.longest_freeze_ms);
        }
        pipeline.snapshot_tx.send_replace(ReceiverSnapshot {
            report,
            glass_to_glass_p50_ns,
            fps,
            awaiting_keyframe: pipeline.awaiting(),
            last_seq: pipeline.last_seq.load(Ordering::Relaxed),
            freeze: *lock_shared(&pipeline.freeze_totals),
            longest_gap_ns,
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            presented: pipeline.presented.load(Ordering::Relaxed),
        });
    }
}
```

  - `request_keyframes` 整函数替换（发送成功才计数：发失败的请求没有到过对端，不算）:

```rust
/// 请求步骤（R35b）：唯一发出 [`ControlMessage::KeyframeRequest`] 的地方。
/// 等待关键帧时向最新断点要一条；同一断点在 [`KEYFRAME_RETRY`] 内不重复要，
/// 任意两条请求之间至少隔 [`KEYFRAME_REQUEST_FLOOR`]。被下限压住的点不算
/// 丢：下一个报告 tick 会带着同一（或更新的）断点重新评估。
async fn request_keyframes(
    session: &ControllerSession,
    pipeline: &Pipeline,
    last_requested_after: &mut Option<u64>,
    last_request_ns: &mut Option<Instant>,
) {
    // 一次读取同时回答“在等吗”和“等的是哪一点”：SYNCED 无事可做，NO_BREAK
    // 还没有具体断点可指（发送端本就以关键帧开流），其余值就是最新断点
    let state = pipeline.sync_state.load(Ordering::Relaxed);
    if state == SYNCED || state == NO_BREAK {
        return;
    }
    let wanted = state;
    // 从没请求过算“很久以前”：两个下限都拦不住第一次
    let since = last_request_ns.map(|at| at.elapsed());
    if *last_requested_after == Some(wanted) && since.is_some_and(|since| since < KEYFRAME_RETRY) {
        return;
    }
    if since.is_some_and(|since| since < KEYFRAME_REQUEST_FLOOR) {
        return;
    }
    *last_requested_after = Some(wanted);
    *last_request_ns = Some(Instant::now());
    if let Err(err) = session
        .send_control(ControlMessage::KeyframeRequest { after_seq: wanted })
        .await
    {
        debug!(error = %err, after_seq = wanted, "sending KeyframeRequest failed");
    } else {
        // Counted where the request actually left: a failed send (the
        // session closing) never reached the peer and must not count.
        pipeline.keyframe_requests.fetch_add(1, Ordering::Relaxed);
    }
}
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --test receiver_pipeline -- --nocapture && timeout 900 cargo test -p yq-core -j 6 --lib freeze && timeout 2400 cargo test -p yq-core -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: 两条新测试通过（250 ms 断流报一次冻结、间隔 230-700 ms、快照在第二次断流的静默里读到"恰好一次"；350 ms 的第二次计入到 2，最长间隔 320-900 ms；关键帧请求计数与广播条数相等）+ `receiver_pipeline` 既有的测试不受影响（计划 A 的十六条；计划 B 合入后还有它加的一条）；`freeze` 的十二条单元测试通过；`yq-core` 整 crate 原有套件不受影响（`ReceiverSnapshot` 没有别的构造处：watch 的初值与 `Default` 都由 derive 覆盖，`yq-app-desktop` 只读字段）；clippy 无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): freeze accounting, longest presentation gap and recovery counts on the receiver snapshot"
```

---

### Task 6: 自适应控制器（纯逻辑）与链路仿真

自适应 v1 的全部判断都在这一个模块里：每收到一份接收端报告走一步，给出帧率上限和码率目标。它只看一个信号——积压，即写端交给传输层的帧数减去接收端报告的收到帧数，再减去正常在线路上的那几帧。发送端的 QUIC 缓冲区能堆下上百帧而写端毫无感觉，接收端"从读到包头起"计的时限在先进先出的队列里也不会触发：链路慢于产出时，画面不停顿，只是越来越旧，积压不散是唯一可靠的迹象。迟到和丢弃的计数因此不进控制律——丢包造成的迟到和排队造成的迟到分不开，按迟到砍帧率只会白白降帧率。

模块不碰任何设备：时间戳和计数都由调用方传入，每一步都是纯函数式的决定。它在仓库外的草稿工程里写成，对一条模型链路（源帧率、帧大小、周期关键帧、链路容量、单程延迟、报告节拍）跑过十个场景，量出的数和走过的弯路记在 `planc-probe-facts.md` 第四节。接到发送端是 Task 7；接上去之后它在损伤链路上看到了真数，真数又改回了这里的三条规则（容量按整段积压期读、探测早判失败、失败的探测只把码率目标退回原处），所以这个版本是仿真和真实管线都验过的。接进基准的进程内场景、拍真实的 1080p 合成帧之后又量到一轮（Task 8 的车道，`planc-probe-facts.md` 第四节末尾）：它把限速链路上的死流救成 21–60 帧/秒的可用流，探测每十秒超调一次；同一轮里"按链路容量重建编码器"被证明是更有效的杠杆——控制律不为此再改，两件事都留给第 3 步。

**Files:**
- Modify: `crates/yq-core/src/media/mod.rs`
- Create: `crates/yq-core/src/media/control.rs`、`crates/yq-core/tests/control_sim.rs`

**Interfaces:**
- Consumes: 只有 `std`。
- Produces（`yq_core::media::control`）:
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct Report { pub now_ns: u64, pub written: u64, pub written_bytes: u64, pub received: u64, pub keyframe_requests: u64, pub rtt_ns: u64, pub source_fps: u32 }`：一份接收端报告到达时发送端知道的事。计数都是开播以来的累计值，丢一份报告只损失时间
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct ControlConfig { pub bitrate_kbps: u32, pub bitrate_honoured: bool, pub rebuild_shrinks_frames: bool }`：配置的码率（也是目标的上限）、编码器跟不跟 `set_bitrate_kbps`、重建到更低码率会不会让普通帧变小（按码率填充的那种）
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Decision { pub bitrate_kbps: u32, pub fps_cap: u32, pub rebuild: bool }`：`fps_cap` 为零是不设限；`rebuild` 只在请求重建的那一步为真
  - `#[derive(Clone, Copy, Debug, Default, PartialEq)] pub struct ControlView { pub fps_cap: u32, pub bitrate_kbps: u32, pub capacity_fps: f32, pub queue_frames: f32, pub probe_interval_ms: u32, pub climb: u32, pub probing: bool, pub cuts: u32, pub probes: u32, pub rebuilds: u32 }`：控制器看到的链路，进快照和基准；`Default` 就是自适应关着时发送端报的那一份
  - `pub struct Controller`：`pub fn new(cfg: ControlConfig) -> Self`、`pub fn step(&mut self, report: &Report) -> Decision`、`pub fn set_bitrate_honoured(&mut self, honoured: bool)`（记下编码器对最近一次码率请求的回答，下一步读）、`pub fn decision_now(&self) -> Decision`、`pub fn view(&self) -> ControlView`
- 控制律（模块文档同文；常量都在文件开头）：
  - 第一份报告只记基线；离上一步不到 50ms 的报告并作一步。积压 = 写出 − 收到 − 写出帧率 × rtt / 2。积压 ≥ 1 帧的那些步里链路是瓶颈，容量是这段积压期以来送达帧数的累计平均（不足 200ms 的不算一次测量，沿用上一次的读数）。不按单步读：接收端是取到包头时计"收到"的，负载之下成批到达，真实管线上一步量出过 60 帧/秒而链路只装得下 30。
  - 超载两种：**快**——积压 ≥ 4 帧连续 2 步（单独一步可能只是关键帧出门），或 1 步且同时来了关键帧请求；**爬**——积压 ≥ 2 帧连续 6 步。
  - 砍：目标 = 容量 × 0.9 − 积压 / 0.5 秒，落到梯子上不高于它的那一档（梯子从源帧率的 90% 起每档乘 0.9，到 1 为止；不设限在梯顶之上）。一段超载里的第一刀最多砍一半；只是"爬"的那一刀不用减半保护。码率目标随容量下调，只在砍时动。
  - 排空即回升：砍到容量九成以下是为了排空，积压一清上限立刻回到容量 × 0.9 那一档。
  - 探测：一次砍或一次探测之后 2 秒没再砍就上一档。探测一直在途，直到下一次探测或一次砍。探测期间积压 ≥ 2 帧连续 2 步就算失败（等普通的规则来砍，真实管线上一次超调要赔十来帧；早判只赔两三帧，而且没有积压要排空）：退回探测前的档位、码率目标也只退回探测前的值、间隔翻倍（最多 8 秒）、下次只爬一档。撑到下一次探测算成功——间隔减半（最少 2 秒）、下次爬的档数翻倍（1、2、4、8）。爬过梯顶就是不设限，码率目标回到配置值、容量作废、间隔回到 2 秒。
  - 重建：编码器不跟 `set_bitrate_kbps`（`set_bitrate_honoured` 记下的回答）却按构造码率填充时，目标低于构造码率的 60% 且持续 5 秒、距上次重建 ≥ 10 秒，请求一次。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/control_sim.rs`（新文件；模型链路的参数写在文件开头，每个场景的上下界都是从trace上读出来再放宽的）:

```rust
//! The adaptation controller against a model link: a source of so many
//! frames a second, frames of so many bytes with a keyframe every so many,
//! a link that carries so many bytes a second in the order they were
//! written, and a receiver report every 100 ms that is as old as the link's
//! one-way delay. Fractional frames accumulate between two clocks, as they
//! do for real; the controller only ever sees the integer totals.
//!
//! Every bound below was read off the trace and then widened to keep the
//! test meaningful without being brittle.

use std::collections::VecDeque;

use yq_core::media::control::{ControlConfig, ControlView, Controller, Decision, Report};

const REPORT_NS: u64 = 100_000_000;
const ONE_WAY_NS: u64 = 15_000_000;
const FRAME_BYTES: f32 = 16_700.0;
const KEYFRAME_BYTES: f32 = 96_000.0;
const KEYFRAME_EVERY: u64 = 120;

/// One frame on the link: what is left of it, and whether its first bytes
/// have gone out — that is the moment the receiver counts it as received.
struct OnTheWire {
    left: f32,
    started: bool,
}

struct Link {
    source_fps: f32,
    capacity_bytes_s: f32,
    /// Frames written, waiting for the link, in order.
    queue: VecDeque<OnTheWire>,
    /// The fraction of a frame produced but not yet written.
    produced: f32,
    seq: u64,
    written_frames: u64,
    written_bytes: u64,
    received: u64,
    keyframe_requests: u64,
    now_ns: u64,
}

impl Link {
    /// A link of `capacity_mbps`.
    fn new(source_fps: f32, capacity_mbps: f32) -> Self {
        Self {
            source_fps,
            capacity_bytes_s: capacity_mbps * 1e6 / 8.0,
            queue: VecDeque::new(),
            produced: 0.0,
            seq: 0,
            written_frames: 0,
            written_bytes: 0,
            received: 0,
            keyframe_requests: 0,
            now_ns: 0,
        }
    }

    fn bytes_s(capacity_mbps: f32) -> f32 {
        capacity_mbps * 1e6 / 8.0
    }

    /// Writes what the source produces under `fps_cap` (zero: none) in
    /// `dt_ns`; every 120th frame is a keyframe.
    fn produce(&mut self, fps_cap: u32, dt_ns: u64) {
        let fps = if fps_cap == 0 {
            self.source_fps
        } else {
            self.source_fps.min(fps_cap as f32)
        };
        self.produced += fps * dt_ns as f32 / 1e9;
        while self.produced >= 1.0 {
            self.produced -= 1.0;
            let keyframe = self.seq.is_multiple_of(KEYFRAME_EVERY);
            let size = if keyframe {
                KEYFRAME_BYTES
            } else {
                FRAME_BYTES
            };
            self.queue.push_back(OnTheWire {
                left: size,
                started: false,
            });
            self.seq += 1;
            self.written_frames += 1;
            self.written_bytes += size as u64;
        }
    }

    /// Carries what the link can in `dt_ns`, in the order written.
    fn deliver(&mut self, dt_ns: u64) {
        let mut budget = self.capacity_bytes_s * dt_ns as f32 / 1e9;
        while budget > 0.0 {
            let Some(front) = self.queue.front_mut() else {
                break;
            };
            if !front.started {
                front.started = true;
                self.received += 1;
            }
            let carried = budget.min(front.left);
            front.left -= carried;
            budget -= carried;
            if front.left > 0.0 {
                break;
            }
            self.queue.pop_front();
        }
    }

    fn queued_bytes(&self) -> f32 {
        self.queue.iter().map(|frame| frame.left).sum()
    }
}

struct Sim {
    link: Link,
    controller: Controller,
    /// What the receiver had counted when the last interval ended — what
    /// the next report says.
    reported: u64,
    decisions: Vec<(u64, Decision)>,
    views: Vec<ControlView>,
    queued: Vec<(u64, f32)>,
    received: Vec<(u64, u64)>,
}

impl Sim {
    fn new(cfg: ControlConfig, source_fps: f32, capacity_mbps: f32) -> Self {
        Self {
            link: Link::new(source_fps, capacity_mbps),
            controller: Controller::new(cfg),
            reported: 0,
            decisions: Vec::new(),
            views: Vec::new(),
            queued: Vec::new(),
            received: Vec::new(),
        }
    }

    /// One report interval. The source runs for the one-way delay under the
    /// cap in force; the controller steps on the report that was made at
    /// the end of the last interval; the source runs for the rest under the
    /// new cap; the link carries what it can for the whole interval.
    fn step(&mut self) {
        let start = self.link.now_ns;
        let cap = self.controller.decision_now().fps_cap;
        self.link.produce(cap, ONE_WAY_NS);
        let report = Report {
            now_ns: start + ONE_WAY_NS,
            written: self.link.written_frames,
            written_bytes: self.link.written_bytes,
            received: self.reported,
            keyframe_requests: self.link.keyframe_requests,
            rtt_ns: 2 * ONE_WAY_NS,
            source_fps: self.link.source_fps as u32,
        };
        let decision = self.controller.step(&report);
        self.decisions.push((report.now_ns / 1_000_000, decision));
        self.views.push(self.controller.view());
        self.link.produce(decision.fps_cap, REPORT_NS - ONE_WAY_NS);
        self.link.deliver(REPORT_NS);
        self.reported = self.link.received;
        self.link.now_ns = start + REPORT_NS;
        self.queued
            .push((self.link.now_ns / 1_000_000, self.link.queued_bytes()));
        self.received
            .push((self.link.now_ns / 1_000_000, self.link.received));
    }

    /// The cap in force at every report from `from_ms` on.
    fn caps(&self, from_ms: u64) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.decisions
            .iter()
            .filter(move |(ms, _)| *ms >= from_ms)
            .map(|(ms, decision)| (*ms, decision.fps_cap))
    }

    /// Frames a second the receiver took delivery of in the second
    /// starting at `second`.
    fn delivered_fps(&self, second: u64) -> f32 {
        let at = |ms: u64| {
            self.received
                .iter()
                .find(|(when, _)| *when == ms)
                .map_or(0, |(_, received)| *received)
        };
        (at((second + 1) * 1_000) - at(second * 1_000)) as f32
    }

    /// Prints every step; only when `YQ_SIM_TRACE` is set, for tuning.
    fn trace(&self) {
        if std::env::var("YQ_SIM_TRACE").is_err() {
            return;
        }
        for ((_, view), (_, queued)) in self.decisions.iter().zip(&self.views).zip(&self.queued) {
            eprintln!(
                "cap {:>2}  {:-04} kbps  queue {:5.1}  capacity {:5.1}  probe {:>5} ms  climb {}  probing {}  queued {:7.0} B",
                view.fps_cap,
                view.bitrate_kbps,
                view.queue_frames,
                view.capacity_fps,
                view.probe_interval_ms,
                view.climb,
                view.probing,
                queued
            );
        }
    }

    /// Bytes queued at the worst moment from `from_ms` on.
    fn worst_queue(&self, from_ms: u64) -> f32 {
        self.queued
            .iter()
            .filter(|(ms, _)| *ms >= from_ms)
            .map(|(_, bytes)| *bytes)
            .fold(0.0, f32::max)
    }
}

fn config(honoured: bool, shrinks: bool) -> ControlConfig {
    ControlConfig {
        bitrate_kbps: 8000,
        bitrate_honoured: honoured,
        rebuild_shrinks_frames: shrinks,
    }
}

/// Runs `seconds`, giving `change` the link at the start of every interval.
fn run(sim: &mut Sim, seconds: u64, change: impl Fn(u64, &mut Link)) {
    for _ in 0..seconds * 10 {
        change(sim.link.now_ns / 1_000_000, &mut sim.link);
        sim.step();
    }
    sim.trace();
}

/// 20 Mbit/s until 5 s, 3 Mbit/s for ten seconds, 20 Mbit/s after.
fn collapse(ms: u64, link: &mut Link) {
    link.capacity_bytes_s = if (5_000..15_000).contains(&ms) {
        Link::bytes_s(3.0)
    } else {
        Link::bytes_s(20.0)
    };
}

#[test]
fn a_fast_link_is_never_capped() {
    let mut sim = Sim::new(config(false, false), 60.0, 80.0);
    run(&mut sim, 60, |_, _| {});
    assert!(
        sim.decisions
            .iter()
            .all(|(_, d)| d.fps_cap == 0 && d.bitrate_kbps == 8000 && !d.rebuild),
        "a link with ten times the headroom must not be touched"
    );
    assert_eq!(sim.controller.view().cuts, 0);
}

#[test]
fn a_slow_link_is_capped_to_what_it_delivers() {
    // 4 Mbit/s carries about 29 frames of 17 KB a second.
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let first_cut = sim
        .decisions
        .iter()
        .position(|(_, d)| d.fps_cap != 0)
        .expect("a cut");
    assert!(first_cut <= 5, "the first cut came at step {first_cut}");
    for (ms, cap) in sim.caps(5_000) {
        assert!(cap <= 37, "{ms} ms: the cap climbed to {cap}");
    }
    for (ms, cap) in sim.caps(10_000) {
        assert!(cap >= 8, "{ms} ms: the cap fell to {cap}");
    }
    assert!(
        sim.worst_queue(5_000) <= 150_000.0,
        "{} bytes queued at worst",
        sim.worst_queue(5_000)
    );
    for second in 5..30 {
        let fps = sim.delivered_fps(second);
        assert!(fps >= 18.0, "second {second}: {fps} frames delivered");
    }
    let last = sim.decisions.last().unwrap().1;
    assert!(
        (2_000..=4_300).contains(&last.bitrate_kbps),
        "the target settled at {}",
        last.bitrate_kbps
    );
}

#[test]
fn a_link_that_collapses_is_handled_without_a_long_backlog() {
    let mut sim = Sim::new(config(false, false), 60.0, 20.0);
    run(&mut sim, 30, collapse);
    let worst = sim.worst_queue(0);
    assert!(worst <= 300_000.0, "{worst} bytes queued at worst");
    assert!(
        sim.worst_queue(6_000) <= 130_000.0,
        "{} bytes queued while the link stayed slow",
        sim.worst_queue(6_000)
    );
    for (ms, cap) in sim.caps(10_000).take_while(|(ms, _)| *ms < 15_000) {
        assert!((1..=24).contains(&cap), "{ms} ms: the cap is {cap}");
    }
    let last = sim.decisions.last().unwrap();
    assert_eq!(last.1.fps_cap, 0, "still capped at {} ms", last.0);
    assert_eq!(last.1.bitrate_kbps, 8000);
}

#[test]
fn a_keyframe_going_out_is_not_overuse() {
    // Half as much headroom again: the keyframe's extra 80 KB drains within
    // a step or two, below the threshold.
    let mut sim = Sim::new(config(false, false), 60.0, 12.0);
    run(&mut sim, 60, |_, _| {});
    assert_eq!(
        sim.controller.view().cuts,
        0,
        "a periodic keyframe on a link with headroom must not cause a cut"
    );
}

#[test]
fn loss_without_a_backlog_changes_nothing() {
    // Frames lost on the way break the receiver's chain; nothing piles up
    // at the sender, and the controller does not guess.
    let mut sim = Sim::new(config(false, false), 60.0, 80.0);
    run(&mut sim, 30, |ms, link| {
        if ms.is_multiple_of(500) {
            link.keyframe_requests += 1;
        }
    });
    assert_eq!(sim.controller.view().cuts, 0);
    assert!(sim.decisions.iter().all(|(_, d)| d.fps_cap == 0));
}

#[test]
fn a_static_screen_costs_no_cuts() {
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 6, |_, _| {});
    let cuts = sim.controller.view().cuts;
    let capped = |cap: u32| if cap == 0 { 1_000 } else { cap };
    let before = capped(sim.decisions.last().unwrap().1.fps_cap);
    sim.link.source_fps = 0.0;
    run(&mut sim, 6, |_, _| {});
    assert_eq!(sim.controller.view().cuts, cuts);
    let after = capped(sim.decisions.last().unwrap().1.fps_cap);
    assert!(after >= before, "the cap went from {before} to {after}");
    assert!(sim.controller.view().queue_frames.is_finite());
}

#[test]
fn probes_are_spaced_and_do_not_overshoot_far() {
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let mut previous = 0;
    let mut last_raise_ms = 0;
    let mut raises = 0;
    for (ms, cap) in &sim.decisions {
        let cap = if cap.fps_cap == 0 { 1_000 } else { cap.fps_cap };
        if *ms >= 1_000 && cap > previous {
            if raises > 0 {
                assert!(
                    ms - last_raise_ms >= 400,
                    "probes {} ms apart",
                    ms - last_raise_ms
                );
            }
            raises += 1;
            last_raise_ms = *ms;
        }
        previous = cap;
    }
    assert!(raises >= 3, "the cap never climbed back: {raises} probes");
}

#[test]
fn a_padding_encoder_is_rebuilt_once_on_a_slow_link() {
    let mut sim = Sim::new(config(false, true), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let rebuilds: Vec<u64> = sim
        .decisions
        .iter()
        .filter(|(_, d)| d.rebuild)
        .map(|(ms, _)| *ms)
        .collect();
    assert_eq!(rebuilds.len(), 1, "rebuilds asked at {rebuilds:?} ms");
    assert!(
        (5_000..10_000).contains(&rebuilds[0]),
        "the rebuild was asked at {} ms",
        rebuilds[0]
    );
}

#[test]
fn an_encoder_that_follows_the_bitrate_is_never_rebuilt() {
    let mut sim = Sim::new(config(true, true), 60.0, 20.0);
    run(&mut sim, 30, collapse);
    assert_eq!(sim.controller.view().rebuilds, 0);
    let last = sim.decisions.last().unwrap().1;
    assert_eq!((last.fps_cap, last.bitrate_kbps), (0, 8000));
}

#[test]
fn a_link_that_slows_gradually_is_followed_down() {
    // 40 Mbit/s falling by 2 Mbit/s a second down to 8 Mbit/s — just under
    // the stream — and staying there. The cap follows the capacity down
    // without ever letting much queue, and ends below the source rate.
    let mut sim = Sim::new(config(false, false), 60.0, 40.0);
    run(&mut sim, 30, |ms, link| {
        link.capacity_bytes_s = Link::bytes_s((40.0 - 2.0 * ms as f32 / 1_000.0).max(8.0));
    });
    assert!(
        sim.worst_queue(2_000) <= 120_000.0,
        "{} bytes queued at worst",
        sim.worst_queue(2_000)
    );
    // No cap at all is tried again and again; while it lasts the backlog
    // only creeps.
    for (ms, cap) in sim.caps(20_000) {
        assert!(cap == 0 || cap <= 54, "{ms} ms: the cap is {cap}");
    }
    // While no cap is tried on a link 4% short, a keyframe can ride on a
    // two-frame creep before the cut: under 150 KB, a fifth of a second.
    assert!(
        sim.worst_queue(15_000) <= 150_000.0,
        "{} bytes queued while 4% over the link",
        sim.worst_queue(15_000)
    );
    // One second in ten may hold a cut and its drain; over the last ten
    // the link still carries nearly the whole stream.
    let carried: f32 = (20..30).map(|second| sim.delivered_fps(second)).sum();
    assert!(
        carried >= 480.0,
        "{carried} frames carried over the last ten seconds"
    );
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test control_sim -j 6`
Expected: 编译失败，报 `use yq_core::media::control::…` 无法解析（`unresolved import`）。

- [ ] **Step 3: 实现**

- `crates/yq-core/src/media/mod.rs`：模块列表按字母序加一行 `pub mod control;`（在 `pub mod freeze;`、`pub mod pacer;`、`pub mod recv;` 之前）。
- `crates/yq-core/src/media/control.rs`（完整文件；`tests` 是 16 条单元测试）:

```rust
//! The adaptation controller, v1. Pure logic: stepped once per receiver
//! report, it decides the frame-rate cap and the bitrate target.
//!
//! The one signal is the backlog — frames the writer has handed to the
//! transport, minus the frames the receiver has reported as received, minus
//! the frames that are normally on the wire. A backlog that stays means the
//! link carries less than the sender produces. Frames lost or jittered
//! arrive late without any backlog, and v1 does not guess at those: the late
//! and dropped counters stay out of the control law. The link's delivered
//! rate is read off the whole spell of backlog ([`MIN_SPELL_NS`] at the
//! least), never off one report: the receiver counts a frame when it takes
//! its header, and under load it takes them in batches.
//!
//! Rules:
//! - Two kinds of overuse. *Fast*: a backlog of [`QUEUE_HI_FRAMES`] frames
//!   for [`CONFIRM_STEPS`] steps — one step alone can be a keyframe going
//!   out — or one such step with a keyframe request on top, meaning the
//!   chain broke while frames were piling up. *Creep*: a backlog of
//!   [`CREEP_FRAMES`] frames for [`CREEP_STEPS`] steps — the cap is only a
//!   little above what the link carries, and a keyframe would have drained
//!   long before.
//! - A cut lowers the cap to what empties the backlog within
//!   [`DRAIN_TIME_S`], judged from the link's delivered rate while frames
//!   were piling up, and the bitrate target with it. Two guards: the first
//!   cut of an episode halves at most (a short hiccup costs one halving, not
//!   the floor), and the cut that ends a probe only falls back to where the
//!   probe started.
//! - Once the backlog is gone, a cap that was cut below nine tenths of the
//!   measured capacity goes back up to it at once: draining is a moment,
//!   not a frame rate.
//! - With no cut for the probe interval, the cap probes up. Each probe that
//!   held until the next one halves the interval again (down to
//!   [`PROBE_AFTER_NS`]) and lets the next probe climb twice as many rungs
//!   (up to [`MAX_CLIMB`]), so a link that recovers is back at full rate in
//!   a few probes. A cut before the next probe means the probe failed: the
//!   interval doubles (at most to [`PROBE_MAX_NS`]) and the climb starts
//!   over at one rung. Reaching no cap at all resets the interval. A probe
//!   is answered early: while one is out, [`CREEP_FRAMES`] frames of backlog
//!   for [`CONFIRM_STEPS`] steps fail it — the cap goes back to where the
//!   probe started, with no queue to drain.
//! - The bitrate target follows the cuts and climbs back with every probe;
//!   uncapped means the configured maximum again.
//! - When the encoder ignores `set_bitrate_kbps` (which is what
//!   [`Controller::set_bitrate_honoured`] records) but pads plain frames up
//!   to its construction bitrate, a target that stays below [`REBUILD_BELOW`]
//!   of that bitrate for [`REBUILD_AFTER_NS`] asks for one rebuild, at most
//!   once per [`REBUILD_SPACING_NS`].

/// Backlog, beyond the frames on the wire, that means the link is behind.
const QUEUE_HI_FRAMES: f32 = 4.0;
/// Steps a high backlog must last before a cut.
const CONFIRM_STEPS: u32 = 2;
/// A smaller backlog, for longer, means the cap is just over the mark.
const CREEP_FRAMES: f32 = 2.0;
const CREEP_STEPS: u32 = 6;
/// A cut aims at a cap that empties the backlog within this time.
const DRAIN_TIME_S: f32 = 0.5;
/// The probe interval: this long after a cut or a probe, doubling per
/// failed probe up to PROBE_MAX_NS.
const PROBE_AFTER_NS: u64 = 2_000_000_000;
const PROBE_MAX_NS: u64 = 8_000_000_000;
/// How many rungs a probe may climb at the most.
const MAX_CLIMB: u32 = 8;
/// Reports closer together than this are one step.
const MIN_STEP_NS: u64 = 50_000_000;
/// The round-trip estimate is never taken as shorter than this.
const MIN_RTT_NS: u64 = 20_000_000;
/// A backlog shorter than this is one report, not a measurement.
const MIN_SPELL_NS: u64 = 200_000_000;
/// Caps and targets keep this share of what the link was seen to carry.
const CAPACITY_MARGIN: f32 = 0.9;
/// The first cut of an episode leaves at least this share of the cap and
/// of the bitrate target.
const FIRST_CUT_KEEP: f32 = 0.5;
/// Each rung of the frame-rate ladder is this share of the rung above.
const RUNG_RATIO: f32 = 0.9;
const REBUILD_BELOW: f32 = 0.6;
const REBUILD_AFTER_NS: u64 = 5_000_000_000;
const REBUILD_SPACING_NS: u64 = 10_000_000_000;
const NS_PER_S: f32 = 1e9;

/// One receiver report, with what the sender knows about itself at the
/// moment the report arrived. Every counter is cumulative since the stream
/// started, so a report that never arrives costs nothing but time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `monotonic_ns` when the report arrived.
    pub now_ns: u64,
    /// Frames the writer has handed to the transport.
    pub written: u64,
    /// Payload bytes in those frames.
    pub written_bytes: u64,
    /// Frames whose header the receiver had taken when it made the report.
    pub received: u64,
    /// Keyframe requests received from the controller.
    pub keyframe_requests: u64,
    /// The transport's round-trip estimate; zero until it has one.
    pub rtt_ns: u64,
    /// Frames the capture delivered in the trailing second.
    pub source_fps: u32,
}

/// What the controller needs to know about the encoder and the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlConfig {
    /// The bitrate the encoder was built at, and the ceiling of the target.
    pub bitrate_kbps: u32,
    /// Whether this encoder follows `set_bitrate_kbps`.
    pub bitrate_honoured: bool,
    /// Whether a rebuild at a lower bitrate makes plain frames smaller (a
    /// padding rate control); only then is a rebuild worth its keyframe.
    pub rebuild_shrinks_frames: bool,
}

/// What the controller decided on its latest step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The bitrate to ask of the encoder, kbit/s.
    pub bitrate_kbps: u32,
    /// The frame-rate cap; zero means none.
    pub fps_cap: u32,
    /// Rebuild the encoder at `bitrate_kbps` with this step.
    pub rebuild: bool,
}

/// The controller's view of the link, for the snapshot and the bench. The
/// default is what a sender reports while the controller is switched off.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControlView {
    pub fps_cap: u32,
    pub bitrate_kbps: u32,
    /// The link's delivered rate while it was the limit, frames a second;
    /// zero until the link has been seen to lag.
    pub capacity_fps: f32,
    /// Frames written and not yet received, beyond those on the wire.
    pub queue_frames: f32,
    /// The current probe interval.
    pub probe_interval_ms: u32,
    /// How many rungs the next probe climbs.
    pub climb: u32,
    /// A probe is out and has not been settled by a cut or a later probe.
    pub probing: bool,
    pub cuts: u32,
    pub probes: u32,
    pub rebuilds: u32,
}

/// The frame-rate ladder for a source of `source_fps` frames a second: from
/// [`RUNG_RATIO`] of the source rate down to 1, each rung at most
/// [`RUNG_RATIO`] of the one above and always at least one lower. The top
/// rung sits under the source rate on purpose: a cap equal to the source
/// rate only adds the grid's own jitter, and no cap at all is the rung
/// above the top.
fn rungs(source_fps: u32) -> impl Iterator<Item = u32> {
    let top = ((source_fps as f32 * RUNG_RATIO) as u32).max(1);
    std::iter::successors(Some(top), |&rung| {
        (rung > 1).then(|| ((rung as f32 * RUNG_RATIO) as u32).max(1).min(rung - 1))
    })
}

/// The highest rung at or under `target_fps`.
fn rung_under(source_fps: u32, target_fps: f32) -> u32 {
    rungs(source_fps)
        .find(|&rung| rung as f32 <= target_fps)
        .unwrap_or(1)
}

/// The `count`-th rung above `cap`, or 0 — no cap — when fewer than
/// `count` rungs lie above it.
fn rungs_above(source_fps: u32, cap: u32, count: u32) -> u32 {
    let above: Vec<u32> = rungs(source_fps).filter(|rung| *rung > cap).collect();
    match above.len().checked_sub(count as usize) {
        Some(at) => above[at],
        None => 0,
    }
}

/// The difference between two cumulative readings; a counter that went
/// backwards reads as no change.
fn delta(now: u64, before: u64) -> u64 {
    now.saturating_sub(before)
}

/// The bitrate that leaves [`CAPACITY_MARGIN`] of a link's headroom, from
/// its delivered frames a second and the bytes in an average frame.
fn capacity_kbps(capacity_fps: f32, bytes_per_frame: Option<f32>) -> u32 {
    let Some(bytes) = bytes_per_frame else {
        return 0;
    };
    (CAPACITY_MARGIN * capacity_fps * bytes * 8.0 / 1000.0) as u32
}

/// Decides the frame-rate cap and the bitrate target from receiver reports.
#[derive(Debug)]
pub struct Controller {
    cfg: ControlConfig,
    /// The report the last step was taken on.
    last: Option<Report>,
    fps_cap: u32,
    bitrate_kbps: u32,
    /// The bitrate the encoder was built at, as far as the controller knows.
    built_kbps: u32,
    /// The source rate as last seen, forgetting 2 frames a second a step.
    source_fps: u32,
    /// The link's delivered rate while frames were piling up, frames a
    /// second.
    capacity_fps: Option<f32>,
    /// Frames delivered, and time passed, since the backlog began; the
    /// capacity is their running average.
    spell_received: u64,
    spell_ns: u64,
    bytes_per_frame: Option<f32>,
    queue_frames: f32,
    /// Steps the backlog has been high, and cuts made in that episode.
    high_steps: u32,
    episode_cuts: u32,
    /// Steps a smaller backlog has lasted.
    creep_steps: u32,
    since_cut_ns: u64,
    since_rebuild_ns: u64,
    /// Time the target has been low enough for a rebuild.
    low_target_ns: u64,
    probe_interval_ns: u64,
    /// A probe went out and no cut or later probe has settled it.
    probing: bool,
    /// The cap before that probe, to fall back to if it fails.
    before_probe: u32,
    /// The bitrate target before it, for the same fallback.
    before_bitrate: u32,
    /// How many rungs the next probe climbs.
    climb: u32,
    /// The last cut went below the measured capacity to drain the backlog.
    draining: bool,
    /// `now_ns` of the report the last step was taken on.
    now_ns: u64,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    rebuild_now: bool,
}

impl Controller {
    pub fn new(cfg: ControlConfig) -> Self {
        Self {
            cfg,
            last: None,
            fps_cap: 0,
            bitrate_kbps: cfg.bitrate_kbps,
            built_kbps: cfg.bitrate_kbps,
            source_fps: 0,
            capacity_fps: None,
            spell_received: 0,
            spell_ns: 0,
            bytes_per_frame: None,
            queue_frames: 0.0,
            high_steps: 0,
            episode_cuts: 0,
            creep_steps: 0,
            since_cut_ns: 0,
            since_rebuild_ns: REBUILD_SPACING_NS,
            low_target_ns: 0,
            probe_interval_ns: PROBE_AFTER_NS,
            probing: false,
            before_probe: 0,
            before_bitrate: 0,
            climb: 1,
            draining: false,
            now_ns: 0,
            cuts: 0,
            probes: 0,
            rebuilds: 0,
            rebuild_now: false,
        }
    }

    /// Takes one step on a report that just arrived. The first report only
    /// records a baseline; a report that follows the last step too closely
    /// is left for the next one to complete.
    pub fn step(&mut self, report: &Report) -> Decision {
        self.rebuild_now = false;
        let Some(last) = self.last else {
            self.last = Some(*report);
            self.source_fps = report.source_fps;
            return self.decision();
        };
        let dt_ns = report.now_ns.saturating_sub(last.now_ns);
        if dt_ns < MIN_STEP_NS {
            return self.decision();
        }
        self.last = Some(*report);
        self.now_ns = report.now_ns;
        let dt = dt_ns as f32 / NS_PER_S;

        let written = delta(report.written, last.written);
        let received = delta(report.received, last.received);
        let requests = delta(report.keyframe_requests, last.keyframe_requests);
        let written_fps = written as f32 / dt;
        if written > 0 {
            let per_frame = delta(report.written_bytes, last.written_bytes) as f32 / written as f32;
            self.bytes_per_frame = Some(match self.bytes_per_frame {
                None => per_frame,
                Some(old) => old + (per_frame - old) * 0.5,
            });
        }
        self.source_fps = report
            .source_fps
            .max(written_fps as u32)
            .max(self.source_fps.saturating_sub(2));

        // The backlog beyond the frames on the wire, one way.
        let backlog = delta(report.written, report.received) as f32;
        let on_wire = written_fps * report.rtt_ns.max(MIN_RTT_NS) as f32 / NS_PER_S / 2.0;
        self.queue_frames = (backlog - on_wire).max(0.0);
        // While frames pile up the link is the limit, and what it delivered
        // is what it can carry — read off the whole spell of backlog so far,
        // not step by step. One step can bunch frames: a drained backlog
        // leaves in a burst, and the receiver takes headers in batches under
        // load — measured on the real pipeline, 60 frames a second in one
        // step on a link that carries 30, and the cap went right back up
        // into the overload it had just cut out of. A spell cannot: what one
        // report counted late, the next one counts early.
        if self.queue_frames >= 1.0 {
            self.spell_received += received;
            self.spell_ns += dt_ns;
            let delivered = self.spell_received as f32 * NS_PER_S / self.spell_ns as f32;
            // A backlog shorter than MIN_SPELL_NS is one report, bunched or
            // not; the running average becomes the measurement from the
            // second step on.
            if self.spell_ns >= MIN_SPELL_NS {
                self.capacity_fps = Some(delivered);
            }
        } else {
            self.spell_received = 0;
            self.spell_ns = 0;
        }

        if self.queue_frames >= QUEUE_HI_FRAMES {
            self.high_steps += 1;
            self.creep_steps += 1;
        } else {
            self.high_steps = 0;
            if self.queue_frames >= CREEP_FRAMES {
                self.creep_steps += 1;
            } else {
                self.creep_steps = 0;
                self.episode_cuts = 0;
            }
        }
        let creep = self.creep_steps >= CREEP_STEPS;
        let fast = self.high_steps >= CONFIRM_STEPS || (requests > 0 && self.high_steps >= 1);
        // A probe asks whether the link carries more; two steps of any
        // backlog answer no. Measured on the real pipeline, waiting for the
        // ordinary rules let a probe overshoot by half and cost ten frames;
        // cut here and it costs two, with no queue to drain.
        let failed_probe = self.probing && self.creep_steps >= CONFIRM_STEPS;
        if fast || creep || failed_probe {
            self.cut(creep && !fast);
        } else if self.creep_steps == 0 {
            self.since_cut_ns = self.since_cut_ns.saturating_add(dt_ns);
            if self.draining {
                self.restore();
            }
            if self.fps_cap != 0 && self.since_cut_ns >= self.probe_interval_ns {
                self.probe();
            }
        }

        self.since_rebuild_ns = self.since_rebuild_ns.saturating_add(dt_ns);
        let low = self.cfg.rebuild_shrinks_frames
            && !self.cfg.bitrate_honoured
            && (self.bitrate_kbps as f32) < self.built_kbps as f32 * REBUILD_BELOW;
        self.low_target_ns = if low {
            self.low_target_ns.saturating_add(dt_ns)
        } else {
            0
        };
        if low
            && self.low_target_ns >= REBUILD_AFTER_NS
            && self.since_rebuild_ns >= REBUILD_SPACING_NS
        {
            self.built_kbps = self.bitrate_kbps;
            self.since_rebuild_ns = 0;
            self.low_target_ns = 0;
            self.rebuilds += 1;
            self.rebuild_now = true;
        }
        self.decision()
    }

    /// Records what the encoder answered the latest bitrate request
    /// (`Encoder::set_bitrate_kbps`): one that follows the target never
    /// needs a rebuild, one that only pads may. Read at the next step.
    pub fn set_bitrate_honoured(&mut self, honoured: bool) {
        self.cfg.bitrate_honoured = honoured;
    }

    /// Overuse is confirmed: lower the cap to what drains the backlog, and
    /// the bitrate with it. The first cut of an episode halves at most —
    /// unless only a creep was seen, where the link's rate is well measured.
    /// The cut that ends a probe only falls back to where the probe started.
    fn cut(&mut self, creep_only: bool) {
        let failed_probe = self.probing;
        if failed_probe {
            self.probe_interval_ns = (self.probe_interval_ns * 2).min(PROBE_MAX_NS);
            self.climb = 1;
            self.probing = false;
        }
        let capacity = self.capacity_fps.unwrap_or(0.0);
        let settled = capacity * CAPACITY_MARGIN;
        let drained = settled - self.queue_frames / DRAIN_TIME_S;
        let mut rung = rung_under(self.source_fps, drained);
        let mut kbps = capacity_kbps(capacity, self.bytes_per_frame);
        if failed_probe {
            rung = rung.max(self.before_probe);
            // A probe only ever raised the target, so a failed one only
            // lowers it back — not to whatever two steps of backlog read
            // into the capacity, which is too little to measure by.
            kbps = 0;
            self.bitrate_kbps = self.before_bitrate;
        } else if self.episode_cuts == 0 && !creep_only {
            let current = match self.fps_cap {
                0 => (self.source_fps as f32 * RUNG_RATIO) as u32,
                cap => cap,
            };
            rung = rung.max((current as f32 * FIRST_CUT_KEEP) as u32).max(1);
            kbps = kbps.max((self.bitrate_kbps as f32 * FIRST_CUT_KEEP) as u32);
        }
        self.episode_cuts += 1;
        if self.fps_cap == 0 || rung < self.fps_cap {
            self.draining = rung < rung_under(self.source_fps, settled);
            self.fps_cap = rung;
            self.cuts += 1;
            self.since_cut_ns = 0;
        }
        if kbps > 0 {
            self.bitrate_kbps = self.bitrate_kbps.min(kbps);
        }
    }

    /// The backlog is gone: a cap cut below nine tenths of the measured
    /// capacity goes back up to it.
    fn restore(&mut self) {
        self.draining = false;
        let Some(capacity) = self.capacity_fps else {
            return;
        };
        let settled = rung_under(self.source_fps, capacity * CAPACITY_MARGIN);
        if settled > self.fps_cap {
            self.fps_cap = settled;
        }
    }

    /// The backlog is low and no cut came for a probe interval: raise the
    /// cap. A probe that held until now shortens the wait for the next one
    /// and lets it climb further.
    fn probe(&mut self) {
        if self.probing {
            self.probe_interval_ns = (self.probe_interval_ns / 2).max(PROBE_AFTER_NS);
            self.climb = (self.climb * 2).min(MAX_CLIMB);
        }
        let target = rungs_above(self.source_fps, self.fps_cap, self.climb);
        if target == self.fps_cap || (target != 0 && target < self.fps_cap) {
            return;
        }
        self.before_probe = self.fps_cap;
        self.before_bitrate = self.bitrate_kbps;
        self.probing = true;
        self.since_cut_ns = 0;
        self.probes += 1;
        if target == 0 {
            // Above the top rung there is no cap at all, and nothing left
            // to measure.
            self.fps_cap = 0;
            self.bitrate_kbps = self.cfg.bitrate_kbps;
            self.capacity_fps = None;
            self.probe_interval_ns = PROBE_AFTER_NS;
        } else {
            self.fps_cap = target;
            self.bitrate_kbps =
                ((self.bitrate_kbps as f32 / RUNG_RATIO) as u32).min(self.cfg.bitrate_kbps);
        }
    }

    fn decision(&self) -> Decision {
        Decision {
            bitrate_kbps: self.bitrate_kbps,
            fps_cap: self.fps_cap,
            rebuild: self.rebuild_now,
        }
    }

    /// The cap and target in force; zero `fps_cap` means none.
    pub fn decision_now(&self) -> Decision {
        self.decision()
    }

    pub fn view(&self) -> ControlView {
        ControlView {
            fps_cap: self.fps_cap,
            bitrate_kbps: self.bitrate_kbps,
            capacity_fps: self.capacity_fps.unwrap_or(0.0),
            queue_frames: self.queue_frames,
            probe_interval_ms: (self.probe_interval_ns / 1_000_000) as u32,
            climb: self.climb,
            probing: self.probing,
            cuts: self.cuts,
            probes: self.probes,
            rebuilds: self.rebuilds,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const RTT: u64 = 30 * MS;

    fn cfg() -> ControlConfig {
        ControlConfig {
            bitrate_kbps: 8000,
            bitrate_honoured: false,
            rebuild_shrinks_frames: false,
        }
    }

    /// A report at `now_ms` with cumulative readings; 60 frames a second
    /// were written, of 16 700 bytes each, and `received` of them were
    /// received.
    fn report(now_ms: u64, written: u64, received: u64) -> Report {
        Report {
            now_ns: now_ms * MS,
            written,
            written_bytes: written * 16_700,
            received,
            keyframe_requests: 0,
            rtt_ns: RTT,
            source_fps: 60,
        }
    }

    /// Sixty frames a second for `steps` reports 100 ms apart, all
    /// received, from a controller that has already seen `first`.
    fn clean(controller: &mut Controller, first: Report, steps: u32) -> Decision {
        let mut decision = controller.step(&first);
        for i in 1..=steps {
            decision = controller.step(&report(
                first.now_ns / MS + i as u64 * 100,
                first.written + i as u64 * 6,
                first.received + i as u64 * 6,
            ));
        }
        decision
    }

    #[test]
    fn the_ladder_descends_by_a_tenth() {
        assert_eq!(
            rungs(60).collect::<Vec<_>>(),
            vec![
                54, 48, 43, 38, 34, 30, 27, 24, 21, 18, 16, 14, 12, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1
            ]
        );
        assert_eq!(rungs(0).collect::<Vec<_>>(), vec![1]);
        assert_eq!(rungs(3).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(
            rungs(120).take(4).collect::<Vec<_>>(),
            vec![108, 97, 87, 78]
        );
    }

    #[test]
    fn a_rung_is_chosen_from_below_and_raised_from_above() {
        assert_eq!(rung_under(60, 40.0), 38);
        assert_eq!(rung_under(60, 100.0), 54);
        assert_eq!(rung_under(60, 0.2), 1);
        assert_eq!(rungs_above(60, 54, 1), 0);
        assert_eq!(rungs_above(60, 12, 1), 14);
        assert_eq!(rungs_above(60, 12, 2), 16);
        assert_eq!(rungs_above(60, 12, 8), 34);
        assert_eq!(rungs_above(60, 12, 10), 43);
        assert_eq!(rungs_above(60, 12, 12), 54);
        assert_eq!(rungs_above(60, 12, 13), 0);
        assert_eq!(rungs_above(60, 1, 1), 2);
    }
    #[test]
    fn a_failed_probe_falls_back_to_where_it_started() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        // The backlog is gone: the cap cut to 1 goes back to nine tenths of
        // the measured capacity at once.
        now += 100;
        controller.step(&report(now, written, written));
        assert_eq!(controller.decision_now().fps_cap, 18);
        // Two seconds on, the cap probes one rung up, and the target with it.
        let probes = controller.view().probes;
        let bitrate_before = controller.decision_now().bitrate_kbps;
        while controller.view().probes == probes {
            now += 100;
            written += 1;
            controller.step(&report(now, written, written));
            assert!(now < 60_000, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 21);
        assert!(controller.decision_now().bitrate_kbps > bitrate_before);
        // The link stops delivering: one high step is not a cut, the second
        // is, and the probe has failed.
        let cuts = controller.view().cuts;
        let mut lagging = report(now, written, written);
        while controller.view().cuts == cuts {
            lagging.now_ns += 100 * MS;
            lagging.written += 2;
            controller.step(&lagging);
            assert!(lagging.now_ns < 10_000 * MS, "the backlog never confirmed");
        }
        assert_eq!(
            controller.decision_now().fps_cap,
            18,
            "back where it started"
        );
        assert_eq!(
            controller.decision_now().bitrate_kbps,
            bitrate_before,
            "the target too"
        );
        assert_eq!(controller.view().probe_interval_ms, 4_000);
        // Holding at 18, the next probe comes sooner and climbs one rung.
        let probes = controller.view().probes;
        let mut healthy = report(lagging.now_ns / MS, lagging.written, lagging.written);
        while controller.view().probes == probes {
            healthy.now_ns += 100 * MS;
            healthy.written += 1;
            healthy.received = healthy.written;
            controller.step(&healthy);
            assert!(healthy.now_ns < 10_000 * MS, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 21);
        assert_eq!(controller.view().probe_interval_ms, 4_000);
        // That probe held: the next one comes after half the wait and
        // climbs two rungs.
        let probes = controller.view().probes;
        let deadline = healthy.now_ns + 10_000 * MS;
        while controller.view().probes == probes {
            healthy.now_ns += 100 * MS;
            healthy.written += 2;
            healthy.received = healthy.written;
            controller.step(&healthy);
            assert!(healthy.now_ns < deadline, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 27);
        assert_eq!(controller.view().probe_interval_ms, 2_000);
    }
    #[test]
    fn the_first_report_only_records() {
        let mut controller = Controller::new(cfg());
        let decision = controller.step(&report(0, 0, 0));
        assert_eq!(decision.fps_cap, 0);
        assert_eq!(decision.bitrate_kbps, 8000);
        assert_eq!(controller.view().queue_frames, 0.0);
    }

    #[test]
    fn two_reports_within_one_step_count_once() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        controller.step(&report(100, 6, 6));
        // 10 ms later, with a backlog that would confirm at once.
        let decision = controller.step(&report(110, 1000, 6));
        assert_eq!(decision.fps_cap, 0);
        // The next report completes a step measured from the last one taken.
        controller.step(&report(200, 12, 12));
        assert_eq!(controller.view().queue_frames, 0.0);
    }

    #[test]
    fn a_high_backlog_for_two_steps_cuts_and_the_first_cut_halves_at_most() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        // Six frames written a step, one received: the link carries a sixth.
        let mut now = 0;
        let mut written = 0;
        let mut received = 0;
        let mut decisions = Vec::new();
        for _ in 0..3 {
            now += 100;
            written += 6;
            received += 1;
            decisions.push(controller.step(&report(now, written, received)));
        }
        assert_eq!(decisions[0].fps_cap, 0, "one step alone is not overuse");
        assert_eq!(decisions[1].fps_cap, 27);
        assert_eq!(decisions[1].bitrate_kbps, 4000);
        // Still piling up: the next cut goes by the link's delivered rate.
        assert_eq!(decisions[2].fps_cap, 1);
        assert_eq!(decisions[2].bitrate_kbps, 1202);
    }

    #[test]
    fn a_keyframe_request_on_a_high_backlog_confirms_at_once() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        let mut now = 100;
        let mut written = 6;
        let mut received = 1;
        assert_eq!(controller.step(&report(now, written, received)).fps_cap, 0);
        now += 100;
        written += 6;
        received += 1;
        let mut report = report(now, written, received);
        report.keyframe_requests = 1;
        assert_eq!(controller.step(&report).fps_cap, 27);
    }

    /// Drives the controller through a link that carries a third of a
    /// 60 fps stream for two seconds: three cuts, the cap on the floor.
    fn through_a_cut(controller: &mut Controller) -> (u64, u64) {
        controller.step(&report(0, 0, 0));
        let mut now = 0;
        let mut written = 0;
        for _ in 0..20 {
            now += 100;
            written += 6;
            controller.step(&report(now, written, written / 3));
        }
        assert_eq!(controller.decision_now().fps_cap, 1);
        (now, written)
    }

    #[test]
    fn a_failed_probe_doubles_the_interval() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        let mut received = written;
        for doubled in [4_000u32, 8_000, 8_000] {
            // The link carries everything again: the backlog clears and
            // the cap probes up.
            let probes = controller.view().probes;
            while controller.view().probes == probes {
                now += 100;
                written += u64::from(controller.decision_now().fps_cap) / 10;
                received = written;
                controller.step(&report(now, written, received));
                assert!(now < 400_000, "the controller never probed");
            }
            // The probe fails: the link stops delivering until the cut.
            let cuts = controller.view().cuts;
            while controller.view().cuts == cuts {
                now += 100;
                written += 1;
                controller.step(&report(now, written, received));
                assert!(now < 400_000, "the controller never cut");
            }
            assert_eq!(controller.view().probe_interval_ms, doubled);
        }
    }
    #[test]
    fn probes_come_every_two_seconds_while_they_hold() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        let mut probes_seen = controller.view().probes;
        let mut waits = Vec::new();
        let mut last_probe_at = now;
        while waits.len() < 4 {
            now += 100;
            written += u64::from(controller.decision_now().fps_cap) / 10;
            controller.step(&report(now, written, written));
            if controller.view().probes > probes_seen {
                probes_seen = controller.view().probes;
                waits.push(now - last_probe_at);
                last_probe_at = now;
            }
            assert!(now < 60_000, "the controller never probed");
        }
        assert_eq!(waits, vec![2_000, 2_000, 2_000, 2_000]);
        assert_eq!(controller.view().probe_interval_ms, 2_000);
    }
    #[test]
    fn a_clean_link_is_never_cut_or_measured() {
        let mut controller = Controller::new(cfg());
        let decision = clean(&mut controller, report(0, 0, 0), 200);
        assert_eq!(decision.fps_cap, 0);
        assert_eq!(decision.bitrate_kbps, 8000);
        let view = controller.view();
        assert_eq!(view.cuts, 0);
        assert_eq!(view.capacity_fps, 0.0);
        assert_eq!(view.probe_interval_ms, 2000);
    }

    #[test]
    fn a_rebuild_is_asked_for_a_persistent_low_target_and_only_once() {
        let mut config = cfg();
        config.rebuild_shrinks_frames = true;
        let mut controller = Controller::new(config);
        controller.step(&report(0, 0, 0));
        let mut now = 0;
        let mut written = 0;
        let mut rebuilds = Vec::new();
        for i in 0..400 {
            now += 100;
            written += 6;
            // A link carrying a sixth of the stream, for thirty seconds.
            let received = if i < 300 { written / 6 } else { written };
            let decision = controller.step(&report(now, written, received));
            if decision.rebuild {
                rebuilds.push((now, decision.bitrate_kbps));
            }
        }
        assert_eq!(rebuilds, vec![(5_100, 1_202)]);
    }

    #[test]
    fn an_honoured_encoder_or_a_padding_free_one_is_never_rebuilt() {
        for (honoured, shrinks) in [(true, true), (false, false)] {
            let mut config = cfg();
            config.rebuild_shrinks_frames = shrinks;
            config.bitrate_honoured = honoured;
            let mut controller = Controller::new(config);
            controller.step(&report(0, 0, 0));
            let mut now = 0;
            let mut written = 0;
            for _ in 0..300 {
                now += 100;
                written += 6;
                let decision = controller.step(&report(now, written, written / 8));
                assert!(!decision.rebuild);
            }
        }
    }

    #[test]
    fn a_bunched_report_does_not_read_as_a_faster_link() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        // Five steps of a link that carries 20 frames a second, its fourth
        // report arriving late with the fifth. Read step by step the last
        // sample is 40 frames a second and the estimate 25; over the spell
        // the link delivered what it delivered.
        let mut written = 0;
        let mut received = 0;
        for (step, delivered) in [2, 2, 2, 0, 4].iter().enumerate() {
            written += 6;
            received += *delivered;
            controller.step(&report(100 * (step as u64 + 1), written, received));
            assert!(controller.view().queue_frames >= 1.0);
        }
        assert_eq!(controller.view().capacity_fps, 20.0);
        // A spell that ends forgets its count: the next one starts afresh.
        controller.step(&report(600, 36, 36));
        assert_eq!(controller.view().queue_frames, 0.0);
        // One frame a second for one step: a single report, not yet a spell.
        controller.step(&report(700, 42, 37));
        assert_eq!(controller.view().capacity_fps, 20.0);
        controller.step(&report(800, 48, 38));
        assert_eq!(controller.view().capacity_fps, 10.0);
    }

    #[test]
    fn the_encoders_answer_is_read_at_the_next_step() {
        // A link carrying a sixth of the stream, for forty seconds.
        let run = |answer_at: Option<u32>| {
            let mut config = cfg();
            config.rebuild_shrinks_frames = true;
            let mut controller = Controller::new(config);
            controller.step(&report(0, 0, 0));
            let mut now = 0;
            let mut written = 0;
            let mut rebuilds = Vec::new();
            for step in 0..400 {
                now += 100;
                written += 6;
                if let Some(at) = answer_at
                    && at == step
                {
                    // The encoder's answer arrived with a report.
                    controller.set_bitrate_honoured(true);
                }
                let decision = controller.step(&report(now, written, written / 6));
                if decision.rebuild {
                    rebuilds.push(now);
                }
            }
            rebuilds
        };
        // The encoder follows: never a rebuild, whenever the answer comes.
        assert!(run(Some(0)).is_empty());
        assert!(run(Some(20)).is_empty());
        // An encoder that only pads: one, five seconds after the target
        // went low.
        assert_eq!(run(None), vec![5_100]);
    }

    #[test]
    fn counters_that_go_backwards_read_as_no_change() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 1000, 1000));
        let decision = controller.step(&report(100, 6, 2));
        assert_eq!(decision.fps_cap, 0);
        assert!(controller.view().queue_frames.is_finite());
    }

    #[test]
    fn a_static_source_keeps_its_source_rate_for_a_while() {
        let mut controller = Controller::new(cfg());
        let mut report = report(0, 0, 0);
        report.source_fps = 60;
        controller.step(&report);
        // Nothing captured, nothing written: the rate is remembered and
        // fades by two frames a second a step.
        report.source_fps = 0;
        report.now_ns += 100 * MS;
        controller.step(&report);
        assert_eq!(controller.source_fps, 58);
    }
}
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --lib control -j 6 && timeout 900 cargo test -p yq-core --test control_sim -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: `control::tests` 的 16 条通过（梯子每档降一成、从下方选档与从上方抬档、第一份报告只记基线、两份报告并作一步、积压两步才砍且第一刀最多减半、关键帧请求叠在积压上立即确认、失败的探测退回原档并把间隔翻倍、码率目标也退回原处、撑住的探测把间隔减半、干净的链路从不砍也从不量容量、重建只请求一次、守码率的编码器和填充的编码器都不重建、成批到达的报告不读成更快的链路、编码器的回答在下一步被读、计数倒退当作没变、源帧率先记后忘）。仿真 10 个场景通过，全文件不到 1 秒：余量十倍的链路从不设限；4 Mbit/s 的链路 0.5 秒内砍下去、5 秒后每一秒送达 ≥ 18 帧、积压 ≤ 150KB；20 → 3 → 20 Mbit/s 的塌陷里积压峰值 ≤ 300KB、30 秒时回到不设限；余量一半的链路上周期关键帧不引起砍；空积压上的丢包不动上限；静止画面不砍；探测间隔 ≥ 400ms 且不过冲；填充的编码器在慢链路上只重建一次；守码率的编码器从不重建；每秒降 2 Mbit/s 到只剩 4% 余量的链路被跟住，积压 ≤ 150KB。clippy 无警告。调参时 `YQ_SIM_TRACE=1 cargo test -p yq-core --test control_sim -j 6 -- --exact <场景名> --nocapture` 打印每一步的状态。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core/src/media/control.rs crates/yq-core/src/media/mod.rs crates/yq-core/tests/control_sim.rs
git commit -m "feat(core): the adaptation controller, pure logic, and its link simulation"
```

---

### Task 12: 关键帧不因大而作废：接收端给关键帧自己的时限

计划 A 的接收规则是：一帧的负载在头部到达后 60ms（`ReceiverConfig::frame_deadline`）没到齐就作废、记一次失步、要一条关键帧。这条规则对关键帧不成立：本机硬件编码器的一条 1080p H.264 关键帧，内容丰富时约 96KB，在慢于约 13Mbit/s 的链路上不可能 60ms 内到齐；作废它再要一条，来的同样大，流一旦失步就再也回不来。损伤链路上实测（`Profile::capped(4, 7)`，30fps，96KB 的关键帧配 4KB 的普通帧，60 帧，release）：改之前解码 0 帧、作废 42 次、关键帧请求 31 次；改之后首帧 263ms 上屏、解码 55 帧、作废 0 次、请求 0 次。所以接收端给关键帧自己的时限 `ReceiverConfig::keyframe_deadline`，取跨帧阻塞的上界（暂定 1 秒，见全局约束）；普通帧仍是 60ms——`an_ordinary_frame_past_its_deadline_is_still_abandoned` 钉住这一点，`a_keyframe_past_its_own_deadline_is_abandoned` 钉住上界本身。

这条改了计划 A 的接收规则，留给用户确认（全局约束"关键帧不因大而作废"）。它还让计划 A 的两条既有测试各改一处配置：它们靠"关键帧在帧时限内被作废"制造被叫停的流，钉的其实是作废之后写端怎样收尾，与关键帧的耐心无关，所以给它们自己的 `keyframe_deadline`（Step 3 末尾）。

**Files:**
- Modify: `crates/yq-core/src/media/recv.rs`、`crates/yq-core/tests/end_to_end_loopback.rs`、`crates/yq-core/tests/receiver_pipeline.rs`
- Create: `crates/yq-core/tests/keyframe_patience.rs`

**Interfaces:**
- Consumes: Task 1 的 `yq_core::testutil::connected_pair_on` 与 `Profile::capped(mbps, seed)`；Task 2 的 `ReceiverSnapshot.keyframe_requests`（测试读它）；`recv.rs` 以 Task 5 之后的版本为准——本任务的五处编辑都锚在符号上，与 Task 5 加的冻结计量互不相扰。
- Produces（`yq_core::media::recv`）: `ReceiverConfig` 加 `pub keyframe_deadline: Duration`，默认 `Duration::from_secs(1)`：关键帧负载的时限，从头部到达起算；普通帧仍用 `frame_deadline`。线上不变。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/keyframe_patience.rs`（新文件。假平台经 `connected_pair_on` 上 4Mbit/s 的限速链路，本文件自己的编码器让关键帧和普通帧大小不同；计数在每个构建里都断言，唯一的时间界限——首帧在关键帧时限内上屏——只在 release 里断言，理由见文件头）:

```rust
//! A keyframe is never abandoned for being big. Nothing after it can
//! decode without it, and asking for another one only brings a frame just
//! as large: on a link slower than roughly 13 Mbit/s a 96 KB H.264 keyframe
//! cannot arrive within the 60 ms frame deadline, and a stream that lost
//! sync could never get it back — measured on the impaired link, with a
//! 96 KB keyframe on a 4 Mbit/s link no frame was ever decoded while the
//! keyframe requests kept going out. A keyframe therefore gets its own
//! deadline, the bound on cross-frame blocking (1 s), and ordinary frames
//! keep the 60 ms one.
//!
//! The fake platform streams through `connected_pair_on` onto a rate-capped
//! link, and an encoder of this file's own gives keyframes and ordinary
//! frames different sizes. The counts assert in every build; the one
//! timing bound (the first frame presented within the keyframe deadline)
//! asserts in release only — a debug build runs the pipeline an order of
//! magnitude slower and would measure the machine (R47).

use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::platform::{CapturedFrame, EncodedBytes, Encoder, PlatformError};
use yq_core::protocol::{Codec, ReceiverReport};
use yq_core::testutil::*;
use yq_core::transport::impair::Profile;

/// A keyframe on the wire: about what the hardware H.264 encoder puts out
/// for a rich 1080p frame (96 KB), 190 ms on a 4 Mbit/s link — three frame
/// deadlines.
const KEYFRAME_BYTES: usize = 96 * 1024;

/// An ordinary frame small enough to arrive in a few milliseconds on the
/// same link.
const FRAME_BYTES: usize = 4 * 1024;

/// An ordinary frame too big for its own deadline: 80 ms on a 4 Mbit/s
/// link.
const BIG_FRAME_BYTES: usize = 40 * 1024;

/// A keyframe no link of this file can carry in a second: 1.6 s on
/// 4 Mbit/s.
const HUGE_KEYFRAME_BYTES: usize = 800 * 1024;

/// The slot between two frames of a run, in ms: 30 fps.
const SLOT_MS: u64 = 33;

/// Frames pushed per run: 2 s at [`SLOT_MS`], 6 s at [`SLOW_SLOT_MS`].
const FRAMES: u64 = 60;

/// The slot of the run that must not overload the link: 40 KiB frames
/// every 100 ms are 3.2 Mbit/s, under the link's 4.
const SLOW_SLOT_MS: u64 = 100;

/// A 4 Mbit/s link with a 100 ms buffer, nothing else impaired.
fn link() -> Profile {
    Profile::capped(4, 7)
}

/// An encoder whose keyframes and other frames have different sizes.
struct SizedEncoder {
    keyframe_bytes: usize,
    frame_bytes: usize,
}

impl Encoder for SizedEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        let size = if force_keyframe {
            self.keyframe_bytes
        } else {
            self.frame_bytes
        };
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data: vec![0u8; size],
            encode_done_ns: monotonic_ns(),
        })
    }
}

struct Stream {
    control: FakeCaptureControl,
    sender: SenderHandle,
    receiver: ReceiverHandle,
    snap: tokio::sync::watch::Receiver<ReceiverSnapshot>,
}

async fn stream_on(keyframe_bytes: usize, frame_bytes: usize) -> Stream {
    let (remote, session, _network) = connected_pair_on(link()).await;
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::ZERO;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        SizedEncoder {
            keyframe_bytes,
            frame_bytes,
        },
        SenderConfig::default(),
    )
    .unwrap();
    Stream {
        control,
        sender,
        snap: receiver.snapshot.clone(),
        receiver,
    }
}

/// Pushes `FRAMES` frames, one every `slot_ms`, lets what is in flight
/// land for a while, and returns when the first frame was presented (on
/// the local clock, from the run's start), the receiver's counters, and
/// when the run ended.
async fn run(stream: &Stream, slot_ms: u64) -> (Option<u64>, ReceiverReport, u64) {
    let started_ns = monotonic_ns();
    let start = tokio::time::Instant::now();
    for i in 0..FRAMES {
        stream.control.push_frame();
        let slot = Duration::from_millis(slot_ms * (i + 1));
        tokio::time::sleep_until(start + slot).await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let first_presented_ns = stream
        .receiver
        .drain_traces()
        .iter()
        .map(|trace| trace.submitted_ns)
        .min();
    let ended_ns = monotonic_ns();
    let snapshot = stream.snap.borrow();
    (
        first_presented_ns.map(|at| at.saturating_sub(started_ns)),
        snapshot.report.clone(),
        ended_ns.saturating_sub(started_ns),
    )
}

async fn stop(stream: Stream) {
    stream.sender.stop();
    stream.receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        stream.sender.join().await.unwrap();
        stream.receiver.join().await.unwrap();
    })
    .await;
    assert!(stopped.is_ok(), "the pipelines did not stop within 10 s");
}

/// The first presentation must land within the keyframe deadline; release
/// only (see the module notes).
#[cfg(not(debug_assertions))]
fn assert_first_frame_within(first_presented_ns: Option<u64>, ended_ns: u64) {
    let first = first_presented_ns.expect("a frame was presented");
    assert!(
        first < 1_000_000_000,
        "the first frame took {} ms",
        first / 1_000_000
    );
}

#[cfg(debug_assertions)]
fn assert_first_frame_within(_first: Option<u64>, _ended: u64) {}

#[tokio::test]
async fn a_keyframe_too_big_for_the_frame_deadline_still_decodes() {
    let stream = stream_on(KEYFRAME_BYTES, FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOT_MS).await;
    println!(
        "keyframe {KEYFRAME_BYTES} B: first presented {:?}, decoded {}, late {}, dropped_stale {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        report.dropped_stale,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_first_frame_within(first_presented_ns, ended_ns);
    assert_eq!(report.late, 0, "nothing was abandoned as late");
    assert_eq!(stream.snap.borrow().keyframe_requests, 0);
    assert!(
        report.decoded >= FRAMES / 2,
        "only {} of {FRAMES} frames decoded",
        report.decoded
    );
    stop(stream).await;
}

#[tokio::test]
async fn an_ordinary_frame_past_its_deadline_is_still_abandoned() {
    let stream = stream_on(KEYFRAME_BYTES, BIG_FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOW_SLOT_MS).await;
    println!(
        "frames {BIG_FRAME_BYTES} B: first presented {:?}, decoded {}, late {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_first_frame_within(first_presented_ns, ended_ns);
    // The keyframe's patience does not extend to ordinary frames: each one
    // of these is voided at the frame deadline and breaks the chain.
    assert!(
        report.late >= 3,
        "only {} frames abandoned late",
        report.late
    );
    let requests = stream.snap.borrow().keyframe_requests;
    assert!(requests >= 1, "no keyframe was asked for");
    // The keyframes do decode — the patience is theirs alone — and little
    // else: what decodes is a keyframe asked for after a break.
    assert!(report.decoded >= 1, "no keyframe decoded");
    assert!(
        report.decoded < FRAMES / 2,
        "{} of {FRAMES} frames decoded; the ordinary frames were not abandoned",
        report.decoded
    );
    stop(stream).await;
}

#[tokio::test]
async fn a_keyframe_past_its_own_deadline_is_abandoned() {
    let stream = stream_on(HUGE_KEYFRAME_BYTES, FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOT_MS).await;
    println!(
        "keyframe {HUGE_KEYFRAME_BYTES} B: first presented {:?}, decoded {}, late {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_eq!(report.decoded, 0, "nothing can decode before the keyframe");
    assert!(report.late >= 1, "the keyframe was never abandoned");
    let requests = stream.snap.borrow().keyframe_requests;
    assert!(
        requests >= 1,
        "the abandoned keyframe was not asked for again"
    );
    stop(stream).await;
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test --release -p yq-core --test keyframe_patience -j 6 -- --nocapture`
Expected: `1 passed; 2 failed`。失败的两条都是因为关键帧在 60ms 的帧时限下被作废、流再也回不来——`a_keyframe_too_big_for_the_frame_deadline_still_decodes` 在首帧处 panic（`a frame was presented`），`an_ordinary_frame_past_its_deadline_is_still_abandoned` 同样一帧都没上屏（`no keyframe decoded`）；`a_keyframe_past_its_own_deadline_is_abandoned` 本来就过。打印形如`keyframe 98304 B: first presented None, decoded 0, late 42, dropped_stale 1, keyframe requests 31; run 3483 ms`、`frames 40960 B: first presented None, decoded 0, late 60, keyframe requests 62; run 7504 ms`（作废与请求的个数每次运行略有出入）。

- [ ] **Step 3: 实现**

`crates/yq-core/src/media/recv.rs`，五处编辑（右边是改后的原文）:

- 模块注释第 2 单元（read task）补上关键帧的分支。把:

```rust
//! 2. **read task** (`tokio::spawn`, one per frame): `read_payload` under
//!    `frame_deadline`. `read_payload` consumes the stream: the `RecvStream`
//!    drops as soon as it returns, which sends STOP(0) and frees one of the
//!    100 unidirectional stream slots iroh allows per connection — hoarding
//!    streams would block the sender's `open_uni`. A complete frame goes
//!    into the slot (newest wins; the evicted one counts as `dropped_stale`
//!    and records a break point) carrying `recv_done_ns`, the moment its
//!    payload was complete — the report's `capture_to_recv_ms` and
```

换成:

```rust
//! 2. **read task** (`tokio::spawn`, one per frame): `read_payload` under
//!    `frame_deadline` — or under `keyframe_deadline` for a keyframe, which
//!    is never abandoned for being big: nothing after it can decode without
//!    it and the next one would be just as large. `read_payload` consumes
//!    the stream: the `RecvStream`
//!    drops as soon as it returns, which sends STOP(0) and frees one of the
//!    100 unidirectional stream slots iroh allows per connection — hoarding
//!    streams would block the sender's `open_uni`. A complete frame goes
//!    into the slot (newest wins; the evicted one counts as `dropped_stale`
//!    and records a break point) carrying `recv_done_ns`, the moment its
//!    payload was complete — the report's `capture_to_recv_ms` and
```
- `ReceiverConfig` 在 `frame_deadline` 之后加字段（连同它后面那个字段的文档一起给出，锚点才唯一）。把:

```rust
    pub frame_deadline: Duration,
    /// How often the report task sends [`ReceiverReport`] and refreshes the
    /// snapshot.
    pub report_interval: Duration,
```

换成:

```rust
    pub frame_deadline: Duration,
    /// How long a keyframe's payload may take to arrive instead: far longer
    /// than [`ReceiverConfig::frame_deadline`], because a keyframe is never
    /// abandoned for being big — nothing after it can decode without it and
    /// the next one would be just as large. Waiting costs time, bounded by
    /// this; it is the bound on cross-frame blocking.
    pub keyframe_deadline: Duration,
    /// How often the report task sends [`ReceiverReport`] and refreshes the
    /// snapshot.
    pub report_interval: Duration,
```
- `Default` 里给初值。把:

```rust
            frame_deadline: Duration::from_millis(60),
            report_interval: Duration::from_millis(100),
```

换成:

```rust
            frame_deadline: Duration::from_millis(60),
            keyframe_deadline: Duration::from_secs(1),
            report_interval: Duration::from_millis(100),
```
- `read_task` 多收一个时限，按帧的种类取预算。把:

```rust
async fn read_task(
    pipeline: Arc<Pipeline>,
    stream: FrameStream,
    header_ns: u64,
    frame_deadline: Duration,
) {
    // FrameHeader 不带 Copy：read_payload 按值拿走整条流，头部先克隆出来
    let header = stream.header.clone();
    let deadline = Instant::now() + frame_deadline;
```

换成:

```rust
async fn read_task(
    pipeline: Arc<Pipeline>,
    stream: FrameStream,
    header_ns: u64,
    frame_deadline: Duration,
    keyframe_deadline: Duration,
) {
    // FrameHeader 不带 Copy：read_payload 按值拿走整条流，头部先克隆出来
    let header = stream.header.clone();
    // 关键帧不因大而作废：它之后的帧没有它都解不了，再要一条也一样大。
    // 等它的代价只是时间，有自己的上界
    let budget = if header.is_keyframe() {
        keyframe_deadline
    } else {
        frame_deadline
    };
    let deadline = Instant::now() + budget;
```
- `run_receiver` 里起 read task 的调用点把两个时限都传下去。把:

```rust
                    cfg.frame_deadline,
                ));
```

换成:

```rust
                    cfg.frame_deadline,
                    cfg.keyframe_deadline,
                ));
```

计划 A 的两条既有测试给它们自己的关键帧时限（测试的意图不变：被作废的流怎样收尾）:

- `crates/yq-core/tests/end_to_end_loopback.rs`（`stopped_writer_finishes_cleanly`；它上面那段文档注释补一句"关键帧的时限也配成 30ms，默认是 1 秒"），把这一处配置换成:

```rust
        ReceiverConfig {
            frame_deadline: Duration::from_millis(30),
            // 这五条慢流都是关键帧，默认等的是关键帧自己的 1 秒时限：这里
            // 同样压到 30ms。本条测试钉的是被作废的流怎样收尾，与关键帧
            // 的耐心无关
            keyframe_deadline: Duration::from_millis(30),
            ..ReceiverConfig::default()
```
- `crates/yq-core/tests/receiver_pipeline.rs`（`late_frame_is_stopped_and_counted`；`open_video` 那行上面补三行中文注释，说明这条流是关键帧、时限同样压到 50ms），把这一处配置换成:

```rust
        ReceiverConfig {
            frame_deadline: Duration::from_millis(50),
            keyframe_deadline: Duration::from_millis(50),
            ..ReceiverConfig::default()
```

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test --release -p yq-core --test keyframe_patience --test end_to_end_loopback --test receiver_pipeline -j 6 -- --nocapture && timeout 1800 cargo test -p yq-core -j 6 --no-fail-fast && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: release 里三个套件全过（`keyframe_patience` 3 条、`end_to_end_loopback` 4 条、`receiver_pipeline` 19 条——计划 A 的 16、计划 B 的 1、Task 5 的 2；本车道没有计划 B 的那条，量到的是 18 条）。`keyframe_patience` 每条打印一行，release 实测：`keyframe 98304 B: first presented Some(263), decoded 55, late 0, dropped_stale 0, keyframe requests 0; run 3496 ms`；`frames 40960 B: first presented Some(265), decoded 3, late 57, keyframe requests 41; run 7505 ms`——关键帧解了，迟到的普通帧照样作废（`late` 57 次）；`keyframe 819200 B: first presented None, decoded 0, late 18, keyframe requests 18; run 3483 ms`——超过自己时限的关键帧也作废。debug 里整 crate 全过（`--no-fail-fast` 不在第一个失败的套件处停下），clippy 零警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "fix(core): a keyframe is never abandoned for being big"
```

---

### Task 7: 自适应接进发送端：第六个执行单元

Task 6 的控制器到这一步还只是纯逻辑。本任务把它接进发送管线：`SenderConfig::adapt` 打开时，管线多一个执行单元（adapt task），每收到一份接收端报告就走一步控制器，把它的决定落下去——帧率上限写进采集线程每个循环都读的那个原子量（Task 3 的 `fps_cap_ns`，本机上唯一即时有效的杠杆），码率目标和重建请求放进两个槽，由编码线程在编下一帧之前取走（Task 4 的 `Encoder::set_bitrate_kbps` / `rebuild_at`）；编码器对码率请求的回答由同一个单元读回给控制器（`Controller::set_bitrate_honoured`），它据此决定要不要重建。重建后的那一帧被标成关键帧，接收端在它上面就地重同步。统计任务让 `SenderStats.target_bitrate_kbps` 随控制器走，快照带上控制器的视图（`SenderSnapshot.control`）和源帧率。关着的时候（默认）管线与原来逐字节相同：没有第六个单元，控制器是 `None`，什么都不问编码器。

在损伤链路上实测（`Profile::capped(2, 7)`——2 Mbit/s，约 30 帧/秒的 8 KiB 帧；源 62 帧/秒；release，集成副本上）：自适应关着时 4 秒里解码 3–5 帧、作废 131–138 帧（与 Task 2 量到的一致）；开着时 0.5 秒内第一刀，之后上限跟着链路落在 23–28 帧/秒，排空之后收到的帧几乎全部解码上屏，积压不超过几帧。接线本身靠假平台钉住：码率请求一路降到 8000 以下、填充型编码器被重建一次（重建后那一帧是关键帧）、干净链路上一次都不砍、关着时一个请求都没有。

真实管线还教了控制器两件事，已经改回 Task 6（以 Task 6 的文本为准）：接收端的"收到"是它取到帧头时计数的，负载之下成批到达，一步里能量出 60 帧/秒而链路只装得下 30——所以容量按整段积压期累计着读；探测超调之后等普通的规则来砍太慢，一次探测失败要赔十来帧——所以探测期间两步的积压就判失败。

基准的进程内场景（Task 8）拿真实的 1080p 合成帧又量了一轮：8000 kbps 的流过 4 Mbit/s 的链路，自适应关着时 30 秒 0 帧上屏（按需关键帧请求 298–319 次——过载之下"每个迟到帧触发一次按需关键帧"是放大器）；开着时上屏 794–1141 帧，稳定窗口之后呈现率 93–100%，稳在 21 帧/秒到不限帧率之间——触发重建的那一次直接回到 60 帧/秒。探测冲到 43–55 帧/秒再被砍回来，每次 7–14 帧作废。数字与含义在 Task 8 的 Step 6 和 `planc-probe-facts.md` 第四节末尾。

**Files:**
- Modify: `crates/yq-core/src/media/send.rs`、`crates/yq-app-desktop/src/controlled.rs`、`crates/yq-bench/src/controlled.rs`
- Create: `crates/yq-core/tests/adaptation.rs`

**Interfaces:**
- Consumes: Task 6 的 `yq_core::media::control::{Controller, ControlConfig, ControlView, Report, Decision}`（含 `Controller::set_bitrate_honoured`）；Task 2 的 `SenderSnapshot.keyframe_requests`、`ControlledSession::rtt() -> Option<Duration>`、既有的 `ControlledSession::subscribe_control`（报告在控制流上到达）；Task 3 的 `Pipeline.fps_cap_ns` 与 `fps_cap_interval_ns`；Task 4 的 `Encoder::set_bitrate_kbps` / `rebuild_at`（都带默认实现，任何编码器不用改就能编译）；既有的 `ControlMessage::ReceiverReport`、`LatestSlot`、`lock_shared`、`WINDOW_NS`。
- Produces（`yq_core::media::send`）:
  - `SenderConfig` 加 `pub adapt: bool`（默认 `false`）与 `pub rebuild_shrinks_frames: bool`（默认 `true`：默认的编码器按码率填充）
  - `SenderSnapshot` 加 `pub control: ControlView`（自适应关着时是 `ControlView::default()`）与 `pub source_fps: u32`（采集在刚过去的一秒里交出的帧数；关着时 0）
  - `SenderStats.target_bitrate_kbps`：自适应关着时是配置的码率，开着时随控制器的决定（每 100 ms 刷新）
  - 自适应开着时 `SenderHandle::set_fps_cap` 在下一份报告到达时被控制器覆盖
  - 线上不变。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/adaptation.rs`（新文件。假平台经 Task 1 的 `connected_pair_on` 上限速链路，本文件自己的编码器把每个码率和重建请求记下来；计数在每个构建里都断言，跟管线跑得多快有关的——上限跟到哪里、排空之后多少帧解码、干净链路根本不碰——只在 release 里断言，理由见文件头）:

```rust
//! The adaptation controller wired into the sender (`SenderConfig::adapt`).
//! Without it a sender on a link slower than its source writes every frame
//! anyway: the queue lives in the transport and the picture gets older and
//! older, and on a rate-capped link the link drops what it cannot carry —
//! measured on a 2 Mbit/s link with 8 KiB frames at 60 fps, 1 of 300 frames
//! decoded. With it the sender follows the link down: the fps cap comes from
//! the controller (`crate::media::control`), the bitrate target reaches the
//! encoder, and an encoder that only pads is rebuilt once at the lower
//! target, on a keyframe.
//!
//! The counts assert in every build. What depends on how fast the pipelines
//! run — the cap a link is followed to and the frames decoded once it
//! settled, and that a clean link is left alone at all — asserts in release
//! only: a debug build runs the pipeline an order of magnitude slower and
//! would measure the machine (R47). The helpers the release-only tests
//! alone use are therefore unused in a debug build.
#![allow(
    dead_code,
    reason = "the release-only tests' helpers are unused in debug"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::media::control::ControlView;
use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::platform::{CapturedFrame, EncodedBytes, Encoder, PlatformError};
use yq_core::protocol::Codec;
use yq_core::testutil::*;
use yq_core::transport::impair::{ImpairNetwork, Profile};

/// The slot between two frames of a run, in ms: the bench's 60 Hz cadence.
const SLOT_MS: u64 = 16;

/// Frames a second the runs push, by that slot.
const SOURCE_FPS: u64 = 1000 / SLOT_MS;

/// The link a run streams over: none impaired (the plain loopback pair), or
/// one of the impaired link's profiles.
enum Link {
    Loopback,
    Impaired(Profile),
}

/// Everything the encoder was asked, and whether the frame after each
/// rebuild was a keyframe. Behind an `Arc` so the test reads it while the
/// pipeline owns the encoder.
#[derive(Debug, Default)]
struct Requests {
    bitrates: Vec<u32>,
    rebuilds: Vec<u32>,
    keyed_after_rebuild: Vec<bool>,
}

/// An encoder of the kind the reference machine has: it accepts a bitrate
/// request and does not follow it — `Ok(false)`, as the hardware encoder
/// pads to the bitrate it was built at — and it rebuilds without error.
/// Frames are zero padding of `frame_bytes`; every request is written down.
struct RecordingEncoder {
    frame_bytes: usize,
    requests: Arc<Mutex<Requests>>,
    /// A rebuild was served since the last frame was encoded.
    rebuilt: bool,
}

fn recording(requests: Arc<Mutex<Requests>>, frame_bytes: usize) -> RecordingEncoder {
    RecordingEncoder {
        frame_bytes,
        requests,
        rebuilt: false,
    }
}

impl Encoder for RecordingEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        if self.rebuilt {
            self.requests
                .lock()
                .unwrap()
                .keyed_after_rebuild
                .push(force_keyframe);
            self.rebuilt = false;
        }
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data: vec![0u8; self.frame_bytes],
            encode_done_ns: monotonic_ns(),
        })
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<bool, PlatformError> {
        self.requests.lock().unwrap().bitrates.push(bitrate_kbps);
        Ok(false)
    }

    fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
        self.requests.lock().unwrap().rebuilds.push(bitrate_kbps);
        self.rebuilt = true;
        Ok(())
    }
}

struct Stream {
    control: FakeCaptureControl,
    sender: SenderHandle,
    receiver: ReceiverHandle,
    snap: tokio::sync::watch::Receiver<ReceiverSnapshot>,
    /// The impaired link, kept alive for the run.
    _network: Option<Arc<ImpairNetwork>>,
}

async fn stream_on<E: Encoder + 'static>(link: Link, encoder: E, adapt: bool) -> Stream {
    let (remote, session, network) = match link {
        Link::Loopback => {
            let (remote, session) = connected_pair().await;
            (remote, session, None)
        }
        Link::Impaired(profile) => {
            let (remote, session, network) = connected_pair_on(profile).await;
            (remote, session, Some(network))
        }
    };
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder,
        SenderConfig {
            adapt,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    Stream {
        control,
        sender,
        snap: receiver.snapshot.clone(),
        receiver,
        _network: network,
    }
}

/// Both ends' counters at one moment of a run.
struct Sample {
    at_ms: u64,
    sender: SenderSnapshot,
    receiver: ReceiverSnapshot,
}

/// Pushes frames at [`SOURCE_FPS`] for `seconds`, sampling both ends twice
/// a second.
async fn run(stream: &Stream, seconds: u64) -> Vec<Sample> {
    let start = tokio::time::Instant::now();
    let started_ns = monotonic_ns();
    let mut samples = Vec::new();
    for i in 0..seconds * SOURCE_FPS {
        stream.control.push_frame();
        tokio::time::sleep_until(start + Duration::from_millis(SLOT_MS * (i + 1))).await;
        if i % (SOURCE_FPS / 2) == SOURCE_FPS / 2 - 1 {
            samples.push(Sample {
                at_ms: (monotonic_ns() - started_ns) / 1_000_000,
                sender: stream.sender.snapshot.borrow().clone(),
                receiver: stream.snap.borrow().clone(),
            });
        }
    }
    samples
}

/// Pushes frames at [`SOURCE_FPS`] until `done` reads true in the sender's
/// snapshot or `within` has passed; returns whether it did.
async fn push_until(
    stream: &Stream,
    done: impl Fn(&SenderSnapshot) -> bool,
    within: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while !done(&stream.sender.snapshot.borrow()) && tokio::time::Instant::now() < deadline {
        stream.control.push_frame();
        tokio::time::sleep(Duration::from_millis(SLOT_MS)).await;
    }
    done(&stream.sender.snapshot.borrow())
}

fn print(samples: &[Sample]) {
    for sample in samples {
        let view = &sample.sender.control;
        let report = &sample.receiver.report;
        println!(
            "{} ms: cap {} queue {:.1} capacity {:.1} fps {} kbps cuts {} probes {} rebuilds {} probing {} | sent {:.0} fps, received {}, decoded {}, stale {}, late {}, presented {}, keyframe requests {}, unsent {}",
            sample.at_ms,
            view.fps_cap,
            view.queue_frames,
            view.capacity_fps,
            view.bitrate_kbps,
            view.cuts,
            view.probes,
            view.rebuilds,
            view.probing,
            sample.sender.stats.sent_fps,
            report.received,
            report.decoded,
            report.dropped_stale,
            report.late,
            sample.receiver.presented,
            sample.sender.keyframe_requests,
            sample.sender.stats.dropped_unsent,
        );
    }
}

/// Stops both pipelines and waits a while for them; a sender whose writer is
/// parked on flow control — a run that overloaded its link — is released
/// only by the connection closing, so the wait is bounded and its outcome
/// is not asserted.
async fn stop(stream: Stream) {
    stream.sender.stop();
    stream.receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        let _ = stream.sender.join().await;
        let _ = stream.receiver.join().await;
    })
    .await;
    if stopped.is_err() {
        println!("the pipelines did not stop within 10 s (a writer parked on flow control)");
    }
}

/// 2 Mbit/s carries 30 of the 62 frames a second that 8 KiB make.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn a_slow_link_is_followed_down() {
    let stream = stream_on(
        Link::Impaired(Profile::capped(2, 7)),
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 8 * 1024,
        },
        true,
    )
    .await;
    let samples = run(&stream, 12).await;
    print(&samples);
    let last = samples.last().unwrap();
    let view = &last.sender.control;
    let first_cut_ms = samples
        .iter()
        .find(|sample| sample.sender.control.cuts > 0)
        .map(|sample| sample.at_ms);
    println!("first cut at {first_cut_ms:?} ms");

    assert!(first_cut_ms.is_some_and(|ms| ms < 2_000), "no cut in 2 s");
    assert!(
        view.capacity_fps > 0.0,
        "the link's capacity was never measured"
    );
    assert!(
        view.queue_frames < 4.0,
        "{} frames still queued after 12 s",
        view.queue_frames
    );
    // From 4 s on the sender is held to the link: always capped, writing
    // well under the source's rate, and never more than a few frames ahead
    // of the receiver. (A probe may sit above what the link carries; the
    // cut that follows is how the controller learns where the ceiling is.)
    let settled = samples
        .iter()
        .position(|sample| sample.at_ms >= 4_000)
        .unwrap();
    let after = &samples[settled..];
    assert!(
        after
            .iter()
            .all(|sample| sample.sender.control.fps_cap != 0),
        "the cap was lifted on a link that carries half the source"
    );
    assert!(
        after
            .iter()
            .all(|sample| sample.sender.stats.sent_fps <= 45.0),
        "the sender still wrote near the source's rate: {:?}",
        after
            .iter()
            .map(|sample| sample.sender.stats.sent_fps)
            .collect::<Vec<_>>()
    );
    assert!(
        after
            .iter()
            .all(|sample| sample.sender.control.queue_frames <= 8.0),
        "the backlog grew again: {:?}",
        after
            .iter()
            .map(|sample| sample.sender.control.queue_frames)
            .collect::<Vec<_>>()
    );
    // What the viewer gets once the sender has settled: of the frames the
    // receiver took, nearly all decode; few are abandoned, none displaced.
    let settled = &samples[settled];
    let received = last.receiver.report.received - settled.receiver.report.received;
    let decoded = last.receiver.report.decoded - settled.receiver.report.decoded;
    let late = last.receiver.report.late - settled.receiver.report.late;
    let stale = last.receiver.report.dropped_stale - settled.receiver.report.dropped_stale;
    println!(
        "after 4 s: {received} received, {decoded} decoded ({:.0}%), {late} abandoned late, {stale} displaced",
        100.0 * decoded as f64 / received as f64
    );
    assert!(
        decoded * 10 >= received * 9,
        "only {decoded} of {received} frames received after 4 s decoded"
    );
    assert!(
        late * 10 <= received * 2,
        "{late} of {received} frames received after 4 s were abandoned late"
    );
    assert!(
        stale * 10 <= received,
        "{stale} of {received} frames received after 4 s were displaced"
    );
    // Which frames the viewer saw: the runs of consecutive sequence numbers.
    let mut seqs: Vec<u64> = stream
        .receiver
        .drain_traces()
        .iter()
        .map(|trace| trace.seq)
        .collect();
    seqs.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for seq in seqs {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == seq => *last = seq,
            _ => runs.push((seq, seq)),
        }
    }
    println!("presented in {} runs: {runs:?}", runs.len());
    stop(stream).await;
}

/// Nothing piles up on a clean link, so nothing is cut, probed or rebuilt,
/// and no bitrate but the construction one is ever asked of the encoder.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn a_clean_link_is_left_alone() {
    let requests = Arc::new(Mutex::new(Requests::default()));
    let stream = stream_on(
        Link::Loopback,
        recording(Arc::clone(&requests), 8 * 1024),
        true,
    )
    .await;
    let samples = run(&stream, 5).await;
    print(&samples);
    let view = &samples.last().unwrap().sender.control;
    assert_eq!(view.cuts, 0);
    assert_eq!(view.probes, 0);
    assert_eq!(view.rebuilds, 0);
    assert_eq!(view.fps_cap, 0);
    // (The capacity may have been read off a frame or two of start-up
    // backlog; what must not happen on a clean link is a cut.)
    assert_eq!(view.bitrate_kbps, 8000);
    {
        let requests = requests.lock().unwrap();
        // The one request a run makes is the construction bitrate, asked at the
        // start so the controller learns whether this encoder follows requests.
        assert!(
            requests.bitrates.iter().all(|kbps| *kbps == 8000),
            "{requests:?}"
        );
        assert!(requests.rebuilds.is_empty(), "{requests:?}");
    }
    stop(stream).await;
}

/// 1 Mbit/s carries under 8 of the 62 frames a second that 16 KiB make: the
/// target stays far below the bitrate the encoder was built at, and an
/// encoder that only pads is rebuilt at it — the next frame a keyframe.
#[tokio::test]
async fn the_bitrate_and_the_rebuild_reach_the_encoder() {
    let requests = Arc::new(Mutex::new(Requests::default()));
    let stream = stream_on(
        Link::Impaired(Profile::capped(1, 7)),
        recording(Arc::clone(&requests), 16 * 1024),
        true,
    )
    .await;
    let rebuilt = push_until(
        &stream,
        |snapshot| snapshot.control.rebuilds >= 1,
        Duration::from_secs(20),
    )
    .await;
    // Let the stats task refresh the snapshot and the encoder serve the
    // request that reached it.
    tokio::time::sleep(Duration::from_millis(500)).await;
    {
        let requests = requests.lock().unwrap();
        println!(
            "bitrates {:?}, rebuilds {:?}, keyframes after rebuild {:?}; view {:?}",
            requests.bitrates,
            requests.rebuilds,
            requests.keyed_after_rebuild,
            stream.sender.snapshot.borrow().control
        );
        assert!(rebuilt, "the controller never asked for a rebuild in 20 s");
        assert!(
            requests.bitrates.iter().any(|kbps| *kbps < 8000),
            "the bitrate target never went down: {:?}",
            requests.bitrates
        );
        assert!(
            requests.bitrates.iter().all(|kbps| *kbps <= 8000),
            "a bitrate above the construction bitrate was asked: {:?}",
            requests.bitrates
        );
        assert!(
            requests
                .rebuilds
                .iter()
                .all(|kbps| requests.bitrates.contains(kbps)),
            "a rebuild came at a bitrate never asked for: {:?} vs {:?}",
            requests.rebuilds,
            requests.bitrates
        );
        assert!(
            requests
                .keyed_after_rebuild
                .iter()
                .all(|keyframe| *keyframe),
            "a frame after a rebuild was not a keyframe: {:?}",
            requests.keyed_after_rebuild
        );
        assert_eq!(
            requests.rebuilds.len(),
            stream.sender.snapshot.borrow().control.rebuilds as usize,
            "the rebuilds the controller counted did not all reach the encoder"
        );
    }
    stop(stream).await;
}

/// With the controller off the pipeline is the one that existed before it:
/// no cap, no request, the configured bitrate reported.
#[tokio::test]
async fn without_the_controller_nothing_is_asked_of_the_encoder() {
    let requests = Arc::new(Mutex::new(Requests::default()));
    let stream = stream_on(
        Link::Impaired(Profile::capped(2, 7)),
        recording(Arc::clone(&requests), 8 * 1024),
        false,
    )
    .await;
    let samples = run(&stream, 4).await;
    let last = samples.last().unwrap();
    println!(
        "off: {:?}, decoded {}, late {}",
        last.sender.control, last.receiver.report.decoded, last.receiver.report.late
    );
    assert_eq!(last.sender.control, ControlView::default());
    assert_eq!(last.sender.source_fps, 0);
    assert_eq!(last.sender.stats.target_bitrate_kbps, 8000);
    {
        let requests = requests.lock().unwrap();
        assert!(requests.bitrates.is_empty(), "{requests:?}");
        assert!(requests.rebuilds.is_empty(), "{requests:?}");
    }
    stop(stream).await;
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 1200 cargo test -p yq-core --test adaptation -j 6`
Expected: 编译失败——`SenderConfig` 没有字段 `adapt`，`SenderSnapshot` 没有字段 `control`（报 `available fields are: stats, last_seq_sent, keyframes, keyframe_requests, running`）。

- [ ] **Step 3: 实现**

`crates/yq-core/src/media/send.rs`，以 Task 2、Task 3 之后的版本为准，十二处编辑（右边是改后的原文）:

- 模块注释（文件头，到 `dropped handle safe.` 那一行）。把:

```rust
//! The controlled-side sender pipeline: capture → encode → write.
//!
//! Five execution units cooperate through two [`LatestSlot`]s of capacity 1
//! and a pair of watch channels, under one rule: latency never accumulates.
//! When a stage falls behind, the older frame is dropped, never queued.
//!
//! 1. **capture thread** (`std::thread`): polls `capture.next_frame` into
//!    the captured slot. With a fps cap set (`SenderConfig::max_fps`,
//!    `SenderHandle::set_fps_cap`) it holds the newest frame and hands it
//!    over when the pacer's grid is due — capture keeps polling, nothing
//!    is dropped; without a cap (the default) every polled frame is handed
//!    over at once. Capture errors are logged and the loop continues;
//!    `DeviceLost` stops the pipeline.
//! 2. **encode thread** (`std::thread`): takes a frame, decides the keyframe
//!    (sequence 0, forced by the controller, or at the configured interval),
//!    encodes, and puts the [`CodedFrame`] into the encoded slot; the frame
//!    evicted there is counted in `dropped_unsent`. 30 consecutive encode
//!    failures stop the pipeline and [`SenderHandle::join`] names the last
//!    error — after a timeout a hardware encoder stays one frame misaligned,
//!    so logging forever is not an option.
//! 3. **writer task** (`tokio::spawn`): takes one frame per `spawn_blocking`
//!    call, opens one unidirectional stream per frame (the receiver frees the
//!    stream's concurrency slot when it drops its `RecvStream`; iroh allows
//!    100 concurrent uni streams per connection), writes the payload and
//!    finishes. `finish` treats an error as success by design: the receiver
//!    drops the stream right after reading the payload, beating our FIN. The
//!    same 30-in-a-row stop rule applies to `open_video`/`write_payload`.
//! 4. **stats task** (`tokio::spawn`): every 100 ms summarizes the trailing
//!    second (encode p50, queue p50, sent fps, drops), sends
//!    [`ControlMessage::SenderStats`] and refreshes the snapshot. It also
//!    watches `session.wait_closed()`: when the connection closes every unit
//!    is stopped and `running` becomes false in the snapshot.
//! 5. **keyframe task** (`tokio::spawn`): applies the controller's
//!    `KeyframeRequest { after_seq }` as `force_key_from = after_seq + 1`.
//!    Every applied request is counted in `keyframe_requests`.
//!
//! The pipeline holds the `Arc<ControlledSession>` for as long as its tasks
//! run: dropping the last endpoint handle would close the connection
//! ungracefully, possibly mid-write.
//!
//! Dropping the [`SenderHandle`] stops the pipeline too: `Drop` signals the
//! same stop flag (idempotent with [`SenderHandle::stop`]) and only signals —
//! it never blocks or joins. The units' threads are detached; every one of
//! them observes the flag within one poll interval (100 ms) and exits on its
//! own, except while parked inside an in-flight transport call or a blocking
//! encode/decode call — see `join`. Between polls it releases the capture and
//! encoder objects it owns. This is what makes a panic unwinding through a
//! dropped handle safe.

```

换成:

```rust
//! The controlled-side sender pipeline: capture → encode → write.
//!
//! Six execution units cooperate through two [`LatestSlot`]s of capacity 1
//! and a pair of watch channels, under one rule: latency never accumulates.
//! When a stage falls behind, the older frame is dropped, never queued. The
//! sixth, the adapt task, runs only with `SenderConfig::adapt`.
//!
//! 1. **capture thread** (`std::thread`): polls `capture.next_frame` into
//!    the captured slot. With a fps cap set (`SenderConfig::max_fps`,
//!    `SenderHandle::set_fps_cap`) it holds the newest frame and hands it
//!    over when the pacer's grid is due — capture keeps polling, nothing
//!    is dropped; without a cap (the default) every polled frame is handed
//!    over at once. Capture errors are logged and the loop continues;
//!    `DeviceLost` stops the pipeline.
//! 2. **encode thread** (`std::thread`): takes a frame, decides the keyframe
//!    (sequence 0, forced by the controller, or at the configured interval),
//!    encodes, and puts the [`CodedFrame`] into the encoded slot; the frame
//!    evicted there is counted in `dropped_unsent`. 30 consecutive encode
//!    failures stop the pipeline and [`SenderHandle::join`] names the last
//!    error — after a timeout a hardware encoder stays one frame misaligned,
//!    so logging forever is not an option.
//! 3. **writer task** (`tokio::spawn`): takes one frame per `spawn_blocking`
//!    call, opens one unidirectional stream per frame (the receiver frees the
//!    stream's concurrency slot when it drops its `RecvStream`; iroh allows
//!    100 concurrent uni streams per connection), writes the payload and
//!    finishes. `finish` treats an error as success by design: the receiver
//!    drops the stream right after reading the payload, beating our FIN. The
//!    same 30-in-a-row stop rule applies to `open_video`/`write_payload`.
//! 4. **stats task** (`tokio::spawn`): every 100 ms summarizes the trailing
//!    second (encode p50, queue p50, sent fps, drops), sends
//!    [`ControlMessage::SenderStats`] and refreshes the snapshot. It also
//!    watches `session.wait_closed()`: when the connection closes every unit
//!    is stopped and `running` becomes false in the snapshot.
//! 5. **keyframe task** (`tokio::spawn`): applies the controller's
//!    `KeyframeRequest { after_seq }` as `force_key_from = after_seq + 1`.
//!    Every applied request is counted in `keyframe_requests`.
//! 6. **adapt task** (`tokio::spawn`, only with `SenderConfig::adapt`):
//!    steps a [`Controller`] on every `ReceiverReport` and applies its
//!    decision: the fps cap here and now, the bitrate target and the rebuild
//!    through request slots that the encode thread serves before its next
//!    frame (`apply_encoder_requests`).
//!
//! The pipeline holds the `Arc<ControlledSession>` for as long as its tasks
//! run: dropping the last endpoint handle would close the connection
//! ungracefully, possibly mid-write.
//!
//! Dropping the [`SenderHandle`] stops the pipeline too: `Drop` signals the
//! same stop flag (idempotent with [`SenderHandle::stop`]) and only signals —
//! it never blocks or joins. The units' threads are detached; every one of
//! them observes the flag within one poll interval (100 ms) and exits on its
//! own, except while parked inside an in-flight transport call or a blocking
//! encode/decode call — see `join`. Between polls it releases the capture and
//! encoder objects it owns. This is what makes a panic unwinding through a
//! dropped handle safe.

```
- 两处 `use`。把:

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
```

换成:

```rust
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
```
- `use crate::` 这一组多一行。把:

```rust
use crate::clock::monotonic_ns;
use crate::media::pacer::FramePacer;
use crate::media::slot::LatestSlot;
```

换成:

```rust
use crate::clock::monotonic_ns;
use crate::media::control::{ControlConfig, ControlView, Controller, Report};
use crate::media::pacer::FramePacer;
use crate::media::slot::LatestSlot;
```
- `SenderConfig` 加两个字段，`Default` 给初值。把:

```rust
/// Sender configuration; see [`SenderConfig::default`] for the shipped values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderConfig {
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub keyframe_interval: u64,
    /// Upper bound on the frames the capture thread hands over, in fps
    /// (the design's 120/60/30 levels); `0` — the default — means no cap
    /// and today's behavior.
    pub max_fps: u32,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            bitrate_kbps: 8000,
            keyframe_interval: 120,
            max_fps: 0,
        }
    }
}

```

换成:

```rust
/// Sender configuration; see [`SenderConfig::default`] for the shipped values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderConfig {
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub keyframe_interval: u64,
    /// Upper bound on the frames the capture thread hands over, in fps
    /// (the design's 120/60/30 levels); `0` — the default — means no cap
    /// and today's behavior.
    pub max_fps: u32,
    /// Let the adaptation controller set the fps cap and the bitrate target
    /// from the receiver's reports (`crate::media::control`). Off by
    /// default: without it the pipeline is the one that existed before the
    /// controller did.
    pub adapt: bool,
    /// Whether an encoder rebuilt at a lower bitrate makes plain frames
    /// smaller (one that pads does); only then does the controller ever ask
    /// for a rebuild.
    pub rebuild_shrinks_frames: bool,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            bitrate_kbps: 8000,
            keyframe_interval: 120,
            max_fps: 0,
            adapt: false,
            rebuild_shrinks_frames: true,
        }
    }
}

```
- `SenderSnapshot` 加两个字段，`Default` 给初值。把:

```rust
/// A point-in-time view of the sender, refreshed every 100 ms.
///
/// The brief lists `Copy` among the derives, but [`SenderStats`] (Task 2's
/// protocol type) does not implement `Copy`, so `Clone` is the strongest
/// derive this struct can carry without touching the frozen protocol file
/// (same situation as Task 6's `VideoOffer`); `Default` is a manual impl for
/// the same reason.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderSnapshot {
    pub stats: SenderStats,
    pub last_seq_sent: u64,
    pub keyframes: u64,
    /// `KeyframeRequest`s the keyframe task applied; the receiver asks for
    /// one every time it loses sync, so this counts that.
    pub keyframe_requests: u64,
    pub running: bool,
}

impl Default for SenderSnapshot {
    fn default() -> Self {
        Self {
            stats: SenderStats {
                target_bitrate_kbps: 0,
                encode_us_p50: 0,
                queue_us_p50: 0,
                sent_fps: 0.0,
                dropped_unsent: 0,
                uni_open_waits: 0,
            },
            last_seq_sent: 0,
            keyframes: 0,
            keyframe_requests: 0,
            running: false,
        }
    }
}

```

换成:

```rust
/// A point-in-time view of the sender, refreshed every 100 ms.
///
/// The brief lists `Copy` among the derives, but [`SenderStats`] (Task 2's
/// protocol type) does not implement `Copy`, so `Clone` is the strongest
/// derive this struct can carry without touching the frozen protocol file
/// (same situation as Task 6's `VideoOffer`); `Default` is a manual impl for
/// the same reason.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderSnapshot {
    pub stats: SenderStats,
    pub last_seq_sent: u64,
    pub keyframes: u64,
    /// `KeyframeRequest`s the keyframe task applied; the receiver asks for
    /// one every time it loses sync, so this counts that.
    pub keyframe_requests: u64,
    /// The adaptation controller's view of the link; all zeros while
    /// `SenderConfig::adapt` is off.
    pub control: ControlView,
    /// Frames the capture delivered in the trailing second, as the adapt
    /// task last measured it; `0` while `SenderConfig::adapt` is off.
    pub source_fps: u32,
    pub running: bool,
}

impl Default for SenderSnapshot {
    fn default() -> Self {
        Self {
            stats: SenderStats {
                target_bitrate_kbps: 0,
                encode_us_p50: 0,
                queue_us_p50: 0,
                sent_fps: 0.0,
                dropped_unsent: 0,
                uni_open_waits: 0,
            },
            last_seq_sent: 0,
            keyframes: 0,
            keyframe_requests: 0,
            control: ControlView::default(),
            source_fps: 0,
            running: false,
        }
    }
}

```
- `Pipeline` 加字段。把:

```rust
/// State shared by the five execution units.
struct Pipeline {
    stop_tx: watch::Sender<bool>,
    snapshot_tx: watch::Sender<SenderSnapshot>,
    /// Encoded frames waiting for the writer; capacity 1, newest wins. Its
    /// eviction counter IS the `dropped_unsent` statistic.
    encoded: Arc<LatestSlot<CodedFrame>>,
    /// First sequence number that must be encoded as a keyframe because the
    /// controller asked for it; `u64::MAX` while no request is pending.
    force_key_from: AtomicU64,
    keyframes: AtomicU64,
    keyframe_requests: AtomicU64,
    last_seq_sent: AtomicU64,
    uni_open_waits: AtomicU64,
    /// The capture pacer's interval in ns; `0` = no cap. Written by
    /// [`SenderHandle::set_fps_cap`], read by the capture loop every turn.
    fps_cap_ns: AtomicU64,
    /// `monotonic_ns` of frames written, pruned by the stats task.
    write_times: Mutex<Vec<u64>>,
    /// One sample per encoded frame, pruned by the stats task.
    stage: Mutex<Vec<StageSample>>,
    /// Why a unit gave up, surfaced by [`SenderHandle::join`].
    fatal: Mutex<Option<String>>,
}

```

换成:

```rust
/// State shared by the six execution units.
struct Pipeline {
    stop_tx: watch::Sender<bool>,
    snapshot_tx: watch::Sender<SenderSnapshot>,
    /// Encoded frames waiting for the writer; capacity 1, newest wins. Its
    /// eviction counter IS the `dropped_unsent` statistic.
    encoded: Arc<LatestSlot<CodedFrame>>,
    /// First sequence number that must be encoded as a keyframe because the
    /// controller asked for it; `u64::MAX` while no request is pending.
    force_key_from: AtomicU64,
    keyframes: AtomicU64,
    keyframe_requests: AtomicU64,
    last_seq_sent: AtomicU64,
    uni_open_waits: AtomicU64,
    /// The capture pacer's interval in ns; `0` = no cap. Written by
    /// [`Pipeline::set_fps_cap`] — by the handle on request, by the adapt
    /// task on every report — and read by the capture loop every turn.
    fps_cap_ns: AtomicU64,
    /// Frames the writer handed to the transport, and their payload bytes:
    /// what the adaptation controller reads against the receiver's count.
    written_frames: AtomicU64,
    written_bytes: AtomicU64,
    /// `monotonic_ns` of the frames the capture delivered, pruned by the
    /// adapt task over the trailing second.
    captured_times: Mutex<Vec<u64>>,
    /// The adaptation controller; `None` while `SenderConfig::adapt` is
    /// off. The adapt task steps it, the stats task reads its view.
    controller: Mutex<Option<Controller>>,
    /// The bitrate target the adapt task left for the encode thread, and a
    /// rebuild at a bitrate; each is served before the next frame is
    /// encoded, and only once.
    bitrate_request: Mutex<Option<u32>>,
    rebuild_request: Mutex<Option<u32>>,
    /// The encoder's latest answer to `Encoder::set_bitrate_kbps`.
    bitrate_honoured: AtomicBool,
    /// The source rate as the adapt task last measured it.
    source_fps: AtomicU32,
    /// `monotonic_ns` of frames written, pruned by the stats task.
    write_times: Mutex<Vec<u64>>,
    /// One sample per encoded frame, pruned by the stats task.
    stage: Mutex<Vec<StageSample>>,
    /// Why a unit gave up, surfaced by [`SenderHandle::join`].
    fatal: Mutex<Option<String>>,
}

```
- `impl Pipeline` 加 `set_fps_cap`。把:

```rust
    /// Sets the stop flag; every unit observes it within one [`POLL`].
    fn signal_stop(&self) {
        let _ = self.stop_tx.send(true);
    }

```

换成:

```rust
    /// Sets the stop flag; every unit observes it within one [`POLL`].
    fn signal_stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// Sets the capture thread's fps cap; `0` removes it. The capture loop
    /// picks the new interval up at its next turn; the pacer keeps the slot
    /// already scheduled, so a change never causes a burst.
    fn set_fps_cap(&self, fps: u32) {
        self.fps_cap_ns
            .store(fps_cap_interval_ns(fps), Ordering::Relaxed);
    }

```
- `run_sender`：文档、初始快照、`Pipeline` 的构造、起第六个单元，以及 `Units`。把:

```rust
/// Starts the sender pipeline: five units that turn captured frames into
/// unidirectional video streams, one stream per frame, oldest dropped first
/// when anyone falls behind.
///
/// Must be called inside a Tokio runtime. Stop with [`SenderHandle::stop`],
/// then wait for [`SenderHandle::join`]; when the controller disconnects, the
/// pipeline stops on its own.
pub fn run_sender<C: Capture + 'static, E: Encoder + 'static>(
    session: Arc<ControlledSession>,
    capture: C,
    encoder: E,
    cfg: SenderConfig,
) -> Result<SenderHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    let captured = Arc::new(LatestSlot::new(1));
    let encoded = Arc::new(LatestSlot::new(1));
    let (stop_tx, stop_rx) = watch::channel(false);
    let initial = SenderSnapshot {
        stats: SenderStats {
            target_bitrate_kbps: cfg.bitrate_kbps,
            encode_us_p50: 0,
            queue_us_p50: 0,
            sent_fps: 0.0,
            dropped_unsent: 0,
            uni_open_waits: 0,
        },
        last_seq_sent: 0,
        keyframes: 0,
        keyframe_requests: 0,
        running: true,
    };
    let (snapshot_tx, snapshot_rx) = watch::channel(initial);
    let pipeline = Arc::new(Pipeline {
        stop_tx,
        snapshot_tx,
        encoded: Arc::clone(&encoded),
        force_key_from: AtomicU64::new(u64::MAX),
        keyframes: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        last_seq_sent: AtomicU64::new(0),
        uni_open_waits: AtomicU64::new(0),
        fps_cap_ns: AtomicU64::new(fps_cap_interval_ns(cfg.max_fps)),
        write_times: Mutex::new(Vec::new()),
        stage: Mutex::new(Vec::new()),
        fatal: Mutex::new(None),
    });

    // Unit 1: capture thread.
    let captured_for_encode = Arc::clone(&captured);
    let capture_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-capture".into())
            .spawn(move || capture_loop(capture, captured, pipeline, stop_rx))
    };
    let capture_thread = match capture_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the capture thread failed: {err}"));
            None
        }
    };

    // Unit 2: encode thread.
    let encode_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-encode".into())
            .spawn(move || {
                encode_loop(
                    encoder,
                    captured_for_encode,
                    encoded,
                    pipeline,
                    cfg,
                    stop_rx,
                )
            })
    };
    let encode_thread = match encode_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the encode thread failed: {err}"));
            None
        }
    };

    // Units 3–5: writer, stats, keyframe request.
    let writer = tokio::spawn(writer_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        stop_rx.clone(),
    ));
    let keyframes = tokio::spawn(keyframe_task(
        session.subscribe_control(),
        Arc::clone(&pipeline),
        stop_rx.clone(),
    ));
    let stats = tokio::spawn(stats_task(
        session,
        Arc::clone(&pipeline),
        stop_rx,
        cfg.bitrate_kbps,
    ));

    Ok(SenderHandle {
        snapshot: snapshot_rx,
        pipeline,
        units: Some(Units {
            capture: capture_thread,
            encode: encode_thread,
            writer,
            stats,
            keyframes,
        }),
    })
}

/// The join handles of all five units.
struct Units {
    capture: Option<std::thread::JoinHandle<()>>,
    encode: Option<std::thread::JoinHandle<()>>,
    writer: tokio::task::JoinHandle<()>,
    stats: tokio::task::JoinHandle<()>,
    keyframes: tokio::task::JoinHandle<()>,
}

```

换成:

```rust
/// Starts the sender pipeline: six units — the sixth only with
/// `SenderConfig::adapt` — that turn captured frames into unidirectional
/// video streams, one stream per frame, oldest dropped first when anyone
/// falls behind.
///
/// Must be called inside a Tokio runtime. Stop with [`SenderHandle::stop`],
/// then wait for [`SenderHandle::join`]; when the controller disconnects, the
/// pipeline stops on its own.
pub fn run_sender<C: Capture + 'static, E: Encoder + 'static>(
    session: Arc<ControlledSession>,
    capture: C,
    encoder: E,
    cfg: SenderConfig,
) -> Result<SenderHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    let captured = Arc::new(LatestSlot::new(1));
    let encoded = Arc::new(LatestSlot::new(1));
    let (stop_tx, stop_rx) = watch::channel(false);
    let initial = SenderSnapshot {
        stats: SenderStats {
            target_bitrate_kbps: cfg.bitrate_kbps,
            encode_us_p50: 0,
            queue_us_p50: 0,
            sent_fps: 0.0,
            dropped_unsent: 0,
            uni_open_waits: 0,
        },
        last_seq_sent: 0,
        keyframes: 0,
        keyframe_requests: 0,
        control: ControlView::default(),
        source_fps: 0,
        running: true,
    };
    let (snapshot_tx, snapshot_rx) = watch::channel(initial);
    let pipeline = Arc::new(Pipeline {
        stop_tx,
        snapshot_tx,
        encoded: Arc::clone(&encoded),
        force_key_from: AtomicU64::new(u64::MAX),
        keyframes: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        last_seq_sent: AtomicU64::new(0),
        uni_open_waits: AtomicU64::new(0),
        fps_cap_ns: AtomicU64::new(fps_cap_interval_ns(cfg.max_fps)),
        written_frames: AtomicU64::new(0),
        written_bytes: AtomicU64::new(0),
        captured_times: Mutex::new(Vec::new()),
        controller: Mutex::new(cfg.adapt.then(|| {
            Controller::new(ControlConfig {
                bitrate_kbps: cfg.bitrate_kbps,
                bitrate_honoured: false,
                rebuild_shrinks_frames: cfg.rebuild_shrinks_frames,
            })
        })),
        bitrate_request: Mutex::new(None),
        rebuild_request: Mutex::new(None),
        bitrate_honoured: AtomicBool::new(false),
        source_fps: AtomicU32::new(0),
        write_times: Mutex::new(Vec::new()),
        stage: Mutex::new(Vec::new()),
        fatal: Mutex::new(None),
    });

    // Unit 1: capture thread.
    let captured_for_encode = Arc::clone(&captured);
    let capture_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-capture".into())
            .spawn(move || capture_loop(capture, captured, pipeline, stop_rx))
    };
    let capture_thread = match capture_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the capture thread failed: {err}"));
            None
        }
    };

    // Unit 2: encode thread.
    let encode_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-encode".into())
            .spawn(move || {
                encode_loop(
                    encoder,
                    captured_for_encode,
                    encoded,
                    pipeline,
                    cfg,
                    stop_rx,
                )
            })
    };
    let encode_thread = match encode_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the encode thread failed: {err}"));
            None
        }
    };

    // Units 3–5: writer, stats, keyframe request.
    let writer = tokio::spawn(writer_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        stop_rx.clone(),
    ));
    let keyframes = tokio::spawn(keyframe_task(
        session.subscribe_control(),
        Arc::clone(&pipeline),
        stop_rx.clone(),
    ));
    let adapt = cfg.adapt.then(|| {
        tokio::spawn(adapt_task(
            Arc::clone(&session),
            Arc::clone(&pipeline),
            stop_rx.clone(),
        ))
    });
    let stats = tokio::spawn(stats_task(
        session,
        Arc::clone(&pipeline),
        stop_rx,
        cfg.bitrate_kbps,
    ));

    Ok(SenderHandle {
        snapshot: snapshot_rx,
        pipeline,
        units: Some(Units {
            capture: capture_thread,
            encode: encode_thread,
            writer,
            stats,
            keyframes,
            adapt,
        }),
    })
}

/// The join handles of all six units.
struct Units {
    capture: Option<std::thread::JoinHandle<()>>,
    encode: Option<std::thread::JoinHandle<()>>,
    writer: tokio::task::JoinHandle<()>,
    stats: tokio::task::JoinHandle<()>,
    keyframes: tokio::task::JoinHandle<()>,
    /// `None` while `SenderConfig::adapt` is off.
    adapt: Option<tokio::task::JoinHandle<()>>,
}

```
- `SenderHandle::set_fps_cap` 改为转调，`join` 的文档跟着改。把:

```rust
    /// Sets the capture thread's fps cap (the design's 120/60/30 levels);
    /// `0` removes the cap. The capture loop picks the new interval up at
    /// its next turn; the pacer keeps the slot already scheduled, so a cap
    /// change never causes a burst.
    pub fn set_fps_cap(&self, fps: u32) {
        self.pipeline
            .fps_cap_ns
            .store(fps_cap_interval_ns(fps), Ordering::Relaxed);
    }

    /// Waits for all five units to end.
    ///
    /// `Err` names the reason a unit gave up (30 consecutive failures, lost
    /// capture device) or which unit panicked. Call [`SenderHandle::stop`]
    /// first — or let the connection close — otherwise this waits until one
    /// of those happens; a writer parked on flow control cannot be released
    /// by `stop` alone.
    ///
    /// A stop signal arriving while `join` is already waiting — the
    /// connection closing, or a unit giving up — is harmless: every unit
    /// observes it and the wait ends once they are done. Nothing is joined
    /// twice: the unit handles are taken out of `self` exactly once. Returning
    /// early (a unit already failed) drops the rest of the handle, whose
    /// `Drop` signals stop for the remaining units.
```

换成:

```rust
    /// Sets the capture thread's fps cap (the design's 120/60/30 levels);
    /// `0` removes the cap. The capture loop picks the new interval up at
    /// its next turn; the pacer keeps the slot already scheduled, so a cap
    /// change never causes a burst. With `SenderConfig::adapt` on the
    /// controller sets the same cap on every report and overrides this.
    pub fn set_fps_cap(&self, fps: u32) {
        self.pipeline.set_fps_cap(fps);
    }

    /// Waits for all six units to end.
    ///
    /// `Err` names the reason a unit gave up (30 consecutive failures, lost
    /// capture device) or which unit panicked. Call [`SenderHandle::stop`]
    /// first — or let the connection close — otherwise this waits until one
    /// of those happens; a writer parked on flow control cannot be released
    /// by `stop` alone.
    ///
    /// A stop signal arriving while `join` is already waiting — the
    /// connection closing, or a unit giving up — is harmless: every unit
    /// observes it and the wait ends once they are done. Nothing is joined
    /// twice: the unit handles are taken out of `self` exactly once. Returning
    /// early (a unit already failed) drops the rest of the handle, whose
    /// `Drop` signals stop for the remaining units.
```
- `join` 等第六个单元。把:

```rust
        if let Err(err) = units.stats.await {
            return Err(format!("stats task: {err}"));
        }
```

换成:

```rust
        if let Err(err) = units.stats.await {
            return Err(format!("stats task: {err}"));
        }
        if let Some(adapt) = units.adapt
            && let Err(err) = adapt.await
        {
            return Err(format!("adapt task: {err}"));
        }
```
- 采集线程数它交出的帧。把:

```rust
            Ok(Some(frame)) => {
                // Newest wins: the frame held back so far is dropped.
                held = Some(frame);
            }
```

换成:

```rust
            Ok(Some(frame)) => {
                // Newest wins: the frame held back so far is dropped.
                held = Some(frame);
                // The source's own rate, counted whatever a cap does to the
                // frames handed over: the controller sizes its ladder by it.
                lock_shared(&pipeline.captured_times).push(monotonic_ns());
            }
```
- 编码线程在取帧之后、编码之前先服务请求。把:

```rust
        let seq = next_seq;
        next_seq += 1;
```

换成:

```rust
        let seq = next_seq;
        next_seq += 1;
        // The adaptation's requests are served first: a rebuild makes this
        // very frame the keyframe the receiver is waiting for.
        apply_encoder_requests(&mut encoder, &pipeline, seq);
```
- 写任务数写出的帧和字节。把:

```rust
                    pipeline
                        .last_seq_sent
                        .store(frame.header.seq, Ordering::Relaxed);
```

换成:

```rust
                    pipeline
                        .last_seq_sent
                        .store(frame.header.seq, Ordering::Relaxed);
                    pipeline.written_frames.fetch_add(1, Ordering::Relaxed);
                    pipeline
                        .written_bytes
                        .fetch_add(u64::from(frame.header.payload_len), Ordering::Relaxed);
```
- 统计任务：码率目标随控制器，快照带上控制器的视图和源帧率。把:

```rust
        let sent_fps = {
            let mut times = lock_shared(&pipeline.write_times);
            times.retain(|t| now_ns.saturating_sub(*t) <= WINDOW_NS);
            times.len() as f32
        };
        let stats = SenderStats {
            target_bitrate_kbps: bitrate_kbps,
            encode_us_p50,
            queue_us_p50,
            sent_fps,
            dropped_unsent: pipeline.encoded.evicted(),
            uni_open_waits: pipeline.uni_open_waits.load(Ordering::Relaxed),
        };
        if let Err(err) = session
            .send_control(ControlMessage::SenderStats(stats.clone()))
            .await
        {
            debug!(error = %err, "sending SenderStats failed");
        }
        pipeline.snapshot_tx.send_replace(SenderSnapshot {
            stats,
            last_seq_sent: pipeline.last_seq_sent.load(Ordering::Relaxed),
            keyframes: pipeline.keyframes.load(Ordering::Relaxed),
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            running: !closed && !stopping,
        });
    }
}

```

换成:

```rust
        let sent_fps = {
            let mut times = lock_shared(&pipeline.write_times);
            times.retain(|t| now_ns.saturating_sub(*t) <= WINDOW_NS);
            times.len() as f32
        };
        let (control, target_bitrate_kbps) = {
            let controller = lock_shared(&pipeline.controller);
            match controller.as_ref() {
                // 自适应关着时目标就是配置的码率；开着时随控制器
                None => (ControlView::default(), bitrate_kbps),
                Some(controller) => (controller.view(), controller.decision_now().bitrate_kbps),
            }
        };
        let stats = SenderStats {
            target_bitrate_kbps,
            encode_us_p50,
            queue_us_p50,
            sent_fps,
            dropped_unsent: pipeline.encoded.evicted(),
            uni_open_waits: pipeline.uni_open_waits.load(Ordering::Relaxed),
        };
        if let Err(err) = session
            .send_control(ControlMessage::SenderStats(stats.clone()))
            .await
        {
            debug!(error = %err, "sending SenderStats failed");
        }
        pipeline.snapshot_tx.send_replace(SenderSnapshot {
            stats,
            last_seq_sent: pipeline.last_seq_sent.load(Ordering::Relaxed),
            keyframes: pipeline.keyframes.load(Ordering::Relaxed),
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            control,
            source_fps: pipeline.source_fps.load(Ordering::Relaxed),
            running: !closed && !stopping,
        });
    }
}

```

再在 `/// Unit 3: writes one frame per unidirectional stream.` 之前插入编码线程服务请求的函数:

```rust
/// The encode thread's share of the adaptation: serves the rebuild and the
/// bitrate request the adapt task left, before `seq` is encoded. A rebuild
/// makes that frame a keyframe — `Encoder::rebuild_at` promises as much, and
/// the header then says so whatever the encoder does — so the receiver
/// resynchronizes on it. A request the encoder refuses is not retried: the
/// pipeline goes on at the bitrate it has.
fn apply_encoder_requests<E: Encoder>(encoder: &mut E, pipeline: &Pipeline, seq: u64) {
    let rebuild = lock_shared(&pipeline.rebuild_request).take();
    let bitrate = lock_shared(&pipeline.bitrate_request).take();
    match (rebuild, bitrate) {
        (Some(kbps), _) => match encoder.rebuild_at(kbps) {
            Ok(()) => {
                pipeline.force_key_from.fetch_min(seq, Ordering::Relaxed);
                debug!(seq, kbps, "the encoder was rebuilt at a new bitrate");
            }
            Err(err) => warn!(error = %err, kbps, "rebuilding the encoder failed"),
        },
        (None, Some(kbps)) => match encoder.set_bitrate_kbps(kbps) {
            Ok(honoured) => {
                pipeline.bitrate_honoured.store(honoured, Ordering::Relaxed);
            }
            Err(err) => warn!(error = %err, kbps, "the encoder refused the bitrate request"),
        },
        (None, None) => {}
    }
}


```

并在文件末尾（`keyframe_task` 之后）追加第六个单元:

```rust
/// Unit 6: steps the adaptation controller on every receiver report and
/// applies its decision. The receiver's counters in a report were made half
/// a round trip before it arrives; the sender's own are read as it does —
/// the controller allows for the frames on the wire.
async fn adapt_task(
    session: Arc<ControlledSession>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut control = session.subscribe_control();
    // The bitrate the encoder was last asked for. Nothing yet: the first
    // report asks for the construction bitrate once, which is how the
    // controller learns whether this encoder follows requests at all.
    let mut asked_kbps: Option<u32> = None;
    loop {
        let message = tokio::select! {
            received = control.recv() => received,
            // Any change is stop (the flag only goes false → true).
            _ = stop_rx.changed() => return,
        };
        let report = match message {
            Ok(ControlMessage::ReceiverReport(report)) => report,
            Ok(_) => continue,
            Err(RecvError::Lagged(missed)) => {
                warn!(missed, "the adapt task fell behind the control stream");
                continue;
            }
            // Closed: the session is gone; the stats task stops the rest.
            Err(_) => return,
        };
        let source_fps = {
            let mut times = lock_shared(&pipeline.captured_times);
            let now_ns = monotonic_ns();
            times.retain(|at| now_ns.saturating_sub(*at) <= WINDOW_NS);
            times.len() as u32
        };
        pipeline.source_fps.store(source_fps, Ordering::Relaxed);
        let input = Report {
            now_ns: monotonic_ns(),
            written: pipeline.written_frames.load(Ordering::Relaxed),
            written_bytes: pipeline.written_bytes.load(Ordering::Relaxed),
            received: report.received,
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            rtt_ns: session.rtt().map_or(0, |rtt| rtt.as_nanos() as u64),
            source_fps,
        };
        let decision = {
            let mut controller = lock_shared(&pipeline.controller);
            let Some(controller) = controller.as_mut() else {
                return;
            };
            controller.set_bitrate_honoured(pipeline.bitrate_honoured.load(Ordering::Relaxed));
            controller.step(&input)
        };
        pipeline.set_fps_cap(decision.fps_cap);
        if asked_kbps != Some(decision.bitrate_kbps) {
            asked_kbps = Some(decision.bitrate_kbps);
            *lock_shared(&pipeline.bitrate_request) = Some(decision.bitrate_kbps);
        }
        if decision.rebuild {
            *lock_shared(&pipeline.rebuild_request) = Some(decision.bitrate_kbps);
        }
    }
}
```

下游两处 `SenderConfig` 字面量补上新的两个字段（少一个字段就编不过；本任务的验证车道只有 `yq-core`，这两处由 Step 4 的 `cargo check` 验），各在 Task 3 补的 `max_fps: 0,` 之后加两行:

```rust
            max_fps: 0,
            adapt: false,
            rebuild_shrinks_frames: true,
```

  - `crates/yq-app-desktop/src/controlled.rs`，`run_sender` 的实参
  - `crates/yq-bench/src/controlled.rs`，同样

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 1200 cargo test --release -p yq-core --test adaptation -j 6 -- --nocapture && timeout 1200 cargo test -p yq-core --test adaptation -j 6 -- --nocapture && timeout 1800 cargo test -p yq-core -j 6 --no-fail-fast && timeout 900 cargo check -p yq-app-desktop -p yq-bench -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && cargo fmt --all`
Expected: release 里四条全过。`a_slow_link_is_followed_down` 每半秒打印一行，实测形如 `first cut at Some(499) ms`，之后上限落在 23–28、积压 0–1 帧、`received` 与 `decoded` 同步增长，末尾一行 `after 4 s: … received, … decoded (9x%), … abandoned late, … displaced`；`the_bitrate_and_the_rebuild_reach_the_encoder` 打印 `bitrates [8000, 4000, …], rebuilds […], keyframes after rebuild [true]`——第一份报告问一次构造码率（控制器由此知道编码器跟不跟），之后一路向下，填充型编码器在低目标上持续 5 秒后被重建一次；`a_clean_link_is_left_alone` 零刀零探测，只问过构造码率；`without_the_controller_nothing_is_asked_of_the_encoder` 的视图是全零，一个请求都没有。debug 里那两条不依赖快慢的照常过，整 crate 全过，下游两个 crate 编得过，clippy 零警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core crates/yq-app-desktop crates/yq-bench
git commit -m "feat(core): the adaptation controller wired into the sender, behind SenderConfig::adapt"
```

---

### Task 9: 4K 合成源走通全链

本机只有一块 3072×1920、60 Hz 的屏（设计第 83 行），所以 4K 的指标只能靠合成源过：设计的第 8 节写明"4K 的编码、解码、上屏可以用合成的 4K 画面测延迟。4K 的抓屏需要 4K 屏或虚拟显示器驱动，没有就标'未验证'"，第 1 步的出口条件相应是"4K60 画面延迟 ≤ 35ms（合成源）"（M6 的目标是 4K60 中位数 ≤ 30 ms，M8 是 4K60 桌面内容稳定在 50–150 Mbps）。本任务把这条链搭起来：平台 crate 里一个合成采集源（给定 `Gpu` 的 D3D11 设备上，按请求的尺寸、帧率和内容档位，逐帧确定性地出 BGRA 纹理，实现 `yq_core::platform::Capture`，喂给现有的 `MfEncoder::encode`——它经 `WinTexture::from_video` 取 BGRA 纹理、`ColorConverter::bgra_to_nv12` 缩放转换、进 MFT，全链在 GPU 上）；`yq-bench stream` 加 `--source synth`，被控端用合成源替掉场景窗口，报告与默认路径标 `synth`，`--check` 的 4K 门槛用设计的出口条件数字。

量到的事实决定了合成源的画法。4K 一帧 BGRA 是 33 MB，按设计 7.5"零拷贝"一条的实测（2026-12-17）从 CPU 上传一帧要 9.6 ms（约 3.5 GB/s）——每帧从 CPU 整帧上传就吃掉帧预算（16.7 ms）的一多半，所以逐帧的活全部留在 GPU 侧：静态图案构造时上传一次，之后每帧一次 GPU 内的全幅窗口拷贝（rich：棋盘逐像素滚动）加两块合计 ~130 KB 的 CPU 噪声条（LCG，不可压缩），plain 档每帧只有两次 64×64 的小块更新，无 CPU 图案工作。帧节奏用 `std::thread` 睡到点前 ~1.5 ms 再自旋（头的约束、探针实测：`thread::sleep` 会凑整到 ~2.2 ms、tokio 定时器晚一个系统节拍 p50 8–9 ms，都塞不进 16.7 ms 的帧间隔）；`next_frame(timeout)` 到点给帧、调用方超时先到给 `Ok(None)`——与 DXGI 捕获同一份轮询契约，发送管线的 fps 上限（Task 3）原样可用。纹理走 4 槽小池轮转（消费方可能还握着第 n 帧），每帧交付前 flush——内容在 `capture_ns` 时点定稿，与 DXGI 捕获在 `ReleaseFrame` 前的 flush 同一纪律。生成一帧的实测成本见 Step 5：全幅 GPU 拷贝加一次 flush 与噪声条，4K rich 每帧 p50 158–180 µs（三次 release 运行；单帧最大 355 / 1135 / 302 µs，本机 Arc 130T），远在预算内。MFT 在 4K 的启动另有一笔 ~300 ms 的固定成本（首帧之后的头几帧；60 帧、120 帧两段不带预热的实测都多出同样的 ~290 ms，是启动成本不是逐帧成本），测试与正式测量一样跳过预热段再计时。基准的默认码率取 M8 带宽的中点 80000 kbps。这台机器的 MFT 只在构造时读一次码率，构造码率是它的码控目标（Task 4 的五条测试钉住了行为；Task 8 的车道实测订正了"只管填充"的解读，见头部"本机编码器的码率"一条）：合成源 rich 的输出跟着构造码率走，所以 4K60 rich 出 81.9–82.3 Mbit/s（Step 5 的三次运行）是"垫或压到 80000 kbps"的结果，不是内容自然需要这么多——它在不限码率时的自然大小没有量过（未验证项）；"正落在 M8 的带宽里"因此是构造出来的，不当作 M8 达标的证据，报告照实打印。

**验证不了的和留给正式测量的**：4K 抓屏没有 4K 屏，标"未验证"；`stream --source synth` 的正式运行会开窗口（主控端子进程要真解码、真上屏），本车道不跑，留给用户离开时的测量（Task 13），命令在 Step 5 备好；开发机没有 HEVC 解码 MFT，合成链只走 H.264。`first-frame` 场景不接合成源：它的结构把 1280×720@4000 的场景窗口焊死在常量里（`first_frame.rs` 的 `FIRST_FRAME_*`），首帧成本与分辨率弱相关，4K 首帧要单测的话是 Task 13 的扩展，不塞进本任务。4K 解码与上屏本身本任务不新增代码（F7 之后解码器跟随流协商尺寸，上屏路径原样），由 Task 13 的正式 4K 运行第一次全程量到。

**Files:**
- Modify: `crates/yq-platform-windows/src/lib.rs`、`crates/yq-platform-windows/src/media.rs`
- Create: `crates/yq-platform-windows/src/synth_capture.rs`、`crates/yq-platform-windows/tests/synth_capture.rs`
- Modify: `crates/yq-bench/src/lib.rs`、`crates/yq-bench/src/stream.rs`、`crates/yq-bench/src/controlled.rs`、`crates/yq-bench/src/first_frame.rs`、`crates/yq-bench/src/report.rs`、`crates/yq-bench/tests/cli.rs`（一处既有断言随字段类型改）、`crates/yq-bench/tests/report.rs`（末尾加门槛的一条测试）、`crates/yq-bench/tests/bench_loopback.rs`（一处既有字面量补新字段）

**与计划 B 的重叠（实施时必读）**：计划 C 在计划 B 并入 `main` 之后的树上实施，而计划 B 的 Task 16 也动了本任务的几个符号——它给基准 crate 的 `ControlledArgs` 加 `click_pad` / `click_rect` / `click_log`、给 `ControllerArgs` 加 `click` / `click_target`，在 `controlled_command` / `controller_command` 里各追加对应的 `.args` 行，给 `Report` 加 `extra` 字段（于是计划 B 之后的树上每个 `Report` 字面量都带着它），给 `BenchThresholds` 加 `click_p50_ms`，在 `run_command` 里加 `Command::Click` 分支（应用 crate 里还有一个同名的 `ControlledArgs`，计划 B 的 Task 12 给它加 `auto_accept`，与本任务无关）。下面的原文片段取自计划 B 之前的树：凡是写成"整块替换"的 `ControlledArgs`、`_controlled` 的参数字面量与写成整函数的 `controlled_command`，以计划 B 之后的文本为准，只按片段增删本任务自己的行。字段漏了是编译错（Task 16 的 `click.rs` 读那些字段，`cargo test -p yq-bench` 编不过）；`.args` 行漏了编译照常通过，只会在 click 场景运行时丢参数——两类都按"原样保留"逐行比对。

**Interfaces:**
- Consumes: `yq_core::platform::{Capture, CapturedFrame, PlatformError}`（`CapturedFrame { texture, capture_ns, display }`；`Capture::next_frame(timeout) -> Ok(None)` 的轮询契约）；`yq_core::clock::monotonic_ns`；`crate::gpu::{Gpu, create_bgra_texture, upload_bytes}`（`Gpu: Clone`，设备已开多线程保护）；`crate::gpu_wait::gpu_flush_and_wait`；`crate::texture::WinTexture`（`new` / `as_video_texture` / `from_video`，`MfEncoder::encode` 经它取 BGRA 纹理）；`crate::color::ColorConverter::bgra_to_nv12`（全幅缩放 onto `dst_w x dst_h`）；`windows` 0.101 的 `ID3D11DeviceContext::{CopySubresourceRegion, UpdateSubresource}` 与 `D3D11_BOX`（特性已在工作区表，不加）；Task 4 的测量（CBR 码率只是构造时的填充预算、rich 内容不受约束；`MfEncoder::new` 冷 ~210 ms）；探针的定时器数字（头约束：帧级节奏只能 `std::thread` 睡到点前再自旋）；设计 2.2 的 M6/M8、7.5 的延迟预算（色彩转换 1–3 ms、编码 3–8 ms）、第 8 节的 35 ms 出口条件与 phase 0 的实测（4K 合成全链 12.1 ms p50 @59.9 fps、HEVC 4K 编码环 ≈20.3 ms p50——HEVC 编不进 60 fps，H.264 是唯一全链）。
- Produces（`yq_platform_windows::synth_capture`）:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum SynthDetail { Plain, Rich }`：plain 是便宜内容（静态背景 + 每帧移一个 64×64 块），rich 是贵内容（棋盘每帧滚 1 px 的全幅 GPU 拷贝 + 两块每帧新 LCG 噪声，图案同 Task 4 的 rich，4K 按高度整档放缩到四倍面积）。"贵"是相对 plain 说的：rich 的输出码率跟随构造码率——1080p60 按 8000 kbps 构造时过载一条 4 Mbit/s 的链路，按 2000 kbps 构造时输出 2.2 Mbit/s（Task 8 的车道）
  - `pub struct SynthCapture`：`pub fn new(gpu: &Gpu, width: u32, height: u32, fps: u32, detail: SynthDetail) -> Result<Self, PlatformError>`（`fps` 为 0 或尺寸为 0 是 `Err`；`display_id` 恒为 0，与基准的 `VideoOffer` 一致）、`pub fn last_generate_ns(&self) -> u64`（最近一帧的生成成本，含 GPU 等待、不含节奏等待）；`impl yq_core::platform::Capture`（`display()` 报合成尺寸；`next_frame` 首帧立刻给并定节拍格，之后按 `1_000_000_000 / fps` 纳秒的格子出帧，迟到不超过一个间隔格子照走、超过则重定到"现在 + 间隔"不连发；`Ok(None)` = 调用方超时先到）
- Produces（`yq_platform_windows::media`）: `pub fn controlled_media_synth(codec: Codec, width: u16, height: u16, bitrate_kbps: u32, gop: u32, detail: SynthDetail, fps: u32) -> Result<ControlledMedia, PlatformError>`——编码器与 `controlled_media` 的完全相同，"捕获"换成同一 GPU 上的 `SynthCapture`
- Produces（`yq_bench`）:
  - `Source` 加 `Synth`（`as_label()` → `"synth"`；报告备注与默认输出路径的标签随之是 `stream-<w>x<h>-synth.json`）
  - `pub enum Detail { Plain, Rich }`（`clap::ValueEnum`，`Default = Rich`，`as_label()`）；`StreamArgs` / `StreamOpts` / `ControlledArgs` 加 `detail` 字段
  - `StreamArgs.bitrate_kbps` / `ControlledArgs.bitrate_kbps` 从 `u32`（默认 8000）改成 `Option<u32>`；`pub fn default_bitrate_kbps(source: Source) -> u32`：`Synth` → 80000（M8 中点），其余 → 8000（计划 A 的默认；既有测试 `stream_defaults_match_the_plan` 的断言因此不变）
  - `BenchThresholds` 加 `pub glass_to_glass_p99_ms: f64`（`Default` 45.0——初值：计划 A 实测玻璃到玻璃的 p99 在 1080p 场景窗口是 13.46 ms、1080p 桌面 17.72 ms、2560×1600 场景窗口 19.77 ms（`docs/bench/phase1a-results.md` 第二节），45 ms 在其上留了二倍多的裕量，Task 13 收紧），`check_stream` 对玻璃到玻璃的 p99 多查一条；`pub fn synth_4k() -> Self`：p50 35.0（设计第 8 节出口条件）、p99 60.0（初值，出处：接收端 60 ms 帧时限——超过它的玻璃到玻璃标记的是管线自己会作废的帧；设计延迟预算上限 45 ms）、min_fps 55.0（初值，出处：计划 A 实测 60.1–60.2 帧/秒、phase 0 的 4K 合成链 59.9 帧/秒，给本机 iGPU 4K 编码留裕量）——`run_command` 在 `--source synth` 时用它，其余源仍用 `Default`；Task 13 第一次量出 4K 分布后收紧并写进结果文档

测试约定：平台 crate 的两条 GPU 测试标 `#[ignore = "需要桌面会话和显卡"]`，不开窗口（GPU 编解码本身不开窗）；两条可以一起跑（车道实测并跑，打印干净），要单独读数就按名字过滤。计数与尺寸断言在 debug 也成立，计时带只在 release（R47 的惯例：debug 的未优化图案生成与管线调度进不了 16.7 ms 的预算，不该为它失败）。基准 crate 的测试全部不开窗口：CLI 解析、标签、默认路径、门槛判定。**不允许运行的**：`yq-bench stream` / `first-frame` 本体、`AnimWindow` 的场景、`tests/in_process_loop.rs`、`bench_loopback.rs` 的被忽略测试——它们开窗口，用户可能正在用这台机器。

- [ ] **Step 1: 写失败的测试**

`crates/yq-platform-windows/tests/synth_capture.rs`（新文件）:

```rust
//! The synthetic capture source, through the hardware encoder (plan C
//! Task 9). Ignored by default; run on a desktop session with a GPU:
//! `cargo test -p yq-platform-windows --test synth_capture <name> -- \
//! --ignored --nocapture`.
//!
//! The reference machine has one 3072x1920 60 Hz panel (design section 4),
//! so 4K can only come from a synthetic source. What this pins is the
//! synth -> encode half of the chain at 3840x2160: frames arrive at the
//! requested cadence, carry the requested size, and the H.264 MFT encodes
//! them inside a 60 fps frame budget (the design's latency budget: colour
//! conversion 1-3 ms, encode 3-8 ms). Decode and present at 4K are
//! exercised by the bench's `stream --source synth` scenario; that scenario
//! opens windows, so its formal runs are user-away measurements.

use std::time::{Duration, Instant};

use yq_core::platform::{Capture, Encoder};
use yq_core::protocol::Codec;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::gpu::{adapter_name, pick_render_gpu};
use yq_platform_windows::synth_capture::{SynthCapture, SynthDetail};

/// Segment length: two seconds at the requested cadence.
const SEGMENT_FRAMES: usize = 120;
const W: u32 = 3840;
const H: u32 = 2160;
const FPS: u32 = 60;
/// The construction bitrate for synthetic 4K: the middle of the design's
/// M8 band (4K60 desktop content 50-150 Mbit/s). The MFT reads it once as
/// a padding budget only (plan C probe / Task 4); rich content is not
/// held to it.
const BITRATE_KBPS: u32 = 80_000;
/// `next_frame` timeout per call: well above one frame interval, well
/// below the test's patience.
const FRAME_WAIT: Duration = Duration::from_millis(200);
/// Frames the MFT gets to warm up before anything is measured. Its first
/// outputs at 4K pay a fixed ~300 ms (first run below: both a 60-frame and
/// a 120-frame segment carried the same ~290 ms of extra time - a startup
/// cost, not a per-frame one); every formal measurement on this machine
/// excludes the warm-up the same way.
const WARM_UP_FRAMES: usize = 24;

/// Percentile of a sorted slice, nearest-rank.
fn percentile(sorted: &[f64], pct: f64) -> f64 {
    let index = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[index.clamp(1, sorted.len()) - 1]
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn synth_4k_frames_arrive_at_the_requested_cadence_and_encode() {
    let gpu = pick_render_gpu().unwrap();
    println!("render adapter: {}", adapter_name(&gpu.adapter));
    let mut capture = SynthCapture::new(&gpu, W, H, FPS, SynthDetail::Rich).unwrap();
    let display = capture.display();
    assert_eq!(u32::from(display.width), W, "the synth display size");
    assert_eq!(u32::from(display.height), H, "the synth display size");

    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, BITRATE_KBPS, 120).unwrap();

    let warm = warm_up(&mut capture, &mut enc);
    println!("warm-up: {WARM_UP_FRAMES} frames in {warm:.2?}");

    let started = Instant::now();
    let mut gen_us: Vec<f64> = Vec::new();
    let mut encode_ms: Vec<f64> = Vec::new();
    let mut bytes = 0u64;
    let mut keyframes = 0usize;
    while encode_ms.len() < SEGMENT_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        assert_eq!(u32::from(frame.display.width), W);
        assert_eq!(u32::from(frame.display.height), H);
        gen_us.push(capture.last_generate_ns() as f64 / 1_000.0);
        let t0 = Instant::now();
        let out = Encoder::encode(&mut enc, frame, false).unwrap();
        encode_ms.push(t0.elapsed().as_micros() as f64 / 1_000.0);
        bytes += out.data.len() as u64;
        if out.keyframe {
            keyframes += 1;
        }
    }
    let elapsed = started.elapsed();
    let fps_measured = encode_ms.len() as f64 / elapsed.as_secs_f64();
    let mbit = bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1_000_000.0;

    gen_us.sort_by(|a, b| a.total_cmp(b));
    encode_ms.sort_by(|a, b| a.total_cmp(b));
    let (gen_p50, gen_max) = (percentile(&gen_us, 50.0), gen_us[gen_us.len() - 1]);
    let (enc_p50, enc_p99) = (percentile(&encode_ms, 50.0), percentile(&encode_ms, 99.0));
    println!(
        "synth {W}x{H}@{FPS} rich: {len} frames in {elapsed:.2?} = {fps_measured:.1} fps, \
         {mbit:.1} Mbit/s; generate µs/frame p50 {gen_p50:.0} max {gen_max:.0}; \
         encode ms/frame p50 {enc_p50:.2} p99 {enc_p99:.2}; keyframes {keyframes}",
        len = encode_ms.len(),
    );

    // Counts and sizes hold in every build; timing bands are release-only
    // (R47): a debug build's unoptimized pattern generation and pipeline
    // scheduling cannot meet a 16.7 ms budget, and must not fail for it.
    assert_eq!(encode_ms.len(), SEGMENT_FRAMES);
    assert!(
        (0..=2).contains(&keyframes),
        "at most the segment's GOP keyframe: got {keyframes}"
    );
    if cfg!(debug_assertions) {
        return;
    }
    // Cadence: 60 fps ±5% over the measured segment, warm-up excluded.
    // The pacing spins to its due time (thread::sleep rounds up ~2 ms,
    // tokio timers run a system tick late - head constraint), so the
    // residual jitter is the encoder's.
    assert!(
        (57.0..=63.0).contains(&fps_measured),
        "a 60 fps synthetic source delivered {fps_measured:.1} fps over the segment"
    );
    // Generation budget: the GPU-side copy plus one flush must stay inside
    // half a frame interval so capture never becomes the bottleneck (a
    // full-frame CPU upload would be ~16 ms at this machine's ~2 GB/s).
    assert!(
        gen_max <= 8_300.0,
        "generating one 4K frame took {gen_max:.0} µs at worst (budget 8.33 ms)"
    );
    // Encode budget: the hard bound is the 16.7 ms frame budget at 60 fps.
    // The design's own stage numbers for 4K60 (conversion 1-3 ms + encode
    // 3-8 ms, section 7.5) top out at 11 ms p50; this machine's steady
    // state sits above that band and inside the frame budget - measured,
    // printed, and recorded in the plan, not widened away. A p50 past
    // 16.7 ms would mean 4K60 is beyond this hardware: a measurement
    // finding, reported as such.
    assert!(
        enc_p50 <= 16.7,
        "encoding one 4K frame took {enc_p50:.2} ms p50 (frame budget 16.7 ms)"
    );
}

/// Feeds `count` frames to the encoder without measuring anything; returns
/// the wall time it took (printed for the record).
fn warm_up(capture: &mut SynthCapture, enc: &mut MfEncoder) -> Duration {
    let started = Instant::now();
    for _ in 0..WARM_UP_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        let _ = Encoder::encode(enc, frame, false).unwrap();
    }
    started.elapsed()
}

/// The plain path (`--detail plain`): same machinery, a 64x64 moving block
/// on a static background instead of the scroll + noise. The same
/// two-second measured segment through the same encoder, warm-up excluded;
/// counts hold in every build, the cadence band is release-only.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn synth_plain_4k_frames_stay_on_cadence_and_encode() {
    let gpu = pick_render_gpu().unwrap();
    let mut capture = SynthCapture::new(&gpu, W, H, FPS, SynthDetail::Plain).unwrap();
    assert_eq!(u32::from(capture.display().width), W);
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, BITRATE_KBPS, 120).unwrap();

    let warm = warm_up(&mut capture, &mut enc);
    let started = Instant::now();
    let mut keyframes = 0usize;
    for _ in 0..SEGMENT_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        assert_eq!(u32::from(frame.display.height), H);
        let out = Encoder::encode(&mut enc, frame, false).unwrap();
        if out.keyframe {
            keyframes += 1;
        }
    }
    let elapsed = started.elapsed();
    let fps_measured = SEGMENT_FRAMES as f64 / elapsed.as_secs_f64();
    println!(
        "synth {W}x{H}@{FPS} plain: warm-up {warm:.2?}; {SEGMENT_FRAMES} frames in \
         {elapsed:.2?} = {fps_measured:.1} fps; keyframes {keyframes}"
    );
    assert!(
        (0..=1).contains(&keyframes),
        "at most the segment's GOP keyframe: got {keyframes}"
    );
    if cfg!(debug_assertions) {
        return;
    }
    // Same band as the rich segment: the segment is two seconds so that
    // one desktop hiccup does not fail it - the band stays where it is.
    assert!(
        (57.0..=63.0).contains(&fps_measured),
        "a 60 fps plain synthetic source delivered {fps_measured:.1} fps over the segment"
    );
}
```

`crates/yq-bench/tests/cli.rs` 末尾追加（既有测试 `hidden_child_roles_parse_but_are_not_listed` 里的一处断言同改：`args.bitrate_kbps == 4000` 改 `Some(4000)`，字段改成了 `Option`）:

```rust
/// The synthetic source parses with its own knobs: rich detail by default,
/// the M8-derived bitrate default, and the source label in the default
/// report path (plan C Task 9).
#[test]
fn synth_source_parses_with_m8_defaults_and_the_synth_label() {
    let cli = Cli::parse_from([
        "yq-bench", "stream", "--source", "synth", "--width", "3840", "--height", "2160",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.source, Source::Synth);
    assert_eq!(
        opts.detail,
        yq_bench::Detail::Rich,
        "rich is the 4K measurement's content"
    );
    assert_eq!(
        opts.bitrate_kbps, 80_000,
        "the synth default sits in the middle of the design's M8 band"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-3840x2160-synth.json"),
    );
}

/// The scene default keeps its 8000 kbps; `--detail` follows onto the opts
/// wherever the source points (it is only read by `--source synth`).
#[test]
fn the_scene_default_keeps_its_bitrate_and_detail_follows_the_flag() {
    let cli = Cli::parse_from(["yq-bench", "stream", "--detail", "plain"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.bitrate_kbps, 8000, "the scene default is unchanged");
    assert_eq!(opts.detail, yq_bench::Detail::Plain);
    assert_eq!(opts.source, Source::Scene);
}

/// The bitrate default is a function of the source (M8's middle for the
/// synthetic 4K source, the plan A default otherwise).
#[test]
fn the_bitrate_default_follows_the_source() {
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Synth), 80_000);
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Scene), 8_000);
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Desktop), 8_000);
}

/// The labels the child command line and the report notes carry.
#[test]
fn source_and_detail_labels_round_through_the_cli() {
    assert_eq!(Source::Synth.as_label(), "synth");
    assert_eq!(yq_bench::Detail::Plain.as_label(), "plain");
    assert_eq!(yq_bench::Detail::Rich.as_label(), "rich");
    let cli = Cli::parse_from([
        "yq-bench",
        "_controlled",
        "--ticket-file",
        "t.txt",
        "--source",
        "synth",
        "--detail",
        "plain",
    ]);
    let Command::Controlled(args) = cli.command else {
        panic!("the _controlled subcommand should parse into Command::Controlled");
    };
    assert_eq!(args.source, Source::Synth);
    assert_eq!(args.detail, yq_bench::Detail::Plain);
}
```

`crates/yq-bench/tests/report.rs` 末尾追加（文件的 `report_with` 助手照旧可用；spiky 那条自建阶段，因为助手每阶段只放一个样本、p99 会等于 p50。字面量里的 `extra: None` 是计划 B 的 Task 16 给 `Report` 加的字段，见本任务开头）:

```rust
/// The synthetic 4K gate carries the design's exit-condition numbers
/// (plan C Task 9): the 35 ms median from section 8's step 1, and the
/// p99/fps initial values documented in the plan. The check must pass a
/// report inside the bands, name a median miss, and name a p99 miss (a
/// spiky stream whose median is fine but whose worst percentile blows the
/// receiver's frame deadline).
#[test]
fn the_synth_4k_gate_uses_the_designs_numbers() {
    let t = BenchThresholds::synth_4k();
    assert_eq!(t.glass_to_glass_p50_ms, 35.0);
    assert_eq!(t.glass_to_glass_p99_ms, 60.0);
    assert_eq!(t.min_fps, 55.0);

    let pass = report_with(&[("glass_to_glass_ms", 34.9), ("frame_interval_ms", 18.1)]);
    assert_eq!(check_stream(&pass, &t), Ok(()));

    let slow = report_with(&[("glass_to_glass_ms", 35.1), ("frame_interval_ms", 18.1)]);
    let misses = check_stream(&slow, &t).unwrap_err();
    assert!(
        misses
            .iter()
            .any(|miss| miss.contains("exceeds the 35.0 ms threshold")),
        "{misses:?}"
    );

    // A spiky stage: 90 samples at 30 ms and 10 at 70 ms. The median is
    // fine, the 99th percentile is over the 60 ms the receiver's frame
    // deadline already invalidates - the p99 line must fire, and alone.
    let mut spiky = Samples::new();
    for _ in 0..90 {
        spiky.push(30.0);
    }
    for _ in 0..10 {
        spiky.push(70.0);
    }
    let mut stages = Vec::new();
    stages.push(StageStat::new("glass_to_glass_ms", "ms", &spiky));
    let mut interval = Samples::new();
    interval.push(18.1);
    stages.push(StageStat::new("frame_interval_ms", "ms", &interval));
    let spiky_report = Report {
        title: "t".into(),
        env: serde_json::Value::Null,
        network_label: NETWORK_LABEL.into(),
        stages,
        notes: vec![],
        // Plan B's field (its Task 16); every Report literal carries it.
        extra: None,
    };
    let misses = check_stream(&spiky_report, &t).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("p99"), "{misses:?}");
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test synth_capture -j 6`
Expected: 编译失败——`error[E0432]: unresolved import yq_platform_windows::synth_capture`（`could not find synth_capture in yq_platform_windows`），测试文件第 21 行。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 600 cargo test -p yq-bench --test cli --test report -j 6`
Expected: 编译失败——`error[E0433]: cannot find Detail in yq_bench`（五处）、`error[E0609]: no field `detail`…`（新测试读 `args.detail`）、`error[E0599]: no associated function or constant named synth_4k found for struct yq_bench::report::BenchThresholds`、`error[E0425]: cannot find function default_bitrate_kbps in crate yq_bench`（三处）；`Source::Synth` 同样报不存在。

- [ ] **Step 3: 实现 synth_capture（平台 crate）**

`crates/yq-platform-windows/src/lib.rs`：模块表按字母序加一行（`pub mod synth;` 之后）:

```rust
#[cfg(windows)]
pub mod synth_capture;
```

`crates/yq-platform-windows/src/synth_capture.rs`（新文件，完整）:

```rust
//! A synthetic [`Capture`]: deterministic, per-frame-varying BGRA textures
//! at a requested size and cadence, drawn on a given [`Gpu`]'s D3D11
//! device. It exists because the reference machine's only panel is
//! 3072x1920 at 60 Hz (design section 4): the 4K targets (the M6 median,
//! the M8 bitrate band, the 35 ms exit condition) can only be exercised
//! end to end with a synthetic 4K source standing in for the capture.
//!
//! Where the pixels come from: the expensive parts never cross the bus
//! twice. The static pattern is uploaded once at construction; every frame
//! is GPU-side work (a full-frame window copy of a scroll base for
//! [`SynthDetail::Rich`], a 64x64 block restore for [`SynthDetail::Plain`])
//! plus at most a few hundred KB of fresh CPU-side noise. A full 4K BGRA
//! frame is 33 MB; uploading one per frame from the CPU would cost ~16 ms
//! at the machine's measured ~2 GB/s - an entire frame budget - so nothing
//! per-frame crosses the bus except the noise strips.
//!
//! Cadence: a frame is due every `1_000_000_000 / fps` ns on the
//! `monotonic_ns()` timeline. The wait is `std::thread::sleep` down to the
//! last ~1.5 ms and a spin after that: the plan C probe measured
//! `thread::sleep` rounding (up to ~2.2 ms) and tokio timers firing a
//! whole system tick late (p50 8-9 ms), and neither fits a 16.7 ms frame
//! interval. `next_frame` returns the due frame, or `Ok(None)` when the
//! caller's timeout expires first - the same polling contract the DXGI
//! capture gives the sender pipeline and the fps cap. The first frame goes
//! out at once (a session's first frame waits for nothing) and anchors the
//! grid; a frame whose generation overran its interval re-anchors at
//! "now + interval" instead of catching up with a burst.
//!
//! Textures rotate through a small pool, one more consumer-depth than the
//! pipeline ever holds: a consumer may still be reading frame n while n+1
//! is drawn, so a texture is only reused several frames later. Every frame
//! is flushed before it is handed over, so its content is final at
//! `capture_ns` - the same discipline the DXGI capture keeps before
//! `ReleaseFrame`.

use core::ffi::c_void;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BOX, D3D11_RESOURCE_MISC_FLAG, ID3D11DeviceContext, ID3D11Texture2D,
};

use yq_core::clock::monotonic_ns;
use yq_core::platform::{Capture, CapturedFrame, PlatformError};
use yq_core::protocol::DisplayInfo;

use crate::gpu::{Gpu, create_bgra_texture, upload_bytes};
use crate::gpu_wait::gpu_flush_and_wait;
use crate::texture::WinTexture;

/// How many frames may be in flight before a texture is reused (the DXGI
/// capture's pool carries the same bound).
const POOL: usize = 4;

/// The scroll modulus of the rich pattern: its checker repeats every 8 px,
/// so the base is `SCROLL` px wider and taller than the frame and the
/// window offset is `frame_no % SCROLL`.
const SCROLL: u32 = 8;

/// The moving block's size on the plain pattern.
const BLOCK: u32 = 64;

/// How much entropy the source carries per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthDetail {
    /// Cheap content: a static gradient background, one 64x64 block that
    /// moves per frame. Two small GPU ops per frame, no CPU pattern work -
    /// the cheap side the CBR padding budget is read against (Task 4).
    Plain,
    /// Expensive content: a checkerboard scrolled one pixel per frame (one
    /// full-frame GPU copy) plus two fresh LCG noise blocks per frame
    /// (incompressible, so the encoder really has bits to spend). At
    /// 1080p60 this is Task 4's rich pattern (~9-10 Mbit/s); at 4K60 it
    /// demands roughly four times that.
    Rich,
}

/// Position of the plain pattern's moving block for `frame_no` (the same
/// recipe as `synth::make_bgra_pattern`'s square).
fn moving_block(w: u32, h: u32, frame_no: u64) -> (u32, u32) {
    let x = frame_no.wrapping_mul(13) % u64::from(w.saturating_sub(BLOCK) + 1);
    let y = frame_no.wrapping_mul(7) % u64::from(h.saturating_sub(BLOCK) + 1);
    (x as u32, y as u32)
}

/// Sizes of the two noise blocks at a frame height: Task 4's rich pattern
/// at 1080p (96x54 and 56x56), scaled linearly in whole steps of the
/// height, so 4K carries four times the area - and roughly four times the
/// per-frame demand.
fn noise_block_sizes(height: u32) -> [(u32, u32); 2] {
    let step = (height / 1080).max(1);
    [(96 * step, 54 * step), (56 * step, 56 * step)]
}

/// The noise blocks clamped to a capture size (a source smaller than the
/// pattern's largest block still gets the biggest blocks that fit).
fn noise_layout(width: u32, height: u32) -> [(u32, u32); 2] {
    noise_block_sizes(height).map(|(bw, bh)| (bw.min(width), bh.min(height)))
}

/// Origin of noise block `which` for `frame_no` (Task 4's movement: the
/// first block sweeps from the top left, the second from the bottom right).
fn noise_block_origin(w: u32, h: u32, bw: u32, bh: u32, frame_no: u64, which: usize) -> (u32, u32) {
    let f = frame_no;
    let (span_x, span_y) = (
        u64::from(w.saturating_sub(bw).max(1)),
        u64::from(h.saturating_sub(bh).max(1)),
    );
    match which {
        0 => (
            (f.wrapping_mul(37) % span_x) as u32,
            (f.wrapping_mul(23) % span_y) as u32,
        ),
        _ => (
            w.saturating_sub(bw)
                .saturating_sub((f.wrapping_mul(19) % span_x) as u32),
            h.saturating_sub(bh)
                .saturating_sub((f.wrapping_mul(29) % span_y) as u32),
        ),
    }
}

/// Per-frame seed of noise block `which`: varies every frame, differs
/// between the blocks, never zero (the LCG below keeps its low bit set).
fn noise_seed(frame_no: u64, which: usize) -> u64 {
    frame_no ^ 0x5DEE_CE66Du64.wrapping_mul(which as u64 + 1) | 1
}

/// Fills a tightly packed BGRA buffer with fresh LCG noise (B, G, R from
/// three bit slices of one state, alpha opaque). Deterministic in `seed`.
fn fill_noise(out: &mut [u8], seed: u64) {
    let mut s = seed;
    for px in out.as_chunks_mut::<4>().0 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        px[0] = (s >> 33) as u8;
        px[1] = (s >> 41) as u8;
        px[2] = (s >> 25) as u8;
        px[3] = 255;
    }
}

/// The static plain background (the recipe of `synth::make_bgra_pattern`
/// without the moving square): horizontal gradient on B, vertical gradient
/// on G, a 64-pixel checker on R, opaque alpha. Uploaded once.
fn plain_background(w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    let (pixels, _) = buf.as_chunks_mut::<4>();
    for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
        let g = ((y * 255) / h.saturating_sub(1).max(1)) as u8;
        let checker_row = (y >> 6) & 1;
        for (x, px) in row.iter_mut().enumerate() {
            px[0] = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            px[1] = g;
            px[2] = if ((x >> 6) ^ checker_row) & 1 == 1 {
                90
            } else {
                30
            };
            px[3] = 255;
        }
    }
    buf
}

/// The rich scroll base, `SCROLL` px wider and taller than the frame so a
/// window at offset `frame_no % SCROLL` never reads past it: the same
/// gradients as the plain background, plus a 4x4 checker on R (period 8)
/// whose phase the scrolling window advances one pixel per frame.
/// Uploaded once.
fn rich_base(w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    let (pixels, _) = buf.as_chunks_mut::<4>();
    for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
        let g = ((y * 255) / h.saturating_sub(1).max(1)) as u8;
        for (x, px) in row.iter_mut().enumerate() {
            px[0] = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            px[1] = g;
            px[2] = if ((x >> 2) ^ (y >> 2)) & 1 == 1 {
                70
            } else {
                30
            };
            px[3] = 255;
        }
    }
    buf
}

/// A `D3D11_BOX` for the pixel rectangle at (`x`, `y`) of `size`.
fn pixel_region(x: u32, y: u32, w: u32, h: u32) -> D3D11_BOX {
    D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + w,
        bottom: y + h,
        back: 1,
    }
}

/// Uploads a tightly packed BGRA buffer into the pixel rectangle `region`
/// (the per-frame noise strips and the plain block: small
/// `UpdateSubresource` calls, never a whole frame).
fn update_region(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    region: &D3D11_BOX,
    data: &[u8],
) -> Result<(), PlatformError> {
    let (w, h) = (region.right - region.left, region.bottom - region.top);
    let row = w * 4;
    let expected = row as usize * h as usize;
    if data.len() != expected {
        return Err(PlatformError::Other(format!(
            "region {w}x{h} needs {expected} bytes, got {}",
            data.len()
        )));
    }
    let region_ptr = region as *const D3D11_BOX;
    unsafe {
        context.UpdateSubresource(
            tex,
            0,
            Some(region_ptr),
            data.as_ptr().cast::<c_void>(),
            row,
            row * h,
        );
    }
    Ok(())
}

/// Copies the `size` rectangle from `src` at `src_xy` to `dst` at `dst_xy`
/// (GPU -> GPU, same adapter: the rich scroll and the plain block's erase).
fn copy_region(
    context: &ID3D11DeviceContext,
    dst: &ID3D11Texture2D,
    dst_xy: (u32, u32),
    src: &ID3D11Texture2D,
    src_xy: (u32, u32),
    size: (u32, u32),
) -> Result<(), PlatformError> {
    let region = pixel_region(src_xy.0, src_xy.1, size.0, size.1);
    let region_ptr = &region as *const D3D11_BOX;
    unsafe {
        context.CopySubresourceRegion(dst, 0, dst_xy.0, dst_xy.1, 0, src, 0, Some(region_ptr));
    }
    Ok(())
}

/// Sleeps until `due_ns` on the monotonic timeline, but never longer than
/// `timeout`; `true` when `due_ns` was reached (the frame is due now).
/// Sleeps down to the last ~1.5 ms, then spins: see the module header for
/// why neither `thread::sleep` alone nor a tokio timer fits a frame
/// interval.
fn wait_until_due(due_ns: u64, timeout: Duration) -> bool {
    const SPIN_WINDOW_NS: u64 = 1_500_000;
    let hard_ns = monotonic_ns().saturating_add(timeout.as_nanos() as u64);
    if hard_ns <= due_ns {
        // The caller's timeout expires before the frame is due: sleep it
        // whole, no precision needed.
        std::thread::sleep(timeout);
        return false;
    }
    loop {
        let now = monotonic_ns();
        if now >= due_ns {
            return true;
        }
        if now + SPIN_WINDOW_NS < due_ns {
            std::thread::sleep(Duration::from_nanos(due_ns - now - SPIN_WINDOW_NS));
        } else {
            std::hint::spin_loop();
        }
    }
}

/// The synthetic capture source; see the module header.
pub struct SynthCapture {
    context: ID3D11DeviceContext,
    width: u32,
    height: u32,
    interval_ns: u64,
    detail: SynthDetail,
    /// Rotating copy targets; see the module header for the bound.
    pool: [ID3D11Texture2D; POOL],
    slot: usize,
    /// Rich: the scroll base. Plain: the static background the moving
    /// block is restored from.
    base: ID3D11Texture2D,
    /// The block each pool texture currently shows (plain): the next frame
    /// erases it from the untouched background.
    drawn: [Option<(u32, u32)>; POOL],
    /// The opaque white block, uploaded per frame at its new position
    /// (plain).
    block_pixels: Vec<u8>,
    /// Fresh noise per frame, refilled in place (rich).
    noise: [Vec<u8>; 2],
    /// When the next frame is due on the monotonic timeline; `None` before
    /// the first frame, which goes out at once.
    next_due_ns: Option<u64>,
    frame_no: u64,
    /// Cost of the most recent [`SynthCapture::produce_frame`], GPU wait
    /// included: is generation cheap enough for the cadence is answerable
    /// from outside, and the bench prints it.
    last_generate_ns: u64,
}

impl SynthCapture {
    /// Builds the source on `gpu`'s device: `width x height` BGRA textures,
    /// one frame every `1_000_000_000 / fps` ns, content per `detail`. The
    /// reported `display_id` is 0, matching the bench's `VideoOffer`.
    pub fn new(
        gpu: &Gpu,
        width: u32,
        height: u32,
        fps: u32,
        detail: SynthDetail,
    ) -> Result<Self, PlatformError> {
        if fps == 0 {
            return Err(PlatformError::Other(
                "a synthetic capture needs a nonzero fps".into(),
            ));
        }
        if width == 0 || height == 0 {
            return Err(PlatformError::Other(
                "a synthetic capture needs a nonzero size".into(),
            ));
        }
        let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
        let mut pool = Vec::with_capacity(POOL);
        for _ in 0..POOL {
            pool.push(create_bgra_texture(&gpu.device, width, height, none, misc)?);
        }
        let pool: [ID3D11Texture2D; POOL] = pool
            .try_into()
            .map_err(|_| PlatformError::Other("texture pool size mismatch".into()))?;

        // The plain pool starts on the untouched background (its frames
        // only ever touch the block's rectangle); the rich pool needs no
        // initialization - every frame overwrites it wholesale.
        let base = match detail {
            SynthDetail::Plain => {
                let background = plain_background(width, height);
                for tex in &pool {
                    upload_bytes(&gpu.context, tex, &background, width as usize * 4)?;
                }
                create_bgra_texture(&gpu.device, width, height, none, misc)?
            }
            SynthDetail::Rich => {
                let base =
                    create_bgra_texture(&gpu.device, width + SCROLL, height + SCROLL, none, misc)?;
                upload_bytes(
                    &gpu.context,
                    &base,
                    &rich_base(width + SCROLL, height + SCROLL),
                    (width + SCROLL) as usize * 4,
                )?;
                base
            }
        };

        let noise_layout = noise_layout(width, height);
        let noise = match detail {
            SynthDetail::Plain => [Vec::new(), Vec::new()],
            SynthDetail::Rich => [
                vec![0u8; (noise_layout[0].0 * noise_layout[0].1 * 4) as usize],
                vec![0u8; (noise_layout[1].0 * noise_layout[1].1 * 4) as usize],
            ],
        };
        let block_pixels = match detail {
            SynthDetail::Plain => vec![255u8; (BLOCK * BLOCK * 4) as usize],
            SynthDetail::Rich => Vec::new(),
        };

        Ok(Self {
            context: gpu.context.clone(),
            width,
            height,
            interval_ns: 1_000_000_000 / u64::from(fps),
            detail,
            pool,
            slot: 0,
            base,
            drawn: [None; POOL],
            block_pixels,
            noise,
            next_due_ns: None,
            frame_no: 0,
            last_generate_ns: 0,
        })
    }

    /// GPU cost of producing the most recent frame (draw + flush, wait
    /// included, cadence wait excluded): printed by the bench and asserted
    /// by the GPU test against the frame budget.
    pub fn last_generate_ns(&self) -> u64 {
        self.last_generate_ns
    }

    /// Draws frame `frame_no` into the next pool texture, flushes, stamps
    /// it. Every per-frame cost lands in `last_generate_ns`.
    fn produce_frame(&mut self) -> Result<CapturedFrame, PlatformError> {
        let started = monotonic_ns();
        let frame_no = self.frame_no;
        self.frame_no += 1;
        let slot = self.slot % POOL;
        self.slot += 1;
        let tex = self.pool[slot].clone();
        match self.detail {
            SynthDetail::Plain => self.produce_plain(slot, &tex, frame_no)?,
            SynthDetail::Rich => self.produce_rich(&tex, frame_no)?,
        }
        gpu_flush_and_wait(&self.context)?;
        self.last_generate_ns = monotonic_ns().saturating_sub(started);
        Ok(CapturedFrame {
            texture: WinTexture::new(tex).as_video_texture(),
            capture_ns: monotonic_ns(),
            display: DisplayInfo {
                display_id: 0,
                width: self.width.min(u16::MAX as u32) as u16,
                height: self.height.min(u16::MAX as u32) as u16,
            },
        })
    }

    /// Erases the block the texture still shows and draws the new one: two
    /// 64x64-px region updates, no full-frame work.
    fn produce_plain(
        &mut self,
        slot: usize,
        tex: &ID3D11Texture2D,
        frame_no: u64,
    ) -> Result<(), PlatformError> {
        if let Some((x, y)) = self.drawn[slot] {
            copy_region(
                &self.context,
                tex,
                (x, y),
                &self.base,
                (x, y),
                (BLOCK, BLOCK),
            )?;
        }
        let (x, y) = moving_block(self.width, self.height, frame_no);
        let region = pixel_region(x, y, BLOCK, BLOCK);
        update_region(&self.context, tex, &region, &self.block_pixels)?;
        self.drawn[slot] = Some((x, y));
        Ok(())
    }

    /// Scrolls the base one pixel per frame (one full-frame GPU-side copy:
    /// 33 MB inside the device at 4K, never across the bus) and stamps two
    /// fresh noise blocks over it.
    fn produce_rich(&mut self, tex: &ID3D11Texture2D, frame_no: u64) -> Result<(), PlatformError> {
        let scroll = (frame_no % u64::from(SCROLL)) as u32;
        copy_region(
            &self.context,
            tex,
            (0, 0),
            &self.base,
            (scroll, scroll),
            (self.width, self.height),
        )?;
        for (which, (bw, bh)) in noise_layout(self.width, self.height)
            .into_iter()
            .enumerate()
        {
            let (x, y) = noise_block_origin(self.width, self.height, bw, bh, frame_no, which);
            fill_noise(&mut self.noise[which], noise_seed(frame_no, which));
            let region = pixel_region(x, y, bw, bh);
            update_region(&self.context, tex, &region, &self.noise[which])?;
        }
        Ok(())
    }
}

impl Capture for SynthCapture {
    /// The synthetic size (the capture's own display has nothing to do
    /// with the machine's panels).
    fn display(&self) -> DisplayInfo {
        DisplayInfo {
            display_id: 0,
            width: self.width.min(u16::MAX as u32) as u16,
            height: self.height.min(u16::MAX as u32) as u16,
        }
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        let Some(due) = self.next_due_ns else {
            // The first frame goes out at once and anchors the grid.
            let frame = self.produce_frame()?;
            self.next_due_ns = Some(monotonic_ns().saturating_add(self.interval_ns));
            return Ok(Some(frame));
        };
        if !wait_until_due(due, timeout) {
            // The caller's poll window closed first: the frame stays due
            // and the next call resumes the same wait.
            return Ok(None);
        }
        let frame = self.produce_frame()?;
        let now = monotonic_ns();
        self.next_due_ns = Some(if now.saturating_sub(due) > self.interval_ns {
            // Generation overran the interval (a stall): re-anchor at now,
            // never catch up with a burst.
            now.saturating_add(self.interval_ns)
        } else {
            due.saturating_add(self.interval_ns)
        });
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        SynthDetail, moving_block, noise_block_origin, noise_block_sizes, noise_layout, noise_seed,
        wait_until_due,
    };
    use yq_core::clock::monotonic_ns;

    /// The moving block stays inside the frame and moves on consecutive
    /// frames (frame 0 opens at the origin, the synth.rs recipe).
    #[test]
    fn the_moving_block_stays_inside_and_moves() {
        for (w, h) in [(1920u32, 1080u32), (3840u32, 2160u32), (1280u32, 720u32)] {
            let (x0, y0) = moving_block(w, h, 0);
            assert_eq!((x0, y0), (0, 0));
            for f in 1..1_000u64 {
                let (x, y) = moving_block(w, h, f);
                assert!(x + 64 <= w && y + 64 <= h, "{w}x{h} frame {f}: ({x}, {y})");
            }
            let (x1, y1) = moving_block(w, h, 1);
            assert!(
                (x1, y1) != (x0, y0),
                "frame 1 must move the block at {w}x{h}"
            );
        }
    }

    /// The noise blocks are Task 4's rich pattern at 1080p and four times
    /// the area at 4K; clamping keeps them inside smaller frames.
    #[test]
    fn noise_blocks_match_the_task4_pattern_and_scale_with_height() {
        assert_eq!(noise_block_sizes(1080), [(96, 54), (56, 56)]);
        assert_eq!(noise_block_sizes(2160), [(192, 108), (112, 112)]);
        assert_eq!(noise_block_sizes(720), [(96, 54), (56, 56)], "step min 1");
        assert_eq!(noise_layout(1920, 1080), [(96, 54), (56, 56)]);
        assert_eq!(noise_layout(100, 1080), [(96, 54), (56, 56)], "clamped x");
    }

    /// Both noise blocks' origins keep their blocks inside the frame for a
    /// sweep of frame numbers, at both 1080p and 4K.
    #[test]
    fn noise_block_origins_stay_inside() {
        for (w, h) in [(1920u32, 1080u32), (3840u32, 2160u32)] {
            for (bw, bh) in noise_layout(w, h) {
                for which in 0..2usize {
                    for f in 0..10_000u64 {
                        let (x, y) = noise_block_origin(w, h, bw, bh, f, which);
                        assert!(x + bw <= w && y + bh <= h, "{w}x{h} f={f}: ({x}, {y})");
                    }
                }
            }
        }
    }

    /// The noise seed is deterministic in (frame, block) and varies in
    /// both; the first frame is never zero (the LCG needs a nonzero state).
    #[test]
    fn noise_seeds_are_deterministic_and_vary() {
        assert_eq!(noise_seed(7, 0), noise_seed(7, 0));
        assert_ne!(noise_seed(7, 0), noise_seed(8, 0));
        assert_ne!(noise_seed(7, 0), noise_seed(7, 1));
        assert_ne!(noise_seed(0, 0), 0);
        assert_ne!(noise_seed(0, 1), 0);
    }

    /// The cadence wait: a due time in the past is immediate, a near due
    /// time is met precisely enough to count on, and a caller timeout that
    /// expires first returns false without waiting past it.
    #[test]
    fn the_cadence_wait_meets_its_due_time_or_reports_the_timeout() {
        // Due in the past: immediate.
        assert!(wait_until_due(
            monotonic_ns().saturating_sub(1),
            Duration::from_secs(1)
        ));
        // Due in 5 ms, generous timeout: met, and not early.
        let due = monotonic_ns() + 5_000_000;
        let started = Instant::now();
        assert!(wait_until_due(due, Duration::from_secs(1)));
        assert!(started.elapsed() >= Duration::from_millis(4));
        // Due in 50 ms, timeout 10 ms: the timeout wins.
        let due = monotonic_ns() + 50_000_000;
        let started = Instant::now();
        assert!(!wait_until_due(due, Duration::from_millis(10)));
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    /// The detail enum's variants are the two content levels the bench's
    /// `--detail` names; `Copy` so the capture can carry it by value.
    #[test]
    fn detail_variants_are_plain_and_rich() {
        let rich = SynthDetail::Rich;
        let copy = rich;
        assert_eq!(rich, copy);
        assert_ne!(SynthDetail::Plain, SynthDetail::Rich);
    }
}
```

`crates/yq-platform-windows/src/media.rs`，两处。导入表加一行（`use crate::synth_capture::...`；既有行 `use crate::gpu::{Gpu, pick_render_gpu};` 不动）:

```rust
use crate::gpu::{Gpu, pick_render_gpu};
use crate::synth_capture::{SynthCapture, SynthDetail};
```


`controlled_media` 之后追加新函数（`ControlledMedia` 结构体不动）:

```rust
/// Builds the controlled side's media for a synthetic source (plan C
/// Task 9): the encoder is exactly [`controlled_media`]'s; the "capture"
/// is a [`SynthCapture`] drawing deterministic `width x height` BGRA
/// frames at `fps` with `detail`'s entropy, on the same GPU as the
/// encoder. No desktop session and no window are involved: this is the
/// 4K path a machine without a 4K panel can still measure end to end
/// (design section 8, 验证硬件的限制). The reported display id is 0,
/// matching [`controlled_media`]'s DXGI default.
pub fn controlled_media_synth(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = Box::new(SynthCapture::new(
        &gpu,
        u32::from(width),
        u32::from(height),
        fps,
        detail,
    )?);
    let encoder = MfEncoder::new(&gpu, codec, width, height, bitrate_kbps, gop)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}
```

- [ ] **Step 4: 接线 yq-bench**

每个块都以符号名为锚点，是替换/追加的原文片段。计划 B 的 Task 16 与计划 C 的 Task 3、7、8 也在这些文件里动手：Task 16 加 `click` / `click_pad` 模块、`Command::Click`、`Report.extra`、`BenchThresholds.click_p50_ms`，给基准 crate 的 `ControlledArgs`、`ControllerArgs` 各加过字段，并在 `controlled_command` / `controller_command` 里追加 `.args` 行（见本任务开头"与计划 B 的重叠"）；Task 3、Task 7 只动 `SenderConfig` 字面量与 `yq-core`。下面写成整块的 `ControlledArgs` 与写成整函数的 `controlled_command` 取自计划 B 之前的树：在这两处只增删本任务自己的行，计划 B 的字段与 `.args` 行原样保留（`--detail` 那一行与 Task 16 追加的 `.args` 行共存）。

`crates/yq-bench/src/stream.rs`，四处。`Source` 枚举到 `StreamOpts` 结构体（含 `Detail`）整块替换:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Source {
    Scene,
    Desktop,
    /// A deterministic GPU-drawn source (`crates/yq-platform-windows`
    /// `SynthCapture`): the 4K path a machine without a 4K panel can still
    /// measure end to end (design section 8, 验证硬件的限制).
    Synth,
}

impl Source {
    /// The lowercase label used in CLI values, report notes and file names.
    pub fn as_label(self) -> &'static str {
        match self {
            Source::Scene => "scene",
            Source::Desktop => "desktop",
            Source::Synth => "synth",
        }
    }
}

/// How much entropy the synthetic source carries per frame (`--detail`;
/// only read by `--source synth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Detail {
    /// Cheap content: a static background with one moving block - the
    /// cheap side a CBR padding budget is read against.
    Plain,
    /// Expensive content: a scrolled checkerboard plus fresh noise per
    /// frame - the content the 4K measurement runs on.
    Rich,
}

impl Detail {
    /// The lowercase label used in CLI values and the child command line.
    pub fn as_label(self) -> &'static str {
        match self {
            Detail::Plain => "plain",
            Detail::Rich => "rich",
        }
    }
}

/// Rich is the default: the synthetic source exists for the 4K
/// measurement, and that measurement runs on demanding content.
impl Default for Detail {
    fn default() -> Self {
        Detail::Rich
    }
}

/// Everything one `stream` run needs; `skip_quiet_window` exists only for
/// tests (the CLI never sets it — a report from a skipped quiet wait cannot
/// count as evidence).
#[derive(Debug, Clone)]
pub struct StreamOpts {
    pub seconds: u64,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub source: Source,
    pub detail: Detail,
    pub out: PathBuf,
    pub check: bool,
    pub skip_quiet_window: bool,
}
```

`run_stream` 里 `_controlled` 子进程的参数字面量（`controller_command` 的不动；计划 B 的 Task 16 给 `ControlledArgs` 加的 `click_pad` / `click_rect` / `click_log` 在计划 B 之后的文本里已经出现在这个字面量中，保留它们，这里只把 `bitrate_kbps` 包成 `Some(..)` 并加 `detail`）:

```rust
    children.spawn(
        controlled_command(
            &bench_exe,
            &ControlledArgs {
                ticket_file: ticket.clone(),
                seconds: opts.seconds,
                width: opts.width,
                height: opts.height,
                bitrate_kbps: Some(opts.bitrate_kbps),
                source: opts.source,
                detail: opts.detail,
                runs: 1,
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", opts.source.as_label()),
    )?;
```

`controlled_command` 整函数替换（`controller_command` 不动；计划 B 的 Task 16 在这个函数里追加过它自己的 `.args` 行——计划 B 之后的文本里那些行原样保留，本任务只把码率改成先解析再传、`--source` 改成按标签传、加 `--detail` 一行）:

```rust
pub(crate) fn controlled_command(
    bench_exe: &Path,
    args: &ControlledArgs,
) -> Result<Command, String> {
    // The parent always passes the bitrate explicitly; the source default
    // is only here so a hand-built args struct still produces a valid
    // command line (the same rule the child applies to its own args).
    let bitrate_kbps = args
        .bitrate_kbps
        .unwrap_or_else(|| crate::default_bitrate_kbps(args.source));
    let mut cmd = Command::new(bench_exe);
    cmd.args(["_controlled", "--ticket-file"])
        .arg(&args.ticket_file)
        .args(["--seconds", &args.seconds.to_string()])
        .args(["--width", &args.width.to_string()])
        .args(["--height", &args.height.to_string()])
        .args(["--bitrate-kbps", &bitrate_kbps.to_string()])
        .args(["--source", args.source.as_label()])
        .args(["--detail", args.detail.as_label()])
        .args(["--runs", &args.runs.to_string()])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    Ok(cmd)
}
```

`crates/yq-bench/src/lib.rs`，五处。重导出行把 `Detail` 加进 `pub use stream::{…}`，其后到 `Cli` 文档之间加默认码率函数:

```rust
pub use first_frame::{FirstFrameOpts, run_first_frame};
pub use stream::{Detail, Source, StreamOpts, run_stream};

/// The bitrate a source's run defaults to when the command line names no
/// `--bitrate-kbps`: the middle of the design's M8 band for the synthetic
/// source (4K60 desktop content 50-150 Mbit/s; the MFT reads it once as a
/// CBR padding budget only - plan C probe / Task 4 - so rich content is
/// not held to it), plan A's 8000 otherwise.
pub fn default_bitrate_kbps(source: Source) -> u32 {
    match source {
        Source::Synth => 80_000,
        Source::Scene | Source::Desktop => 8_000,
    }
}
```

`StreamArgs` 整块替换（`bitrate_kbps` 变 `Option`，加 `detail`）:

```rust
    /// Seconds to stream.
    #[arg(long, default_value_t = 20)]
    pub seconds: u64,
    /// Encode resolution (the capture is scaled onto it).
    #[arg(long, default_value_t = 1920)]
    pub width: u16,
    #[arg(long, default_value_t = 1080)]
    pub height: u16,
    /// Encode bitrate; defaults per source ([`default_bitrate_kbps`]:
    /// 8000, or the M8 middle 80000 for the synthetic source).
    #[arg(long)]
    pub bitrate_kbps: Option<u32>,
    /// What the capture films: the animated scene window, the desktop, or
    /// the synthetic source (the 4K path; no window is filmed).
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Entropy per frame of `--source synth` (ignored by the other
    /// sources): plain is cheap content, rich is the 4K measurement's.
    #[arg(long, value_enum, default_value_t = Detail::Rich)]
    pub detail: Detail,
    /// Report file; defaults to docs/bench/reports/stream-<w>x<h>-<source>.json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}
```

`From<StreamArgs> for StreamOpts` 整块替换:

```rust
impl From<StreamArgs> for StreamOpts {
    fn from(args: StreamArgs) -> Self {
        let width = args.width;
        let height = args.height;
        let source = args.source;
        let detail = args.detail;
        Self {
            seconds: args.seconds,
            width,
            height,
            // Unnamed: the source's default (8000, or M8's middle 80000
            // for the synthetic 4K source).
            bitrate_kbps: args
                .bitrate_kbps
                .unwrap_or_else(|| default_bitrate_kbps(source)),
            source,
            detail,
            out: args.out.unwrap_or_else(|| {
                PathBuf::from(format!(
                    "docs/bench/reports/stream-{width}x{height}-{}.json",
                    source.as_label(),
                ))
            }),
            check: args.check,
            // 命令行恒为假：等安静窗口是正式测量的行为，只有测试会跳过它。
            skip_quiet_window: false,
        }
    }
}
```

`ControlledArgs` 整块替换（`ControllerArgs` 不动；计划 B 的 Task 16 在这个结构体里加过 `click_pad` / `click_rect` / `click_log`——下面的原文取自计划 B 之前的树，这些字段连同它们的文档注释与属性原样保留，只改 `bitrate_kbps` 的类型并加 `detail`）:

```rust
#[derive(Debug, Args)]
pub struct ControlledArgs {
    /// Where the connection ticket is published (written via a .tmp file
    /// first, then renamed into place).
    #[arg(long)]
    pub ticket_file: PathBuf,
    /// Seconds to stream once a controller connected.
    #[arg(long, default_value_t = 20)]
    pub seconds: u64,
    #[arg(long, default_value_t = 1920)]
    pub width: u16,
    #[arg(long, default_value_t = 1080)]
    pub height: u16,
    /// Encode bitrate; defaults per source ([`default_bitrate_kbps`]).
    #[arg(long)]
    pub bitrate_kbps: Option<u32>,
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Entropy per frame of `--source synth` (ignored by the other
    /// sources).
    #[arg(long, value_enum, default_value_t = Detail::Rich)]
    pub detail: Detail,
    /// Hidden: how many sequential controller connections to accept (the
    /// first-frame scenario reuses one process for all its runs).
    #[arg(long, hide = true, default_value_t = 1)]
    pub runs: u32,
}
```

`run_command` 的 `Command::Stream` 分支整块替换（`FirstFrame` 及之后的分支不动；计划 B 的 `Command::Click` 分支无论落在哪一支之后都原样保留，本编辑只替换 `Command::Stream` 这一支）:

```rust
        Command::Stream(args) => {
            let opts = StreamOpts::from(args);
            let report = stream::run_stream(opts.clone())?;
            stream::print_table(&report);
            if opts.check {
                // The synthetic source is gated on the design's 4K exit
                // condition (35 ms median on a synthetic source, section 8
                // step 1) plus its p99/fps initial values - not on the
                // 1080p gate the other sources run against.
                let thresholds = if opts.source == Source::Synth {
                    BenchThresholds::synth_4k()
                } else {
                    BenchThresholds::default()
                };
                match check_stream(&report, &thresholds) {
                    Ok(()) => Ok(0),
                    Err(misses) => {
                        for miss in misses {
                            println!("{miss}");
                        }
                        Ok(1)
                    }
                }
            } else {
                Ok(0)
            }
        }
```

`crates/yq-bench/src/controlled.rs`，五处。导入表两行加一、其后加常量（到 `SceneThread` 类型别名之前）:

```rust
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::media::{controlled_media, controlled_media_synth};
use yq_platform_windows::synth_capture::SynthDetail;

use crate::scene::SceneWindow;
use crate::{ControlledArgs, Source};

/// The synthetic source's cadence: the design's 60 fps baseline (M7).
const SYNTH_FPS: u32 = 60;
```

`run` 里场景线程的 match 整块替换:

```rust
    let stop_scene = Arc::new(AtomicBool::new(false));
    let scene = match args.source {
        Source::Scene => Some(spawn_scene_thread(Arc::clone(&stop_scene))?),
        // `desktop` films the real desktop; `synth` draws its frames on
        // the GPU: neither has a window to keep alive.
        Source::Desktop | Source::Synth => None,
    };
```

`run_rounds` 开头加码率解析（到 `offer` 之前；`offer` 字面量不动）:

```rust
/// 每一轮：发布票据 → 接受连接 → 发送 `--seconds` → 停发并 join。
async fn run_rounds(node: &NodeEndpoint, args: &ControlledArgs) -> Result<(), String> {
    // 码率未显式给出时按源取默认（合成源是 M8 带宽的中点 80000，其余
    // 8000）；父进程通常会显式传。合成源的出帧节奏是设计的 60 帧/秒基线。
    let bitrate_kbps = args
        .bitrate_kbps
        .unwrap_or_else(|| crate::default_bitrate_kbps(args.source));
    let offer = VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: args.width,
            height: args.height,
        },
        codec: Codec::H264,
        width: args.width,
        height: args.height,
    };
```

`run_rounds` 里媒体构建整块替换:

```rust
        // 媒体在等待连接时就开始建（GPU 选择 + 捕获（桌面或合成）+ 编码器
        // MFT，400–800 ms）：与控制器的拨号/握手重叠，连接一被接受就能发帧。
        // 捕获会话与编码器因此在等待期间就存在——DxgiCapture 本就会重建
        // 被桌面收走的会话。任何提前返回（超时/Busy/拒绝/accept 错误）都
        // 中止构建任务，不让它活过这一轮。
        let (width, height, bitrate_kbps) = (args.width, args.height, bitrate_kbps);
        let (source, detail) = (
            args.source,
            match args.detail {
                crate::Detail::Plain => SynthDetail::Plain,
                crate::Detail::Rich => SynthDetail::Rich,
            },
        );
        let media_task = tokio::task::spawn_blocking(move || match source {
            // 合成源：捕获是 GPU 上确定性出帧的 SynthCapture（4K 只能来自
            // 合成源，设计第 8 节），其余仍走桌面捕获。
            Source::Synth => controlled_media_synth(
                Codec::H264,
                width,
                height,
                bitrate_kbps,
                120,
                detail,
                SYNTH_FPS,
            ),
            _ => controlled_media(Codec::H264, width, height, bitrate_kbps, 120, 0, false),
        });
```

`run_rounds` 里发送端的 `SenderConfig` 字面量（计划 A 树的原样，本任务把 `bitrate_kbps: args.bitrate_kbps` 换成上面解析好的局部变量作字段简写；**Task 3、Task 7 之后这个字面量还带 `max_fps: 0`、`adapt: false`、`rebuild_shrinks_frames: true` 三行——它们各自加的，原样保留**）:

```rust
        let mut sender = run_sender(
            Arc::clone(&session),
            media.capture,
            media.encoder,
            SenderConfig {
                codec: Codec::H264,
                bitrate_kbps,
                keyframe_interval: 120,
            },
        )
```

`crates/yq-bench/src/first_frame.rs`，两处（本场景不接合成源，只是字段适配）。导入表 `Detail` 加进 `crate::stream` 的 use:

```rust
use crate::stream::{
    ChildGuard, Detail, Source, WorkDirGuard, child_notes, controlled_command, controller_command,
    create_parent_dirs, ensure_stage_measured, ensure_success, load_note, parse_report_json,
    resolve_bench_exe, stage_p50,
};
```

被控端子进程的参数字面量整块替换（计划 B 之后这个字面量里已有 `click_pad: false`、`click_rect: None`、`click_log: None`——Task 16 为能编译补的，原样保留；这里只把 `bitrate_kbps` 包成 `Some(..)` 并加 `detail`）:

```rust
    let mut children = ChildGuard::default();
    children.spawn(
        controlled_command(
            &bench_exe,
            &ControlledArgs {
                ticket_file: ticket.clone(),
                seconds: FIRST_FRAME_SECONDS,
                width: FIRST_FRAME_WIDTH,
                height: FIRST_FRAME_HEIGHT,
                bitrate_kbps: Some(FIRST_FRAME_BITRATE_KBPS),
                source: Source::Scene,
                detail: Detail::Rich,
                runs: opts.runs,
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", Source::Scene.as_label()),
    )?;
```

`crates/yq-bench/src/report.rs`，三处。`BenchThresholds` 整块替换的范围是它的文档注释到 `Default` 实现结束，`synth_4k()` 是其后新加的（计划 B 的 Task 16 在同一结构体加 `click_p50_ms` 字段，默认 40.0——合并后字段留在结构体里，`Default` 与 `synth_4k()` 两个构造器里各补一行 `click_p50_ms: 40.0,`；计划 B 的 `check_click` 无论落在哪里都原样保留。下面的原文没有画出这个字段）:

```rust
/// Pass/fail thresholds for a measurement run. `Default` carries the
/// values this plan agreed on: 20 ms glass-to-glass median, 58 fps floor,
/// 150 ms first-frame median. [`BenchThresholds::synth_4k`] carries the
/// synthetic 4K source's gate (plan C Task 9).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BenchThresholds {
    pub glass_to_glass_p50_ms: f64,
    /// The glass-to-glass 99th percentile. Above it, frames the receiver's
    /// own 60 ms deadline would have invalidated are being counted as
    /// seen. The default sits well above the 1080p runs' measured p99.
    pub glass_to_glass_p99_ms: f64,
    pub min_fps: f64,
    pub first_frame_p50_ms: f64,
}

impl Default for BenchThresholds {
    fn default() -> Self {
        Self {
            glass_to_glass_p50_ms: 20.0,
            glass_to_glass_p99_ms: 45.0,
            min_fps: 58.0,
            first_frame_p50_ms: 150.0,
        }
    }
}

impl BenchThresholds {
    /// The synthetic 4K source's gate, on the design's numbers: the
    /// 35 ms glass-to-glass median is section 8's step-1 exit condition
    /// ("4K60 画面延迟 ≤ 35ms（合成源）", against the M6 target of
    /// 30 ms); the p99 and fps values are initial values with their
    /// provenance - p99 at 60 ms, the receiver's frame deadline (a frame
    /// not complete within 60 ms of its header is invalidated, so a
    /// glass-to-glass beyond it marks frames the pipeline itself drops;
    /// the design's own latency budget tops out at 45 ms), and 55 fps,
    /// below plan A's measured 60.1-60.2 and phase 0's 4K synth chain at
    /// 59.9 fps, with margin for the ~12 ms 4K encode on this iGPU inside
    /// the 16.7 ms frame budget. Task 13's first measured 4K distribution
    /// tightens these and the results document records them.
    pub fn synth_4k() -> Self {
        Self {
            glass_to_glass_p50_ms: 35.0,
            glass_to_glass_p99_ms: 60.0,
            min_fps: 55.0,
            first_frame_p50_ms: 150.0,
        }
    }
}
```

`check_stream` 里 p50 检查之后、fps 检查之前插入 p99 检查（下块即两个 match 之间的原文，含 p50 match 作定位）:

```rust
    match stage_p50(report, "glass_to_glass_ms") {
        Some(p50) if p50 <= t.glass_to_glass_p50_ms => {}
        Some(p50) => misses.push(format!(
            "glass_to_glass_ms p50 {p50:.1} ms exceeds the {:.1} ms threshold",
            t.glass_to_glass_p50_ms
        )),
        None => misses.push(format!(
            "stage glass_to_glass_ms missing: cannot compare against the {:.1} ms threshold",
            t.glass_to_glass_p50_ms
        )),
    }

    match report
        .stages
        .iter()
        .find(|s| s.name == "glass_to_glass_ms")
        .and_then(|s| s.p99)
    {
        Some(p99) if p99 <= t.glass_to_glass_p99_ms => {}
        Some(p99) => misses.push(format!(
            "glass_to_glass_ms p99 {p99:.1} ms exceeds the {:.1} ms threshold",
            t.glass_to_glass_p99_ms
        )),
        None => misses.push(format!(
            "stage glass_to_glass_ms p99 missing: cannot compare against the {:.1} ms threshold",
            t.glass_to_glass_p99_ms
        )),
    }
```

`check_stream` 的文档注释整块替换（p99 进了被检查的量，注释要跟上）:

```rust
/// Checks a stream report against `t`: the glass-to-glass median must not
/// exceed `glass_to_glass_p50_ms`, the glass-to-glass 99th percentile must
/// not exceed `glass_to_glass_p99_ms`, and the frame rate implied by the
/// `frame_interval_ms` median (1000 / median) must reach `min_fps`.
/// Every missed threshold yields one explanatory line; a missing stage
/// counts as a miss too, and so does a run the report says was measured
/// without the display held on, with nothing pacing the compositor, or
/// without the controller's window cloaked.
```

两处既有测试的编译适配（字段类型变化所致，一行一处）：

`crates/yq-bench/tests/cli.rs` 的 `hidden_child_roles_parse_but_are_not_listed`（`bitrate_kbps` 变 `Option`）:

```rust
    assert_eq!(args.bitrate_kbps, Some(4000));
```

`crates/yq-bench/tests/bench_loopback.rs` 的 `StreamOpts` 字面量（加 `detail` 字段；这条测试本身照旧被忽略、不在车道里跑）:

```rust
        bitrate_kbps: 4000,
        source: yq_bench::Source::Scene,
        detail: yq_bench::Detail::Rich,
        out: dir.path().join("r.json"),
```

计划 B Task 16 的下游编译适配（在"计划 B + Task 3、4、7 之后"的树上实施本任务时）。两个方向都要顾：一是计划 B 留下的字面量要跟上本任务的字段变化——`click.rs` 里 `run_click` 构造的 `ControlledArgs` 字面量补 `bitrate_kbps: Some(8_000)` 与 `detail: Detail::Rich`，`BenchThresholds` 的两个构造器带上 `click_p50_ms: 40.0`（`click.rs` 里对 `BenchThresholds::default()` 是调用、不是字面量，不用改）；二是本任务写成"整块替换"的 `ControlledArgs`、`stream.rs` 与 `first_frame.rs` 里 `_controlled` 的参数字面量和整函数的 `controlled_command`，在计划 B 之后的树上要带上计划 B 加的字段与 `.args` 行（见本任务开头）；本任务新加的测试里的 `Report` 字面量带 `extra: None`（计划 B 加的字段，块里已画出）。实施以编译错误为准，属机械适配；只有 `.args` 行漏了不会报编译错，按开头说的逐行比对。本车道没有计划 B 的树，这些**未验证**。

- [ ] **Step 5: 验证：先静态，再逐条跑 GPU 测试**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo check -p yq-platform-windows -p yq-bench --all-targets -j 6`
Expected: 通过。`tests/encode.rs` 等既有测试一字不改（合成源不碰它们）；`bench_loopback.rs`、`tests/cli.rs` 的两处编译适配落在各自块里。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo clippy -p yq-platform-windows -p yq-bench --all-targets -j 6 -- -D warnings`
Expected: 零警告（本车道实测：第一轮 clippy 报了三处 `chunks_exact_to_as_chunks`，图案函数按建议改 `as_chunks_mut::<4>` 后干净——计划里的代码已是干净的形态）。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo fmt --all --check`
Expected: 干净。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6`
Expected: 全过（不带 `--ignored`：平台 crate 的集成测试除 `tests/gpu.rs` 里一条只做编译期断言的 `win_texture_is_send_and_sync` 之外全被忽略，那一条不开窗、不用显卡）。含 `synth_capture` 模块的六条单元测试——`the_moving_block_stays_inside_and_moves`、`noise_blocks_match_the_task4_pattern_and_scale_with_height`、`noise_block_origins_stay_inside`、`noise_seeds_are_deterministic_and_vary`、`the_cadence_wait_meets_its_due_time_or_reports_the_timeout`、`detail_variants_are_plain_and_rich`。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-bench -j 6`
Expected: 全过。四条新 CLI 测试（synth 默认 80000、scene 默认不变、`default_bitrate_kbps` 按源、标签与 `_controlled --detail` 解析）、一条新门槛测试（`the_synth_4k_gate_uses_the_designs_numbers`：门槛数字钉住、p50 违例、p99 违例单独触发）全过；既有测试不受影响——`tests/cli.rs` 里含 `stream_defaults_match_the_plan` 在内的五条（场景与桌面的默认逐字节不变）、lib 的单元测试、`tests/report.rs` 原有的七条。

GPU 测试（本机 Intel Arc 130T；**只跑 `--test synth_capture`，绝不跑 `yq-bench` 本体**）。release（计时带生效；`--nocapture` 打印，车道连续三次运行的实测，数字照录）:

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --release --test synth_capture -j 6 -- --ignored --nocapture`
Expected: 两项全过。三次运行的打印（第一次）:

```
warm-up: 24 frames in 742.50ms
synth 3840x2160@60 rich: 120 frames in 1.99s = 60.3 fps, 82.3 Mbit/s; generate µs/frame p50 158 max 355; encode ms/frame p50 12.92 p99 14.39; keyframes 1
synth 3840x2160@60 plain: warm-up 766.51ms; 120 frames in 2.00s = 60.0 fps; keyframes 1
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.15s
```

（第二、三次：rich 60.0 fps、81.9 Mbit/s、generate p50 165/180 µs、encode p50 12.95 ms p99 13.72 ms；plain 60.5/60.0 fps。rich 的实测码率 81.9–82.3 Mbit/s 落在 M8 的 50–150 Mbps 带里。）

量测发现，原样记录：（一）MFT 在 4K 的启动有一笔 ~300 ms 级的固定成本——本任务初版测试不带预热段，60 帧与 120 帧两段的实测都恰好多出 ~290 ms（rich 52.3 fps、plain 46.4 fps；encode p99 38.34 ms 全来自头几帧），是启动成本不是逐帧成本；预热 24 帧排除后，两种内容都稳在 60.0–60.5 fps。测试与正式测量一样跳过预热。（二）同一次失败运行里测试自己还带着一个错——断言带数的是帧数而不是帧率（114..=126，应为 57..=63；120 帧恒在带内，等于没断），随预热一并改正，改正后才真正约束帧率。（三）生成一帧的最大值三次运行分别是 355 / 1135 / 302 µs：第二次有一个 1.1 ms 的尖峰，p50 不受影响，断言看整段帧率，不为单帧尖峰失败。（四）4K H.264 rich 每帧编码 p50 12.92–12.95 ms、p99 13.7–14.4 ms：在 16.7 ms 的帧预算内、60 fps 站得住，但高于设计 7.5 给 4K60 的分环预算（转换 1–3 ms + 编码 3–8 ms = 4–11 ms）——这台 Arc 130T 的 4K H.264 编码环比设计的预算档慢 ~2 ms p50；出口条件（g2g ≤ 35 ms）与 60 fps 帧率不受影响，全链的 g2g 分布由 Task 13 量出并写进结果文档。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows --test synth_capture -j 6 -- --ignored --nocapture`
Expected: 两项全过（debug 构建只断言计数与尺寸，打印照常；两次实测 generate p50 241–882 µs、encode p50 13.6–15.1 ms——MFT 是硬件，debug 下节奏带其实也能站住，但断言仍按 R47 只在 release 生效）。

`stream --source synth` 本体**未验证**（会开窗口：主控端子进程真解码、真上屏；本车道不跑）。实施者的验证 = Step 2 的编译红 + 本步的全部单测与 GPU 测试；全链的正式数字由 Task 13 在用户离开时采（安静窗口、release、显示器点亮），命令（在仓库树、计划 B 与 Task 3、4 之后）:

```
cargo build --release -p yq-bench -j 6
./target/release/yq-bench.exe stream --source synth --width 3840 --height 2160 --seconds 30 --check
```

报告落在默认路径 `docs/bench/reports/stream-3840x2160-synth.json`，`--check` 用 `BenchThresholds::synth_4k()`（p50 ≤ 35 ms 是设计的出口条件；p99 ≤ 60 ms、fps ≥ 55 是初值，Task 13 第一次量出分布后收紧并把出处写进结果文档）。Task 13 的提醒：结果文档里 4K 的数字要标"合成源"（抓屏未验证）；玻璃到玻璃的 p50/p99 分布、rich 的实测码率（对 M8）、`--detail plain` 的对照（CBR 填充到 80 Mbps 预算的便宜内容）、以及主控端 4K 解码+上屏的分环数字，都值得各留一行。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-platform-windows/src/synth_capture.rs crates/yq-platform-windows/src/lib.rs crates/yq-platform-windows/src/media.rs crates/yq-platform-windows/tests/synth_capture.rs crates/yq-bench/src/lib.rs crates/yq-bench/src/stream.rs crates/yq-bench/src/controlled.rs crates/yq-bench/src/first_frame.rs crates/yq-bench/src/report.rs crates/yq-bench/tests/cli.rs crates/yq-bench/tests/report.rs crates/yq-bench/tests/bench_loopback.rs
git commit -m "feat(bench): a synthetic 4K capture source end to end"
```

---

### Task 8: 损伤链路进基准：进程内弱网场景与门槛

Task 13 要量的 C-1（2% 丢包下不出现跨帧阻塞）、C-2（自适应开关的对照）、C-4（CUBIC 与 BBR3 的对比）都需要基准能在损伤链路上量东西。二进程的 `stream` 场景要拍场景窗，只能在用户离开时跑；损伤场景量的是**管线**在丢包、时延、限速下的行为，窗口与合成器根本不参与——所以它改为**进程内**跑：一个进程，`yq_core::testutil` 的损伤链路（Task 1）建一对会话，发送管线与接收管线同进程（照 `crates/yq-core/tests/adaptation.rs` 的写法），接收端上屏进 `FakePresenter`（render_delay 为零）。报告以 `presented_by: "fake-presenter"` 标明：这里的"玻璃到玻璃"止于"解码完成、交给上屏器"，没有窗口也没有垂直同步，干净的二进程数字仍是延迟的参照。两端共用一个单调时钟，不做时钟同步。采集源推荐 `--source synth`（Task 9 的合成源，全程在显卡侧，不开窗）；`--source scene` 在损伤模式下允许但会开窗，其运行留给用户离开时（本车道只保证编过，标"未验证"）；`--source desktop` 不开窗，车道未跑，同标"未验证"。

`--impaired none`（默认）走今天的二进程路径，行为逐字节不变；非 none 时 `run_command` 在 `run_stream` 之前分流到新模块 `weaknet`——两个隐藏子角色（`_controlled`/`_controller`）的参数与命令行**一个字都不动**（与计划 B 的 Task 16 在这些符号上的编辑互不相交）。需要 yq-core 的唯一一处编辑：testutil 的 `endpoint_on` 写死了 CUBIC，损伤链路上今天没有办法选 BBR3——`endpoint_on_with(network, key, accept, cc)` 与 `connected_pair_on_with(profile, cc)`，旧函数用 `CongestionControl::default()` 委托，签名都不变（Task 1/2 的正文引用它们）。两条跨参数的规则由 `validate_stream` 在解析之后检查、带原因拒绝：`--cc` 配 `--impaired none`（干净回环上拥塞控制没有可测的影响——探针：干净回环大批量回传 CUBIC 0.51 秒、BBR3 0.60 秒，任何延迟阶段都不动；起作用的地方是进程内的损伤路径，不经过子进程，不为此给两个隐藏角色加旗标、把改动铺进计划 B 正在编辑的 `controlled_command`/`controller_command`）；`--impaired cap4 --adapt --check` 而 `--seconds < 20`（这条门槛判的是 10 秒稳定窗口之后的稳态，再短就没有东西可判）。

码控模式经平台 crate 的两个新入口进来：`controlled_media_with_rate_control` 与 `controlled_media_synth_with_rate_control`，各比既有入口多一个 `RateControl` 参数；既有的 `controlled_media`、`controlled_media_synth` **签名一个字不动**，改成用 `RateControl::default()` 调新入口的一行委托。于是应用的 `controlled.rs`、平台 crate 的 `tests/in_process_loop.rs`、基准里 Task 9 写的媒体构建都不用动——计划 B 的 Task 14 正在改应用的那个文件，不为一个基准要用的旋钮去碰它。只有 `weaknet` 调新入口。

车道的硬件运行（release，进程内，不开窗；1080p 合成源 rich，种子 7）量出了四件事，数字都在 Step 6，结论也写进了门槛的文档注释：

- **（一）不带自适应，链路只有流的一半带宽时画面是死的。** 8000 kbps 构造的流过 cap4（4 Mbit/s），30 秒写了 1764 帧、收到 816 帧、解码上屏 **0 帧**，按需关键帧请求 319 次、发出关键帧 327 个：每个迟到帧触发一次请求，发送端立刻回一个关键帧（计划 A 的规则），关键帧在这条链路上自己就到不齐——过载之下这条规则是放大器，流一旦失步就再也回不来（头部约束的实测复现）。不垫的码控模式（`--rc uvbr`）下一样（751 收到、0 上屏、298 次请求）。
- **（二）自适应把它救回来。** 同样的链路开着 `--adapt`，30 秒写 885–1227 帧、解码上屏 794–1141 帧；第一次砍落在 0.5 秒内；稳定窗口（前 10 秒）之后呈现率 93–100%，积压最多 0.7–15 帧。
- **（三）救回来之后还有两种抖动。** 启动后头三秒是关键帧重同步暂态（作废 11–55 帧，首帧 0.7–1.6 秒才上屏）；之后控制器每隔约十秒探测一次，冲到链路装不下的帧率（43–55 帧/秒）再被砍回来，每次付出 7–14 帧作废和一次冻结（最长间隔 0.57–0.87 秒；`receiver.steady_after_ms` 因此落在 10–22.5 秒）。三次 30 秒运行里 `--check` 过两次、不过一次（积压 15 帧超过 12 帧）——这是量到的结果；Task 13 用三次正式运行量分布，不调门槛。
- **（四）2% 丢包下 CUBIC 与 BBR3 是两个世界。** CUBIC（今天的默认）对真实 1080p 帧 10 秒解码数为零（93 次关键帧请求）；BBR3 上屏 312 帧、最长间隔 533 ms、首帧 152 ms，呈现率 55%——跨帧阻塞的上界守住了。默认值换不换由用户定，结果文档把它列成待决。

还有一条不在四件事里、却改写了头部一条论断的量测（第 5 次探针，Step 6 的表末）：**同一个合成源、同一条链路、不带自适应，编码器按 2000 kbps 构造时输出 2.2 Mbit/s、60 帧/秒全程流畅、0 帧作废、首帧 66 ms**——CBR 与不垫的 UVBR 一样；按 4000 kbps（正好等于链路）构造时 10 秒只上屏 13 帧（129 次关键帧请求）。也就是说这台编码器的构造码率**不只是填充预算**：预算以下的内容被垫上去，预算以上的被压下来（头部的"只管填充"来自探针里一种压到量化上限也压不下去的内容，被过度推广了）。它的含义写在头部"本机编码器的码率"一条和 Task 13 的待决清单里；本计划的控制器 v1 不为此改。

**Files:**
- Modify: `crates/yq-core/src/testutil.rs`（本任务唯一的 yq-core 编辑）
- Modify: `crates/yq-platform-windows/src/media.rs`（两个 `_with_rate_control` 入口；既有入口改成委托）
- Modify: `crates/yq-bench/Cargo.toml`、`src/lib.rs`、`src/stream.rs`、`src/controlled.rs`（两处 `pub(crate)`）、`src/first_frame.rs`、`src/controller.rs`、`src/report.rs`、`tests/cli.rs`、`tests/report.rs`、`tests/bench_loopback.rs`
- Create: `crates/yq-bench/src/weaknet.rs`

不动的：`yq-app-desktop` 的任何文件、`crates/yq-platform-windows/tests/in_process_loop.rs`、基准 `src/controlled.rs` 里 Task 9 写的媒体构建——既有入口的签名没变。（`crates/yq-bench/tests/report.rs` Task 9 也改过：本任务是给两处 `Report` 字面量补 `extra: None`。）

**Interfaces:**
- Consumes: `yq_core::testutil` 的 `connected_pair_on`（本任务加 `_with` 变体）、`FakeDecoder`/`FakePresenter`；`yq_core::transport::impair` 的 `Profile::{CLEAN, m4, capped}` 与 `ImpairNetwork::stats() -> LinkStats`；`SenderConfig { max_fps, adapt, rebuild_shrinks_frames }`（Task 3/7）、`SenderSnapshot { stats, last_seq_sent, keyframes, keyframe_requests, control, source_fps, running }`、`ControlView`、`ReceiverSnapshot { report, freeze, longest_gap_ns, presented, keyframe_requests, awaiting_keyframe, first_frame }`、`FrameTrace`（trace 环容量 4096）；`ReceiverHandle::{drain_traces, stop, join, running, first_frame, snapshot}`；`EndpointConfig.cc` 与 `CongestionControl`（已在 yq-core）；`yq_core::stats::{Samples, StageStat}`；Task 4 的 `MfEncoder::with_rate_control` 与 `RateControl`；Task 9 的 `controlled_media_synth` 与 `SynthCapture`；`crate::controlled::spawn_scene_thread`（改 `pub(crate)`，`--source scene` 复用）。
- Produces（`yq_bench::weaknet`）:
  - `pub enum ImpairedProfile { None, Loss2, M4, Cap4 }`（`clap::ValueEnum`；`as_label()`；`profile(seed) -> Profile`：loss2 = `Profile { jitter: ZERO, ..Profile::m4(seed) }`，m4 = `Profile::m4(seed)`，cap4 = `Profile::capped(4, seed)`）；`pub enum Cc { Cubic, Bbr3 }`（`as_label()`、`From<Cc> for CongestionControl`）；`pub enum RateMode { Cbr, Uvbr }`（`as_label()`、`From<RateMode> for RateControl`）
  - `pub struct WeakNetOpts`（`From<&StreamOpts>`）、`pub fn run_weaknet(&WeakNetOpts) -> Result<Report, String>`、`pub fn check_weaknet(&Report, ImpairedProfile, adapt: bool) -> Result<(), Vec<String>>`
  - 门槛常量（都带文档注释，出处与"初值，Task 13 收紧"写在注释里）：`SETTLE_MS: u64 = 10_000`（车道实测真实 1080p 帧在 cap4 上有约 6 秒的启动暂态，8 KiB 假帧没有；门槛判稳态，暂态本身的时长由 `receiver.steady_after_ms` 报告）、`STEADY_WINDOW_MS: u64 = 2_000`、`SETTLED_PRESENTED_MIN: f64 = 0.9`、`SETTLED_BACKLOG_MAX: f32 = 12.0`（cap4+adapt，稳定窗口之后）、`LOSS2_MAX_GAP_MS: f64 = 1000.0`（loss2 不带 adapt）、`FREEZE_GAP_MS: f64 = 50.0`（卡顿口径，头部的 M4 定义在 60 fps 基线）。一条通用规则不在常量里：`presented == 0` 在任何 profile 上都判负——否则 loss2+CUBIC 这种解码为零的运行会在 `longest_gap_ms == 0` 上空过。
  - 报告的弱网一节（`Report.extra`，字段名定案）：`kind: "weaknet"`、`presented_by: "fake-presenter"`、`impaired`、`cc`、`seed`、`profile { loss_percent, one_way_delay_ms, jitter_ms, rate_mbps, buffer_bytes, correlated_jitter }`、`sender { written_frames, keyframes, keyframe_requests, final_sent_fps, final_target_kbps, final_fps_cap, final_capacity_fps, final_queue_frames, dropped_unsent, uni_open_waits, cuts, probes, rebuilds, source_fps }`、`receiver { received, decoded, dropped_stale, late, presented, keyframe_requests, awaiting_keyframe, max_backlog_frames, settled_max_backlog_frames, settled_received, settled_presented, steady_after_ms, gap_p50_ms, gap_p99_ms, gap_max_ms, freezes, longest_freeze_ms, longest_gap_ms, capture_to_present_p50_ms, capture_to_present_p99_ms, first_present_ms, freeze_meter_count, freeze_meter_frozen_ms, freeze_meter_longest_ms }`、`link { sent_packets, sent_bytes, delivered_packets, delivered_bytes, dropped_loss, dropped_buffer, dropped_blackout, dropped_inbox, longest_cap_wait_ms, peak_buffer_bytes }`、`timeline[]`（每 500 ms：at_ms, sent_fps, written_frames, queue_frames, fps_cap, target_kbps, capacity_fps, cuts, probes, rebuilds, received, decoded, late, dropped_stale, presented, freezes）。`receiver.steady_after_ms`（可空）是启动暂态时长的机器可读形式：timeline 里从哪一个采样点起，之后每一段 2 秒窗口内 presented/received 都 ≥ 0.9（没收到帧的窗口算满足），到运行结束都没出现就为空。表的 stage 行：`present_gap_ms`、`capture_to_present_ms`、`first_present_ms`；`network_label` = `in-process-<profile>`。偏差一处：发送端快照不含写出字节，`link.sent_bytes`（交给传输层的全部字节，含协议开销）代为记录。
- Produces（`yq_bench`）: `StreamArgs`/`StreamOpts` 加 `impaired`（默认 none）、`cc`（默认 cubic）、`fps_cap`（默认 0，不限）、`adapt`（默认关）、`rc`（默认 cbr；uvbr 时 `rebuild_shrinks_frames = false`——不垫的编码器重建后普通帧不缩小，控制器不去请求重建）、`seed`（默认 7）；`--impaired` 非 none 时 `--bitrate-kbps` 默认 8000 不看采集源（4 Mbit/s 链路上合成源的 80000 是 20 倍过载；实际值记进备注）；默认输出名 `stream-<w>x<h>-<source>-<impaired>[-adapt][-<cc>].json`（文件名里没有 `rc`，换码控模式的运行用 `--out` 自己命名）；`pub fn validate_stream(&StreamOpts) -> Result<(), String>`（上面两条规则）
- Produces（`yq_platform_windows::media`）: `pub fn controlled_media_with_rate_control(codec, width, height, bitrate_kbps, gop, display_id, wgc, rate_control: RateControl)` 与 `pub fn controlled_media_synth_with_rate_control(…, fps, rate_control: RateControl)`，内部走 `MfEncoder::with_rate_control`；既有的两个入口签名不变、委托给它们。`Report` 加 `#[serde(skip_serializing_if = "Option::is_none")] pub extra: Option<serde_json::Value>`（与计划 B Task 16 的同名字段同形）。

**与计划 B 的重叠（实施时必读）**：计划 C 在计划 B 并入 `main` 之后的树上实施。计划 B 的 Task 16 在基准 crate 里加 `click` / `click_pad` 模块、`Command::Click` 分支，并且**已经给 `Report` 加了同形的 `extra` 字段、给每个 `Report` 字面量补上了它**（它自己的 `click.rs` 里 `build_report` 写的是 `clicks_to_json`，不是 `None`）。所以：`lib.rs` 模块表里它的两行原样保留；`run_command` 里它的 `Command::Click` 分支无论落在哪一支之后都原样保留，本任务只替换 `Command::Stream` 一支；`report.rs` 的 `Report` 结构体那一处编辑**跳过**（字段已在）；下面标着"（`extra` 补丁）"的每一处字面量补丁**整组跳过**——锚文本在计划 B 之后的树上不存在，尤其不得用 `None` 覆盖 `build_report` 里计划 B 写的值。`StreamArgs`、`ControlledArgs`、`ControllerArgs`、`controlled_command`、`controller_command` 本任务零接触。

**车道注意（本草稿工程独有，真实树不需要）**：草稿根 `Cargo.toml` 补工作区依赖五项（`iroh-base = "1.7"`、`noq-udp = "1.7"`、`noq-proto = "1.7"`、`n0-watcher = "1"`、`bytes = "1"`；真实树 Task 1 已带）；草稿的 bench/app 子进程代码还是计划 A 的字面量，对着集成副本的 yq-core 要补既有对齐：`EndpointConfig` 字面量补 `cc: CongestionControl::Cubic`（bench controlled/controller、app controlled/controller 共四处）、`SenderConfig` 字面量补 `max_fps: 0, adapt: false, rebuild_shrinks_frames: true`（bench/app controlled 共两处）——真实树上这些是 Task 3/7 已并的代码，**不需要编辑**。

- [ ] **Step 1: 写失败的测试**

`crates/yq-bench/tests/cli.rs` 末尾追加（解析、默认值、两条拒绝规则、文件名；`weaknet.rs` 里的五条纯函数单测随本体在 Step 5 落地，它们的红与这里的同源——模块还不存在）:

```rust
/// The weak-net flags parse with their documented defaults (plan C Task 8):
/// the clean two-process path is untouched by default.
#[test]
fn weaknet_flags_parse_with_their_defaults() {
    let cli = Cli::parse_from(["yq-bench", "stream"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.impaired, yq_bench::ImpairedProfile::None);
    assert_eq!(opts.cc, yq_bench::Cc::Cubic);
    assert_eq!(opts.fps_cap, 0, "no fps cap by default");
    assert!(!opts.adapt, "the controller is off by default");
    assert_eq!(opts.rc, yq_bench::RateMode::Cbr);
    assert_eq!(opts.seed, 7, "the link's default seed");
    assert_eq!(opts.bitrate_kbps, 8000, "the clean default is unchanged");
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene.json"),
        "the clean default keeps its path"
    );
}

/// The impaired flags carry onto the opts, the bitrate default collapses to
/// the link's 8000, and the report file name gains the link label.
#[test]
fn the_impaired_flags_carry_onto_the_opts_and_the_file_name() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--impaired",
        "loss2",
        "--cc",
        "bbr3",
        "--fps-cap",
        "30",
        "--adapt",
        "--rc",
        "uvbr",
        "--seed",
        "9",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.impaired, yq_bench::ImpairedProfile::Loss2);
    assert_eq!(opts.cc, yq_bench::Cc::Bbr3);
    assert_eq!(opts.fps_cap, 30);
    assert!(opts.adapt);
    assert_eq!(opts.rc, yq_bench::RateMode::Uvbr);
    assert_eq!(opts.seed, 9);
    assert_eq!(
        opts.bitrate_kbps, 8000,
        "the impaired default is 8000 whatever the source"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene-loss2-adapt-bbr3.json"),
        "the file name carries the link, the adapt switch and the controller"
    );
}

/// The synthetic source's 80000 default stands only on the clean path: on
/// an impaired link it would be 20x the 4 Mbit/s cap.
#[test]
fn the_impaired_bitrate_default_ignores_the_source() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert_eq!(StreamOpts::from(args).bitrate_kbps, 8000);

    let cli = Cli::parse_from(["yq-bench", "stream", "--source", "synth"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert_eq!(StreamOpts::from(args).bitrate_kbps, 80_000);
}

/// `--cc` without `--impaired` is rejected with the reason; the impaired
/// combinations and the clean default are accepted.
#[test]
fn cc_without_impaired_is_rejected() {
    let cli = Cli::parse_from(["yq-bench", "stream", "--cc", "bbr3"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    let err = yq_bench::validate_stream(&opts).unwrap_err();
    assert!(
        err.contains("--cc bbr3 needs --impaired"),
        "the rejection names the flag and the reason: {err}"
    );

    let cli = Cli::parse_from(["yq-bench", "stream", "--impaired", "m4", "--cc", "bbr3"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());

    let cli = Cli::parse_from(["yq-bench", "stream"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());
}

/// The cap4 gate needs a run long enough to hold a steady window after its
/// settle window: a 10-second `--check` run is rejected with the reason,
/// a 20-second one is accepted.
#[test]
fn the_cap4_gate_needs_at_least_twenty_seconds() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
        "--adapt",
        "--seconds",
        "10",
        "--check",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let err = yq_bench::validate_stream(&StreamOpts::from(args)).unwrap_err();
    assert!(
        err.contains("needs --seconds >= 20"),
        "the rejection says why: {err}"
    );

    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
        "--adapt",
        "--seconds",
        "30",
        "--check",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-bench --test cli -j 6`
Expected: 编译失败（车道实测 21 个错误，退出码 101）：

```
      3 error[E0425]: cannot find function `validate_stream` in crate `yq_bench`
      2 error[E0609]: no field `seed` on type `StreamOpts`
      2 error[E0609]: no field `rc` on type `StreamOpts`
      2 error[E0609]: no field `impaired` on type `StreamOpts`
      2 error[E0609]: no field `fps_cap` on type `StreamOpts`
      2 error[E0609]: no field `cc` on type `StreamOpts`
      2 error[E0609]: no field `adapt` on type `StreamOpts`
      2 error[E0433]: cannot find `RateMode` in `yq_bench`
      2 error[E0433]: cannot find `ImpairedProfile` in `yq_bench`
      2 error[E0433]: cannot find `Cc` in `yq_bench`
error: could not compile `yq-bench` (test "cli") due to 21 previous errors
```

定稿时补的第五条（`the_cap4_gate_needs_at_least_twenty_seconds`）没有单独跑红：它读的 `validate_stream` 在同一棵树上同样不存在，报的是上面 21 个错误里的第一条。

- [ ] **Step 3: yq-core 的一处编辑：拥塞控制的选择**

`crates/yq-core/src/testutil.rs`，四处。导入行换成下面这一行（`CongestionControl` 进来）；`endpoint_on` 整函数替换、其后加 `endpoint_on_with`；`connected_pair_on` 整函数替换、其后加 `connected_pair_on_with`。两个旧函数的签名不变，Task 1/2 的调用点不受影响。写成两个函数**各自**的替换：计划 B 的 Task 3、5 也在这个文件里加东西（`FakeInjector`、`connected_pair_with_permission`、`FakeClipboard`），落在哪儿都不相干。旧文（两个函数，Task 1 写下的，逐字）:

```rust
/// 一个只挂在损伤链路上的端点：不绑地址、不走中继、不查地址，包不进
/// socket。`NodeEndpoint.addr` 是拼出来的"端点 id + 链路地址"，票据靠它——
/// 只挂自定义传输的端点自己不报地址。
#[cfg(feature = "testutil")]
pub async fn endpoint_on(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
) -> NodeEndpoint {
    let transport = network
        .create_transport(key.public())
        .expect("testutil: the endpoint id is already on the link");
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(key)
        .transport_config(
            transport_config(&EndpointConfig::default())
                .expect("testutil: 30 s is a valid idle timeout"),
        )
        .preset(ImpairPreset(transport))
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup();
    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .expect("testutil: binding an endpoint on the link");
    let addr = link_address(&endpoint);
    NodeEndpoint { endpoint, addr }
}

/// 一条跑在进程内损伤链路上的完整会话，规则见
/// `transport::impair::Profile`。返回（被控端, 主控端, 链路）；链路留着是为了
/// 读它的统计、让它断流。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on(
    profile: Profile,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let controlled = endpoint_on(&network, SecretKey::from([1u8; 32]), true).await;
    let controller = endpoint_on(&network, SecretKey::from([2u8; 32]), false).await;
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller(&controlled, PAIR_TOKEN, pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the controller on the link was refused"),
            Err(err) => panic!("testutil: the accept on the link failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller(&controller, &ticket, pair_caps(), permission::VIEW, None)
        .await
        .expect("testutil: the connect on the link failed");
    let remote = accept
        .await
        .expect("testutil: the accept task on the link panicked");
    (remote, Arc::new(session), network)
}
```

`endpoint_on` 换成、其后加:

```rust
/// 一个只挂在损伤链路上的端点：不绑地址、不走中继、不查地址，包不进
/// socket。`NodeEndpoint.addr` 是拼出来的"端点 id + 链路地址"，票据靠它——
/// 只挂自定义传输的端点自己不报地址。拥塞控制用默认（CUBIC）。
#[cfg(feature = "testutil")]
pub async fn endpoint_on(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
) -> NodeEndpoint {
    endpoint_on_with(network, key, accept, CongestionControl::default()).await
}

/// [`endpoint_on`] 带拥塞控制的选择：损伤场景要在同一条链路上对比 CUBIC
/// 与 BBR3（探针的对比表），其余配置逐字节相同。
#[cfg(feature = "testutil")]
pub async fn endpoint_on_with(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
    cc: CongestionControl,
) -> NodeEndpoint {
    let transport = network
        .create_transport(key.public())
        .expect("testutil: the endpoint id is already on the link");
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(key)
        .transport_config(
            transport_config(&EndpointConfig {
                cc,
                ..EndpointConfig::default()
            })
            .expect("testutil: 30 s is a valid idle timeout"),
        )
        .preset(ImpairPreset(transport))
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup();
    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .expect("testutil: binding an endpoint on the link");
    let addr = link_address(&endpoint);
    NodeEndpoint { endpoint, addr }
}
```

`connected_pair_on` 换成、其后加:

```rust
/// 一条跑在进程内损伤链路上的完整会话，规则见
/// `transport::impair::Profile`。拥塞控制用默认（CUBIC）。返回（被控端,
/// 主控端, 链路）；链路留着是为了读它的统计、让它断流。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on(
    profile: Profile,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    connected_pair_on_with(profile, CongestionControl::default()).await
}

/// [`connected_pair_on`] 带拥塞控制的选择：两端用同一个控制器，其余与
/// [`connected_pair_on`] 逐字节相同。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on_with(
    profile: Profile,
    cc: CongestionControl,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let controlled = endpoint_on_with(&network, SecretKey::from([1u8; 32]), true, cc).await;
    let controller = endpoint_on_with(&network, SecretKey::from([2u8; 32]), false, cc).await;
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller(&controlled, PAIR_TOKEN, pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the controller on the link was refused"),
            Err(err) => panic!("testutil: the accept on the link failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller(&controller, &ticket, pair_caps(), permission::VIEW, None)
        .await
        .expect("testutil: the connect on the link failed");
    let remote = accept
        .await
        .expect("testutil: the accept task on the link panicked");
    (remote, Arc::new(session), network)
}
```

导入行:

```rust
use crate::transport::{CongestionControl, EndpointConfig, NodeEndpoint, build_endpoint};
```

- [ ] **Step 4: 平台 crate 的码控入口**

`crates/yq-platform-windows/src/media.rs`，三处。导入行（`Capture`、`PlatformError` 之后加 `RateControl`）:

```rust
use yq_core::platform::{Capture, PlatformError, RateControl};
```

`controlled_media` 整函数换成一行委托，其后加 `controlled_media_with_rate_control`（文档注释到函数结束，以 Task 9 之后的文本为准；`controlled_media` 的签名不变，所以每个既有调用点原样）:

```rust
/// Builds the controlled side's capture and encoder on one adapter: picks
/// the render GPU once, creates a [`WgcCapture`] when `wgc` is true and a
/// [`DxgiCapture`] otherwise, and configures a hardware [`MfEncoder`] of
/// `codec` at `width` x `height`, `bitrate_kbps` CBR and `gop` GOP on that
/// same GPU. Sharing one `Gpu` is what keeps capture, conversion and
/// encoding on one graphics card (the zero-copy premise).
pub fn controlled_media(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        display_id,
        wgc,
        RateControl::default(),
    )
}

/// [`controlled_media`] with the rate-control mode made explicit (Task 4:
/// CBR pads cheap frames up to the constructed budget, UnconstrainedVBR
/// does not; neither holds rich content to the bitrate). The bench's
/// weak-net scenario is the caller (`--rc`); every other call site keeps
/// [`controlled_media`]'s CBR default.
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = if wgc {
        Box::new(WgcCapture::new(&gpu, display_id)?)
    } else {
        Box::new(DxgiCapture::new(&gpu, display_id)?)
    };
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}
```

`controlled_media_synth` 同样（Task 9 写下的 7 参签名不变，换成一行委托）:

```rust
/// Builds the controlled side's media for a synthetic source (plan C
/// Task 9): the encoder is exactly [`controlled_media`]'s; the "capture"
/// is a [`SynthCapture`] drawing deterministic `width x height` BGRA
/// frames at `fps` with `detail`'s entropy, on the same GPU as the
/// encoder. No desktop session and no window are involved: this is the
/// 4K path a machine without a 4K panel can still measure end to end
/// (design section 8, 验证硬件的限制). The reported display id is 0,
/// matching [`controlled_media`]'s DXGI default.
pub fn controlled_media_synth(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_synth_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        detail,
        fps,
        RateControl::default(),
    )
}

/// [`controlled_media_synth`] with the rate-control mode made explicit —
/// the same knob as [`controlled_media_with_rate_control`], for the same
/// caller (`--rc`).
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_synth_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = Box::new(SynthCapture::new(
        &gpu,
        u32::from(width),
        u32::from(height),
        fps,
        detail,
    )?);
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}
```

- [ ] **Step 5: weaknet 模块与基准接线**

`crates/yq-bench/src/weaknet.rs`（新文件，完整；五条纯函数单测在文件尾的 `mod tests`，全部用合成时间戳，不碰显卡）:

```rust
//! The impaired-link scenario, in one process (plan C Task 8): the sender
//! and receiver pipelines both run here, connected through
//! `yq_core::testutil`'s in-process impaired link — no second process, no
//! window, no desktop session. The two-process `stream` scenario films a
//! scene window and needs the user away; the impaired scenarios measure how
//! the *pipelines* behave under loss, delay and a rate cap, and neither a
//! window nor the compositor takes part in that, so the receiver presents
//! into `testutil`'s [`FakePresenter`] (render delay zero). The report says
//! so — `presented_by: "fake-presenter"` — and glass-to-glass here ends at
//! "decoded and handed to the presenter": no window, no vsync. The clean
//! two-process numbers stay the reference for end-to-end latency.
//!
//! Both ends share the process's one monotonic clock; there is no clock
//! sync. The capture sources are the same the two-process scenario has:
//! `--source synth` (the GPU-side `SynthCapture`; the recommended one — it
//! opens no window at all), `--source desktop` (the real desktop) and
//! `--source scene` (the animated scene window — that combination opens a
//! window, so its runs are user-away runs).
//!
//! The stop order is the reference adaptation test's: sender first, then
//! receiver, both joins bounded — a sender whose writer is parked on flow
//! control (a run that overloaded its link) is released only by the
//! connection closing. A bounded stop that still does not finish is an
//! error: the scenario records and exits non-zero, never hangs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{FrameTrace, ReceiverConfig, ReceiverSnapshot, run_receiver};
use yq_core::media::send::{SenderConfig, SenderSnapshot, run_sender};
use yq_core::platform::RateControl;
use yq_core::protocol::Codec;
use yq_core::stats::{Samples, StageStat};
use yq_core::testutil::{FakeDecoder, FakePresenter, connected_pair_on_with};
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::{LinkStats, Profile};
use yq_platform_windows::media::{
    ControlledMedia, controlled_media_synth_with_rate_control, controlled_media_with_rate_control,
};
use yq_platform_windows::synth_capture::SynthDetail;

use crate::report::{Report, write_json};
use crate::stream::{Detail, Source, StreamOpts, create_parent_dirs, load_note};

/// How often both ends are sampled into the report's timeline.
const SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// The settle window of the cap4 gate: the first seconds of a capped run
/// are the controller learning the link (the reference test's first cut
/// lands inside 2 s) *and* the keyframe-request storm's resync transient.
/// Lane measurement with real 1080p frames at a 8000 kbps construction on
/// cap4: about 6 s of transient - late climbing to 76, 61 on-demand
/// requests, 58 keyframes - before late freezes and every window decodes;
/// 8 KiB fake frames have no such transient (their 94-97% settled numbers
/// come from a run without it). The gate judges the steady state after
/// this window, so 10 s leaves margin for it. Initial value - Task 13
/// tightens. How LONG the transient itself lasts is not this gate's
/// business: Task 13 reads `receiver.steady_after_ms` and writes it into
/// the results document.
pub(crate) const SETTLE_MS: u64 = 10_000;

/// The length of the sliding window `receiver.steady_after_ms` judges: two
/// seconds, one GOP at the 60 fps baseline. Windows with no frames
/// received have nothing to judge and count as satisfied.
pub(crate) const STEADY_WINDOW_MS: u64 = 2_000;

/// A gap between two consecutive presentations over this many milliseconds
/// is a freeze: the head's freeze definition at the 60 fps baseline —
/// max(3 × frame interval, 50 ms) is 50 ms there. Exactly 50.0 ms is not a
/// freeze; the gap must exceed it.
pub(crate) const FREEZE_GAP_MS: f64 = 50.0;

/// cap4 + `--adapt`, after the settle window: at least this fraction of the
/// frames the receiver took in must decode and reach the presenter.
/// Provenance: on 8 KiB fake frames the settled runs decoded 94-97% and
/// kept the sender's queue at 0-3 frames (the lane's and the reference
/// adaptation test's measurements, the same 90% line). On real 1080p
/// frames the first seconds are a keyframe-request storm: the sender
/// answers every on-demand request with a keyframe at once (plan A's
/// rule), a keyframe is much larger than a delta frame, and under overload
/// that is an amplifier - cap4+adapt's first ~6 s took 61 requests and 58
/// keyframes, and on loss2 10 s took 88-93 requests (CUBIC decoding zero
/// frames, BBR3 presenting 55% of what it received). This plan does not
/// change the answering rule; request throttling is step 3's first
/// candidate. Initial value — Task 13 tightens it on the first formal
/// runs and the results document records it.
pub(crate) const SETTLED_PRESENTED_MIN: f64 = 0.9;

/// cap4 + `--adapt`, after the settle window: the sender's backlog (frames
/// written and not yet received, beyond those on the wire) never exceeds
/// this many frames. Provenance: the same lane runs settled at 0-3 frames;
/// 12 leaves room for one probe's overshoot (a probe sits above what the
/// link carries until the cut that follows). Initial value — Task 13
/// tightens.
pub(crate) const SETTLED_BACKLOG_MAX: f32 = 12.0;

/// loss2 without `--adapt`: the longest interval between two consecutive
/// presentations of the whole session stays under one second — plan C's
/// provisional cross-frame-blocking bound (the 60 ms frame deadline + one
/// STOP round trip + one keyframe round trip, with margin; the receiver's
/// keyframe deadline is the same 1 s and `impaired_stream.rs` measures the
/// same bound). Known outcome: CUBIC's slow-start overshoot put 6 of 16
/// release runs of the reference suite over it — `--check` failing here is
/// a measured result, not a defect; report the number. Initial value —
/// Task 13 tightens.
pub(crate) const LOSS2_MAX_GAP_MS: f64 = 1000.0;

/// The synthetic source's cadence: the design's 60 fps baseline (M7).
const SYNTH_FPS: u32 = 60;

/// Which impaired link `--impaired` names. `None` keeps today's
/// two-process scenario; the others run the in-process weak-net scenario
/// over the testutil link's profile of the same shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ImpairedProfile {
    /// The clean link: the two-process scenario, unchanged.
    None,
    /// 2% loss, 15 ms one-way, no jitter - the probe's CUBIC/BBR3 table's
    /// network (`Profile::m4` without the jitter).
    Loss2,
    /// The design's reference weak network: 2% loss, ±30 ms jitter
    /// (`Profile::m4`).
    M4,
    /// A 4 Mbit/s cap with a 100 ms buffer (`Profile::capped(4, ..)`).
    Cap4,
}

/// Which congestion controller the impaired run's endpoints use
/// (`--cc`; the reference machine's numbers: CUBIC collapses to ~5 Mbit/s
/// under 2% loss + 30 ms round trip, BBR3 gets ~42 Mbit/s there).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Cc {
    /// iroh's default.
    Cubic,
    /// BBR3, through `yq-core`'s `CongestionControl::Bbr3`.
    Bbr3,
}

/// The encoder's rate-control mode (`--rc`; Task 4's `RateControl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum RateMode {
    /// Constant bitrate: cheap frames are padded to the constructed
    /// budget; rich content is not held to the bitrate either way.
    Cbr,
    /// Unconstrained VBR: no padding; a rebuild makes plain frames no
    /// smaller, so the controller never asks for one.
    Uvbr,
}

impl ImpairedProfile {
    /// The lowercase label used in CLI values, the report's network label
    /// and the default file name.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Loss2 => "loss2",
            Self::M4 => "m4",
            Self::Cap4 => "cap4",
        }
    }

    /// The link profile this name stands for, seeded with `seed`:
    /// `loss2` is 2% loss with a 15 ms one-way delay and no jitter (the
    /// reference suite's network and the probe's CUBIC/BBR3 table's), `m4`
    /// is the design's reference weak network (2% loss, ±30 ms jitter),
    /// `cap4` is a 4 Mbit/s cap with a 100 ms buffer, and `none` is the
    /// clean link (the two-process scenario's path, not this one).
    pub fn profile(self, seed: u64) -> Profile {
        match self {
            Self::None => Profile::CLEAN,
            Self::Loss2 => Profile {
                jitter: Duration::ZERO,
                ..Profile::m4(seed)
            },
            Self::M4 => Profile::m4(seed),
            Self::Cap4 => Profile::capped(4, seed),
        }
    }
}

impl Cc {
    /// The lowercase label used in CLI values and the report.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Cubic => "cubic",
            Self::Bbr3 => "bbr3",
        }
    }
}

impl From<Cc> for CongestionControl {
    fn from(cc: Cc) -> Self {
        match cc {
            Cc::Cubic => CongestionControl::Cubic,
            Cc::Bbr3 => CongestionControl::Bbr3,
        }
    }
}

impl RateMode {
    /// The lowercase label used in CLI values and the report.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Cbr => "cbr",
            Self::Uvbr => "uvbr",
        }
    }
}

impl From<RateMode> for RateControl {
    fn from(rc: RateMode) -> Self {
        match rc {
            RateMode::Cbr => RateControl::Cbr,
            RateMode::Uvbr => RateControl::UnconstrainedVbr,
        }
    }
}

/// Everything one impaired run needs; all of it comes from `StreamOpts`.
#[derive(Debug, Clone)]
pub struct WeakNetOpts {
    pub seconds: u64,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub source: Source,
    pub detail: Detail,
    pub impaired: ImpairedProfile,
    pub cc: Cc,
    pub fps_cap: u32,
    pub adapt: bool,
    pub rc: RateMode,
    pub seed: u64,
    pub out: PathBuf,
}

impl From<&StreamOpts> for WeakNetOpts {
    fn from(opts: &StreamOpts) -> Self {
        Self {
            seconds: opts.seconds,
            width: opts.width,
            height: opts.height,
            bitrate_kbps: opts.bitrate_kbps,
            source: opts.source,
            detail: opts.detail,
            impaired: opts.impaired,
            cc: opts.cc,
            fps_cap: opts.fps_cap,
            adapt: opts.adapt,
            rc: opts.rc,
            seed: opts.seed,
            out: opts.out.clone(),
        }
    }
}

/// The weak-net section of the report (`Report::extra`): every counter the
/// gate and the results document read, plus the 500 ms timeline.
#[derive(Serialize)]
pub struct WeakNetFacts {
    /// `"weaknet"` — a run of this scenario.
    kind: &'static str,
    /// `"fake-presenter"` — the run presented into the test presenter, so
    /// its glass-to-glass ends at decode → presenter (no window, no vsync).
    presented_by: &'static str,
    impaired: &'static str,
    cc: &'static str,
    seed: u64,
    /// The link's rule, in whole numbers (loss in percent, the rest in the
    /// unit the design writes).
    profile: ProfileFacts,
    sender: SenderFacts,
    receiver: ReceiverFacts,
    link: LinkFacts,
    /// Both ends every 500 ms, in order.
    timeline: Vec<TimelineSample>,
}

#[derive(Serialize)]
struct ProfileFacts {
    loss_percent: f64,
    one_way_delay_ms: u64,
    jitter_ms: u64,
    rate_mbps: Option<u64>,
    buffer_bytes: Option<u64>,
    correlated_jitter: bool,
}

/// The sender's totals at the end of the run. The written *bytes* are not
/// in the sender's snapshot — the link's `sent_bytes` (all bytes handed to
/// the transport, protocol overhead included) stands in for them in
/// [`LinkFacts`].
#[derive(Serialize)]
struct SenderFacts {
    /// Frames the sender wrote to the wire (`last_seq_sent + 1`).
    written_frames: u64,
    keyframes: u64,
    keyframe_requests: u64,
    final_sent_fps: f32,
    final_target_kbps: u32,
    final_fps_cap: u32,
    final_capacity_fps: f32,
    final_queue_frames: f32,
    dropped_unsent: u64,
    uni_open_waits: u64,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    source_fps: u32,
}

#[derive(Serialize)]
struct ReceiverFacts {
    received: u64,
    decoded: u64,
    dropped_stale: u64,
    late: u64,
    presented: u64,
    keyframe_requests: u64,
    awaiting_keyframe: bool,
    /// The worst backlog (frames) over the whole run's samples.
    max_backlog_frames: f32,
    /// The worst backlog among the samples at or after the settle window.
    settled_max_backlog_frames: f32,
    /// Frames received, and of them frames presented, from the settle
    /// sample to the end — the pair the cap4 gate reads.
    settled_received: u64,
    settled_presented: u64,
    /// Gaps between consecutive presentations (ms), over the whole run.
    gap_p50_ms: f64,
    gap_p99_ms: f64,
    gap_max_ms: f64,
    /// Gaps over [`FREEZE_GAP_MS`]: how many, and the longest of them.
    freezes: u64,
    longest_freeze_ms: f64,
    /// The session's longest presentation interval, from the receiver's
    /// own counter (whole session; the gap percentiles above come from the
    /// trace ring, capacity 4096).
    longest_gap_ms: f64,
    /// `capture_ns` to the presentation instant, p50 and p99 (same process,
    /// one clock; the presenter's render delay is zero).
    capture_to_present_p50_ms: Option<f64>,
    capture_to_present_p99_ms: Option<f64>,
    /// First presentation minus the pipelines' start (both handles in
    /// hand); `None` when nothing was ever presented.
    first_present_ms: Option<u64>,
    /// The first timeline sample from which every following 2 s sliding
    /// window presented at least [`SETTLED_PRESENTED_MIN`] of what it
    /// received; `None` when no such point exists (the run never
    /// stabilized). Machine-readable length of the resync transient:
    /// Task 13's scripts read this instead of deriving it from the
    /// timeline.
    steady_after_ms: Option<u64>,
    /// The receiver's own freeze meter (M4's quantity:
    /// max(3 × frame interval, 50 ms)); beside the bench's
    /// [`FREEZE_GAP_MS`] count above, since the two definitions differ
    /// while the stream rate differs from 60 fps.
    freeze_meter_count: u64,
    freeze_meter_frozen_ms: u64,
    freeze_meter_longest_ms: u64,
}

#[derive(Serialize)]
struct LinkFacts {
    sent_packets: u64,
    sent_bytes: u64,
    delivered_packets: u64,
    delivered_bytes: u64,
    dropped_loss: u64,
    dropped_buffer: u64,
    dropped_blackout: u64,
    dropped_inbox: u64,
    /// The longest a packet waited for the rate cap.
    longest_cap_wait_ms: u64,
    /// The most bytes waiting for the rate cap at once.
    peak_buffer_bytes: u64,
}

#[derive(Serialize)]
struct TimelineSample {
    at_ms: u64,
    sent_fps: f32,
    written_frames: u64,
    queue_frames: f32,
    fps_cap: u32,
    target_kbps: u32,
    capacity_fps: f32,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    received: u64,
    decoded: u64,
    late: u64,
    dropped_stale: u64,
    presented: u64,
    freezes: u64,
}

/// What one run produced, before it is dressed into a [`Report`].
struct RunOutcome {
    facts: WeakNetFacts,
    /// Notes beside the table: load, presented_by, the first-present
    /// anchor, the actual bitrate, and any pipeline error.
    notes: Vec<String>,
    stages: Vec<yq_core::stats::StageStat>,
}

/// Runs one impaired scenario in this process and writes the report to
/// `opts.out`. No printing (the caller owns the table).
pub fn run_weaknet(opts: &WeakNetOpts) -> Result<Report, String> {
    let load = load_note(false);
    let profile = opts.impaired.profile(opts.seed);
    let rate_control = RateControl::from(opts.rc);

    // 媒体硬件在运行时之前建好：纯 D3D11/MF 的工作，不需要 tokio，失败就
    // 在任何会话建立之前失败。`--source scene` 会开窗口：正式测量只能由
    // 用户离开时跑。
    let stop_scene = Arc::new(AtomicBool::new(false));
    let scene = match opts.source {
        Source::Scene => Some(crate::controlled::spawn_scene_thread(Arc::clone(
            &stop_scene,
        ))?),
        _ => None,
    };
    if let Some((_, created)) = &scene {
        match created.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("scene window: {e}")),
            Err(_) => return Err("the scene thread never reported its window".to_string()),
        }
    }

    let detail = match opts.detail {
        Detail::Plain => SynthDetail::Plain,
        Detail::Rich => SynthDetail::Rich,
    };
    let media = match opts.source {
        Source::Synth => controlled_media_synth_with_rate_control(
            Codec::H264,
            opts.width,
            opts.height,
            opts.bitrate_kbps,
            120,
            detail,
            SYNTH_FPS,
            rate_control,
        ),
        _ => controlled_media_with_rate_control(
            Codec::H264,
            opts.width,
            opts.height,
            opts.bitrate_kbps,
            120,
            0,
            false,
            rate_control,
        ),
    }
    .map_err(|e| format!("building the media hardware: {e}"))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let outcome = rt.block_on(run_pipelines(opts, media, profile));

    stop_scene.store(true, Ordering::Relaxed);
    if let Some((thread, _)) = &scene {
        // 有界等待：线程卡住也不能拖住进程退出。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let RunOutcome {
        facts,
        notes: base_notes,
        stages,
    } = outcome?;
    let mut notes = base_notes;
    notes.insert(0, format!("load: {load}"));
    notes.push(format!(
        "bitrate: {} kbps (constructed; this MFT reads it once, as a padding budget)",
        opts.bitrate_kbps
    ));

    create_parent_dirs(&opts.out)?;
    let report = Report {
        title: format!(
            "stream {}x{} {} in-process {} cc {} {} s",
            opts.width,
            opts.height,
            opts.source.as_label(),
            opts.impaired.as_label(),
            opts.cc.as_label(),
            opts.seconds,
        ),
        env: crate::report::collect_env(),
        network_label: format!("in-process-{}", opts.impaired.as_label()),
        stages,
        notes,
        extra: Some(
            serde_json::to_value(&facts)
                .map_err(|e| format!("serializing the weak-net facts: {e}"))?,
        ),
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// One impaired run: the pair on the link, both pipelines, the sampling
/// loop, and the reference stop order.
async fn run_pipelines(
    opts: &WeakNetOpts,
    media: ControlledMedia,
    profile: Profile,
) -> Result<RunOutcome, String> {
    let cc = CongestionControl::from(opts.cc);
    let (remote, session, network) = connected_pair_on_with(profile, cc).await;
    let receiver = run_receiver(
        Arc::clone(&session),
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .map_err(|e| format!("starting the receiver pipeline: {e}"))?;
    let snap_rx = receiver.snapshot.clone();
    let first_frame = receiver.first_frame.clone();
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: opts.bitrate_kbps,
            keyframe_interval: 120,
            max_fps: opts.fps_cap,
            adapt: opts.adapt,
            // An UnconstrainedVBR encoder does not pad, so a rebuild at a
            // lower bitrate makes plain frames no smaller — tell the
            // controller not to ask for one.
            rebuild_shrinks_frames: opts.rc == RateMode::Cbr,
        },
    )
    .map_err(|_| "run_sender must be called inside a runtime".to_string())?;

    // 锚点：两条管线都在手上（发送端开始采集、接收端开始收）的瞬间。
    let started_ns = monotonic_ns();
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_secs(opts.seconds);
    let settle_at = start + Duration::from_millis(SETTLE_MS);
    let mut next = start + SAMPLE_EVERY;
    let mut timeline: Vec<TimelineSample> = Vec::new();
    let mut settle: Option<(SenderSnapshot, ReceiverSnapshot)> = None;
    let mut stopped_early: Option<String> = None;
    loop {
        tokio::time::sleep_until(next).await;
        let at_ms = (monotonic_ns().saturating_sub(started_ns)) / 1_000_000;
        let sender_snap = sender.snapshot.borrow().clone();
        let recv_snap = snap_rx.borrow().clone();
        if settle.is_none() && tokio::time::Instant::now() >= settle_at {
            settle = Some((sender_snap.clone(), recv_snap.clone()));
        }
        if stopped_early.is_none() && (!sender_snap.running || !receiver.running()) {
            stopped_early = Some(format!(
                "a pipeline stopped itself at {at_ms} ms (sender running {}, receiver running {})",
                sender_snap.running,
                receiver.running()
            ));
        }
        timeline.push(TimelineSample::of(at_ms, &sender_snap, &recv_snap));
        next += SAMPLE_EVERY;
        if next >= deadline {
            break;
        }
    }

    // 终值与轨迹先取（句柄随 join 一起交出去），再照参考顺序停。
    let sender_final = sender.snapshot.borrow().clone();
    let receiver_final = snap_rx.borrow().clone();
    let first_present = *first_frame.borrow();
    let traces = receiver.drain_traces();
    sender.stop();
    receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        if let Err(err) = sender.join().await {
            tracing::warn!("the sender gave up: {err}");
        }
        if let Err(err) = receiver.join().await {
            tracing::warn!("the receiver gave up: {err}");
        }
    })
    .await;
    if stopped.is_err() {
        return Err(
            "the pipelines did not stop within 10 s (a writer parked on flow control)".into(),
        );
    }
    let link_stats = network.stats();
    drop(network);

    let (facts, stages) = assemble(
        opts,
        timeline,
        settle,
        sender_final,
        receiver_final,
        traces,
        first_present,
        started_ns,
        link_stats,
    );
    let mut notes = vec![
        "presented_by: fake-presenter — in-process run: glass-to-glass ends at \
         decode → presenter, no window, no vsync; the clean two-process numbers \
         stay the latency reference"
            .to_string(),
        "first present is anchored at the pipelines' start (both handles in \
         hand), not at the process start"
            .to_string(),
    ];
    if let Some(why) = stopped_early {
        notes.push(why);
    }
    Ok(RunOutcome {
        facts,
        notes,
        stages,
    })
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    opts: &WeakNetOpts,
    timeline: Vec<TimelineSample>,
    settle: Option<(SenderSnapshot, ReceiverSnapshot)>,
    sender_final: SenderSnapshot,
    receiver_final: ReceiverSnapshot,
    traces: Vec<FrameTrace>,
    first_present: Option<u64>,
    started_ns: u64,
    stats: LinkStats,
) -> (WeakNetFacts, Vec<StageStat>) {
    // 上屏时刻：确认到的渲染完成时刻，没确认的就按提交时刻（与接收端
    // `presented` 计数同一口径）。
    let mut instants_ms: Vec<f64> = traces
        .iter()
        .map(|trace| (trace.render_done_ns.unwrap_or(trace.submitted_ns)) as f64 / 1e6)
        .collect();
    instants_ms.sort_by(|a, b| a.total_cmp(b));
    let gaps_ms: Vec<f64> = instants_ms
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect();
    let (gap_p50_ms, gap_p99_ms, gap_max_ms) = gap_summary(&gaps_ms);
    let freezes = gaps_ms.iter().filter(|gap| **gap > FREEZE_GAP_MS).count() as u64;
    let longest_freeze_ms = gaps_ms
        .iter()
        .filter(|gap| **gap > FREEZE_GAP_MS)
        .fold(0.0_f64, |acc, gap| acc.max(*gap));

    let capture_to_present_ms: Vec<f64> = traces
        .iter()
        .filter_map(|trace| {
            trace
                .render_done_ns
                .map(|render| (render.saturating_sub(trace.capture_ns)) as f64 / 1e6)
        })
        .collect();
    let mut capture_to_present = Samples::new();
    for value in &capture_to_present_ms {
        capture_to_present.push(*value);
    }

    let backlog: Vec<(u64, f32)> = timeline
        .iter()
        .map(|sample| (sample.at_ms, sample.queue_frames))
        .collect();
    let max_backlog_frames = max_backlog_after(&backlog, 0);
    let settled_max_backlog_frames = max_backlog_after(&backlog, SETTLE_MS);

    let steady_samples: Vec<(u64, u64, u64)> = timeline
        .iter()
        .map(|sample| (sample.at_ms, sample.received, sample.presented))
        .collect();
    let steady_after_ms = steady_after_ms(&steady_samples, SETTLE_MS);
    let (settled_received, settled_presented) = match &settle {
        Some((_, recv)) => (
            receiver_final
                .report
                .received
                .saturating_sub(recv.report.received),
            receiver_final.presented.saturating_sub(recv.presented),
        ),
        None => (0, 0),
    };

    let mut stages = Vec::new();
    if let Some(stage) = stage_of("present_gap_ms", "ms", &gaps_ms) {
        stages.push(stage);
    }
    if let Some(stage) = stage_of("capture_to_present_ms", "ms", &capture_to_present_ms) {
        stages.push(stage);
    }
    if let Some(stage) = first_present_ms_stage(first_present, started_ns) {
        stages.push(stage);
    }

    let profile = opts.impaired.profile(opts.seed);
    let facts = WeakNetFacts {
        kind: "weaknet",
        presented_by: "fake-presenter",
        impaired: opts.impaired.as_label(),
        cc: opts.cc.as_label(),
        seed: opts.seed,
        profile: ProfileFacts {
            loss_percent: profile.loss * 100.0,
            one_way_delay_ms: profile.delay.as_millis() as u64,
            jitter_ms: profile.jitter.as_millis() as u64,
            rate_mbps: profile.rate_bps.map(|bps| bps / 1_000_000),
            buffer_bytes: Some(profile.buffer_bytes as u64),
            correlated_jitter: profile.correlated_jitter,
        },
        sender: SenderFacts {
            written_frames: sender_final.last_seq_sent + 1,
            keyframes: sender_final.keyframes,
            keyframe_requests: sender_final.keyframe_requests,
            final_sent_fps: sender_final.stats.sent_fps,
            final_target_kbps: sender_final.stats.target_bitrate_kbps,
            final_fps_cap: sender_final.control.fps_cap,
            final_capacity_fps: sender_final.control.capacity_fps,
            final_queue_frames: sender_final.control.queue_frames,
            dropped_unsent: sender_final.stats.dropped_unsent,
            uni_open_waits: sender_final.stats.uni_open_waits,
            cuts: sender_final.control.cuts,
            probes: sender_final.control.probes,
            rebuilds: sender_final.control.rebuilds,
            source_fps: sender_final.source_fps,
        },
        receiver: ReceiverFacts {
            received: receiver_final.report.received,
            decoded: receiver_final.report.decoded,
            dropped_stale: receiver_final.report.dropped_stale,
            late: receiver_final.report.late,
            presented: receiver_final.presented,
            keyframe_requests: receiver_final.keyframe_requests,
            awaiting_keyframe: receiver_final.awaiting_keyframe,
            max_backlog_frames,
            settled_max_backlog_frames,
            settled_received,
            settled_presented,
            gap_p50_ms,
            gap_p99_ms,
            gap_max_ms,
            freezes,
            longest_freeze_ms,
            longest_gap_ms: receiver_final.longest_gap_ns as f64 / 1e6,
            capture_to_present_p50_ms: capture_to_present.percentile(50.0),
            capture_to_present_p99_ms: capture_to_present.percentile(99.0),
            first_present_ms: first_present.map(|ns| ns.saturating_sub(started_ns) / 1_000_000),
            steady_after_ms,
            freeze_meter_count: receiver_final.freeze.freeze_count,
            freeze_meter_frozen_ms: receiver_final.freeze.frozen_ms,
            freeze_meter_longest_ms: receiver_final.freeze.longest_freeze_ms,
        },
        link: LinkFacts {
            sent_packets: stats.sent,
            sent_bytes: stats.sent_bytes,
            delivered_packets: stats.delivered,
            delivered_bytes: stats.delivered_bytes,
            dropped_loss: stats.dropped_loss,
            dropped_buffer: stats.dropped_buffer,
            dropped_blackout: stats.dropped_blackout,
            dropped_inbox: stats.dropped_inbox,
            longest_cap_wait_ms: stats.longest_wait.as_millis() as u64,
            peak_buffer_bytes: stats.peak_buffer_bytes as u64,
        },
        timeline,
    };
    (facts, stages)
}

/// One percent-free pass over the gate's rules; every threshold lives in
/// the named constants above. `m4` and `cap4` without `--adapt` record
/// without a gate: an empty miss list. `presented == 0` is a miss on every
/// profile: a run that presented nothing (loss2 + CUBIC decoded zero real
/// frames - the lane measured it) would otherwise pass the gap gate
/// vacuously at `longest_gap_ms == 0`.
fn weaknet_misses(
    impaired: ImpairedProfile,
    adapt: bool,
    presented: u64,
    settled_fraction: Option<f64>,
    settled_backlog: f32,
    longest_gap_ms: f64,
) -> Vec<String> {
    let mut misses = Vec::new();
    if presented == 0 {
        misses.push(
            "the run presented nothing: the gates have nothing to judge \
             (under 2% loss CUBIC can collapse the stream entirely - measured)"
                .to_string(),
        );
    }
    if impaired == ImpairedProfile::Cap4 && adapt {
        match settled_fraction {
            Some(fraction) if fraction >= SETTLED_PRESENTED_MIN => {}
            Some(fraction) => misses.push(format!(
                "after the settle window only {:.1}% of the received frames \
                 presented (gate {}%)",
                100.0 * fraction,
                100.0 * SETTLED_PRESENTED_MIN
            )),
            None => misses.push(format!(
                "no frames arrived after the settle window, so the \
                 {}% presented gate has nothing to judge",
                100.0 * SETTLED_PRESENTED_MIN
            )),
        }
        if settled_backlog > SETTLED_BACKLOG_MAX {
            misses.push(format!(
                "the sender's backlog after the settle window reached \
                 {settled_backlog:.0} frames (gate {SETTLED_BACKLOG_MAX:.0})"
            ));
        }
    }
    if impaired == ImpairedProfile::Loss2 && !adapt && longest_gap_ms > LOSS2_MAX_GAP_MS {
        misses.push(format!(
            "the longest presentation gap reached {longest_gap_ms:.0} ms \
             (gate {LOSS2_MAX_GAP_MS:.0} ms)"
        ));
    }
    misses
}

/// The `--check` of an impaired run, on the report's weak-net section.
pub fn check_weaknet(
    report: &Report,
    impaired: ImpairedProfile,
    adapt: bool,
) -> Result<(), Vec<String>> {
    let extra = report.extra.as_ref().ok_or_else(|| {
        vec!["the report carries no weak-net section: cannot judge any gate".to_string()]
    })?;
    let presented = extra
        .get("receiver")
        .and_then(|r| r.get("presented"))
        .and_then(serde_json::Value::as_u64);
    let settled_received = extra
        .get("receiver")
        .and_then(|r| r.get("settled_received"))
        .and_then(serde_json::Value::as_u64);
    let settled_presented = extra
        .get("receiver")
        .and_then(|r| r.get("settled_presented"))
        .and_then(serde_json::Value::as_u64);
    let settled_backlog = extra
        .get("receiver")
        .and_then(|r| r.get("settled_max_backlog_frames"))
        .and_then(serde_json::Value::as_f64);
    let longest_gap_ms = extra
        .get("receiver")
        .and_then(|r| r.get("longest_gap_ms"))
        .and_then(serde_json::Value::as_f64);
    let (
        Some(presented),
        Some(settled_received),
        Some(settled_presented),
        Some(settled_backlog),
        Some(longest_gap_ms),
    ) = (
        presented,
        settled_received,
        settled_presented,
        settled_backlog,
        longest_gap_ms,
    )
    else {
        return Err(vec![
            "the weak-net section is missing the gate's numbers \
             (presented / settled_received / settled_presented / \
             settled_max_backlog_frames / longest_gap_ms)"
                .to_string(),
        ]);
    };
    let misses = weaknet_misses(
        impaired,
        adapt,
        presented,
        settled_fraction(settled_received, settled_presented),
        settled_backlog as f32,
        longest_gap_ms,
    );
    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// Of the frames received from the settle point to the end, the share that
/// reached the presenter; `None` when none arrived (nothing to judge).
fn settled_fraction(settled_received: u64, settled_presented: u64) -> Option<f64> {
    (settled_received > 0).then(|| settled_presented as f64 / settled_received as f64)
}

/// The worst backlog among the samples at or after `settle_ms`; `0.0`
/// without samples (a run shorter than its own settle window).
fn max_backlog_after(samples: &[(u64, f32)], settle_ms: u64) -> f32 {
    samples
        .iter()
        .filter(|(at_ms, _)| *at_ms >= settle_ms)
        .fold(0.0_f32, |acc, (_, backlog)| acc.max(*backlog))
}

/// The first timeline sample from which every consecutive
/// [`STEADY_WINDOW_MS`] window presented at least [`SETTLED_PRESENTED_MIN`]
/// of what it received; `None` when no such point exists. Each candidate is
/// a sample at or after `settle_ms` whose windows are the consecutive 2 s
/// blocks starting at that sample's OWN arrival (the first window's
/// baseline is the previous sample) and tiling to the run's end - so a
/// candidate inside the transient fails: its own lost frame counts against
/// its first window. A window that received nothing has nothing to judge
/// and counts as satisfied. `samples` are `(at_ms, received, presented)`
/// triples with cumulative counters.
fn steady_after_ms(samples: &[(u64, u64, u64)], settle_ms: u64) -> Option<u64> {
    'candidate: for start in 1..samples.len() {
        if samples[start].0 < settle_ms {
            continue;
        }
        let mut b = start - 1;
        while b + 1 < samples.len() {
            // The window runs from the baseline sample to the last sample
            // still inside STEADY_WINDOW_MS of it (the run's final window
            // may be short).
            let until = samples[b].0 + STEADY_WINDOW_MS;
            let mut j = b;
            while j + 1 < samples.len() && samples[j + 1].0 <= until {
                j += 1;
            }
            let received = samples[j].1.saturating_sub(samples[b].1);
            if received > 0 {
                let presented = samples[j].2.saturating_sub(samples[b].2);
                if (presented as f64) < SETTLED_PRESENTED_MIN * (received as f64) {
                    continue 'candidate;
                }
            }
            b = j;
        }
        return Some(samples[start].0);
    }
    None
}

/// p50/p99/max of the gaps in ms, through the crate's `Samples` (0.0
/// without samples).
fn gap_summary(gaps_ms: &[f64]) -> (f64, f64, f64) {
    let mut samples = Samples::new();
    for gap in gaps_ms {
        samples.push(*gap);
    }
    (
        samples.percentile(50.0).unwrap_or(0.0),
        samples.percentile(99.0).unwrap_or(0.0),
        samples.max().unwrap_or(0.0),
    )
}

/// The one-sample stage for the first presentation, if there was one.
fn first_present_ms_stage(first_present: Option<u64>, started_ns: u64) -> Option<StageStat> {
    let ns = first_present?;
    let mut samples = Samples::new();
    samples.push((ns.saturating_sub(started_ns)) as f64 / 1e6);
    Some(StageStat::new("first_present_ms", "ms", &samples))
}

/// A named stage from raw ms values, when there are any.
fn stage_of(name: &'static str, unit: &'static str, values_ms: &[f64]) -> Option<StageStat> {
    if values_ms.is_empty() {
        return None;
    }
    let mut samples = Samples::new();
    for value in values_ms {
        samples.push(*value);
    }
    Some(StageStat::new(name, unit, &samples))
}

impl TimelineSample {
    fn of(at_ms: u64, sender: &SenderSnapshot, receiver: &ReceiverSnapshot) -> Self {
        Self {
            at_ms,
            sent_fps: sender.stats.sent_fps,
            written_frames: sender.last_seq_sent + 1,
            queue_frames: sender.control.queue_frames,
            fps_cap: sender.control.fps_cap,
            target_kbps: sender.stats.target_bitrate_kbps,
            capacity_fps: sender.control.capacity_fps,
            cuts: sender.control.cuts,
            probes: sender.control.probes,
            rebuilds: sender.control.rebuilds,
            received: receiver.report.received,
            decoded: receiver.report.decoded,
            late: receiver.report.late,
            dropped_stale: receiver.report.dropped_stale,
            presented: receiver.presented,
            freezes: receiver.freeze.freeze_count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FREEZE_GAP_MS, ImpairedProfile, LOSS2_MAX_GAP_MS, SETTLE_MS, SETTLED_BACKLOG_MAX,
        SETTLED_PRESENTED_MIN, gap_summary, max_backlog_after, settled_fraction, steady_after_ms,
        weaknet_misses,
    };

    /// 间隔统计与卡顿判定用合成的时间戳，不碰显卡。
    #[test]
    fn presentation_gap_stats_and_freezes_come_from_the_instants() {
        // Instants in ms: steady 16 ms frames, one 200 ms hole, steady
        // again (whole numbers: the gaps must compare exactly).
        let instants = [0.0, 16.0, 32.0, 48.0, 248.0, 264.0];
        let gaps: Vec<f64> = instants.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert_eq!(gaps, vec![16.0, 16.0, 16.0, 200.0, 16.0]);
        let (p50, p99, max) = gap_summary(&gaps);
        assert!((p50 - 16.0).abs() < 1e-9, "p50 {p50}");
        assert!(
            (p99 - 192.64).abs() < 1e-9,
            "p99 interpolates between 16.0 and 200.0: {p99}"
        );
        assert_eq!(max, 200.0);
        let freezes = gaps.iter().filter(|gap| **gap > FREEZE_GAP_MS).count();
        assert_eq!(freezes, 1, "only the 200 ms hole is over {FREEZE_GAP_MS}");
        // Exactly the floor is not a freeze; over it is.
        let at_floor = [0.0, 50.0, 100.5];
        let gaps: Vec<f64> = at_floor.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let freezes: Vec<f64> = gaps
            .iter()
            .filter(|gap| **gap > FREEZE_GAP_MS)
            .copied()
            .collect();
        assert_eq!(freezes, vec![50.5]);
    }

    #[test]
    fn the_settled_fraction_is_none_without_frames_and_exact_at_the_edges() {
        assert_eq!(settled_fraction(0, 0), None);
        assert_eq!(settled_fraction(100, 100), Some(1.0));
        assert!((settled_fraction(100, 95).unwrap() - 0.95).abs() < 1e-9);
        assert!((settled_fraction(100, 89).unwrap() - 0.89).abs() < 1e-9);
    }

    #[test]
    fn the_backlog_gate_reads_only_the_settled_samples() {
        let samples = [(0u64, 30.0f32), (4_500, 13.0), (5_000, 3.0), (5_500, 1.0)];
        assert_eq!(max_backlog_after(&samples, 0), 30.0);
        assert_eq!(max_backlog_after(&samples, 4_000), 13.0);
        assert_eq!(max_backlog_after(&samples, 6_000), 0.0);
    }

    /// 门槛判定：cap4+adapt 两条各自触发；loss2 无 adapt 只有间隔门槛；
    /// m4 与 cap4 无 adapt 记录不设门槛。
    #[test]
    fn the_gates_fire_per_profile_and_per_adapt() {
        // cap4 + adapt: both gates pass.
        assert!(
            weaknet_misses(ImpairedProfile::Cap4, true, 100, Some(0.95), 3.0, 900.0).is_empty()
        );
        // The fraction alone misses.
        let misses = weaknet_misses(ImpairedProfile::Cap4, true, 100, Some(0.89), 3.0, 900.0);
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("% of the received frames"), "{misses:?}");
        // The backlog alone misses.
        let misses = weaknet_misses(ImpairedProfile::Cap4, true, 100, Some(0.95), 13.0, 900.0);
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("backlog"), "{misses:?}");
        // Both miss.
        assert_eq!(
            weaknet_misses(ImpairedProfile::Cap4, true, 100, Some(0.5), 20.0, 900.0).len(),
            2
        );
        // No frames after the settle: the fraction gate says so.
        assert_eq!(
            weaknet_misses(ImpairedProfile::Cap4, true, 100, None, 0.0, 0.0).len(),
            1
        );
        // loss2 without adapt: only the gap gate, exactly at the bound is no miss.
        assert!(
            weaknet_misses(
                ImpairedProfile::Loss2,
                false,
                100,
                None,
                0.0,
                LOSS2_MAX_GAP_MS
            )
            .is_empty()
        );
        let misses = weaknet_misses(
            ImpairedProfile::Loss2,
            false,
            100,
            None,
            0.0,
            LOSS2_MAX_GAP_MS + 0.5,
        );
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("presentation gap"), "{misses:?}");
        // Record-only combinations.
        assert!(weaknet_misses(ImpairedProfile::M4, false, 100, None, 99.0, 999_999.0).is_empty());
        assert!(
            weaknet_misses(ImpairedProfile::Cap4, false, 100, None, 99.0, 999_999.0).is_empty()
        );
        assert!(
            weaknet_misses(ImpairedProfile::Loss2, true, 100, None, 99.0, 999_999.0).is_empty()
        );
        // A run that presented nothing is a miss on every profile: the lane
        // measured loss2 + CUBIC decoding zero real frames, and the gap
        // gate would otherwise pass at 0.0 vacuously.
        for profile in [
            ImpairedProfile::Loss2,
            ImpairedProfile::M4,
            ImpairedProfile::Cap4,
        ] {
            let misses = weaknet_misses(profile, false, 0, None, 0.0, 0.0);
            assert_eq!(misses.len(), 1, "{profile:?}: {misses:?}");
            assert!(misses[0].contains("presented nothing"), "{misses:?}");
        }
        // The constants are the documented ones.
        assert_eq!(SETTLED_PRESENTED_MIN, 0.9);
        assert_eq!(SETTLED_BACKLOG_MAX, 12.0);
        assert_eq!(LOSS2_MAX_GAP_MS, 1000.0);
        assert_eq!(SETTLE_MS, 10_000);
    }

    /// `steady_after_ms` on synthetic timelines: samples are (at_ms,
    /// received, presented), cumulative, 500 ms apart. Stable from the
    /// first candidate at/after the settle window, stable only after the
    /// transient, and never stable.
    #[test]
    fn steady_after_reads_the_three_shapes() {
        // Physical cumulative counters: one frame arrives per 500 ms step;
        // during the transient nothing presents, in the steady state
        // everything does (the counters never jump).
        fn run(transient_until_ms: u64, steps: u64) -> Vec<(u64, u64, u64)> {
            let mut out = Vec::new();
            let mut received = 0u64;
            let mut presented = 0u64;
            for i in 1..=steps {
                let at = i * 500;
                received += 1;
                if at >= transient_until_ms {
                    presented += 1;
                }
                out.push((at, received, presented));
            }
            out
        }
        // Steady from the first candidate at/after the settle window.
        let samples = run(SETTLE_MS - 500, 40);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), Some(10_000));

        // The transient runs to ~14 s: the first clean window starts at the
        // switch (candidates inside the transient fail their first window).
        let samples = run(14_000, 60);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), Some(14_000));

        // Never stable: nothing ever presents.
        let samples = run(u64::MAX, 40);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), None);
    }
}
```

其余接线，按文件给出。锚点均为符号名；**以计划 B 之后的文本为准**（开头"与计划 B 的重叠"逐条说了保留什么、跳过什么）。

`crates/yq-bench/Cargo.toml`：`yq-core` 这一行换成（`testutil` 带来损伤链路与 `FakePresenter`；基准是唯一打开它的消费者）:

```toml
# testutil brings the impaired link (impair module, connected_pair_on_with)
# and FakePresenter: the weak-net scenario runs in-process; this is the only
# bench-side consumer.
yq-core = { workspace = true, features = ["testutil"] }
```

锁文件不变（特性不进锁文件，这些包本来就在）。整工作区一次构建时 Cargo 会把特性叠加——`cargo test --workspace`、`cargo clippy --workspace` 里 `yq-core` 是带着 `testutil` 编的；应用和平台 crate 自己不打开它，发布用的应用二进制要按 crate 单独构建（`cargo build --release -p yq-app-desktop`），那一次构建不链自定义传输。`cfg(feature = "testutil")` 在 `yq-core` 里只出现在 `src/lib.rs`（`cfg(any(test, feature = "testutil"))`）、`src/testutil.rs`（自身内部）和 `src/transport/mod.rs`（impair 模块门）——产品模块没有按这个特性分支（车道 grep 举证）。

`crates/yq-bench/src/lib.rs`，六处。模块表：`pub mod stream;` 之后加一行（计划 B 的 `pub(crate) mod click;` / `click_pad;` 若落在同一张表里，原样保留）:

```rust
pub mod stream;
pub mod weaknet;

mod controlled;
```

重导出行（`Detail` 是 Task 9 加的）:

```rust
pub use stream::{Detail, Source, StreamOpts, run_stream};
pub use weaknet::{Cc, ImpairedProfile, RateMode};
```

`default_bitrate_kbps`（Task 9 的）之后加 `default_bitrate_for` 与 `validate_stream`:

```rust
/// The bitrate default of an impaired run: the impaired links sit at or
/// under 4 Mbit/s, so the source's own default (the synthetic 4K source's
/// 80000) would be 20x the cap - the construction bitrate of an impaired
/// run is 8000 whatever the source films.
pub(crate) fn default_bitrate_for(opts_impaired: ImpairedProfile, source: Source) -> u32 {
    match opts_impaired {
        ImpairedProfile::None => default_bitrate_kbps(source),
        _ => 8_000,
    }
}

/// The cross-flag rules the parser cannot express.
///
/// `--cc` without `--impaired` is rejected: on the clean two-process path
/// the congestion controller has nothing measurable to do (the probe's
/// clean-loopback bulk numbers differ by under 0.1 s and no latency stage
/// moves), while the plumbing - new flags on the two hidden child roles and
/// both child builders - would spread across the files plan B's Task 16 is
/// editing, for a knob whose effect lives on the impaired path. There the
/// scenario runs in-process and takes `--cc` directly.
pub fn validate_stream(opts: &StreamOpts) -> Result<(), String> {
    if opts.impaired == ImpairedProfile::None && opts.cc != Cc::Cubic {
        return Err(format!(
            "--cc {} needs --impaired: on the clean two-process path the \
             congestion controller has nothing measurable to do; the impaired \
             scenarios run in-process and take --cc directly",
            opts.cc.as_label()
        ));
    }
    // The cap4 gate judges the steady state after the 10 s settle window;
    // a run shorter than that window plus another window of it has nothing
    // the gate can judge.
    if opts.impaired == ImpairedProfile::Cap4 && opts.adapt && opts.check && opts.seconds < 20 {
        return Err(format!(
            "--impaired cap4 --adapt --check needs --seconds >= 20: the settle \
             window alone is 10 s, and at least 10 s of steady state after it \
             is what the gate judges (got {} s)",
            opts.seconds
        ));
    }
    Ok(())
}
```

`StreamArgs` 里 `out` 的文档注释之前插入六个字段:

```rust
    /// The impaired link the run streams over. `none` (the default) runs
    /// today's two-process scenario unchanged; the others run the in-process
    /// weak-net scenario (the `weaknet` module): one process, the testutil
    /// link, the receiver presenting into a fake presenter — no window.
    #[arg(long, value_enum, default_value_t = ImpairedProfile::None)]
    pub impaired: ImpairedProfile,
    /// The congestion controller of an impaired run's endpoints
    /// (`--cc` needs `--impaired`).
    #[arg(long, value_enum, default_value_t = Cc::Cubic)]
    pub cc: Cc,
    /// Upper bound on the frames the capture hands over, fps; 0 (the
    /// default) is no cap.
    #[arg(long, default_value_t = 0)]
    pub fps_cap: u32,
    /// Let the adaptation controller follow the link (fps cap and bitrate
    /// target from the receiver's reports).
    #[arg(long)]
    pub adapt: bool,
    /// The encoder's rate-control mode: cbr pads cheap frames up to the
    /// constructed budget, uvbr does not pad (Task 4's measurement).
    #[arg(long, value_enum, default_value_t = RateMode::Cbr)]
    pub rc: RateMode,
    /// The impaired link's seed (the same seed makes the same decisions).
    #[arg(long, default_value_t = 7)]
    pub seed: u64,
    /// Report file; defaults to docs/bench/reports/stream-<w>x<h>-<source>
    /// [-<impaired>].json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}
```

`From<StreamArgs> for StreamOpts` 整块替换:

```rust
impl From<StreamArgs> for StreamOpts {
    fn from(args: StreamArgs) -> Self {
        let width = args.width;
        let height = args.height;
        let source = args.source;
        let detail = args.detail;
        let impaired = args.impaired;
        Self {
            seconds: args.seconds,
            width,
            height,
            // Unnamed: on an impaired link 8000 (the links sit at or under
            // 4 Mbit/s; the synthetic 4K source's 80000 would be 20x the
            // cap), else the source's default.
            bitrate_kbps: args
                .bitrate_kbps
                .unwrap_or_else(|| default_bitrate_for(impaired, source)),
            source,
            detail,
            impaired,
            cc: args.cc,
            fps_cap: args.fps_cap,
            adapt: args.adapt,
            rc: args.rc,
            seed: args.seed,
            out: args.out.unwrap_or_else(|| match impaired {
                ImpairedProfile::None => PathBuf::from(format!(
                    "docs/bench/reports/stream-{width}x{height}-{}.json",
                    source.as_label(),
                )),
                impaired => {
                    // The label names everything that changes the run:
                    // link, the adapt switch, and a non-default controller
                    // — so Task 13's matrix writes one file per cell.
                    let mut label = impaired.as_label().to_string();
                    if args.adapt {
                        label.push_str("-adapt");
                    }
                    if args.cc != Cc::Cubic {
                        label.push('-');
                        label.push_str(args.cc.as_label());
                    }
                    PathBuf::from(format!(
                        "docs/bench/reports/stream-{width}x{height}-{}-{label}.json",
                        source.as_label(),
                    ))
                }
            }),
            check: args.check,
            // 命令行恒为假：等安静窗口是正式测量的行为，只有测试会跳过它。
            skip_quiet_window: false,
        }
    }
}
```

`run_command` 的 `Command::Stream` 分支整块替换（计划 B 的 `Command::Click` 分支原样保留）:

```rust
        Command::Stream(args) => {
            let opts = StreamOpts::from(args);
            validate_stream(&opts)?;
            let impaired = opts.impaired;
            let report = match impaired {
                ImpairedProfile::None => stream::run_stream(opts.clone())?,
                _ => weaknet::run_weaknet(&weaknet::WeakNetOpts::from(&opts))?,
            };
            stream::print_table(&report);
            if opts.check {
                // The synthetic source is gated on the design's 4K exit
                // condition (35 ms median on a synthetic source, section 8
                // step 1) plus its p99/fps initial values - not on the
                // 1080p gate the other sources run against.
                let result = match impaired {
                    ImpairedProfile::None => {
                        let thresholds = if opts.source == Source::Synth {
                            BenchThresholds::synth_4k()
                        } else {
                            BenchThresholds::default()
                        };
                        check_stream(&report, &thresholds)
                    }
                    // The impaired gates read the run's own profile and
                    // adapt flag (weaknet's named constants).
                    _ => weaknet::check_weaknet(&report, impaired, opts.adapt),
                };
                match result {
                    Ok(()) => Ok(0),
                    Err(misses) => {
                        for miss in misses {
                            println!("{miss}");
                        }
                        Ok(1)
                    }
                }
            } else {
                Ok(0)
            }
        }
```

`crates/yq-bench/src/stream.rs`，三处。导入行:

```rust
use crate::{Cc, ControlledArgs, ControllerArgs, ImpairedProfile, RateMode};
```

`StreamOpts` 整块替换（Task 9 之后的文本上加六个字段）:

```rust
/// Everything one `stream` run needs; `skip_quiet_window` exists only for
/// tests (the CLI never sets it — a report from a skipped quiet wait cannot
/// count as evidence). The weak-net fields (from `impaired` on) are read by
/// the in-process scenario only; with `impaired == none` (the default) the
/// run is today's two-process scenario, unchanged.
#[derive(Debug, Clone)]
pub struct StreamOpts {
    pub seconds: u64,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub source: Source,
    pub detail: Detail,
    pub impaired: ImpairedProfile,
    pub cc: Cc,
    pub fps_cap: u32,
    pub adapt: bool,
    pub rc: RateMode,
    pub seed: u64,
    pub out: PathBuf,
    pub check: bool,
    pub skip_quiet_window: bool,
}
```

`final_stream_report` 的字面量（`extra` 补丁；计划 B 之后跳过）:

```rust
        stages: keep_stages(child, &STREAM_STAGES)?,
        notes: child_notes(child)?,
        extra: None,
    })
}
```

`crates/yq-bench/src/controlled.rs`，两处。`SceneThread` 与 `spawn_scene_thread` 改 `pub(crate)`（`--source scene` 的损伤运行复用场景线程；只改可见性和这两段文档注释）:

```rust
/// The scene thread plus the channel its window-creation result comes
/// back on (`Ok(())` once the window exists). `pub(crate)` so the
/// in-process weak-net scenario can run `--source scene` too.
pub(crate) type SceneThread = (
    std::thread::JoinHandle<()>,
    mpsc::Receiver<Result<(), String>>,
);
```
```rust
/// Spawns the thread that owns the scene window: it creates the window,
/// then loops `tick(frame)` + `pump_events()` every 16 ms for the whole
/// run (only the creating thread may drive the window). The creation
/// result travels back through `created`. `pub(crate)` so the in-process
/// weak-net scenario can run `--source scene` too.
pub(crate) fn spawn_scene_thread(stop: Arc<AtomicBool>) -> Result<SceneThread, String> {
```

`crates/yq-bench/src/report.rs`。`Report` 整块替换（计划 B 的 Task 16 加的是同形的字段：**它若已先落，跳过这一处**）:

```rust
#[derive(serde::Serialize)]
pub struct Report {
    pub title: String,
    pub env: Value,            // collect_env() 的结果
    pub network_label: String, // 见 NETWORK_LABEL
    pub stages: Vec<StageStat>,
    pub notes: Vec<String>,
    /// The scenario's own structured section, `None` on the plain reports
    /// (plan B's click records, plan C Task 8's weak-net counters).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}
```

`extra: None` 补丁，五个文件五处——`stream.rs` 的 `final_stream_report`（上面）、`controller.rs` 的报告字面量、`first_frame.rs` 的报告字面量、`tests/report.rs` 的 `report_with` 助手与 Task 9 的 spiky 字面量（Task 9 的块里已带着这一行）。**计划 B 之后整组跳过**：那些字面量已经带着这个字段；计划 B 自己的 `click.rs` 里 `build_report` 写的是它的值，不得覆盖。下面是它们在计划 B 之前的树上的样子，只为说明字段落在哪一行:

```rust
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes,
        extra: None,
    }
}
```
```rust
        notes,
        extra: None,
    };
```
```rust
        notes: vec![],
        extra: None,
    }
```
```rust
        network_label: NETWORK_LABEL.into(),
        stages,
        notes: vec![],
        extra: None,
    };
```

`crates/yq-bench/tests/bench_loopback.rs` 的 `StreamOpts` 字面量补六个字段（这条测试本身照旧被忽略）:

```rust
        bitrate_kbps: 4000,
        source: yq_bench::Source::Scene,
        detail: yq_bench::Detail::Rich,
        impaired: yq_bench::ImpairedProfile::None,
        cc: yq_bench::Cc::Cubic,
        fps_cap: 0,
        adapt: false,
        rc: yq_bench::RateMode::Cbr,
        seed: 7,
        out: dir.path().join("r.json"),
```

- [ ] **Step 6: 验证：静态、单测、参考套件、硬件进程内运行**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 1800 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && timeout 1800 cargo test -p yq-core -j 6 && timeout 900 cargo test -p yq-core --release --test impaired_stream -j 6`
Expected: clippy 零警告；yq-core 全套件通过（车道实测 168 项，0 失败）；release 的 `impaired_stream` 4 项全过（8.8 秒）——Task 1/2 的线没有被动到。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo fmt --all --check && timeout 900 cargo clippy -p yq-bench -p yq-platform-windows --all-targets -j 6 -- -D warnings && timeout 900 cargo check -p yq-app-desktop --all-targets -j 6 && timeout 900 cargo test -p yq-bench -j 6`
Expected: fmt 干净；clippy 零警告；应用 crate 对着没改签名的 `controlled_media` 编过（不需要动它）；基准全套件通过（车道实测：lib 25 项含 `weaknet` 的 5 条纯函数测试、`cli` 14 项含 5 条新测试、`report` 8 项）。车道走过的弯路：两个 8 参数入口各触发一次 `too_many_arguments`（带理由的 allow）、`Option<u64>` 的一次 `clone_on_copy`、纯函数测试里的浮点精确比较、一条报错信息的字符串里多出的空格——都按编译器/clippy 的指向修了，计划里的代码是修完的形态。

硬件进程内运行（release 二进制；**不开窗**：synth 源 + `FakePresenter`；`YQ_BENCH_LOAD_NOTE` 覆盖安静窗口等待——车道运行用，正式测量由 Task 13 等安静窗口）。命令形如 `YQ_BENCH_LOAD_NOTE="…" ./target/release/yq-bench.exe stream --source synth --impaired <链路> [--adapt] [--cc bbr3] [--rc uvbr] [--bitrate-kbps <n>] --seconds <秒> [--check]`。两轮，数字照录（原始输出在车道的 `log-task08.txt`、`log-task8-finish.txt`、`log-task8-runs.txt`、`log-task8-run5.txt` 与三个探针日志里）：

第一轮，10 秒（门槛还带着 4 秒稳定窗口时跑的）:

| 链路 | 自适应 | 拥塞控制 | `--check` | 写出 / 收到 / 解码上屏 / 作废 | 关键帧请求 | 首帧 | 备注 |
|---|---|---|---|---|---|---|---|
| cap4 | 开 | CUBIC | 退出码 1（稳定窗口后呈现率 51%，门槛 90%） | 171 / 171 / 63 / 76 | 61 | 1443 ms | 前 6 秒是关键帧重同步暂态；这是把稳定窗口改成 10 秒的依据 |
| loss2 | 关 | CUBIC | 退出码 1（零呈现判负） | 560 / 268 / **0** / 242 | 88 | — | 链路丢包 88 个（2%） |
| loss2 | 关 | BBR3 | 退出码 0 | 约 570 / 507 / 312 / 120 | 88 | 152 ms | 最长间隔 533 ms；呈现率 55% |

第二轮，30 秒（稳定窗口 10 秒之后；每格一份 JSON 报告留在车道的 `scratch-bench/docs/bench/reports/`）:

| 格 | 写出 / 收到 / 解码上屏 | 作废 / 过期 | 稳定窗口后呈现率 | 稳定窗口后积压最大 | `steady_after_ms` | 首帧 | 最长间隔 | 关键帧请求 | 终态上限 / 目标码率 | 探测 / 砍 / 重建 | `--check` |
|---|---|---|---|---|---|---|---|---|---|---|---|
| cap4，自适应关，CBR | 1764 / 816 / **0** | 784 / 1 | — | — | 空 | — | — | 319 | 不限 / 8000 | — | — |
| cap4，自适应关，UVBR | 1770 / 751 / **0** | 710 / 2 | — | — | 空 | — | — | 298 | 不限 / 8000 | — | — |
| cap4，自适应开，CBR（第一次） | 885 / 883 / 794 | 46 / 4 | 93.1%（500/537） | 15.0 帧 | 22512 | 951 ms | 869 ms | 33 | 21 帧/秒 / 1380 | 8 / 8 / 0 | 判负（积压超 12 帧；这一次的退出码没有留下记录，判负是按报告里的数对门槛规则推出来的） |
| cap4，自适应开，CBR（第二次） | 1227 / 1233 / 1141 | 81 / 0 | 100%（1047/1047） | 0.7 帧 | 10001 | 1606 ms | 569 ms | 54 | **不限（60 帧/秒）/ 8000** | 4 / 11 / **1** | 退出码 0 |
| cap4，自适应开，UVBR | 929 / 926 / 842 | 36 / 8 | 94.0%（563/599） | 7.6 帧 | 22514 | 687 ms | 768 ms | 25 | 27 帧/秒 / 1965 | 8 / 9 / 0 | 退出码 0 |

读这张表要看三件事。其一，自适应关着的两格是"死流"，开着的每一格都活着——这是 C-2 的对照，比假帧测试量到的"3–5 帧"严重得多。其二，开着的格与格之间差别很大：CBR 的第二次里控制器砍到 16 帧/秒、把编码器**重建**在约 1967 kbps，之后探测一路爬回 60 帧/秒、积压为零、再没有一帧作废；CBR 的第一次没有触发重建（目标码率没有连续 5 秒停在构造码率的 60% 以下——探测把它顶了上去；这是从 timeline 推的），稳在 21 帧/秒，每次失败的探测付出 10–14 帧作废；UVBR 的那次按设计不重建（`rebuild_shrinks_frames` 关着），稳在 27 帧/秒。其三，CBR 与 UVBR 之间没有量出决定性的差别（各只有一到两次运行），共同的毛病是探测超调。

第三轮是三次探针（10 秒，自适应关，没有 `--check`），回答"构造码率管不管用":

| 构造码率 | 码控 | 写出 / 收到 / 解码上屏 | 作废 / 过期 | 关键帧请求 | 送达字节 / 10 秒 | 首帧 |
|---|---|---|---|---|---|---|
| 2000 kbps | CBR | 565 / 565 / 554 | 0 / 1 | 1 | 2.79 MB（2.2 Mbit/s） | 66 ms |
| 2000 kbps | UVBR | 565 / 565 / 564 | 0 / 0 | 0 | 2.76 MB（2.2 Mbit/s） | 66 ms |
| 4000 kbps（等于链路） | CBR | 570 / 530 / 13 | 402 / 2 | 129 | 4.81 MB（链路跑满） | 354 ms |

同一个源、同一条 4 Mbit/s 的链路：按 2000 kbps 构造就是 60 帧/秒的流畅流，按 4000 或 8000 构造就是死流。这台编码器的构造码率是码控目标——预算以下垫、预算以上压；头部的"只管填充"要按这个订正（见头部"本机编码器的码率"一条）。没量的：这些流的**画质**（2000 kbps 下量化参数被抬到多少，基准不量）；合成源 rich 在不垫、不限码率时的自然大小。

`--source scene` 配 `--impaired`：**未验证**（开场景窗；代码路径与 synth 共用，只多场景窗线程，实施时保证编过）。`--source desktop` 配 `--impaired`：**未验证**（车道未跑）。计划 B 合入之后的字段共存（`Report.extra` 整组跳过）**未验证**（本车道没有计划 B 的树，编译错误为准）。

- [ ] **Step 7: 交给 Task 13 的东西**

正式命令、报告文件名与通过标准写在 Task 13（`--out` 显式命名 `docs/bench/reports/phase1c-<链路>-<拥塞控制>[-adapt][-uvbr].json`）。这里只记三条口径：带 `--check` 的运行判负时退出码是 1，命令不要用 `&&` 串起来；`--check` 只在 cap4+adapt（稳定窗口后呈现率与积压）和 loss2 不带 adapt（最长间隔）两格有门槛，其余格只记录，但零呈现一律判负；正式运行不设 `YQ_BENCH_LOAD_NOTE`。

- [ ] **Step 8: Commit**

```bash
git add crates/yq-core/src/testutil.rs crates/yq-platform-windows/src/media.rs crates/yq-bench
git commit -m "feat(bench): the impaired link runs in-process, with gates"
```

---

### Task 11: CI 工作流与到处能跑的本地检查

设计的要求是一条规矩（第 305 行）：CI 在 Windows、Linux、macOS 上构建、测试、跑 clippy，测试不在 CI 里跑就不算有测试。今天的门禁只有 Windows 上的 `tools/check.ps1`（fmt、四个产品 crate 的 clippy、`cargo test --workspace`、一条 release 套件）。本任务做三件事：`tools/check.sh`——`yq-core` 在哪儿能编就在哪儿能跑的门禁（Linux、macOS、Windows 的 Git Bash），把只在 release 里断言界限的套件和模糊测试收进去；`tools/check.ps1` 补同样的两步，外加 `yq-core` 在 `testutil` 下的 clippy（损伤链路和它的测试都在那个特性后面，第一遍 clippy 看不到）；`.github/workflows/ci.yml`——三个作业：`yq-core` 在三个系统上跑 `check.sh`（Ubuntu 上模糊测试再跑十倍长）、Windows 上整份 `check.ps1`、`yq-core` 为另外三个目标各做一次 `cargo check`。

能验证的和不能验证的，分开说。**验证过的**：`check.sh` 在 Windows 的 Git Bash 里、在集成副本上（计划 C 的 Task 1–7、10、12 都在的那棵树）从头跑到尾，五步全过；`check.ps1` 新加的两步命令原样在 bash 里跑过，整份脚本用 PowerShell 的解析器查过语法。**没验证的**：`check.sh` 在 Linux 和 macOS 上（本机只有 Windows，这两个系统上 `yq-core` 能不能编本身就是这条门禁第一次要回答的问题）；`check.ps1` 整份在这条车道上跑过——它编整个工作区并跑应用的界面测试，会开窗口，只能用户离开时跑；工作流本身——仓库还没有远程，第一次推送才是它的第一次运行，在那之前一律标"未验证"，失败就在那里修，不用 `continue-on-error` 藏。需要桌面会话或显卡的测试都标着 `#[ignore]`，CI 不跑它们，它们证明的东西由基准在参考机上量、写进 `docs/bench/`。

**Files:**
- Modify: `tools/check.ps1`
- Create: `tools/check.sh`、`.github/workflows/ci.yml`

**Interfaces:**
- Consumes: Task 10 的 `crates/yq-core/tests/parse_fuzz.rs` 与环境变量 `YQ_FUZZ_ROUNDS`（默认 50 000 轮）；只在 release 里断言界限的四个套件——计划 A 的 `end_to_end_loopback`、Task 2 的 `impaired_stream`、Task 7 的 `adaptation`、Task 12 的 `keyframe_patience`；`yq-core` 自带的 dev-dependency（测试不带 `--features` 就能用 `testutil`，clippy 要带 `--features testutil` 才扫得到那部分代码）；仓库的 `rust-toolchain.toml`（stable，`x86_64-pc-windows-msvc`）；`.gitattributes` 的 `* text=auto eol=lf`（`.sh` 在任何系统上签出都是 LF）。
- Produces: `tools/check.sh`（`set -euo pipefail`，五步，第一个失败的步骤以它的退出码中止并点名）；`tools/check.ps1`（五步）；`.github/workflows/ci.yml`（`core`、`windows`、`cross-target` 三个作业）。

- [ ] **Step 1: 写 `tools/check.sh`**

新文件:

```bash
#!/usr/bin/env bash
# check.sh - the quality gate everywhere yq-core builds: Linux, macOS, and
# Git Bash on Windows. The Windows-only crates (the platform crate, the
# bench, the app) have their own gate in check.ps1.
#
# Runs, in order; the first failing step aborts with a non-zero exit and
# names the step that failed:
#   1. cargo fmt --all -- --check
#   2. cargo clippy -p yq-core --all-targets --features testutil -- -D warnings
#   3. cargo test -p yq-core
#   4. cargo test --release -p yq-core --test end_to_end_loopback
#      --test impaired_stream --test adaptation --test keyframe_patience
#   5. the parser fuzz with a million rounds (YQ_FUZZ_ROUNDS)
#
# Step 4 exists because those suites assert their bounds (290 frames, 40 ms
# a frame, 5 ms RTT; what the impaired link and the adaptation deliver) in
# release builds only: a debug build is an order of magnitude slower, and on
# a loaded machine its failures were the scheduler's. The default suites
# still check the facts those bounds rest on; this step is where the bounds
# themselves are enforced. Step 5 is the same fuzz the default suites run
# (50 000 rounds), twenty times longer; CI's Ubuntu job runs it longer still.
#
# Example (repo root):
#   bash tools/check.sh

set -euo pipefail

# Run from the repo root no matter where the script is invoked from.
cd "$(dirname "$0")/.."

function step {
    local name="$1"
    shift
    echo ""
    echo "==> $name"
    # A command in an `or` list does not trip `set -e`; `$?` inside the
    # braces is its own exit code.
    "$@" || {
        local code=$?
        echo "FAILED step: $name (exit code $code)"
        exit "$code"
    }
}

step "cargo fmt --all -- --check" cargo fmt --all -- --check
step "cargo clippy -p yq-core --all-targets --features testutil -- -D warnings" \
    cargo clippy -p yq-core --all-targets --features testutil -- -D warnings
step "cargo test -p yq-core" cargo test -p yq-core
step "cargo test --release -p yq-core (the suites whose bounds are release-only)" \
    cargo test --release -p yq-core --no-fail-fast \
    --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience

export YQ_FUZZ_ROUNDS="${YQ_FUZZ_ROUNDS:-1000000}"
step "parser fuzz, $YQ_FUZZ_ROUNDS rounds" cargo test -p yq-core --test parse_fuzz

echo ""
echo "All checks passed."
```

- [ ] **Step 2: 跑它**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 2400 bash tools/check.sh`
Expected: 五个 `==>` 标题依次出现，末尾 `All checks passed.`，退出码 0。第四步四个套件的结果行形如 `4 passed`、`4 passed`、`4 passed`、`3 passed`；第五步模糊测试 100 万轮约 10 秒（集成副本上 9.5 秒；`YQ_FUZZ_ROUNDS` 已设成别的值就跑那个值）。

- [ ] **Step 3: 改 `tools/check.ps1`**

四处编辑（右边是改后的原文；这个文件在工作树里是 CRLF，编辑器保持原样即可，`git add` 会按 `.gitattributes` 归一）:

- 头部的步骤清单与第 4 步的说明。把:

```powershell
#   3. cargo test --workspace
#   4. cargo test --release -p yq-core --test end_to_end_loopback
#
# Step 4 exists because that suite asserts its bounds (290 frames, 40 ms a
# frame, 5 ms RTT) in release builds only: a debug build is an order of
# magnitude slower, and on a loaded machine its failures were the
# scheduler's. The default suites still check the facts those bounds rest
# on; this step is where the bounds themselves are enforced.
```

换成:

```powershell
#   3. cargo test --workspace
#   4. cargo test --release -p yq-core --test end_to_end_loopback
#      --test impaired_stream --test adaptation --test keyframe_patience
#   5. the parser fuzz with a million rounds (YQ_FUZZ_ROUNDS)
#
# Step 4 exists because those suites assert their bounds (290 frames, 40 ms
# a frame, 5 ms RTT; what the impaired link and the adaptation deliver) in
# release builds only: a debug build is an order of magnitude slower, and on
# a loaded machine its failures were the scheduler's. The default suites
# still check the facts those bounds rest on; this step is where the bounds
# themselves are enforced. Step 5 is the same fuzz the default suites run
# (50 000 rounds), twenty times longer. Tests that need a desktop session or
# a GPU are `#[ignore]`d and do not run here.
```
- 四个产品 crate 的 clippy 之后，再为 `yq-core` 的 `testutil` 代码跑一次（第一遍看不到损伤链路和它的测试）。把:

```powershell
Invoke-Step "cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings" { cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings }
```

换成:

```powershell
Invoke-Step "cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings" { cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings }
Invoke-Step "cargo clippy -p yq-core --all-targets --features testutil -- -D warnings" { cargo clippy -p yq-core --all-targets --features testutil -- -D warnings }
```
- 只在不设限的构建里断言界限的那几个套件，release 里一起跑；末尾加模糊测试。把:

```powershell
Invoke-Step "cargo test --workspace" { cargo test --workspace }
Invoke-Step "cargo test --release -p yq-core --test end_to_end_loopback" { cargo test --release -p yq-core --test end_to_end_loopback }
```

换成:

```powershell
Invoke-Step "cargo test --workspace" { cargo test --workspace }
Invoke-Step "cargo test --release -p yq-core (the suites whose bounds are release-only)" { cargo test --release -p yq-core --no-fail-fast --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience }
Invoke-Step "parser fuzz, 1000000 rounds" { $env:YQ_FUZZ_ROUNDS = "1000000"; cargo test -p yq-core --test parse_fuzz }
```

- [ ] **Step 4: 验证 `check.ps1` 新加的两步，再查整份脚本的语法**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 1800 cargo test --release -p yq-core --no-fail-fast --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience -j 6 && YQ_FUZZ_ROUNDS=1000000 timeout 900 cargo test -p yq-core --test parse_fuzz -j 6 && timeout 900 cargo clippy -p yq-core --all-targets --features testutil -j 6 -- -D warnings && powershell -NoProfile -Command "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path tools/check.ps1), [ref]$null, [ref]$e); if ($e.Count) { $e | ForEach-Object { $_.Message }; exit 1 } else { 'parse ok' }"`
Expected: 四个 release 套件与模糊测试全过（同 Step 2 的第四、五步），clippy 零警告，最后一行 `parse ok`。整份 `powershell -NoProfile -ExecutionPolicy Bypass -File tools/check.ps1` **未验证**（会开窗口的界面测试在 `cargo test --workspace` 里）：用户离开时跑一次，或留给第一次推送后的 CI。

- [ ] **Step 5: 写工作流**

新文件 `.github/workflows/ci.yml`:

```yaml
# CI for YQdesk. Written against GitHub Actions as an assumption: there is
# no remote yet, so nothing here has run — the first push is its first run,
# and anything that fails there is fixed then, not hidden (no `continue-on-error`).
#
# Three jobs:
#   core         yq-core wherever it is meant to build (tools/check.sh); on
#                Ubuntu the parser fuzz runs ten times longer than the
#                script's own million rounds.
#   windows      everything, through tools/check.ps1 — the only system the
#                platform crate, the bench and the app build on. Tests that
#                need a desktop session or a GPU are `#[ignore]`d and do not
#                run here; what they prove is measured on the reference
#                machine and written up in docs/bench/.
#   cross-target `cargo check` of yq-core for the other systems of the
#                design (a desktop Linux, both Macs); Android and iOS need
#                their own toolchains and are not attempted.

name: ci

on:
  push:
  pull_request:

concurrency:
  group: ci-${{ github.ref }}
  cancel-in-progress: true

env:
  CARGO_TERM_COLOR: always

jobs:
  core:
    name: yq-core on ${{ matrix.os }}
    runs-on: ${{ matrix.os }}
    timeout-minutes: 30
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - uses: Swatinem/rust-cache@v2
      - name: Check
        shell: bash
        run: bash tools/check.sh
      - name: Longer fuzz
        if: runner.os == 'Linux'
        env:
          YQ_FUZZ_ROUNDS: "10000000"
        run: cargo test -p yq-core --test parse_fuzz

  windows:
    name: everything on Windows
    runs-on: windows-latest
    timeout-minutes: 90
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - uses: Swatinem/rust-cache@v2
      - name: Check
        run: powershell -NoProfile -ExecutionPolicy Bypass -File tools/check.ps1

  cross-target:
    name: yq-core checks for ${{ matrix.target }}
    runs-on: ${{ matrix.os }}
    timeout-minutes: 20
    strategy:
      fail-fast: false
      matrix:
        include:
          - os: ubuntu-latest
            target: x86_64-unknown-linux-gnu
          - os: macos-latest
            target: aarch64-apple-darwin
          - os: macos-13
            target: x86_64-apple-darwin
          - os: windows-latest
            target: x86_64-pc-windows-msvc
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with:
          targets: ${{ matrix.target }}
      - uses: Swatinem/rust-cache@v2
        with:
          key: check-${{ matrix.target }}
      - run: cargo check -p yq-core --all-targets --features testutil --target ${{ matrix.target }}
```

未验证：没有远程，这个文件一次都没运行过。第一次推送前把三个 action 的版本按仓库的策略钉死（现在是主版本号）。`windows` 作业里的 `cargo test --workspace` 会在 GitHub 的 Windows 运行器上跑应用的界面测试，它们在没有交互桌面的运行器上能不能过，是那次运行要回答的问题——过不了就把它们标成 `#[ignore]` 并写明原因，不要给作业加 `continue-on-error`。`cross-target` 只列了主机工具链就能 `cargo check` 的目标；Android 和 iOS 要各自的工具链，属于第 4 步。

- [ ] **Step 6: Commit**

```bash
git add tools/check.ps1 tools/check.sh .github/workflows/ci.yml
git commit -m "ci: a workflow for three systems, and a check script wherever yq-core builds"
```

---

### Task 13: 测量、结果文档与设计文档回写

**Files:**
- Create: `docs/bench/phase1c-results.md`；`docs/bench/reports/` 下计划 C 的新报告——损伤场景与构造码率的探针，文件名由 Step 2 的 `--out` 给出（`phase1c-<链路>-<拥塞控制>[-adapt][-uvbr].json`、`phase1c-cap4-cbr-<构造码率>.json`）、4K 合成源 `phase1c-4k-synth.json`；计划 A、B 的报告在计划 C 代码上的新版本
- Modify: `docs/superpowers/specs/2026-12-16-yqdesk-design.md`（第 8 节第 1 步一行与"验证硬件不足"里 4K 那一条；7.3 的"迟到作废""关键帧按需立刻发"；7.4；7.5 的延迟预算；7.9 的模糊测试；7.11 的"网络损伤""回归门槛"；7.12 的 CI）

**Interfaces:**
- Consumes: Task 8 的 `yq-bench stream --impaired <none|loss2|m4|cap4> --cc <cubic|bbr3> --fps-cap <n> --adapt --rc <cbr|uvbr> --seed <n> --check` 与报告的弱网一节（`extra.receiver.steady_after_ms` 等字段名见 Task 8）；Task 9 的 `--source synth` 与 4K 的 `--check` 门槛；Task 11 的 `tools/check.ps1`；计划 B 加到 `tools/run-phase1a-bench.ps1` 的命令。

**计划 C 的通过标准**

损伤场景的每个格子都是 1080p 合成源（`--source synth`，rich，种子 7）、30 秒。Task 8 的车道已经用 10 秒和 30 秒的运行量过一轮，下面的"车道已量到"是那次的结果，正式运行以这里的为准。

| 编号 | 命令（`yq-bench stream` 的参数） | 标准 |
|---|---|---|
| C-1 | `--impaired loss2 --seconds 30 --check`（CUBIC，今天的默认配置） | 整段运行里相邻两次上屏的最长间隔不超过跨帧阻塞的上界（暂定 1 秒），且确有帧上屏。车道已量到：CUBIC 下 10 秒解码数为零（93 次关键帧请求），**预期这一格未达标**；`--cc bbr3` 的对照最长间隔 533 ms。达不到就如实记"未达标"并写明原因，**不调门槛** |
| C-2 | `--impaired cap4`，自适应开与关各一；`--rc cbr` 与 `--rc uvbr` 各一对 | 开着：稳定窗口（前 10 秒）之后接收端收到的帧 ≥ 90% 解码上屏，发送端的积压在稳定窗口之后不超过 12 帧。另记两个不设门槛的数：启动暂态的时长（`steady_after_ms`，车道 10–22.5 秒）与两种码控模式的对照。关着的：只记录——车道量到 0 帧上屏（"死流"）。带 `--check` 的两格各跑三次，报三次里过几次（车道三次里过两次） |
| C-3 | `--source synth --width 3840 --height 2160 --seconds 30 --check`（二进程，开窗） | 退出码 0：`BenchThresholds::synth_4k()`——玻璃到玻璃中位数 ≤ 35 ms（第 8 节第 1 步的出口条件；M6 的中位数 ≤ 30 ms 一并记录）、p99 ≤ 60 ms、帧率 ≥ 55（后两项是初值，量出分布后收紧并写明出处） |
| C-4 | `--cc cubic` 与 `--cc bbr3` 在 loss2 上各一对（自适应开与关） | 四份报告都在，结果文档里并排给出；默认值换不换列成待决，留给用户 |
| C-5 | `tools/run-phase1a-bench.ps1`（A-1、A-2、B-1）在计划 C 的代码上 | 仍然达标：画面延迟中位数 ≤ 20ms、帧率 ≥ 58、首帧中位数 ≤ 150ms、操作手感中位数 ≤ 40ms——关键帧的时限和接收端的改动不许伤好链路 |
| C-6 | 报告、结果文档、回写已提交 | 别人照着命令能复现 |
| C-7 | `--impaired cap4 --bitrate-kbps 2000` 与 `--bitrate-kbps 4000`，各 30 秒，不带自适应 | 只记录：构造码率对这条链路的决定性作用（车道 10 秒：2000 kbps 时 60 帧/秒流畅、0 帧作废；4000 kbps 时只上屏 13 帧）。它是"自适应要不要改成码率先行"与"产品默认构造码率"两个待决决定的证据 |

进程内损伤链路上的数字是"进程内"，不是网络：报告的 `network_label` 是 `in-process-<profile>`，`presented_by` 是 `fake-presenter`——上屏记到假上屏器的提交为止，没有窗口也没有垂直同步，结果文档每个数字旁边都这样标。合成源 rich 的输出码率跟随构造码率（Task 8 的探针），所以"8000 kbps 的流"说的是构造码率，不是内容需要多少。

- [ ] **Step 1: 测量前的检查**

1. `git status` 干净；`cargo build --release -p yq-bench -p yq-app-desktop -j 6` 通过。
2. 哪些运行要什么条件。**要开窗的**（计划 A、B 的回归测量、4K 合成源的二进程运行）：桌面解锁、显示器亮着、合成器按刷新率、**用户离开**——用户在机器旁边时不许跑，用户一回来（有任何输入）这次运行作废，重来。**不开窗的**（损伤场景与构造码率的探针，全部 `--source synth`）：随时可以跑，但要安静窗口——正式运行不设 `YQ_BENCH_LOAD_NOTE`，基准自己等；机器上有模拟器或别的重负载时先请用户决定。
3. 负载：记录测量前 3 秒的 CPU 占用（脚本自己会记）。

- [ ] **Step 1b: 人工验收（控制者在解锁的桌面上做）**

用 `--release` 构建的 `yq-bench`，每条记通过或不过：

1. 4K 合成源在主控窗口里画面连续、在动，统计面板的帧率在 55 以上（C-3 之前的肉眼确认；开窗，用户离开时）。
2. `yq-bench stream --fps-cap 30 --seconds 5`：动作明显比 60 帧慢一半，画面没有成串的跳帧（节拍器扣住最新的一帧，不丢帧、不连发；开窗，用户离开时）。
3. `yq-bench stream --source synth --impaired cap4 --adapt --seconds 30 --check`（不开窗）：没有画面可看，读打印的表和报告的 `timeline`——0.5 秒内出现第一次砍帧，十秒上下上限落定，之后收到的帧几乎全部上屏（每次探测之后允许一次短冻结）；进程按时退出，不挂。
4. **请用户看一次第 2 条**：30 帧看着是"变卡"还是"变慢但顺"。这一条没有数字，只记用户的原话。降帧之后的弱网画面用户在这里看不到——损伤场景在进程内跑、没有窗口；"看着顺不顺"要等第 3 步的真实网络。

哪一条不过，先修（修在这条车道里，照 TDD），再测量。修不了的写进结果文档的未验证项。

- [ ] **Step 2: 跑基准**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/run-phase1a-bench.ps1`
Expected: 计划 A、B 的全部报告落在 `docs/bench/reports/`，带 `--check` 的退出码都是 0（C-5）。脚本运行期间不要碰鼠标键盘。

Run（损伤场景与探针，逐条跑；`--check` 判负时退出码是 1，**不要用 `&&` 串起来**；带 `--check` 的四格各跑三次，文件名加 `-1`/`-2`/`-3`）:
```
B=target/release/yq-bench.exe; O=docs/bench/reports
$B stream --source synth --impaired loss2 --seconds 30 --out $O/phase1c-loss2-cubic-N.json --check
$B stream --source synth --impaired loss2 --cc bbr3 --seconds 30 --out $O/phase1c-loss2-bbr3-N.json --check
$B stream --source synth --impaired loss2 --adapt --seconds 30 --out $O/phase1c-loss2-cubic-adapt.json
$B stream --source synth --impaired loss2 --cc bbr3 --adapt --seconds 30 --out $O/phase1c-loss2-bbr3-adapt.json
$B stream --source synth --impaired cap4 --seconds 30 --out $O/phase1c-cap4-cbr.json
$B stream --source synth --impaired cap4 --adapt --seconds 30 --out $O/phase1c-cap4-cbr-adapt-N.json --check
$B stream --source synth --impaired cap4 --rc uvbr --seconds 30 --out $O/phase1c-cap4-uvbr.json
$B stream --source synth --impaired cap4 --adapt --rc uvbr --seconds 30 --out $O/phase1c-cap4-uvbr-adapt-N.json --check
$B stream --source synth --impaired cap4 --bitrate-kbps 2000 --seconds 30 --out $O/phase1c-cap4-cbr-2000.json
$B stream --source synth --impaired cap4 --bitrate-kbps 4000 --seconds 30 --out $O/phase1c-cap4-cbr-4000.json
$B stream --source synth --impaired m4 --seconds 30 --out $O/phase1c-m4-cubic.json
$B stream --source synth --impaired m4 --cc bbr3 --seconds 30 --out $O/phase1c-m4-bbr3.json
```
Expected: 二十份报告（`-N` 的四格各三份）。C-1 的 CUBIC 一格预期判负（车道量到解码为零），BBR3 一格按 C-1 判；C-2 的两格按稳态判，达不到不是失败，是结果文档第三节的一行；m4 的两份只记录（设计第 211 条：M4 不靠冗余纠错达不到，第 3 步的事）。

Run: `target/release/yq-bench.exe stream --source synth --width 3840 --height 2160 --seconds 30 --out docs/bench/reports/phase1c-4k-synth.json --check`（开窗，用户离开时）
Expected: 退出码 0（C-3）；报告里有每帧编码耗时的分位数（Task 9 加的那一节）。

- [ ] **Step 3: 不达标时按这个顺序查**

1. 先看有效性备注。开窗的运行：`display: NOT held`、`compositor: UNPACED`、`controller window: NOT cloaked` 任一出现，这次运行无效。进程内的运行：`network_label` 是不是预期的那个、`presented_by` 是不是 `fake-presenter`、负载备注里安静窗口没有被跳过。
2. C-1 解码为零（或最长间隔超了）：看弱网一节里 `sender.keyframe_requests` 与 `link.dropped_loss`。请求数上百、解码为零，是 Task 8 量到的关键帧请求风暴（每个迟到帧触发一次按需关键帧，CUBIC 在 2% 丢包下吞吐塌到链路装不下流）；对照 BBR3 的那份。这是默认拥塞控制那个待决决定的证据，如实写。
3. C-2 稳定窗口之后仍不到 90%，或积压超过 12 帧：看 `timeline`——上限落下去了、积压排空了没有；`late` 与 `keyframe_requests` 是不是在每次探测之后跳一截（探测超调：Task 8 量到冲到 43–55 帧/秒再砍回来）；`rebuilds` 是不是 0（触发重建的那次回到了 60 帧/秒）。三次里过几次就是结果。
4. C-3 的中位数高了：看报告的分环——编码一环超过设计的预算（Task 9 已量到 4K 的 H.264 编码 p50 12.9 ms，高于 7.5 给的 3–8 ms）是硬件编不动 4K60 的低延迟模式，如实记"未达标"，写明是哪一环；上屏一环大，看合成器备注。
5. 查出来的原因和处理写进结果文档。查不出就如实记"未达标"，不调门槛。

- [ ] **Step 4: 写结果文档**

`docs/bench/phase1c-results.md`，固定六节：一、命令与环境（含"测量期间用户不在场"的记载和作废运行的记录，沿用计划 A、B 的做法；每份报告的 `network_label` 与 `presented_by`）；二、结果表（C-1 到 C-7 的每个数字：最长上屏间隔与 p50/p99、解码比例、玻璃到玻璃中位数与 99 分位、帧率、关键帧请求数、冻结次数与最长冻结、`steady_after_ms`、积压最大值；CUBIC 与 BBR3 并排；自适应开与关并排；CBR 与 UVBR 并排）；三、对照上面的通过标准，逐条写达标或未达标（C-2 的两格写三次里过几次）；四、数字背后——2% 丢包下迟到作废与按需关键帧的第一份分布（Task 2 的集成测试数字与这里的正式数字对照）、自适应的轨迹（第一刀在哪、上限落到哪、重建了几次、探测超调了几次）、拥塞控制的对比、构造码率的探针、4K 合成源的分环；五、未验证项和原因（真实网络与 netem、M4 本身、4K 的抓屏、拥塞控制的默认值、码率控制模式的默认值、自适应在产品里默认开不开、CI 工作流、Linux 与 macOS 上的构建、干净链路上两帧同时到齐被挤掉一帧、降帧之后的弱网观感、构造码率压低之后的画质、合成源 rich 在不限码率时的自然大小）；六、给第 3 步的输入，按证据的轻重排——按需关键帧的请求节流、自适应改成码率先行（按链路容量提前重建编码器）、探测的幅度、保守起步档位、发送端的流信用上限、真实网络的损伤与换网、上面几个待决的决定。每个数字旁边写它来自哪份报告。数字不手抄：照计划 A 的 `fill-results.py` 写一个 `fill-results-c.py`，从 JSON 报告的弱网一节与 stage 行算出中位数、分位数与比例，生成结果表的各行；脚本放在本计划的 SDD 工作区，不进仓库。

- [ ] **Step 5: 回写设计文档**

同样用一次性脚本做（照计划 A 的 `apply-writeback.py` 写 `apply-writeback-c.py`，放 SDD 工作区，不进仓库）：数字取自报告，每个锚点在文档里必须恰好出现一次，否则一处都不写；跑完用 `git diff` 逐行核对。

- 第 8 节第 1 步一行：在计划 B 的结果之后追加 `**计划 C 结果（<日期>，进程内损伤链路，docs/bench/phase1c-results.md）**：2% 丢包下最长上屏间隔 CUBIC <数字> ms（<达标|未达标>，解码 <数字> 帧）、BBR3 <数字> ms（<达标|未达标>，上界 1000 ms）；自适应 <稳态解码比例> 对 <关着的>（cap4，稳定窗口 10 秒之后；启动暂态 <数字> 秒）；4K 合成源玻璃到玻璃 <中位数> ms、p99 <数字> ms、<数字> 帧/秒（<达标|未达标>）；真实网络留给第 3 步`。
- 第 8 节"验证硬件不足"里 4K 那一条（"4K 的编码、解码、上屏可以用合成的 4K 画面源过"）：加"已过（计划 C，合成源）：编码、解码、上屏全链 <中位数> ms，编码一环 <数字> ms；4K 的抓屏仍未验证"。
- 7.3 "迟到作废"一条：加"计划 C 的改动：关键帧不因大而作废——一帧 96KB 的关键帧在慢于约 13Mbit/s 的链路上 60ms 内到不齐，作废它再要一条来的同样大，流一旦失步就回不来（损伤链路上实测解码 0 帧）；关键帧用自己的时限 `keyframe_deadline`（默认 1 秒，即跨帧阻塞的上界），普通帧仍是 60ms"。
- 7.3 "关键帧按需立刻发"一条：加"计划 C 在损伤链路上量到：过载与丢包之下这条规则是放大器——<数字>（请求次数与上屏帧数，CUBIC 与 BBR3 各一组）；请求节流是第 3 步的头两件事之一（docs/bench/phase1c-results.md）"。
- 7.4 码率与画质自适应：加"实现已落地（计划 C）：自适应 v1 以帧率上限为主、码率目标为辅——每收到一份接收端报告走一步纯逻辑的控制器，只读积压（写出减收到）和关键帧请求数，不读丢包计数（QUIC 的丢包计数在抖动下不是丢包率）；分辨率缩放不做。**实测的局限**（docs/bench/phase1c-results.md）：不带自适应时一条只有流的一半带宽的链路上画面是死的；开着能回到可用，但稳在 <数字> 帧/秒、每次探测超调抖一下；而把编码器按链路装得下的码率构造（或重建）就是 60 帧/秒——v2 以码率先行是第 3 步的头两件事之一（另一件是按需关键帧的请求节流）"。"拥塞控制算法"一条加"计划 C 的进程内对比：2% 丢包、30ms 往返的链路上，<CUBIC 与 BBR3 的数字>；默认值仍是 CUBIC，换不换由用户定"。
- 7.5 延迟预算那条的末尾：加"【计划 C 实测（<日期>，合成 4K 源，同机回环）】：4K60 全链 <中位数> ms p50（<分环>）；编码一环 <数字> ms，高于上面给 4K 的预算"。
- 7.9 "所有解析网络数据的代码要过模糊测试"：加"实现已落地（计划 C）：共享的 bincode 解码入口带按报文种类的上界，对端声明的长度不决定分配（不设上界时一个二十字节的帧能让进程中止，实测）；每个解析入口有固定种子的结构化模糊测试，门禁里每次都跑，CI 的 Ubuntu 上跑更长的"。
- 7.11 "网络损伤"一条：加"实现已落地（计划 C）：进程内的损伤链路是 iroh 的自定义传输——同一进程里的两个端点只挂这一条传输，固定种子的丢包、抖动、限速、断流，由一个专用线程按精确时间投递（tokio 的定时器在本机晚一个节拍）；基准的损伤场景在进程内跑，不开窗；真实网络里的 netem 属于第 3 步"。"回归门槛"一条加"计划 C 加了弱网场景的门槛：<C-1、C-2 的口径与量到的数>"。
- 7.12 CI 一条：加"实现已落地（计划 C）：`.github/workflows/ci.yml`——`yq-core` 在三个系统上跑 `tools/check.sh`，Windows 上跑 `tools/check.ps1`，另为三个目标各做一次 `cargo check`；仓库还没有远程，这个工作流【未验证】"。
- 只改这几处；其余【待验证】原样保留。

- [ ] **Step 6: 全量检查**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/check.ps1`
Expected: 五步全过（fmt、两遍 clippy、全部默认测试、只在 release 里断言界限的四个套件、一百万轮模糊）。

Run: `cargo test --release -p yq-platform-windows -p yq-bench -p yq-app-desktop -j 6 -- --ignored --skip dxgi_returns_none`
Expected: 全部通过——Task 4 的五条显卡测试（`encoder_rate`）、Task 2 的 `in_process_loop_survives_two_percent_loss`、Task 9 的合成源测试，以及计划 A、B 留下的那几条；都要用户不在场时跑。`dxgi_returns_none_on_static_screen` 仍按计划 A 的办法盖屏单独跑。

- [ ] **Step 7: Commit**

```bash
git add docs/bench docs/superpowers/specs/2026-12-16-yqdesk-design.md
git commit -m "docs: phase 1C results and spec write-back"
```

---

## 完成定义

Task 13 之后：对 `phase1c-weaknet` 做一次整体审阅（从 `main` 分叉点到头），修复、复审；然后请用户确认后再并入 `main`。不推送。执行期间凡是偏离本计划的决定（接口改名、门槛口径、计划没写到的情况怎么处理）记进账本，并入 `main` 前列给用户过目。

并入之前把这几件待决的事一并列给用户，每件都附上 Task 8 车道量到的证据：

- 默认拥塞控制（CUBIC 还是 BBR3）：2% 丢包下 CUBIC 解码为零、BBR3 站住。
- 自适应在产品里默认开不开：不开的时候，一条只有流的一半带宽的链路上画面是死的。
- 自适应要不要改成码率先行（按链路容量提前重建编码器），以及产品的默认构造码率：按 2000 kbps 构造的流在 4 Mbit/s 链路上 60 帧/秒流畅，v1 只稳在 21–27 帧/秒。
- 按需关键帧的请求节流、探测的幅度：现在留给第 3 步；要不要提前。
- 码率控制模式的默认值（CBR 填充还是 UnconstrainedVBR）：车道没有量出决定性的差别，看正式运行。
- 跨帧阻塞上界的最终数值（现在是暂定的 1 秒）、关键帧时限这一条对计划 A 接收规则的改动。
- 启动暂态的时长（车道 10–22.5 秒）要不要设门槛。

---
