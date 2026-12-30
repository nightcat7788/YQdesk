# YQdesk 0.5 视频、输入与传输评审

**优先解决两个问题。** 用户需要知道当前会话是否真的走了 GNB 内网。开发者需要知道卡顿发生在发送、网络、解码还是显示。先统一路径和帧时间的统计口径，再决定是否提高码率、减少拷贝或改变调度。

评审基于 YQdesk 本地工作树和 open-remote 的 [cde297e](https://github.com/pepedd864/open-remote/tree/cde297effcdcad1f51556e9c8cffcb93df3fd3d2) 源码。下文引用历史试点数据，未在相同设备上实测两个产品的速度。路径分析保留首轮审查背景。当前候选验收按[双线路策略](../network-dual-mode-routing.md)及[下一版计划](../YQDESK_0.5_RC1_PLAN.zh-CN.md)执行。

## 1. 先确认 GNB 承载了这次会话

YQdesk [识别 GNB 地址段](../../crates/yq-core/src/transport/route.rs#L103-L118)，[查询 QUIC 路径](../../crates/yq-core/src/transport/controller.rs#L1473-L1485)时若尚无选中项，会取第一条候选。切换期间，候选与实际路径可能不同。[升级逻辑](../../crates/yq-ffi/src/p2p_upgrade.rs#L153-L209)已检查开关、当前对端和探测结果。需要让界面和性能统计都能区分以下证据。

| 已知事实 | 用户看到的状态 | 统计处理 |
| --- | --- | --- |
| 已分配虚拟地址 | 已分配地址 | 无会话数据 |
| 本机组网进程运行 | 内网运行中 | 无会话数据 |
| 当前对端的有效探测成功 | 内网可用 | 继续显示正在使用的路径 |
| 已选中当前对端匹配的 GNB 地址 | 正在使用 GNB 内网 | 新起一段 GNB 统计 |
| 选中项消失或发生重拨 | 正在确认线路 | 暂停旧线路采样，恢复后显示实际路径 |
| 实际选中 LAN、普通直连或中继 | 显示对应线路，按需解释回退原因 | 各自单独计数 |

GNB 虚拟地址只能说明覆盖网络的入口。声称底层点对点直达还需要 GNB 自身的转发证据。参考 open-remote 对 [WebRTC 已选候选对](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/internal/viewer/route_stats.go#L42-L90)和[不同来源指标有效期](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/remote_stats_tracker.dart#L50-L133)的处理，建议为每次实际换路分配序号。过期回调按序号丢弃，重置带宽探测和延迟窗口，保留跨线路的整场中断时长。

[当前 HUD](../../crates/yq-ffi/src/controller_host.rs#L1637-L1705)从解码字节率换算码率，缺失的 RTT 可显示为零。详情页应标明“解码码率”，未知延迟显示“测量中”。在同一接口、同一方向统计实际流量，单列视频净载荷、纠错与重传开销，避免把虚拟网卡和物理网卡的流量相加。诊断默认只记录路径类别、序号、时间和计数。

## 2. 帧在哪里等

| 位置 | 现有行为与风险 | 0.5 实验 |
| --- | --- | --- |
| 捕获与编码 | [发送端](../../crates/yq-core/src/media/send.rs#L828-L921)的 `queue_us` 覆盖采集到开始编码的等待。[自适应任务](../../crates/yq-core/src/media/send.rs#L1547-L1673)已调节发送策略。 | 分开记录编码前等待、编码耗时、发送等待和确认速率。静止桌面保留精细刷新。滚动时按排队时长在编码前跳过过期采样，保护参考帧。 |
| 纠错与组帧 | [生产发送配置](../../crates/yq-ffi/src/controlled_host.rs#L1216-L1234)采用[自动纠错，初始冗余为零](../../crates/yq-core/src/media/fec.rs#L54-L81)。发生冗余时，[FEC 路径](../../crates/yq-core/src/media/send.rs#L1210-L1236)分配分片并复制数据，分辨率、码率和并发都会影响开销。 | 对比每帧分配量、内存峰值、恢复成功率和编码线程占用。确认分配是瓶颈后，再试有容量上限的分片复用池，保留现有纠错策略。 |
| 接收与解码 | [解码槽](../../crates/yq-core/src/media/slot.rs#L139-L209)可直接交付给等待的解码器，忙时只保留最新待解帧。 | 保留[交接编码缓冲所有权](../../crates/yq-core/src/transport/controlled.rs#L1589-L1598)、[直接读入目标缓冲](../../crates/yq-core/src/transport/controller.rs#L1689-L1733)及解码槽设计。分别计数迟到、过期、覆盖、缺参考帧和等待关键帧，按帧序号追踪下一次有效恢复。 |
| Windows 显示 | [提交记录](../../crates/yq-core/src/media/recv.rs#L1069)用于[计算 FPS](../../crates/yq-core/src/media/recv.rs#L1369-L1374)。[纹理释放](../../crates/yq-platform-windows/src/flutter_present.rs#L261-L280)提供消费反馈，[超过 200 ms 未确认](../../crates/yq-core/src/media/recv.rs#L1147-L1173)可用提交时间估计。 | 分列提交、消费确认和超时估计的样本数与间隔。真实屏幕响应另用高速摄影校准，避免将纹理释放时间等同于面板刷新时间。 |
| Flutter 与 Android | [状态轮询](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart#L614-L626)约 200 ms 一次，[无变化跳过解析](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart#L890-L931)。Windows [纹理通知](../../app_flutter/windows/runner/yq_video_texture.cpp#L500-L512)独立运行。Android 约 8 ms 检查一次，[复制后异步投递](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart#L1704-L1779)，视频和音频在途上限分别为 3 和 6。 | 分别测 JSON 解析、界面构建与光栅耗时、每秒复制字节、平台通道等待。先缩小状态更新范围。仅在复制占比显著时试原生缓冲交接，要求归还确认、断开清理、队列上限和旧路径回退。 |

open-remote 将[编码前积压控制](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/internal/agent/capture_flow.go#L42-L83)、[码率决策](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/internal/agent/bitrate_update.go#L70-L120)和[接收端过期帧处理](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/internal/viewer/frame_queue.go#L33-L70)分开。YQdesk 可以沿用这种分工。发送端有持续画面需求且确认速率稳定时才逐级探高，出现持续排队或 RTT 上升时先收缩。局域网直连和 GNB 跨网分别记录探高后的收益与恢复时间。只凭内网标签提高上限会掩盖底层绕行、主机过载和弱网。

显示侧可参考 [Flutter 卡顿监测](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/logging/ui_jank_monitor.dart#L40-L78)和[恢复前台时重建基线](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/stream_stall_monitor.dart#L219-L231)。后台时长、主动暂停、静止桌面和活跃画面分别统计。保留 50 ms 下限和三帧规则，沿用 YQdesk [连续停顿判定](../../crates/yq-core/src/media/freeze.rs#L105-L141)，避免一次长停顿拉低观测帧率后，漏掉紧接着的第二次停顿。

## 3. 输入与文件并发

[Flutter 快速输入接口](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart#L1549-L1620)直达 FFI。[Rust 写任务](../../crates/yq-core/src/transport/controller.rs#L934-L966)在[无界通道](../../crates/yq-core/src/transport/controller.rs#L1331)之后按 [2 ms](../../crates/yq-core/src/transport/controller.rs#L159) 窗口合并移动。写入受阻时，合并之前仍可能积压。先在大文件传输期间回放高频移动、拖拽和组合键，采集队列峰值、最老事件年龄、按键到对端执行确认的耗时。

若确认积压，按两个按键或按钮事件之间的连续区间合并移动。绝对坐标保留最新值，相对坐标累计位移。按下、抬起和全部释放保持可靠顺序，释放时清理待发移动。对照 open-remote 的[输入清理](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/remote_screen_input.dart#L104-L158)，覆盖 YQdesk [释放逻辑](../../app_flutter/lib/src/screens/stream_screen.dart#L195-L199)在失焦、转只读、换路和断开时的行为。虚拟键盘入口限 Android 与 iOS 可控制会话，保留[桌面兼容测试](../../app_flutter/test/mobile_keyboard_test.dart)。

## 4. 已有基线与缺口

历史记录《YQdesk Windows pilot validation》对应基于 `6d8d77c62554` 的本地修改版 `0.3.0+3`，便携包 SHA-256 为 `68843f9f1547c8e5f4e9ead1e48bb88db92c2b9d7f4b96b1fdeecd60713813cd`。下表为同机前后两批 release 测试，每组各八次，先逐次计算再取中位数。箭头左侧为旧解码实现，右侧为试点版本。

| [模拟链路](../../crates/yq-core/tests/impaired_stream.rs#L264-L425) | 解码帧数 | 帧间隔 p50，ms | 帧间隔 p99，ms | 最长间隔，ms |
| --- | ---: | ---: | ---: | ---: |
| 2% 丢包，30 ms RTT，约 300 帧 | 209.5 → 263.5 | 15.3 → 15.3 | 189.0 → 139.3 | 514.2 → 279.0 |
| M4，2% 丢包叠加 ±30 ms 抖动，150 帧 | 23 → 24 | 27.2 → 29.4 | 981.4 → 711.6 | 1003.8 → 753.7 |

测试使用 [4 KiB 模拟帧](../../crates/yq-core/tests/impaired_stream.rs#L45-L63)和[模拟编解码与呈现，关闭 FEC](../../crates/yq-core/tests/impaired_stream.rs#L105-L135)。丢包组可能为等待恢复而追加帧。M4 最长间隔的中位数仍超过 750 ms，典型帧间隔增加 2.2 ms。下一步应优先定位抖动下的长停顿。真机编解码、物理显示、GNB 线路和手机功耗仍需单独测量。

## 5. 分阶段验收

1. **路径可信。** 分别验证局域网优先、局域网不通后走 GNB、探测过期、重拨成功、两路失效时停止和断网恢复。每次切换对照已选路径与 HUD，要求误标 GNB 为零、旧线路样本串入新线路为零。把切换开始到首个可消费帧的间隔计入整场体验。
2. **保住现有测试。** 完整 Rust 工作区、Flutter 测试及 release 专项都要通过。[回环测试](../../crates/yq-core/tests/end_to_end_loopback.rs#L74-L90)维持 300 帧至少呈现 290 帧、每帧小于 40 ms、RTT 小于 5 ms。连续停顿和文件夹收发各重复十次，保留失败运行与原始日志，禁止放宽阈值。
3. **分线路做配对测试。** 同一对设备、同一编码器、分辨率、码率上限和输入脚本，按实选的局域网直连、GNB 跨网分组。以 1080p60 为起点，交替运行旧版与候选版，每组至少八对。分别测试文字静止、快速滚动、持续运动、拖拽并传文件，再测 2% 丢包与 M4 抖动。硬件支持时补 4K 和多会话压力测试。
4. **按收益决定默认开关。** 每组报告首帧、帧间隔、输入响应的 p50/p95/p99、最长连续停顿、解码量、文件吞吐、CPU/GPU、内存峰值与移动端功耗。只接受目标场景 p99 改善，且同组最长停顿、输入 p95 和有效帧数的配对中位数无回退的方案。另要求文件校验一致、无卡键、只读模式无输入注入、断开后缓冲回收。证据不足时保留旧策略并标明未测环境。
