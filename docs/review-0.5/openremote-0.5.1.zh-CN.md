# YQdesk 0.5.0 RC1 与 OpenRemote 0.5.1 对比

**建议保留局域网优先、GNB 跨网的两条线路。下一步先让用户在连接失败的地方解决问题，再用两台 Windows 测清楚卡顿发生在哪里。** 对有两台 Windows 和一台 Mac 的用户，OpenRemote 当前最大的功能优势是 Mac 能直接参与桌面会话。YQdesk 最值得强化的是把组网、设备身份、可用线路和实际会话串起来。

本次以 [YQdesk 0.5.0+4 的 Windows 内部构建](rc1-week1.zh-CN.md)和 [OpenRemote v0.5.1 源码](https://github.com/pepedd864/open-remote/tree/82a3a7df26b870534f1a59ce8b622d2416b739a6)为准。后者的发布标签指向 `82a3a7d`，更新了[上次对照](performance.zh-CN.md)所用的 `cde297e`。已核对两边源码、界面样例与发布资料，并实测两版 YQdesk 原生库。未在本机运行 OpenRemote 或进行两款产品的双机竞速。

## 1. 放到现有三台设备上看

| 用户要做的事 | OpenRemote | YQdesk RC1 与建议 |
| --- | --- | --- |
| 在 YQ-NB 连接同网的 YQ-AMD | 可[免账号发现和配对](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/README.zh-CN.md#L318-L320)，两端核对数字。 | 物理 LAN 与 GNB 并存时先试 LAN。保留两种地址，连接前写「局域网可用」「GNB 已分配」或「GNB 可用」，成功后只写「已连接 · 局域网直连」。 |
| 一台 Windows 移到异地 | 设备已加入同一虚拟网络时，可输入组网地址或扫码配对。[账号模式优先 P2P](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/README.zh-CN.md#L52-L56)，可配置自建 TURN。默认预填服务器只负责登录和信令，[不提供中继](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/README.zh-CN.md#L318-L320)。 | 开启 GNB 策略且物理 LAN 不可用时，按当前租约、设备身份和发现结果核验 GNB。双路失败时停止，给出每条线路的原因。保留[禁止公网和应用中继](../network-dual-mode-routing.md#L14-L26)的约束。 |
| Mac 参与远程桌面 | [Apple Silicon Mac 支持主控和被控](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/README.zh-CN.md#L283-L295)，具体能力受系统版本与授权限制。 | [桌面能力判断](../../app_flutter/lib/src/models/device_directory.dart#L184-L208)当前允许 Windows、Android 主控，已知 Mac 目标禁用桌面。对端支持并授权时将终端、文件前置。先确认 Mac 芯片和系统版本，后续优先做 Mac 控制 Windows。 |

OpenRemote 也支持经外部组网软件连接。YQdesk 的差异在于随包提供 OpenGNB 与 Wintun、[核验连接候选](../../crates/yq-ffi/src/gnb_dial.rs#L436-L643)、[限制会话路径](../../crates/yq-ffi/src/intranet.rs#L101-L116)并解释失败原因。连接成功时，OpenRemote 读取[实际选中的 ICE 地址对](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/internal/viewer/route_stats.go#L42-L87)，YQdesk 读取 QUIC 当前路径。**「GNB 跨网」只能证明会话用了专网地址。** 底层是否已点对点打通，需要额外的[双端证据](gnb-pair.zh-CN.md)。

## 2. 最值得借鉴的界面与交互

对照 [OpenRemote 设备页](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/assets/screenshots/zh/hero.webp) 和 YQdesk 的[设备卡布局](../../app_flutter/lib/src/screens/devices_screen.dart#L1658-L1677)，建议保留雾白与石板灰配色，优先减少争夺注意力的标签。两种地址都要看得清，连接前只说明可用性。

| 环节 | OpenRemote 的做法 | YQdesk 下一步 |
| --- | --- | --- |
| 首次启动 | [登录与局域网配对](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/apps/openremote/lib/pages/landing.dart#L55-L76)直接可见。 | 保留[默认仅主动连接](../../app_flutter/lib/src/screens/access_setup_screen.dart#L106-L145)。保存访问设置后提供「查找附近设备」「加入 GNB 专网」。 |
| 选择设备 | [桌面列表](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/apps/openremote/lib/pages/all_devices.dart#L30-L80)按电脑、手机分组，进入[详情](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/apps/openremote/lib/pages/device_detail.dart#L144-L178)后集中操作。 | 保留[卡片上的一键连接](../../app_flutter/lib/src/screens/devices_screen.dart#L1945-L1969)。同一页保留一个搜索入口，名称、在线状态、首选可用线路和主操作优先。IP 分行标明用途，协议和硬件详情可展开。移除连接前的[「低延迟就绪」](../../app_flutter/lib/src/screens/devices_screen.dart#L1815-L1822)，避免把协议支持理解成延迟测量。 |
| 未发现设备 | [配对页](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/apps/openremote/lib/lan_ui.dart#L378-L458)区分搜索中、搜索异常、列表为空和地址连接失败。 | [当前扫描空状态](../../app_flutter/lib/src/screens/assist_screen.dart#L1526-L1562)可接入已有物理网卡、信标检查。发现关闭就给「开启发现」，信标异常给「网络诊断」，正常但无设备给「输入地址」。 |
| 连接失败 | [会话错误操作](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/apps/openremote/lib/pages/session.dart#L628-L658)根据状态提供验证码或重连等操作。 | [会话层仍按中文关键词判断](../../app_flutter/lib/src/screens/stream_screen.dart#L2709-L2713)。改用[已有的原因码](../../app_flutter/lib/src/models/connection_trace.dart#L23-L48)选择操作，兼容旧客户端。用户不必回到设置中自行找线索。 |

**建议的失败操作**　GNB 未运行时打开组网检查，租约过期时重新验证，目录故障时允许查看附近设备。授权拒绝、身份改变、用户取消时停止，不通过换线重试。保持手机专用虚拟键盘，桌面工具栏不增加该开关。

## 3. 画面流畅度和操作延迟

| 机制 | OpenRemote | YQdesk |
| --- | --- | --- |
| 拥塞时怎样调画质 | 在直连的有效反馈窗口内，[结合队列、发送预算和丢帧](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/internal/agent/sender_adaptation.go#L412-L458)决定是否调档。 | Windows 的[发送参数](../../crates/yq-ffi/src/controlled_host.rs#L105-L174)只在「流畅 + YUV420」启用 V2 画质自适应。高清、原画和 YUV444 关闭该控制器。传输层仍有 [BBR3](../../crates/yq-ffi/src/intranet.rs#L104-L111)。 |
| 画面排队和丢包 | [按画面组检查排队时间](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/internal/agent/sender_pacer.go#L564-L596)，[给重传与纠错设置预算](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/internal/agent/protection.go#L13-L35)，保留新画面和音频的机会。 | 采集与编码阶段[保留最新帧](../../crates/yq-core/src/media/send.rs#L479-L480)，普通帧、关键帧有[不同的写入等待上限](../../crates/yq-core/src/media/send.rs#L103-L142)。自动 FEC 已有[拥塞抑制逻辑](../../crates/yq-core/src/media/send.rs#L1702-L1764)。 |
| 点击是否生效 | [本次发布](https://github.com/pepedd864/open-remote-releases/releases/tag/v0.5.1)增加绝对坐标点击的补发和去重，并测量点击到画面变化。 | [鼠标移动与其他输入](../../crates/yq-core/src/transport/controller.rs#L970-L1042)分开处理。首次输入回执确认对端成功注入，首帧事件确认纹理提交。仍需测量每次点击到主控画面变化的时间。 |

[OpenRemote 官方测量](https://github.com/pepedd864/open-remote/blob/82a3a7df26b870534f1a59ce8b622d2416b739a6/README.zh-CN.md#L89-L222)使用 Mac 主控、Windows 被控，目标 2560 × 1440、60 FPS。每个场景一轮，动态采样 20 秒。正常和轻度丢包数据来自 0.5.0，后两项来自 0.5.1 候选版。

| 场景 | 实际显示 FPS | 最长画面间隔 | 点击回显 P95 | 平均接收速率 |
| --- | ---: | ---: | ---: | ---: |
| 正常 LAN | 57.70 | 74 ms | 67 ms | 28.69 Mbps |
| 双向各丢包 3% | 51.00 | 126 ms | 95 ms | 21.12 Mbps |
| 双向各丢包 10%，额外 80 ms RTT | 57.80 | 127 ms | 144 ms | 10.76 Mbps |
| Windows 上行 5 Mbps | 51.50 | 140 ms | 160 ms | 4.16 Mbps |

**暂不能给出两款软件的速度排名。** 例如，重度丢包时帧率接近目标，点击回显 P95 却达到 144 ms。两组测试版本不同且只有单轮数据，不能据此推断重度丢包比轻度丢包更流畅。YQdesk 已通过 51 项 Release 视频测试，[现有门槛](../YQDESK_0.5_RC1_PLAN.zh-CN.md#L48-L53)中 300 帧合成回环至少呈现 290 帧、每个呈现帧小于 40 ms、RTT 小于 5 ms。这些是回归条件，不能拿来对比点击回显 P95。

## 4. 内存、启动和分发体积

用[项目采样脚本](../../tools/bench-ffi-idle.py)在本次 Windows 主机上从两套已核对 SHA-256 的便携包加载 DLL。每版 9 个独立进程，交替先后顺序，使用临时配置。首份快照之后空闲 6 秒，每 200 ms 轮询一次。下表取中位数，见[18 份原始样本与版本散列](rc1-week1-idle-comparison.json)。

| YQdesk 原生层指标 | 上一版蓝灰构建 | RC1 第 1 周 |
| --- | ---: | ---: |
| 首份状态快照 | 53.34 ms | 52.58 ms |
| 私有内存增量 | 1.98 MiB | 1.96 MiB |
| 常驻内存增量 | 7.16 MiB | 6.95 MiB |
| 新增线程 | 6 | 6 |
| 30 次轮询累计调用时间 | 941.8 µs | 1,003.8 µs |

两版私有内存区间分别为 1.96–2.11 和 1.93–2.08 MiB，差异很小。各版首轮快照为 757.52 与 1,125.47 ms，均保留在样本中。单次慢启动的来源未确定。此测量不含 Flutter 整体启动、后台服务、显存和真实会话，不能代表整机占用。OpenRemote [发布记录](https://github.com/pepedd864/open-remote-releases/releases/tag/v0.5.1)说明配套升级后，桌面文件和终端改为按需连接，空闲常驻连接从 4 条减至 2 条。缺少两款程序在同机的完整进程内存结果。

| Windows x64 下载体积 | YQdesk 0.5.0+4 | [OpenRemote v0.5.1 发布资产](https://api.github.com/repos/pepedd864/open-remote-releases/releases/tags/v0.5.1) |
| --- | ---: | ---: |
| 安装器 | 21.81 MiB | 22.74 MiB |
| 便携 ZIP | 42.35 MiB | 29.60 MiB |

YQdesk 的 ZIP 中，GNB 目录压缩后约 1.09 MiB，原生库、服务和 CLI 合计约 28.39 MiB。应先分析三个 Rust 交付文件的重复依赖与压缩方式，保留完整组网组件。两端捆绑范围不同，包大小无法说明运行内存。两款 Windows 安装器当前均未签名，见 [OpenRemote 说明](https://github.com/pepedd864/open-remote-releases/releases/tag/v0.5.1)和[本项目构建记录](rc1-week1.zh-CN.md)。

## 5. 建议的执行顺序

1. **P0 · 连接失败能原地处理。** 用原因码决定下一步。让 YQ-NB 和 YQ-AMD 在 LAN、GNB 同时可用时双向连接，确认界面始终只显示一条实选线路。再验证旧地址复用、身份不匹配、两路均不可用，要求误连与违规换线均为零。
2. **P0 · 建立同条件对照。** 两款软件先在同一对 Windows 上跑 1080p60，共用硬件、编码器、画质和带宽上限。LAN 与经同一 GNB 专网的样本分开，OpenRemote 只有实选地址确实在该专网内才纳入 GNB 组。无法确认就标记不可比。沿用[既有 RC1 计划](../YQDESK_0.5_RC1_PLAN.zh-CN.md#L42-L53)，按场景至少 8 对，保留失败样本。另加 1440p60、5 Mbps 限速和重丢包实验。
3. **P1 · 找出卡顿发生的阶段。** 按实选线路和画质档位关联[接收端统计](../../crates/yq-core/src/media/recv.rs#L211-L261)、发送排队、纠错字节、实际新帧间隔、点击回显 P95、点击命中率与画质。单独统计已确认显示和仅提交的帧。分别测持续滚动、拖拽并发大文件与网络恢复。若高清档有积压，优先验证保分辨率的码率控制，原有断言和画质要求不变。
4. **P1 · 补齐资源和平台数据。** 独立记录冷启动、空闲 10 分钟、会话 30 分钟和 10 次断连后的进程、服务与显存。Mac 现阶段先做[跨网互测](gnb-pair.zh-CN.md)，不将 UDP 成功计为桌面可用。管理员级[安装、驱动、升级与卸载](phase4-lab.zh-CN.md)仍需隔离机验收。
