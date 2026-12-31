# YQdesk 0.5 项目审查

[+27 修复与验证记录](ga-27.zh-CN.md) · [+26 深度审查及原始复现条件](deep-review-26.zh-CN.md) · [设备首页与预览](ga-26.zh-CN.md)

[第 4 周构建验证](rc1-week4.zh-CN.md)记录了计时压力测试、QUIC 弱网对照、长会话内存与降级保护验收。[第 3 周构建验证](rc1-week3.zh-CN.md)记录了弱网停顿、终端增量刷新和 Windows 构建升级。[第 2 周构建验证](rc1-week2.zh-CN.md)记录了界面、失败修复、弱网传输和断线恢复。最新对照见 [YQdesk RC1 与 OpenRemote 0.5.1](openremote-0.5.1.zh-CN.md)，另见[第 1 周构建验证](rc1-week1.zh-CN.md)和[前期性能实测](performance.zh-CN.md)。当前交付的 Windows 客户端仅允许局域网和 GNB，详细策略见[连接方式](../network-dual-mode-routing.md)。

下文保留首轮审查基线。[第二阶段](phase2.zh-CN.md)记录专网缓存、实际线路和打包改动。[第三阶段](phase3.zh-CN.md)记录断线恢复、中继回退和 Windows 安装生命周期验证。

**建议将「连接已打通的内网设备」作为 0.5 的核心任务。** 第一指标是用户选中正确设备、完成授权并看到可操作画面的成功率。第二指标是符合专网条件的会话中，实际选中 GNB 的比例。两者分开统计，避免把中继兜底成功算成专网成功。

[开发计划与发布条件](../YQDESK_0.5_PLAN.zh-CN.md) · [界面与交互](experience.zh-CN.md) · [视频、输入与传输](media.zh-CN.md) · [平台、工具与交付](platforms.zh-CN.md)

## 评审范围与依据

基线为本机 `6d8d77c62554` 及已有的 0.3.0+3 试点工作树，含未提交修改。沿首次启动、受控授权、组网、发现、拨号、换路、显示、输入、会话工具、退出和发布检查关键调用及测试。覆盖 [Flutter](../../app_flutter/lib/main.dart)、[Rust 工作区](../../Cargo.toml)、Windows 原生层、服务、目录与中继、命令行、压力工具和交付流水线。对照 [OpenRemote 固定版本 cde297e](https://github.com/pepedd864/open-remote/tree/cde297effcdcad1f51556e9c8cffcb93df3fd3d2) 的客户端与传输源码。外部项目仅静态阅读。没有进行两款产品的同机速度竞赛、所有平台的实机验收或逐行安全审计。

| 审查面 | 现状与建议 |
| --- | --- |
| 初始授权与主导航 | [首次使用](../../app_flutter/lib/src/screens/access_setup_screen.dart)单独决定是否允许入站。保留默认仅主动连接。GNB 是到达设备的一种路径，加入房间不授予远控权限。新入口复用现有身份和权限对话框。 |
| 账号、房间与自定义配置 | [服务端接口](../../crates/yq-server/src/gnb_api.rs)区分账号与房间，[数据库](../../crates/yq-server/src/db.rs#L708)负责租约分配与回收。房间租约存在 24 小时闲置回收窗口，设备在名单中不能推导出仍然在线。自定义配置由客户端解析，需单独验收地址范围和配置切换。 |
| 客户端与服务 | [组网管理](../../crates/yq-ffi/src/gnb_host.rs)存在本机和服务托管两条路径。[服务运行器](../../crates/yq-service/src/gnb_runner.rs)依赖安装路径。将配置代次、采样时间和组件版本放进快照，防止旧房间状态在新房间出现。 |
| 视频与输入 | [Windows 平台层](../../crates/yq-platform-windows/src/lib.rs)负责采集与硬件互操作。[媒体评审](media.zh-CN.md)列出帧提交、显示确认、纠错、鼠标积压和弱网指标。优先定位连续停顿。 |
| 传文件与远程工具 | 普通文件、剪贴板文件、终端、转发和隐私模式都影响重拨。暂停、取消、确认和继续必须跨重连保留明确语义。详见[状态与恢复矩阵](platforms.zh-CN.md)。 |
| 多个客户端入口 | [Flutter 产品入口](../../app_flutter/lib/main.dart)、[原有桌面程序](../../crates/yq-app-desktop/src/main.rs)和[独立 CLI](../../crates/yq-cli/src/main.rs)并存。本轮只改 Flutter 产品界面。后续将身份校验和路径定义放在共享 Rust 层，独立入口分别做兼容测试。 |
| 基准与发布 | [基准程序](../../crates/yq-bench/src/main.rs)、[质量检查](../../tools/check.ps1)和[发布任务](../../.github/workflows/release.yml)用途不同。版本、提交、安装包、组件清单、真机记录应能互相追溯。 |

## 连接链路审查

1. [发现缓存](../../crates/yq-ffi/src/presence_host.rs#L113)和[租约](../../crates/yq-ffi/src/gnb_host.rs#L325)合成可见的设备信息。节点号、虚拟 IP、九位设备号与 EndpointId 分工不同。只有已识别的 YQdesk 目标进入现有授权流程。
2. [主控任务](../../crates/yq-ffi/src/controller_host.rs#L537)调用 [dial_once](../../crates/yq-ffi/src/controller_host.rs#L1773)，再按[目标类型分流](../../crates/yq-ffi/src/gnb_dial.rs#L385)。`auto` 与 `gnb_first` 目前共享专网直拨资格条件。`standard` 跳过专网直拨。新导航尊重该设置，不会静默开服务、加入网络或更改策略。
3. [升级判定](../../crates/yq-ffi/src/p2p_upgrade.rs#L33)受目标类型、活动任务和隐私状态约束。探测成功后可能需要重拨，切换停顿应计入体验统计。

| 目标 | 实际行为 | 需覆盖的边界 |
| --- | --- | --- |
| 目录设备号 | 查询目录及在线状态后才尝试可用的 GNB 地址。瞬时网络错误才允许回退。 | 目录不可用时，仍可对独立发现且已验证的 LAN 目标发起连接。避免对所有设备宣传离线可用。 |
| 已发现 LAN 设备 | 有可用短号和目录时，[限定一次直拨尝试](../../crates/yq-ffi/src/gnb_dial.rs#L296)，瞬时失败后重新查目录。纯 LAN 另有分支。 | 2.5 秒只对应特定直拨预算。解析、授权、回退和首帧分别计时。首次访问也必须保证两次目标身份一致。 |
| 票据 | 采用票据提供的地址，经策略过滤后拨号。 | 验证旧票据、切换标准模式和无可用地址。不能假设该分支可自动升级。 |

## 风险与已经落地的改动

| 优先级 | 发现与证据 | 处理和下一项验证 |
| --- | --- | --- |
| P0 | LAN 瞬时失败后，原逻辑按短号重查目录，重试前未显式比较两端身份。 | **已修复该回退点**。[身份校验](../../crates/yq-ffi/src/gnb_dial.rs#L276)在第二次拨号前拒绝不同 EndpointId，保留相同身份的新地址。已加两项单元测试。再补端到端的目录变更场景。 |
| P0 | 设备级缓存续期与[合并历史地址](../../crates/yq-core/src/discovery/mod.rs#L492)可能让旧虚拟地址持续有效。[出错分支](../../crates/yq-ffi/src/gnb_host.rs#L1312)可保留上轮节点。 | **界面已收紧，底层仍待修复**。[统一模型](../../app_flutter/lib/src/models/gnb_network.dart)要求本机运行、节点明确直通、设备状态无冲突。原生层须为每个端点、地址及来源记录独立的有效期。仅刷新物理 LAN 不能维持虚拟地址。 |
| P0 | [QUIC 路径](../../crates/yq-core/src/transport/controller.rs#L1473)无选中项时可回退到首个候选。[分类器](../../crates/yq-core/src/transport/route.rs#L105)依赖 10.199/16。 | **部分修复**。Flutter 已移除名称和通知猜测，HUD 用“GNB 内网”。下一步要求当前配置、对端、实际选中地址三者匹配。普通 LAN 占用同段、自定义异段和换路空窗必须单测。 |
| P0 | [默认发布任务](../../.github/workflows/release.yml#L77)没有带 GNB。启用[含组件打包](../../packaging/windows/package.ps1#L234)所需的原始许可文件在本机物料中缺失。 | **阻断专网版出货**。先核实来源、版本、许可及校验值，再同步构建与验收开关，最后做干净机安装和异地双机验证。另有 Android 签名和 CI 依赖问题，见[交付审查](platforms.zh-CN.md)。 |
| P1 | 连接动画按计时器显示硬解就绪，设备卡曾将仅分配的 IP 视为直连。 | **首轮已处理**。[连接页](../../app_flutter/lib/src/widgets/connect_transition_overlay.dart)等待 8 秒只给建议，保留取消和 Esc。[内网列表](../../app_flutter/lib/src/screens/gnb_screen.dart)与设备、协助页共用状态判定。 |
| P1 | 本地分享验收在未提供自建中继时可走[公网自动选择](../../crates/yq-ffi/src/relay_resolver.rs#L122)。[启动顺序](../../crates/yq-ffi/src/controlled_host.rs#L517)使目录注册会等待端点上线，[最长等待](../../crates/yq-core/src/transport/endpoint.rs#L136)超过测试的 8 秒。 | **已移除对公网中继成功的依赖**。[验收](../../crates/yq-ffi/tests/ffi_acceptance.rs#L667)使用进程内回环中继并核对已登记设备号，原时限保留。生产冷启动仍需测量中继不可达时的等待。 |

**首轮边界。** 当前内网页按可连接性排序，可搜索、复制地址、刷新、进入配置、确认权限。已打通但无法确定 YQdesk 身份的节点只能查看。确认密码时再次核对快照。现有原生层仍负责最终选路，入口无法保证强制使用 GNB 或底层完全无转发。历史试点验证与本轮变更的验收结果分别记录。
