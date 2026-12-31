import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

typedef DisplayTarget = ({
  YqVirtualDisplayMode mode,
  int width,
  int height,
  int refreshHz,
});

enum DisplayRequestStatus { waiting, observed, timedOut }

typedef DisplayRequest = ({
  DisplayTarget target,
  int afterSeq,
  DisplayRequestStatus status,
});

extension DisplayObservation on YqSessionState {
  // Never apply an old screen's dimensions or diagnostic to a different one.
  YqDisplayReport? get currentDisplayReport {
    final report = displayReport;
    if (phase != YqSessionPhase.connected ||
        report.seq == 0 ||
        report.displayId == null) {
      return null;
    }
    final active = displays.where((d) => d.active).firstOrNull;
    return active == null || active.idLabel == report.displayId.toString()
        ? report
        : null;
  }

  (int, int)? get remoteDesktopSize {
    if (phase != YqSessionPhase.connected) return null;
    final report = currentDisplayReport;
    if (report != null && report.width > 0 && report.height > 0) {
      return (report.width, report.height);
    }
    final active = displays.where((d) => d.active).firstOrNull;
    if (active == null || active.width <= 0 || active.height <= 0) return null;
    return (active.width, active.height);
  }

  bool get hasCurrentVideo =>
      phase == YqSessionPhase.connected &&
      frameSeq > 0 &&
      width > 0 &&
      height > 0;

  String get currentVideoSize => hasCurrentVideo ? '$width × $height' : '等待画面';
}

/// A report is an observation, never an acknowledgement of a particular
/// request. Keep it separate from the size of the actual decoded picture.
class DisplayReadout extends StatelessWidget {
  const DisplayReadout({
    super.key,
    required this.session,
    required this.request,
    this.onMonitor,
    this.dark = false,
  });

  final YqSessionState session;
  final DisplayRequest? request;
  final VoidCallback? onMonitor;
  final bool dark;

  @override
  Widget build(BuildContext context) {
    final p = dark ? YqPalette.dark : YqTheme.paletteOf(context);
    final report = session.currentDisplayReport;
    final size = session.remoteDesktopSize;
    final target = request?.target;
    final waiting = request?.status == DisplayRequestStatus.waiting;
    final stale = request != null && (report?.seq ?? 0) <= request!.afterSeq;
    final requested = target == null
        ? '—'
        : target.mode == YqVirtualDisplayMode.off
        ? '恢复原屏'
        : '${target.width} × ${target.height}';
    final hint = switch (request?.status) {
      DisplayRequestStatus.timedOut => '暂未确认远端尺寸，可重新选择或仅调整本地缩放。',
      DisplayRequestStatus.waiting => '等待远端回报',
      _ => null,
    };
    Widget row(String key, String label, String value) => Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Wrap(
        alignment: WrapAlignment.spaceBetween,
        spacing: 8,
        children: [
          Text(label, style: TextStyle(color: p.textSecondary)),
          Text(
            value,
            key: Key('session_size_$key'),
            style: TextStyle(color: p.textPrimary, fontWeight: FontWeight.w600),
          ),
        ],
      ),
    );

    return Container(
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(9),
      ),
      padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 12),
      child: DefaultTextStyle.merge(
        style: TextStyle(color: p.textSecondary, fontSize: 12.5, height: 1.35),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            row('requested', '本次请求', requested),
            row(
              'desktop',
              '远端桌面${stale && size != null ? ' · 上次回报' : ''}',
              size == null ? '待确认' : '${size.$1} × ${size.$2}',
            ),
            row('video', '当前画面', session.currentVideoSize),
            if (onMonitor != null &&
                session.hasCurrentVideo &&
                size != null &&
                size != (session.width, session.height))
              Align(
                alignment: Alignment.centerLeft,
                child: TextButton.icon(
                  key: const Key('session_size_monitor'),
                  onPressed: onMonitor,
                  icon: const Icon(Icons.insights_rounded, size: 16),
                  label: const Text('查看会话监控'),
                ),
              ),
            if (hint != null)
              Padding(
                padding: const EdgeInsets.only(top: 4),
                child: Text(
                  hint,
                  style: TextStyle(color: waiting ? p.navActiveFg : p.warnFg),
                ),
              ),
            if (!stale && report != null && report.message.trim().isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 4),
                child: Text(report.message.trim()),
              ),
          ],
        ),
      ),
    );
  }
}
