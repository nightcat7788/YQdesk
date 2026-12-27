import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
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
            child: Icon(Icons.shield_outlined, color: p.infoBorder, size: 20),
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
          onPressed: () => widget.onDecision('reject', false),
          child: const Text('拒绝'),
        ),
        OutlinedButton(
          onPressed: () => widget.onDecision('view', _trustDevice),
          child: const Text('仅允许观看'),
        ),
        FilledButton(
          onPressed: () => widget.onDecision('control', _trustDevice),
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
              color: p.errorBorder,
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
            backgroundColor: p.errorBorder,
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
            backgroundColor: p.errorBorder,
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
              color: p.infoBorder,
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
            style: TextButton.styleFrom(foregroundColor: p.errorBorder),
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
      text: st.serverUrl.trim().isNotEmpty
          ? st.serverUrl
          : kYqBuiltinServerUrl,
    );
    _regCodeController = TextEditingController(text: st.registrationCode);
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

    final uri = Uri.tryParse(serverUrl);
    final validUrl =
        uri != null &&
        (uri.scheme == 'http' || uri.scheme == 'https') &&
        uri.host.isNotEmpty;
    if (!validUrl) {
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
                onChanged: (_) => _clearError(),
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
    this.onDirectConnect,
  });

  final YqDeviceItem device;
  final YqCommandResult Function(String code, String permission) onConnect;
  final bool lanMode;
  final bool headlessTerminal;
  final bool headlessFiles;
  final VoidCallback? onDirectConnect;

  @override
  State<YqPasswordConnectDialog> createState() =>
      _YqPasswordConnectDialogState();
}

class _YqPasswordConnectDialogState extends State<YqPasswordConnectDialog> {
  final TextEditingController _codeController = TextEditingController();
  String _permission = 'control';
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
    final res = widget.onConnect(
      code,
      forceControl ? 'control' : _permission,
    );
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _errorMessage = res.message.isNotEmpty ? res.message : '发起密码连接失败';
      });
    }
  }

  void _handleDirectConnect() {
    final cb = widget.onDirectConnect;
    if (cb == null) return;
    Navigator.of(context).pop();
    cb();
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final label = widget.device.name.isNotEmpty
        ? widget.device.name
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
              if (widget.onDirectConnect != null) ...[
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
              if (!widget.headlessTerminal && !widget.headlessFiles) ...[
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
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final slot = switch (tag.trim()) {
      '家里' => 0,
      '公司' => 1,
      '服务器' => 2,
      '客户' => 3,
      '开发机' => 4,
      _ => _stableHash(tag) % 6,
    };

    if (isDark) {
      return switch (slot) {
        0 => const YqTagColorSpec(
          bg: Color(0xFF0A2118),
          border: Color(0xFF10B981),
          fg: Color(0xFF6EE7B7),
        ),
        1 => const YqTagColorSpec(
          bg: Color(0xFF2B190E),
          border: Color(0xFFEA580C),
          fg: Color(0xFFFDBA74),
        ),
        2 => const YqTagColorSpec(
          bg: Color(0xFF22242A),
          border: Color(0xFF71717A),
          fg: Color(0xFFE4E4E7),
        ),
        3 => const YqTagColorSpec(
          bg: Color(0xFF2E220B),
          border: Color(0xFFF59E0B),
          fg: Color(0xFFFDE68A),
        ),
        4 => const YqTagColorSpec(
          bg: Color(0xFF0C261F),
          border: Color(0xFF14B8A6),
          fg: Color(0xFF5EEAD4),
        ),
        _ => const YqTagColorSpec(
          bg: Color(0xFF33131C),
          border: Color(0xFFF43F5E),
          fg: Color(0xFFFDA4AF),
        ),
      };
    }

    return switch (slot) {
      0 => const YqTagColorSpec(
        bg: Color(0xFFECFDF5),
        border: Color(0xFF6EE7B7),
        fg: Color(0xFF047857),
      ),
      1 => const YqTagColorSpec(
        bg: Color(0xFFFFF3EB),
        border: Color(0xFFFB923C),
        fg: Color(0xFFC2410C),
      ),
      2 => const YqTagColorSpec(
        bg: Color(0xFFF4F3EF),
        border: Color(0xFFA1A1AA),
        fg: Color(0xFF3F3F46),
      ),
      3 => const YqTagColorSpec(
        bg: Color(0xFFFFFBEB),
        border: Color(0xFFFCD34D),
        fg: Color(0xFFB45309),
      ),
      4 => const YqTagColorSpec(
        bg: Color(0xFFF0FDFA),
        border: Color(0xFF5EEAD4),
        fg: Color(0xFF0F766E),
      ),
      _ => const YqTagColorSpec(
        bg: Color(0xFFFFF1F2),
        border: Color(0xFFFDA4AF),
        fg: Color(0xFFBE123C),
      ),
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
  const YqDeviceTagCapsule({
    super.key,
    required this.tag,
    this.onRemove,
  });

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

  static const List<String> builtinPresets = [
    '家里',
    '公司',
    '服务器',
    '客户',
    '开发机',
  ];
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
            child: Icon(Icons.sell_outlined, color: p.infoBorder, size: 18),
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
    this.gnbIp = '',
  });

  final String id;
  final String target;
  final String title;
  final String subtitle;
  final String sourceLabel;
  final String platform;
  final bool online;
  final String searchBlob;
  final String gnbIp;
}

/// Spotlight-style `Ctrl+K` quick-connect command palette for fuzzy searching
/// bound devices, LAN beacons, recent peers, or dispatching a 9-digit ID /
/// `YQ1.` ticket straight into a remote session.
class YqQuickConnectDialog extends StatefulWidget {
  const YqQuickConnectDialog({
    super.key,
    required this.bridge,
  });

  final YqFfiBridge bridge;

  @override
  State<YqQuickConnectDialog> createState() => _YqQuickConnectDialogState();
}

class _YqQuickConnectDialogState extends State<YqQuickConnectDialog> {
  final TextEditingController _queryController = TextEditingController();
  final FocusNode _inputFocusNode = FocusNode();
  int _selectedIndex = 0;
  ({String target, String code, String label})? _directTarget;

  @override
  void dispose() {
    _queryController.dispose();
    _inputFocusNode.dispose();
    super.dispose();
  }

  void _onQueryChanged(String raw) {
    final nextDirect = _resolveDirectTarget(raw);
    setState(() {
      _selectedIndex = 0;
      _directTarget = nextDirect;
    });
  }

  List<_QuickConnectEntry> _buildEntries(YqState state) {
    final entries = <_QuickConnectEntry>[];
    final seenIds = <String>{};
    final selfCompact = state.deviceId.replaceAll(RegExp(r'\s+'), '');

    String normKey(String raw) => raw.replaceAll(RegExp(r'\s+'), '').toLowerCase();

    for (final d in state.devices) {
      final compact = normKey(d.id);
      if (compact.isEmpty || compact == 'local') continue;
      if (d.isSelf || (selfCompact.isNotEmpty && compact == selfCompact)) {
        continue;
      }
      if (!seenIds.add(compact)) continue;
      final displayId = d.isLan && d.id.startsWith('lan:') && d.lanIp.isNotEmpty
          ? d.lanIp
          : formatGroupedDeviceId(d.id);
      entries.add(
        _QuickConnectEntry(
          id: d.id,
          target: d.effectiveTarget,
          title: d.name.isNotEmpty ? d.name : displayId,
          subtitle: displayId,
          sourceLabel: d.isLan ? '局域网' : '我的设备',
          platform: d.platform,
          online: d.online,
          gnbIp: d.gnbIp,
          searchBlob: [
            d.name,
            d.alias,
            d.hostname,
            d.id,
            displayId,
            d.lanAddr,
            d.gnbIp,
            d.platform,
            ...d.tags,
          ].join(' ').toLowerCase(),
        ),
      );
    }

    for (final lan in state.lanDevices) {
      final compactId = normKey(lan.id);
      final compactShort = normKey(lan.shortId);
      if (compactId.isEmpty) continue;
      if (seenIds.contains(compactId) ||
          (compactShort.isNotEmpty && seenIds.contains(compactShort))) {
        continue;
      }
      seenIds.add(compactId);
      if (compactShort.isNotEmpty) seenIds.add(compactShort);
      final sub = lan.displayIp.isNotEmpty
          ? lan.displayIp
          : (lan.shortId.isNotEmpty
                ? formatGroupedDeviceId(lan.shortId)
                : lan.lanAddr);
      entries.add(
        _QuickConnectEntry(
          id: lan.id,
          target: lan.id,
          title: lan.name.isNotEmpty ? lan.name : sub,
          subtitle: sub,
          sourceLabel: '局域网',
          platform: lan.platform,
          online: true,
          gnbIp: lan.gnbIp,
          searchBlob: [
            lan.name,
            lan.id,
            lan.shortId,
            lan.lanAddr,
            lan.displayIp,
            lan.gnbIp,
            lan.platform,
          ].join(' ').toLowerCase(),
        ),
      );
    }

    for (final rec in state.recentDevices) {
      final compact = normKey(rec.id);
      if (compact.isEmpty || !seenIds.add(compact)) continue;
      entries.add(
        _QuickConnectEntry(
          id: rec.id,
          target: rec.id,
          title: rec.name.isNotEmpty ? rec.name : rec.displayId,
          subtitle: rec.displayId.isNotEmpty
              ? rec.displayId
              : formatGroupedDeviceId(rec.id),
          sourceLabel: '最近连接',
          platform: rec.platform,
          online: rec.online,
          searchBlob: [
            rec.name,
            rec.id,
            rec.displayId,
            rec.platform,
          ].join(' ').toLowerCase(),
        ),
      );
    }

    entries.sort((a, b) {
      if (a.online != b.online) return a.online ? -1 : 1;
      return a.title.toLowerCase().compareTo(b.title.toLowerCase());
    });
    return entries;
  }

  ({String target, String code, String label})? _resolveDirectTarget(
    String raw,
  ) {
    final trimmed = raw.trim();
    if (trimmed.isEmpty) return null;

    if (trimmed.startsWith('YQ1.') || trimmed.startsWith('yq1://')) {
      final parsed = widget.bridge.parseShareText(trimmed);
      if (parsed.ok && parsed.id != null && parsed.id!.isNotEmpty) {
        return (
          target: parsed.id!,
          code: parsed.code ?? '',
          label: '直连票据 ${formatGroupedDeviceId(parsed.id!)}',
        );
      }
      return (target: trimmed, code: '', label: '使用直连票据发起连接');
    }

    final compactDigits = trimmed.replaceAll(RegExp(r'[\s\-]+'), '');
    if (RegExp(r'^\d{9}$').hasMatch(compactDigits)) {
      return (
        target: compactDigits,
        code: '',
        label: '直连设备 ${formatGroupedDeviceId(compactDigits)}',
      );
    }

    final looksStructured =
        trimmed.length >= 10 &&
        (trimmed.contains('\n') ||
            trimmed.contains('验证码') ||
            trimmed.contains('密码') ||
            trimmed.contains('code=') ||
            trimmed.contains('：') ||
            trimmed.contains(':'));
    if (looksStructured) {
      final parsed = widget.bridge.parseShareText(trimmed);
      if (parsed.ok && parsed.id != null && parsed.id!.isNotEmpty) {
        return (
          target: parsed.id!,
          code: parsed.code ?? '',
          label: '智能解析并直连 ${formatGroupedDeviceId(parsed.id!)}',
        );
      }
    }
    return null;
  }

  List<_QuickConnectEntry> _filterEntries(
    List<_QuickConnectEntry> all,
    String query,
  ) {
    final trimmed = query.trim().toLowerCase();
    if (trimmed.isEmpty) return all;
    final compactQuery = trimmed.replaceAll(RegExp(r'[\s\-]+'), '');
    return all
        .where((e) {
          if (e.searchBlob.contains(trimmed)) return true;
          final compactBlob = e.searchBlob.replaceAll(RegExp(r'[\s\-]+'), '');
          return compactQuery.isNotEmpty && compactBlob.contains(compactQuery);
        })
        .toList(growable: false);
  }

  void _dispatchConnect({required String target, String code = ''}) {
    final res = widget.bridge.connect(
      target: target,
      code: code,
      permission: 'control',
    );
    if (mounted) {
      Navigator.of(context).pop(res);
    }
  }

  void _submitCurrent(
    List<_QuickConnectEntry> filtered,
    ({String target, String code, String label})? direct,
  ) {
    if (filtered.isNotEmpty) {
      final idx = _selectedIndex.clamp(0, filtered.length - 1);
      _dispatchConnect(target: filtered[idx].target);
      return;
    }
    if (direct != null) {
      _dispatchConnect(target: direct.target, code: direct.code);
    }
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

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final specular = YqTheme.glassSpecularHighlight(isDark);
    final allEntries = _buildEntries(widget.bridge.state);
    final query = _queryController.text;
    final filtered = _filterEntries(allEntries, query);
    final direct = _directTarget;
    final clampedIndex = filtered.isEmpty
        ? 0
        : _selectedIndex.clamp(0, filtered.length - 1);

    return Dialog(
      key: const Key('quick_connect_palette_dialog'),
      backgroundColor: Colors.transparent,
      insetPadding: const EdgeInsets.symmetric(horizontal: 20, vertical: 24),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 540, maxHeight: 500),
        child: Container(
          decoration: BoxDecoration(
            color: p.cardBg,
            gradient: YqTheme.glassCardGradient(isDark),
            borderRadius: BorderRadius.circular(18),
            border: Border.all(color: p.borderStrong, width: 1.0),
            boxShadow: [
              BoxShadow(
                color: p.cardShadow,
                blurRadius: 28,
                offset: const Offset(0, 14),
              ),
            ],
          ),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(18),
            child: Stack(
              children: [
                Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Padding(
                      padding: const EdgeInsets.fromLTRB(16, 14, 14, 12),
                      child: Row(
                        children: [
                          Container(
                            width: 30,
                            height: 30,
                            decoration: BoxDecoration(
                              color: p.navActiveBg,
                              borderRadius: BorderRadius.circular(8),
                              border: Border.all(
                                color: p.navActiveBorder.withAlpha(150),
                              ),
                            ),
                            child: Icon(
                              Icons.bolt_rounded,
                              size: 17,
                              color: p.navActiveFg,
                            ),
                          ),
                          const SizedBox(width: 10),
                          Expanded(
                            child: TextField(
                              key: const Key('quick_connect_search_field'),
                              controller: _queryController,
                              focusNode: _inputFocusNode,
                              autofocus: true,
                              onChanged: _onQueryChanged,
                              onSubmitted: (_) =>
                                  _submitCurrent(filtered, direct),
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 14.5,
                                fontWeight: FontWeight.w600,
                              ),
                              decoration: InputDecoration(
                                isDense: true,
                                filled: true,
                                fillColor: p.cardSubtleBg,
                                hintText: '搜索设备名、9 位 ID 或粘贴 YQ1. 票据直连…',
                                contentPadding: const EdgeInsets.symmetric(
                                  horizontal: 12,
                                  vertical: 10,
                                ),
                                suffixIcon: query.isNotEmpty
                                    ? IconButton(
                                        tooltip: '清空',
                                        onPressed: () {
                                          _queryController.clear();
                                          _onQueryChanged('');
                                        },
                                        icon: const Icon(
                                          Icons.close_rounded,
                                          size: 16,
                                        ),
                                      )
                                    : null,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 4,
                            ),
                            decoration: BoxDecoration(
                              color: p.cardSubtleBg,
                              borderRadius: BorderRadius.circular(6),
                              border: Border.all(color: p.border),
                            ),
                            child: Text(
                              'ESC',
                              style: YqTheme.monoStyle(
                                color: p.textMuted,
                                fontSize: 10.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                    Divider(height: 1, color: p.border),
                    if (direct != null) ...[
                      Padding(
                        padding: const EdgeInsets.fromLTRB(12, 10, 12, 6),
                        child: Material(
                          color: p.navActiveBg,
                          borderRadius: BorderRadius.circular(11),
                          child: InkWell(
                            key: const Key('quick_connect_direct_action'),
                            borderRadius: BorderRadius.circular(11),
                            onTap: () => _dispatchConnect(
                              target: direct.target,
                              code: direct.code,
                            ),
                            child: Container(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 12,
                                vertical: 10,
                              ),
                              decoration: BoxDecoration(
                                borderRadius: BorderRadius.circular(11),
                                border: Border.all(
                                  color: p.navActiveBorder.withAlpha(170),
                                ),
                              ),
                              child: Row(
                                children: [
                                  const Icon(
                                    Icons.rocket_launch_rounded,
                                    size: 17,
                                    color: YqTheme.primary,
                                  ),
                                  const SizedBox(width: 10),
                                  Expanded(
                                    child: Text(
                                      direct.label,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        color: p.navActiveFg,
                                        fontSize: 13.2,
                                        fontWeight: FontWeight.w700,
                                      ),
                                    ),
                                  ),
                                  Text(
                                    'Enter 直连',
                                    style: YqTheme.monoStyle(
                                      color: p.navActiveFg,
                                      fontSize: 11,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                    ],
                    Flexible(
                      child: filtered.isEmpty
                          ? Padding(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 20,
                                vertical: 28,
                              ),
                              child: Column(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.search_off_rounded,
                                    size: 26,
                                    color: p.textMuted,
                                  ),
                                  const SizedBox(height: 8),
                                  Text(
                                    direct != null
                                        ? '按 Enter 立即直连上方识别到的目标'
                                        : '未找到匹配设备，可直接输入 9 位设备 ID 或 YQ1. 票据',
                                    textAlign: TextAlign.center,
                                    style: TextStyle(
                                      color: p.textSecondary,
                                      fontSize: 12.8,
                                    ),
                                  ),
                                ],
                              ),
                            )
                          : ListView.separated(
                              shrinkWrap: true,
                              padding: const EdgeInsets.fromLTRB(
                                12,
                                8,
                                12,
                                10,
                              ),
                              itemCount: filtered.length,
                              separatorBuilder: (_, _) =>
                                  const SizedBox(height: 5),
                              itemBuilder: (context, index) {
                                final item = filtered[index];
                                final active = index == clampedIndex;
                                return Material(
                                  color: active
                                      ? p.navActiveBg
                                      : p.cardSubtleBg,
                                  borderRadius: BorderRadius.circular(11),
                                  child: InkWell(
                                    key: Key('quick_connect_item_${item.id}'),
                                    borderRadius: BorderRadius.circular(11),
                                    onTap: () => _dispatchConnect(
                                      target: item.target,
                                    ),
                                    child: Container(
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 12,
                                        vertical: 9.5,
                                      ),
                                      decoration: BoxDecoration(
                                        borderRadius: BorderRadius.circular(11),
                                        border: Border.all(
                                          color: active
                                              ? p.navActiveBorder.withAlpha(150)
                                              : p.border,
                                        ),
                                      ),
                                      child: Row(
                                        children: [
                                          Stack(
                                            clipBehavior: Clip.none,
                                            children: [
                                              Container(
                                                width: 34,
                                                height: 34,
                                                decoration: BoxDecoration(
                                                  color: p.cardBg,
                                                  borderRadius:
                                                      BorderRadius.circular(9),
                                                  border: Border.all(
                                                    color: p.border,
                                                  ),
                                                ),
                                                child: Icon(
                                                  _platformIcon(item.platform),
                                                  size: 17,
                                                  color: item.online
                                                      ? p.navActiveFg
                                                      : p.textMuted,
                                                ),
                                              ),
                                              Positioned(
                                                right: -2,
                                                bottom: -2,
                                                child: Container(
                                                  width: 9,
                                                  height: 9,
                                                  decoration: BoxDecoration(
                                                    shape: BoxShape.circle,
                                                    color: item.online
                                                        ? YqTheme.emerald
                                                        : p.borderStrong,
                                                    border: Border.all(
                                                      color: p.cardBg,
                                                      width: 1.5,
                                                    ),
                                                  ),
                                                ),
                                              ),
                                            ],
                                          ),
                                          const SizedBox(width: 10),
                                          Expanded(
                                            child: Column(
                                              crossAxisAlignment:
                                                  CrossAxisAlignment.start,
                                              children: [
                                                Row(
                                                  children: [
                                                    Flexible(
                                                      child: Text(
                                                        item.title,
                                                        maxLines: 1,
                                                        overflow: TextOverflow
                                                            .ellipsis,
                                                        style: TextStyle(
                                                          color: p.textPrimary,
                                                          fontSize: 13.5,
                                                          fontWeight:
                                                              FontWeight.w700,
                                                        ),
                                                      ),
                                                    ),
                                                    const SizedBox(width: 6),
                                                    Container(
                                                      padding:
                                                          const EdgeInsets.symmetric(
                                                            horizontal: 6,
                                                            vertical: 1.5,
                                                          ),
                                                      decoration: BoxDecoration(
                                                        color: p.cardBg,
                                                        borderRadius:
                                                            BorderRadius.circular(
                                                              999,
                                                            ),
                                                        border: Border.all(
                                                          color: p.border,
                                                        ),
                                                      ),
                                                      child: Text(
                                                        item.sourceLabel,
                                                        style: TextStyle(
                                                          color:
                                                              p.textSecondary,
                                                          fontSize: 10,
                                                          fontWeight:
                                                              FontWeight.w600,
                                                        ),
                                                      ),
                                                    ),
                                                    if (item
                                                        .gnbIp
                                                        .isNotEmpty) ...[
                                                      const SizedBox(width: 5),
                                                      Container(
                                                        padding:
                                                            const EdgeInsets.symmetric(
                                                              horizontal: 6,
                                                              vertical: 1.5,
                                                            ),
                                                        decoration: BoxDecoration(
                                                          color: p.okBg,
                                                          borderRadius:
                                                              BorderRadius.circular(
                                                                999,
                                                              ),
                                                          border: Border.all(
                                                            color: p.okBorder
                                                                .withAlpha(170),
                                                          ),
                                                        ),
                                                        child: Text(
                                                          'GNB',
                                                          style:
                                                              YqTheme.monoStyle(
                                                                color: p.okFg,
                                                                fontSize: 9.8,
                                                                fontWeight:
                                                                    FontWeight
                                                                        .w700,
                                                              ),
                                                        ),
                                                      ),
                                                    ],
                                                  ],
                                                ),
                                                const SizedBox(height: 2),
                                                Text(
                                                  item.subtitle,
                                                  maxLines: 1,
                                                  overflow:
                                                      TextOverflow.ellipsis,
                                                  style: YqTheme.monoStyle(
                                                    color: p.textSecondary,
                                                    fontSize: 11.5,
                                                    fontWeight: FontWeight.w500,
                                                  ),
                                                ),
                                              ],
                                            ),
                                          ),
                                          const SizedBox(width: 8),
                                          Icon(
                                            Icons.arrow_forward_rounded,
                                            size: 16,
                                            color: active
                                                ? p.navActiveFg
                                                : p.textMuted,
                                          ),
                                        ],
                                      ),
                                    ),
                                  ),
                                );
                              },
                            ),
                    ),
                    Divider(height: 1, color: p.border),
                    Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 9,
                      ),
                      child: Row(
                        children: [
                          Icon(
                            Icons.keyboard_return_rounded,
                            size: 14,
                            color: p.textMuted,
                          ),
                          const SizedBox(width: 5),
                          Expanded(
                            child: Text(
                              '回车直连选中设备，或粘贴 9 位 ID / YQ1. 票据即刻发起远控',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textMuted,
                                fontSize: 11.5,
                              ),
                            ),
                          ),
                          TextButton(
                            onPressed: () => Navigator.of(context).pop(),
                            child: const Text('关闭'),
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
                Positioned(
                  top: 0,
                  left: 0,
                  right: 0,
                  child: IgnorePointer(
                    child: Container(
                      height: 1,
                      decoration: BoxDecoration(
                        gradient: LinearGradient(
                          colors: [
                            specular.withAlpha(0),
                            specular,
                            specular,
                            specular.withAlpha(0),
                          ],
                          stops: const [0.0, 0.08, 0.92, 1.0],
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
