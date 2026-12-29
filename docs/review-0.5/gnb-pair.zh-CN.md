# Windows 与 macOS 双机 GNB 内网验收

[Windows 脚本](../../tools/test-gnb-pair.ps1)与 [macOS 脚本](../../tools/test-gnb-pair-macos.py)验证两端指定虚拟地址间的双向 UDP 收发。Windows 另记服务对该对端的直连报告。是否跨网需要确认两端的物理网络。工具无法证明底层没有中继，也不验证 YQdesk 远程桌面选中的线路。

## 双端运行

准备两台获准互测、接入不同物理网络且已加入同一 GNB 内网的电脑。Windows 端用 PowerShell 7.2 或更高版本，Mac 端用 Python 3.8 或更高版本。两端校时，使用同一套验收包，在根目录运行。示例地址必须换成各自 GNB 网卡上的虚拟 IPv4，勿使用公网地址、设备 ID 或物理网卡地址。

在 Windows 电脑 A 执行

```powershell
pwsh -NoProfile -File tools/test-gnb-pair.ps1 -LocalAddress 10.199.0.1 -PeerAddress 10.199.0.2 -ReportPath .\A.json
```

在 Mac 电脑 B 上，确认已有 GNB 虚拟网卡，再对调地址，尽快启动同一次检查。

```bash
python3 tools/test-gnb-pair-macos.py --local-address 10.199.0.2 --peer-address 10.199.0.1 --report-path B.json
```

Mac 工具按虚拟地址匹配启用的 `utun` 或 `tun` 网卡，并在收发前后检查到对端的实际路由。可用 `--interface-alias utun4` 指定实际名称。Mac 工具不需要提升权限，不安装 GNB，不读取 Windows 服务，因此 `servicePeer=unknown`。跨平台互通时 `bothServicesReportDirect` 仍为假，不能据此判定使用了中继。

如果电脑 B 也是 Windows，改用下列命令。

```powershell
pwsh -NoProfile -File tools/test-gnb-pair.ps1 -LocalAddress 10.199.0.2 -PeerAddress 10.199.0.1 -ReportPath .\B.json
```

Windows 默认网卡名为 `P2PNet`，改名时追加 `-InterfaceAlias '实际名称'`。两端默认 UDP 49372，等待 30 秒。端口冲突时在 Windows 指定 `-Port`，Mac 指定 `--port`，值需相同。等待参数分别是 `-TimeoutSeconds` 和 `--timeout-seconds`。只接受 RFC 1918 私网 IPv4。Windows 端须有 Wintun、首选本机地址和指向该网卡的在链路路由。工具不改防火墙、路由、系统服务或 GNB 配置。若网络策略不允许此项检查，记录阻塞原因，不要为测试关闭防火墙。

## 离线比对

把两端各自生成的报告放到同一台已校时的电脑，使用[比对脚本](../../tools/compare-gnb-pair.ps1)。测试失败也会生成报告，重试时两端都用新文件名，避免混入上次数据。

```powershell
pwsh -NoProfile -File tools/compare-gnb-pair.ps1 -First .\A.json -Second .\B.json
```

| 退出码 | 判定 |
| --- | --- |
| 1 | 证据不完整或不匹配。根据 `failure` 核对报告来源和两端时钟。 |
| 2 | `overlayPairVerified=true`，两端报告匹配，仍需确认两台电脑在测试期间使用独立的物理网络。 |
| 0 | 两端报告匹配且操作者已确认网络独立，`crossNetworkOverlayAccepted=true`。 |

只有实际核对过网络环境后才执行下列命令。例如一端使用办公室宽带，另一端使用独立移动网络。虚拟地址不同或两台电脑连接不同 Wi-Fi 名称都不足以作出该判断。

```powershell
pwsh -NoProfile -File tools/compare-gnb-pair.ps1 -First .\A.json -Second .\B.json -ConfirmSeparateNetworks
```

## 结果如何判定

只保存两端的 JSON、测试时间和网络环境类别。结果不包含实际地址、地址簿、口令或密钥。

- **内网双向验证**要求两端检测脚本退出码均为 0，且比对通过。比对脚本核对两份 v2 成功报告的起止时间有交集、两端临时标识互相对应，并重新计算 `pairId`。单次记录最长 90 秒，结束时间不能在未来。同端复制、单端记录、无效类型、重复字段、过期服务证据或旧版记录不能通过。两个报告记录的是那次运行，离线核对不证明当前仍可达。报告没有签名，不能认证设备身份或排除人为改写。
- **底层状态**单独看 `servicePeer`。两端均为 `reported-direct` 时，`bothServicesReportDirect=true`，只能记录“两端 GNB 服务均报告对端直连”。`not-reported-direct` 表示最新报告未标记直连。`unknown` 表示缺少新鲜、匹配且唯一的服务记录，常见于 GUI 独立运行。两端结果不一致时分别记录。
- **证据边界**由 `underlayDirectVerified` 标明。该字段始终为 `false`，表示本工具没有逐包验证底层转发路径。即使内网通过，仍要在真实远程桌面会话的网络详情中另行核对当前线路和首帧。

| 失败码 | 下一步 |
| --- | --- |
| `invalid-address`、`peer-is-local` | 核对两台不同机器的私有 IPv4，排除同机地址。 |
| `address-mismatch`、`adapter-mismatch` | 核对 GNB 已运行且本机地址就绪，检查虚拟网卡名称和驱动。 |
| `route-mismatch` | 检查相同网段的物理 LAN、其他 VPN 或测试中发生的路由切换。 |
| `socket-unavailable` | 检查端口占用和本机套接字策略。 |
| `exchange-timeout` | 核对测试时间重叠、两端端口一致、地址互换以及现有 UDP 策略。超时不能单独证明 GNB 已断开。 |
| `report-write-failed` | 指定存在且可写的目录，使用新文件名。工具拒绝覆盖旧报告。 |
| `clock-mismatch`、`no-time-overlap` | 核对两端系统时钟，重新同时运行。 |
| `same-endpoint`、`different-exchanges`、`invalid-pair-id` | 核对两份报告来自同一次运行的不同端。 |
| `missing-report`、`invalid-report`、`invalid-service-sample` | 核对原始文件及两端检测结果，勿手工修补字段。 |
| `windows-required`、`network-check-failed` | 核对 Windows 网络管理命令可用、网卡仍在线。 |

## 取证边界与本地测试

脚本在收发前后用 [Find-NetRoute](https://learn.microsoft.com/en-us/powershell/module/nettcpip/find-netroute?view=windowsserver2025-ps) 查询未经强制指定的源地址和最佳路由。套接字绑定指定虚拟地址，用 [IP_UNICAST_IF](https://learn.microsoft.com/en-us/windows/win32/winsock/ipproto-ip-socket-options) 限定出口，只与指定地址和端口往来。两端各自提出随机挑战并校验对方的应答，单向收包或原样回显不能通过。

服务证据仅来自 `%ProgramData%\YQdesk\gnb_status.json`。采样须发生在本次测试期间，距结束不超过 5 秒。配置编号和进程号须有效，组件须齐全，本机地址须一致，对端地址须唯一匹配且节点号与本机不同。直连标志汇总 IPv4 和 IPv6。工具不读取 `gnb.map`，也不运行或收集 `gnb_ctl` 原始输出。

仓库中的独立测试仅使用模拟网卡、模拟服务状态、IPv4 回环套接字和临时报告。通过后仍需真实跨网双机验收。在源码仓库中运行以下命令。

```powershell
pwsh -NoProfile -File tools/tests/test-gnb-pair.tests.ps1
```
