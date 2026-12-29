# YQdesk 0.5 第四阶段实机验收

从可信渠道核对验收包 ZIP 的 SHA-256 后解压，在解压根目录执行命令。`current` 和 `previous` 各有 Windows x64 安装器、便携包和校验清单，版本号相同，构建不同。Mac 端提供 Python 互测脚本，不含 macOS 客户端或 GNB 配置。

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
| 断线重连 | 在允许切换网络且有备用管理通道的测试机上，记录短时断网前后的同一对端、恢复耗时、画面和输入。重新采集两份新报告。 |
| 回退 | 在可控测试环境让专网路径不可用，记录同一设备经可用中继建立会话的选中线路、恢复后的重新选路及会话可用性。不得把仅尝试过的候选路径当作选中结果。 |

报告只记录这次互测。单个旧报告、同机回环和界面上显示的连接意图均不足以签收。不要上传密钥、口令、原始控制块、真实公网地址或未经脱敏的日志。

## 二、Windows 系统级生命周期

另用一台有控制台登录、可重启、可还原快照的干净 Windows x64 测试机。不要在已部署的远程工作机上执行。此流程会安装启用无人值守服务的上一构建，覆盖升级、停启、修复、加载 Wintun，再卸载。与前一节分开执行，期间不要启动桌面客户端、导入账号或建立远程会话。

先在管理员 PowerShell 中执行只读预检。其他阶段需把示例 `LAB-WIN` 换成已批准的隔离机名称。脚本不会自动提权或重启。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Preflight
```

只有 `readyForInstall=true` 且退出码为 0 才继续。退出码 2 会列出阻塞项。已有系统服务、安装目录、个人配置或测试检查点时换用干净快照，勿清空工作机数据。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Install -TestMachine LAB-WIN
```

检查 `Install.json` 及退出码。安装满足以下条件后，通过 Windows 的“重启”执行一次完整系统重启。重新登录同一控制台，打开管理员 PowerShell，切回解压根目录。不要手动启动或修复服务。

- 旧版安装后校验 HKLM、全部载荷、LocalSystem 自动服务和当前代理。代理需来自该服务进程，状态时效上限 5 秒。
- 锁定命令行组件，确认升级被拒、旧服务恢复。解除占用后升级，再验证主动停服后修复仍为停止状态。显式启动后再次校验。服务身份文件在这些步骤中应保持一致。
- 检查随包 [Wintun](https://www.wintun.net/) 的锁定散列和签名，创建临时测试网卡，查询运行中驱动版本，关闭并检查临时网卡已消失。此步骤单独验证驱动，GNB 实际组网见第一节。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase AfterReboot -TestMachine LAB-WIN
```

系统启动时间必须晚于安装阶段。脚本核对检查点、已装文件、服务自启动、代理和身份，并再次创建临时网卡验证驱动可重新加载。检查 `AfterReboot.json` 后，在同一次开机期间执行卸载。

```powershell
pwsh -NoProfile -File packaging/windows/test-admin-lifecycle.ps1 -Phase Uninstall -TestMachine LAB-WIN
```

先确认文件占用时卸载被拒且恢复服务。解除占用后再次卸载，核对服务、代理、HKLM 注册和安装文件已移除，原服务身份仍被保留。脚本不删除共享驱动或服务数据。

## 结果与清理

收集 `%ProgramFiles%\YQdesk-Phase4-Lab` 下的 `Install.json`、`AfterReboot.json`、`Uninstall.json`。退出码非零或任何报告缺失均应注明失败步骤并保留本地日志。私有检查点和服务身份文件留在原机。遇到中断时不要跳过前序步骤，保存所需证据后从隔离快照还原整机，避免残留无人值守服务。
