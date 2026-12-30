import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// Only receives the sanitized events. The full device, session and network
/// snapshots are deliberately unavailable to the copy action.
class ConnectionTracePanel extends StatelessWidget {
  const ConnectionTracePanel({super.key, required this.trace});

  final YqConnectionTrace? trace;

  Future<void> _copy(BuildContext context, YqConnectionTrace record) async {
    late final String message;
    try {
      await Clipboard.setData(ClipboardData(text: record.report));
      message = '已复制本次连接记录';
    } on PlatformException {
      message = '复制失败，请检查剪贴板权限';
    }
    if (!context.mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final record = trace;
    if (record == null) {
      return Text(
        '最近一次连接 · 待确认',
        style: TextStyle(color: p.textSecondary, fontSize: 13),
      );
    }

    final shape = RoundedRectangleBorder(
      borderRadius: BorderRadius.circular(12),
      side: BorderSide(color: p.border),
    );
    return ExpansionTile(
      key: ValueKey(record.attemptId),
      shape: shape,
      collapsedShape: shape,
      tilePadding: const EdgeInsets.symmetric(horizontal: 14),
      childrenPadding: const EdgeInsets.fromLTRB(14, 0, 14, 12),
      title: Text(
        '最近一次连接',
        style: TextStyle(
          color: p.textPrimary,
          fontSize: 13.5,
          fontWeight: FontWeight.w700,
        ),
      ),
      subtitle: Text(
        record.summary,
        style: TextStyle(
          color: record.events.last.stage == 'failed'
              ? p.errorFg
              : p.textSecondary,
          fontSize: 13,
        ),
      ),
      expandedCrossAxisAlignment: CrossAxisAlignment.start,
      // Avoid creating up to 64 rows on each snapshot while collapsed.
      children: [Builder(builder: (context) => _details(context, record))],
    );
  }

  Widget _details(BuildContext context, YqConnectionTrace record) {
    final p = YqTheme.paletteOf(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Divider(color: p.border),
        Wrap(
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 12,
          children: [
            Text(
              '#${record.attemptId}',
              style: YqTheme.monoStyle(color: p.textPrimary, fontSize: 13),
            ),
            TextButton.icon(
              key: const Key('copy_connection_trace'),
              onPressed: () => _copy(context, record),
              icon: const Icon(Icons.copy_rounded, size: 15),
              label: const Text('复制记录'),
            ),
          ],
        ),
        Text(
          '仅在本机记录。时间从发起连接算起，包含等待授权和重连。',
          style: TextStyle(color: p.textSecondary, fontSize: 12),
        ),
        const SizedBox(height: 8),
        for (final event in record.events)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 4),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                SizedBox(
                  width: 76,
                  child: Text(
                    '${event.elapsedMs} ms',
                    style: YqTheme.monoStyle(
                      color: p.textSecondary,
                      fontSize: 12,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    event.description,
                    style: TextStyle(
                      color: event.reason == null ? p.textPrimary : p.warnFg,
                      fontSize: 13,
                    ),
                  ),
                ),
              ],
            ),
          ),
      ],
    );
  }
}
