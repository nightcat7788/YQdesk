import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

const _blue = BoxDecoration(
  gradient: LinearGradient(colors: [YqTheme.primary, Color(0xFF256FE5)]),
);

String _title(YqControlledSession session) =>
    session.readOnly ? '本机被观看中' : '本机被控中';

String _summary(YqControlledSession session) =>
    session.readOnly ? '1 台设备正在观看本机画面' : '1 台设备正在控制这台电脑';

class ControlledSessionCard extends StatelessWidget {
  const ControlledSessionCard({
    super.key,
    required this.session,
    required this.onExpand,
  });

  final YqControlledSession session;
  final VoidCallback onExpand;

  @override
  Widget build(BuildContext context) {
    return Material(
      borderRadius: BorderRadius.circular(10),
      clipBehavior: Clip.antiAlias,
      child: Ink(
        decoration: _blue,
        child: InkWell(
          key: const Key('controlled_expand'),
          onTap: onExpand,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Row(
                  children: [
                    const Icon(
                      Icons.cast_connected_rounded,
                      size: 17,
                      color: Colors.white,
                    ),
                    const SizedBox(width: 7),
                    Expanded(
                      child: Text(
                        _title(session),
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 14,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                    const Icon(
                      Icons.open_in_full_rounded,
                      size: 15,
                      color: Colors.white,
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(
                  _summary(session),
                  style: const TextStyle(color: Colors.white, fontSize: 12),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// The host currently accepts one incoming desktop at a time. Its connection
/// and the desktop this client is controlling have separate disconnect paths.
class ControlledSessionScreen extends StatefulWidget {
  const ControlledSessionScreen({
    super.key,
    required this.session,
    required this.onCollapse,
    required this.onDisconnect,
  });

  final YqControlledSession session;
  final VoidCallback onCollapse;
  final VoidCallback onDisconnect;

  @override
  State<ControlledSessionScreen> createState() =>
      _ControlledSessionScreenState();
}

class _ControlledSessionScreenState extends State<ControlledSessionScreen> {
  late final Timer _timer;

  @override
  void initState() {
    super.initState();
    _timer = Timer.periodic(const Duration(seconds: 1), (_) => setState(() {}));
  }

  @override
  void dispose() {
    _timer.cancel();
    super.dispose();
  }

  String get _elapsed {
    final start = widget.session.startedAtMs;
    if (start <= 0) return '—';
    final ms = DateTime.now().millisecondsSinceEpoch - start;
    final time = Duration(milliseconds: ms < 0 ? 0 : ms);
    String two(int value) => value.toString().padLeft(2, '0');
    return '${two(time.inHours)}:${two(time.inMinutes % 60)}:${two(time.inSeconds % 60)}';
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final elapsed = _elapsed;
    final p = YqTheme.paletteOf(context);
    final compact = MediaQuery.sizeOf(context).width < 620;
    final gap = compact ? 16.0 : 32.0;
    final label = session.peerLabel.trim();
    final end = session.readOnly ? '断开观看' : '断开远控';
    final disconnect = OutlinedButton(
      key: const Key('controlled_disconnect'),
      onPressed: widget.onDisconnect,
      child: Text(end),
    );
    return Scaffold(
      key: const Key('controlled_session_screen'),
      backgroundColor: p.sidebarBg,
      body: SafeArea(
        child: ListView(
          padding: EdgeInsets.zero,
          children: [
            DecoratedBox(
              decoration: _blue,
              child: Stack(
                children: [
                  Positioned(
                    right: compact ? -30 : 115,
                    bottom: -22,
                    child: const Icon(
                      Icons.cast_connected_rounded,
                      size: 172,
                      color: Color(0x18FFFFFF),
                    ),
                  ),
                  Padding(
                    padding: EdgeInsets.fromLTRB(gap, 39, gap, 36),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Wrap(
                          spacing: 18,
                          runSpacing: 3,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: [
                            Text(
                              _title(session),
                              style: TextStyle(
                                color: Colors.white,
                                fontWeight: FontWeight.w800,
                                fontSize: compact ? 22 : 28,
                              ),
                            ),
                            Text(
                              elapsed,
                              key: const Key('controlled_elapsed'),
                              style: TextStyle(
                                color: Colors.white,
                                fontWeight: FontWeight.w600,
                                fontSize: compact ? 20 : 26,
                                fontFeatures: const [
                                  FontFeature.tabularFigures(),
                                ],
                              ),
                            ),
                          ],
                        ),
                        const SizedBox(height: 12),
                        Wrap(
                          alignment: WrapAlignment.spaceBetween,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          runSpacing: 14,
                          spacing: 16,
                          children: [
                            Text(
                              _summary(session),
                              style: const TextStyle(
                                color: Colors.white,
                                fontSize: 15,
                              ),
                            ),
                            FilledButton(
                              key: const Key('controlled_disconnect_all'),
                              onPressed: widget.onDisconnect,
                              style: FilledButton.styleFrom(
                                backgroundColor: Colors.white,
                                foregroundColor: YqTheme.primaryDark,
                              ),
                              child: const Text('断开所有远控'),
                            ),
                          ],
                        ),
                      ],
                    ),
                  ),
                  Positioned(
                    top: 2,
                    right: 4,
                    child: IconButton(
                      key: const Key('controlled_collapse'),
                      onPressed: widget.onCollapse,
                      tooltip: '收起到设备页',
                      icon: const Icon(
                        Icons.close_fullscreen_rounded,
                        color: Colors.white,
                        size: 19,
                      ),
                    ),
                  ),
                ],
              ),
            ),
            Padding(
              padding: EdgeInsets.fromLTRB(gap, 26, gap, 10),
              child: Text(
                session.sameAccount ? '本账号设备' : '已连接设备',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 14,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            Container(
              margin: EdgeInsets.symmetric(horizontal: gap),
              padding: const EdgeInsets.all(16),
              decoration: BoxDecoration(
                color: p.cardBg,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(12),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: [
                  Row(
                    children: [
                      DecoratedBox(
                        decoration: BoxDecoration(
                          color: p.infoBg,
                          borderRadius: BorderRadius.circular(10),
                        ),
                        child: Padding(
                          padding: const EdgeInsets.all(10),
                          child: Icon(
                            session.readOnly
                                ? Icons.visibility_outlined
                                : Icons.desktop_windows_rounded,
                            color: p.infoFg,
                            size: 24,
                          ),
                        ),
                      ),
                      const SizedBox(width: 14),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              label.isEmpty ? '远程设备' : label,
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 16,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            const SizedBox(height: 4),
                            Wrap(
                              spacing: 12,
                              runSpacing: 4,
                              children: [
                                Text(
                                  session.readOnly ? '仅观看' : '远程控制',
                                  style: TextStyle(
                                    color: p.infoFg,
                                    fontSize: 13,
                                  ),
                                ),
                                Text(
                                  '连接时长 $elapsed',
                                  style: TextStyle(
                                    color: p.textSecondary,
                                    fontSize: 13,
                                  ),
                                ),
                              ],
                            ),
                          ],
                        ),
                      ),
                      if (!compact) disconnect,
                    ],
                  ),
                  if (compact) ...[const SizedBox(height: 12), disconnect],
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
