# YQdesk 0.5 第四阶段验证记录

[开发计划](../YQDESK_0.5_PLAN.zh-CN.md) · [第三阶段](phase3.zh-CN.md) · [异地双机](gnb-pair.zh-CN.md) · [实机验收步骤](phase4-lab.zh-CN.md)

**异地双机和管理员级验收待实测。** 按本轮安排先交付编译产物，由部署人员在 Windows 与 macOS 异地双机、可重启的隔离 Windows 机上执行验收。本轮在 Windows x64 普通用户会话完成本地检查，未对正在运行的机器级 YQdeskService 停启、升级或卸载。

| 验收项 | 本地证据 | 签收前仍需取得 |
| --- | --- | --- |
| GNB 跨网 | 模拟网卡和路由，回环 UDP 双向交换，离线比对两端报告。真实网卡预检对不存在的虚拟地址返回 `address-mismatch`，比对拒绝失败报告。 | 两台真实设备的配对报告、独立物理网络确认、实际桌面选路与首帧，断网恢复与两路均不可用时停止连接各留一组记录。按[现行策略](../network-dual-mode-routing.md)核对应用会话未转入公网或中继。 |
| Windows 服务 | 编译安装器实际决策代码，使用隔离的模拟系统调用验证 25 个场景。管理员预检如实返回非管理员、已安装和已有配置。 | 在授权的干净机器上安装旧构建、覆盖升级、修复、重启、卸载，核对 SCM 记录、代理和身份保持。 |
| Wintun | 核对已锁定 DLL 散列、发布者签名和导出函数。本机只读调用 `WintunGetRunningDriverVersion` 返回 0，Win32 错误 2，未发现活动 Wintun 网卡。 | 重启前后各创建并关闭临时 Wintun 网卡，记录运行驱动版本，再独立验证 GNB 虚拟地址和互通。 |

## 修改与回归

- [GNB 采样](../../crates/yq-core/src/gnb.rs)清理重启残留的控制块，核对控制工具退出值、唯一的本机节点、虚拟地址和已启用的网卡。控制块不可用、网卡未就绪或配置与采样不符时，[服务](../../crates/yq-service/src/gnb_runner.rs)和[桌面端](../../crates/yq-ffi/src/gnb_host.rs)不再仅凭子进程存活显示可用。[代理状态](../../crates/yq-ffi/src/service_host.rs)拒绝未来时间，时效仍为 5 秒。
- [服务管理](../../crates/yq-service/src/scm.rs)核对 SCM 状态，处理启动和停止过渡态，保留停止 10 秒和启动 15 秒期限。已运行服务的更新失败时尝试恢复并同时保留更新与恢复错误。程序组件和[私有配置](../../crates/yq-service/src/acl.rs)各自在受保护目录内暂存，批内发布失败按相反顺序还原。此机制不保证两批同时回滚，也不涵盖掉电或进程被强制杀死。
- [安装器](../../packaging/windows/yqdesk.iss)在显示占用重试提示前立即恢复原先运行的服务。停止命令非零且 SCM 刚好已停时也会恢复。主动停服状态保持不变。自定义客户端目录升级会同步受管服务组件，无需重新导入个人配置。安装器的服务命令需同时满足退出值和实际状态。
- [双端报告](../../tools/test-gnb-pair.ps1)只保留本次交换标识、时间和脱敏结果。[离线比对](../../tools/compare-gnb-pair.ps1)要求交换标识互相匹配、时段相交，单端复制或过期服务采样无法通过。网络独立性由操作者确认，服务报告直连与底层实际直连分开记录。

## 本地验证

| 测试 | 通过 | 失败 | 备注 |
| --- | ---: | ---: | --- |
| Rust 工作区 | 1,326 | 0 | 两次全量运行，最终一次包含时钟回拨断言。各有 49 项按原设置忽略。 |
| Opus | 695 | 0 | 原有 2 项忽略。 |
| Release 六组链路测试 | 51 | 0 | 含连续视频停顿回归。 |
| Release 库测试 | 311 | 0 | 启用 testutil，原有 1 项忽略。 |
| 解析测试 | 10 | 0 | `YQ_FUZZ_ROUNDS=1000000`。 |
| 关键用例连续运行 | 80 | 0 | 10 轮，每轮 5 项 GNB 选路与重连、2 项文件和 1 项视频。 |
| Flutter | 206 | 0 | analyze 无问题，另用新编译的 Release DLL 完成 1 项启动及重启测试。 |

未放宽测试阈值，未添加忽略项。测试组之间有重复用例，按配置分别统计。Rust 格式检查和三组 Clippy 均通过。另行验证了以下内容。

- [双机工具测试](../../tools/tests/test-gnb-pair.tests.ps1)与[管理员保护条件](../../tools/tests/test-admin-lifecycle.tests.ps1)均通过。[macOS 脚本](../../tools/test-gnb-pair-macos.py)的 6 项单测通过，[跨语言测试](../../tools/tests/test-gnb-pair-interop.tests.ps1)完成两轮回环 UDP 双向收发，拒绝跨轮配对。Mac 网卡和路由为模拟输入。真实 Mac 须事先接入 GNB。脚本不安装客户端或提供屏幕传输。
- 新版 `yq-service.exe status` 与 Windows CIM 对既有服务的进程号、运行状态一致，系统服务镜像路径、账户、启动类型符合预期，代理状态在 5 秒内。此次查询针对原有机器级服务，未用新二进制替换它。
- [安装器状态测试](../../tools/tests/test-installer-state.tests.ps1)独立编译 9 个安装器函数，用内存模拟系统调用。使用真实安装器的[当前用户流程](../../packaging/windows/test-lifecycle.ps1)分别从旧试点包和第三阶段包执行升级、损坏的 Wintun DLL 修复、文件占用时拒绝升级和卸载、解锁后正常卸载。核对机器级服务与安装内容不变、用户文件保留。
- [验包](../../packaging/windows/test-package.ps1)核对 9 个受控 GNB 组件、安装器嵌入的 33 个文件及便携包 33 个文件。另制作缺失、篡改、多余、大小写重复 4 个变体并重算外层校验清单，均被拒绝。

## 构建和核验

开发线为 0.5。安装器版本沿用 0.3.0，Flutter 为 0.3.0+3。旧试点、第三阶段和本次是不同构建，覆盖升级验证不包含版本号递增。文件保存在本地，未对外发布。

| 文件 | 字节 | SHA-256 |
| --- | ---: | --- |
| `YQdesk-Setup-0.3.0-x64.exe` | 22,810,431 | `17bb5c89fab4ce0f4fb612d4328ddacdca1c9e68af5574d9e78971e20ac3a2a2` |
| `YQdesk-windows-x64.zip` | 44,194,151 | `453cd6da11d79c6785d1f368193cad08b3cf3113e8efdaa06bc22091006d94fc` |
| `YQdesk-0.5-phase4-lab-x64.zip` | 134,013,138 | `591f34d6e6cfbb0e07514fc8ed1b5b9f0b2bb3bcf78e6366344f513e082ebcc3` |
| `YQdesk-0.5-GNB-Windows-macOS-probes.zip` | 13,074 | `7d925a64488880d4f867cff5fbba981173cb6ce3ef60b9e7aee2fb57f0c2f301` |

安装器和便携包位于 `dist/windows-0.5-phase4-verified/`，附 `SHA256SUMS.txt`。安装器尚未签名。两个验收 ZIP 位于 `dist/`。双机工具小包只包含 Windows、Mac 脚本及使用说明，校验了 4 项。离线验收包另含前后两个构建、管理员脚本和操作指引，归档解压复核了全部 15 项。实机只读预检正确识别既有服务、已有配置与非管理员会话，退出码为 2。

## 复现

使用仓库的 [Windows 检查清单](../../tools/check.ps1)，锁定 Rust 依赖，另跑 `receiver_pipeline` 的 Release 测试。Flutter 在 `app_flutter` 下执行静态检查、全量测试和 Windows Release 构建。先将最新 Rust Release 的 `yq_ffi.dll`、`yq-service.exe` 和 `yq-cli.exe` 复制到 Flutter Release 目录，再执行 `flutter test --no-pub test/windows_startup_smoke.dart`。以下命令在仓库根目录执行，指定新的输出路径，保留已有构建。

```powershell
pwsh -NoProfile -File tools/tests/test-gnb-pair.tests.ps1
python -B tools/tests/test_gnb_pair_macos.py
pwsh -NoProfile -File tools/tests/test-gnb-pair-interop.tests.ps1
pwsh -NoProfile -File tools/tests/test-admin-lifecycle.tests.ps1
pwsh -NoProfile -File tools/tests/test-installer-state.tests.ps1
./tools/check-phase3.ps1

$out = 'dist/windows-phase4-rebuild'
$base = 'dist/windows-0.5-phase3-verified'
./packaging/windows/prepare-gnb.ps1 -VerifyOnly
./packaging/windows/package.ps1 -OutputDir $out -IncludeGnb
./packaging/windows/test-package.ps1 -OutputDir $out -IncludeGnb
./packaging/windows/test-lifecycle.ps1 -OutputDir $out -PreviousDir dist/windows-pilot-verified
./packaging/windows/test-lifecycle.ps1 -OutputDir $out -PreviousDir $base
./packaging/windows/new-lab-kit.ps1 -OutputDir $out -PreviousDir $base -Destination dist/YQdesk-lab-rebuild.zip
```

当前用户测试使用未提权的干净用户安装范围。管理员脚本仅在指定隔离机执行，详见[实机验收步骤](phase4-lab.zh-CN.md)。
