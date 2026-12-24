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
              style: TextStyle(
                color: p.textPrimary,
                fontSize: 14,
                height: 1.5,
              ),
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
        OutlinedButton(
          onPressed: onTrust,
          child: const Text('信任新公钥并继续'),
        ),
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
  const YqDisconnectConfirmDialog({
    super.key,
    required this.peerLabel,
  });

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
