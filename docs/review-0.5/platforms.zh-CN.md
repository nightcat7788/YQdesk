# YQdesk 0.5 平台、会话工具与交付审查

Windows 组件交付已在[第二阶段](phase2.zh-CN.md)更新。下文保留原始审查结果。

基线为本轮重构前的 0.3.0+3 试点工作树，含尚未提交的发布脚本改动。本文记录源码和本机物料检查结果。双机互通、安装升级、断网和移动真机行为列为待验项目。P0 阻断对应渠道的正式发布，P1 在扩大试点前处理，P2 随模块改动推进。

## P0　从安装包到首次内网连接

**Windows 默认包不包含 GNB。** [发布流程](../../.github/workflows/release.yml#L72)调用构建、校验脚本时均未传 `-IncludeGnb`。[默认包校验](../../packaging/windows/test-package.ps1#L34)还会拒绝混入的 `gnb/` 文件。[含组件构建](../../packaging/windows/package.ps1#L234)需要四个程序、`wintun.dll` 和 `LICENSE.txt`。本次检查的 `vendor/gnb-win64` 只有前五项。直接打开构建开关仍缺物料。

[GUI 探测](../../crates/yq-ffi/src/gnb_host.rs#L133)在调试环境可查开发目录，[服务暂存](../../crates/yq-service/src/scm.rs#L67)仅在源目录带有 `gnb/` 时复制组件，[服务运行器](../../crates/yq-service/src/gnb_runner.rs#L5)从安装位置寻找程序。因此开发机上组件可见不能证明用户安装后能连通。

1. 固定组件来源和版本，核对分发材料与校验值。含组件的主发行包在构建和检查两处使用相同开关，缺件时停止发布。保留明确标识的基础包，缺件首页直接给出安装或修复入口。
2. 在两台无开发目录的干净 Windows 机器上，从正式候选包安装。依次记录组件检测、服务运行、对端可达、实际会话选路和首帧。只有本次会话走 GNB 才显示“内网直连”。再断开 GNB，核对自动模式的回退原因和用户指定线路时的行为。
3. 按[已有安装逻辑](../../packaging/windows/yqdesk.iss#L133)与[试点清单](../../docs/WINDOWS_PILOT.md)分别验证无服务、原服务运行中、原服务已停止三种升级。检查取消安装或失败后的服务状态，核对用户配置、无人值守连接、组件版本及卸载结果。便携版另测未安装服务的启动体验。

**Android 正式构建仍使用调试签名。** [Gradle 配置](../../app_flutter/android/app/build.gradle.kts#L33)把 release 指向 debug，[发布任务](../../.github/workflows/release.yml#L115)直接收集该 APK。正式渠道应从发布环境注入固定签名，缺失时阻止发布。验证连续两个正式候选版的覆盖升级，单独核对试点版证书和数据迁移，确认前不承诺原地升级。

**发布流程没有直接依赖全套质量检查。** [发布任务依赖](../../.github/workflows/release.yml#L129)只有三个构建任务。建议绑定同一提交的 [CI 结果](../../.github/workflows/ci.yml#L53)和候选包验收记录。保留 [tools/check.ps1](../../tools/check.ps1#L65) 的全工作区、Opus、Release 时序和弱网测试、解析器随机测试，以及 Flutter 分析、组件测试和 Windows 真实库启动检查。单独执行需要桌面会话或 GPU 的忽略用例。原阈值不变，保留首次失败的日志、环境和复测结果。

## P1　切换线路时保留用户操作

| 场景 | 源码证据与风险 | 0.5 改动与验收 |
| --- | --- | --- |
| 剪贴板传文件 | [切换判定](../../crates/yq-ffi/src/p2p_upgrade.rs#L33)检查隐私、转发、终端和文件队列，未直接检查[独立剪贴板状态](../../crates/yq-ffi/src/state.rs#L599)。[重拨清理](../../crates/yq-ffi/src/clipboard_host.rs#L1690)会终止任务并重置协调器。仅有剪贴板活动时存在丢失确认或打断传输的风险，尚待复现。 | 将待确认和正在传输的批次纳入切换判定。保持普通文件队列为空，分别在确认中、虚拟文件读取中、同步中触发 GNB 可达。自动切换应等待，取消后可切换，完成后校验内容与批次只交付一次。 |
| 暂停与断点续传 | [收集待恢复任务](../../crates/yq-ffi/src/file_resume.rs#L187)把暂停任务也纳入恢复，[重放](../../crates/yq-ffi/src/file_host.rs#L530)直接重新发送或拉取。[现有测试](../../crates/yq-ffi/src/file_host_tests.rs#L754)在收集为空时手动补源，可覆盖重放，无法证明收集成功。 | 分开记录用户暂停和链路中断。用可控的收发阻塞点让任务稳定进入各状态，分别断言收集与重放。双向文件及多层文件夹断线后，活动任务按队列续传、暂停任务等手动恢复、取消任务不再出现。校验相对路径、数量和内容。 |
| 终端与转发 | [终端打开检查](../../crates/yq-ffi/src/terminal_host.rs#L65)依据会话授权和被控端设置。[线路切换](../../crates/yq-ffi/src/p2p_upgrade.rs#L153)在忙碌时返回与线路不可用相同的结果，用户难以区分等待和故障。 | 显示“终端使用中，稍后切换”等具体原因。验证只读拒绝、被控端关闭终端权限、终端打开中、转发仍有连接，以及最后一个连接关闭后重新探测。重连不自动重放命令。 |
| 账号退出与设备列表 | [退出逻辑](../../crates/yq-ffi/src/account_host.rs#L906)忽略本地登录存储和设备缓存清理错误，先显示成功，远端请求结果也未反馈。[启动恢复](../../crates/yq-ffi/src/account_host.rs#L112)仍会读取本地状态。 | 区分本地清理失败和远端注销未确认，给出重试入口。模拟只读目录、离线退出、重启和切换账号，确认旧账号设备不再显示且局域网发现仍可用。 |

## P1　按端说明可用能力

[发布矩阵](../../.github/workflows/release.yml#L22)覆盖 Windows x64 客户端、Android arm64 主控和 Linux x86_64 服务端及命令行。Linux 桌面、macOS、iOS 的图形客户端需要独立的构建与实机验收记录。[主控音频与统计分支](../../crates/yq-ffi/src/controller_host.rs#L1610)只在 Windows 和 Android 处理音频开关，非 Windows 使用简化统计。界面按运行时能力显示控件，缺少的指标显示“—”，避免把缺失值当作零延迟。

虚拟键盘仅限手机版。保留[移动与桌面分组测试](../../app_flutter/test/mobile_keyboard_test.dart#L7)，补真机中文输入、横竖屏、断线后收起及只读模式。Windows、Linux、macOS 缩窄窗口仍不显示开关。Android 另验从手机进入 GNB 内网所需的网络条件，分别标明已具备可达路由和客户端可自行组网两种能力。

## P2　缩小重构影响范围

[主控任务](../../crates/yq-ffi/src/controller_host.rs#L537)同时处理拨号、媒体、工具生命周期和状态发布。先用测试固定上述切换条件，再抽取统一的切换判断与原因，保留 Rust 作为会话状态来源。让 [Flutter 真实桥接](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart)和[模拟桥接](../../app_flutter/lib/src/bridge/yq_ffi_bridge_mock.dart)消费同一组快照样本。覆盖缺字段的旧版快照、缺组件、切换受阻、断线与恢复，检查状态文字和可执行操作一致。
