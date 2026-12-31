# YQdesk 0.5 第二阶段 · 专网与 Windows 交付

> 本页为历史验收记录。下面的 9 文件物料包包含引擎源码，已停用。新构建请按[源码隔离与发布检查](../GNB_DISTRIBUTION.zh-CN.md)准备 8 文件运行包。

[开发计划](../YQDESK_0.5_PLAN.zh-CN.md) · [首轮基线](validation.zh-CN.md) · [原始问题清单](README.md)

## 已实现的三项改动

| 问题 | 实现 | 边界 |
| --- | --- | --- |
| 历史地址一直有效 | [发现缓存](../../crates/yq-ffi/src/presence_host.rs)按设备身份、套接字和来源记录最后一次发现时间。读取时也检查原有 25 秒有效期。[签名单播](../../crates/yq-core/src/discovery/beacon.rs)限制回包来源。 | 物理网广播或 mDNS 只能刷新自己的记录，不能把过期的专网直通证据续期。切换组网时保留独立的物理 LAN 记录。 |
| 旧房间或旧服务状态回填 | [组网状态](../../crates/yq-ffi/src/gnb_host.rs)把租约绑定到当前运行实例，同步清除旧地址、节点和 HUD 记录。切换期间的回包、统计和自动升级探测都要复核代次。服务状态需要当前配置编号、节点、地址和时间匹配。 | 旧版系统服务不提供配置编号。请同步升级 GUI 与服务。旧采样不会被当成有效专网。 |
| 未选中或误标为专网 | [控制端](../../crates/yq-core/src/transport/controller.rs)取同一次 QUIC 选中路径快照。[选路](../../crates/yq-ffi/src/gnb_dial.rs)核对当前网络、远端身份和实际选中地址。自定义配置无端点公钥时，需匹配有效的专网签名探测。 | 普通物理 LAN 即使在 10.199 网段也不直接标记 GNB。没有选中项时显示“正在确认线路”。GNB 标签说明 QUIC 采用专网地址，不能证明 GNB 底层完全无转发。 |
| 标准包缺少组件 | [打包](../../packaging/windows/package.ps1)和[校验](../../packaging/windows/test-package.ps1)默认启用 GNB。[清单](../../packaging/windows/gnb-win64.json)固定 9 个文件的 SHA-256。其余本地缓存和配置不能进入包内。 | 明确传入 `-IncludeGnb:$false` 可生成或检查不含组件的精简包。此参数要在两个步骤中保持一致。打包不改变用户的远控授权或组网开关。 |

## 构建与验证

在仓库根目录使用 PowerShell 7。先按 Windows 构建步骤生成 Rust 和 Flutter Release 产物。准备好的组件位于忽略目录 `vendor/gnb-win64`，下列命令以新的输出目录为例。

```powershell
./packaging/windows/prepare-gnb.ps1 -VerifyOnly
./packaging/windows/package.ps1 -OutputDir dist/windows-gnb -IncludeGnb
./packaging/windows/test-package.ps1 -OutputDir dist/windows-gnb -IncludeGnb
```

- **干净环境**　从授权的受控存储取已筛选的 9 文件扁平 ZIP。执行 `./packaging/windows/prepare-gnb.ps1 -BundlePath <本地物料包>`，或给 [Windows 发布任务](../../.github/workflows/release.yml) 配置 `YQDESK_GNB_BUNDLE_URL`。缺少有效材料时构建应失败，避免发布看似完整却无法组网的客户端。没有上传物料或更改远端仓库设置。
- **物料来源**　四个程序沿用本项目已有的 OpenGNB Dev 1.7.0 x64 文件。配套开发源码按清单筛选，附带构建文件、许可和来源说明。未声称对应上游官方预编译或可逐字节复编。WinTun 使用[官方 0.14.1 包](https://www.wintun.net/)中的 AMD64 DLL 与许可。禁止将开发者原始 ZIP 直接交给 CI，其中含私有运行配置。
- **安装器内部校验**　打包脚本只调用本次新编译的 [Inno Setup 安装器](../../packaging/windows/yqdesk.iss)的 `/YQVERIFY` 模式。它在安装向导开始前将文件解到临时目录，核对数量并逐文件匹配便携包内文件的 SHA-256，然后退出。检查成功以完整校验日志为准。独立验包脚本只读文件，再核对外层摘要、安装程序版本、原生构建内容和组件摘要。
- **尚待验收**　隔离解包和启动测试不覆盖实际安装、虚拟网卡启用、Windows 服务升级、卸载、双机跨网重连或签名发行。外发前仍需复核开发版二进制与所附源码的对应关系、发布者签名和真实安装升级。

## 回归方法

- **专网**　[地址与身份测试](../../crates/yq-ffi/src/gnb_dial.rs)覆盖相同短号、地址重新分配、映射 IPv6 地址和自定义网段。[状态回写测试](../../crates/yq-ffi/src/p2p_upgrade.rs)模拟切换房间后的迟到统计。[线路分类测试](../../crates/yq-core/src/transport/route.rs)区分已选中继、未选候选、物理 LAN 和专网。Flutter 的[连接页面测试](../../app_flutter/test/gnb_network_test.dart)分别检查无证据与已选 P2P 两种情况。
- **文件暂停**　原测试可能把预暂停通知当成第二次暂停，并让四条流在暂停前发完整个 1 MiB 文件。[测试适配器](../../crates/yq-core/tests/file_engine.rs)现在先消费预暂停通知，双方传完首块后发出第二次暂停，马上开放所有剩余流。仍用 200 ms 排空和 500 ms 观察，要求两端停在同一块的 256 KiB，恢复后逐字节核对文件。
- **视频冻结**　一次 Release 运行收到了 11 帧，只有恢复帧完成呈现，无法计算帧间隔。[三个断流测试](../../crates/yq-core/tests/receiver_pipeline.rs)在原来的帧数和 20 ms 节拍内持续发关键帧直到首次呈现，随后恢复普通帧。保留全部断流时长和冻结次数要求，增加首帧、恢复帧序号及至少两次呈现的检查。
- **运行环境**　曾在两套测试重叠时观察到一次安静轮询耗时 103 ms，另有一次后台窗口测试检测到物理光标纵向移动 3 像素。没有证据可以将这两次失败归因于某一产品改动。保留音频 30 ms 上限、后台操作零位移要求和现有忽略项。最终工作区、Opus 与 Release 分批运行，套件内部沿用默认并行度。

## 本次 Windows 验证

在基于 `6d8d77c62554` 的本地开发工作树上运行。Windows 应用仍沿用 `0.3.0+3`，旧版试点包独立保留。各行含有重叠项目，不累加统计。

| 项目 | 结果 |
| --- | --- |
| 格式与静态检查 | Rust 格式检查与默认、testutil、Opus 三组 Clippy 均通过，警告视为错误。Flutter 分析无问题 |
| `cargo test --locked --workspace --no-fail-fast` | 1,306 通过，0 失败，49 项按原设置忽略 |
| `cargo test --locked -p yq-core --no-fail-fast --features opus` | 693 通过，0 失败，2 项按原设置忽略 |
| Release 视频专项 | 51 通过。覆盖端到端回环、弱网、自适应、关键帧等待、FEC 与接收流水线 |
| Release 核心库与解析 | 启用 testutil 的库测试 309 通过，1 项按原设置忽略。设置 `YQ_FUZZ_ROUNDS=1000000` 后 10 项解析测试通过 |
| Flutter | 206 项测试通过。单独运行[Windows 启动测试](../../app_flutter/test/windows_startup_smoke.dart)，真实 Release DLL 在隔离配置下连续两次启动均保持首次设置页可见，入站关闭且无票据 |
| Windows 安装程序与便携包 | 构建成功。临时解包与 ZIP 的 33 个文件逐项一致，GNB 的 9 项内容均符合固定清单。单独校验默认模式与显式 `-IncludeGnb` 均通过 |

**反向验包**　在临时目录另建四种 ZIP 并分别重算外层 SHA-256。缺失 `wintun.dll`、修改 `gnb/NOTICE.txt`、额外 `gnb/local.conf`、重复 `gnb/GNB.EXE` 均触发对应拒绝原因。原始交付目录复查通过。

**安装程序占用**　首次解包校验通过后，Windows 仍占用安装程序，阻断交付目录生成。打包脚本现在显式释放进程句柄，仅对本地文件占用或访问错误有限重试目录移动。重新构建后完整通过。

### 本地开发包指纹

使用 `dist/windows-0.5-phase2-verified/` 中的整套文件。此包未签名，尚未发布。下表仅适用于本次构建。

| 文件 | 字节 | SHA-256 |
| --- | ---: | --- |
| `YQdesk-Setup-0.3.0-x64.exe` | 22,782,681 | `1301c32c714cd3b3df37afa91efe073c1faa1aa18b09dbc18b0450ab6d7f3dff` |
| `YQdesk-windows-x64.zip` | 44,173,623 | `1589728e3fbd04a42801b0c1a7c95d5c1f699a3e0267863a40b0b355cd7f3ca7` |
