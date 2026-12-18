# Spike B：iroh 传输——中继与换网（2026-12-16/17，Task 14）

两进程探针 `spikes/iroh-probe`（`host` 被控端 / `ctrl` 控制端），全部 `--release`
双进程跑在同一台机器（Windows 11，1 GbE + Wi-Fi 7，家用路由 NAT 后，无第二台机器）。
除 Task 12 已提交的回环基准外，每轮测量前用 `tasklist` 确认 60 秒内无
`cargo.exe`/`rustc.exe`/`iroh-probe.exe`/`media-loop*.exe`（15 s 轮询），本轮测量期间
复查均为 0。原始报告在 `docs/spikes/reports/`（每份报告都带 `cli args` 原文、
`build profile: release`、`network_label` 和 `measured_at_system_ms`）。

**先说清两类数字的含义**：

- **本地中继**（`iroh-relay --dev`，本机 3340 端口）：两端和中继全在同一台机器上，
  数字不含真实网络。注意（第 1/3 节详述）：`--relay-only` 强制的是拨号和握手走
  中继，iroh 随后会把稳态路径升级回（同机）直连——所以同机上测不到纯中继稳态
  吞吐；connect/throughput 报告同时记录拨号时和结束时的路径采样。
- **公共中继**（N0 运营的中继，实际选中 `usw1-1.relay.n0.iroh.link`，见第 3 节）：
  真实的互联网共享基础设施，与他人共享。按计划**只跑了一次、只跑了 20 秒**，
  数字是一次抽样，不是统计。

## 1. 建连时间分布

| 网络 | dial p50 / p95 (ms) | 首字节 p50 / p95 (ms) | 路径采样 | 报告 |
|---|---|---|---|---|
| 回环（`--relay disabled`） | 6.14 / 9.31 | 7.73 / 12.46 | 0/20（全直连） | `iroh-connect-loopback.json`（Task 12） |
| 本地中继（`--relay-only`） | 2.75 / 7.12 | 3.34 / 9.30 | 拨号时 1/20 relay；回环往返后重采样 0/20（**20/20 已升级回直连**） | `iroh-connect-localrelay.json`（本次） |
| 公共中继 | 未测——Task 14 只要求公共中继上的 20 秒吞吐；对共享基础设施不做多余负载 | — | — | — |
| 跨 NAT | 未验证（本机未装 WSL2，见第 2 节；手机热点待用户执行） | — | — | — |

命令（host 先启动；本地中继 `iroh-relay --dev` 先于两行命令启动，见第 3 节）：

```text
target\release\iroh-probe.exe host --addr-out target\host.addr --relay disabled --mode echo          ← Task 12 回环基准
target\release\iroh-probe.exe ctrl --addr-file target\host.addr --relay disabled connect --n 20 --out docs\spikes\reports\iroh-connect-loopback.json

target\release\iroh-probe.exe host --addr-out target\host-lr-echo.addr --relay http://[::1]:3340 --mode echo
target\release\iroh-probe.exe ctrl --addr-file target\host-lr-echo.addr --relay http://[::1]:3340 --relay-only --network-label local-relay connect --n 20 --out docs\spikes\reports\iroh-connect-localrelay.json
```

注 1（路径口径）：`--relay-only` 在拨号前把地址文件里的全部直连地址剥掉、只留
中继 URL（报告 note：`dial address held 1 relay URL(s), direct addresses stripped
before dialing`），所以**拨号和握手字节只能走中继**——这是构造保证，不是打洞
结果。但 iroh 在握手后可以自由升级路径：地址文件里被剥掉的只是控制端的拨号候选，
被控端握手时仍会通告自己的直连地址，于是同机的直连路径毫秒级内建立并把选中路径
切了过去。`paths()` 是快照：拨号完成瞬间采样往往还没标记选中（1/20），而一次环回
往返之后再采样，20/20 都已经是直连。**"从中继升级回直连"被这两个采样直接证实，
且速度快于一次回环往返**——这正是设计文档 7.2 换网条目里那个待验证机制的行为
证据（在换网场景下是否同样快速，仍待用户执行第 4 节步骤）。

注 2：本地中继的 dial 比回环基准更快，两个原因：回环基准是 `relay disabled` +
`0.0.0.0` 绑定，dial 内含直连候选的路径选择/打洞等待；中继拨号只是到本地中继的
一条纯 TCP 连接，没有打洞阶段。两列都是同机量级，不能当网络性能。

注 3：host 端点修了一处：带中继启动时要等 `endpoint.online()`（最多等 10 秒，
超时报错退出、不写地址文件）再写地址文件，否则文件里只有 IP 没有 relay URL
（`--relay-only` 无从谈起）。

## 2. 直连比例

| 网络 | 直连比例 | 说明 |
|---|---|---|
| 回环（同机，无 NAT） | 100%（via_relay 0/20） | Task 12 基准 |
| 本地中继 | 拨号被迫走中继，**但会话 100% 升级回直连**（结束重采样 20/20 direct） | `--relay-only` 只约束拨号；iroh 随后自寻直连并升级，见第 1 节注 1 |
| 公共中继 | 同上机制（该 JSON 只记录了拨号时快照 via_relay=true；结束采样未记录，按第 3 节解释） | 公共中继只跑一次，未重跑 |
| 跨 NAT | **未验证**：`wsl --status` 返回"未安装适用于 Linux 的 Windows 子系统"，本机没有 WSL2 发行版；按控制器裁定不安装 WSL2。手机热点变体待用户执行。 | iroh 在真实跨 NAT 下的直连成功率仍是设计文档 7.2 的【待验证】项 |

对 7.2 的含义：在"存在可用直连路径"的前提下，iroh 从中继升级回直连的行为得到
证实且代价极小（同机毫秒级）。**真实跨 NAT 下打洞失败的覆盖率**（也就是"剩下
必须靠中继兜底"的比例）仍未验证，维持【待验证】。

## 3. 中继吞吐

4 条并行单向流、256 KB 分块、默认接收窗口（探针默认 `DEFAULT_STREAM_WINDOW_KB = 64`，
非 iroh 出厂的 ≈1.2 MiB 默认；与 Task 12 的回环 `--streams 4` 基准同参）。
**先读口径再读数字**：`--relay-only` 强制的是拨号和握手；一旦 iroh 找到可用直连路径
（同机必然找到），它就升级过去。重采样的 `path_end` 说明这些运行的稳态路径已经是
直连——所以下面的"中继运行"吞吐是**这些连接的上界，不是纯中继路径的稳态吞吐**。
纯中继稳态吞吐在本机测不到（单机必然存在直连路径），要量它需要在不能直连的两台
机器间进行（本任务没有这个条件；公共中继按计划只许跑一次）。

| 网络 | 吞吐 | 路径采样（拨号时 → 结束时） | writer_errors | 报告 |
|---|---|---|---|---|
| （对照）回环直连 | 1410 Mbps（10 s 末值；Task 12 报告 p50 1410.1） | direct → direct | 0 | `iroh-tp-loopback-s4.json`（Task 12） |
| 本地中继 | 1047 Mbps（10 s 末值；p50 943.3，mean 939.6） | relay → **direct**（JSON 内有 "PATH UPGRADED TO DIRECT" note） | 0 | `iroh-tp-localrelay.json`（本次重跑） |
| 公共中继 | 1062 Mbps（20 s 末值；p50 1016.1，mean 996.8，max 1071.5） | relay → 未记录（该 JSON 只记录了拨号时快照；按第 1 节注 1 的机制，结束路径几乎可以断定也是 direct；公共中继只许跑一次，未重跑） | 0 | `iroh-tp-n0relay.json`（Task 14 首轮） |

命令：

```text
iroh-relay --dev                                                                                      ← 本地中继，dev 模式：纯 HTTP、端口 3340、不做 TLS、不做 QUIC 地址发现
target\release\iroh-probe.exe host --addr-out target\host-lr-sink.addr --relay http://[::1]:3340 --mode sink --sink-streams 4
target\release\iroh-probe.exe ctrl --addr-file target\host-lr-sink.addr --relay http://[::1]:3340 --relay-only --network-label local-relay throughput --streams 4 --chunk-kb 256 --seconds 10 --out docs\spikes\reports\iroh-tp-localrelay.json

target\release\iroh-probe.exe host --addr-out target\host-n0-sink.addr --relay default --mode sink --sink-streams 4
target\release\iroh-probe.exe ctrl --addr-file target\host-n0-sink.addr --relay default --relay-only --network-label n0-relay throughput --streams 4 --chunk-kb 256 --seconds 20 --out docs\spikes\reports\iroh-tp-n0relay.json
```

安装与启动本地中继的确切命令（iroh-relay 1.7.0，与 iroh 1.7.0 同版；README
"Local testing → dev mode"）：

```text
cargo install iroh-relay --version 1.7.0 --locked --features server   # server 二进制在 server feature 后面
iroh-relay --dev                                                      # 纯 HTTP，监听 [::]:3340（本机 IPv4 回环 127.0.0.1 不通，探测端点统一用 http://[::1]:3340）
```

对 4K 码率（50–150 Mbps）的结论：两个"走中继拨号"的运行分别测得 1047 Mbps
（本地中继）和 1062 Mbps（公共中继，20 秒抽样），都在 4K 码率上限（150 Mbps）的
~7× 以上——但这些数字的稳态路径已升级为直连（见第 3 节口径说明），所以正确的读法
是：**中继拨号/握手路径毫无问题；一旦 iroh 能升级到直连，带宽远超 4K 需求**。
真正的"直连不可用、稳态留在中继"的吞吐仍未测得。设计文档"自托管中继 + 走中继
限码率"的安排不受影响，反而更必要：中继稳态带宽是打洞失败场景的唯一保障。

公共中继用的具体服务器：`--relay default`（iroh 1.7.0 的 N0 预设）内置的默认中继表是
四个 `*.relay.n0.iroh.link` 主机——`use1-1`（北美东）、`usw1-1`（北美西）、`euc1-1`（欧）、
`aps1-1`（亚太），见 iroh 1.7.0 源码 `src/defaults.rs`（旧文档里的
`use1-1.relay.iroh.network` 命名在 1.7 里已不存在）；端点实际选 home relay 时，
这次 20 秒运行选中的服务器是 **`usw1-1.relay.n0.iroh.link`**（host 地址文件里记录的
relay URL，控制端 `--relay-only` 拨的就是它）。

公共中绽数字的局限，解释时必须带上：两端在同一台机器上，中继在境外（
`usw1-1.relay.n0.iroh.link`）；本机探测到公网 IP（略），线路明显不是普通
家庭带宽。这是共享基础设施上的一次 20 秒抽样，不能当作"用户家里经公共中继"
的预期值。

路径重采样的口径（对第 1、2、3 节都适用）：`paths()` 是快照，iroh 会在连接过程中
升级或迁移路径；报告里同时记录拨号时快照和**运行结束前的重采样**（connect 报告的
`via_relay_count`/`via_relay_end_count`、throughput 报告的
`path_dial`/`path_end`、switch 报告的 `via_relay`/`path_end`）。对换网测试而言，
结束时的路径才是要量的量——它说明会话最终落在了中继还是直连上。同机测得的
行为是：拨号和握手走中继，稳态毫秒级升级回直连；`--relay-only` 的保证是
"拨号候选里没有直连"，不是"稳态留在中继"。

## 4. 换网恢复

**未验证（待用户执行换网步骤）**。禁用网卡需要管理员权限并中断本机网络，按控制器
裁定由用户在场时执行；本任务只完成了准备，未触碰任何网卡适配器。已就绪的部分：

- 探针 `switch` 场景：host 每 10 ms 发一条 16 字节带时间戳消息（一条单向流），
  ctrl 记录相邻消息的到达间隔；产出 `SwitchResult { survived, max_gap_ms,
  gaps_over_100ms }`。报告 note 另带：`path_end`（运行结束前重采样的路径，
  说明换网后会话落在中继还是直连——这就是"切换后是否会从中继升级回直连"要看的量）、
  host `system_time_ms` 戳的接收数与倒跳次数（时间戳来自
  `spike_common::system_time_ms`，Unix 毫秒，被控端发送前打戳）。间隔记账是纯函数
  `account_switch_run`，用合成消息序列做了单元测试（TDD，红→绿）：匀速 10 ms 存活、
  中段 410 ms 中断仍存活且计入 max_gap、两次中断计 2、消息提前停发=不存活、
  无消息=不存活、连接提前关闭=不存活、恰好 100 ms 不计入（阈值是严格大于）、
  单条消息无间隔。另有 1 条环回集成测试。
- `tools/switch-network.ps1`：要求管理员（检测通过 WindowsPrincipal 角色）；自动
  选中第一块 "Up" 的物理 802.3 网卡（或 `-AdapterName` 指定）；禁用 → 等 8 秒 →
  重新启用；恢复同时放在 `finally` 安全网里——`catch` 在 Ctrl+C 时不运行而
  `finally` 会运行，因此 Ctrl+C 和脚本内错误都会自动恢复；但 PowerShell 无法
  在强杀进程时执行 `finally`（直接关闭管理员终端、`taskkill` 等），中断的
  8 秒窗口内被强杀会把网卡留在禁用状态——脚本在禁用网卡之前会打印一行手动
  恢复命令，事后在任意管理员终端执行 `Enable-NetAdapter -Name '<网卡名>'`
  并用 `Get-NetAdapter` 确认该网卡状态为 Up；恢复失败时脚本自身也打印手动
  恢复命令并退出非 0。**本任务未执行过这个脚本。**

用户执行步骤（本机前操作，不要经要被禁用的那块网卡远程连进来；一次跑完 5 轮）：

1. 管理员终端 B 先开着待命：`powershell -ExecutionPolicy Bypass -File tools\switch-network.ps1`
   （脚本启动后还有 5 秒确认窗口）。
2. 终端 A（普通权限，仓库根目录）起被控端：
   `target\release\iroh-probe.exe host --addr-out target\host.addr --relay default --scenario switch`
3. 终端 A 起控制端（直连一轮）：
   `target\release\iroh-probe.exe ctrl --addr-file target\host.addr --relay default switch --seconds 60 --out docs\spikes\reports\iroh-switch.json`
4. **控制端启动后第 20 秒**，在终端 B 回车执行脚本（禁用 8 秒后自动恢复）。
5. 控制端结束后读报告里的 `survived` / `max_gap_ms` / `gaps_over_100ms`。
6. `--relay-only` 再跑一轮（控制端加 `--relay-only --relay default`，host 不变；
   注意 host 地址文件要含 relay URL——host 用 `--relay default` 启动即可）。
7. 直连、`--relay-only` 各重复共 5 次，把 5 次的 `survived`/`max_gap_ms` 记入
   本文第 4 节（现在的"未验证"位置）。

已知局限（执行结果解释时要写明）：两个端点在同一台机器上时，被禁用的网卡让两个
端点同时换路——这是"同机换网"，和真实的"手机从 Wi-Fi 切到蜂窝"不完全一样。

## 5. 对照设计文档的通过标准（7.11/7.2 相关四项）

| 项 | 状态 | 数字 / 去向 |
|---|---|---|
| 首帧时间分布 | 有数据（回环 + 本地中继；真实网络未测） | 第 1 节 first_byte_ms：回环 p50 7.73 / p95 12.46 ms；本地中继（拨号走中继，稳态升级直连）p50 3.34 / p95 9.30 ms |
| 直连比例 | 有数据（回环 100% 直连；中继拨号运行 100% 升级回直连）；**跨 NAT 未验证** | 第 2 节 |
| 中继吞吐 | 部分有数据：中继拨号/握手路径确认可用；**稳态中继吞吐未测得**（同机毫秒级升级直连，见第 3 节口径）；两个中继运行的上界 1047 / 1062 Mbps | 第 3 节 |
| 换网恢复时间 | 未验证（待用户执行换网步骤）；机制的一半（"切换后从中继升级回直连"）已由路径重采样证实其行为存在，速度待第 4 节数字 | 第 4 节（含执行步骤） |

设计文档 7.2 的回写：换网恢复保持【待验证】并注明"待用户执行换网步骤"；中继
一句按第 3 节的口径改写（拨号走中继可行 + 升级行为 + 稳态中继吞吐未测得）；
直连成功率（真实跨 NAT）与 `portmapper_config` 支持范围仍为【待验证】（本次未
验证 NAT，未测端口映射）。
