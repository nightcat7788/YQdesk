# 第 3 步计划 A：弱网自适应（编码器参数化重建、StreamReport、接收端纪律、自适应 v2、恢复模式）实现计划
> 勘误 2026-12-23：九个任务里的行号已对着合入了计划 2C 与 2B 的基线（`47f2421`）逐条复核并更正（R-3A-2）；三处说法随更正：`StreamReport` 排在当时的末尾变体之后、`ui_controller_flow.rs` 随计划 2A 的合入到来、半兆链路用 `Profile::capped_bps`。

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 弱网下的发送端有了第二个大脑：接收端把每帧迟到的"形状"（洞状/饥饿状）与完成字节量随每份报告带回（新控制消息 `StreamReport`）；对没回音的关键帧请求按倍数退避；编码器可以带输出缩放档一次参数化重建、并上报它声称的能力（运行时码率、缩放、渐进刷新）；自适应 v2 以码率先行——从保守档位按档爬升、按链路实际送达的容量下砍、跌破 1200/800/500 kbps 时经重建把画面缩到 0.85/0.66/0.5；关键帧风暴触发一次恢复回合（渐进刷新杠杆只在配置要求时用；扣住关键帧之后的 P 帧直到接收端确认或上界到期）；静止画面不再计成冻结。v1 原样保留，`SenderConfig.adapt` 变成 off/v1/v2 三档模式，默认 off。所有验证无头；本计划不改任何产品默认值（自适应默认 off、构造码率 8000 kbps、拥塞控制 CUBIC 不动）。

**Architecture:** 全部新逻辑是纯逻辑模块加最小接线。`media/adapt.rs`（v2 控制器）每收到一份报告走一步，容量按 `StreamReport.completed_bytes` 的每秒读数做 EWMA，输出码率目标、帧率上限、重建与缩放档；重建经既有的请求槽进编码线程，编码器的回答（成/拒）回灌控制器并触发 5 秒冷却。`media/recovery.rs` 是关键帧风暴的回合检测器，由常驻的 stats 任务驱动。接收端（`media/recv.rs`）的读任务改成逐段读、按截止时已读字节分类 holed/starved，请求退避是报告任务里的一个间隔变量；冻结计量在发送端报告"没发帧"的间隙不再进食。协议只在 `ControlMessage` 末尾追加 `StreamReport(StreamReport)` 一个变体（bincode，无新解析器，`decode_control` 的既有模糊目标覆盖它）。

**Tech Stack:** 无新依赖。沿用仓库现状：Rust stable（MSVC，edition 2024）、iroh 1.7、tokio、tracing、thiserror、`windows` 0.101（`Win32_Media_MediaFoundation` 特性已在——`encoder.rs` 现在就 cast `ICodecAPI`；渐进刷新用的 `CODECAPI_AVEncVideoGradualIntraRefresh` 在同模块，`facts-external.md` §7）。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。直接依据：2.1 的 M1–M4、3.1/3.2（反目标）、4（约束）、7.3（"丢包恢复要冗余和重传并用""关键帧按需立刻发""流优先级"；渐进刷新是第 3 步调优项）、7.4（输入输出、分辨率档位原始/0.85/0.66/0.5、"稳定 2 秒后才升"、保守起步）、7.11（损伤链路）、第 8 节第 3 步行（本计划是其中"渐进刷新"与帧节奏两件，拥塞控制对比与冗余归计划 3C/3B）、10（留给实现者的决定）、12。共享的约束原文与第 2 步三 lane 之后的代码状态见 `.superpowers/sdd/2026-12-22-phase3-plan/brief.md`（本计划按其 §3.1–3.4 与 §4 的 3A 行执行）；计划 C 的输入见 `docs/bench/phase1c-results.md` 第五、六、七节。库事实引用 `facts-external.md`（§2 丢包检测参数归 3C 调，§4 `open_uni` 在对端流额度用尽时等待、§7 渐进刷新属性、§8 `set_priority` i32 高者先）。

**执行位置：** 分支 `phase3a-adapt`，工作树 `.worktrees/p3a`，从第 2 步三 lane 合入后的基线切出（基线含 `ControlMessage` 的 2A/2B/2C 变体与 `features.rs` 的三个位；R-3A-1：Task 1–4 提前，从只合入了 2B 与 2C 的基线 `47f2421` 切出，Task 5 之前合入含 2A 的完整基线）。任务合并 `--no-ff`，先评审后并；不推送。

## Global Constraints

计划 3B/3C 与本计划共享的 brief §1/§8 约束原样有效；以下是本计划逐字重述给实现者的：

- **协议版本不变，仍是 2。** `ControlMessage` 只在末尾追加 `StreamReport(StreamReport)` 一个变体（排在当时的末尾变体之后——本道上现在是 `FileOpResult`（线上序号 28），`StreamReport` 成为第 30 个变体、线上序号 29；合入带着计划 2A 的基线之后，末尾变体是 `PasswordProof`（线上序号 30），`StreamReport` 的线上序号随之变为 31、它的快照重出一次（R-3A-1））；不加字段、不改序号、不重排既有变体。`Debug` 的手写 impl 补一臂（逐臂手写的 impl 漏臂编不过）。27 字节帧头（`protocol/frame.rs`）冻结不动——Task 8 只去掉其中的 `expect`，布局与断言照旧。`StreamKind`、`features.rs` 本计划零改动（`FEATURE_FEC` 是 3B 的）。
- **快照只祝福一次。** `StreamReport` 的快照由 Task 2 以 `YQ_BLESS=1 cargo test -p yq-core --test protocol_snapshots` 生成一次，新文件 `tests/snapshots/stream_report_v1.bin` 的出现要在提交信息里报出；此后任何人不得再跑 `YQ_BLESS=1`。
- **前缀解码兼容必须一直成立。** 只认识旧前缀的对端把未知变体解成 `ControlReadError::Unknown` 并跳过（`ControlReadError`（control.rs:386-398）、`decode_control`（418-431）、`read_control`（438-448）的既有路径）；Task 2 的前缀测试钉住"认识除 `StreamReport` 外全部变体的解码器"把它当 Unknown 跳过。
- **验证全部无头。** 没有任何任务开窗口、碰真 GPU 编码器、开音频设备、注入输入或改显示模式；需要真设备的一条 `#[ignore]` 测试加"需要什么、证明什么"的文档注释，进"留给正式测量的清单"。每条起管线的测试包 `tokio::time::timeout` 兜底，套件以 `--no-fail-fast` 跑。
- **release-only 的界限。** 与机器快慢有关的数字断言（上屏占比、积压上界、间隔分布）一律 `#[cfg(not(debug_assertions))]`，由门禁的 release 步骤跑；debug 里同一测试只验证逻辑走向。在负载下失败的测试先单独重跑一次再动它；改测试让它通过的，是一次发现，要上报。
- **`yq-core` 不依赖 `windows`、`slint`、`wgpu` 或任何 UI crate**；新代码不引 `std::os` 平台项；无 `unwrap`/`expect` 于网络与解析路径；`tracing` 不用 `println`；时间戳一律 `yq_core::clock::monotonic_ns()`（例外：`recv.rs` 既有的 `Instant` 等待测量，跟随现状）。
- **单文件不超过 2000 行。** `media/send.rs`（1122 行）与 `media/recv.rs`（1121 行）只做加法且各自余量充足；v2 与恢复检测进新模块，不写进 `media/control.rs`（v1 原样保留）。
- **注释语言随文件**：`yq-core` 的 `src/` 英文、`tests/` 随文件（`receiver_pipeline.rs` 中文注释跟随现状）、`yq-platform-windows/src/encoder.rs` 英文、`yq-app-desktop` 中文。每个公开项有说"为什么"的文档注释。
- **车道纪律（brief §8）**：一个工作树一个写者；自己的 `CARGO_TARGET_DIR`；`--offline -j 6`；产品 crate clippy `-D warnings`；`cargo fmt --all` 后再提交；任务合并 `--no-ff` 且评审干净后进行；不按名杀进程；永不 push；用户的公网 IP 不进跟踪文件；日志带名字不带本地绝对路径。
- **本计划不新增依赖、不改 `yq-bench` 的语义**（`SenderConfig` 字段类型变更迫使全部构造点的机械修正——合并基线上每个全字段字面量都要跟随，清单见文件结构第 3 条与 Task 5 Step 3 的 grep 清点；基准的 `--adapt v2`/`--fec`/`--cc delay` 旋钮归计划 3C，本计划只在收尾点名它们）。
- **lane 触过的文件行号以合并基线为准**：Task 1/2/3/8 里 `platform.rs`、`protocol/control.rs`、`transport/controller.rs` 的行号会因 2A/2B/2C 合入而移动（验证记录 2026-12-23：在只合入了 2B 与 2C 的基线上，`write_control` 的 expect 在 control.rs:455、`FrameStream` 在 transport/controller.rs:1302、`MinimalEncoder` 在 platform.rs:299；合入 2A 之后再移）——按内容定位，不按行号。

## Review Focus

设计隐含、但没有哪个任务的测试会顺带覆盖、最可能伤到使用者的七种情况。每行在拥有那段代码的任务里钉了测试。

1. **重建出来的画面对不上它自己的头**——重建发生在缩放尺寸上，第一帧却不是关键帧，或帧头宽高与码流实际尺寸不一致：接收端永远等不到可解码的画面。应该发生的：每次 `rebuild_scaled` 之后的第一帧带关键帧标志，且 `EncodedBytes`/帧头的 `width`/`height` 就是本次重建的（缩放后）尺寸。Task 1 的 `#[ignore]` GPU 测试 `a_scaled_rebuild_produces_a_keyframe_at_the_scaled_size` 与 Task 6 的进程内测试 `every_post_rebuild_frame_is_a_keyframe_with_the_header_dimensions`（测试编码器按档缩放、逐帧核对头）钉住它。
2. **v2 在档位边界来回锯齿**——链路容量贴着 1200/800/500 kbps 的档位线，v2 爬上去、砍下来、又爬：每次 rebuild 约 100 ms 的编码停顿被反复支付，画面一卡一卡。应该发生的：档位变化必须经 2 秒的干净保持或一次真实的过载证据；边界附近的抖动一个方向只走一步、走完有冷却。Task 4 的仿真 `no_oscillation_at_a_scale_boundary`（容量在 1320–1345 kbps 抖动 60 秒——目标 = 0.9 × 容量在 1200 切点两侧往复，缩放档翻转 ≤ 2 次）与 `a_failed_climb_backs_off_and_doubles_the_wait` 钉住它。
3. **P 帧扣压过界**——恢复回合扣住关键帧之后的 P 帧，接收端是旧构建（永远不来 `StreamReport`）或确认丢失时画面停死。应该发生的：没见过 `StreamReport` 的会话根本不武装扣压；见过之后扣压也有硬上界（2 个关键帧时限），到点自动放行；放行时补发一条关键帧接住链子——扣压丢掉的 P 帧链在接收端不可解码，释放后不补关键帧，每次回合都以一轮新的断点、跳帧与请求收场。Task 7 的 `an_old_receiver_is_never_held` 与 `a_hold_never_outlives_two_keyframe_deadlines`（含释放后续帧断言）钉住它。
4. **静止画面报成冻结，死链报成静止**——前者把 M4 的数字弄虚（用户看着没动的静态桌面被计一小时冻结）；后者把真故障洗白（发送端统计停更后"静止"的判定继续生效，画面死了却不计）。应该发生的：只有"发送端明确报告了 sent_fps == 0 且统计仍在按 100 ms 到期"的间隙才不算冻结；统计一断（500 ms 没有新 `SenderStats`）判据立即作废回"计冻结"。Task 7 的 `an_idle_screen_is_not_a_freeze`、`a_dead_link_still_counts_freezes`、`a_gap_with_frames_sent_is_still_a_freeze` 钉住它。
5. **请求退避太长，链路恢复了画面还坏着**——退避间隔卡在 1600 ms 不回头，关键帧其实早就发得动了。应该发生的：任何关键帧一解码，退避间隔立刻回 200 ms。Task 3 的 `a_keyframe_decoding_resets_the_backoff` 钉住它。
6. **旧对端跳不过 `StreamReport`**——旧构建收到新变体若不解成 `Unknown` 并跳过，控制流就断了（对端的每份报告都被当错误）。应该发生的：前缀解码器把 `StreamReport` 帧报 `Unknown`、读循环照常继续。Task 2 的 `a_decoder_that_knows_everything_but_the_stream_report_skips_it` 钉住它。
7. **panic 换成无痕的静默丢帧**——`write_control` 与 `FrameHeader::encode` 的 `expect` 若被改成"返回默认值/跳过"而不留痕迹，控制消息或帧头就无声消失。应该发生的：理论上的编码失败走 warn 日志（与 `32bdb59` 对 `write_input`/`write_clipboard` 的既有处理同一立场），且"所有变体都能编码且在界内"这条让 expect 安全的性质本身有测试守着——新变体进来若破坏了它，测试先红。Task 8 的 `every_control_message_variant_encodes_within_the_bound` 与 `frame_header_encode_round_trips_extreme_values` 钉住它。

## 范围

做的：

- **协议**：`ControlMessage` 末尾追加 `StreamReport(StreamReport)`（六个 u64 累计计数：完成帧字节、迟到-洞状、迟到-饥饿状、最新解码关键帧 seq、`fec_recovered` 与 `parity_bytes`——后两个本计划只定义、恒 0，3B 填充且不改线上布局）；快照祝福一次；前缀兼容测试与模糊入口。
- **编码器**：`platform.rs` 追加 `ScaleTier`、`EncoderCapabilities` 与三个带默认实现的 trait 方法（`rebuild_scaled`、`set_intra_refresh(Option<u32>)`、`capabilities`）；Windows 侧 `rebuild_scaled` 在缩放尺寸上重建（缩放算术到偶数、下限 2）、构造时用 `IsSupported(&CODECAPI_AVEncVideoGradualIntraRefresh)` 探测渐进刷新（只是声称）、`set_intra_refresh` 走 `SetValue`（失败按"不支持"处理）。`#[ignore]` 的 GPU 测试两条进欠账清单。
- **接收端纪律**：读任务逐段读、截止时按已读字节分 `late_holed`/`late_starved`；`completed_bytes` 计数；请求退避（200→400→800→1600 ms 封顶、新断点不缩短、关键帧解码即回 200、50 ms 下限不变）；`StreamReport` 随每份 `ReceiverReport` 发送。
- **自适应 v2**：纯逻辑 `media/adapt.rs`（容量 EWMA、三份报告后才发布、码率先行、档位表与爬升、下砍与排空、1200/800/500 的缩放档、重建预算与回答回路）；`tests/adapt_sim.rs` 的模型链路仿真；接线 `SenderConfig.adapt` → `AdaptMode { Off, V1, V2 }`（默认 Off，`From<bool>` 保 v1 兼容），v2 的重建回答经既有请求槽回流。
- **恢复模式与静止画面**：`media/recovery.rs` 的风暴检测（2 秒内 ≥ 3 次请求起回合、末次请求 2 秒后收场）；回合内一次性半码率重建（v2 减半目标、v1/off 减半构造码率，地板 500 kbps），渐进刷新杠杆只在 `SenderConfig.intra_refresh`（默认 false）且编码器声称支持时启用；关键帧后的 P 帧扣压（只在见过 `StreamReport` 后武装，上界 2 个关键帧时限）；接收端冻结计量的"发送端静止"门。
- **计划 C 的三个旧问题**：`write_control` 的 `expect`、`FrameHeader::encode` 的 `expect`（各换成与 `write_input` 同立场的 warn 处理）、`run_input` 的两个无时限读（帧体读上界 + 数据报读的停止观察）。
- **应用与收尾**：`yq-app-desktop` 的 `SenderConfig` 全字段字面量随类型变更机械跟随（Task 5；合入基线上 `controlled.rs` 三处 + `ui_controller_flow.rs` 两处——本道现在只有前者的两处，其余随 2A 的合入到来），Task 9 加"默认关"的断言测试并为 3C 的基准点名旋钮清单。

不做的（brief §3.5–3.8 与 §6 已划给别的计划或欠账，此处列明归属）：

- **Reed-Solomon 冗余、`VideoShard` 流种类、`FEATURE_FEC`、流额度提升**——计划 3B；本计划只定义 `StreamReport` 的 `fec_recovered`/`parity_bytes` 两个字段并保持恒 0，3B 不改线上布局。
- **拥塞控制对比（延迟型控制器、BBR3 塌缩诊断）、`yq-bench` 的全部新旋钮、`phase3-results.md`、门禁脚本改动、设计文档回写**——计划 3C；本计划只在 Task 9 列出 3C 要接的开关名。
- **渐进刷新的真实效果、Intel MFT 是否理会 `CODECAPI_AVEncVideoGradualIntraRefresh`、缩放档位的画质**——本机无法无头验证，`#[ignore]` 测试 + 欠账清单（见"留给正式测量的清单"）。
- **软件编解码器、视频走数据报、链路记忆、时间可伸缩性、音频码率闭环**——brief §3.8，不属于任何计划，留给用户。
- **真实网络、netem、换网、M2/M4、CrossDesk 基线**——欠账（brief §5 第 6 行，3C 汇总）。
- **v1 控制器（`media/control.rs`）的任何改动**——v1 原样可选；它的三处已知开口（排空目标、首次发布、rebuild 回答）由 v2 按自己的规则解决，v1 不动。

---

## 文件结构

```
crates/
  yq-core/
    src/
      protocol/
        control.rs                    改（共享）：末尾追加 StreamReport(StreamReport) 变体 +
                                      pub struct StreamReport（6 个 u64 字段）+ Debug 一臂
        mod.rs                        改（共享，1 行）：pub use control::{…, StreamReport, …}
        frame.rs                      改：encode() 的 expect 换成 warn + 冻结长度断言保留
        input.rs                      改：read_bounded_frame 加 body 读上界参数；write_input/
                                      write_clipboard 的既有 warn 立场不动
      platform.rs                     改（共享，3A 独占）：追加 ScaleTier、EncoderCapabilities、
                                      Encoder::{rebuild_scaled, set_intra_refresh, capabilities}
                                      （全部带默认实现，既有条目零改动）
      input.rs                        改：run_input 的数据报读加停止观察与有界轮询
      media/
        mod.rs                        改（共享，2 行）：pub mod adapt; pub mod recovery;
        adapt.rs                      新：AdaptController、AdaptConfig/Report/Decision/AdaptView、
                                      全部常量（档位表、EWMA、重建预算…）
        recovery.rs                   新：Recovery（风暴回合检测，纯逻辑）
        send.rs                       改：SenderConfig.adapt → AdaptMode（+ From<bool>）、
                                      SenderConfig.intra_refresh: bool、AdaptMode 的 v2 接线、
                                      重建请求槽带 ScaleTier 与回答回流、恢复回合驱动、
                                      P 帧扣压、SenderSnapshot.adapt_view
        recv.rs                       改：读任务逐段读 + holed/starved 分类、completed_bytes、
                                      请求退避、StreamReport 构建与发送、冻结计量的静止门
      testutil.rs                     不改（trait 新方法都有默认实现，FakeEncoder 原样）
      tests/
        protocol_snapshots.rs         改（共享）：stream_report_v1.bin 一例
        protocol_compat.rs            改（共享）：StreamReport 往返 + 前缀跳过两条
        parse_fuzz.rs                 改（共享）：StreamReport 进 decode_control 的诚实消息清单
        receiver_pipeline.rs          改：退避、holed/starved、StreamReport、静止画面共 ~8 条
        adapt_sim.rs                  新：v2 的模型链路仿真 ~12 条
        adapt_v2.rs                   新：v2 接线的进程内损伤链路测试 ~6 条
        recovery.rs                   新：恢复模式与扣压的进程内测试 ~5 条
        adaptation.rs                 改（共享，机械）：SenderConfig 字面量随 AdaptMode 改 1 处
        input_stream.rs               改：帧体停滞与数据报收场两条
  yq-platform-windows/
    src/encoder.rs                    改：with_rate_control 构造时探测能力（IsSupported）、
                                      rebuild_scaled（缩放尺寸重建，源尺寸另记）、
                                      set_intra_refresh、capabilities 字段
    src/color.rs、src/media.rs        不改——bgra_to_nv12 本就按 dst_w×dst_h 缩放
                                      （color.rs:127-137, 188-199），缩放器已在原地
    tests/encoder_scale.rs            新（2 条 #[ignore] GPU 测试，欠账清单）
  yq-app-desktop/
    src/controlled.rs                 改（共享，机械 + Task 9 的钉测试）：全部 `SenderConfig`
                                      全字段字面量随类型变更各改 2 行（`adapt: AdaptMode::Off,`
                                      + `intra_refresh: false,`）——本道上两处：
                                      `controlled.rs:605`（`stream()`，`adapt: false` 在 610）与
                                      `controlled.rs:1545`（`switch_display`，`adapt: false` 在 1550）；
                                      第三处（连接流程）随计划 2A 的合入到来；文件测试模块"默认关"一条
    tests/ui_controller_flow.rs       改（共享，机械）：两处全字段字面量同改 2 行
                                      （2A 的测试文件，brief §4 3A 行之外——类型变更迫使构造点跟随）
                                      （本工作树尚无此文件——它随计划 2A 的合入到来；Task 5 在合入基线之后执行，届时此条成立）
  yq-bench/
    src/controlled.rs                 改（共享，机械 2 行）：`adapt: false,` → `adapt: AdaptMode::Off,`
                                      + 加 `intra_refresh: false,`（类型变更的编译修正，语义零变化；
                                      --adapt 的 v2 语义归 3C）
    src/weaknet.rs                    改（共享，机械 2 行）：`adapt: opts.adapt,` →
                                      `adapt: AdaptMode::from(opts.adapt),` + 加 `intra_refresh: false,`
                                      （true→V1 保持 --adapt 现状）
```

**共享文件逐行清单**（brief §4 的 additive 规则）：

1. `protocol/control.rs`：追加 `pub struct StreamReport`（约 20 行含文档）、`StreamReport(StreamReport)` 变体 1 行、`Debug` match 1 臂（2 行）。3B/3C 在此文件再无追加。
2. `protocol/mod.rs`：`pub use control::{…}` 列表加 `StreamReport` 一词。
3. `platform.rs`：文件末尾（`Clipboard` 的 impl 之后、`#[cfg(test)]` 之前）追加 `ScaleTier`（约 35 行）、`EncoderCapabilities`（约 15 行）、trait 内 3 个默认方法（约 40 行含文档）。既有 trait 方法与 impl 块零改动。
4. `media/mod.rs`：`pub mod adapt;`、`pub mod recovery;` 两行（字母序插入）。
5. `yq-app-desktop/src/controlled.rs` 与 `yq-app-desktop/tests/ui_controller_flow.rs`：本道上 `controlled.rs` 有两处 `SenderConfig` **全字段字面量**——`controlled.rs:605`（`stream()`，`adapt: false` 在 610）与 `controlled.rs:1545`（`switch_display`，`adapt: false` 在 1550）；第三处（连接流程）随计划 2A 的合入到来，`ui_controller_flow.rs` 的两处同随它到来（本工作树尚无此文件——它随计划 2A 的合入到来；Task 5 在合入基线之后执行，届时此条成立）——`AdaptMode` 字段类型 + 新字段 `intra_refresh` 使每一处都编译不过（`adapt: false` 的类型错 + 缺字段的 E0063），每处同改 2 行（`adapt: AdaptMode::Off,` + `intra_refresh: false,`）；`controlled.rs` 文件测试模块的"默认关"断言测试仍归 Task 9。
6. `yq-bench` 的两处全字段字面量（`controlled.rs:423`、`weaknet.rs:607`）各改 2 行（见上）。`--adapt` 的行为映射 `bool→AdaptMode` 由 `From<bool>` 固定（true→V1、false→Off），`--adapt v2` 的旗标解析是 3C 的事。此项偏离了"yq-bench 归 3C"（及 `ui_controller_flow.rs` 不在所有权表任何一行）的所有权规则，理由是门禁第 2 步对四个产品 crate 带 `--all-targets` 跑 clippy——workspace 必须从 Task 5 的提交起就保持编译；改动只限字面量行。
7. `tests/protocol_snapshots.rs`、`tests/protocol_compat.rs`、`tests/parse_fuzz.rs`：3A 各加自己的消息与测试；`StreamReport` 的快照由 3A 祝福一次（`YQ_BLESS=1` 恰好一次）。

## 并行分组

任务按执行顺序编号，从头做下来就是对的。三条 lane 可以并行开独立工作树（都从同一基线切出）：

- **编码器 lane**：Task 1（只碰 `platform.rs`、`yq-platform-windows/src/encoder.rs`、新测试文件）。
- **协议 lane**：Task 2 → Task 3（Task 2 只碰 `protocol/` 与三个共享测试文件；Task 3 只碰 `media/recv.rs`、`tests/receiver_pipeline.rs`）。
- **v2 纯逻辑 lane**：Task 4（`media/adapt.rs`、`media/mod.rs` 一行、`tests/adapt_sim.rs`——与其他 lane 无共同文件，可并行）。

汇合点（串行）：

- **Task 5**（需要 Task 1 的 `ScaleTier`、Task 2 的 `StreamReport`、Task 4 的 `AdaptController`；碰 `media/send.rs`、`tests/adaptation.rs`、`tests/adapt_v2.rs`、bench 两文件与应用侧全部 `SenderConfig` 字面量的机械修正——`controlled.rs`、`ui_controller_flow.rs`）。
- Task 6（需要 5；碰 `media/send.rs` 与 `tests/adapt_v2.rs` 的续篇——与 7 串行）。
- Task 7（需要 3 的 `StreamReport` 与 5 的模式接线；碰 `media/send.rs`、`media/recv.rs`、`media/recovery.rs`、`media/mod.rs` 一行）。
- Task 8（只碰 `protocol/{control,frame,input}.rs`、`src/input.rs`、`tests/input_stream.rs`——与 Task 6/7 的文件不相交，可在 6/7 的 lane 上并行开第二个工作树）。
- Task 9 最后（碰 `yq-app-desktop/src/controlled.rs`，并做收尾清单）。

同一文件的先后序（合入顺序即此序）：`protocol/control.rs` 只被 Task 2 改（Task 8 只换 `write_control` 的 expect 写法，不动变体）；`media/send.rs` 被 Task 5 → 6 → 7 先后改；`media/recv.rs` 被 Task 3 → 7 先后改；`media/mod.rs` 被 Task 4 → 7 各加一行；`tests/adapt_v2.rs` 被 Task 5 → 6 先后改；`yq-app-desktop/src/controlled.rs` 被 Task 5（字面量）→ Task 9（断言测试）先后改；`ui_controller_flow.rs` 与 `platform.rs` 各只被一个任务改（Task 5、Task 1）。

### 测试约定

- 单元测试在模块内（`adapt.rs`、`recovery.rs`、`platform.rs`、`encoder.rs` 的纯逻辑部分），集成测试在 `crates/yq-core/tests/`；`yq-core` 的测试不带 `--features`（dev-dependency 已带 `testutil`），clippy 另加 `--features testutil` 一遍。
- 上损伤链路的测试用 `testutil::connected_pair_on(profile)`（种子固定）；需要手动喂控制消息的场景（旧接收端、延迟确认）不起 `run_receiver`，而是按 `tests/common/mod.rs` 的既有写法手动写控制流。
- 起管线的测试全部 `tokio::time::timeout` 包住整段运行（外界 60 s），`--no-fail-fast`。
- 与机器快慢有关的数字断言写在 `#[cfg(not(debug_assertions))]` 下（`adaptation.rs:291-318` 的"机器降质签名 + 单独重跑"口径沿用）；`#[ignore]` 的测试在文档注释写"需要什么、证明什么"。
- 每个 task 收尾：`cargo fmt --all -- --check`；`cargo clippy -p <碰过的产品 crate> --all-targets -- -D warnings`（`yq-core` 另加 `--features testutil` 一遍）；`cargo test -p <碰过的 crate>`；一次 commit（`type(scope): lowercase sentence`，英文）。

---

### Task 1: 编码器的参数化重建、能力上报与渐进刷新杠杆

`Encoder` 的三个新增能力全部带默认实现，所以 `FakeEncoder`、`MinimalEncoder` 和既有测试编码器零改动：默认回答"不缩放重建、不跟码率、不提供渐进刷新"，v2 与恢复模式据此自动退化为"只动码率"。Windows 实现把三件事做实：缩放重建在缩放后的尺寸上重开 MFT（NV12 池与 `bgra_to_nv12` 的目标矩形随尺寸走——`color.rs:127-137` 本就按 `dst_w×dst_h` 缩放，无需改动）；能力在构造时读一次；渐进刷新走 `SetValue`，写失败按"不支持"降级（facts §7 的实用准则）。

**Files:**
- Modify: `crates/yq-core/src/platform.rs`（`Clipboard` 相关 impl 之后追加）
- Modify: `crates/yq-platform-windows/src/encoder.rs`（`with_rate_control`、`impl Encoder for MfEncoder`、结构体字段）
- Create: `crates/yq-platform-windows/tests/encoder_scale.rs`

**Interfaces:**
- Consumes: `PlatformError`、`RateControl`（platform.rs:105-116）；`MfEncoder::with_rate_control(gpu, codec, width, height, bitrate_kbps, gop, rate_control)`（encoder.rs:371-379，已按任意 w/h 构造）；`ColorConverter::bgra_to_nv12(context, src, dst, dst_w, dst_h)`（color.rs:127-137）；`codec_set_ui4`/`codec_set_bool`（encoder.rs 内既有帮助函数）；`windows::Win32::Media::MediaFoundation::{ICodecAPI::IsSupported, CODECAPI_AVEncVideoGradualIntraRefresh}`（GUID {8f347dee-cb0d-49ba-b462-db6927ee2101}，windows-0.101.0 的 `Win32/Media/MediaFoundation/mod.rs:2734`；`IsSupported` 的真实签名是 `pub unsafe fn IsSupported(&self, api: *const GUID) -> windows_core::Result<()>`——`&GUID` 隐式强转为 `*const GUID` 传用；Ok 即声称支持。0.101 没有 `IsSupportedForSet`）。
- Produces（`yq_core::platform`）:

```rust
/// 输出缩放档（设计 7.4：原始、0.85、0.66、0.5）。v2 的分辨率档位与
/// rebuild_scaled 共用这一个类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleTier { #[default] Full, S85, S66, S50 }
impl ScaleTier {
    /// 1.0、0.85、0.66、0.5。
    pub fn factor(self) -> f32;
    /// 缩放后的 (width, height)：`floor(w × factor) 向下取偶`，各钳到 ≥ 2
    /// （4:2:0 要求偶数尺寸；floor 到偶保证同档结果确定、连续重建不漂移）。
    pub fn scaled(self, width: u16, height: u16) -> (u16, u16);
}

/// 构造时读一次的编码器能力声明（只是声明：`intra_refresh` 是编码器的
/// IsSupported 回答，是否真有效果归欠账清单）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EncoderCapabilities {
    /// `set_bitrate_kbps` 的请求会被真的跟随。
    pub bitrate_honoured: bool,
    /// `rebuild_scaled` 在非 Full 档上也成立。
    pub scaled_rebuild: bool,
    /// 编码器声称提供渐进刷新。
    pub intra_refresh: bool,
}

// trait Encoder 内追加（均带默认实现）：
/// 参数化重建：在 `scale` 缩放后的尺寸上以 `bitrate_kbps` 重开编码器；
/// 下一帧是关键帧（继承 rebuild_at 的契约）。默认：Full 委托 rebuild_at，
/// 其余档 Unsupported。
fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError>;
/// 渐进刷新：`Some(period)` 按每 `period` 帧刷完整幅的周期开启，`None` 关闭。
/// Ok(true) = 已接受；Ok(false) = 编码器不提供或拒绝（降级，不报错）。
fn set_intra_refresh(&mut self, period: Option<u32>) -> Result<bool, PlatformError> { Ok(false) }
/// 构造时读一次的能力声明；默认全 false。
fn capabilities(&self) -> EncoderCapabilities { EncoderCapabilities::default() }
```

- Produces（`yq_platform_windows::encoder`）：`MfEncoder` 实现 `rebuild_scaled`（记录 `source_width/source_height`——缩放一律从最初协商尺寸算，连续缩放不叠乘）、`set_intra_refresh`、`capabilities`；`MfEncoder` 私有字段加 `caps: EncoderCapabilities`、`intra_refresh_period: Option<u32>`。

- [ ] **Step 1: 写失败的测试**（`platform.rs` 的 `#[cfg(test)]` 内）：
  - `scaled_sizes_floor_to_even_and_clamp_at_two`：`(1920,1080)` 在四档上分别得 `(1920,1080)`、`(1632,918)`、`(1266,712)`、`(960,540)`；`(3,3)` @ S50 → `(2,2)`。
  - `the_default_encoder_claims_nothing_and_refuses_scaled_rebuilds`：`MinimalEncoder`（platform.rs:299，`#[cfg(test)]` 模块内）的 `capabilities()` 全 false；`rebuild_scaled(2000, ScaleTier::S85)` 是 `Unsupported`；`set_intra_refresh(Some(60))` 是 `Ok(false)`。
  - `a_full_scale_rebuild_delegates_to_rebuild_at`：一个只覆写 `rebuild_at` 的测试编码器，`rebuild_scaled(k, Full)` 记到它头上。
- [ ] **Step 2: 跑红**：`cargo test -p yq-core --lib platform` 报类型不存在。
- [ ] **Step 3: 实现** `platform.rs` 的三个类型与方法（按上述签名；`ScaleTier::scaled` 的算术见测试值）。
- [ ] **Step 4: 跑绿**：`cargo test -p yq-core --lib platform`。
- [ ] **Step 5: 写 Windows 实现与 GPU 测试**（`encoder.rs` + 新 `tests/encoder_scale.rs`）：
  - `with_rate_control` 构造流末尾读能力：`caps = EncoderCapabilities { bitrate_honoured: false /*实测：SetValue 被接受但不生效（encoder.rs:1073-1087 的文档）*/, scaled_rebuild: true, intra_refresh: codec_api.as_ref().map_or(false, |api| unsafe { api.IsSupported(&CODECAPI_AVEncVideoGradualIntraRefresh).is_ok() }) }`；结构体加 `caps`、`source_width/source_height`（首次构造的 w/h）、`intra_refresh_period`。
  - `rebuild_scaled`：`let (w, h) = scale.scaled(self.source_width, self.source_height);` 然后 `Self::with_rate_control(&self.gpu, self.codec, w, h, bitrate_kbps, self.gop, self.rate_control)`，`*self = rebuilt; self.force_next_keyframe = true;`（与 rebuild_at 同一收尾，encoder.rs:1114-1127 的形状）。
  - `set_intra_refresh`：`codec_set_ui4_checked(api, &CODECAPI_AVEncVideoGradualIntraRefresh, period.unwrap_or(0), "gradual intra refresh")`；`Ok(())` → 记下 period、回 `Ok(true)`；`Err` → warn 一次、回 `Ok(false)`（声称与实测不符的降级，facts §7）。
  - `tests/encoder_scale.rs` 两条 `#[ignore = "需要桌面会话和显卡；证明缩放重建的尺寸契约与渐进刷新的真实效果"]`：
    - `a_scaled_rebuild_produces_a_keyframe_at_the_scaled_size`：1920×1080 构造 → `rebuild_scaled(2000, ScaleTier::S50)` → 编一帧：`EncodedBytes.width == 960 && height == 540 && keyframe`。
    - `intra_refresh_claims_and_sets_without_failing`：打印 `capabilities()`，`set_intra_refresh(Some(60))` 后连编 30 帧不报错、记录逐帧字节数（效果判读归欠账清单）。
- [ ] **Step 6: 跑绿 + 门禁**：`cargo test -p yq-core --lib`、`cargo test -p yq-platform-windows`（ignore 的不跑）、两 crate 的 clippy 与 fmt。
- [ ] **Step 7: Commit**：`feat(core,platform): the encoder's scaled rebuild, capabilities and the intra-refresh lever`。

### Task 2: `StreamReport` 上线

一个变体、一个结构体、一次祝福。计数全部是会话累计值：丢一份或多份报告只损失时间分辨率，不损失正确性（v2 的容量按差值读）。`fec_recovered`/`parity_bytes` 按定义恒 0，3B 填充。

**Files:**
- Modify: `crates/yq-core/src/protocol/control.rs`、`crates/yq-core/src/protocol/mod.rs`（1 行）
- Modify（共享）: `crates/yq-core/tests/protocol_snapshots.rs`、`crates/yq-core/tests/protocol_compat.rs`、`crates/yq-core/tests/parse_fuzz.rs`

**Interfaces:**
- Consumes: `wire::{encode, decode}` 与 `CONTROL_MAX_LEN` 的既有纪律（`ControlReadError`（control.rs:386-398）、`decode_control`（418-431）、`read_control`（438-448）零改动）；手写 `Debug` impl（control.rs:230-384）。
- Produces（`yq_core::protocol`，经 mod.rs re-export）:

```rust
/// 接收端随每份 ReceiverReport 发送的流级账目；全部是会话开始以来的累计值，
/// 丢一份报告不损失正确性。3B 的 FEC 落地前 fec_recovered/parity_bytes 恒 0。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamReport {
    /// 完整收齐的帧的载荷字节合计（容量读数的来源；不含呈现与否）。
    pub completed_bytes: u64,
    /// 在截止点被弃、且至少一半字节已可读的帧数（丢包形状：洞）。
    pub late_holed: u64,
    /// 在截止点被弃、且不足一半字节可读的帧数（容量形状：饥饿）。
    pub late_starved: u64,
    /// 最新解码成功的关键帧的 seq。
    pub last_keyframe_seq: u64,
    /// 靠奇偶校验补全的帧数（计划 3B 填充；此前恒 0）。
    pub fec_recovered: u64,
    /// 收到的奇偶校验 shard 字节（计划 3B 填充；此前恒 0）。
    pub parity_bytes: u64,
}

// ControlMessage 末尾追加（排在当时的末尾变体之后——本道上现在是 `FileOpResult`（线上序号 28），`StreamReport` 成为第 30 个变体、线上序号 29；合入带着计划 2A 的基线之后，末尾变体是 `PasswordProof`（线上序号 30），`StreamReport` 的线上序号随之变为 31、它的快照重出一次（R-3A-1））：
/// 接收端的流级账目，与每份 ReceiverReport 同拍发送。旧对端按 Unknown 跳过。
StreamReport(StreamReport),
```

- `Debug` impl 补一臂：`Self::StreamReport(report) => f.debug_tuple("StreamReport").field(report).finish(),`（无密，照 derive 形状）。

- [ ] **Step 1: 写失败的测试**：
  - `tests/protocol_compat.rs`：`a_stream_report_round_trips`（`encode_control` → `decode_control` 恒等，六个字段非零值）；`a_decoder_that_knows_everything_but_the_stream_report_skips_it`（把文件里既有的 `PrefixOnlyControl` 前缀枚举扩到当时的末尾变体为止（本道上是 `FileOpResult`，含计划 2B 的十个文件变体，线上 19–28）——即"3A 之前的完整变体集"，喂一帧 `StreamReport` → `Err(ControlReadError::Unknown)`）。
  - `tests/parse_fuzz.rs`：`decode_control` 的诚实消息清单（与 `ReceiverReport` 同一处）加一个 `ControlMessage::StreamReport(StreamReport { … 非零值 … })` 案例，随既有变异规则跑。
  - `tests/protocol_snapshots.rs`：cases 数组加 `("stream_report_v1.bin", ControlMessage::StreamReport(StreamReport { completed_bytes: 1_234_567, late_holed: 3, late_starved: 11, last_keyframe_seq: 900, fec_recovered: 0, parity_bytes: 0 }))`。cases 是定长数组 `[(&str, ControlMessage); 24]`（约 :61），加这一例时数组长度要一起改。
- [ ] **Step 2: 跑红**：`cargo test -p yq-core --test protocol_compat` 编译失败（变体不存在）。
- [ ] **Step 3: 实现**：`control.rs` 的 struct + 变体 + Debug 臂；`mod.rs` 的 re-export 加 `StreamReport`。
- [ ] **Step 4: 跑绿 + 祝福一次**：`YQ_BLESS=1 cargo test -p yq-core --test protocol_snapshots` 一次（新文件 `tests/snapshots/stream_report_v1.bin` 出现，提交信息里报出）；随后不带 env 的 `cargo test -p yq-core --test protocol_snapshots --test protocol_compat --test parse_fuzz` 全绿。此后不再跑 `YQ_BLESS=1`。
- [ ] **Step 5: 门禁 + Commit**：`cargo fmt --all -- --check`、clippy `-p yq-core`；`feat(core): the StreamReport control message on the wire`。

### Task 3: 接收端纪律：holed/starved、请求退避、随报告发送 `StreamReport`

三件事都在 `media/recv.rs`。读任务不再调用 `FrameStream::read_payload`（那是 `transport/controller.rs` 的函数，本计划不动它），而是用自己的逐段读循环——`FrameStream` 的 `recv: RecvStream` 是公开字段，iroh 的 `RecvStream::read(&mut buf)`（facts §4）按块吐字节，超截止时已读字节数就在手里。请求退避是报告任务的又一个局部变量；`StreamReport` 在报告任务里随 `ReceiverReport` 同拍构建、同拍发送。

**Files:**
- Modify: `crates/yq-core/src/media/recv.rs`
- Modify: `crates/yq-core/tests/receiver_pipeline.rs`

**Interfaces:**
- Consumes: `FrameStream { header, recv }`（transport/controller.rs:1302-1305，公开字段）；`MAX_PAYLOAD_LEN`（`crate::transport::controller::MAX_PAYLOAD_LEN`，controller.rs:82 的 pub const 定义，recv.rs 直接 use 该路径）；`StreamReport`/`ControlMessage`（Task 2）；`KEYFRAME_REQUEST_FLOOR`/`KEYFRAME_RETRY`（recv.rs:116,120）；`LatestSlot`、`break_sync`/`resync`/`awaiting`（recv.rs:305-393）。
- Produces（`media/recv.rs` 内）:

```rust
/// 无回音的关键帧请求的重试间隔上界（200 → 400 → 800 → 封顶 1600 ms）。
/// 链路载不动一条关键帧时每条请求都是一帧全尺寸的浪费，倍增把浪费压住；
/// 关键帧一解码立即回 KEYFRAME_RETRY（测试钉住这条回头路）。
const KEYFRAME_RETRY_MAX: Duration = Duration::from_millis(1600);

// Pipeline 新增计数器（AtomicU64）：
//   completed_bytes —— 完整收齐的帧的 payload_len 合计（read_task 成功臂累加）
//   late_holed、late_starved —— 截止弃帧的两类

// read_task 改造：MAX_PAYLOAD_LEN 预检（照 controller.rs:1315-1320 的第二道防线）
// 后分配 payload；逐段 recv.read(&mut buf) 累计 read_bytes 到 deadline
// （timeout_at）；结束时的映射与今天 read_payload 逐分支一致：
//   完整 → Ok：completed_bytes += payload_len，进 complete 槽（evicted → break_sync，照旧）
//   超截止 → recv.stop(0)、late += 1、break_sync(seq-1)，
//            并按 read_bytes 分类：read_bytes * 2 >= payload_len → late_holed += 1，
//            否则 → late_starved += 1
//   Reset/Closed/Read → 照今天的分支（只记日志/计数）

// report_task 的局部变量加 retry_interval: Duration（初值 KEYFRAME_RETRY），
// request_keyframes 的签名加 &mut Duration：
//   state == SYNCED（关键帧已解码）→ *retry_interval = KEYFRAME_RETRY; return
//   state == NO_BREAK → return（照旧）
//   since < *retry_interval → return——无论断点是否换新（brief §3.1："a new
//     breakpoint does not shorten it"；那条间隔是上一场失败教出来的）
//   发送成功后：*retry_interval 翻倍封顶 KEYFRAME_RETRY_MAX（按请求次数翻倍，
//     不区分断点新旧——断点连续前进的慢链路上，只有按次翻倍能把间隔真正抬起来）
//   KEYFRAME_REQUEST_FLOOR 仍是任意两条请求的硬下限：间隔自 200 ms 起只增不缩，
//     floor 被天然满足；既有测试里对 floor 的断言不动

// report_task 每拍（与 ReceiverReport 同一处）构建并发送：
//   ControlMessage::StreamReport(StreamReport {
//       completed_bytes, late_holed, late_starved,
//       last_keyframe_seq: pipeline.last_decoded_keyframe_seq（解码线程在关键帧
//         成功臂存入的新 AtomicU64）,
//       fec_recovered: 0, parity_bytes: 0 })
```

- 测试读的量：`ReceiverSnapshot` 不改（退避间隔与 holed/starved 经计数器断言：`report.late` 照旧，holed/starved 的快照字段本计划不加——3B 的 bench 才要它们进报告，快照加字段是 Task 3 自己的 `#[cfg(test)]` 断言经 `pipeline` 无法触达，故经控制流断言：测试在控制器侧读收到的 `StreamReport`）。

- [ ] **Step 1: 写失败的测试**（`tests/receiver_pipeline.rs`，文件是中文注释，跟随）：
  - `unanswered_requests_back_off_doubling_to_the_cap`：对端只发 P 帧让接收端一直等待；采样 `keyframe_requests`：前 2.5 秒内 ≤ 4 次、到 6 秒时 ≤ 6 次（间隔已到 1600 ms；宽松界，debug 也成立）。
  - `a_keyframe_decoding_resets_the_backoff`：等待并退避至少一次（≥ 400 ms 间隔出现）后送来一条关键帧；再制造新断点，断言 200 ms 内又有新请求。
  - `a_new_breakpoint_does_not_shorten_the_interval`：退避到 1600 ms 后断点前进，下一条请求距上一条仍 ≥ 1600 ms。
  - `a_half_readable_frame_is_holed_and_a_stalled_one_is_starved`：手写两条流（照 `send` 帮助函数的形状）：一条写完头 + 一半载荷后停住，另一条只写头 + 不足一半——截止后控制器侧收到的 `StreamReport` 里 `late_holed == 1 && late_starved == 1`。
  - `the_stream_report_rides_with_every_receiver_report`：完整收一条帧后，控制器侧的下一拍控制消息序列里有 `StreamReport { completed_bytes == 载荷长, last_keyframe_seq == 该关键帧 seq }`，且下一拍仍是累计值（不归零）。
- [ ] **Step 2: 跑红**：`cargo test -p yq-core --test receiver_pipeline` 新测试编译失败/断言失败。
- [ ] **Step 3: 实现** `recv.rs`（按上述 Interfaces：读循环、计数器、退避、StreamReport 构建）。
- [ ] **Step 4: 跑绿**：`cargo test -p yq-core --test receiver_pipeline`（全部既有测试也要绿——`requests_wait_for_the_floor_and_then_ask_for_the_newest_point`、`a_waiting_receiver_asks_again_until_a_keyframe_arrives` 等钉住的既有节奏不得回归）。
- [ ] **Step 5: 门禁 + Commit**：`feat(core): receiver discipline — request backoff, holed/starved, StreamReport`。

### Task 4: 自适应 v2 控制器（纯逻辑）与链路仿真

v2 的全部判断在这一个模块里，不碰线程、不碰设备；`media/control.rs`（v1）零改动。控制律的骨架：**容量**是接收端每秒完成的字节量的 EWMA（三份报告后才发布——结果文档 六.5 的首次发布保护）；**目标** = `CAPACITY_MARGIN × (容量 − 奇偶校验字节率)`；**杠杆**是 `set_bitrate_kbps`（跟的编码器永不重建），不跟且构造码率 > 1.25 × 目标时才 `rebuild_scaled`（预算：2 秒一次、10 秒四次；任何重建回答——成或拒——之后 5 秒不再问，结果文档 六.5 的 rebuild_ok）；**起步**按档位表（8000@30fps → 16000@60 → 32000@60 → 64000@60 → 构造码率@不限），每档干净保持 2 秒才爬（设计 7.4"稳定 2 秒后才升"），爬失败退一档、等待翻倍（2/4/8 s 封顶）；**下砍**的过载证据是积压（v1 的 spell 规则：4 帧连续 2 步）或 `late_starved` 在涨，第一刀至多减半、其后跟随容量，排空目标 min(0.5 s, 6 帧)；帧率上限只在目标 < 2000 kbps 时降到 30；分辨率档位只在目标 < 1200/800/500 kbps 时逐级生效（经重建，见 Task 6）。没有 `StreamReport` 的旧接收端 = 没有容量读数：下砍退化为按半砍。

**Files:**
- Create: `crates/yq-core/src/media/adapt.rs`
- Modify: `crates/yq-core/src/media/mod.rs`（`pub mod adapt;` 1 行）
- Create: `crates/yq-core/tests/adapt_sim.rs`

**Interfaces:**
- Consumes: `platform::ScaleTier`（Task 1）。只有 `std`。
- Produces（`yq_core::media::adapt`）:

```rust
/// 一份报告间隔里发送端知道的事。累计计数经差值读；Starved/StreamReport
/// 缺席（旧对端）时对应字段保持不变，控制律按"没有这块证据"退化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub now_ns: u64,
    pub written: u64,          // 写出帧数（累计）
    pub written_bytes: u64,    // 写出字节（累计）
    pub received: u64,         // ReceiverReport.received（累计）
    pub completed_bytes: u64,  // StreamReport.completed_bytes（累计；旧对端不动）
    pub late_starved: u64,     // StreamReport.late_starved（累计；旧对端不动）
    pub parity_bytes: u64,     // StreamReport.parity_bytes（累计；3B 前恒 0）
    pub keyframe_requests: u64,
    pub rtt_ns: u64,
    pub source_fps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdaptConfig {
    /// 构造码率：起步档的基础，也是目标的（软）上限。
    pub bitrate_kbps: u32,
    /// 编码器是否提供缩放重建（`capabilities().scaled_rebuild`）：
    /// false 时 v2 的缩放档位不启用（Decision.scale 恒 Full）。
    pub scaled_rebuild: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// 本步要问的码率（kbps）。
    pub bitrate_kbps: u32,
    /// 帧率上限；0 = 不限。
    pub fps_cap: u32,
    /// 本步要重建（rebuild_scaled）。
    pub rebuild: bool,
    /// 本步的输出缩放档。
    pub scale: ScaleTier,
}

/// 快照与基准读的视图；Default = 自适应关着时的那一份。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AdaptView {
    pub tier: u32,            // 档位表下标
    pub bitrate_kbps: u32,
    pub fps_cap: u32,
    pub scale: ScaleTier,
    pub capacity_kbps: u32,   // 最近一次发布的容量读数；0 = 未发布
    pub queue_frames: f32,
    pub cuts: u32,
    pub climbs: u32,
    pub rebuilds: u32,
    pub episodes: u32,        // 经 recovery_cut 进入的恢复次数
}

pub struct AdaptController { /* 全部常量与状态见模块文档 */ }
impl AdaptController {
    pub fn new(cfg: AdaptConfig) -> Self;
    /// 编码器对最近一次 rebuild 的回答（成/拒都要）：之后 5 秒不再问。
    pub fn on_encoder_answer(&mut self, now_ns: u64, done: bool);
    /// 恢复回合的一次性半目标砍：绕过重建预算与档位等待，立即生效。
    pub fn recovery_cut(&mut self, now_ns: u64, target_kbps: u32);
    pub fn step(&mut self, report: &Report) -> Decision;
    pub fn decision_now(&self) -> Decision;
    pub fn view(&self) -> AdaptView;
}
```

- **常量**（全部文件开头、各带一行理由；`【我的决定，阈值未测】` 标记的进欠账清单）：

```rust
const CAPACITY_MARGIN: f32 = 0.9;          // 与 v1 同：留一成在手
const CAPACITY_EWMA_ALPHA: f32 = 0.2;      // 每 ~100 ms 一份报告；平均年龄 ≈ 0.4 s ≈「约半秒」
const FIRST_PUBLISH_REPORTS: u32 = 3;      // 三份报告后才发布容量（结果文档 六.5）
const REBUILD_ABOVE_RATIO: f32 = 1.25;     // 构造码率 > 1.25×目标才值得一次 ~100 ms 的重建
const REBUILD_SPACING_NS: u64 = 2_000_000_000;
const REBUILD_WINDOW_NS: u64 = 10_000_000_000;
const REBUILD_WINDOW_MAX: u32 = 4;
const ANSWER_COOLDOWN_NS: u64 = 5_000_000_000; // 重建回答（成/拒）后的冷却（rebuild_ok）
const TIER_HOLD_NS: u64 = 2_000_000_000;   // 设计 7.4：稳定 2 秒后才升
const CLIMB_FAIL_WAIT_NS: u64 = 2_000_000_000; // 爬失败：2 → 4 → 8 s 封顶
const CLIMB_FAIL_WAIT_MAX_NS: u64 = 8_000_000_000;
/// 档位表：固定四档 + 顶部 (构造码率, 不限)。表中码率超过构造码率的档被丢弃
/// （保留 ≤ 上限的前缀）；构造码率低于 8000 时整表收缩为「(构造, 30) → (构造, 不限)」。
/// 起步档永远是表底 (8000, 30)（或收缩后的 (构造, 30)）——不是 brief §3.2 字面的
/// "starts at the constructed bitrate"：那张表自己的 16000/32000/64000 与这句矛盾，
/// 本计划按表读（notes §2.15 记档）。
const TIERS: [(u32, u32); 4] = [(8000, 30), (16000, 60), (32000, 60), (64000, 60)];
const QUEUE_HI_FRAMES: f32 = 4.0;          // v1 的 spell：4 帧连续 2 步
const CONFIRM_STEPS: u32 = 2;
const MIN_SPELL_NS: u64 = 200_000_000;
const MIN_STEP_NS: u64 = 50_000_000;       // 挤在一起的报告算一步
const MIN_RTT_NS: u64 = 20_000_000;        // 在途余量的 RTT 下限
const STARVED_GROWTH: u64 = 2;             // 一步内 starved ≥ +2 算"在涨"【我的决定，阈值未测】
const FIRST_CUT_KEEP: f32 = 0.5;           // 一场超载的第一刀至多减半（v1 同款）
const DRAIN_TIME_S: f32 = 0.5;             // 排空目标：min(0.5 s, 6 帧)——结果文档的第一个开口
const DRAIN_MAX_FRAMES: f32 = 6.0;
const FPS_CAP_BELOW_KBPS: u32 = 2000;      // 目标跌破 2000 才把帧率压到 30
const LOW_FPS_CAP: u32 = 30;
const MIN_TARGET_KBPS: u32 = 500;          // 一切下砍与恢复砍的地板
/// 分辨率档位（设计 7.4 的 0.85/0.66/0.5；切点【我的决定，阈值未测】）。
const SCALE_STEPS: [(u32, ScaleTier); 3] =
    [(1200, ScaleTier::S85), (800, ScaleTier::S66), (500, ScaleTier::S50)];
```

- **控制律要点**（模块文档同文）：容量只在过了 `FIRST_PUBLISH_REPORTS` 后发布；目标只被下砍时更新、爬档/干净时跟随档位表的码率；过载 =（积压 spell）或（starved 在涨且已见过 StreamReport）；砍的落点 `max(MIN_TARGET_KBPS, margin × (容量 − 奇偶率) − 积压/排空时间)`，第一刀钳在现值的一半之上；帧率上限只随 `FPS_CAP_BELOW_KBPS` 动；缩放档取 `SCALE_STEPS` 里**夹 `MIN_TARGET_KBPS` 地板之前**的目标跌破的最大一档——地板只夹码率落点，不参与缩放判定（容量 ~400 kbps 时码率地板 500、缩放档仍到 S50）；`scaled_rebuild == false` 时缩放档恒 Full；**码率档变即 `Decision { rebuild: true, … }`，纯帧率的档变（同码率、cap 变）不重建**——重建约 100 ms 外加一条关键帧，只付给编码器真的要换产出的那几步；重建要同时满足"构造码率 > 1.25 × 目标"或"码率档/缩放档变了"、预算（2 s/10 s 四次）、回答冷却（5 s）；爬升只在过载证据缺席且本档干净满 `TIER_HOLD_NS` 后走一档，失败退回并翻倍等待。

- [ ] **Step 1: 写失败的测试**（`tests/adapt_sim.rs`，模型链路照 `tests/control_sim.rs` 的形状：源、帧大小、周期关键帧、容量、单程延迟、100 ms 报告拍；链路按"整帧写完才算 completed"记账，装不下的帧按已写字节分 holed/starved）：
  - `the_start_tier_holds_then_climbs_when_clean`：20 Mbit 干净链路、`AdaptConfig { bitrate_kbps: 32000, … }`（抬高上限以练整张档位表）：起步 (8000, 30)；约 2 秒后爬到 (16000, 60)（这次爬升是一次 rebuild），最终落在 (32000, 不限)；决策码率永不超构造码率。
  - `a_clean_link_at_the_default_ceiling_climbs_exactly_once`：构造 8000：起步 (8000,30) → 唯一的爬升是 (8000, 不限)；这是纯帧率档变——cap 30 → 0 恰一次而 **rebuilds == 0**（不花 100 ms 的编码停顿）；之后 decisions 全部稳定。
  - `a_half_rate_link_is_followed_down_in_bitrate_not_frames`：4 Mbit：目标落到 margin × 容量 ± 25% 且 ≥ 1500；fps_cap 保持 0；最坏积压 ≤ 12 帧；rebuilds ≥ 1 且 ≤ 预算。
  - `starvation_growth_cuts_without_a_backlog`：链路整帧丢弃（starved）但积压不涨：照样出现下砍。
  - `the_first_cut_halves_at_most_and_the_floor_is_500`：任何一场超载的第一刀 ≥ 现值一半；目标永不低于 500。
  - `below_1200_the_scale_tiers_engage_in_order`：容量逐级下压 1500 → 1100 → 700 → 400 kbps：scale 依次 Full → S85 → S66 → S50；每次档变都是一次 rebuild。
  - `a_very_slow_link_tiers_to_half_and_30fps`：容量 ~400 kbps：scale S50 且 fps_cap == 30（< 2000 kbps；缩放判定读的是夹 `MIN_TARGET_KBPS` 地板**之前**的目标 360 kbps < 500 → S50，码率落点仍夹在 500——地板若参与缩放判定这条永远到不了 S50）。
  - `an_encoder_without_scaled_rebuild_never_tiers`：`AdaptConfig { scaled_rebuild: false, … }`、容量逐级压到 ~400 kbps：scale 恒 Full（配置关掉缩放，档位不启用），码率与帧率照常砍到地板。
  - `a_refused_rebuild_stops_asking_for_five_seconds`：`on_encoder_answer(now, false)` 后 5 秒内 decisions 的 rebuild 全 false，码率目标继续下走。
  - `four_rebuilds_in_ten_seconds_are_the_budget`：反复制造档变：任取 10 秒窗，rebuild ≤ 4。
  - `no_oscillation_at_a_scale_boundary`：容量在 **1320–1345 kbps** 摆动 60 秒（目标 = 0.9 × 容量，在 1200 切点两侧 ±11 kbps 往复——切点必须真被跨过，测试才钉得住抖动）：scale 的翻转次数 ≤ 2。
  - `a_failed_climb_backs_off_and_doubles_the_wait`：`AdaptConfig { bitrate_kbps: 16000 }` 的 8 Mbit 链路（爬向 (16000, 60) 是一次码率爬升）：爬后链路装不下，一次过载把档退回 (8000, 30)；下次码率爬升距失败 ≥ 4 秒（等待翻倍）。
  - `an_old_receiver_without_stream_reports_falls_back_to_halving`：completed_bytes 恒 0：积压 spell 仍触发砍，落点按半砍。
  - `parity_bytes_are_subtracted_from_the_capacity`：completed_bytes 恒定而 parity_bytes 涨：目标按差值下降。
  - `a_bunched_report_reads_as_one_step`：50 ms 内两份报告：只算一步。
- [ ] **Step 2: 跑红**：`cargo test -p yq-core --test adapt_sim` 编译失败。
- [ ] **Step 3: 实现** `media/adapt.rs` + `media/mod.rs` 一行（模块文档把上面的控制律写成英文正文；每条常量带理由注释）。
- [ ] **Step 4: 跑绿**：`cargo test -p yq-core --test adapt_sim`（界是从 trace 读出再放宽的，`YQ_SIM_TRACE` 风格的 trace 开关照 control_sim.rs:precedent 可选加）；`cargo test -p yq-core --test control_sim` 确认 v1 的仿真不受影响。
- [ ] **Step 5: 门禁 + Commit**：`feat(core): the bitrate-first adaptation controller v2 (pure logic + sim)`。

### Task 5: v2 接进发送端：模式、容量、重建回答、下砍

`SenderConfig.adapt` 变三档模式（`From<bool>` 保既有调用点语义：true→V1）。adapt 任务按模式分派：V1 走今天的 `Controller`，V2 走 `AdaptController` 并多订一份控制广播读 `StreamReport`。编码线程的重建请求槽带上 `ScaleTier`，重建的回答（成/拒）写回 `Pipeline`，adapt 任务每步喂给控制器。快照加 `adapt_view`（v2 的视图；v1/off 照旧填 `control`）。本任务的测试先把"码率先行"在 4 Mbit 链路上立住；档位爬升与缩放档是 Task 6。

**Files:**
- Modify: `crates/yq-core/src/media/send.rs`
- Modify（共享，机械）: `crates/yq-core/tests/adaptation.rs`（1 处）、`crates/yq-bench/src/controlled.rs:415-425`、`crates/yq-bench/src/weaknet.rs:602-611`（各 2 行）、`crates/yq-app-desktop/src/controlled.rs`（三处全字段字面量，各 2 行）、`crates/yq-app-desktop/tests/ui_controller_flow.rs:378 与 :513`（两处，各 2 行）（本工作树尚无此文件——它随计划 2A 的合入到来；Task 5 在合入基线之后执行，届时此条成立）——完整清单与兜底 grep 见 Step 3
- Create: `crates/yq-core/tests/adapt_v2.rs`

**Interfaces:**
- Consumes: Task 4 的 `AdaptController/AdaptConfig/Report/Decision/AdaptView`；Task 2 的 `ControlMessage::StreamReport`；Task 1 的 `ScaleTier`；既有 `Controller/ControlConfig/ControlView`（media/control.rs）、`apply_encoder_requests`（send.rs:775-794）、`adapt_task`（send.rs:1063-1122）、`ReceiverReport`。
- Produces（`media/send.rs`）:

```rust
/// 自适应模式。Off（默认）= 今天的管线；V1 = 帧率先行的既有控制器；
/// V2 = 码率先行（media::adapt）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdaptMode { #[default] Off, V1, V2 }
impl From<bool> for AdaptMode { /* true → V1, false → Off */ }

// SenderConfig：
//   pub adapt: AdaptMode,        // 原 bool
//   pub intra_refresh: bool,     // Task 7 的杠杆开关；本任务先加字段，恒 false
// Default：adapt: AdaptMode::Off, intra_refresh: false，其余照旧。
// 警告条件：cfg.adapt != AdaptMode::Off && cfg.max_fps != 0（照 send.rs:363-368）。

// Pipeline：
//   rebuild_request: Mutex<Option<(u32, ScaleTier)>>   // 原 Mutex<Option<u32>>
//   rebuild_answer: Mutex<Option<bool>>                // 编码线程写、adapt 任务读
//   controller: Mutex<Option<Controllers>>             // enum Controllers { V1(Controller), V2(AdaptController) }
//   caps_scaled: AtomicBool   // 能力发布：run_sender 在 spawn encode_loop 之前读一次
//                             //   encoder.capabilities()（与 Task 7 的 caps_intra_refresh
//                             //   同一次读；局部值先于 pipeline 装入 Arc 使用）
// V2 构造（run_sender :408-414 的 then 块）：
//   AdaptConfig { bitrate_kbps: cfg.bitrate_kbps, scaled_rebuild: caps 局部读数.scaled_rebuild }
//   ——AdaptConfig.scaled_rebuild 的唯一来源就是这次读；不接线的 v2 档位永远到不了 S66/S50
// SenderSnapshot：
//   pub adapt_view: AdaptView    // v2 的视图；Default 恒 AdaptView::default()

// apply_encoder_requests（签名不变）：重建臂
//   encoder.rebuild_scaled(kbps, tier)；
//   Ok → force_key_from.fetch_min(seq)（照旧）且 *rebuild_answer = Some(true)
//   Err → warn（照旧）且 *rebuild_answer = Some(false)

// adapt_task（V2 臂）：既有的控制订阅（send.rs:1068 的 subscribe_control）的
//   match 加 StreamReport 臂——ReceiverReport → Report { received, … }，
//   StreamReport → Report { completed_bytes, late_starved, parity_bytes }
//   （两者都只更新缓存的累计值，step 在 ReceiverReport 的节拍上走）
//   每步：先取走 rebuild_answer 喂 on_encoder_answer；step(&report) 后——
//     set_fps_cap(decision.fps_cap)；bitrate 变了写 bitrate_request；
//     decision.rebuild == true → *rebuild_request = Some((decision.bitrate_kbps, decision.scale))
//   快照：adapt_view = controller.view()
```

- 测试读的量：`SenderSnapshot { adapt_view, stats, … }`、`ReceiverSnapshot`（decoder/presented）、测试编码器的请求账本。

- [ ] **Step 1: 写失败的测试**（`tests/adapt_v2.rs`；测试文件内定义 `PadsNotFollowsEncoder`——照 `tests/adaptation.rs:61-110` 的 `RecordingEncoder` 形状：`set_bitrate_kbps → Ok(false)`、`rebuild_scaled(kbps, tier) → Ok(())` 且记录 `(kbps, tier)`、下一帧 keyframe、tier ≠ Full 时帧的 width/height 报缩放值；`capabilities()` 可配置（默认 `scaled_rebuild: true` 供 Task 6 的缩放档测试，`intra_refresh` 可配置供 Task 7；一个 `scaled_rebuild: false` 的构造变体给"恒 Full"的钉子用）；链路助手照 `adaptation.rs:121-159` 的 `stream_on`）：
  - `v2_survives_a_half_rate_link`：`connected_pair_on(Profile::capped(4, 7))`，60 fps 源、每帧 33 KB、构造 8000：12 秒内 rebuilds ≥ 1 且首次 rebuild 的码率 ≤ 4000；release 断言：稳定窗后上屏占比 ≥ 0.9、最坏积压 ≤ 12。
  - `v2_on_a_clean_loopback_never_cuts`：干净对：cuts == 0 且 rebuilds == 0（到顶那一爬是纯帧率档变，不花重建；Task 6 会断言 cap 30 → 0 那一步）。
  - `the_rebuild_answer_reaches_the_controller`：`rebuild_scaled` 返回 `Err` 的编码器：10 秒内 rebuilds 尝试 ≤ 2（5 秒冷却生效），且码率目标仍在下降（砍不因被拒而停）。
  - `an_old_receiver_without_stream_reports_still_cuts`：不起 `run_receiver`，手动控制流只回 `ReceiverReport`（照 `tests/common/mod.rs` 的写法）：积压 spell 触发砍（adapt_view.cuts ≥ 1），落点按半砍。
  - `v1_keeps_its_existing_law`：`AdaptMode::V1` + 干净对：与 `adaptation.rs::a_clean_link_is_left_alone` 同断言（cuts/probes/rebuilds == 0）——模式枚举没改 v1 的行为。照抄它断言的测试要连同 `#[cfg(not(debug_assertions))]` 的门一起继承——原测试就在这门下（`tests/adaptation.rs:626`，门在 :624）。
  - `without_adapt_nothing_is_asked`：`AdaptMode::Off`：快照 `adapt_view` 为 Default、编码器零请求（`without_the_controller_nothing_is_asked_of_the_encoder` 的对偶）。
- [ ] **Step 2: 跑红**：`cargo test -p yq-core --test adapt_v2` 编译失败（AdaptMode 不存在）。
- [ ] **Step 3: 实现** `send.rs`（按上述 Interfaces）+ 全部受类型变更影响的构造点——先在合并基线上 `grep -rn "SenderConfig {" crates/` 清点一遍，凡不带 `..SenderConfig::default()` 的**全字段字面量**都要跟随（今天已知的全部）：
  - `crates/yq-core/tests/adaptation.rs:147` 的 `adapt,` 改 `adapt: AdaptMode::from(adapt),`；
  - `crates/yq-bench/src/controlled.rs:423` 的 `adapt: false,` 改 `adapt: AdaptMode::Off,`，其后加一行 `intra_refresh: false,`；
  - `crates/yq-bench/src/weaknet.rs:607` 的 `adapt: opts.adapt,` 改 `adapt: AdaptMode::from(opts.adapt),`，其后加一行 `intra_refresh: false,`；
  - `crates/yq-app-desktop/src/controlled.rs` 的全部 `SenderConfig` 字面量（本道上两处：`controlled.rs:605`（`stream()`，`adapt: false` 在 610）与 `controlled.rs:1545`（`switch_display`，`adapt: false` 在 1550）；第三处（连接流程）随计划 2A 的合入到来）各改 `adapt: AdaptMode::Off,` 并加 `intra_refresh: false,`；
  - `crates/yq-app-desktop/tests/ui_controller_flow.rs` 的两处字面量同改（此文件在 brief §4 3A 行之外，属"需要改动的共享文件"：类型变更迫使构造点跟随，改动只限这两行字面量）。

  应用侧的"默认关"断言测试仍归 Task 9。`send.rs` 内部的机械跟随（每个都是编译错误，都在本步处理）：`capture_loop` 的 `adapt: bool` 参数（:619-624，调用点 :431）换成 `AdaptMode` 判断；`cfg.adapt.then(…)` 两处（send.rs:408-414 的 `Controller::new` 与 send.rs:477-483 的 adapt 任务 spawn）按模式分派（`Controllers` 枚举见 Interfaces）；`if cfg.adapt && cfg.max_fps != 0` 的警告（:363）改为 `cfg.adapt != AdaptMode::Off`；`stats_task` 的 `bitrate_kbps: u32` 参数换成 `cfg: SenderConfig`（调用点 :484-489 随改；无控制器的目标回退用 `cfg.bitrate_kbps`）；`stats_task` 读视图处对新 `Controllers` 枚举 match（V1 → `control::ControlView`，V2 → `AdaptView` 进 `adapt_view`）；V1 臂写 `rebuild_request` 时补 `ScaleTier::Full`；`SenderSnapshot::default()` 补 `adapt_view: AdaptView::default()`（`held_frames` 是 Task 7 的字段，此处不动）。
- [ ] **Step 4: 跑绿**：`cargo test -p yq-core --test adapt_v2 --test adaptation --test sender_pipeline`；`cargo test -p yq-bench`（编译与既有测试；bench 语义零变化）。
- [ ] **Step 5: 门禁 + Commit**：`feat(core): wire adaptation v2 into the sender (AdaptMode, capacity, rebuild answers)`。

### Task 6: v2 的爬档与分辨率档位（经重建的换尺寸路径）

爬档在 Task 5 的接线上只差 `Decision.rebuild` 的触发；本任务把它和缩放档走通：档变 = 一次 `rebuild_scaled(kbps, tier)` = 强制关键帧 = 帧头报缩放后的宽高。接收端不为此改任何逻辑：帧头本就带每帧宽高（`protocol/frame.rs:11-23`），解码器的输出类型按首个关键帧重协商（第 2 步 lane 的 `MfDecoder::renegotiate_output_type`，p2c-sync `163fda0` 的 decoder.rs:845），presenter 画任意尺寸——3A 不发明第二条换尺寸路径，复用的正是这条"重建 → 强制关键帧 → 接收端重同步/重协商"的既有链路（2C 显示器切换的全管线重建只服务于换 display_id，分辨率档不换捕获源，不走那条）。

**Files:**
- Modify: `crates/yq-core/src/media/send.rs`（仅 V2 臂的爬升应用——若 Task 5 已带出则零改动）
- Modify: `crates/yq-core/tests/adapt_v2.rs`（续）
- Modify: `crates/yq-core/src/transport/impair.rs`（只加一个按比特每秒取值的构造器 `Profile::capped_bps(bits_per_s, seed)`，`capped(mbps, seed)` 改为委托给它——R-3A-2）

**Interfaces:**
- Consumes: Task 4 的 `TIERS/TIER_HOLD_NS/CLIMB_FAIL_*/SCALE_STEPS` 与 `Decision.scale`；Task 5 的 `rebuild_request: Option<(u32, ScaleTier)>`；`PadsNotFollowsEncoder`（Task 5 的测试编码器）。
- Produces: 无新公开项——本任务是把 Task 4 的决策在真实管线上立住的测试任务；若接线缺角，补在 `adapt_task` 的 V2 臂（决策的 `rebuild`/`scale` 已含全部信息，无新类型）。

- [ ] **Step 1: 写失败的测试**（`tests/adapt_v2.rs` 续）：
  - `a_clean_link_climbs_to_the_uncapped_top_tier`：干净对、构造 8000：快照序列显示 fps_cap 30 → 0 恰一次，rebuilds == 0（纯帧率档变），此后稳定。
  - `every_post_rebuild_frame_is_a_keyframe_with_the_header_dimensions`：构造 8000 的源逐帧核对（在测试编码器里记录）：每次 rebuild 后的第一帧 keyframe == true 且 width/height == 该次的缩放值（一条 ~700 kbps 链路让 S66 真的发生一次；砍档与砍回的那两次 Full 重建同样核对——干净对的顶档爬升不触发重建，不在核对之列）。
  - `a_500kbps_link_tiers_down_and_the_receiver_keeps_decoding`：`Profile::capped_bps(500_000, 7)` 级别的链路：adapt_view.scale 到 S50；解码侧 decoded 在档变后继续增长（接收端没断流）；release 断言稳定窗后上屏占比 ≥ 0.85。
  - `an_encoder_that_cannot_scale_stays_full`：`PadsNotFollowsEncoder` 的 `scaled_rebuild: false` 变体上同一条 ~500 kbps 链路：adapt_view.scale 恒 Full 而码率照砍——钉住接线的真读数（`caps_scaled` 从 run_sender 的构造前一次读进 `AdaptConfig.scaled_rebuild`；假编码器忘声明 `scaled_rebuild` 会让这条与上一条一起红）。
  - `a_climb_that_the_link_cannot_carry_backs_off`：8 Mbit 链路、`SenderConfig.bitrate_kbps = 16000`（让爬向 (16000, 60) 是一次真码率爬升 = 一次 rebuild）：爬后一次砍把档退回 (8000, 30)；`adapt_view.climbs` 的下一次增长距上一次 ≥ 4 秒（等待翻倍）。
- [ ] **Step 2: 跑红** → **Step 3: 实现**（若 Task 5 的接线完整，此处只有让档位生效的最小缺角；不许在此引入第二套重建路径） → **Step 4: 跑绿**：`cargo test -p yq-core --test adapt_v2 --test adaptation` → **Step 5: 门禁 + Commit**：`feat(core): v2 tier climbs and resolution tiers through the scaled rebuild`。

### Task 7: 恢复模式与静止画面

关键帧风暴是过载：2 秒内 ≥ 3 次请求起一个恢复回合。(a) 渐进刷新杠杆只在 `SenderConfig.intra_refresh == true` 且 `capabilities().intra_refresh` 时启用，回合结束（末次请求 2 秒后）关闭；(b) 每回合一次性绕过预算的半码率重建——V2 减当前目标、V1/Off 减构造码率，地板都是 500 kbps；(c) 请求的关键帧写出后扣住 P 帧，直到 `StreamReport.last_keyframe_seq` 确认它解码、或 2 个关键帧时限（2 s）到期——只在会话见过至少一份 `StreamReport` 后武装。静止画面：发送端 `SenderStats.sent_fps == 0` 的间隙不喂冻结计量；统计断流（500 ms 无新 `SenderStats`）判据作废回"照常计"。

**Files:**
- Create: `crates/yq-core/src/media/recovery.rs`
- Modify: `crates/yq-core/src/media/mod.rs`（1 行）、`crates/yq-core/src/media/send.rs`、`crates/yq-core/src/media/recv.rs`
- Create: `crates/yq-core/tests/recovery.rs`
- Modify: `crates/yq-core/tests/receiver_pipeline.rs`（静止画面 3 条）

**Interfaces:**
- Consumes: Task 1 的 `EncoderCapabilities`/`set_intra_refresh`；Task 3 的 `StreamReport`；`KEYFRAME_RETRY` 节拍的 stats 任务（send.rs:947-1026）、`keyframe_task`（send.rs:1029-1057——`requested_key_seq` 在它应用 `KeyframeRequest` 时落 `after_seq + 1`）、`writer_task`（send.rs:797-943）、`FreezeMeter`（media/freeze.rs）、`SenderStats.sent_fps`（protocol/control.rs:53-61，`sent_fps` 字段在 58）。
- Produces:

```rust
// media/recovery.rs（纯逻辑，无 std 外依赖）
/// 关键帧风暴的回合检测：窗口内第 `STORM_REQUESTS` 次请求起回合，
/// 末次请求 `EPISODE_TAIL_NS` 后收场。计数是累计值，经差值读。
pub const STORM_WINDOW_NS: u64 = 2_000_000_000;      // 【我的决定，阈值未测】
pub const STORM_REQUESTS: u32 = 3;
pub const EPISODE_TAIL_NS: u64 = 2_000_000_000;      // 末次请求后 2 秒收场（(a) 的关闭点）
pub struct Recovery { /* … */ }
impl Recovery {
    pub fn new() -> Self;
    /// 喂累计请求数与 now；返回回合是否在场。起/收的边沿由调用方读
    /// （`was_active != is_active`）。
    pub fn step(&mut self, now_ns: u64, total_requests: u64) -> bool;
    pub fn is_active(&self) -> bool;
}

// media/send.rs：
pub const INTRA_REFRESH_PERIOD: u32 = 60;   // 【我的决定：值义未证，见 facts §7；仅配置开启时用】
pub const HOLD_BOUND_NS: u64 = 2_000_000_000; // 两个关键帧时限（接收端默认 1 s each）
pub const RECOVERY_FLOOR_KBPS: u32 = 500;

// Pipeline 新增：
//   intra_refresh_request: Mutex<Option<Option<u32>>>   // Some(x) = 要设的杠杆状态
//   caps_intra_refresh: AtomicBool   // 能力发布：run_sender 在 spawn encode_loop 之前
//                                    //   （encoder 还在自己手里，send.rs:441-462 的 spawn 点之前）
//                                    //   对 encoder.capabilities() 读一次存入（与 Task 5 的
//                                    //   caps_scaled 同一次读）。编码器活在编码线程里，
//                                    //   stats_task 够不到——这是它唯一的通道。重建重开的是
//                                    //   同 GPU 同编解码器的同型 MFT，能力不变，读一次即够
//   requested_key_seq: AtomicU64     // keyframe_task 应用 KeyframeRequest 时存 after_seq + 1
//                                    //   （u64::MAX = 无）——扣压只武装在接收端**请求过**的
//                                    //   关键帧上（brief §3.4(c) "after a requested keyframe
//                                    //   is sent"）；S1 的释放补关键帧与回合自身的重建关键帧
//                                    //   都不经 keyframe_task，不会重新武装（否则确认 → 释放
//                                    //   补关键帧 → 再武装无限循环，恢复模式自己造风暴）
//   hold_ps: AtomicU64               // 扣压起点（u64::MAX = 无）
//   hold_deadline_ns: AtomicU64
//   stream_report_seen: AtomicBool   // 见过第一份 StreamReport 后武装 (c)
//   stream_last_keyframe_seq: AtomicU64
//   held_frames: AtomicU64           // 被扣住的帧数（进 SenderSnapshot）
// SenderSnapshot 加：pub held_frames: u64

// stats_task（每 100 ms tick，常驻——Off/V1/V2 都跑；cfg: SenderConfig 由 Task 5
//   换入——bitrate_kbps: u32 原参数换掉，调用点 send.rs:484-489 随改；
//   intra_refresh 与 V1/Off 的恢复砍基数「构造码率」都从它来）：
//   recovery.step(now, keyframe_requests)；
//   边沿起：cfg.intra_refresh && pipeline.caps_intra_refresh.load(Relaxed)
//           → *intra_refresh_request = Some(Some(INTRA_REFRESH_PERIOD))；
//           V2 → controller.recovery_cut(now, max(RECOVERY_FLOOR_KBPS, 当前目标/2))
//                且 *rebuild_request = Some((目标, 当前档))；
//           V1/Off → *rebuild_request = Some((max(RECOVERY_FLOOR_KBPS, cfg.bitrate_kbps/2), 当前档))；
//   边沿收：*intra_refresh_request = Some(None)
//   StreamReport 臂（stats 任务自己的 subscribe_control）：首份置 stream_report_seen；
//   stream_last_keyframe_seq 存 latest；若 >= hold_ps−1 → 清 hold_ps
// apply_encoder_requests：加 intra_refresh 臂 → encoder.set_intra_refresh(period)
// writer_task：写完关键帧后若 seq == requested_key_seq.load() 且 stream_report_seen →
//   置 hold_ps = seq+1、hold_deadline_ns = now + HOLD_BOUND_NS、本回合 held 置 0；
//   每帧：!keyframe && hold_ps 在场 && now < deadline → 丢弃（held_frames += 1、
//         本回合 held += 1，不进连续失败）
//         now >= deadline → 清 hold_ps（上界到，放行）
//   清 hold_ps（确认或上界到）且本回合 held > 0 时：force_key_from.fetch_min(最后
//     写出 seq + 1)——扣压丢掉的 P 帧链在接收端不可解码（accept 任务对 seq 缺口记
//     断点，recv.rs:651-658，`break_sync` 调用在 657），不补关键帧，每次回合都以新一轮断点、跳帧与请求收场；
//     接收端的下一帧从关键帧重新接上。这条释放补的关键帧不经 keyframe_task，
//     requested_key_seq 不变——它写完时不满足武装条件，回合就此收场，不自我续期
```

```rust
// media/recv.rs（静止画面门）：
pub const STATS_STALE_NS: u64 = 500_000_000; // 五拍 SenderStats 节拍（100 ms 一拍）；断流即作废
// Pipeline 新增：sender_silent_since: Mutex<Option<u64>>（monotonic_ns）、
//                last_stats_ns: AtomicU64
// report_task：SenderStats 臂（自己的 subscribe_control）——sent_fps == 0.0 →
//   sender_silent_since = Some(now)（已是 Some 则保持）；> 0.0 → None；last_stats_ns = now；
//   每 tick：Some(s) 且 now − last_stats_ns > STATS_STALE_NS → 置 None（判据作废）
// feed_freeze 门（decode 线程的呈现路径）：若 sender_silent_since 在场且未过期
//   （是 Some，且 now − last_stats_ns ≤ STATS_STALE_NS——过期由 report 任务的
//   每 tick 作废负责）→ meter.set_live(false); meter.set_live(true);
//   （弃掉开着的基线，freeze.rs:83-88 的既有语义）再 feed 本次——判据在场即
//   "发送端报告没发帧"，间隙不计；否则照旧 feed。
// 短间隙（< 约 1 s，sent_fps 的尾随窗排空之前）判据根本不会武装 → 照旧计冻结
//   （notes 第 9 条的保守口径，与此门一致）。
```

- [ ] **Step 1: 写失败的测试**：
  - `media/recovery.rs` 模块内：`three_requests_in_two_seconds_start_an_episode`、`two_requests_do_not`、`the_episode_ends_two_seconds_after_the_last_request`、`requests_spread_over_time_do_not`。
  - `tests/recovery.rs`（进程内；测试编码器带 `capabilities().intra_refresh` 的可配置声称与 `set_intra_refresh` 的账本）：
    - `a_keyframe_storm_rebuilds_once_at_half_the_constructed_bitrate`：adapt Off；手动控制流连发 3 条 `KeyframeRequest`（2 秒内）：恰一次 rebuild 在构造/2（地板 500）；`intra_refresh` 账本为空（配置关）。
    - `the_intra_refresh_lever_follows_the_config_and_the_episode`：`SenderConfig { intra_refresh: true, adapt: Off, … }` + 声称支持的编码器：回合内账本出现 `Some(INTRA_REFRESH_PERIOD)`，末次请求 2 秒后出现 `None`。
    - `p_frames_are_held_until_the_stream_report_confirms`：手动接收端先发一份 `StreamReport`（武装）再起风暴；关键帧写出后到确认（再发一份 `last_keyframe_seq ≥` 的）之间，快照 `held_frames ≥ 1`；确认后 `held_frames` **停止增长**（停在确认时刻的值，直到下一场风暴才再涨——释放补的关键帧不重新武装）。
    - `an_old_receiver_is_never_held`：从不见 `StreamReport`：风暴后 `held_frames == 0`。
    - `a_hold_never_outlives_two_keyframe_deadlines`：武装后确认永不来：`HOLD_BOUND_NS` 之后帧恢复流出（快照 `last_seq_sent` 继续前进），且释放后的第一帧是关键帧、接收端 `decoded` 继续增长（扣压丢掉的 P 帧链不可解码，释放即补关键帧接上）。
    - `one_episode_is_one_hold_and_one_release_keyframe`：风暴 + 确认走完一个回合：恰一次扣压、恰一次释放补关键帧；此后 2 秒 `held_frames` 不再增长、编码器账本无新的强制关键帧（释放补的那条不经 `keyframe_task`，`requested_key_seq` 不变、不重新武装）——确认 → 释放 → 补关键帧 → 再武装的循环被这条钉死。
  - `tests/receiver_pipeline.rs`（静止画面）：
    - `an_idle_screen_is_not_a_freeze`：放 1 秒帧 → 停帧 + 每 100 ms 一份 `SenderStats { sent_fps: 0.0 }` 共 2 秒 → 恢复放帧：`freeze.freeze_count == 0`（间隙不计）；对照组（不发 SenderStats）同样间隙 `freeze_count == 1`。
    - `a_dead_link_still_counts_freezes`：放 1 秒帧 → 停帧，SenderStats 发 3 份后停发 → 2 秒后恢复：间隙照计一次冻结（判据已作废）。
    - `a_gap_with_frames_sent_is_still_a_freeze`：SenderStats 恒 `sent_fps: 60.0` 的 2 秒间隙：照计。
- [ ] **Step 2: 跑红** → **Step 3: 实现**（`recovery.rs`、`send.rs`、`recv.rs` 按上述 Interfaces；`SenderConfig.intra_refresh` 在 Task 5 已加字段） → **Step 4: 跑绿**：`cargo test -p yq-core --lib media::recovery --test recovery --test receiver_pipeline --test adapt_v2 --test adaptation` → **Step 5: 门禁 + Commit**：`feat(core): the keyframe-storm recovery episode and the idle-screen freeze gate`。

### Task 8: 计划 C 的三个旧问题

三个修复全在本计划名下文件里，且都沿用仓库自己立过的先例（`32bdb59` 对 `write_input`/`write_clipboard` 的 warn 处理）。

**Files:**
- Modify: `crates/yq-core/src/protocol/control.rs:450-457`（`write_control`，`expect` 在 455）、`crates/yq-core/src/protocol/frame.rs:32-45`（`FrameHeader::encode`）、`crates/yq-core/src/protocol/input.rs:171-194`（`read_bounded_frame`）、`crates/yq-core/src/input.rs:72-111`（`run_input` 的两个读）
- Modify: `crates/yq-core/tests/protocol_compat.rs`、`crates/yq-core/tests/input_stream.rs`

**Interfaces:**
- Consumes: `encode_control` 的 `Result<_, WireError>`（control.rs:400-406）；`read_exact_or_closed`（control.rs:459-471）；`FrameError`（protocol/input.rs:95-105 的既有枚举）；iroh `Connection::read_datagram`（facts §4）。
- Produces:

```rust
// control.rs — write_control（签名不变，调用点零改动）：
pub async fn write_control(
    send: &mut SendStream,
    msg: &ControlMessage,
) -> Result<(), iroh::endpoint::WriteError> {
    // 与 write_input 同一立场（32bdb59）：编码静态上不可失败（Task 8 的测试
    // 把这条性质钉成回归），控制消息可弃、panic 不可——理论失败 warn 后不写。
    let frame = match encode_control(msg) {
        Ok(frame) => frame,
        Err(err) => {
            tracing::warn!(error = %err, "encoding a control message failed; dropping it");
            return Ok(());
        }
    };
    send.write_all(&frame).await
}

// frame.rs — encode（签名与冻结断言不变）：
pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
    let mut out = [0u8; FRAME_HEADER_LEN];
    match encode(self) {
        // 长度检查保留为 match 守卫（布局漂移：写零头 + warn；冻结布局另有
        // frame_header_layout_is_frozen 与穷举测试钉着）
        Ok(bytes) if bytes.len() == FRAME_HEADER_LEN => out.copy_from_slice(&bytes),
        other => tracing::warn!(
            encoded = other.is_ok(),
            "FrameHeader encode fell off the frozen layout; writing a zeroed header"
        ),
    }
    out
}

// input.rs（protocol）— read_bounded_frame 加参数，调用点跟随：
pub(crate) async fn read_bounded_frame(
    recv: &mut RecvStream,
    max_len: usize,
    body_bound: Option<Duration>,   // None = 照旧（剪贴板自有的 60 s 外层界不动）
) -> Result<Vec<u8>, FrameError>
// 前缀读照旧无界（空闲等数据是常态）；body 的 read_exact 在 Some(bound) 时
// 包 timeout_at，超时 → FrameError::Closed（一条起了头却到不了底的帧=通道结束）
pub const INPUT_BODY_READ_BOUND: Duration = Duration::from_secs(5); // 事件 ≤ 4 KiB，余量充足
// read_input 的调用点传 Some(INPUT_BODY_READ_BOUND)；read_clipboard 传 None。

// src/input.rs — run_input 的两个读：
//   流读（:74 的任务）：read_input 调用点不改（界在 read_input 内部生效）
//   数据报读（:96 的任务）：加 stop watch + 有界轮询——
//     run_input 里建 (stop_tx, stop_rx) = watch::channel(false)；
//     数据报任务：loop { tokio::select! {
//         bytes = conn.read_datagram() => { …照旧… }
//         _ = stop_rx.changed() => break,
//         _ = tokio::time::sleep(DATAGRAM_POLL) => {}   // DATAGRAM_POLL = 5 s
//     } }
//   run_input 的收尾（stream_rx 结束或错误之后）：stop_tx.send(true) +
//   timeout(DATAGRAM_POLL * 2, 任务 join)——任务至多一个 poll 内退场，收尾有界
```

- [ ] **Step 1: 写失败的测试**：
  - `tests/protocol_compat.rs`：`every_control_message_variant_encodes_within_the_bound`——对 `ControlMessage` 的**穷举 match**（helper `fn encode_by_match(&ControlMessage) -> Result<Vec<u8>, WireError>`，每变体一臂调 `encode_control`）逐一断言 `Ok` 且 `≤ CONTROL_MAX_LEN`；新增变体不补臂就编译不过（数组/Vec 清单对漏掉的变体沉默，穷举 match 才真钉住）——这条测试是"`write_control` 的 warn 立场安全"的守卫。
  - `tests/protocol_compat.rs`：`frame_header_encode_round_trips_extreme_values`——`seq: u64::MAX、width/height: 65535、payload_len: u32::MAX` 编码不 panic 且 `decode` 恒等（零值回退路径的存在不破坏正常路径）。
  - `tests/input_stream.rs`：`a_frame_that_starts_but_never_finishes_ends_the_run_within_the_bound`——对端写 4 字节前缀声明 100 字节后停住：`run_input` 在 `INPUT_BODY_READ_BOUND + 2 s` 内返回（统计里 injected 是已注入的部分）。
  - `tests/input_stream.rs`：`the_input_run_ends_promptly_even_while_datagrams_park`——流结束后（连接仍开着、无数据报）：`run_input` 在 `2 × DATAGRAM_POLL + 2 s` 内返回（收尾的有界 join 生效）。
- [ ] **Step 2: 跑红**（`a_frame_that_starts_but_never_finishes…` 超时不返回——`read_input` 在 src/input.rs:74 永远停着；`the_input_run_ends_promptly…` 在现代码**已绿**——它钉的是收尾 join 的有界性，防止实现回退成无限等 join，保留为回归守卫） → **Step 3: 实现**（四处照 Produces） → **Step 4: 跑绿**：`cargo test -p yq-core --test protocol_compat --test input_stream --test lying_lengths`（解析与模糊套件全绿） → **Step 5: 门禁 + Commit**：`fix(core): no panics or unbounded waits on the control, frame-header and input read paths`。

### Task 9: 应用的"默认关"钉住与计划收尾

应用侧只剩"默认关"的断言测试（`SenderConfig` 字面量的机械修正已在 Task 5 随类型变更完成）；收尾把 3C 的基准要接的旋钮按名点清，并汇总欠账。

**Files:**
- Modify: `crates/yq-app-desktop/src/controlled.rs`（文件测试模块 1 条；`SenderConfig` 字面量的机械修正已在 Task 5 完成）

**Interfaces:**
- Consumes: Task 5 的 `AdaptMode`、Task 7 的 `SenderConfig.intra_refresh`。
- Produces: 产品行为零变化——被控端照旧以 `AdaptMode::Off` 起管线；v1/v2 的开关入口留给用户决定（brief §9 第 2 条进摘要，本计划不接 UI）。

- [ ] **Step 1: 写失败的测试**（`controlled.rs` 的 `#[cfg(test)]`）：`the_sender_config_stays_at_the_step_defaults`——构造与 `stream()` 同形的 `SenderConfig` 字面量并断言 `adapt == AdaptMode::Off && intra_refresh == false && bitrate_kbps == opts 码率 && rebuild_shrinks_frames`（把"默认关"钉成回归）。
- [ ] **Step 2: 跑红** → **Step 3: 实现**（只加断言测试；`SenderConfig` 字面量的机械修正已在 Task 5 完成） → **Step 4: 跑绿**：`cargo test -p yq-app-desktop` → **Step 5: Commit**：`test(app): pin the sender config's step-3 defaults`。
- [ ] **Step 6: 收尾清单写进本文件**（不改代码）：3C 的 `yq-bench` 要接的旋钮按名——`--adapt off|v1|v2`（替换今天的 `--adapt` 布尔）、`--fec auto|off|<ratio>`（3B）、`--cc delay`；报告要带的计数——`adapt_view`（tier/capacity/cuts/climbs/rebuilds）、`StreamReport` 的五项、`held_frames`、恢复回合数；门禁要加的 suite——`adapt_sim`、`adapt_v2`、`recovery`（release 步骤同 adaptation 的口径）。欠账见下一节。

---

## 完成定义

- 本计划碰过的 crate 的门禁全绿：`cargo fmt --all -- --check`；`cargo clippy -p yq-core -p yq-platform-windows -p yq-app-desktop -p yq-bench --all-targets -- -D warnings`（`yq-core` 另加 `--features testutil` 一遍）；`cargo test -p yq-core -p yq-platform-windows -p yq-app-desktop -p yq-bench`。
- `tools/check.ps1` 的既有步骤顺序跑通（本计划不改门禁脚本；3C 加 suite 与 release 行）。release 步骤涉及的既有套件（`end_to_end_loopback`、`impaired_stream`、`adaptation`、`keyframe_patience`）不因本计划回归。
- 协议：`PROTOCOL_VERSION == 2`；`ControlMessage` 只多了末尾一个变体；`stream_report_v1.bin` 快照在位且 `protocol_snapshots`、`protocol_compat`、`parse_fuzz` 全绿；合并时控制器按 2A→2B→2C→3A 的变体序重出全部快照的职责不变（按 R-3A-1，本计划的快照生成两次：一次在只合入了 2B 与 2C 的 lane 基线上，合入含 2A 的基线后 `StreamReport` 的线上序号移到 31、重出一次——"祝福一次"读作每种线上布局一次）。
- 行为：默认配置下（`adapt: Off`、`intra_refresh: false`、构造码率 8000）唯一的新行为是恢复回合（风暴时一次半码率重建）与三个旧问题的修复——测试 `without_adapt_nothing_is_asked`、`v1_keeps_its_existing_law`、`the_sender_config_stays_at_the_step_defaults` 把"默认不变"钉住。
- `SenderConfig.adapt` 是 `AdaptMode`；`--adapt` 布尔旗标经 `From<bool>` 仍选 V1（bench 与应用侧全部 `SenderConfig` 字面量的机械修正语义不变，workspace 从 Task 5 起编译通过）。
- `#[ignore]` 的测试全部带理由注释且无人跑 `--ignored`；`YQ_BLESS=1` 全计划恰好一次。

## 留给正式测量的清单

进程内与仿真数字是地板；这些是要硬件/环境才能回答的（全部已有 `#[ignore]` 测试或纯记账，不阻塞任何任务；3C 汇总进结果文档）：

1. **渐进刷新的真实效果**（本计划最大的欠账）：`tests/encoder_scale.rs::intra_refresh_claims_and_sets_without_failing` 的 frame-size 记录——Intel 的 MFT 是否理会 `CODECAPI_AVEncVideoGradualIntraRefresh`、`VT_UI4` 值的实际含义（周期？0 是否关闭？）、开启后关键帧请求的下降量与画质代价。需要：一台显卡可用的 Windows 机器、桌面会话（facts §7：属性值义与 Intel 支持均未确立）。
2. **缩放重建的尺寸契约**：`tests/encoder_scale.rs::a_scaled_rebuild_produces_a_keyframe_at_the_scaled_size`——真实 MFT 在 1632×918 / 1266×712 / 960×540 上接受输出类型并首帧关键帧（偶数尺寸是否足够、还是要 16 对齐）。需要：同上。
3. **v2 档位表的每个数**【我的决定，阈值未测】：起步 (8000, 30)、爬升 (16000/32000/64000 @ 60)、`TIER_HOLD_NS` 2 s、失败等待 2/4/8 s——`adapt_sim` 的界是从模型链路读的，不是链路上的实测。命令：3C 的 `yq-bench --impaired cap4 --adapt v2`（旋钮接好后）。
4. **brief §3.2 的阈值**：`CAPACITY_EWMA_ALPHA` 0.2、`FIRST_PUBLISH_REPORTS` 3、`REBUILD_ABOVE_RATIO` 1.25、`REBUILD_SPACING_NS` 2 s / 窗口四次、`ANSWER_COOLDOWN_NS` 5 s、`FPS_CAP_BELOW_KBPS` 2000、`STARVED_GROWTH` 2、`MIN_TARGET_KBPS` 500。
5. **分辨率切点**：1200/800/500 kbps 与 0.85/0.66/0.5 的画质代价（结果文档 五.11 的"码率达标不等于画质达标"在这里同样成立）。
6. **恢复回合的阈值**：`STORM_REQUESTS` 3 / `STORM_WINDOW_NS` 2 s / `EPISODE_TAIL_NS` 2 s / `HOLD_BOUND_NS` 2 s / `INTRA_REFRESH_PERIOD` 60；扣压在真链路上的收益（关键帧到达提前多少帧）。
7. **请求退避的封顶**：`KEYFRAME_RETRY_MAX` 1600 ms——2% 丢包下恢复用时的分布（对照 3A 之前的 136–230 次/30 s，结果文档 六.2）。
8. **`M2` 与 `M4` 本身**、CrossDesk 基线、netem、换网（M1）——brief §3.8/§5 第 6 行，欠 3C 汇总。
9. **GPU 测试的既有欠账**（计划 C 五.13 的串行重跑）与本计划新增的两条一起，在有桌面会话时一次跑完。
