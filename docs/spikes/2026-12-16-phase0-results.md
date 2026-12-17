# Phase 0 环境记录（2026-12-16）

## 工具链

- rustc：`rustc 1.100.1 (20ddd0171 2026-11-25)`
- cargo：`cargo 1.100.1 (3acc79c0c 2026-11-05)`
- 工具链：`stable-x86_64-pc-windows-msvc`（rustup 默认，rustfmt / clippy 已装）
- MSVC：VS 2022 Build Tools `VC/Tools/MSVC/14.44.35207`
- Windows SDK：`10.0.26100.0`

## 依赖版本（Cargo.lock 实际锁定）

- `windows` 0.101.0（features：`Win32_Graphics_Dxgi`、`Win32_Graphics_Direct3D`、`Win32_Foundation`、`Win32_System_Com`）
- `wgpu` 30.0.2
- `serde_json` 1.0.157

## Step 5：`cargo run -p toolchain-check` 输出原文

```json
{
  "dxgi_adapters": [
    {
      "adapter_luid": "00000000-0000f90f",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-000172a4",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-0000fd43",
      "name": "Microsoft Basic Render Driver",
      "vendor_id": 5140
    }
  ],
  "rustc": "rustc 1.100.1 (20ddd0171 2026-11-25)",
  "wgpu_adapters": [
    {
      "backend": "Vulkan",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "Cpu",
      "name": "Microsoft Basic Render Driver"
    },
    {
      "backend": "Gl",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    }
  ]
}
```

结论：DXGI 与 wgpu 均枚举到 `Intel(R) Arc(TM) 130T GPU (16GB)`（vendor_id 32902 = 0x8086 Intel），
wgpu 存在 `Dx12` 后端适配器，满足 Phase 0 验证预期。

## iroh 探针：优先级、停止发送、数据报（Task 13）

三个场景全部 `--release` 双进程跑在同一台机器的环回上（`network_label=loopback`，
数字不能当成网络性能）。两进程共享同一系统时钟：单程延迟用消息体里的
`spike_common::system_time_ms`（被控端写前打戳、控制端读后打戳），数据报 RTT 用
控制端进程内 `Instant`。三个报告都记录了 `timer_resolution_1ms=true`
（`timeBeginPeriod(1)`：tokio 定时器在 Windows 默认 ~15.6ms 粒度下会把 10ms/5ms/2ms
的节奏拉长到 ~64Hz，探针全程把系统计时分辨率提到 1ms）。注：Task 12 的已提交数字
是在未提高计时分辨率时测的（该守卫是进程级的，2026-12-17 才加入）；那三个场景
没有 <16ms 的定时器节奏，影响可忽略。每轮测量前用 tasklist 确认
60 秒无 cargo.exe/rustc.exe/iroh-probe.exe/media-loop*.exe（15s 轮询），运行期间复查
均为 0。

### 1) 流优先级（priority）

命令（host 先启动）：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario priority
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled priority --bulk-streams 8 --seconds 10 --out docs/spikes/reports/iroh-priority-loopback.json
```

被控端开 8 条 bulk 流灌满链路，另一条流每 10ms 发一条 64 字节消息
（序号 + 发送时间戳），控制端算单程延迟；两轮各 ~990 个样本（count 996/986）：

| 轮次 | p50 (ms) | p95 (ms) | mean (ms) | max (ms) |
|---|---|---|---|---|
| 全部默认优先级 | 1.983 | 7.693 | 2.700 | 23.529 |
| 延迟流 `set_priority(10)` | 2.220 | 9.400 | 3.187 | 28.593 |

**结论（按要求写明）：优先轮没有变好，反而一致地略差**（p95 比值 1.22；单独重复跑
一轮复现同样方向：default p50 1.374/p95 5.531，prioritized p50 2.372/p95 10.595，
排除了轮次顺序/温漂的解释——第一轮在热身后反而更快）。noq 1.7 的调度器语义是
"高优先级流的排队数据总是先发"，但在这个 8 流饱和 + 环回 ~1.4Gbps 的条件下，
`set_priority(10)` 没有降低 64B 消息的单程延迟。对 7.3 的影响：QUIC 流优先级
不能指望零成本生效，媒体层必须准备在应用层自己做优先级排队（例如独立连接、
或验证 `set_incremental`/`send_fairness` 等调度参数后再定）。**这个负结果只
适用于本机环回；在 7.3 定稿前必须在限速（throttled）或真实网络上复查**——
复查实验需要：一条有瓶颈的路径；两轮都施加高于链路速率的 bulk 负载，使发送端
持续积压（permanently backlogged）；与本次相同的 ≥600 样本轮次；并把
`network_label` 更新为真实网络标签。

### 2) 停止发送（stop）

命令：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario stop
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled stop --frame-bytes 262144 --seconds 10 --out docs/spikes/reports/iroh-stop-loopback.json
```

被控端每 5ms 开一条新流发一帧（8 字节帧号头 + 262136 字节填充，共 262144），
控制端只读 8 字节头，对序号小于最新的流调 `stop(0)`。stop 轮共开 1998 帧，
1997 帧被停（只有最后一帧没被停），0 帧"写完才被停"。

- stop→`stopped()` 观察延迟（控制端调 stop 的时间戳 → 被控端 `stopped()`
  完成的时间戳，共享时钟）：count 1997，**p50 0.354ms，p95 1.486ms**，
  mean 0.514ms，max 6.132ms。
- 字节节省：stop 轮被控端实际写出 21.9%（按 8KiB 分块计数；快照在最后一帧
  排空之前，是下界），**bytes_saved_percent = 78.1**。对照轮（不停止，控制端
  必须整读每一帧）：1998/1998 帧全部写满，written_percent = 100.0——不停止的
  代价就是每一帧都要推完。
- 未被停止的流完整到达：**true**（stop 轮最后一帧 262144 字节全部到达且逐字节
  校验通过；对照轮 1998/1998 帧完整）。

**结论**：停止发送在环回上"迟到作废"成立——过时帧的 `stopped()` 亚毫秒级到达
发送端，78% 的字节根本没上线路，且不影响的帧完好无损。7.3 的停止发送设计
可以按计划推进。

### 3) 数据报（datagram）

命令：

```text
target\release\iroh-probe.exe host --addr-out target/host.addr --relay disabled --scenario datagram
target\release\iroh-probe.exe ctrl --addr-file target/host.addr --relay disabled datagram --msgs-per-sec 500 --seconds 10 --out docs/spikes/reports/iroh-datagram-loopback.json
```

**API 确认：iroh 1.7 的 `Connection` 直接暴露 `send_datagram(Bytes)` /
`read_datagram()`（还有 `send_datagram_wait`/`read_many_datagrams`/
`max_datagram_size`），默认开启**——传输配置里 noq 默认
`datagram_receive_buffer_size = Some(…)`；探测到的 `max_datagram_size()` 是
**由路径 MTU 推导、随路径和运行变化的值**：两次环回运行分别测得 1414 和 1162；
真实路径上通常更小（≈1200），鼠标轨迹数据报的载荷预算要按 ~1200 留。
无需额外传输配置即可使用。因此走数据报 ping-pong（500 msg/s，64 字节，
被控端原样回显），RTT 用控制端进程内 `Instant` 计时：

- RTT：count 4992（10 秒窗口内实际发出的全部 4992 条都收到回显并被计时），
  **p50 0.324ms，p95 1.277ms**，mean 0.441ms，max 4.522ms。（该报告 JSON 在
  fix round 1 中随 note 文案更新重新生成过；重测数字与首轮同量级。）
- 丢包：0/4992（环回），本地 `send_datagram` 无失败。

**结论**：iroh 1.7 数据报可用且环回 RTT 亚毫秒级，鼠标轨迹可以直接走
`send_datagram`；不需要回退到"每条消息一条流"的方案
（该回退路径已实现：`StreamPerMessage`，仅在 `max_datagram_size()=None` 时启用；
**本机未执行，未验证**）。
