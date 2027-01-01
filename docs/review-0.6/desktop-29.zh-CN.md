# YQdesk 0.6.0+29 桌面内测

建议主控端和被控端都更新。被控端处理发送节奏和输入积压，主控端处理关键帧请求和文字显示。二者沿用原协议。Windows x64 安装包及免安装包供内部试用，未签名。上一版的[窗口恢复、固定画质回升和无屏恢复](desktop-28.zh-CN.md)继续保留。

## 弱网下的停顿

复现时先连续显示 6 秒，再停掉视频，在同一条连接和同一组显示纹理上恢复，再观察 6 秒。主控端保留一张旧纹理，首张新画面出现后释放它。测试直接生成图案，使用本机 Windows 硬件编解码和真实 QUIC 传输，链路由进程内模拟器施加限速、丢包和时延。没有采集用户桌面。

* [硬件编码输出](../../crates/yq-platform-windows/src/encoder.rs)只对可识别的 H.264 和 HEVC Annex B 图像片处理连续至少 64 字节的尾零。保留末尾两个零、所有非零字节和分隔符。原始编码样本、AV1 和 4:4:4 路径保持原样。
* [固定画质发送端](../../crates/yq-core/src/media/send.rs)在自动纠错模式下识别连续两份异常反馈。如果新帧只有帧头到达、解码没有进展且有帧过期，就暂时降低送入编码器的频率。积压超出正常在途余量且出现过期帧或持续交付停顿时，也会触发该保护。最后一次触发后，限帧按 10、15、20 帧/秒分段放开，1 秒后撤销这层限制。保留用户选择的帧率上限和原有画质恢复机制。
* [纠错控制](../../crates/yq-core/src/media/fec.rs)在低积压时合并短时间内分散的缺片信号。[接收端](../../crates/yq-core/src/media/recv.rs)仅在已恢复同步且更新的关键帧已提交时，合并被覆盖的旧请求。新的断点仍会立即请求恢复。
* [内网连接](../../crates/yq-ffi/src/intranet.rs)从 BBR3 调整为 [CUBIC](../../crates/yq-core/src/transport/endpoint.rs)。这项选择作用于共用连接，包含后台文件传输、无界面连接及同一连接上的其他流。它优先满足本次桌面恢复，在高丢包链路上大文件的吞吐可能下降。保留其他控制算法和测试入口。

### 恢复阶段实测

1920 × 1080，H.264，60 帧/秒上限，高清目标 8 Mbps，GOP 600。每次测试用 4 个工作线程。下表报告恢复后的 6 秒，包含重新初始化耗时。「可读帧」按实际读到的新 DXGI 纹理计数，读帧线程可能跳过中间帧。P95 为采集到 DXGI 提交耗时。最长间隔按相邻提交时间计算，另列末帧到观察结束的空白时间。这些数据无法代表鼠标到人眼的全链路延迟。

| 链路与画面 | 首图 ms | 可读帧 | P95 ms | 最长间隔 ms | 尾部空白 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 无损，复杂 | 330 | 341 | 17 | 29 | 25 |
| 限速 4 Mbps，普通 | 365 | 310 | 63 | 234 | 20 |
| 丢包 2%，普通 | 437 | 137 | 215 | 405 | 25 |
| 丢包 2%，复杂 | 396 | 80 | 263 | 684 | 40 |
| 丢包 2% 加抖动，普通 | 411 | 134 | 91 | 254 | 51 |

限速队列为 100 毫秒。丢包组单程延时 15 毫秒，抖动组另加随时间变化的 ±30 毫秒扰动，最短延时为 0。每个阶段都要求 3 秒内读到新纹理，至少读取 30 帧，相邻间隔和尾部空白都小于 2 秒。两个旧版 GOP 120 压力用例也通过，合计 7 项。

用 +28 源码加同样的高清测试程序复测，沿用当时的 BBR3。两轮丢包测试中，普通桌面恢复分别读到 55、47 帧，复杂画面分别为 2、22 帧。后者的最长间隔是 1233、1159 毫秒。四次测试只有一次满足全部门槛。+28 的 4 Mbps 限速和无损复杂画面各测一次，分别为 222 和 346 帧。上述数据来自同一台 Windows 主机的短时测试。各版本使用各自默认的传输策略，无法把改善归功于某一处代码。

另一次独立复跑，4 Mbps 限速、普通丢包、复杂画面丢包和丢包叠加抖动的可读帧分别为 189、163、79 和 126。复杂画面这次的 P95 为 638 毫秒，最长间隔 1103 毫秒。两次都通过恢复标准，持续高运动时仍能感觉到停顿。限速表现有波动，暂不能断言限速时的帧率稳定高于 +28。

选择控制器时，早期 Delay 试验曾在单纯丢包下取得较好结果，但加抖动后出现了超过 3 秒的末尾停顿。已撤销实验性调速和诊断代码。

## 操作延迟

[被控端输入队列](../../crates/yq-core/src/input.rs)在已到达的绝对坐标中选择序号最新的位置。遇到可靠通道的按键、点击或拖拽边界时分段处理，释放所有输入前跳过旧移动。滚轮、相对位移和可靠流原有顺序保留。读取当前队列后立即返回，无需等下一次移动。

积压测试把间隔 2 毫秒的 64 个位置一次性排队，旧路径从第 1 个开始，新路径只消费第 64 个。两个样点的时间戳相差 126 毫秒。这个数字描述模拟队列里的样点年龄，实际操作延迟还包含设备、网络、编码和显示。

## 高清文字

Windows 和 Mac 主控在「高清」或「原画」下，打开会话工具栏的缩放选项，选择 **原始 1:1**。一个远端像素对应一个本地物理像素。画面比窗口大时用方向按钮查看边缘，点「适应窗口」回到全景。切换屏幕、退出会话或选择流畅档时退出原始像素模式。默认完整显示桌面，需要缩放时继续平滑采样。

[显示区域和鼠标映射](../../app_flutter/lib/src/widgets/stream_viewport_controls.dart)共用同一矩形。原始像素模式或刚好匹配物理尺寸时，视频边缘对齐整数物理像素，防止居中时偏移半个像素。[Flutter 绘制测试](../../app_flutter/test/native_pixel_view_test.dart)把 20 × 11 的单像素黑白竖线放进 23 × 11 的绘制区。在 100%、125%、150%、200% 四档系统缩放下，旧居中方式的 209 个取样点均混成灰色，对齐后灰色点为 0。额外覆盖 4K 平移、点击映射、黑边和窄窗口。此项只衡量绘制阶段，无法还原编码器已经丢失的细节。

## 编码与回归

[编码对照](../../crates/yq-platform-windows/tests/encoder_rate.rs)在同一块显卡上分别保留原始输出和待发送内容。表中只计编码数据，未计协议和纠错开销。简单画面中大量尾零来自本机编码器的码率填充，节省比例不能外推到常规视频或其他显卡。

| 180 帧合成图案 | 原始字节 | 发送字节 | 解码比较 |
| --- | ---: | ---: | --- |
| H.264 简单 | 1,999,845 | 64,939 | 硬件解码逐帧一致 |
| HEVC 简单 | 2,000,024 | 38,811 | 149 帧有长尾零，软件解码逐帧一致 |
| HEVC 复杂 | 3,737,460 | 3,737,460 | 无长尾零，软件解码逐帧一致 |

本机没有 HEVC 解码 MFT，使用独立的 FFmpeg 解码器验证 HEVC。固定画质的硬件码率预算也按 4000 → 2000 → 3000 → 4000 kbps 回升，每次重建的首帧为关键帧。

| 验证范围 | 结果 |
| --- | --- |
| Rust 核心库、输入、视频、纠错和恢复 | 500 项通过，1 项真实组播发现测试跳过 |
| FFI | 231 项通过 |
| Windows 平台定向测试 | 18 项通过 |
| Windows 硬件链路与编码验证 | 7 项恢复、3 项编码通过 |
| Flutter 全量与静态分析 | 347 项通过，分析无问题 |
| 启用 Mac 主控开关的定向回归 | 72 项通过，运行于 Windows，未验证 Mac 实机 |

安装程序内部提取检查、免安装包 36 项文件及 SHA-256 检查通过。解压后的客户端、Dart 产物、FFI、CLI 和服务与构建产物逐字节一致。Flutter 和 FFI 动态库可加载，FFI 接口版本与 CLI 版本检查通过。测试机正运行已有客户端，[Windows 单实例机制](../../app_flutter/windows/runner/main.cpp)会唤醒原窗口，未关闭现有客户端或启动新版主窗口，也未安装或更换服务。

## 如何复测

```powershell
cargo test --locked --release -p yq-platform-windows --features testutil --test synthetic_resume -- --ignored --nocapture --test-threads=1
cargo test --locked --release -p yq-platform-windows --features testutil --test encoder_rate -- --ignored --nocapture --test-threads=1 h264_transport_compaction_preserves_pixels fixed_tier_recovery_restores_the_hardware_budget_and_keyframe
cargo test --locked -p yq-core --features testutil --lib --test receiver_pipeline --test fec_stream --test recovery --test adaptation --test adapt_v2 --test sender_pipeline --test controller_input --test input_stream --test input_wire -- --test-threads=4
cargo test --locked -p yq-ffi --lib -- --test-threads=4
Set-Location app_flutter
dart analyze lib test
flutter test --no-pub --reporter expanded
```

[恢复用例](../../crates/yq-platform-windows/tests/synthetic_resume.rs)默认使用客户端的拥塞控制策略。可在独立 PowerShell 进程设置 `$env:YQ_TEST_CC='bbr3'`、`'cubic'` 或 `'delay'` 后重跑高清用例，只对测试生效。验证 HEVC 时把 `YQ_TEST_FFMPEG` 指向可用的 FFmpeg 可执行文件，在仓库根目录运行以下命令。

```powershell
cargo test --locked --release -p yq-platform-windows --features testutil --test encoder_rate -- --ignored --nocapture --test-threads=1 hevc_transport_compaction_matches_software_decode
```

## 双机验收

1. 两台机器固定相同分辨率和画质，分别记录直连及中继路径。每组连续滚动文档、拖动窗口、松开按键并隐藏再恢复至少 10 次。记录最长无新画面的时间和尾部停顿，另测限速解除后的画质恢复。
2. 在同一台主控上用高帧率相机同时拍鼠标动作及远端画面变化，分别记录点击、拖动和键入回显的中位数及 P95。
3. 对同一份 10–12 像素中英文和细线表格比较「适应」与「原始 1:1」，再叠加后台大文件传输，核对文字、点按位置和文件吞吐。与 UU 的对比也需固定网络、机器和内容后另测。
