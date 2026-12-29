import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../theme/yq_theme.dart';

class YqStartupErrorScreen extends StatelessWidget {
  const YqStartupErrorScreen({
    super.key,
    required this.failure,
    required this.retrying,
    required this.onRetry,
  });

  final YqStartupFailure failure;
  final bool retrying;
  final VoidCallback onRetry;

  String get _title => switch (failure) {
    YqStartupFailure.libraryUnavailable => '无法加载远程连接组件',
    YqStartupFailure.incompatibleLibrary => '远程连接组件版本不匹配',
    YqStartupFailure.initializationFailed => '远程连接组件启动失败',
    YqStartupFailure.invalidState => '无法读取本机状态',
  };

  String get _guidance => switch (failure) {
    YqStartupFailure.libraryUnavailable when Platform.isWindows =>
      '请完整解压便携包，确认 yq_ffi.dll 与主程序在同一目录。如果使用安装版，请重新安装完整客户端。',
    YqStartupFailure.libraryUnavailable => '请使用完整安装包重新安装 YQdesk，确保安装包适用于当前系统。',
    YqStartupFailure.incompatibleLibrary =>
      '请退出 YQdesk，并使用同一版本的完整安装包更新客户端和远程连接组件。',
    YqStartupFailure.initializationFailed =>
      '请检查磁盘剩余空间，并确认当前用户可以写入应用数据目录，然后重试。',
    YqStartupFailure.invalidState =>
      '请重试。如果仍然无法读取本机状态，请退出 YQdesk 并使用完整安装包重新安装。',
  };

  Future<void> _copyReference(BuildContext context) async {
    // Keep this allow-list independent of the native error and system logs.
    final reference =
        'YQdesk · ${Platform.operatingSystem} · ${failure.reference} · $_title';
    var message = '已复制错误信息';
    try {
      await Clipboard.setData(ClipboardData(text: reference));
    } on PlatformException {
      message = '无法写入剪贴板，请手动记录错误码 ${failure.reference}';
    }
    if (!context.mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final compact = MediaQuery.sizeOf(context).width < 480;
    return Scaffold(
      body: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: EdgeInsets.all(compact ? 14 : 24),
            child: Container(
              constraints: const BoxConstraints(maxWidth: 510),
              padding: EdgeInsets.all(compact ? 20 : 30),
              decoration: BoxDecoration(
                color: p.cardBg,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(18),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      const YqBrandMark(size: 36),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Text(
                          'YQdesk',
                          style: TextStyle(
                            fontSize: 20,
                            color: p.textPrimary,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 26),
                  Semantics(
                    header: true,
                    liveRegion: true,
                    child: Text(
                      _title,
                      style: TextStyle(
                        fontSize: compact ? 20 : 23,
                        fontWeight: FontWeight.w700,
                        color: p.textPrimary,
                      ),
                    ),
                  ),
                  const SizedBox(height: 10),
                  Text(
                    _guidance,
                    style: TextStyle(
                      fontSize: 14,
                      height: 1.6,
                      color: p.textSecondary,
                    ),
                  ),
                  const SizedBox(height: 20),
                  Container(
                    padding: const EdgeInsets.all(14),
                    decoration: BoxDecoration(
                      color: p.cardSubtleBg,
                      border: Border.all(color: p.border),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(
                          children: [
                            Icon(
                              Icons.info_outline_rounded,
                              size: 17,
                              color: p.navActiveFg,
                            ),
                            const SizedBox(width: 8),
                            Expanded(
                              child: Text(
                                failure.reference,
                                key: const Key('startup_error_reference'),
                                style: YqTheme.monoStyle(
                                  color: p.navActiveFg,
                                  fontSize: 14,
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                            ),
                          ],
                        ),
                        const SizedBox(height: 6),
                        Text(
                          '联系技术支持时请提供此错误码。请勿发送验证码或访问密码。',
                          style: TextStyle(
                            fontSize: 13,
                            height: 1.5,
                            color: p.textSecondary,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 24),
                  Wrap(
                    alignment: WrapAlignment.end,
                    spacing: 10,
                    runSpacing: 10,
                    children: [
                      OutlinedButton.icon(
                        key: const Key('startup_copy_button'),
                        onPressed: retrying
                            ? null
                            : () => _copyReference(context),
                        icon: const Icon(Icons.copy_rounded, size: 17),
                        label: const Text('复制错误信息'),
                      ),
                      FilledButton.icon(
                        key: const Key('startup_retry_button'),
                        autofocus: true,
                        onPressed: retrying ? null : onRetry,
                        icon: retrying
                            ? const SizedBox.square(
                                dimension: 17,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : const Icon(Icons.refresh_rounded, size: 18),
                        label: Text(retrying ? '正在重试' : '重试'),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
