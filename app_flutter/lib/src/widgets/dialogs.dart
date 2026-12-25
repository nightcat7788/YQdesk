import 'package:material_ui/material_ui.dart';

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
