# 第 3 步基准结果（弱网调优：机制开关、拥塞控制对比）

> 用户 2026-12-22 的决定："不需要测试了。先完成项目开发。"——本步不产生任何测量。下面的结果表与各节格子全部记为"未测量"，每格写上将来量它的命令；哪一天要量，由用户自己开口。本步已完成的唯一正文是第四节：BBR3 在 2% 丢包下塌缩的机理，从 noq 的源码读出，整节标注为"读源码的诊断，非测量"。

## 一、命令与环境

未测量（全部命令未执行，供后续正式测量使用）。环境到正式测量时取自报告 JSON 的 `env` 字段（同 `docs/bench/phase1c-results.md` 第一节口径）。构建：

```powershell
cargo build --release -p yq-bench -p yq-app-desktop -j 6
```

基线（3 格）与机制对照（9 格），种子 7、1080p 合成源 rich、30 秒：

```powershell
target/release/yq-bench.exe stream --source synth --impaired loss2 --seconds 30 --out docs/bench/reports/phase3-loss2-base.json --check
target/release/yq-bench.exe stream --source synth --impaired m4    --seconds 30 --out docs/bench/reports/phase3-m4-base.json --check
target/release/yq-bench.exe stream --source synth --impaired cap4  --seconds 30 --out docs/bench/reports/phase3-cap4-base.json --check

target/release/yq-bench.exe stream --source synth --impaired loss2 --adapt v2 --seconds 30 --out docs/bench/reports/phase3-loss2-v2.json --check
target/release/yq-bench.exe stream --source synth --impaired m4    --adapt v2 --seconds 30 --out docs/bench/reports/phase3-m4-v2.json --check
target/release/yq-bench.exe stream --source synth --impaired cap4  --adapt v2 --seconds 30 --out docs/bench/reports/phase3-cap4-v2.json --check

target/release/yq-bench.exe stream --source synth --impaired loss2 --fec 1/8 --seconds 30 --out docs/bench/reports/phase3-loss2-fec1-8.json --check
target/release/yq-bench.exe stream --source synth --impaired m4    --fec 1/8 --seconds 30 --out docs/bench/reports/phase3-m4-fec1-8.json --check
target/release/yq-bench.exe stream --source synth --impaired cap4  --fec 1/8 --seconds 30 --out docs/bench/reports/phase3-cap4-fec1-8.json --check

target/release/yq-bench.exe stream --source synth --impaired loss2 --cc delay --seconds 30 --out docs/bench/reports/phase3-loss2-delay.json --check
target/release/yq-bench.exe stream --source synth --impaired m4    --cc delay --seconds 30 --out docs/bench/reports/phase3-m4-delay.json --check
target/release/yq-bench.exe stream --source synth --impaired cap4  --cc delay --seconds 30 --out docs/bench/reports/phase3-cap4-delay.json --check
```

旋钮对照（恢复旋钮、渐进刷新与 FEC 比例曲线，均未执行）：

```powershell
# 渐进刷新（需确认硬件 MFT 实际生效，#[ignore] GPU 测试 + 弱网对照）
target/release/yq-bench.exe stream --source synth --impaired loss2 --intra-refresh --seconds 30 --out docs/bench/reports/phase3-loss2-ir.json
# FEC 比例曲线（1/32, 1/16, 1/8, 1/4）
target/release/yq-bench.exe stream --source synth --impaired loss2 --fec <1/32|1/16|1/8|1/4> --seconds 30 --out docs/bench/reports/phase3-loss2-fec-<ratio>.json
target/release/yq-bench.exe stream --source synth --impaired cap4  --fec <1/32|1/16|1/8|1/4> --seconds 30 --out docs/bench/reports/phase3-cap4-fec-<ratio>.json
# BBR3 对比（与第四节源码诊断互证）
target/release/yq-bench.exe stream --source synth --impaired loss2 --cc bbr3 --seconds 30 --out docs/bench/reports/phase3-loss2-bbr3.json
```

## 二、结果表

未测量——本步没有产生任何测量数字，每格均写明对应命令：

| 链路 | 基线（CUBIC, adapt off, fec off） | `--adapt v2` | `--fec 1/8` | `--cc delay` |
|---|---|---|---|---|
| `loss2`（2% 丢包, 15 ms, 无抖动） | 未测量（`phase3-loss2-base.json`） | 未测量（`phase3-loss2-v2.json`） | 未测量（`phase3-loss2-fec1-8.json`） | 未测量（`phase3-loss2-delay.json`） |
| `m4`（2% 丢包, 15 ms, ±30 ms 抖动） | 未测量（`phase3-m4-base.json`） | 未测量（`phase3-m4-v2.json`） | 未测量（`phase3-m4-fec1-8.json`） | 未测量（`phase3-m4-delay.json`） |
| `cap4`（4 Mbit/s 限速, 100 ms 缓冲） | 未测量（`phase3-cap4-base.json`） | 未测量（`phase3-cap4-v2.json`） | 未测量（`phase3-cap4-fec1-8.json`） | 未测量（`phase3-cap4-delay.json`） |

提议门槛（只写入报告 `notes`，不进入 `misses`，均为未测量建议值）：
- `loss2 + --cc delay`：`longest_gap_ms <= 700`（正式测量时定）
- `loss2 + --fec >=1/16`：`longest_gap_ms <= 800`（正式测量时定）
- `cap4 + --adapt v2`：`settled_presented >= 90%` 且 `settled_backlog <= 12`（正式测量时定）

## 三、每个数字的来源

未测量——本步没有产出任何实测数字。正式测量后，第二节每格读自对应 JSON 的以下字段路径：
- `extra.receiver.presented`、`extra.receiver.settled_received`、`extra.receiver.settled_presented`、`extra.receiver.settled_max_backlog_frames`
- `extra.receiver.longest_gap_ms`、`extra.receiver.freeze_meter_count`、`extra.receiver.freeze_meter_frozen_ms`、`extra.receiver.steady_after_ms`
- `extra.receiver.fec_frames`、`extra.receiver.fec_recovered`、`extra.receiver.parity_bytes`、`extra.receiver.late_holed`、`extra.receiver.late_starved`
- `extra.sender.adapt_view`、`extra.sender.held_frames`、`extra.sender.recovery_episodes`、`extra.sender.fec_ratio_num`、`extra.sender.fec_frames`、`extra.sender.fec_parity_bytes`
- `extra.stream_report`（发送侧控制广播收到的最新累计 `StreamReport`）

唯一的例外是第四节：其出处均为 `noq-proto-1.7.0` 源码行号或 `docs/bench/phase1c-results.md` 已入库测量。

## 四、BBR3 在 2% 丢包下的塌缩（读源码的诊断，非测量）

**本节是读源码得出的机理诊断，不是测量。** 全节没有一个数字出自运行：出处要么是 noq 的源码行——写作 `noq-proto-1.7.0/src/congestion/bbr3/mod.rs:NNN` 这样的包内相对路径（包是 cargo registry 里的 noq-proto 1.7.0 原包，未 vendor、未改动；行号 2026-12-22 逐条读源码核对过）——要么是计划 C 已经入库的测量（写作 `docs/bench/phase1c-results.md` 第几节第几条）。每一环机理后面标它是**源码直接支持**（引文就够，不需要统计假设）还是**推断**（要靠源码之外的假设或计划 C 的观测连起来）。本节回答的是计划 C 遗下的那一条（`docs/bench/phase1c-results.md` 第六节第 1 条：写端的停顿已修掉，"留给第 3 步的是 noq 里 BBR3 的吞吐塌缩本身——它的内部序列在实现里看不到"）。

### 1. 被解释的观测（计划 C 的测量，非本步产出）

`loss2`（每包独立 2% 丢弃、往返 30 ms、不限速）上 BBR3 的三次正式运行（种子 7、8000 kbps 构造码率、写端修复之前的树）：三次里两次前 6.5–8 秒接近满速，随后迟到帧陡增、发送端的写出一段段停住——按半秒采样，停 1 秒以上的段落 6 段和 4 段（最长 3.0 秒和 5.5 秒，合计 11.5 秒和 13.0 秒，约占整段四成），`sent_fps` 掉到 0；通过的那一次也有 2 段（最长 3.5 秒）。稳定窗口（10 秒）之后上屏比例只剩 13.2%、38.7%、12.5%。CUBIC 的三次没有一次上 1 秒的停顿——它从一开始就慢而均匀（发送 13–18 帧/秒）。写端停的是等单向流槽位的调用，因果的先后已由计划 C 的逐帧计时查明：因是两件事叠加——BBR3 在 2% 丢包下的窗口塌缩，和接收端 STOP 占住单向流槽位的循环——果才是停段与带宽估读数的下坠（`docs/bench/phase1c-results.md` 第三节 C-1 对照、第四节第 3 条；写端这一半及其修复见第六节第 1 条）。本节只解释其中 BBR3 的那一半：窗口为什么塌、为什么以秒为单位贴在底部。

### 2. 机理链：逐环核实

**环 1：2% 的随机丢包让"inflight 过高"的判定反复成立——机理源码直接支持，频率是推断。** BBR3 的丢包容忍阈值是常量 `LOSS_THRESH: f64 = 0.02`（`bbr3/mod.rs:85`，注释自述"the maximum tolerated per-round-trip packet loss rate……the default is 2%"）。连接层按 RFC 9002 §6.1 的规则判丢（`noq-proto-1.7.0/src/connection/mod.rs:3309-3316`），逐包调 `on_packet_lost`（调用点 `:3531`），进 `process_lost_packet`（`bbr3/mod.rs:1485-1505`）：它把速率样本改成"该包发出时的在途字节"与"此后累计丢失的字节"，再判 `lost > tx_in_flight × 0.02`（`is_inflight_too_high`，`:1539-1544`）。每包独立 2% 丢弃的链路上，一个往返的样本丢包率围绕 2% 波动，波动到严格大于（`>`）2% 的轮次判定就成立。源码直接支持的是判据本身：阈值恰 0.02、比较严格、逐包检查；推断的是"约一半轮次触发"这个频率——它靠二项分布的常识（均值恰在阈值上）和连接层把丢失归轮的方式，没有测；而且它只在大窗口阶段成立：判据比较的是**字节**，丢失却按包计，一个约 1200 字节的丢失包就超过 `0.02 × tx`，只要窗口低于约 60 kB（约 50 个包）。窗口塌缩之后（环 4）判据退化成"这一轮里只要丢过包就成立"（概率 `1 − 0.98^n`）——这正是让它一次次重回 Down、把底部粘住的原因（推断）。

**环 2：判定成立一次，长期在途目标被压到 `max(丢到阈值时的在途水位, BETA × target_inflight)`——源码直接支持；"每次乘 0.7"只在重丢包的样本上成立。** `handle_inflight_too_high`（`:1559-1573`）先关 `bw_probe_samples`（`:1560`；此后丢包不再进这套判定，直到下一个探测周期在 Refill→Up 重新打开，`:963-989`、`:981`），再把 `inflight_longterm` 压到 `max(rs.tx_in_flight, BETA × target_inflight)`（`:1564-1567`；`BETA = 0.7`，`:89`；应用受限的样本不更新，`:1561-1562`），而 `target_inflight = min(bdp, cwnd)`（`:1576-1578`）。最大值的第一项不是"当时的 cwnd"：按 `:1499` 它是 `inflight_at_loss`，后者的代数（`:1546-1556`，字节数相消）恰为 `(tx − lost) / 0.98`——在刚过阈的样本上（丢失略高于发出时在途的 2%，正是被诊断的状态）它约等于 tx，占住最大值的就是它，单次压降只有百分之几；`inflight_longterm ≤ 0.7 × cwnd` 要样本的丢失占到窗口约 31% 以上才成立。所以长期模型上没有逐次的乘法棘轮；逐次乘 0.7 的是短期模型（`loss_lower_bounds`，`:806-817`，见环 3）加上 bdp 的收缩经 `min(bdp, cwnd)` 回到目标。若在 ProbeBw Up 态触发，还立刻转入 Down（`:1570-1572`、`start_probe_bw_down` `:1587-1597`）。

**环 3：模型带宽同步下坠，bdp 跟着落——主体源码直接支持，快慢是推断。** 带丢包的轮次里短期模型也乘 BETA（`loss_lower_bounds`，`:806-817`；进入条件 `adapt_lower_bounds_from_congestion`，`:782-794`——Refill、Up、Startup 态不进），cwnd 上限取两个模型较小（`:1424`；Down/Refill/Up 态的上限恰是模型值，`:1419-1420`，Cruise 态是带余量的 `inflight_with_headroom`，`:1416-1418`），模型带宽取 `min(max_bw, bw_shortterm)`（`bound_bw_for_model`，`:1226-1232`），`bdp = bw × min_rtt`（`bdp_multiple`，`:1400-1407`）——环 2 的乘法基底一轮比一轮小。`max_bw` 是两轮的极大值过滤（`MAX_BW_FILTER_LEN = 2`，`:16`），长期带宽读数比短期模型落得慢半拍——这半拍是读常量得出的，推断。

**环 4：cwnd 贴住 min_pipe_cwnd = 4 个包——源码直接支持。** `bound_cwnd_for_model` 把上限抬到至少 `min_pipe_cwnd`（`:1425`），`set_cwnd` 同（`:1345`）；`min_pipe_cwnd = 4 × smss`（`:640`；smss 1200 字节时即 4800 字节、4 个包）。ProbeRTT 态的上限同样不低于它（`inflight_with_headroom`，`:1436`）。塌缩的终点是确定的：窗口贴住 4 个包。

**环 5：抬手的门一道接一道——每道门源码直接支持，合成"以秒计的贴底"是推断。** 模型抬 `inflight_longterm` 只在丢包判定不成立的轮次（`adapt_long_term_model`，`:1004-1016`：不成立时抬到在途、Up 态里按斜率爬）；丢包判定机器要等 Down→（Cruise）→Refill→Up 走完一圈才重新上线（`:963-989`、`:981`），Down 的等待随机 2–3 秒（`MIN_PROBE_WAIT_MS = 2000`、`MAX_ADDED_PROBE_WAIT_MS = 1000`，`:125-129`；`pick_probe_wait`，`:1606-1615`），但它不是下界——源码还留了一条与 Reno 共存的提前出口：`is_reno_coexistence_probe_time`（`:1051-1058`，在 `:1026-1028` 处与等待并列检查）在约 `min(target_inflight / smss, reno_rounds_bound)` 轮之后即可转 Refill，塌缩到底、目标不少于一个 smss 时约 4 轮（30 ms 往返下约 120 毫秒）；若 bdp 塌到一个 smss 以下，`reno_rounds` 为 0、出口关闭，整段 2–3 秒的等待成立；Up 态的爬升逐 ACK 小步、斜率逐轮翻倍、封顶 30 轮（`probe_inflight_long_term_upward`，`:1102-1118`；`raise_inflight_long_term_slope`，`:1255-1264`）——从 4 包的基底起步，斜率的起点一轮约加一个 smss（1200 字节）。ProbeRTT 每 5 秒把 cwnd 压 200 毫秒（`PROBE_RTT_INTERVAL_SEC = 5`、`PROBE_RTT_DURATION_MS = 200`，`:77-81`；`check_probe_rtt`/`handle_probe_rtt`，`:1159-1197`；`probe_rtt_cwnd`，`:1393-1398`）；带丢包的轮次里 `save_cwnd` 的"只升不降"分支不许 prior_cwnd 往下降（`:1206-1213`）——即便它留住了较大的旧值，恢复后 `bound_cwnd_for_model` 立刻按塌缩了的模型封回去（`:1346-1347`）。哪一轮触发、贴底几轮、爬回几轮：源码给出的只是时间的量级（探测等待 2–3 秒或共存出口的几轮、ProbeRTT 周期 5 秒），既无严格下界也无上界，而长短取决于环 1 的频率——合成的形状与计划 C 量到的"数段 3–5.5 秒的停顿"吻合（本节第 1 条）。

**环 6：窗口贴底 → 写端在等槽位的调用里停住——两端各有其据，连接是推断。** 窗口塌到 4 个包时，连接层的发送被 cwnd 门住（`cwnd_blocked`，`noq-proto-1.7.0/src/connection/mod.rs:1354`、`:1401-1404`），8000 kbps 的构造流瞬间灌满它；写端停的是等单向流槽位（`open_uni` 等预算、不报错；接收端 STOP 占槽的那一半已由写端修复修掉）——停段的形状、长短与因果先后是计划 C 的逐帧计时查明的（`docs/bench/phase1c-results.md` 第四节第 3 条、第六节第 1 条）。BBR3 的内部序列在实现里看不到，所以"环 1–5 的机理"与"计划 C 量到的停段"的对接是两头夹出来的推断，不是一次带插桩的运行。

还有一环放在开头说：**为什么塌从中段才开始——机理源码直接支持，对观测形状的解释是对照，推断。** 丢包-棘轮机器在 Startup 里不活动——`bw_probe_samples` 初始为 false（`:685`），`process_lost_packet` 对关着它的丢包直接返回（`:1489-1492`）；Startup 自己的退出靠带宽不再增长（连续 `MAX_FULL_BW_COUNT = 3` 轮没有 1.25 倍增长即判满带宽，`:103-106`、`:864-868`）或它的高丢包规则（`check_startup_high_loss`，`:880-909`：一轮里至少 `STARTUP_FULL_LOSS_CNT = 6` 个不连续丢包事件、整轮处于快速恢复、加 `is_inflight_too_high`，`:112`、`:889-892`、`:914-916`）——退出进 ProbeBw、第一个 Refill→Up（`:981`）之后，环 1–2 的机器才上线。计划 C 看到的"先满速 6.5–8 秒、塌从探测周期里开始"与这台机器的上线时刻对得上。

### 3. 可疑点的核实：inflight_at_loss 的负数饱和进不进 inflight_longterm

计划核对时留了一个可疑点：`inflight_at_loss`（`:1546-1556`）的 `(LOSS_THRESH × inflight_prev − lost_prev) / (1 − LOSS_THRESH)` 在 `lost_prev > 2% × inflight_prev` 时为负，负 float `as u64` 饱和为 0——这个 0 会不会顺着链进 `inflight_longterm`。顺链核实的结论：**在这个负载里饱和根本走不到；即便走到，0 也到不了 `inflight_longterm`。**（本条在评审后按源码的代数重述，见 `task-4-review.md` 的 R-4-2。）

- 饱和的条件比计划写的窄：`as u64` 作用在**和**上，而这个和的代数是 `(tx − lost) / 0.98`（`:1546-1556`）——只要 `lost ≤ tx` 就恒为正，2% 丢包下每个像样的样本都如此；要它饱和需要 `lost > tx`（自该包发出以来累计丢失的字节超过发出时的在途量），一个远离这个负载的角落。计划把**项** `lost_prefix` 的负号与**和**的符号混为一谈了。**源码直接支持。**
- 去处：这个和写进速率样本的 `tx_in_flight`（`:1499`），消费它的 `handle_inflight_too_high` 取 `max(样本的 tx_in_flight, BETA × target_inflight)`（`:1564-1567`；应用受限的样本不更新，`:1561-1562`）——典型样本上占住最大值的是第一项（约 tx，见环 2）；只有那个角落里的 0 才让第二项单独定值，而它是设计的 BETA 值。**源码直接支持。**
- 退路也封死了：两项同时归 0 的极端（bdp 与 cwnd 都是 0）下，cwnd 与模型上限仍有 `min_pipe_cwnd` 的下限（`:1345`、`:1425`、ProbeRTT 的 `:1436`），pacer 对 0 窗口另有一道 debug 断言（`noq-proto-1.7.0/src/connection/pacing.rs:102-105`）。**源码直接支持。**

所以这个点不是缺陷：2% 丢包的负载里饱和分支走不到；即便走到，它也不制造比设计更深的塌缩——落进 `inflight_longterm` 的仍是 `max(…, BETA × target)`。

### 4. 结论：为什么不是我们这侧能修的

护栅的判据（缺陷可见于源码；能靠 `Bbr3Config` 的公开旋钮或我们的调用方式规避；可用不经 `on_ack` 的确定性单测证明规避生效）三条逐一不满足：

1. **源码里没有缺陷，只有设计。** `LOSS_THRESH = 0.02`（`:85`）、`BETA = 0.7`（`:89`）、ProbeRTT 的周期（`:81`），每个常量的注释都引着 draft-ietf-ccwg-bbr 的对应小节。对"随机丢包恰在阈值附近"的路径有害，是按草案实现的设计行为——判据明确排除"设计如此对随机丢包有害"。
2. **唯一的公开旋钮到不了这个行为。** `Bbr3Config` 的字段全部私有（`:2003-2016`），唯一公开 setter 是 `initial_window`（`:2022-2025`；默认 `14720.clamp(2 × 1200, 10 × 1200)` = 12000 字节 = 10 个包，`:2033`、`noq-proto-1.7.0/src/congestion.rs:158`）。它只定起步窗口与起步 pacing（`:591`、`:610-611`、`:620`）；稳态由 `inflight_longterm`/`min_pipe_cwnd` 封顶，每次 `set_cwnd` 都被 `bound_cwnd_for_model` 重新钳（`:1346-1347`、`:1409-1427`）——调大起步窗口只推迟贴底，挡不住贴底。我们这侧的调用（`crates/yq-core/src/transport/endpoint.rs:45`，`Self::Bbr3 => Arc::new(Bbr3Config::default())`）没有第二个可动的参数。
3. **判据要求的证明形状对这个控制器不可能。** 判据要求单测不经 `on_ack`、以 `initial_window()`/`window()` 断言。但 BBR3 的速率样本 `rs` 只在 `on_ack` 里诞生（初始 `rs: None`，`:676`；唯一的创建分支 `:1703-1719`；`on_end_acks` 与 `process_lost_packet` 都只在样本已存在时改它，`:1493`、`:1757`）——没有 `on_ack`，`is_inflight_too_high` 对空样本永远 false（`:1540-1543`），塌缩机器根本够不着。而 `on_ack` 要的 `rtt` 参数是 `RttEstimator`，它的构造器是 `pub(crate)`（`noq-proto-1.7.0/src/connection/paths.rs:787`），单测造不出来。

**书面结论：** BBR3 在 2% 随机丢包下的塌缩是 noq 按草案实现的设计行为：丢包容忍阈值 0.02（`:85`）恰与链路丢包率相等，带丢包的轮次里长期在途目标被压到丢到阈值时的在途水位（刚过阈时只降几个百分点，重丢包时才乘 0.7，`:1559-1573`）、短期模型每轮乘 0.7（`:806-817`），窗口被模型上限钳到 4 包的下限（`:1409-1427`、`:640`）；抬手要过探测等待（2–3 秒，或与 Reno 共存的出口的几轮）、只在丢包不过阈的轮次、从 4 包起步逐轮爬（`:963-989`、`:1004-1016`、`:1102-1118`、`:1255-1264`）。这条链的每一环源码直接支持；它与计划 C 量到的多秒停段的对接（触发频率、因果夹逼）是推断，已如上标注。它在我们这侧不可修：无缺陷可护，唯一公开旋钮到不了稳态模型，判据要求的证明形状对它不可能。按全局约束：不 fork、不 patch、不换版本。

### 5. 用户若选 BBR3 会看到什么

前半是源码的机理，后半引自计划 C 的测量（非本步产出，且是写端修复之前的树上的数）：起步快——Startup 以 2.773 的 pacing 增益冲（`STARTUP_PACING_GAIN = 2.773`，`:41`），丢包还没积过阈值时能跑满构造码率——计划 C 的三次里两次前 6.5–8 秒接近满速；随后塌成数段 3–5.5 秒、合计约占整段四成的停顿，稳定窗口之后的上屏比例（12.5%–38.7%）反而不如一直慢而均匀的 CUBIC（16.5%–17.9%）；整段的上屏帧数 BBR3 仍是 CUBIC 的约 3.7–7.6 倍；丢包再加抖动（m4）时几乎是死的（30 秒上屏 3 帧、首帧 14.9 秒）（`docs/bench/phase1c-results.md` 第二节结果表、第三节 C-1 对照与 C-4、第四节第 3、6 条）。一句话：选 BBR3 买到好得多的起步与整段吞吐，付的是以秒计的、长度不可预期的停顿——对远程桌面，停顿正是最伤的那种坏。

### 6. 还剩的选项

- **上游 issue**：把"随机丢包位于 `LOSS_THRESH` 附近时 ProbeBw 反复乘 BETA 直到 `min_pipe_cwnd`、恢复从 4 包起步"的形状（附本节机理链）报给 noq 上游——不 fork 的前提下唯一的源头修法；这套对随机丢包的容忍设计是否合乎草案本意，也值得一问。
- **换/加控制器**：默认不变，仍是 CUBIC；本计划正在加的第三档 `--cc delay`（延迟型，GCC 式趋势线加码率控制）是绕开丢包棘轮的路——它的丢包规则（丢包 ≥ 10% 一律减半、2–10% 停止爬升、低于 2% 忽略）不建立在在途水位的乘法棘轮上。拥塞控制的默认值换不换、换成什么，是留给所有者的决定（step 3 计划的待决清单，指针由本计划的收尾任务放进第六节；计划文档在 `docs/superpowers/plans/2026-12-22-phase3c-cc.md`）。

## 五、未验证项和原因

- **九格弱网基准与三条基线**（未测量）：按用户开发优先决定推迟到 Stage 5 统一测量（需要安静窗口，无需桌面）。
- **M4 弱网卡顿（≤ 1 s/小时）与真实网络/netem 对照**（未测量）：同上；且最终口径需第二台电脑 + 真实丢包/抖动链路。
- **M2（连接失败率 ≤ 0.1%）、M1（换网保持）、M3/M5/M9/CrossDesk 基线**（未测量）：需要第二台电脑、自托管 `yq-server`、双网卡或 CrossDesk。
- **恢复旋钮毫秒增益、FEC 各比例代价曲线**（未测量）：同九格基准。
- **渐进刷新真实硬件效果**（未测量）：`#[ignore]` 的 GPU 测试需要桌面会话 + GPU；Intel MFT 是否真实履行属性尚未证实。
- **BBR3 第四节诊断的推断部分**（触发频率、停段因果对接）与共存出口轮数：无插桩运行，保持标注为源码推断。
- **CI（`.github/workflows/ci.yml`）**（未验证）：经核对 CI 调用 `tools/check.ps1` 与 `tools/check.sh`，未新增 crate，无需修改；因无远端仓库，CI 尚未运行。
- **Linux / macOS 编译与运行**（未验证）：开发机仅 Windows MSVC 环境。

## 六、给下一步的输入

- **默认值复核（均未变）**：拥塞控制 `CongestionControl::Cubic`（`endpoint.rs`）、自适应 `AdaptMode::Off`（`send.rs`）、构造码率 `8000` kbps（`send.rs`）、渐进刷新 `intra_refresh: false`（`send.rs`）、FEC `FecMode::Auto` 起始比例 `0`（`fec.rs`）。是否切换默认值留待正式测量后由所有者决策。
- **读表法**：九格报告先对比同链路基线与各机制的 `presented`、`longest_gap_ms`、`freeze_meter_frozen_ms` 与 `steady_after_ms`；`cap4` 重点看 `settled_presented`、`settled_max_backlog_frames` 与 `adapt_view.rebuilds`；`loss2` 重点看 `fec_recovered`、`parity_bytes`、`late_holed`、`late_starved` 与 `stream_report` 账目差异。
- **正式测量清单**：见 `docs/superpowers/plans/2026-12-22-phase3c-cc.md`“留给正式测量的清单”（10 项）。
