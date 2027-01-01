# YQdesk 0.8.0+46 · Mac 跨网内测

## 在 Mac 上构建

目标 Mac 需使用 macOS 12.3 或以上版本，并安装 Xcode 及命令行工具、Rust、Flutter、Python 3 和 CMake。请保留当前可用的应用，测试副本会生成在独立目录。

如果用 Xcode 的 External Build System 调用构建脚本，请关闭该目标的 `Pass build settings in environment`，避免外层的 `FLUTTER_BUILD_NAME` 等变量与 Flutter 冲突。在构建工具的 `PATH` 中加入 Flutter、Cargo 和 CMake 的可执行文件目录。CMake 也可以通过 `CMAKE` 指定可执行文件的绝对路径。新版脚本在找不到 `flutter` 时还会尝试 `$FLUTTER_ROOT/bin/flutter`。

把以下两个文件放在 Mac 的「下载」目录。只解压第一个，第二个留在源码目录外。

- `YQdesk-mac-0.8.0+46-source.zip` 包含 Mac 应用构建需要的 YQdesk 源码和依赖清单。
- `gnb-1.7.0-mac-build-inputs.zip` 包含经过筛选的 OpenGNB 编译输入和第三方许可文本。文件的 SHA-256 为 `1cfc115eaece3519cd92d90fbd926b513af485c9c0d1c012042694abb16d5de9`。请勿把原始开发归档、组网配置或密钥发给其他设备。

在 Mac 的终端执行以下命令。脚本会校验输入，编译本机架构的组件，检查授权脚本语法，完成本机临时签名并显示产物路径。

```sh
cd "$HOME/Downloads/YQdesk-mac-0.8.0+46-source" &&
python3 -B tools/build_macos_gnb_host.py "$HOME/Downloads/gnb-1.7.0-mac-build-inputs.zip"
```

如果这两个文件放在 `~/Downloads/YQdesk`，进入解压后的源码根目录，运行 `python3 -B tools/build_macos_gnb_host.py ../gnb-1.7.0-mac-build-inputs.zip`。旧版脚本单独运行会生成局域网版。修订后的 `tools/build-macos-host.sh` 也会识别上级目录的同名编译包，自动调用校验和组网构建流程。有 `CODEX-MAC.md` 却缺少编译包时会报错。普通源码检出未提供组件时仍可构建局域网版。

先确认新产物 `YQdesk.app/Contents/MacOS/` 同时包含 `gnb` 和 `gnb_ctl`，并通过 `python3 -B tools/check_macos_gnb.py <实际的MacOS目录>`。仅凭 +46 版本号无法区分两种包。退出旧版 YQdesk，打开本次生成的 `dist/mac-host-*/YQdesk.app`。使用普通用户运行。此构建用于 Mac 作为被控端的内部验证。

## 建立连接

1. 在 Mac 上打开「远程协助」，检查「Mac 桌面被控」。查看画面需要屏幕录制权限，操作键鼠还需要辅助功能权限。请由使用者为本次打开的应用授权，按系统提示重启，再检查是否显示「屏幕与键鼠权限已就绪」。
2. 在两端的「设置 → 网络 → 连接方式」选择「GNB 跨网」。打开「GNB 内网」，两端选择同账号，或使用相同房间号和口令。
3. Mac 端点击「保存并应用」。系统会请求管理员授权创建临时虚拟网卡。Recovery 工程使用原生授权，应用最多等 300 秒，系统窗口可能更早关闭。使用 AppleScript 的工作区版本最多等 120 秒。取消或超时后可重新点击「保存并应用」。客户端与 OpenGNB 都以普通用户运行。关闭组网或正常退出应用会释放网卡，下次打开应用后需再次点击应用。
4. 确认两端都有本机虚拟地址，且能看到正确的对端。若有网络冲突，请检查现有 VPN 或局域网路由。不要删除其他网络的路由。
5. 在 Windows 主控上刷新「我的设备」，点击 Mac 的「桌面预览」，然后进入控制。确认控制中心的实际线路显示 GNB。同一局域网会优先走局域网直连，仅凭设备在线或分配到地址无法判断跨网成功。

## 真机验收

分别对 Mac 和 Windows 被控端记录以下结果。仅在空白文档和专用测试目录操作。

| 项目 | 验收条件 |
| --- | --- |
| 预览 | 桌面首帧可见，移动测试窗口后画面更新，关闭预览会释放会话 |
| 中文 | 在空白文档使用拼音输入、选词、回车和退格，核对无漏字、重复、额外拼音或回车 |
| 控制中心 | 核对线路和统计能更新，切换画质、帧率、暂停和恢复后有回显，退出远控能断开 |
| 拖放 | 从资源管理器拖入独立远控窗口并确认发送，在远端核对文件。下载该文件后，从队列的「拖出」拖到另一个空目录。核对文件名、文件数量和三份 SHA-256 |
| 关闭组网 | 两端按需恢复原连接方式，检查本次虚拟地址和对应路由已消失，其他网络仍可用 |

## 本轮验证范围

Windows 上验证了 Mac 组网模块的两个 Apple 目标类型检查、网卡助手及接收端交叉编译，以及两种架构的 OpenGNB 工具交叉链接和标记检查。Apple Silicon 真机已编译并启动包含两个 GNB 程序的 +46，Mac 签名校验通过。虚拟网卡与双机操作需按上表独立验证。Windows +46 便携版的本机隔离测试覆盖视频、文字指令、会话控制和文件往返，无法替代上表中的鼠标或输入法实测。
