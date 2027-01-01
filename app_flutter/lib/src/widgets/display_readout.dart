import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

typedef DisplayTarget = ({
  YqVirtualDisplayMode mode,
  int width,
  int height,
  int refreshHz,
});

enum DisplayRequestStatus {
  waiting,
  awaitingFrame,
  observed,
  timedOut,
  frameTimedOut,
}

enum DisplayFollowMode { off, pixels, text }

extension DisplayScale on YqDisplayInfo {
  double? get dpiScale => scalePermille >= 500 && scalePermille <= 5000
      ? scalePermille / 1000
      : null;
}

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
    final active = activeDisplay;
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
    final active = activeDisplay;
    if (active == null || active.width <= 0 || active.height <= 0) return null;
    return (active.width, active.height);
  }

  // A mode reply and the refreshed monitor list can arrive in either order.
  double? get remoteDpiScale {
    final active = displays.where((d) => d.active).singleOrNull;
    if (active == null || remoteDesktopSize != (active.width, active.height)) {
      return null;
    }
    return active.dpiScale;
  }

  bool get hasCurrentVideo =>
      phase == YqSessionPhase.connected &&
      frameSeq > 0 &&
      width > 0 &&
      height > 0;

  String get currentVideoSize => hasCurrentVideo ? '$width × $height' : '等待画面';
}

/// Manual requests only have an observation. Keep the remote size separate
/// from the actual decoded picture even for numbered follow requests.
class DisplayReadout extends StatelessWidget {
  const DisplayReadout({
    super.key,
    required this.session,
    required this.request,
    required this.localView,
    this.onMonitor,
    this.dark = false,
  });

  final YqSessionState session;
  final DisplayRequest? request;
  final String localView;
  final VoidCallback? onMonitor;
  final bool dark;

  @override
  Widget build(BuildContext context) {
    final p = dark ? YqPalette.dark : YqTheme.paletteOf(context);
    final report = session.currentDisplayReport;
    final size = session.remoteDesktopSize;
    final remoteScale = session.remoteDpiScale;
    final localScale = MediaQuery.devicePixelRatioOf(context);
    final target = request?.target;
    final waiting =
        request?.status == DisplayRequestStatus.waiting ||
        request?.status == DisplayRequestStatus.awaitingFrame;
    final stale = request != null && (report?.seq ?? 0) <= request!.afterSeq;
    final requested = target == null
        ? '—'
        : target.mode == YqVirtualDisplayMode.off
        ? '恢复原屏'
        : '${target.width} × ${target.height}';
    final hint = switch (request?.status) {
      DisplayRequestStatus.timedOut => '暂未确认远端尺寸，可重新选择或仅调整本地缩放。',
      DisplayRequestStatus.frameTimedOut => '远端已回报尺寸，新画面超时。请重试画面或恢复原屏。',
      DisplayRequestStatus.waiting => '等待远端回报',
      DisplayRequestStatus.awaitingFrame => '已收到远端回报，等待新画面',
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
            row(
              'dpi',
              '远端系统缩放',
              remoteScale == null ? '待确认' : '${(remoteScale * 100).round()}%',
            ),
            row('video', '实际视频', session.currentVideoSize),
            row(
              'local',
              '本机缩放 · 视图',
              '${(localScale * 100).round()}% · $localView',
            ),
            if (session.hasCurrentVideo &&
                size != null &&
                (session.width < size.$1 || session.height < size.$2))
              const Text('视频尺寸小于远端桌面，放大画面无法补回细节。'),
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
