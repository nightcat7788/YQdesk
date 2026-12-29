# 0.5 首轮开发验证

本文仅记录首轮构建。[第二阶段验证](phase2.zh-CN.md)另列专网与交付回归结果。

**结论**　Windows 本地开发构建、Rust 工作区、Flutter 测试及下列 Release 专项通过。可以评审新入口与连接流程。GNB 真实异地双机、安装升级和移动真机仍待验收。[开发计划](../YQDESK_0.5_PLAN.zh-CN.md)中的出货要求继续有效。

验证对象为基于 `6d8d77c62554` 的本地工作树，包含已有试点修改和本轮重构。应用版本保持 `0.3.0+3`。以下数字按实际运行批次分别列出，不跨批次求和。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` 与 `cargo clippy -p yq-ffi --all-targets -- -D warnings` | 通过 |
| `cargo test --workspace --no-fail-fast` | 全量复跑 1,291 通过，0 失败，49 按原有标记忽略 |
| `cargo test --release -p yq-core --features testutil --lib` | 306 通过，0 失败，1 个真实多播测试按原有标记忽略 |
| `cargo test --release -p yq-core --no-fail-fast --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience --test fec_stream --test receiver_pipeline` | 51 通过，含单帧恢复后紧接第二次停顿的判定、弱网、回环及纠错 |
| `flutter analyze --no-pub` 和 `flutter test --no-pub --reporter expanded` | 无分析问题，204 通过。包含新增的 10 项[内网与导航测试](../../app_flutter/test/gnb_network_test.dart) |
| `cargo build --release -p yq-ffi -p yq-service -p yq-cli` 和 `flutter build windows --release --no-pub` | 均通过。将三个原生组件放入本地运行目录并逐个比对哈希 |
| [Windows 启动测试](../../app_flutter/test/windows_startup_smoke.dart) | 1 通过。加载真实 Release DLL，使用隔离数据目录连续初始化两次，首次设置保持可见，入站保持关闭，票据为空 |

### 曾经失败的检查

首次完整 Rust 测试出现两项失败。分享接口回环验收在原定 8 秒内没有完成目录登记，随后共享锁处于异常状态，访问初始化用例也失败。原测试指定了本地目录，却未指定回环中继，启动时可能等待外网端点上线。单次独立复跑曾通过，不能据此排除依赖。

[回环夹具](../../crates/yq-ffi/tests/ffi_acceptance.rs#L667)现使用同进程的本地中继，同时比较分享记录中的设备号和本机登记结果。仍然走真实 C ABI、冷启动、目录注册、创建和撤销流程。未修改超时、帧时序、原有忽略项或断言阈值。修复后的完整工作区测试中两个用例均通过。生产环境的公网中继启动耗时仍需独立验证。

单独运行 `cargo test -p yq-ffi --test ffi_acceptance`，6 项通过。分享用例再连续复跑 3 次，分别耗时 4.76、4.66、4.69 秒。回环中继使本用例可以在无需公网中继成功的条件下完成，仍允许底层网络库执行备用线路查询。

**待查日志**　完整工作区和单独验收均出现过 iroh 提示端点释放前未调用 `Endpoint::close`。先前试点日志也有同类记录。尚未定位具体所有者或证实生产会话存在资源泄漏。后续应区分测试夹具与产品运行时，检查重复初始化、退出、取消和切换线路后的任务退出、句柄及端口占用。

### 交互检查

- 桌面可从主导航和已有 GNB 状态入口访问，专网优先直接打开内网页。标准模式跳转至可见的路由控件。缺组件跳转至配置区域，不自动启用服务。
- 仅地址、旧状态、未识别节点、多个目标冲突、本机地址、断开或组网变更均不得从内网页误发起连接。密码提交前重新检查设备和组网配置。LAN 回退的两条 Rust 测试分别覆盖身份冲突与相同身份更换地址。
- 模拟快照下查看了 1280 × 820 浅色、390 × 844 深色、320 × 720 浅色界面。小屏组件测试另覆盖两种主题。截图中的设备、地址、打通状态与延迟仅用于界面评审。

### 构建识别与后续检查

本地运行目录为 `app_flutter/build/windows/x64/runner/Release/`。本轮构建的两个关键文件 SHA-256 如下。

| 文件 | SHA-256 |
| --- | --- |
| `data/app.so` | `3562645D450DCF44C8507C23C285443C7944FCB1AFF6B9A970332C549D48EE0E` |
| `yq_ffi.dll` | `A3B009A5845FB5A4991D15DBB561540F4216E6BDD9366D86A3A8D675443B7531` |

本地运行目录存在 GNB 组件，标准发行包默认不包含这些文件。未重新发布安装包，未修改既有 Windows 试点包。没有在本次验证中启用虚拟网卡、安装系统服务或控制其他设备。后续需在两个干净环境检查组件交付，在不同物理网络上记录真实会话路径与帧表现。独立 Opus、扩展解析器随机测试、全渠道签名与安装包回归另按发布门禁执行。
