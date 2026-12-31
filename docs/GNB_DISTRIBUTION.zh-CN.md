# YQdesk 0.5 许可、GNB 隔离与交付

## 适用范围

YQdesk 的自研代码采用 [Apache License 2.0](../LICENSE)。公开代码包括局域网直连、设备管理、GNB 进程管理和调用接口。OpenGNB、Wintun、第三方库及其素材继续适用各自的许可。

本轮用户提供的 OpenGNB 1.7.0 源码在版本头中声明 GPL-3.0-or-later。**内部测试包不能直接作为公开发行包使用。** 对外提供二进制前，须核实对具体版本的权利及第三方依赖义务。仅将源码移出仓库不能免除提供对应源码的义务。若只能按 GPL 分发，需先按[第 6 条](https://opensource.org/license/gpl-3.0)落实对应源码获取方式。若要对接收者保密，需另有覆盖该版本及修改的授权。

## 物料边界

- 在工作树外保存引擎源码、对应构建记录和授权文件。原始开发归档可能含有身份材料和私有配置，不得上传到公开仓库或构建任务。
- Windows 构建从 [运行清单](../packaging/windows/gnb-win64.json) 读取 8 个 SHA-256 固定的文件。包括 4 个 OpenGNB 程序、Wintun DLL、两份许可证及一份声明。禁止把源码、源码压缩包或配置放入运行目录。
- 旧版 9 文件物料包、旧安装包及其副本按含源码材料管理。新流程不修改历史安装目录。生成升级测试包前，须用对应版本重新构建不含源码的基线和当前版本。
- 清单、许可或组件改变后，重新验收。保留与每个二进制对应的源码和构建记录，以便履行现有分发义务。

## 1.7.0 实验版本

从 0.5.0+24 起，Windows 使用 [1.7.0 原生线程构建清单](../packaging/windows/gnb-win64.json)中的四个同批编译程序。缓存为 `vendor/gnb-win64-1.7.0-winthreads/`，旧缓存不参与打包。清单分别记录原始归档和线程适配文件摘要，供核对输入，无法证明上游签名。Windows 版本由程序内固定标识、安装包校验与运行清单共同核对。只有明确的升级前旧包验收模式才使用 [+17 清单](../packaging/windows/gnb-win64-0.5.0-17.json) 或 [+18 至 +23 清单](../packaging/windows/gnb-win64-0.5.0-18-23.json)。更换版本须重做签收，详见[原始版本验证](review-0.5/gnb-1.7.0.zh-CN.md)和[启动修复验证](review-0.5/ga-24.zh-CN.md)。

## 本地操作

在仓库根目录使用 PowerShell 7 和 Python 3.10 以上版本。准备组件时只提供编译结果和许可缓存。导入已准备的运行包也可使用 `prepare-gnb.ps1 -BundlePath <运行包路径>`。不再接受 `-SourceArchive`。

```powershell
./packaging/windows/prepare-gnb.ps1 -VerifyOnly
python -B tools/check_gnb_source.py --tracked
python -B -m unittest discover -s tools/tests -p test_gnb_source.py
```

有对应的 Flutter、Rust Release 构建和 Inno Setup 6 后，选择一个全新的内部输出目录。

```powershell
$out = 'dist/windows-0.5-internal-new'
./packaging/windows/package.ps1 -OutputDir $out -IncludeGnb
./packaging/windows/test-package.ps1 -OutputDir $out -IncludeGnb
```

打包脚本检查 ZIP，静态解压检查安装器的 LZMA2 载荷，再对本次刚编译的安装器执行仅解包自检。单独检查已有文件时可使用以下命令，无需运行安装器。

```powershell
python -B tools/check_gnb_source.py --windows "$out/YQdesk-windows-x64.zip" --setup "$out/YQdesk-Setup-0.5.0-x64.exe"
```

## 提交与发布

`--tracked` 检查 Git 索引中的实际内容，包括已暂存但工作树中又被修改的文件。仓库提供可选的 [.githooks/pre-commit](../.githooks/pre-commit)。确认没有其他钩子冲突后，可为当前克隆设置 `git config --local core.hooksPath .githooks`。在 Unix 上确保脚本可执行。CI 在推送和拉取请求时复查，但无法撤回已传到服务器的内容。检测涵盖已知源码特征、路径和归档格式，不能替代对新增私有材料的审核。

完成授权核验后，发布维护者可将获准的 `gnb-win64.json` 的 SHA-256 作为 GitHub Actions 变量 `YQDESK_GNB_REDISTRIBUTION_SHA256`，并将仅含运行组件的受控下载地址设为机密 `YQDESK_GNB_RUNTIME_URL`。前者是维护者的核验记录，本身不产生任何授权。不得复用旧的含源码下载地址。正式构建使用 `-ForDistribution`。缺少核验记录或清单有变化时，正式流程停止。[测试工作流](../.github/workflows/release.yml)按平台手动选择 Windows、Linux 或 Android，只在私有仓库保存该平台的内部构建附件。推送标签不再触发自动公开发布。Android 仍使用调试签名，不作为正式版交付。

## Windows 正式签收

1. 在干净的候选提交上构建，核对 Rust 三个交付文件及 Flutter 主程序版本，按已核准的证书签名。使用 `-IncludeGnb -ForDistribution` 打包，签名安装器并更新随包 `SHA256SUMS.txt`。版本标签须与应用三段版本一致。候选阶段不要提前打正式标签。
2. 对最终签名文件重新完成实机验收。将验收确认的安装包和便携包 SHA-256 独立保存。测试构建的散列不能替代签名后的验收记录。
3. 维护者复核本地与远端标签指向同一验收提交，单独提供签名证书 DER 的 SHA-256 环境变量 `YQDESK_WINDOWS_SIGNER_SHA256`。在符合上述条件的 Windows 发布工作区中，使用 [正式验收脚本](../tools/test-windows-release.ps1) 核对版本、提交、组件、签名、清单和验收摘要。仅在已取得人工放行确认后使用 `-Approve`。脚本不执行上传，不修改证书和仓库权限。
