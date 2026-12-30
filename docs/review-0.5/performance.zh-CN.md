# YQdesk 0.5 客户端体验与性能验证

## 从设备到会话

| 对照的 OpenRemote 源码 | YQdesk 的实现 |
| --- | --- |
| [设备列表](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/device_list.dart)、[全部设备](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/all_devices.dart) | [我的设备](../../app_flutter/lib/src/screens/devices_screen.dart)优先显示本机和在线局域网设备。卡片和列表都只构建可见区域及附近缓存，支持 Ctrl+F 或 ⌘F 搜索。窄屏点按卡片，桌面可以双击或点选远程桌面、终端。 |
| [设备状态](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/state/state_devices.dart) | 搜索、局域网、GNB 可用及标签筛选共用设备状态。GNB 筛选采用[专网页的判断](../../app_flutter/lib/src/models/gnb_network.dart)，排除本机、离线、租约冲突、节点未直连和忙碌状态。虚拟地址只作线索。 |
| [会话工具栏](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/session_toolbar.dart)、[网络监视](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/network_overlay.dart)、[统计记录](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/remote_stats_tracker.dart) | [悬浮条](../../app_flutter/lib/src/widgets/stream_hud.dart)显示实际线路与有效 RTT，需要时再看分辨率、帧率、码率和专网地址。重连时撤掉旧读数。虚拟键盘限 Android 和 iOS。 |
| [重连流程](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/reconnect.dart) | [连接器](../../crates/yq-ffi/src/gnb_dial.rs)串行尝试同网段直连和已核实身份的 GNB。无需等待无关目录查询。两条路都不通时停止并说明原因。权限、密码和身份校验继续生效。 |
| [视频帧队列](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/internal/viewer/frame_queue.go) | YQdesk 保持现有视频恢复和解码时序，在 [Windows 渲染端](../../crates/yq-platform-windows/src/flutter_present.rs)优先复用空闲共享纹理。Flutter 仍持有的纹理一直保留到释放。 |

参考版本固定为 `cde297e`。上述链接用于说明对照范围。测量比较的是同一台 Windows 机器上 YQdesk 本轮优化前后的构建。

## 连接验证

使用真实回环套接字、QUIC 握手和授权流程，注入 GNB 地址观察值和成员身份。单次测量从发起拨号到双方完成握手，排除节点准备和退出清理。为验证快路径，测试目录只接收 TCP 连接，不响应 HTTP。前两项一旦访问目录即失败。

| 场景 | 实测 | 约束 |
| --- | ---: | --- |
| 已知设备走局域网，目录挂起 | 30.143 ms | 无目录请求，最终线路为 LAN |
| 已知设备走模拟 GNB，目录挂起 | 27.041 ms | 无目录请求，最终线路为 GNB |
| 局域网无响应，存在已验证的 GNB 备用地址 | 944.407 ms | 含 900 ms 局域网等待，只触发一次授权 |

设备 ID 只复用最近 30 秒内已由当前目录确认、在线、唯一且与列表中公钥匹配的记录。局域网广播不能代替目录确认。换账号、换服务器或地址失效时重新核验。900 ms 只用于有已验证备用地址且无需密码时的局域网握手，单线路仍使用 2.5 秒上限。人工授权独立计时。详见[连接方式](../network-dual-mode-routing.md)。

这些测量不能推算异地 RTT 或输入到画面的总时延。异地 Windows 与 macOS 仍需按[双机清单](gnb-pair.zh-CN.md)实测，核对两端网卡、会话实际线路和授权次数。

## 界面和渲染开销

- [500 台设备测试](../../app_flutter/test/device_wall_scaling_test.dart)分别验证网格、列表和滚动。首屏和滚动后最多挂载 30 张卡片，滚出缓存的首行会释放。
- [原生状态测试](../../crates/yq-ffi/src/state.rs)在含 128 KiB 终端记录的样例中，首次完整状态为 134,947 字节，单次统计更新为 245 字节。文件、权限、设备和连接状态有任何常规变更，仍回到完整快照。旧客户端继续使用原有接口。
- [Flutter 桥接](../../app_flutter/lib/src/bridge/yq_ffi_bridge.dart)空闲每 200 ms 检查一次，连接后每 100 ms，连接中、重连或使用终端时每 40 ms。此间隔控制界面获知状态的速度。视频帧、输入事件和网络往返走各自的路径。Android 退出连接后停止 8 ms 的媒体定时器并释放临时缓冲。
- Windows 初始分配两张 BGRA8 共享纹理，读写冲突时增加到四个活动槽位。四张都在读取时允许替换并保留旧纹理至回调释放。分辨率改变时从两张重新开始。按每像素 4 字节计算，少分配两张时，1080p 减少约 15.82 MiB，4K 减少约 63.28 MiB。这里给出的是像素数据量，驱动分配、对齐和在途资源会影响实际显存。

## 空闲状态实测

在同一台 Windows x64 电脑上，新旧两个 Release DLL 交替运行。各使用 9 个独立的 Python 进程与全新临时配置，每次获取首份快照后继续空闲 6 秒，每 200 ms 检查一次，共 30 次。每组取中位数。脚本校验首次使用时尚未开放远程访问。

| 原生运行时指标 | 优化前 | 本轮发布构建 |
| --- | ---: | ---: |
| 进程新增线程 | 16 | 6 |
| 私有内存增量 | 2.59 MiB | 2.00 MiB |
| 常驻内存增量 | 7.39 MiB | 7.16 MiB |
| 首份快照后的完整返回次数 | 7 | 1 |
| 有实际变化的返回次数 | 1 | 1 |
| 后续快照数据量 | 47,005 B | 6,715 B |
| 30 次轮询合计耗时 | 1.2774 ms | 0.9888 ms |
| 加载 DLL 到返回首份状态 | 51.38 ms | 47.63 ms |

该测试包括 DLL 加载和原生初始化，排除 Flutter 引擎、远控中的音视频、GPU 驱动和常驻系统服务。原生私有内存增量减少 0.59 MiB，轮询合计耗时减少约 23%。快照数据量是进程内界面传参，不代表网络带宽。9 轮测试期间该机也在执行回归测试，结果用于观察量级。

另一组各 5 次交替测试中，首份状态中位耗时从 40.86 ms 到 43.38 ms，新 DLL 的第一次加载曾达到 2,121 ms。启动结果受文件缓存、机器负载等影响，本轮不能据此断言应用冷启动加速。该组私有内存增量从 2.59 MiB 到 1.96 MiB，30 次轮询合计耗时从 1.1748 ms 到 0.8122 ms。

| 测试库 | SHA-256 |
| --- | --- |
| 此前的双线路构建 | `ceb43015bc7c33a70a406538d073f50c9c54dfcfe2688564a9d3189e2c11ac18` |
| 本轮 Windows 发布库 | `598c4726e5125c1460c9f0170ffef6fcb224ce4d260244be8ea52140b6bd0009` |

## 本次验证结果

| 检查项目 | 结果 |
| --- | --- |
| Rust 工作区 | 1,345 项通过，0 项失败，49 项按项目设置忽略。忽略项包括实际桌面、硬件、音频、剪贴板和双网切换等环境测试。 |
| Flutter | 分析通过，226 项测试通过。另用新发布 DLL 在隔离配置连续启动两次，首次设置保持关闭入站。 |
| Windows DXGI 纹理池 | 5 项定向检查通过，包含实际 GPU 分配、扩容、乱序释放与分辨率切换。 |
| Release 视频与网络 | 6 个测试套件共 51 项通过。其中的 300 帧合成回环用例保持原门槛，至少显示 290 帧，每个呈现帧的采集到显示时间小于 40 ms，测得 RTT 小于 5 ms。模拟采集、编解码和呈现零等待，不能将此门槛视作真实远程桌面的性能承诺。 |
| 关键回归 | 连续 10 轮共 130 次检查通过，包含目录无响应、局域网无响应、跨线路重连、拒绝授权、文件夹传输及连续停顿。 |
| 打包 | 9 份 GNB 及配套文件清单验证通过，安装包、便携包各核对 33 项。压缩包内 Flutter 启动器、界面资源、Rust DLL、服务、命令行与发布构建哈希相同。安装包未签名。 |

各项重复运行存在重叠，不能相加当成独立用例数。Rust 格式、工作区 Clippy 和 `git diff --check` 通过。未放宽原有测试阈值。

## 在 Windows 上复测

安装 Python 和 psutil 之后，使用两个版本完整的解压目录。请将下列旧包路径换成保留的上次构建目录。脚本只读 DLL，每次都创建临时用户及服务数据目录，不会安装、启动或停止系统服务。使用前确认旧版 DLL 为原有测试版本。

```powershell
cargo build --locked --release -p yq-ffi -p yq-service -p yq-cli
python tools/bench-ffi-idle.py target/release/yq_ffi.dll --baseline C:/test/previous/yq_ffi.dll --runs 9 --seconds 6
```

完整检查使用项目当前锁文件。Rust 测试使用独立的 `YQDESK_PROGRAM_DATA` 路径。视频压力用例与其他会大量占用 CPU 的构建分开运行，保留原始断言。

```powershell
$env:YQDESK_PROGRAM_DATA = Join-Path $env:TEMP ("yqdesk-run-" + [guid]::NewGuid())
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo test --locked -p yq-ffi --lib -- known_peer_reconnects silent_lan_yields --nocapture --test-threads=1
./tools/check-phase3.ps1
cargo test --locked --release -p yq-core --no-fail-fast --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience --test fec_stream --test receiver_pipeline
Push-Location app_flutter
flutter analyze --no-pub
flutter test --no-pub --reporter expanded
flutter build windows --release --no-pub
$env:YQDESK_PROGRAM_DATA = Join-Path $env:TEMP ("yqdesk-start-" + [guid]::NewGuid())
flutter test --no-pub test/windows_startup_smoke.dart --reporter expanded
Pop-Location
```

[Windows 打包脚本](../../packaging/windows/package.ps1)使用现有 Flutter 和 Rust Release 构建，传入 `-IncludeGnb`。使用[验包脚本](../../packaging/windows/test-package.ps1)检查同一输出目录。安装包的版本资源沿用项目配置 `0.3.0+3`。本轮 0.5 指开发阶段。本机未执行管理员服务安装、驱动加载、升级、重启或卸载。
