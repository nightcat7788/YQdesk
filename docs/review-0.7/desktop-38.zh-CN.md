# YQdesk 0.7.0+38 · 虚拟屏实测与弱网输入

## 如何使用

Windows 被控端打开「设置 → 常规 → 虚拟显示器与无屏远控」，点击「重新检测」。如果只有 GameViewer 空输出，可安装 MttVDD。系统首次安装可能默认复制主屏，这时先在被控端按 Win+P 选择「仅电脑屏幕」或「扩展」，再重新检测。驱动就绪后重新连接，在控制中心的「远程分辨率」区域点击「匹配本次窗口」，等新画面可操作后开启「持续跟随窗口」。点击「恢复原屏」可退出虚拟屏。重新连接后需再次启用跟随。

Windows 的「运动优先」仍由被控端在「设置 → 常规 → 被控端画面试验」开启，下次连接生效。服务托管期间此开关不可用。验证时保持双方的画质和帧率档位相同。

## 驱动为什么无法使用

本机 GameViewer 设备在 Windows 中报告正常，但只有 10 个空槽位，每个均无显示模式。原来 [PnPUtil 的 /install](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/pnputil-command-syntax#add-driver) 只能更新匹配的现有设备。实测安装前没有 MttVDD 根设备。[上游安装示例](https://github.com/VirtualDrivers/Virtual-Display-Driver/blob/26.12.3/Community%20Scripts/silent-install.ps1#L49-L53)使用 `Root\MttVDD`。

- [驱动安装](../../crates/yq-platform-windows/src/mtt_device.rs)使用现有安装包里的 `yq-cli.exe` 请求管理员确认。首次安装时通过 SetupAPI 注册 MttVDD 根设备，再由 Windows 匹配驱动。按完整硬件 ID 识别现有设备，绑定失败只对本次新创建设备尝试回滚。安装和检测分开，重启提示保留。
- 使用项目固定的 [26.12.3 Driver.Only 包](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/26.12.3)。下载时核对压缩包 SHA-256，安装时再次校验对应架构的 INF、CAT 和 DLL。此次核对了 x64、ARM64 的归档摘要与 Windows 目录签名。实装仅限 x64。安装后 PnPUtil 显示发布者为 SignPath Foundation，设备处于 Started 状态。WMI 的 Win32_PnPSignedDriver.IsSigned 返回 False，单独核对已安装的 CAT 与 DLL，两者的 Get-AuthenticodeSignature 均为 Valid，且摘要与下载包一致。手动提供其他版本的 MttVDD 文件会因与固定版本不一致而停止，其他厂商的 INF 仍走 PnPUtil。
- [上游驱动的命令处理](https://github.com/VirtualDrivers/Virtual-Display-Driver/blob/26.12.3/Virtual%20Display%20Driver%20%28HDR%29/MttVDD/Driver.cpp#L2163-L2389)没有旧代码调用的 `setresolution`。本版只对已确认归属的虚拟输出使用 Windows 显示模式。挂载新屏时将其放在已有桌面右侧，避免和物理主屏重叠。首次匹配非标准尺寸时也按该虚拟屏的可用模式选择临近尺寸。
- 首次挂载先记录 GDI 设备身份，再等待采集端同步。激活失败时核对恢复记录和当前布局，已恢复时允许同一会话重试，未能核实则保留恢复记录。

## Windows 真实虚拟屏

用户授权后，在 Windows 11 x64、Intel Arc 130T 上安装了 MttVDD 26.12.3.103。保留了 GameViewer、物理显卡和原有配置。系统认出 1 个新虚拟显示器，共列出 36 个模式，覆盖 800 × 600、1280 × 720、1366 × 768、1920 × 1080、2560 × 1440、3840 × 2160。未写入自定义分辨率或重启全局驱动。

[实机测试](../../crates/yq-platform-windows/tests/live_virtual_follow.rs)调整一个隐藏的真实 Win32 窗口，读取客户区物理像素，调用生产环境的匹配、持续跟随与恢复逻辑。不发送真实鼠标键盘输入，不保存桌面像素。每次核对 GDI 和采集 GPU 的 DXGI 输出。对物理主屏 ID 的改屏请求均被拒绝。

| 实测 | 开始状态 | 结果 |
| --- | --- | --- |
| 第一轮 | Windows 初装为复制，验证拓扑后临时切到扩展，虚拟屏为 800 × 600 | 5 次切换，恢复 800 × 600，随后回到原单屏 |
| 第二轮 | 仅物理主屏，由 YQdesk 挂载 1920 × 1080 | 5 次切换，退出自动恢复单屏 |
| 第三轮 | 仅物理主屏，首次请求 1902 × 1078，匹配至 1920 × 1080 | 初次匹配及随后 5 次切换均读取到实际桌面采集首帧，尺寸全部一致，退出恢复单屏 |

[15 次逐次记录](desktop-38-displays.csv)中，12 次标准尺寸精确匹配，3 次 1410 × 922 均回退至 1366 × 768。被控端处理时长中位 496.44 ms，范围 363.89 至 652.23 ms。计时从请求进入控制器到返回实际显示模式，未计入主控端 300 ms 防抖、网络、首次采集、视频编码和 Flutter 合成。实机窗口测试没有覆盖双机真实远控。物理主屏始终为 3072 × 1920，退出后 Windows 活动拓扑只有该屏。驱动保留供下次连接使用。

## 弱网下的输入延迟

[原配对测试](../../crates/yq-core/tests/refine_latency.rs)中同一进程所有链路共用抖动时钟，前后两组即便使用同一个种子，也会错开数秒的抖动序列。[模拟器](../../crates/yq-core/src/transport/impair.rs)现在从每条链路的首包开始计时，并有错开 4407 ms 重放与首包丢失测试。只调整模拟器，保持真实网络的收发路径不变。QUIC 握手时长、丢失的具体包及线程调度仍会随运行变化。

试验使用 4 Mbps 双向共享队列、单程 15 ms、±30 ms 相关抖动、2% 丢包。每轮 6 段、每段 26 次滚轮输入，间隔按 60 Hz，模拟编码为每帧 8 KiB。使用真实 QUIC、输入和回报通道，模拟画面、注入、编解码和提交。每对共用种子，AB 与 BA 交替。用 35000 至 35007 比较运动优先开启与关闭。单项试验用 38000 至 38015，两边均开启 +37 运动优先与末帧恢复，只改变视频写入策略。确定发送方案后，再用 39000 至 39015 独立复测完整开关。

输入送达从发送计至模拟注入，回显从发送计至对应新画面提交。帧间隔只统计每段内的有效更新。下表按每对候选减基线取中位，时间单位为毫秒，负数表示耗时减少。不同批次的基线数值有浮动，应逐对比较。[原始记录](desktop-38-latency.csv)保留每轮的排队峰值、丢包、有效帧数与段尾交付。首批对照期间同时进行了驱动安装或显示试验，作为探索数据保留。后续单项比较和完整开关复测单独运行。

| 对照 | 对数 | 输入 P95 | 回显 P95 | 恢复操作 P95 | 帧间隔 P99 | 最长停顿 | 有效帧数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| paired38 原运动优先开关 | 8 | +2.71 | −2.13 | −25.59 | −27.66 | −24.26 | −2 |
| split38 两批 5 ms，完整开关 | 8 | −1.67 | +0.61 | +1.60 | −17.95 | −40.13 | +4.5 |
| isolated38 两批 5 ms，单项 | 16 | +0.99 | −3.76 | −0.41 | −16.82 | −15.23 | +5 |
| thirds38 三批 4 / 8 ms，单项 | 16 | −1.42 | −15.20 | +19.19 | +1.33 | +0.19 | −4.5 |
| toggle38 三批 4 / 8 ms，完整开关 | 8 | −1.47 | +12.34 | −6.93 | −42.55 | −51.90 | +1.5 |
| gap38 两批 7 ms，单项 | 16 | −1.89 | +8.97 | −6.65 | −5.69 | +1.86 | −5 |
| gapToggle38 两批 7 ms，完整开关 | 8 | +2.14 | −18.21 | −13.60 | −31.75 | −74.84 | −1.5 |
| validation38 三批 4 / 8 ms，独立复测完整开关 | 16 | −1.80 | +6.50 | −0.92 | −27.21 | −48.47 | −6 |

### 发送策略与取舍

采用[三批写入](../../crates/yq-core/src/media/send.rs)。运动优先开启且近期收到拥塞反馈时，把不走纠错分片的 6 至 24 KiB 增量帧按三段写入同一个 QUIC 流，给共用瓶颈队列中的操作事件留出空隙。首段与帧头一起提交，后两段以本次打开流的时间为起点，分别排在第 4 和第 8 ms。已经用掉的时间从等待中扣除，仍受原有写超时限制。三段共享同一块编码数据，帧头、字节顺序和协议不变。关键帧、纠错分片、正常网络和未开启试验的会话均不增加等待。

两批 5 ms 的完整开关组有一段末帧未送达，单项比较中输入 P95 增加 0.99 ms。两批 7 ms 的完整开关组输入 P95 增加 2.14 ms。三批写入在单项和初始完整开关两组比较中都降低了输入 P95，选为本轮试用方案。

- 相对 +37 的运动优先，三批写入在 16 对单项试验中降低输入和回显 P95，但恢复操作 P95 增加 19.19 ms，有效帧数减少 4.5，未通过全部指标。两组均送达 96/96 个段尾，暂停后恢复 80/80 次。
- 相对默认关闭，三批写入在初始 8 对完整开关试验中降低输入 P95、帧间隔 P99 和最长停顿。回显 P95 增加 12.34 ms。两组均送达 48/48 个段尾，暂停后恢复 40/40 次。
- 独立复测的 16 对中，输入 P95 有 9 对下降，7 对上升。两组各收到 2496/2496 次输入，暂停后均恢复 80/80 次。段尾均送达 95/96，关闭时种子 39007、开启时种子 39008 各漏一段。帧间隔 P99 与最长停顿各有 12 对下降。回显 P95 的配对中位数增加 6.50 ms。有效帧数合计从 1020 降至 1000，逐对差的中位数为 −6 帧。该指标未达到[设计验收条件](../superpowers/specs/2026-12-31-yqdesk-0.7-desktop.md#L108)。

操作送达和画面可见是两种不同的体验。每次输入都计入送达耗时。只有实际提交的新画面才计入回显和帧间隔，未显示的末帧另记。输入送达的改善较小，个别样本仍会变慢。下一轮应优先检查滚动时的迟到丢帧和关键帧请求，再按同样的口径复测回显和有效帧数。独立复测中，两组迟到帧总数从 97 增至 119，请求关键帧总数从 67 增至 84，尚不能据此认定原因。

## 构建和回归范围

- Windows x64 Release，程序和安装包均为 0.7.0+38。安装包与免安装包未做发布签名。已核对版本、图标、36 项打包文件和 SHA-256。未覆盖安装本机的常驻服务。
- Rust 定向回归通过 791 项。其中 Windows 驱动探针、显示管理和安装器 28 项，核心库及协议、收发、会话和回环 510 项，FFI 240 项，CLI 13 项。真实改屏和弱网试验另外记录。相关库、CLI 与专项测试的 Clippy 检查通过。
- Flutter 静态分析无问题，419 项测试通过。另运行 1 项 Windows 发布版 DLL 启动测试，及 55 项启用 Mac 主控特性的界面测试。这些界面测试在 Windows 上运行，未覆盖 Mac 真机。
- 本次验证不包含双机实网、GNB、并发传文件与拖拽、断线恢复或高速录像的端到端测量。继续保留按会话启用的虚拟屏跟随，运动优先默认关闭。

## 复测命令

在 Windows 仓库根目录运行。安装驱动须在被控端确认系统管理员提示。只读探针与正式改屏测试分开执行。改屏用例仅适合没有其他显示会话、带物理主屏和唯一可用虚拟屏的交互桌面。用例结束后核对原屏幕布局，若无法核实则保留恢复记录。

```powershell
cargo test --locked -p yq-platform-windows --lib mtt_device
cargo test --locked -p yq-platform-windows --lib inspect_virtual_display_readiness -- --ignored --nocapture
cargo test --locked -p yq-platform-windows --lib virtual_display
$env:YQDESK_LIVE_VDD='1'
try {
    cargo test --locked -p yq-platform-windows --test live_virtual_follow -- --ignored --nocapture
} finally {
    Remove-Item -LiteralPath Env:YQDESK_LIVE_VDD
}
cargo test --locked -p yq-core --lib correlated_jitter
cargo test --release --locked -p yq-core --test refine_latency scroll_with_input_pacing -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p yq-core --test refine_latency scroll_pause_resume -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p yq-core --test refine_latency scroll_validation -- --ignored --nocapture --test-threads=1
```
