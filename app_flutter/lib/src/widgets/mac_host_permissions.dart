import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../theme/yq_theme.dart';

/// Local-only consent. Showing this panel never requests access or starts a
/// capture. A remote connection cannot invoke the settings channel.
class MacHostPermissions extends StatefulWidget {
  const MacHostPermissions({super.key});

  @override
  State<MacHostPermissions> createState() => _MacHostPermissionsState();
}

class _MacHostPermissionsState extends State<MacHostPermissions>
    with WidgetsBindingObserver {
  static const _channel = MethodChannel('yqdesk/mac_host');
  Map<String, Object?>? _permissions;
  bool _showPath = false;
  String? _error;
  int _request = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _refresh();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _refresh();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  Future<void> _refresh() async {
    final request = ++_request;
    Map<String, Object?>? status;
    try {
      status = await _channel.invokeMapMethod<String, Object?>('status');
    } on PlatformException {
      status = null;
    } on MissingPluginException {
      status = null;
    }
    if (!mounted || request != _request) return;
    setState(() {
      _permissions = status;
      _error = status == null ? '无法读取权限，请检查系统设置后重试' : null;
    });
  }

  Future<void> _open(String method) async {
    try {
      if (await _channel.invokeMethod<bool>(method) == true) {
        if (mounted) await _refresh();
        return;
      }
    } on PlatformException {
      // Fall back to manual instructions if the system rejected the URL.
    } on MissingPluginException {
      // A stale runner may not have registered the channel.
    }
    if (mounted) {
      setState(() => _error = '请打开系统设置中的“隐私与安全性”，授权后重新打开应用');
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final data = _permissions;
    final appPath = data?['appPath'];
    final supported = data?['supported'] == true;
    final screen = data?['screen'] == true;
    final control = data?['control'] == true;
    final input = control && data?['input'] == true;
    final status = data == null
        ? '正在检查被控权限'
        : !supported
        ? '共享屏幕需要 macOS 12.3 或更高版本'
        : !screen && control && !input
        ? '查看桌面需要屏幕录制权限，操作键鼠还需要辅助功能权限'
        : !screen
        ? '允许屏幕录制后，对端才能查看这台 Mac'
        : !control
        ? '当前构建仅支持观看屏幕'
        : !input
        ? '仅可观看，允许辅助功能后才能使用键鼠'
        : '屏幕与键鼠权限已就绪';
    return Container(
      width: double.infinity,
      margin: const EdgeInsets.only(top: 12),
      padding: const EdgeInsets.fromLTRB(16, 8, 8, 8),
      decoration: BoxDecoration(
        color: p.cardBg,
        border: Border.all(color: p.border),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Wrap(
        spacing: 8,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Icon(Icons.security_rounded, size: 18, color: p.textSecondary),
          const Text('Mac 桌面被控'),
          Text(_error ?? status, style: TextStyle(color: p.textPrimary)),
          if (supported && !screen)
            TextButton(
              onPressed: () => _open('screen'),
              child: const Text('屏幕录制'),
            ),
          if (supported && control && !input)
            TextButton(
              onPressed: () => _open('input'),
              child: const Text('辅助功能'),
            ),
          IconButton(
            tooltip: '重新检查权限',
            onPressed: _refresh,
            icon: const Icon(Icons.refresh_rounded, size: 18),
          ),
          if (supported && (!screen || (control && !input)))
            Text(
              '请为当前应用授权，按系统提示从菜单栏选择「退出 YQdesk」后重新打开。',
              style: TextStyle(color: p.textSecondary),
            ),
          if (appPath is String && appPath.isNotEmpty) ...[
            TextButton(
              onPressed: () => setState(() => _showPath = !_showPath),
              child: Text(_showPath ? '收起应用路径' : '查看应用路径'),
            ),
            if (_showPath)
              Text(appPath, style: TextStyle(color: p.textPrimary)),
          ],
        ],
      ),
    );
  }
}
