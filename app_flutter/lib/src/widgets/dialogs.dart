import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'status_banner.dart';

/// Modal dialog displayed when a remote peer requests permission to control or
/// view this machine.
class YqPromptApprovalDialog extends StatefulWidget {
  const YqPromptApprovalDialog({
    super.key,
    required this.prompt,
    required this.onDecision,
  });

  final YqPromptRequest prompt;
  final void Function(String action, bool trust) onDecision;

  @override
  State<YqPromptApprovalDialog> createState() => _YqPromptApprovalDialogState();
}

class _YqPromptApprovalDialogState extends State<YqPromptApprovalDialog> {
  bool _trustDevice = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final onDecision = widget.onDecision;
    return AlertDialog(
      title: Row(
        children: [
          Container(
            width: 36,
            height: 36,
            decoration: BoxDecoration(
              color: p.infoBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.infoBorder),
            ),
            child: Icon(Icons.shield_outlined, color: p.infoFg, size: 20),
          ),
          const SizedBox(width: 12),
          const Expanded(
            child: Text(
              '收到远程协助请求',
              style: TextStyle(fontSize: 17, fontWeight: FontWeight.w700),
            ),
          ),
        ],
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 420),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              widget.prompt.text.isNotEmpty
                  ? widget.prompt.text
                  : '有远端设备请求连接到本机桌面，请确认是否授权。',
              style: TextStyle(color: p.textPrimary, fontSize: 14, height: 1.5),
            ),
            if (widget.prompt.trustOffered) ...[
              const SizedBox(height: 16),
              YqCheckTile(
                value: _trustDevice,
                title: '记住并信任该设备',
                subtitle: '下次连接可跳过弹窗确认，随时可在「设置 › 安全」中移除',
                onChanged: (v) => setState(() => _trustDevice = v),
              ),
            ],
          ],
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => onDecision('reject', false),
          child: const Text('拒绝'),
        ),
        OutlinedButton(
          onPressed: () => onDecision('view', _trustDevice),
          child: const Text('仅允许观看'),
        ),
        FilledButton(
          onPressed: () => onDecision('control', _trustDevice),
          child: const Text('允许控制桌面'),
        ),
      ],
    );
  }
}

/// Security alert modal shown when a remote peer's pinned public key has changed.
class YqPinAlertDialog extends StatelessWidget {
  const YqPinAlertDialog({
    super.key,
    required this.alert,
    required this.onTrust,
    required this.onReject,
  });

  final YqPinAlert alert;
  final VoidCallback onTrust;
  final VoidCallback onReject;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return AlertDialog(
      title: Row(
        children: [
          Container(
            width: 36,
            height: 36,
            decoration: BoxDecoration(
              color: p.errorBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.errorBorder),
            ),
            child: Icon(
              Icons.warning_amber_rounded,
              color: p.errorFg,
              size: 22,
            ),
          ),
          const SizedBox(width: 12),
          const Expanded(
            child: Text(
              '远端设备公钥已变更',
              style: TextStyle(fontSize: 17, fontWeight: FontWeight.w700),
            ),
          ),
        ],
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 460),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            YqStatusBanner(
              kind: YqNetworkStatusKind.error,
              message:
                  '设备 ${alert.peerId} 的身份指纹与历史记录不一致。如果对方刚刚重装系统则属正常，否则可能存在中间人风险。',
            ),
            const SizedBox(height: 14),
            _KeyBox(label: '历史已固定公钥 (Expected)', value: alert.expectedKey),
            const SizedBox(height: 10),
            _KeyBox(label: '当前收到公钥 (Actual)', value: alert.actualKey),
          ],
        ),
      ),
      actions: [
        OutlinedButton(onPressed: onTrust, child: const Text('信任新公钥并继续')),
        FilledButton(
          style: FilledButton.styleFrom(
            backgroundColor: YqTheme.dangerFill,
            foregroundColor: Colors.white,
          ),
          onPressed: onReject,
          child: const Text('中止连接'),
        ),
      ],
    );
  }
}

class _KeyBox extends StatelessWidget {
  const _KeyBox({required this.label, required this.value});

  final String label;
  final String value;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: p.border),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            label,
            style: TextStyle(
              color: p.textSecondary,
              fontSize: 11.5,
              fontWeight: FontWeight.w600,
            ),
          ),
          const SizedBox(height: 4),
          SelectableText(
            value.isNotEmpty ? value : '(empty)',
            style: TextStyle(
              color: p.textPrimary,
              fontFamily: 'Consolas',
              fontSize: 12,
            ),
          ),
        ],
      ),
    );
  }
}

/// Secondary confirmation dialog before closing an active remote session.
class YqDisconnectConfirmDialog extends StatelessWidget {
  const YqDisconnectConfirmDialog({super.key, required this.peerLabel});

  final String peerLabel;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return AlertDialog(
      title: const Text(
        '断开当前远程连接？',
        style: TextStyle(fontSize: 17, fontWeight: FontWeight.w700),
      ),
      content: Text(
        '当前正在与 ${peerLabel.isNotEmpty ? peerLabel : "远端设备"} 保持活跃会话，确认断开并返回主界面吗？',
        style: TextStyle(color: p.textSecondary, fontSize: 14, height: 1.45),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(false),
          child: const Text('继续保持连接'),
        ),
        FilledButton(
          style: FilledButton.styleFrom(
            backgroundColor: YqTheme.dangerFill,
            foregroundColor: Colors.white,
          ),
          onPressed: () => Navigator.of(context).pop(true),
          child: const Text('断开连接'),
        ),
      ],
    );
  }
}

/// Modal dialog for sending a Wake-on-LAN (WOL) magic packet either over local
/// LAN UDP broadcast or relayed via an active remote session node.
class YqWolModalDialog extends StatefulWidget {
  const YqWolModalDialog({
    super.key,
    required this.wolTargets,
    required this.hasActiveSession,
    required this.onWake,
    this.initialViaActiveSession = false,
  });

  final List<YqWolTarget> wolTargets;
  final bool hasActiveSession;
  final bool initialViaActiveSession;
  final YqCommandResult Function({
    required String id,
    required String mac,
    required String broadcast,
    required bool viaActiveSession,
  })
  onWake;

  @override
  State<YqWolModalDialog> createState() => _YqWolModalDialogState();
}

class _YqWolModalDialogState extends State<YqWolModalDialog> {
  final TextEditingController _macController = TextEditingController();
  final TextEditingController _broadcastController = TextEditingController();
  String _selectedTargetId = '';
  late bool _viaActiveSession;
  String _errorMessage = '';

  @override
  void initState() {
    super.initState();
    _viaActiveSession =
        widget.hasActiveSession && widget.initialViaActiveSession;
  }

  @override
  void dispose() {
    _macController.dispose();
    _broadcastController.dispose();
    super.dispose();
  }

  void _selectTarget(YqWolTarget target) {
    setState(() {
      _selectedTargetId = target.id;
      _macController.text = target.mac;
      _broadcastController.text = target.broadcast;
      _errorMessage = '';
    });
  }

  void _submit() {
    final mac = _macController.text.trim();
    if (mac.isEmpty) {
      setState(() => _errorMessage = '请输入目标设备的网卡 MAC 地址');
      return;
    }
    final res = widget.onWake(
      id: _selectedTargetId,
      mac: mac,
      broadcast: _broadcastController.text.trim(),
      viaActiveSession: widget.hasActiveSession && _viaActiveSession,
    );
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _errorMessage = res.message.isNotEmpty ? res.message : '发送 WOL 唤醒包失败';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return AlertDialog(
      key: const Key('wol_modal_dialog'),
      title: Row(
        children: [
          Container(
            width: 34,
            height: 34,
            decoration: BoxDecoration(
              color: p.infoBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.infoBorder),
            ),
            child: Icon(
              Icons.power_settings_new_rounded,
              color: p.infoFg,
              size: 19,
            ),
          ),
          const SizedBox(width: 10),
          const Expanded(
            child: Text(
              '远程唤醒 (Wake-on-LAN)',
              style: TextStyle(fontSize: 16.5, fontWeight: FontWeight.w700),
            ),
          ),
        ],
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                '向目标网卡发送标准 102 字节 WOL 魔术包以远程开机。支持冒号、横杠、点号或 12 位纯十六进制格式。',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  height: 1.45,
                ),
              ),
              if (widget.wolTargets.isNotEmpty) ...[
                const SizedBox(height: 12),
                Text(
                  '快捷选择已绑定设备',
                  style: TextStyle(
                    color: p.textSecondary,
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 6),
                Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: widget.wolTargets
                      .map(
                        (t) => ActionChip(
                          label: Text(
                            '${t.name.isNotEmpty ? t.name : t.id} (${t.mac})',
                            style: const TextStyle(fontSize: 11.5),
                          ),
                          onPressed: () => _selectTarget(t),
                        ),
                      )
                      .toList(growable: false),
                ),
              ],
              const SizedBox(height: 14),
              TextField(
                key: const Key('wol_mac_field'),
                controller: _macController,
                onChanged: (_) {
                  if (_errorMessage.isNotEmpty) {
                    setState(() => _errorMessage = '');
                  }
                },
                decoration: const InputDecoration(
                  labelText: '目标网卡 MAC 地址',
                  hintText: '例如 AA:BB:CC:DD:EE:FF',
                  prefixIcon: Icon(Icons.memory_rounded, size: 19),
                ),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const Key('wol_broadcast_field'),
                controller: _broadcastController,
                decoration: const InputDecoration(
                  labelText: '广播地址（可选）',
                  hintText: '默认 255.255.255.255，例如 192.168.1.255',
                  prefixIcon: Icon(Icons.router_rounded, size: 19),
                ),
              ),
              if (widget.hasActiveSession) ...[
                const SizedBox(height: 12),
                YqCheckTile(
                  key: const Key('wol_via_session_check'),
                  value: _viaActiveSession,
                  title: '通过当前活跃远控会话节点代发',
                  subtitle: '借由远端所在局域网的在线远控节点代发唤醒魔术包（适用于跨网段开机）',
                  onChanged: (v) => setState(() => _viaActiveSession = v),
                ),
              ],
              if (_errorMessage.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.error,
                  message: _errorMessage,
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton.icon(
          key: const Key('wol_send_btn'),
          onPressed: _submit,
          icon: const Icon(Icons.bolt_rounded, size: 17),
          label: const Text('发送唤醒包'),
        ),
      ],
    );
  }
}

/// Modal dialog for binding or editing a device's WOL MAC address & broadcast IP.
class YqWolBindDialog extends StatefulWidget {
  const YqWolBindDialog({
    super.key,
    required this.device,
    required this.onBind,
    required this.onUnbind,
  });

  final YqDeviceItem device;
  final YqCommandResult Function(String mac, String broadcast) onBind;
  final YqCommandResult Function() onUnbind;

  @override
  State<YqWolBindDialog> createState() => _YqWolBindDialogState();
}

class _YqWolBindDialogState extends State<YqWolBindDialog> {
  late final TextEditingController _macController;
  late final TextEditingController _broadcastController;
  String _errorMessage = '';

  @override
  void initState() {
    super.initState();
    _macController = TextEditingController(text: widget.device.mac);
    _broadcastController = TextEditingController(text: widget.device.broadcast);
  }

  @override
  void dispose() {
    _macController.dispose();
    _broadcastController.dispose();
    super.dispose();
  }

  void _save() {
    final res = widget.onBind(
      _macController.text.trim(),
      _broadcastController.text.trim(),
    );
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _errorMessage = res.message.isNotEmpty ? res.message : '绑定 MAC 地址失败';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final devName = widget.device.name.isNotEmpty
        ? widget.device.name
        : widget.device.id;

    return AlertDialog(
      key: const Key('wol_bind_dialog'),
      title: Text(
        '绑定网卡 MAC · $devName',
        style: const TextStyle(fontSize: 16.5, fontWeight: FontWeight.w700),
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 420),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                '绑定后，当设备处于离线状态时可在列表中直接点击「一键开机 (WOL)」唤醒。',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  height: 1.45,
                ),
              ),
              const SizedBox(height: 14),
              TextField(
                key: const Key('wol_bind_mac_field'),
                controller: _macController,
                onChanged: (_) {
                  if (_errorMessage.isNotEmpty) {
                    setState(() => _errorMessage = '');
                  }
                },
                decoration: const InputDecoration(
                  labelText: 'MAC 地址',
                  hintText: 'AA:BB:CC:DD:EE:FF',
                  prefixIcon: Icon(Icons.memory_rounded, size: 19),
                ),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const Key('wol_bind_broadcast_field'),
                controller: _broadcastController,
                decoration: const InputDecoration(
                  labelText: '子网广播地址（可选）',
                  hintText: '留空默认 255.255.255.255',
                  prefixIcon: Icon(Icons.router_rounded, size: 19),
                ),
              ),
              if (_errorMessage.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.error,
                  message: _errorMessage,
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        if (widget.device.mac.isNotEmpty)
          TextButton(
            key: const Key('wol_unbind_btn'),
            style: TextButton.styleFrom(foregroundColor: p.errorFg),
            onPressed: () {
              final res = widget.onUnbind();
              Navigator.of(context).pop(res);
            },
            child: const Text('解除绑定'),
          ),
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const Key('wol_bind_save_btn'),
          onPressed: _save,
          child: const Text('保存绑定'),
        ),
      ],
    );
  }
}

/// Modal dialog for logging in or registering a YQdesk account and optionally
/// binding this device to the account.
class YqAccountAuthDialog extends StatefulWidget {
  const YqAccountAuthDialog({
    super.key,
    required this.bridge,
    this.initialRegisterMode = false,
  });

  final YqFfiBridge bridge;
  final bool initialRegisterMode;

  @override
  State<YqAccountAuthDialog> createState() => _YqAccountAuthDialogState();
}

class _YqAccountAuthDialogState extends State<YqAccountAuthDialog> {
  late bool _isRegister;
  late final TextEditingController _serverUrlController;
  late final TextEditingController _regCodeController;
  final TextEditingController _usernameController = TextEditingController();
  final TextEditingController _passwordController = TextEditingController();
  final TextEditingController _confirmPasswordController =
      TextEditingController();

  bool _showRegCode = false;
  bool _showPassword = false;
  bool _bindThisDevice = true;
  bool _submitted = false;
  bool _closed = false;
  String _errorMessage = '';

  @override
  void initState() {
    super.initState();
    _isRegister = widget.initialRegisterMode;
    final st = widget.bridge.state;
    _serverUrlController = TextEditingController(
      text: st.serverUrl.trim().isNotEmpty ? st.serverUrl : kYqBuiltinServerUrl,
    );
    _regCodeController = TextEditingController(
      text: st.serverUrl.trim().isEmpty ? '' : st.registrationCode,
    );
    widget.bridge.addListener(_onBridgeChanged);
  }

  @override
  void dispose() {
    widget.bridge.removeListener(_onBridgeChanged);
    _serverUrlController.dispose();
    _regCodeController.dispose();
    _usernameController.dispose();
    _passwordController.dispose();
    _confirmPasswordController.dispose();
    super.dispose();
  }

  void _onBridgeChanged() {
    if (!mounted || _closed) return;
    final acct = widget.bridge.state.account;
    if (_submitted && !acct.busy) {
      if (acct.loggedIn) {
        _closed = true;
        final msg = acct.statusMessage;
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            Navigator.of(context).pop(YqCommandResult(ok: true, message: msg));
          }
        });
        return;
      }
      setState(() {
        _submitted = false;
        if (acct.statusKind == YqNetworkStatusKind.error &&
            acct.statusMessage.isNotEmpty) {
          _errorMessage = acct.statusMessage;
        }
      });
      return;
    }
    setState(() {});
  }

  void _clearError() {
    if (_errorMessage.isNotEmpty) {
      setState(() => _errorMessage = '');
    }
  }

  void _submit() {
    final isBusy = _submitted || widget.bridge.state.account.busy;
    if (isBusy) return;

    final serverUrl = _serverUrlController.text.trim();
    final regCode = _regCodeController.text.trim();
    final username = _usernameController.text.trim();
    final password = _passwordController.text;
    final confirmPassword = _confirmPasswordController.text;

    if (!isDirectoryAddress(serverUrl)) {
      setState(() {
        _errorMessage = '请输入有效的目录服务器地址（需以 http:// 或 https:// 开头）';
      });
      return;
    }
    if (username.length < 3 ||
        username.length > 64 ||
        !RegExp(r'^[A-Za-z0-9_.\-@]+$').hasMatch(username)) {
      setState(() {
        _errorMessage = '用户名需为 3~64 位字母、数字或 _.-@';
      });
      return;
    }
    if (password.length < 8 || password.length > 128) {
      setState(() {
        _errorMessage = '密码长度需在 8~128 位之间';
      });
      return;
    }
    if (_isRegister && password != confirmPassword) {
      setState(() {
        _errorMessage = '两次输入的密码不一致，请重新核对';
      });
      return;
    }

    setState(() {
      _errorMessage = '';
      _submitted = true;
    });

    final res = _isRegister
        ? widget.bridge.accountRegister(
            serverUrl: serverUrl,
            registrationCode: regCode,
            username: username,
            password: password,
            bindThisDevice: _bindThisDevice,
          )
        : widget.bridge.accountLogin(
            serverUrl: serverUrl,
            registrationCode: regCode,
            username: username,
            password: password,
            bindThisDevice: _bindThisDevice,
          );

    if (!mounted || _closed) return;
    if (!res.ok) {
      setState(() {
        _submitted = false;
        _errorMessage = res.message.isNotEmpty
            ? res.message
            : (_isRegister ? '注册失败，请检查服务器地址、注册码与账号信息' : '登录失败，请检查用户名与密码');
      });
      return;
    }

    final acct = widget.bridge.state.account;
    if (acct.loggedIn && !acct.busy) {
      _closed = true;
      Navigator.of(context).pop(res);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final acct = widget.bridge.state.account;
    final isBusy = _submitted || acct.busy;

    return AlertDialog(
      key: const Key('account_auth_dialog'),
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 20),
      title: Row(
        children: [
          Container(
            width: 34,
            height: 34,
            decoration: BoxDecoration(
              gradient: YqTheme.uuAccentGradient,
              borderRadius: BorderRadius.circular(10),
            ),
            child: const Icon(
              Icons.account_circle_rounded,
              color: Colors.white,
              size: 20,
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              _isRegister ? '注册 YQdesk 账号' : '登录 YQdesk 账号',
              style: const TextStyle(
                fontSize: 16.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ],
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              YqSegmentedPills<bool>(
                key: const Key('account_auth_mode_toggle'),
                expand: true,
                value: _isRegister,
                onChanged: (v) {
                  if (isBusy) return;
                  setState(() {
                    _isRegister = v;
                    _errorMessage = '';
                  });
                },
                options: const [
                  YqPillOption(
                    value: false,
                    label: '登录账号',
                    icon: Icons.login_rounded,
                  ),
                  YqPillOption(
                    value: true,
                    label: '注册账号',
                    icon: Icons.person_add_alt_1_rounded,
                  ),
                ],
              ),
              const SizedBox(height: 14),
              TextField(
                key: const Key('account_server_url_field'),
                controller: _serverUrlController,
                enabled: !isBusy,
                autocorrect: false,
                enableSuggestions: false,
                keyboardType: TextInputType.url,
                onChanged: (_) {
                  _regCodeController.clear();
                  _passwordController.clear();
                  _confirmPasswordController.clear();
                  setState(() {
                    _showRegCode = _showPassword = false;
                    _errorMessage = '';
                  });
                },
                decoration: const InputDecoration(
                  labelText: '目录服务器地址',
                  hintText: kYqBuiltinServerUrl,
                  prefixIcon: Icon(Icons.cloud_outlined, size: 19),
                ),
              ),
              if (_isRegister) ...[
                const SizedBox(height: 12),
                TextField(
                  key: const Key('account_reg_code_field'),
                  controller: _regCodeController,
                  autocorrect: false,
                  enableSuggestions: false,
                  enabled: !isBusy,
                  obscureText: !_showRegCode,
                  onChanged: (_) => _clearError(),
                  decoration: InputDecoration(
                    labelText: '服务器注册码（默认服务器免填）',
                    hintText: '默认官方服务器自动匹配，自建私有服时填写',
                    prefixIcon: const Icon(Icons.key_rounded, size: 19),
                    suffixIcon: IconButton(
                      tooltip: _showRegCode ? '隐藏注册码' : '显示注册码',
                      onPressed: () =>
                          setState(() => _showRegCode = !_showRegCode),
                      icon: Icon(
                        _showRegCode
                            ? Icons.visibility_off_rounded
                            : Icons.visibility_rounded,
                      ),
                    ),
                  ),
                ),
              ],
              const SizedBox(height: 12),
              TextField(
                key: const Key('account_username_field'),
                controller: _usernameController,
                enabled: !isBusy,
                onChanged: (_) => _clearError(),
                decoration: const InputDecoration(
                  labelText: '用户名',
                  hintText: '3~64 位字母、数字或 _.-@',
                  prefixIcon: Icon(Icons.person_outline_rounded, size: 19),
                ),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const Key('account_password_field'),
                controller: _passwordController,
                enabled: !isBusy,
                obscureText: !_showPassword,
                onChanged: (_) => _clearError(),
                onSubmitted: (_) {
                  if (!_isRegister) _submit();
                },
                decoration: InputDecoration(
                  labelText: '密码',
                  hintText: '至少 8 位字符',
                  prefixIcon: const Icon(Icons.lock_outline_rounded, size: 19),
                  suffixIcon: IconButton(
                    key: const Key('account_password_toggle'),
                    tooltip: _showPassword ? '隐藏密码' : '显示密码',
                    onPressed: () =>
                        setState(() => _showPassword = !_showPassword),
                    icon: Icon(
                      _showPassword
                          ? Icons.visibility_off_rounded
                          : Icons.visibility_rounded,
                    ),
                  ),
                ),
              ),
              if (_isRegister) ...[
                const SizedBox(height: 12),
                TextField(
                  key: const Key('account_confirm_password_field'),
                  controller: _confirmPasswordController,
                  enabled: !isBusy,
                  obscureText: !_showPassword,
                  onChanged: (_) => _clearError(),
                  onSubmitted: (_) => _submit(),
                  decoration: const InputDecoration(
                    labelText: '确认密码',
                    hintText: '再次输入密码以确认',
                    prefixIcon: Icon(Icons.verified_user_outlined, size: 19),
                  ),
                ),
              ],
              const SizedBox(height: 12),
              YqCheckTile(
                key: const Key('account_bind_this_device_check'),
                value: _bindThisDevice,
                title: '登录后自动将本机绑定至该账号',
                subtitle: '绑定后可在其他同账号设备上免密一键直连本机',
                onChanged: (v) {
                  if (isBusy) return;
                  setState(() => _bindThisDevice = v);
                },
              ),
              if (_errorMessage.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  key: const Key('account_auth_error_banner'),
                  kind: YqNetworkStatusKind.error,
                  message: _errorMessage,
                ),
              ] else if (isBusy) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.info,
                  message: acct.statusMessage.isNotEmpty
                      ? acct.statusMessage
                      : (_isRegister ? '正在提交注册并连接目录服务器...' : '正在验证账号并同步设备...'),
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: isBusy ? null : () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const Key('account_auth_submit_btn'),
          onPressed: isBusy ? null : _submit,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (isBusy) ...[
                SizedBox(
                  width: 15,
                  height: 15,
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: p.textMuted,
                  ),
                ),
                const SizedBox(width: 8),
              ],
              Text(_isRegister ? '注册并登录' : '登录'),
            ],
          ),
        ),
      ],
    );
  }
}

/// Modal dialog for updating or clearing a cloud-synced device remark/alias.
class YqDeviceRenameDialog extends StatefulWidget {
  const YqDeviceRenameDialog({
    super.key,
    required this.device,
    required this.onRename,
  });

  final YqDeviceItem device;
  final YqCommandResult Function(String alias) onRename;

  @override
  State<YqDeviceRenameDialog> createState() => _YqDeviceRenameDialogState();
}

class _YqDeviceRenameDialogState extends State<YqDeviceRenameDialog> {
  late final TextEditingController _aliasController;
  String _errorMessage = '';

  @override
  void initState() {
    super.initState();
    final initial = widget.device.alias.isNotEmpty
        ? widget.device.alias
        : widget.device.name;
    _aliasController = TextEditingController(text: initial);
  }

  @override
  void dispose() {
    _aliasController.dispose();
    super.dispose();
  }

  void _submit(String alias) {
    if (alias.length > 64) {
      setState(() => _errorMessage = '设备备注不能超过 64 个字符');
      return;
    }
    final res = widget.onRename(alias);
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _errorMessage = res.message.isNotEmpty ? res.message : '保存设备备注失败';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final rawHostname = widget.device.hostname.trim();
    return AlertDialog(
      key: const Key('device_rename_dialog'),
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 20),
      title: Text(
        '修改设备备注 · ${formatGroupedDeviceId(widget.device.id)}',
        style: const TextStyle(fontSize: 16.5, fontWeight: FontWeight.w700),
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 420),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                '云端备注会同步到同一账号下的所有控制端设备，留空或点击「恢复默认主机名」将还原为设备原始名称。',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  height: 1.45,
                ),
              ),
              const SizedBox(height: 14),
              TextField(
                key: const Key('device_rename_field'),
                controller: _aliasController,
                onChanged: (_) {
                  if (_errorMessage.isNotEmpty) {
                    setState(() => _errorMessage = '');
                  }
                },
                onSubmitted: (v) => _submit(v.trim()),
                decoration: const InputDecoration(
                  labelText: '设备云端备注',
                  hintText: '例如：家里主力台式机',
                  prefixIcon: Icon(Icons.edit_outlined, size: 19),
                ),
              ),
              if (rawHostname.isNotEmpty) ...[
                const SizedBox(height: 8),
                Text(
                  '原始主机名：$rawHostname',
                  style: TextStyle(color: p.textMuted, fontSize: 12),
                ),
              ],
              if (_errorMessage.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.error,
                  message: _errorMessage,
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          key: const Key('device_rename_reset_btn'),
          onPressed: () => _submit(''),
          child: const Text('恢复默认主机名'),
        ),
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const Key('device_rename_save_btn'),
          onPressed: () => _submit(_aliasController.text.trim()),
          child: const Text('保存备注'),
        ),
      ],
    );
  }
}

/// A directory entry can start a dial, but only the authenticated desktop
/// session can supply the ID used for the final confirmation.
Future<void> confirmRemotePower(
  BuildContext context,
  YqFfiBridge bridge,
  PowerPrompt prompt,
) async {
  final label = prompt.action.label;
  final attempt = bridge.state.connectionTrace?.attemptId;
  final peer = bridge.state.session.peerLabel;
  var sessionId = bridge.powerSessionId;
  final confirmed = await showDialog<bool>(
    context: context,
    builder: (ctx) => ListenableBuilder(
      listenable: bridge,
      builder: (_, _) {
        final session = bridge.state.session;
        final samePeer =
            session.phase == YqSessionPhase.connected &&
            bridge.state.connectionTrace?.attemptId == attempt &&
            peer == session.peerLabel;
        // Features can arrive just after the authenticated connection.
        if (samePeer && sessionId.isEmpty) sessionId = bridge.powerSessionId;
        final allowed =
            samePeer &&
            sessionId.isNotEmpty &&
            bridge.powerSessionId == sessionId;
        return AlertDialog(
          key: const Key('remote_power_dialog'),
          scrollable: true,
          title: Text('确认对「${prompt.name}」执行$label？'),
          content: Text(
            allowed
                ? '远程电脑将在 30 秒后$label，当前连接将中断。请先保存工作。'
                      '${prompt.action == RemotePowerAction.shutdown ? '关机后需要重新开机才能连接。' : ''}'
                : !samePeer || sessionId.isNotEmpty
                ? '控制会话已变化，请重新选择设备。'
                : session.desktopReadOnly
                ? '当前仅允许观看，无法操作电源。'
                : '尚未获得电源控制权限，请确认被控端已更新并允许控制。',
          ),
          actions: [
            OutlinedButton(
              key: const Key('remote_power_cancel'),
              autofocus: true,
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('取消'),
            ),
            FilledButton(
              key: const Key('remote_power_confirm'),
              style: FilledButton.styleFrom(
                backgroundColor: YqTheme.dangerFill,
                foregroundColor: Colors.white,
              ),
              onPressed: allowed ? () => Navigator.pop(ctx, true) : null,
              child: Text('确认$label'),
            ),
          ],
        );
      },
    ),
  );
  if (confirmed != true || !context.mounted) return;
  final result = bridge.remotePower(prompt.action, sessionId);
  if (!context.mounted) return;
  ScaffoldMessenger.of(context).showSnackBar(
    SnackBar(content: Text(result.ok ? '已请求$label，等待远端响应' : result.message)),
  );
}

/// Keep the selected identity and permissions through every authorization
/// prompt. The native dialer still verifies the key and actual route.
Future<YqCommandResult?> requestDeviceConnection(
  BuildContext context,
  YqFfiBridge bridge,
  DeviceAccess access, {
  bool alwaysPrompt = false,
  bool viaGnb = false,
  bool preview = false,
  bool headlessTerminal = false,
  bool headlessFiles = false,
  String permission = 'control',
  RemotePowerAction? powerAction,
}) async {
  const stale = YqCommandResult(ok: false, message: '设备或内网状态已改变，请返回列表重新选择设备');
  bool valid() => access.stillValid(
    bridge.state,
    desktop: !headlessTerminal && !headlessFiles,
    viaGnb: viaGnb,
  );
  YqCommandResult submit(String code, String permission) {
    if (!valid()) return stale;
    return bridge.connect(
      target: access.target,
      code: code,
      permission: preview ? 'view' : permission,
      preview: preview,
      headlessTerminal: headlessTerminal,
      headlessFiles: headlessFiles,
      powerPrompt: powerAction == null
          ? null
          : (action: powerAction, name: access.displayName),
    );
  }

  if (!valid()) return stale;
  if (!alwaysPrompt && !access.needsPassword) return submit('', permission);
  return showDialog<YqCommandResult>(
    context: context,
    builder: (_) => YqPasswordConnectDialog(
      device: access.device,
      lanMode: access.lan,
      initialPermission: preview ? 'view' : permission,
      preview: preview,
      headlessTerminal: headlessTerminal,
      headlessFiles: headlessFiles,
      onConnect: submit,
      allowDirect: !access.needsPassword && access.device.accountBound,
    ),
  );
}

/// Compact modal dialog to enter a remote access password or verification code
/// when connecting to a device that requires explicit password verification
/// (or a LAN-discovered peer via [lanMode]).
class YqPasswordConnectDialog extends StatefulWidget {
  const YqPasswordConnectDialog({
    super.key,
    required this.device,
    required this.onConnect,
    this.lanMode = false,
    this.headlessTerminal = false,
    this.headlessFiles = false,
    this.allowDirect = false,
    this.preview = false,
    this.initialPermission = 'control',
  });

  final YqDeviceItem device;
  final YqCommandResult Function(String code, String permission) onConnect;
  final bool lanMode;
  final bool headlessTerminal;
  final bool headlessFiles;
  final bool allowDirect;
  final bool preview;
  final String initialPermission;

  @override
  State<YqPasswordConnectDialog> createState() =>
      _YqPasswordConnectDialogState();
}

class _YqPasswordConnectDialogState extends State<YqPasswordConnectDialog> {
  final TextEditingController _codeController = TextEditingController();
  late String _permission = widget.preview || DeviceAccess.macViewOnly
      ? 'view'
      : widget.initialPermission;
  late bool _showCode;
  String _errorMessage = '';

  @override
  void initState() {
    super.initState();
    _showCode = widget.lanMode;
  }

  @override
  void dispose() {
    _codeController.dispose();
    super.dispose();
  }

  void _submit() {
    final code = _codeController.text.trim();
    if (code.isEmpty) {
      setState(() => _errorMessage = '请输入远端设备的固定访问密码或临时验证码');
      return;
    }
    final forceControl = widget.headlessTerminal || widget.headlessFiles;
    final res = widget.onConnect(code, forceControl ? 'control' : _permission);
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _errorMessage = res.message.isNotEmpty ? res.message : '发起密码连接失败';
      });
    }
  }

  void _handleDirectConnect() {
    final result = widget.onConnect('', _permission);
    if (result.ok) {
      Navigator.of(context).pop(result);
    } else {
      setState(() => _errorMessage = result.message);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final label = widget.device.connectionName.isNotEmpty
        ? widget.device.connectionName
        : (widget.lanMode && widget.device.lanIp.isNotEmpty
              ? widget.device.lanIp
              : formatGroupedDeviceId(widget.device.id));
    final compactId = widget.device.id.replaceAll(
      RegExp(r'[\s\u2009\u00A0]+'),
      '',
    );
    final hasShortId = RegExp(r'^\d{9}$').hasMatch(compactId);
    final lanAddr = widget.device.lanAddr.isNotEmpty
        ? widget.device.lanAddr
        : widget.device.effectiveTarget;

    return AlertDialog(
      key: const Key('password_connect_dialog'),
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 20),
      title: Text(
        widget.lanMode ? '局域网验证码连接 · $label' : '凭密码连接 · $label',
        style: const TextStyle(fontSize: 16.5, fontWeight: FontWeight.w700),
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 400),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                widget.lanMode
                    ? '局域网直连地址：$lanAddr${hasShortId ? '（设备 ID：${formatGroupedDeviceId(compactId)}）' : ''}。输入对方屏幕上的临时验证码或固定访问密码即可建立内网超低延迟连接。'
                    : '设备 ID：${formatGroupedDeviceId(widget.device.id)}。适用于开启了「同账号连接仍需固定密码」的高敏感受控主机。',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  height: 1.45,
                ),
              ),
              if (widget.headlessTerminal) ...[
                const SizedBox(height: 10),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 7,
                  ),
                  decoration: BoxDecoration(
                    color: p.infoBg,
                    borderRadius: BorderRadius.circular(9),
                    border: Border.all(color: p.infoBorder.withAlpha(130)),
                  ),
                  child: Row(
                    children: [
                      Icon(Icons.terminal_rounded, size: 15, color: p.infoFg),
                      const SizedBox(width: 7),
                      Expanded(
                        child: Text(
                          '验证通过后将直接进入轻量加密终端会话',
                          style: TextStyle(
                            color: p.infoFg,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ],
              if (widget.headlessFiles) ...[
                const SizedBox(height: 10),
                Container(
                  key: const Key('password_connect_headless_files_hint'),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 7,
                  ),
                  decoration: BoxDecoration(
                    color: p.infoBg,
                    borderRadius: BorderRadius.circular(9),
                    border: Border.all(color: p.infoBorder.withAlpha(130)),
                  ),
                  child: Row(
                    children: [
                      Icon(
                        Icons.folder_copy_outlined,
                        size: 15,
                        color: p.infoFg,
                      ),
                      const SizedBox(width: 7),
                      Expanded(
                        child: Text(
                          '验证后直接进入免画面后台文件管理（不采集远端屏幕）',
                          style: TextStyle(
                            color: p.infoFg,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ],
              if (widget.allowDirect) ...[
                const SizedBox(height: 12),
                OutlinedButton.icon(
                  key: const Key('password_connect_direct_btn'),
                  onPressed: _handleDirectConnect,
                  style: OutlinedButton.styleFrom(
                    foregroundColor: p.okFg,
                    backgroundColor: p.okBg,
                    side: BorderSide(color: p.okBorder, width: 1.3),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 11,
                    ),
                  ),
                  icon: const Icon(Icons.verified_user_rounded, size: 17),
                  label: const Text(
                    '同账号免密直连',
                    style: TextStyle(fontWeight: FontWeight.w700),
                  ),
                ),
              ],
              const SizedBox(height: 14),
              TextField(
                key: const Key('password_connect_code_field'),
                controller: _codeController,
                autofocus: widget.lanMode,
                obscureText: !_showCode,
                onChanged: (_) {
                  if (_errorMessage.isNotEmpty) {
                    setState(() => _errorMessage = '');
                  }
                },
                onSubmitted: (_) => _submit(),
                decoration: InputDecoration(
                  labelText: '访问密码 / 验证码',
                  hintText: widget.lanMode
                      ? '输入 8 位临时验证码或固定访问密码'
                      : '输入远端固定密码或临时验证码',
                  prefixIcon: const Icon(Icons.password_rounded, size: 19),
                  suffixIcon: IconButton(
                    tooltip: _showCode ? '隐藏密码' : '显示密码',
                    onPressed: () => setState(() => _showCode = !_showCode),
                    icon: Icon(
                      _showCode
                          ? Icons.visibility_off_rounded
                          : Icons.visibility_rounded,
                    ),
                  ),
                ),
              ),
              if (widget.preview) ...[
                const SizedBox(height: 12),
                const Text('桌面预览仅请求观看权限。'),
              ] else if (DeviceAccess.macViewOnly &&
                  !widget.headlessTerminal &&
                  !widget.headlessFiles) ...[
                const SizedBox(height: 12),
                const Text('Mac 主控当前仅支持观看。'),
              ] else if (!widget.headlessTerminal && !widget.headlessFiles) ...[
                const SizedBox(height: 12),
                YqSegmentedPills<String>(
                  expand: true,
                  value: _permission,
                  onChanged: (v) => setState(() => _permission = v),
                  options: const [
                    YqPillOption(
                      value: 'control',
                      label: '控制桌面',
                      icon: Icons.mouse_rounded,
                    ),
                    YqPillOption(
                      value: 'view',
                      label: '仅观看',
                      icon: Icons.visibility_outlined,
                    ),
                  ],
                ),
              ],
              if (_errorMessage.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.error,
                  message: _errorMessage,
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton.icon(
          key: const Key('password_connect_submit_btn'),
          onPressed: _submit,
          icon: const Icon(Icons.bolt_rounded, size: 17),
          label: Text(widget.lanMode ? '验证并登录' : '立即连接'),
        ),
      ],
    );
  }
}

/// Soft semantic color triple for colorful device tag capsules across Light &
/// Dark themes.
class YqTagColorSpec {
  const YqTagColorSpec({
    required this.bg,
    required this.border,
    required this.fg,
  });

  final Color bg;
  final Color border;
  final Color fg;

  static YqTagColorSpec resolve(BuildContext context, String tag) {
    final slot = switch (tag.trim()) {
      '家里' => 0,
      '公司' => 1,
      '服务器' => 2,
      '客户' => 3,
      '开发机' => 4,
      _ => _stableHash(tag) % 6,
    };

    final p = YqTheme.paletteOf(context);
    return switch (slot) {
      0 => YqTagColorSpec(bg: p.okBg, border: p.okBorder, fg: p.okFg),
      1 => YqTagColorSpec(
        bg: p.navActiveBg,
        border: p.navActiveBorder,
        fg: p.navActiveFg,
      ),
      2 => YqTagColorSpec(
        bg: p.cardSubtleBg,
        border: p.borderStrong,
        fg: p.textSecondary,
      ),
      3 => YqTagColorSpec(bg: p.warnBg, border: p.warnBorder, fg: p.warnFg),
      4 => YqTagColorSpec(bg: p.infoBg, border: p.infoBorder, fg: p.infoFg),
      _ => YqTagColorSpec(bg: p.errorBg, border: p.errorBorder, fg: p.errorFg),
    };
  }

  static int _stableHash(String text) {
    var hash = 0x811C9DC5;
    for (final unit in text.codeUnits) {
      hash ^= unit;
      hash = (hash * 0x01000193) & 0x7FFFFFFF;
    }
    return hash;
  }
}

/// Compact colorful tag pill displayed on device cards and inside tag editors.
class YqDeviceTagCapsule extends StatelessWidget {
  const YqDeviceTagCapsule({super.key, required this.tag, this.onRemove});

  final String tag;
  final VoidCallback? onRemove;

  @override
  Widget build(BuildContext context) {
    final c = YqTagColorSpec.resolve(context, tag);
    final pill = Container(
      padding: EdgeInsets.symmetric(
        horizontal: onRemove != null ? 8 : 7,
        vertical: onRemove != null ? 3.5 : 2,
      ),
      decoration: BoxDecoration(
        color: c.bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: c.border),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(
            child: Text(
              tag,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                color: c.fg,
                fontSize: onRemove != null ? 11.5 : 10.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
          if (onRemove != null) ...[
            const SizedBox(width: 4),
            Icon(Icons.close_rounded, size: 13, color: c.fg),
          ],
        ],
      ),
    );

    if (onRemove == null) return pill;
    return Material(
      color: Colors.transparent,
      child: InkWell(
        borderRadius: BorderRadius.circular(999),
        onTap: onRemove,
        child: pill,
      ),
    );
  }
}

/// Modal dialog for assigning up to 6 colorful preset or custom tags (<= 16
/// characters each) to a device.
class YqDeviceTagsDialog extends StatefulWidget {
  const YqDeviceTagsDialog({
    super.key,
    required this.device,
    required this.onSave,
  });

  final YqDeviceItem device;
  final YqCommandResult Function(List<String> tags) onSave;

  static const List<String> builtinPresets = ['家里', '公司', '服务器', '客户', '开发机'];
  static const int maxTags = 6;
  static const int maxTagLength = 16;

  @override
  State<YqDeviceTagsDialog> createState() => _YqDeviceTagsDialogState();
}

class _YqDeviceTagsDialogState extends State<YqDeviceTagsDialog> {
  final TextEditingController _customController = TextEditingController();
  late final List<String> _tags;
  String _feedbackMessage = '';
  bool _isError = false;

  @override
  void initState() {
    super.initState();
    final initial = <String>[];
    final seen = <String>{};
    for (final raw in widget.device.tags) {
      var clean = raw.trim();
      if (clean.isEmpty) continue;
      if (clean.runes.length > YqDeviceTagsDialog.maxTagLength) {
        clean = String.fromCharCodes(
          clean.runes.take(YqDeviceTagsDialog.maxTagLength),
        );
      }
      if (seen.add(clean)) {
        initial.add(clean);
        if (initial.length >= YqDeviceTagsDialog.maxTags) break;
      }
    }
    _tags = initial;
  }

  @override
  void dispose() {
    _customController.dispose();
    super.dispose();
  }

  void _togglePreset(String preset) {
    setState(() {
      if (_tags.contains(preset)) {
        _tags.remove(preset);
        _feedbackMessage = '';
        _isError = false;
      } else if (_tags.length >= YqDeviceTagsDialog.maxTags) {
        _feedbackMessage = '最多可添加 6 个标签，点击已选标签可移除后再添加';
        _isError = false;
      } else {
        _tags.add(preset);
        _feedbackMessage = '';
        _isError = false;
      }
    });
  }

  void _removeTag(String tag) {
    setState(() {
      _tags.remove(tag);
      _feedbackMessage = '';
      _isError = false;
    });
  }

  void _addCustomTag() {
    final raw = _customController.text.trim();
    if (raw.isEmpty) {
      setState(() {
        _feedbackMessage = '请输入自定义标签名称';
        _isError = false;
      });
      return;
    }
    if (raw.runes.length > YqDeviceTagsDialog.maxTagLength) {
      setState(() {
        _feedbackMessage = '单个标签最多支持 16 个字符';
        _isError = true;
      });
      return;
    }
    if (_tags.contains(raw)) {
      setState(() {
        _customController.clear();
        _feedbackMessage = '标签「$raw」已在已选列表中';
        _isError = false;
      });
      return;
    }
    if (_tags.length >= YqDeviceTagsDialog.maxTags) {
      setState(() {
        _feedbackMessage = '最多可添加 6 个标签，点击已选标签可移除后再添加';
        _isError = false;
      });
      return;
    }
    setState(() {
      _tags.add(raw);
      _customController.clear();
      _feedbackMessage = '';
      _isError = false;
    });
  }

  void _save() {
    final pending = _customController.text.trim();
    if (pending.isNotEmpty) {
      if (pending.runes.length > YqDeviceTagsDialog.maxTagLength) {
        setState(() {
          _feedbackMessage = '单个标签最多支持 16 个字符';
          _isError = true;
        });
        return;
      }
      if (!_tags.contains(pending) &&
          _tags.length < YqDeviceTagsDialog.maxTags) {
        _tags.add(pending);
        _customController.clear();
      }
    }
    final res = widget.onSave(List<String>.unmodifiable(_tags));
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _feedbackMessage = res.message.isNotEmpty ? res.message : '保存设备标签失败';
        _isError = true;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final devName = widget.device.name.isNotEmpty
        ? widget.device.name
        : formatGroupedDeviceId(widget.device.id);
    final atLimit = _tags.length >= YqDeviceTagsDialog.maxTags;
    final bannerText = _feedbackMessage.isNotEmpty
        ? _feedbackMessage
        : (atLimit ? '已达 6 个标签上限，点击下方已选标签可随时移除' : '');

    return AlertDialog(
      key: const Key('device_tags_dialog'),
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 20),
      title: Row(
        children: [
          Container(
            width: 34,
            height: 34,
            decoration: BoxDecoration(
              color: p.infoBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.infoBorder),
            ),
            child: Icon(Icons.sell_outlined, color: p.infoFg, size: 18),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              '编辑标签 · $devName',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                fontSize: 16.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ],
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 420),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                '为设备打上分组标签以便在设备墙快速筛选（最多 6 个，每个不超过 16 字符）。',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  height: 1.45,
                ),
              ),
              const SizedBox(height: 12),
              Text(
                '常用快捷预设',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 6),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: YqDeviceTagsDialog.builtinPresets
                    .map((preset) {
                      final selected = _tags.contains(preset);
                      return FilterChip(
                        key: Key('tag_preset_$preset'),
                        visualDensity: VisualDensity.compact,
                        materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        label: Text(
                          preset,
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: selected
                                ? FontWeight.w700
                                : FontWeight.w500,
                          ),
                        ),
                        selected: selected,
                        onSelected: (_) => _togglePreset(preset),
                      );
                    })
                    .toList(growable: false),
              ),
              const SizedBox(height: 14),
              Row(
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Expanded(
                    child: TextField(
                      key: const Key('tag_custom_input'),
                      controller: _customController,
                      onChanged: (_) {
                        if (_feedbackMessage.isNotEmpty) {
                          setState(() {
                            _feedbackMessage = '';
                            _isError = false;
                          });
                        }
                      },
                      onSubmitted: (_) => _addCustomTag(),
                      decoration: const InputDecoration(
                        labelText: '自定义标签',
                        hintText: '输入分组名称（<=16 字）',
                        isDense: true,
                        prefixIcon: Icon(Icons.label_outline_rounded, size: 18),
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  OutlinedButton.icon(
                    key: const Key('tag_add_btn'),
                    style: OutlinedButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 11,
                        vertical: 11,
                      ),
                    ),
                    onPressed: _addCustomTag,
                    icon: const Icon(Icons.add_rounded, size: 16),
                    label: const Text('添加'),
                  ),
                ],
              ),
              const SizedBox(height: 14),
              Row(
                children: [
                  Text(
                    '已选标签 (${_tags.length}/${YqDeviceTagsDialog.maxTags})',
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 12,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (_tags.isNotEmpty) ...[
                    const Spacer(),
                    Text(
                      '点击标签可移除',
                      style: TextStyle(color: p.textMuted, fontSize: 11.5),
                    ),
                  ],
                ],
              ),
              const SizedBox(height: 6),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(
                  color: p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: p.border),
                ),
                child: _tags.isEmpty
                    ? Text(
                        '暂未设置标签，可点选上方快捷预设或输入自定义标签',
                        style: TextStyle(color: p.textMuted, fontSize: 12.5),
                      )
                    : Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        children: _tags
                            .map(
                              (tag) => YqDeviceTagCapsule(
                                key: Key('tag_selected_$tag'),
                                tag: tag,
                                onRemove: () => _removeTag(tag),
                              ),
                            )
                            .toList(growable: false),
                      ),
              ),
              if (bannerText.isNotEmpty) ...[
                const SizedBox(height: 10),
                YqStatusBanner(
                  key: const Key('tag_limit_hint'),
                  kind: _isError
                      ? YqNetworkStatusKind.error
                      : YqNetworkStatusKind.info,
                  message: bannerText,
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const Key('tag_save_btn'),
          onPressed: _save,
          child: const Text('保存标签'),
        ),
      ],
    );
  }
}

class _QuickConnectEntry {
  const _QuickConnectEntry({
    required this.id,
    required this.target,
    required this.title,
    required this.subtitle,
    required this.sourceLabel,
    required this.platform,
    required this.online,
    required this.searchBlob,
    this.access,
  });

  final String id;
  final String target;
  final String title;
  final String subtitle;
  final String sourceLabel;
  final String platform;
  final bool online;
  final String searchBlob;
  final DeviceAccess? access;
  String? get unavailable => !online
      ? '设备离线'
      : access?.desktopUnavailable ?? DeviceAccess.desktopRestriction(platform);
}

/// Spotlight-style `Ctrl+K` quick-connect command palette for fuzzy searching
/// bound devices, LAN beacons, recent peers, or dispatching a 9-digit ID /
/// `YQ1.` ticket straight into a remote session.
class YqQuickConnectDialog extends StatefulWidget {
  const YqQuickConnectDialog({
    super.key,
    required this.bridge,
    this.beforeConnect,
  });

  final YqFfiBridge bridge;
  final Future<bool> Function()? beforeConnect;

  @override
  State<YqQuickConnectDialog> createState() => _YqQuickConnectDialogState();
}

class _YqQuickConnectDialogState extends State<YqQuickConnectDialog> {
  final TextEditingController _queryController = TextEditingController();
  final FocusNode _inputFocusNode = FocusNode();
  final ScrollController _resultsScroll = ScrollController();
  // Rebuild the result set on edits. A key repeat must not reorder devices
  // under the selection or sort the entire directory for every arrow press.
  late DeviceDirectory _directory;
  late List<_QuickConnectEntry> _matches;
  bool _directChanged = false;
  int _selectedIndex = 0;
  bool _submitting = false;
  ({String target, String code, String label})? _directTarget;

  @override
  void initState() {
    super.initState();
    _directory = DeviceDirectory(widget.bridge.state);
    _matches = _buildEntries();
    widget.bridge.addListener(_refreshDirectory);
  }

  void _refreshDirectory() {
    final old = _directory.state;
    final now = widget.bridge.state;
    // Ignore session HUD and unrelated updates. A changed directory must
    // never put an unrelated device under a pending Enter key.
    if (identical(old, now) ||
        (old.deviceId == now.deviceId &&
            old.serverUrl == now.serverUrl &&
            old.account.loggedIn == now.account.loggedIn &&
            old.account.username == now.account.username &&
            old.account.thisDeviceBound == now.account.thisDeviceBound &&
            old.requiresAccountPassword == now.requiresAccountPassword &&
            old.networkRouteMode == now.networkRouteMode &&
            old.gnb == now.gnb &&
            listEquals(old.devices, now.devices) &&
            listEquals(old.lanDevices, now.lanDevices) &&
            listEquals(old.recentDevices, now.recentDevices))) {
      return;
    }
    final selected = _selectedIndex >= 0 && _selectedIndex < _matches.length
        ? _matches[_selectedIndex]
        : null;
    final direct = _directTarget;
    final original = direct == null ? null : _directory.lookup(direct.target);
    final raw = _queryController.text;
    setState(() {
      _directory = DeviceDirectory(now);
      if (direct != null) {
        if (original?.stillValid(now) == false) _directChanged = true;
        return;
      }
      if (YqShareParseResult.containsCredentials(raw)) return;
      _matches = _filterEntries(raw);
      _selectedIndex =
          selected == null || selected.access?.stillValid(now) == false
          ? -1
          : _matches.indexWhere(
              (e) => e.id == selected.id && e.target == selected.target,
            );
    });
  }

  @override
  void dispose() {
    widget.bridge.removeListener(_refreshDirectory);
    _queryController.dispose();
    _inputFocusNode.dispose();
    _resultsScroll.dispose();
    super.dispose();
  }

  void _onQueryChanged(String raw) {
    final nextDirect = _resolveDirectTarget(raw);
    if (_resultsScroll.hasClients) _resultsScroll.jumpTo(0);
    setState(() {
      _selectedIndex = 0;
      _directChanged = false;
      _directTarget = nextDirect;
      _matches =
          nextDirect == null && !YqShareParseResult.containsCredentials(raw)
          ? _filterEntries(raw)
          : const [];
    });
  }

  List<_QuickConnectEntry> _buildEntries() {
    final directory = _directory;
    final state = directory.state;
    final entries = <_QuickConnectEntry>[];
    final seenIds = <String>{''};
    void add(DeviceAccess access, {String? beaconId}) {
      final d = access.device;
      final id = connectionTargetKey(d.id);
      if (access.isSelf ||
          seenIds.contains(access.target) ||
          !seenIds.add(id)) {
        return;
      }
      seenIds.add(access.target);
      final displayId =
          access.lan && d.id.startsWith('lan:') && d.lanIp.isNotEmpty
          ? d.lanIp
          : formatGroupedDeviceId(d.id);
      entries.add(
        _QuickConnectEntry(
          id: beaconId ?? d.id,
          target: access.target,
          access: access,
          title: d.connectionName.isNotEmpty ? d.connectionName : displayId,
          subtitle: displayId,
          sourceLabel: [
            if (access.lan) '局域网',
            if (access.gnbConflict)
              '地址映射冲突'
            else if (access.gnbReady)
              'GNB 直连'
            else if (access.gnbIp.isNotEmpty)
              'GNB 待确认'
            else if (!access.lan)
              '我的设备',
          ].join(' · '),
          platform: d.platform,
          online: d.online,
          searchBlob: [
            d.remoteDisplayName,
            d.alias,
            d.hostname,
            d.id,
            displayId,
            d.lanAddr,
            access.gnbIp,
            d.platform,
            ...d.tags,
          ].join('\n').toLowerCase(),
        ),
      );
    }

    for (final d in state.devices) {
      add(directory.access(d));
    }
    for (final lan in state.lanDevices) {
      final access = directory.lookup(lan.id);
      if (access != null) add(access, beaconId: lan.id);
    }

    for (final rec in state.recentDevices) {
      final compact = connectionTargetKey(rec.id);
      if (directory.isLocal(compact) || !seenIds.add(compact)) continue;
      entries.add(
        _QuickConnectEntry(
          id: rec.id,
          target: rec.id,
          title: rec.connectionName,
          subtitle: rec.displayId.isNotEmpty
              ? rec.displayId
              : formatGroupedDeviceId(rec.id),
          sourceLabel: '最近连接',
          platform: rec.platform,
          online: rec.online,
          searchBlob: [
            rec.connectionName,
            rec.id,
            rec.displayId,
            rec.platform,
          ].join('\n').toLowerCase(),
        ),
      );
    }

    entries.sort((a, b) {
      if ((a.unavailable == null) != (b.unavailable == null)) {
        return a.unavailable == null ? -1 : 1;
      }
      if (a.online != b.online) return a.online ? -1 : 1;
      return a.title.toLowerCase().compareTo(b.title.toLowerCase());
    });
    return entries;
  }

  static final _nineDigits = RegExp(r'^\d{9}$');

  ({String target, String code, String label})? _resolveDirectTarget(
    String raw,
  ) {
    final trimmed = raw.trim();
    final compact = connectionTargetKey(trimmed);
    if (_nineDigits.hasMatch(compact) &&
        !trimmed.startsWith('-') &&
        !trimmed.endsWith('-')) {
      return (
        target: compact,
        code: '',
        label: '直连设备 ${formatGroupedDeviceId(compact)}',
      );
    }
    if (trimmed.length < 5 ||
        !(YqShareParseResult.containsCredentials(trimmed) ||
            trimmed.contains(RegExp(r'[:：\n]')))) {
      return null;
    }
    final parsed = widget.bridge.parseShareText(trimmed);
    final target = parsed.id?.trim() ?? '';
    if (!parsed.ok || target.isEmpty) return null;
    if (target.startsWith('YQ1.')) {
      if (!RegExp(r'^YQ1\.[a-zA-Z0-9_-]+=*$').hasMatch(target)) return null;
      // The ticket itself contains credentials. Never echo it as a device ID.
      return (target: target, code: '', label: '使用直连票据发起连接');
    }
    if (!_nineDigits.hasMatch(target)) return null;
    return (
      target: target,
      code: parsed.code ?? '',
      label: '直连设备 ${formatGroupedDeviceId(target)}',
    );
  }

  List<_QuickConnectEntry> _filterEntries(String query) {
    final all = _buildEntries();
    final trimmed = query.trim().toLowerCase();
    if (trimmed.isEmpty) return all;
    final tokens = trimmed.split(RegExp(r'\s+'));
    final separators = RegExp(r'[ \t\u2009\u00a0-]+');
    final compact = trimmed.replaceAll(separators, '');
    return all
        .where((entry) {
          if (tokens.every(entry.searchBlob.contains)) return true;
          // Keep field boundaries so fragments of different IDs never join.
          return compact.isNotEmpty &&
              entry.searchBlob.replaceAll(separators, '').contains(compact);
        })
        .toList(growable: false);
  }

  Future<void> _connect({
    required String target,
    String code = '',
    DeviceAccess? access,
  }) async {
    if (_submitting ||
        target.isEmpty ||
        DeviceAccess.localDesktopRestriction != null) {
      return;
    }
    _submitting = true;
    try {
      final confirm = widget.beforeConnect;
      if (confirm != null) {
        final proceed = await confirm();
        if (!mounted) return;
        if (!proceed) {
          _inputFocusNode.requestFocus();
          return;
        }
      }
      final state = widget.bridge.state;
      if (DeviceAccess.localDesktopRestriction != null ||
          state.session.isActive ||
          state.session.pinAlert != null ||
          state.prompt != null ||
          state.isLocalTarget(target)) {
        return;
      }
      final known = access ?? DeviceDirectory(state).lookup(target);
      if (known != null && !known.stillValid(state)) {
        _onQueryChanged(_queryController.text);
        return;
      }
      final isLan = target.startsWith('lan:');
      final needsPassword =
          !target.startsWith('YQ1.') &&
          code.isEmpty &&
          (state.requiresAccountPassword || isLan);
      final result = known != null && code.isEmpty
          ? await requestDeviceConnection(context, widget.bridge, known)
          : needsPassword
          ? await showDialog<YqCommandResult>(
              context: context,
              builder: (_) => YqPasswordConnectDialog(
                device: YqDeviceItem(
                  id: target,
                  name: '',
                  platform: '',
                  online: true,
                  controlled: false,
                ),
                lanMode: isLan,
                onConnect: (password, permission) {
                  final now = widget.bridge.state;
                  if (DeviceAccess.localDesktopRestriction != null ||
                      now.isLocalTarget(target) ||
                      now.session.isActive ||
                      now.prompt != null ||
                      now.session.pinAlert != null ||
                      state.account.username != now.account.username ||
                      state.account.loggedIn != now.account.loggedIn ||
                      state.serverUrl != now.serverUrl ||
                      DeviceDirectory(now).lookup(target)?.canDesktop ==
                          false) {
                    return const YqCommandResult(
                      ok: false,
                      message: '设备状态已改变，请重新选择设备',
                    );
                  }
                  return widget.bridge.connect(
                    target: target,
                    code: password,
                    permission: permission,
                  );
                },
              ),
            )
          : widget.bridge.connect(
              target: target,
              code: code,
              permission: 'control',
            );
      if (!mounted) return;
      if (result == null) {
        _inputFocusNode.requestFocus();
      } else {
        Navigator.of(context).pop(result);
      }
    } finally {
      _submitting = false;
    }
  }

  void _select(_QuickConnectEntry item) {
    if (item.unavailable == null) {
      _connect(target: item.target, access: item.access);
    }
  }

  void _submitCurrent() {
    // A typed ID or parsed share always wins over a fuzzy name/tag match.
    final direct = _directTarget;
    if (direct != null) {
      // A pasted code belongs to its typed ID, never to an observed alias.
      final known = _directory.lookup(direct.target);
      if (_directChanged ||
          DeviceAccess.localDesktopRestriction != null ||
          known?.canDesktop == false) {
        return;
      }
      _connect(target: direct.target, code: direct.code, access: known);
    } else if (_selectedIndex >= 0 && _matches.isNotEmpty) {
      _select(_matches[_selectedIndex]);
    }
  }

  KeyEventResult _handleKey(KeyEvent event, double extent) {
    final composing = _queryController.value.composing;
    final keyboard = HardwareKeyboard.instance;
    if (event is KeyUpEvent ||
        (composing.isValid && !composing.isCollapsed) ||
        keyboard.isControlPressed ||
        keyboard.isAltPressed ||
        keyboard.isMetaPressed ||
        keyboard.isShiftPressed) {
      return KeyEventResult.ignored;
    }
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.enter ||
        key == LogicalKeyboardKey.numpadEnter) {
      if (event is KeyDownEvent) _submitCurrent();
      return KeyEventResult.handled;
    }
    if (_matches.isEmpty ||
        (key != LogicalKeyboardKey.arrowUp &&
            key != LogicalKeyboardKey.arrowDown)) {
      return KeyEventResult.ignored;
    }
    final delta = key == LogicalKeyboardKey.arrowDown ? 1 : -1;
    setState(() {
      _selectedIndex = (_selectedIndex + delta).clamp(0, _matches.length - 1);
    });
    if (_resultsScroll.hasClients) {
      final position = _resultsScroll.position;
      final top = _selectedIndex * extent;
      final bottom = top + extent - position.viewportDimension;
      if (top < position.pixels) {
        _resultsScroll.jumpTo(top.clamp(0.0, position.maxScrollExtent));
      } else if (bottom > position.pixels) {
        _resultsScroll.jumpTo(bottom.clamp(0.0, position.maxScrollExtent));
      }
    }
    return KeyEventResult.handled;
  }

  IconData _platformIcon(String platform) {
    final lower = platform.toLowerCase();
    if (lower.contains('mac') || lower.contains('ios')) {
      return Icons.laptop_mac_rounded;
    }
    if (lower.contains('linux')) return Icons.terminal_rounded;
    if (lower.contains('android')) return Icons.phone_android_rounded;
    return Icons.desktop_windows_rounded;
  }

  Widget _resultRow(
    YqPalette p,
    _QuickConnectEntry item, {
    required bool active,
    required bool narrow,
  }) {
    final status = item.unavailable ?? '在线';
    final source = narrow && item.unavailable != null
        ? status
        : item.sourceLabel;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      child: Semantics(
        selected: active,
        button: true,
        label: status,
        child: Material(
          color: active ? p.navActiveBg : Colors.transparent,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
            side: active
                ? BorderSide(color: p.navActiveBorder)
                : BorderSide.none,
          ),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            key: Key('quick_connect_item_${item.id}'),
            onTap: item.unavailable == null ? () => _select(item) : null,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12),
              child: Row(
                children: [
                  Icon(
                    _platformIcon(item.platform),
                    size: 21,
                    color: active ? p.navActiveFg : p.textSecondary,
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          item.title,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: p.textPrimary,
                            fontSize: 14,
                            height: 1.3,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        const SizedBox(height: 3),
                        Text(
                          [
                            item.subtitle,
                            source,
                          ].where((part) => part.isNotEmpty).join('  ·  '),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 12,
                            height: 1.3,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 8),
                  Icon(
                    Icons.circle,
                    size: 7,
                    color: item.online ? YqTheme.emerald : p.textMuted,
                  ),
                  if (!narrow) ...[
                    const SizedBox(width: 5),
                    ExcludeSemantics(
                      child: Text(
                        status,
                        style: TextStyle(
                          color: item.online ? p.okFg : p.textSecondary,
                          fontSize: 12,
                        ),
                      ),
                    ),
                  ],
                  const SizedBox(width: 12),
                  Icon(
                    active
                        ? Icons.keyboard_return_rounded
                        : Icons.chevron_right_rounded,
                    size: 17,
                    color: active ? p.navActiveFg : p.textMuted,
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _emptyState(YqPalette p, String headline, String detail) {
    return SingleChildScrollView(
      padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 22),
      child: Column(
        children: [
          Text(
            headline,
            textAlign: TextAlign.center,
            style: TextStyle(
              color: p.textPrimary,
              fontSize: 15,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          Text(
            detail,
            textAlign: TextAlign.center,
            style: TextStyle(color: p.textSecondary, fontSize: 13, height: 1.4),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final state = widget.bridge.state;
    final query = _queryController.text;
    final direct = _directTarget;
    final sensitive =
        YqShareParseResult.containsCredentials(query) ||
        direct?.code.isNotEmpty == true;
    final isLocal = direct != null && state.isLocalTarget(direct.target);
    final blocked = direct == null
        ? null
        : _directChanged
        ? '设备状态已改变，请重新输入'
        : DeviceAccess.localDesktopRestriction ??
              _directory.lookup(direct.target)?.desktopUnavailable;
    final matches = _matches;
    final scale = MediaQuery.textScalerOf(context);
    final extent = 28 + 1.3 * (scale.scale(14) + scale.scale(12));
    final isDark = Theme.of(context).brightness == Brightness.dark;

    return Dialog(
      key: const Key('quick_connect_palette_dialog'),
      insetPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 12),
      constraints: const BoxConstraints(maxWidth: 540, maxHeight: 500),
      backgroundColor: p.cardBg,
      clipBehavior: Clip.antiAlias,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(18),
        side: BorderSide(color: p.borderStrong),
      ),
      child: DecoratedBox(
        decoration: BoxDecoration(gradient: YqTheme.glassCardGradient(isDark)),
        child: LayoutBuilder(
          builder: (context, constraints) {
            final narrow = constraints.maxWidth < 380 || scale.scale(14) > 18;
            final short = constraints.maxHeight < 205;
            Widget results;
            if (isLocal) {
              results = _emptyState(p, '这是本机 ID', '请输入另一台设备的 ID 或粘贴对方的连接票据。');
            } else if (blocked != null) {
              results = _emptyState(p, blocked, '请在「我的设备」中查看当前可用操作。');
            } else if (direct != null) {
              results = SingleChildScrollView(
                padding: const EdgeInsets.all(10),
                child: Material(
                  color: p.navActiveBg,
                  borderRadius: BorderRadius.circular(10),
                  child: InkWell(
                    key: const Key('quick_connect_direct_action'),
                    borderRadius: BorderRadius.circular(10),
                    onTap: _submitCurrent,
                    child: Padding(
                      padding: const EdgeInsets.all(14),
                      child: Row(
                        children: [
                          Icon(
                            Icons.bolt_rounded,
                            color: p.navActiveFg,
                            size: 20,
                          ),
                          const SizedBox(width: 8),
                          Expanded(
                            child: Text(
                              direct.label,
                              style: TextStyle(
                                color: p.navActiveFg,
                                fontWeight: FontWeight.w700,
                                fontSize: 14,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          Icon(
                            Icons.arrow_forward_rounded,
                            color: p.navActiveFg,
                            size: 18,
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              );
            } else if (sensitive) {
              results = _emptyState(p, '未识别连接信息', '请粘贴完整的分享内容，或输入 9 位设备 ID。');
            } else if (matches.isEmpty) {
              results = _emptyState(
                p,
                query.isEmpty ? '还没有可用设备' : '未找到匹配设备',
                '试试设备名、标签或 9 位 ID，也可以粘贴连接票据。',
              );
            } else {
              results = ListView.builder(
                controller: _resultsScroll,
                padding: EdgeInsets.zero,
                itemExtent: extent,
                shrinkWrap: true,
                itemCount: matches.length,
                itemBuilder: (context, index) => _resultRow(
                  p,
                  matches[index],
                  active: index == _selectedIndex,
                  narrow: narrow,
                ),
              );
            }

            return Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: EdgeInsets.fromLTRB(
                    14,
                    short ? 2 : 10,
                    8,
                    short ? 2 : 10,
                  ),
                  child: Row(
                    children: [
                      if (!narrow) ...[
                        Icon(
                          Icons.search_rounded,
                          color: p.navActiveFg,
                          size: 22,
                        ),
                        const SizedBox(width: 10),
                      ],
                      Expanded(
                        child: Focus(
                          canRequestFocus: false,
                          onKeyEvent: (_, event) => _handleKey(event, extent),
                          child: TextField(
                            key: const Key('quick_connect_search_field'),
                            controller: _queryController,
                            focusNode: _inputFocusNode,
                            autofocus: true,
                            textInputAction: TextInputAction.done,
                            autocorrect: false,
                            enableSuggestions: false,
                            obscureText: sensitive,
                            onChanged: _onQueryChanged,
                            onEditingComplete: () {},
                            onSubmitted: (_) => _submitCurrent(),
                            style: TextStyle(
                              color: p.textPrimary,
                              fontSize: 14.5,
                            ),
                            decoration: InputDecoration(
                              isDense: true,
                              filled: true,
                              fillColor: p.cardSubtleBg,
                              hintText: narrow
                                  ? '设备名、ID 或票据'
                                  : '搜索设备名、标签、9 位 ID 或粘贴连接票据',
                              hintMaxLines: 1,
                              contentPadding: const EdgeInsets.symmetric(
                                horizontal: 12,
                                vertical: 13,
                              ),
                              suffixIcon: query.isEmpty
                                  ? null
                                  : IconButton(
                                      tooltip: '清空',
                                      onPressed: () {
                                        _queryController.clear();
                                        _onQueryChanged('');
                                        _inputFocusNode.requestFocus();
                                      },
                                      icon: const Icon(
                                        Icons.cancel_outlined,
                                        size: 18,
                                      ),
                                    ),
                            ),
                          ),
                        ),
                      ),
                      IconButton(
                        tooltip: '关闭',
                        onPressed: () => Navigator.of(context).pop(),
                        icon: const Icon(Icons.close_rounded, size: 20),
                      ),
                    ],
                  ),
                ),
                Divider(height: 1, color: p.border),
                Flexible(child: results),
                if (!short && !narrow) ...[
                  Divider(height: 1, color: p.border),
                  Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 16,
                      vertical: 10,
                    ),
                    child: Row(
                      children: [
                        Expanded(
                          child: Text(
                            matches.isNotEmpty
                                ? '↑ ↓  选择     Enter  连接     Esc  关闭'
                                : direct != null && !isLocal && blocked == null
                                ? 'Enter  连接     Esc  关闭'
                                : 'Esc  关闭',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: p.textSecondary,
                              fontSize: 12,
                            ),
                          ),
                        ),
                        if (matches.isNotEmpty)
                          Text(
                            _selectedIndex < 0
                                ? '请选择设备'
                                : '${_selectedIndex + 1} / ${matches.length}',
                            style: YqTheme.monoStyle(
                              color: p.textSecondary,
                              fontSize: 12,
                            ),
                          ),
                      ],
                    ),
                  ),
                ],
              ],
            );
          },
        ),
      ),
    );
  }
}
