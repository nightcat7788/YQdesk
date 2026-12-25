import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// UU-style animated multi-stage connection transition overlay:
/// `节点寻址 -> QUIC 端到端握手 -> 身份鉴权 -> 硬解管线就绪`.
///
/// Uses finite stage transitions and pulse animations so both live sessions and
/// `pumpAndSettle()` widget tests remain deterministic and responsive.
class YqConnectTransitionOverlay extends StatefulWidget {
  const YqConnectTransitionOverlay({
    super.key,
    required this.session,
    required this.onCancel,
  });

  final YqSessionState session;
  final VoidCallback onCancel;

  @override
  State<YqConnectTransitionOverlay> createState() =>
      _YqConnectTransitionOverlayState();
}

class _YqConnectTransitionOverlayState
    extends State<YqConnectTransitionOverlay> {
  static const List<({String title, String subtitle, IconData icon})> _stages =
      [
        (
          title: '节点寻址',
          subtitle: '探测直连路由与最近加速中继',
          icon: Icons.radar_rounded,
        ),
        (
          title: 'QUIC 端到端握手',
          subtitle: '建立低延迟加密多路复用通道',
          icon: Icons.bolt_rounded,
        ),
        (
          title: '身份鉴权',
          subtitle: '校验设备指纹与访问权限',
          icon: Icons.verified_user_rounded,
        ),
        (
          title: '硬解管线就绪',
          subtitle: '初始化 DXGI 零拷贝视频表面',
          icon: Icons.monitor_heart_rounded,
        ),
      ];

  int _activeStage = 0;
  Timer? _stageTimer;

  @override
  void initState() {
    super.initState();
    _syncStageFromNotice(widget.session.notice);
    _stageTimer = Timer.periodic(const Duration(milliseconds: 520), (_) {
      if (!mounted) return;
      if (_activeStage < _stages.length - 1) {
        setState(() => _activeStage++);
      } else {
        _stageTimer?.cancel();
      }
    });
  }

  @override
  void didUpdateWidget(covariant YqConnectTransitionOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.notice != widget.session.notice) {
      _syncStageFromNotice(widget.session.notice);
    }
  }

  void _syncStageFromNotice(String notice) {
    final lower = notice.toLowerCase();
    var targetStage = _activeStage;
    if (lower.contains('硬解') ||
        lower.contains('管线') ||
        lower.contains('渲染') ||
        lower.contains('video')) {
      targetStage = 3;
    } else if (lower.contains('鉴权') ||
        lower.contains('验证') ||
        lower.contains('授权') ||
        lower.contains('auth')) {
      targetStage = 2;
    } else if (lower.contains('quic') ||
        lower.contains('握手') ||
        lower.contains('handshake')) {
      targetStage = 1;
    }
    if (targetStage > _activeStage) {
      setState(() => _activeStage = targetStage);
    }
  }

  @override
  void dispose() {
    _stageTimer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final peerLabel = session.peerLabel.isNotEmpty ? session.peerLabel : '伙伴设备';
    final stage = _stages[_activeStage];

    return ColoredBox(
      key: const Key('connect_transition_overlay'),
      color: const Color(0xDF050914),
      child: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(16),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 420),
              child: Container(
                padding: const EdgeInsets.all(24),
                decoration: BoxDecoration(
                  gradient: const LinearGradient(
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight,
                    colors: [Color(0xFF10192D), Color(0xFF0A101E)],
                  ),
                  borderRadius: BorderRadius.circular(20),
                  border: Border.all(
                    color: const Color(0xFF2D4B8E),
                    width: 1.3,
                  ),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x553370FF),
                      blurRadius: 28,
                      spreadRadius: -4,
                    ),
                  ],
                ),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    TweenAnimationBuilder<double>(
                      key: ValueKey<int>(_activeStage),
                      tween: Tween<double>(begin: 0.86, end: 1.0),
                      duration: const Duration(milliseconds: 360),
                      curve: Curves.easeOutBack,
                      builder: (context, scale, child) {
                        return Transform.scale(scale: scale, child: child);
                      },
                      child: Container(
                        width: 72,
                        height: 72,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: const Color(0x283370FF),
                          border: Border.all(
                            color: const Color(0xFF5B93FF),
                            width: 2,
                          ),
                          boxShadow: const [
                            BoxShadow(
                              color: Color(0x443370FF),
                              blurRadius: 18,
                            ),
                          ],
                        ),
                        child: Icon(
                          stage.icon,
                          size: 32,
                          color: const Color(0xFF93C5FD),
                        ),
                      ),
                    ),
                    const SizedBox(height: 18),
                    Text(
                      '正在连接 $peerLabel',
                      textAlign: TextAlign.center,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: Colors.white,
                        fontSize: 17,
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      session.notice.isNotEmpty
                          ? session.notice
                          : '${stage.title} · ${stage.subtitle}',
                      textAlign: TextAlign.center,
                      style: const TextStyle(
                        color: Color(0xFF94A3B8),
                        fontSize: 13,
                        height: 1.4,
                      ),
                    ),
                    const SizedBox(height: 20),
                    _StageProgressTrack(activeStage: _activeStage),
                    const SizedBox(height: 20),
                    SizedBox(
                      width: double.infinity,
                      child: OutlinedButton.icon(
                        key: const Key('connect_cancel_button'),
                        style: OutlinedButton.styleFrom(
                          foregroundColor: Colors.white,
                          side: const BorderSide(color: Color(0xFF475569)),
                          padding: const EdgeInsets.symmetric(vertical: 12),
                        ),
                        onPressed: widget.onCancel,
                        icon: const Icon(Icons.close_rounded, size: 17),
                        label: const Text('取消连接'),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _StageProgressTrack extends StatelessWidget {
  const _StageProgressTrack({required this.activeStage});

  final int activeStage;

  static const List<String> _labels = [
    '节点寻址',
    'QUIC 端到端握手',
    '身份鉴权',
    '硬解管线就绪',
  ];

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: const Color(0xFF0C1425),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: const Color(0xFF1F2F4D)),
      ),
      child: Column(
        children: [
          for (var i = 0; i < _labels.length; i++)
            Padding(
              padding: EdgeInsets.only(bottom: i == _labels.length - 1 ? 0 : 8),
              child: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 220),
                    width: 20,
                    height: 20,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: i < activeStage
                          ? const Color(0xFF16A34A)
                          : (i == activeStage
                                ? const Color(0xFF3370FF)
                                : const Color(0xFF1E293B)),
                      border: Border.all(
                        color: i <= activeStage
                            ? const Color(0xFF60A5FA)
                            : const Color(0xFF334155),
                      ),
                    ),
                    child: Icon(
                      i < activeStage
                          ? Icons.check_rounded
                          : (i == activeStage
                                ? Icons.sync_rounded
                                : Icons.circle),
                      size: i < activeStage ? 13 : (i == activeStage ? 12 : 6),
                      color: Colors.white,
                    ),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      _labels[i],
                      style: TextStyle(
                        color: i <= activeStage
                            ? Colors.white
                            : const Color(0xFF64748B),
                        fontSize: 12.5,
                        fontWeight: i == activeStage
                            ? FontWeight.w700
                            : FontWeight.w500,
                      ),
                    ),
                  ),
                  Text(
                    i < activeStage
                        ? '已完成'
                        : (i == activeStage ? '进行中' : '待执行'),
                    style: TextStyle(
                      color: i < activeStage
                          ? const Color(0xFF4ADE80)
                          : (i == activeStage
                                ? const Color(0xFF60A5FA)
                                : const Color(0xFF475569)),
                      fontSize: 11.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
            ),
        ],
      ),
    );
  }
}
