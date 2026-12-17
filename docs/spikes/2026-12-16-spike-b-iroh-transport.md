# Spike B：iroh 传输——中继与换网（2026-12-16/17，Task 14）

两进程探针 `spikes/iroh-probe`（`host` 被控端 / `ctrl` 控制端），全部 `--release`
双进程跑在同一台机器（Windows 11，1 GbE + Wi-Fi 7，家用路由 NAT 后，无第二台机器）。
除 Task 12 已提交的回环基准外，每轮测量前用 `tasklist` 确认 60 秒内无
`cargo.exe`/`rustc.exe`/`iroh-probe.exe`/`media-loop*.exe`（15 s 轮询），本轮测量期间
复查均为 0。原始报告在 `docs/spikes/reports/`（每份报告都带 `cli args` 原文、
`build profile: release`、`network_label` 和 `measured_at_system_ms`）。

**先说清两类数字的含义**：

- **本地中继**（`iroh-relay --dev`，本机 3340 端口）：两端和中继全在同一台机器上，
  数字是**中继代码路径的上限，不含真实网络**。
- **公共中继**（N0 运营的 `use1-1.relay.iroh.network`）：真实的互联网共享基础设施，
  与他人共享。按计划**只跑了一次、只跑了 20 秒**，数字是一次抽样，不是统计。

## 1. 建连时间分布

| 网络 | dial p50 / p95 (ms) | 首字节 p50 / p95 (ms) | via_relay | 报告 |
|---|---|---|---|---|
| 回环（`--relay disabled`） | 6.14 / 9.31 | 7.73 / 12.46 | 0/20（全直连） | `iroh-connect-loopback.json`（Task 12） |
| 本地中继（`--relay-only`） | 1.98 / 3.56 | 2.58 / 4.13 | 20/20 | `iroh-connect-localrelay.json`（本次） |
| 公共中继 | 未测——Task 14 只要求公共中继上的 20 秒吞吐；对共享基础设施不做多余负载 | — | — | — |
| 跨 NAT | 未验证（本机未装 WSL2，见第 2 节；手机热点待用户执行） | — | — | — |

命令（host 先启动；本地中继 `iroh-relay --dev` 先于两行命令启动，见第 3 节）：

```text
target\release\iroh-probe.exe host --addr-out target\host.addr --relay disabled --mode echo          ← Task 12 回环基准
target\release\iroh-probe.exe ctrl --addr-file target\host.addr --relay disabled connect --n 20 --out docs\spikes\reports\iroh-connect-loopback.json

target\release\iroh-probe.exe host --addr-out target\host-lr-echo.addr --relay http://[::1]:3340 --mode echo
target\release\iroh-probe.exe ctrl --addr-file target\host-lr-echo.addr --relay http://[::1]:3340 --relay-only --network-label local-relay connect --n 20 --out docs\spikes\reports\iroh-connect-localrelay.json
```

注 1：`--relay-only` 在拨号前把地址文件里的全部直连地址剥掉、只留中继 URL
（报告 note：`dial address held 1 relay URL(s), direct addresses stripped before
dialing`），所以 20/20 走中继是"逼"出来的构造结果，不是打洞结果。

注 2：本地中继的 dial 比回环基准更快，两个原因：回环基准是 `relay disabled` +
`0.0.0.0` 绑定，dial 内含直连候选的路径选择/打洞等待；中继路径只是到本地中继的一条
纯 TCP 连接，没有打洞阶段。两列都是同机量级，不能当网络性能。

注 3：host 端点这次修了一处：带中继启动时要等 `endpoint.online()` 再写地址文件，
否则文件里只有 IP 没有 relay URL（`--relay-only` 无从谈起）。

## 2. 直连比例

| 网络 | 直连比例 | 说明 |
|---|---|---|
| 回环（同机，无 NAT） | 100%（via_relay 0/20） | Task 12 基准 |
| 本地中继 | 0%（via_relay 20/20） | `--relay-only` 强制；非打洞结果 |
| 公共中继 | 0%（`--relay-only` 强制；via_relay 见第 3 节） | 同上 |
| 跨 NAT | **未验证**：`wsl --status` 返回"未安装适用于 Linux 的 Windows 子系统"，本机没有 WSL2 发行版；按控制器裁定不安装 WSL2。手机热点变体待用户执行。 | iroh 在真实跨 NAT 下的直连成功率仍是设计文档 7.2 的【待验证】项 |

## 3. 中继吞吐

4 条并行单向流、256 KB 分块、默认接收窗口（与 Task 12 的回环 `--streams 4` 基准同参）：

| 网络 | 吞吐 | via_relay | writer_errors | 报告 |
|---|---|---|---|---|
| （对照）回环直连 | 1410 Mbps（10 s 末值；Task 12 报告 p50 1410.1） | false | 0 | `iroh-tp-loopback-s4.json`（Task 12） |
| 本地中继（代码路径上限） | 1212 Mbps（10 s 末值；p50 1230.0，mean 1180.5） | true | 0 | `iroh-tp-localrelay.json`（本次） |
| 公共中继 | 1062 Mbps（20 s 末值；p50 1016.1，mean 996.8，max 1071.5） | true | 0 | `iroh-tp-n0relay.json`（本次，仅此一次） |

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

对 4K 码率（50–150 Mbps）的结论：本地中继 ≈1212 Mbps、公共中继 ≈1062 Mbps
（20 秒抽样），都在 4K 码率上限（150 Mbps）的 ~7–8× 以上，**中继路径带宽本身
不是 4K 的瓶颈**——瓶颈会是中继的真实部署位置/带宽成本，所以自托管中继按设计
文档走限码率仍然是必要的。

公共中绽数字的局限，解释时必须带上：两端在同一台机器上，中继在境外（
`usw1-1.relay.n0.iroh.link`），每个字节都要出一次广域网、进一次广域网（同一条
物理链路承载上行+下行）；本机探测到公网 IP （略），线路明显不是普通
家庭带宽。这是共享基础设施上的一次 20 秒抽样，不能当作"用户家里经公共中继"
的预期值；它只说明公共中继路径本身在这个网络环境下跑得动 4K 码率。

## 4. 换网恢复

**未验证（待用户执行换网步骤）**。禁用网卡需要管理员权限并中断本机网络，按控制器
裁定由用户在场时执行；本任务只完成了准备，未触碰任何网卡适配器。已就绪的部分：

- 探针 `switch` 场景：host 每 10 ms 发一条 16 字节带时间戳消息（一条单向流），
  ctrl 记录相邻消息的到达间隔；产出 `SwitchResult { survived, max_gap_ms,
  gaps_over_100ms }`。间隔记账是纯函数 `account_switch_run`，用合成消息序列做了
  单元测试（TDD，红→绿）：匀速 10 ms 存活、中段 410 ms 中断仍存活且计入 max_gap、
  两次中断计 2、消息提前停发=不存活、无消息=不存活、连接提前关闭=不存活、
  恰好 100 ms 不计入（阈值是严格大于）、单条消息无间隔。另有 1 条环回集成测试。
- `tools/switch-network.ps1`：要求管理员（检测通过 WindowsPrincipal 角色）；自动
  选中第一块 "Up" 的物理 802.3 网卡（或 `-AdapterName` 指定）；禁用 → 等 8 秒 →
  重新启用；成功与异常路径都会尝试恢复，恢复失败时打印手动恢复命令并退出非 0。
  **本任务未执行过这个脚本。**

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
| 首帧时间分布 | 有数据（回环 + 本地中继；真实网络未测） | 第 1 节 first_byte_ms：回环 p50 7.73 / p95 12.46 ms；本地中继 p50 2.58 / p95 4.13 ms |
| 直连比例 | 有数据（回环 100% 直连；中继运行 0%）；**跨 NAT 未验证** | 第 2 节 |
| 中继吞吐 | 有数据（本地中继 1212 Mbps = 代码路径上限；公共中继 1062 Mbps，20 秒一次性抽样） | 第 3 节 |
| 换网恢复时间 | 未验证（待用户执行换网步骤） | 第 4 节（含执行步骤） |

设计文档 7.2 的回写：仅更新了本次回答了的条目（中继吞吐上限一句）；换网恢复保持
【待验证】并注明"待用户执行换网步骤"；直连成功率（真实跨 NAT）与
`portmapper_config` 支持范围仍为【待验证】（本次未验证 NAT，未测端口映射）。
