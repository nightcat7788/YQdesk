# YQdesk 0.5 正式版候选包实机验收

**本轮仅限隔离测试。** `previous` 中的 +23 仅用作升级基线。请在隔离机保持旧版 GNB 关闭，不要把旧版接入日常网络。双机测试请使用 `current` 的 +25，先完成现场工具包中的异常 UDP 对照检查。

从可信渠道核对验收包 ZIP 的 SHA-256 后解压，在解压根目录执行命令。`current` 和 `previous` 各有 Windows x64 安装器、便携包和校验清单，需要核对完整版本和文件散列，同一版本号也可能对应不同构建。Mac 端提供 Python 互测脚本，不含 macOS 客户端或 GNB 配置。

## 一、异地双机

选择两台获准互测、处于不同物理网络的电脑，记录地点代号、网络类型及测试时间。两端校时。Windows 安装 `current` 构建，以 PowerShell 7.2 或更高版本运行检测。Mac 使用已配置的 GNB 虚拟网卡和 Python 3.8 或更高版本。确认两端均已加入同一 GNB 内网，并核对各自虚拟地址。保留备用联系渠道，不要为测试关闭防火墙。

按 `docs/review-0.5/gnb-pair.zh-CN.md` 操作。下面的示例地址应换成两端真实的 GNB 虚拟地址。先在 Windows 运行第一条命令，在 30 秒内到 Mac 运行第二条。

```powershell
pwsh -NoProfile -File tools/test-gnb-pair.ps1 -LocalAddress 10.199.0.1 -PeerAddress 10.199.0.2 -ReportPath .\A.json
```

```bash
python3 tools/test-gnb-pair-macos.py --local-address 10.199.0.2 --peer-address 10.199.0.1 --report-path B.json
```

把两份报告放入 Windows 端同一目录，先离线比对。

```powershell
pwsh -NoProfile -File tools/compare-gnb-pair.ps1 -First .\A.json -Second .\B.json
```

退出码 1 表示证据无效，2 表示双向交换匹配、待核对网络独立性。确认两端确实处于不同物理网络后，才在同一命令后加 `-ConfirmSeparateNetworks`。退出码 0 表示通过跨网虚拟地址互通检查。保留两份原始 JSON 和比对结果。

| 验收项 | 需要另存的实测证据 |
| --- | --- |
| 直连 | 记录 Windows 服务反馈。Mac 无 Windows 服务数据，`servicePeer=unknown`，`bothServicesReportDirect=false`。核对实际网络转发证据、桌面选中线路和首帧。只测 UDP 互通时保留直连和桌面验收为待测。 |
| 断线重连 | 在可切换网络且有备用管理通道的测试机上，核对短时断网前后的对端身份，记录实际线路、恢复耗时、首帧和输入。重新采集两份新报告。 |
| 局域网优先 | 将两台 Windows 置于同一物理网段，同时启用 GNB。实选线路与界面均应为「局域网直连」。在允许 GNB 的模式下，局域网不通且专网有效时再验证「GNB 跨网」。 |
| 两路不可用 | 在独立网络保持目录和测试中继可用，让 GNB 路径不可用。核对两端的失败原因与测试中继记录，确认会话停止且未使用公网直连或中继。恢复专网后重新核验身份和实选路径。 |

若 Mac 只有互测脚本，跨网桌面、重连和双线路故障用例须另用两台有桌面能力的 Windows 完成。跨网用例需要两个独立的物理网络。

报告只记录这次互测。单个旧报告、同机回环和界面上显示的连接意图均不足以签收。不要上传密钥、口令、原始控制块、真实公网地址或未经脱敏的日志。

## 二、Windows 普通用户安装与升级

每个升级包分别使用干净 Windows x64 快照。确认没有当前用户安装记录和运行中的 YQdesk 桌面程序。使用普通权限 PowerShell，脚本会实际安装、覆盖、修复和卸载。脚本会把日志路径打印到控制台。

```powershell
pwsh -NoProfile -File packaging/windows/test-lifecycle.ps1 -OutputDir current -PreviousDir previous
```

核对退出码、日志目录中的 `CurrentUser.json` 和两端版本号。旧安装器仅登记三段版本时，以安装的 Flutter 程序文件版本补齐构建号。每条升级路径均需检查文件占用后的恢复、修复及卸载后的用户内容保留，已有系统安装与服务状态应保持一致。检查 `previousPortable` 和 `currentPortable` 与两份便携包的 SHA-256 一致。

本轮从 `0.5.0+23`（GNB 1.7.0）升级至 `0.5.0+25`（GNB 1.7.0），要求验证降级拦截。旧版基线复测另用干净快照，以下为历史路径。

- 从 `0.5.0+6` 升级到 `0.5.0+7`，脚本会再运行带降级保护的 +6 安装器。必须读到明确的降级拦截日志，确认完整载荷、卸载器与升级后的登记没有变动，报告应为 `downgradeRejectionTested=true`。
- 从 `0.3.0+3` 升级时，旧安装器自身缺少保护，脚本跳过反向试装。报告应为 `downgradeRejectionTested=false`。不要用缺少保护的旧包覆盖新安装。

## 三、Windows 系统级生命周期

另用一台有控制台登录、可重启、可还原快照的干净 Windows x64 测试机。不要在已部署的远程工作机上执行。此流程会安装启用无人值守服务的上一构建，覆盖升级、停启、修复、加载 Wintun，再卸载。与前一节分开执行，期间不要启动桌面客户端、导入账号或建立远程会话。

先在管理员 PowerShell 中执行只读预检。其他阶段需把示例 `LAB-WIN` 换成已批准的隔离机名称。脚本不会自动提权或重启。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Preflight | Tee-Object -FilePath Preflight.json
$LASTEXITCODE
```

先核对 `previousBuild`、`currentBuild`、两份安装器及便携包散列。`downgradeGuardAvailable` 表示旧包是否支持反向试装。本轮 +23 必须为 true。旧版使用 gnb-win64-0.5.0-18-23.json 的摘要，当前版使用 gnb-win64.json。检查升级后服务重新启动且客户端和服务版本与清单相符，四个 GNB 程序均通过摘要核对。两版上游版本号相同，当前版采用 winthreads 构建。须按文件摘要核对升级。

只有 `readyForInstall=true` 且退出码为 0 才继续。退出码 2 会列出阻塞项。已有系统服务、安装目录、个人配置或测试检查点时换用干净快照，勿清空工作机数据。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Install -TestMachine LAB-WIN
```

检查 `Install.json` 及退出码。安装满足以下条件后，通过 Windows 的“重启”执行一次完整系统重启。重新登录同一控制台，打开管理员 PowerShell，切回解压根目录。不要手动启动或修复服务。

- 旧版安装后校验 HKLM、全部载荷、LocalSystem 自动服务和当前代理。代理需来自该服务进程，状态时效上限 5 秒。
- 锁定命令行组件，确认升级被拒、旧服务恢复。解除占用后升级，再验证主动停服后修复仍为停止状态。显式启动后再次校验。检查 `previousBuild`、`currentBuild` 与 `identityAndAccessVerified`，并在重启后和卸载前检查后者。脚本在本机比对身份文件、目录权限和代理授权状态。空白机比对无法覆盖已绑定账号和已配置固定密码的升级场景。
- 检查随包 [Wintun](https://www.wintun.net/) 的锁定散列和签名，创建临时测试网卡，查询运行中驱动版本，关闭并检查临时网卡已消失。此步骤单独验证驱动，GNB 实际组网见第一节。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase AfterReboot -TestMachine LAB-WIN
```

带降级保护的反向试装还会核对服务进程、原身份与授权。保持开机前后两份安装器和两份便携包不变，保留检查点中的卸载器及权限摘要，缺失或失配时中止该轮验收。

系统启动时间必须晚于安装阶段。脚本核对检查点、已装文件、服务自启动、代理和身份，并再次创建临时网卡验证驱动可重新加载。检查 `AfterReboot.json` 后，在同一次开机期间执行卸载。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Uninstall -TestMachine LAB-WIN
```

先确认文件占用时卸载被拒且恢复服务。解除占用后再次卸载，核对服务、代理、HKLM 注册和安装文件已移除，原服务身份仍被保留。脚本不删除共享驱动或服务数据。

## 结果与清理

收集 `%ProgramFiles%\YQdesk-Phase4-Lab` 下的 `Install.json`、`AfterReboot.json`、`Uninstall.json`。退出码非零或任何报告缺失均应注明失败步骤并保留本地日志。私有检查点和服务身份文件留在原机。遇到中断时不要跳过前序步骤，保存所需证据后从隔离快照还原整机，避免残留无人值守服务。


## 离线核对验收记录

把普通用户和管理员两次隔离验收保留的 `CurrentUser.json`、`Preflight.json`、`Install.json`、`AfterReboot.json`、`Uninstall.json` 放到本套件根目录新建的 `reports` 目录。原始日志留在隔离环境。运行以下命令。

```powershell
pwsh -NoProfile -File packaging/windows/test-upgrade-evidence.ps1 -ReportDir reports
```

该步骤只读校验构建号、四个文件的散列、升级和降级拦截、授权、驱动、重启次序与卸载记录。它无法确认记录来源，负责人还需核对原始日志及隔离机身份。不要分享私有检查点。
