# YQdesk 品牌资源

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="YQdesk-on-dark.svg">
  <img alt="YQdesk" src="YQdesk.svg" width="270">
</picture>

相扣的窗口表示远程桌面两端，右下角留白是指针。蓝、青两色共同组成标志，连接线路仍以会话中的局域网直连或 GNB 跨网提示为准。

## 应用入口

| 位置 | 资源及用法 |
| --- | --- |
| 桌面侧栏、首次设置 | [浅色背景](YQdesk.svg)与[深色背景](YQdesk-on-dark.svg)两份矢量字标。客户端使用相应的 539 × 111 透明 PNG |
| 启动、移动端标题栏、连接、关于 | [Flutter 资源](../../app_flutter/assets/brand)中的 256 × 256 满版图标，圆角由组件绘制 |
| Windows 窗口、任务栏、托盘、桌面及开始菜单 | [app_icon.ico](../../app_flutter/windows/runner/resources/app_icon.ico) 内含 16、20、24、32、40、48、64、128、256 像素图标，托盘按系统小图标尺寸加载 |
| 安装和卸载 | [Inno Setup](../../packaging/windows/yqdesk.iss) 引用同一 ICO 和[向导配图](../../packaging/windows/brand)，快捷方式和卸载列表引用客户端图标 |
| macOS、iOS、Android、Linux | 应用图标、macOS 菜单栏模板、手机启动画面、Linux 窗口图标 |
| 网页 | [门户](../../crates/yq-server/src/web/index.html)内嵌页眉与标签页图标，需单独部署服务端 |

## Windows 检查

按照[构建说明](../../README.md)生成独立目录中的安装器和便携包。打包时会将两种主题的图形、字标逐一与源文件比对，并检查主程序和安装器的首个图标组。在构建这两份包的同一源码目录中运行以下命令，将路径指定为本次打包的输出目录。校验不会启动安装器或安装服务。

```powershell
./packaging/windows/test-package.ps1 -OutputDir ./dist/windows
```

升级后可在「关于」中核对构建号。若已固定的快捷方式仍显示旧图标，先核对快捷方式是否指向新安装目录的 `yqdesk_flutter.exe`。必要时取消固定，再从新目录重新固定。
