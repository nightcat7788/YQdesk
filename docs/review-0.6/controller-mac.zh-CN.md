# YQdesk 0.6 首轮开发记录

本轮从 [0.5.0+27](../review-0.5/ga-27.zh-CN.md) 开始，按[设计稿](../superpowers/specs/2026-12-30-yqdesk-0.6-myvnc.md)先修复固定画质恢复，再接入 Mac 主控。首轮 Dev1 沿用当时的版本号。后续内测进展见 [0.6.0+28 验证记录](desktop-28.zh-CN.md)。Mac 主控默认只读，真机验收前控制仅供显式开启的测试构建使用。

## 固定画质恢复

[发送端](../../crates/yq-core/src/media/send.rs)在固定画质模式下按当前编码器的生命周期管理恢复。H.264 等固定码率视频在两秒内累计三次关键帧请求时临时降档，保底值不会把低于 500 kbps 的配置向上抬高。V1、V2 和无损 4:4:4 不走这条回升路径。

- 以最后一次请求为起点，安静两秒且恢复期已结束后，在下一张新采集画面上升到降档值与原档的中点。安静三秒后恢复原档。新请求会推迟升档，新一轮连续请求可再次降档。
- 静止期间不为升档唤醒采集，也不用静态补帧触发重建。长时间静止后的第一张新画面可以直接恢复原档。换档、切屏或重连后由新的发送管线决定目标。
- 编码线程在重建返回成功后才更新统计目标。失败时保留上次成功值，同一目标最多尝试三次，间隔至少一秒。该值表示编码器接受的目标，实际吞吐和画质需另测。

### 同一份回环实验的前后对照

以 1920×1080、固定 4000 kbps 为例，沿用[原始实验](../superpowers/specs/2026-12-30-yqdesk-0.6-piulink.md#21-先补测固定画质的升档)。使用真实发送循环、本机连接和记录重建调用的模拟编码器。两组长测均持续读取完整帧，表中数值为实际收到的重建目标，单位 kbps。

| 关键帧请求与接收条件 | +27 | 本轮 | 观察窗口 |
| --- | --- | --- | --- |
| 2 次 | 无重建 | 无重建 | 3 秒 |
| 3 次，不确认关键帧 | 2000 | 2000 → 3000 → 4000 | 33 秒 |
| 3 次，确认关键帧 | 2000 | 2000 → 3000 → 4000 | 33 秒 |
| 3 次，开启帧内刷新 | 2000 | 2000 → 3000 → 4000 | 6 秒 |

修复后的两组长测在 600 毫秒、3 秒、6 秒分别读到统计目标 2000、3000、4000，至第 33 秒没有再次重建。[回归测试](../../crates/yq-core/tests/recovery.rs)核对了编码器调用序列、统计目标、孤立请求和低码率保底。模拟数据固定每帧 2048 字节，无法据此判断真实硬件的输出码率。

## Mac 主控

| 接入点 | 本轮实现 |
| --- | --- |
| [接收与会话](../../crates/yq-ffi/src/controller_host.rs) | Mac 仅协商 H.264，沿用已有连接、授权和重连。纯文件或终端会话不启动解码。切屏时清除旧画面及取帧状态。普通视频与纠错分片在记录序号前过滤其他显示器。 |
| [Rust 解码适配](../../crates/yq-ffi/src/mac_controller.rs) | 保留 Annex B 的所有图像切片，缓存 SPS、PPS，转换为 AVCC 样本。解码失败的关键帧会唤醒原有的关键帧恢复流程。 |
| [VideoToolbox](../../crates/yq-ffi/src/macos_decoder.m) | 参数不变时复用会话，单次等待最多 500 毫秒。每次提交独立持有结果，超时或重建后的迟到画面不会交给下一帧。按[编码尺寸](https://developer.apple.com/documentation/coremedia/cmvideoformatdescriptiongetdimensions%28_%3A%29)与[可见尺寸](https://developer.apple.com/documentation/coremedia/cmvideoformatdescriptiongetpresentationdimensions%28_%3Ausepixelaspectratio%3Ausecleanaperture%3A%29)分别核对填充与裁剪。 |
| [Flutter 纹理](../../app_flutter/macos/Runner/MacVideoTexture.swift) | 保留当前代最新的 BGRA 像素缓冲，合并平台线程通知。提交后先让界面挂载纹理，按 [Flutter 取帧回调](https://api.flutter.dev/macos-embedder/protocol_flutter_texture-p.html)确认引擎实际取用。Dev1 使用源序号加 1 作为回执。+28 保留 0 表示等待，界面改用本地递增的首帧回执，避免发送端重启后重复的源序号被判为旧画面。 |
| [输入与桌面预览](../../app_flutter/lib/src/screens/stream_screen.dart) | 预览只读。控制构建还要求远端授权、当前画面已取用、布局匹配、窗口和画布有焦点且无阻塞弹窗。失焦与切屏释放输入。文件、终端已有权限与桌面控制分开。Mac 音频、游戏鼠标锁定及 4:4:4 待后续评估。 |

## 验证与发布边界

| 本地检查 | 结果 |
| --- | --- |
| Rust 核心库、发送、接收、纠错、自适应与恢复套件 | 454 项通过。真实网络组播发现测试按项目设置忽略 1 项。 |
| Rust FFI 库 | 224 项通过，含 Mac 码流转换、静止首帧、纹理重注册与旧屏回环。 |
| Flutter 默认测试与控制开关定向测试 | 默认 321 项通过，开启控制后另跑 47 项通过。两次覆盖范围有重合。Dart 分析通过。 |
| Apple 平台 | 已检查原生脚本语法、Xcode 文件引用及模拟条件下的 Rust 类型。Windows 无 Apple SDK，尚未运行 Apple 平台编译、RunnerTests 和 VideoToolbox 真机烟测。 |

Windows 已验证 Rust 发送和接收、模拟解码器回环、Flutter 只读和控制开关。回环先发送旧屏序号 999 的关键帧，再发送目标屏损坏的序号 0 帧，最后只发一张有效关键帧。接收器应针对目标屏请求恢复，Flutter 取帧前保持等待，注销后回执失效，重新注册仍能取到静止桌面。该测试使用模拟的 Apple 接口。

在 Mac 上从项目根目录执行以下命令。第一条运行[原生烟测](../../scripts/mac_decoder_smoke.m)、Rust 解码接入、Flutter 和 RunnerTests。第二条构建默认只读客户端。第三条仅用于测试已授权控制。构建复用[原有直装打包脚本](../../tools/build-macos-host.sh)，不会代替目标 Windows 设备上的连接授权。

默认打包不携带 GNB 二进制，只能验证局域网。跨网验收时通过 `YQDESK_MAC_GNB_DIR` 指定与 Mac 架构匹配、含 `gnb` 和 `gnb_ctl` 的本地工具目录，沿用原有打包检查。

```sh
bash tools/test-macos-controller.sh
bash tools/build-macos-host.sh
YQ_MAC_CONTROL=true bash tools/build-macos-host.sh
```

真机验收需分别记录局域网和 GNB 路线。Windows 端用高清、原画复测持续滚动、静止 30 秒后滚动、恢复中换档和编码器拒绝。Mac 端先验收单帧静止、切屏、纹理重注册、坏帧恢复和断线重连，再用控制构建测试 1× / 2× 外屏、黑边、按键释放、撤权与文件并行传输。Apple SDK 构建、Mac 真机呈现和双机操作通过前保持默认只读。
