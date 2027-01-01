import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';
import 'package:yqdesk_flutter/src/widgets/session_bar.dart';
import 'package:yqdesk_flutter/src/widgets/session_trends.dart';

const _live = YqSessionState(
  peerLabel: '书房',
  phase: YqSessionPhase.connected,
  sessionTime: '00:00:12',
  rttMs: 56,
  fps: 60,
  bitrateKbps: 6000,
);

YqSessionState _metrics(
  int sequence, {
  int? videoSeq,
  int rtt = 20,
  int? receiveMs = 13,
  int decodeMs = 4,
  int? renderMs = 2,
  int targetFps = 60,
}) => _live.copyWith(
  targetFps: targetFps,
  rttMs: rtt,
  frameStats: YqFrameStats(
    supported: true,
    networkSeq: sequence,
    videoSeq: videoSeq ?? sequence,
    captureToRecvP50Ns: receiveMs == null ? null : receiveMs * 1000000,
    captureToRecvSamples: receiveMs == null ? 0 : 120,
    decodeP50Ns: decodeMs * 1000000,
    decodeSamples: 120,
    renderP50Ns: renderMs == null ? null : renderMs * 1000000,
    renderSamples: renderMs == null ? 0 : 84,
    glassToGlassP50Ns: 27500000,
    glassToGlassSamples: renderMs == null || receiveMs == null ? 0 : 71,
  ),
);

Future<void> _show(
  WidgetTester tester,
  YqSessionState session, {
  bool visible = true,
  double width = 340,
  double scale = 1,
}) => tester.pumpWidget(
  MediaQuery(
    data: MediaQueryData(textScaler: TextScaler.linear(scale)),
    child: Directionality(
      textDirection: TextDirection.ltr,
      child: Material(
        child: Center(
          child: SizedBox(
            width: width,
            child: SessionTrends(session: session, visible: visible),
          ),
        ),
      ),
    ),
  ),
);

void main() {
  const second = Duration(seconds: 1);
  final expand = find.byKey(const Key('session_frame_timings'));

  testWidgets('theme changes repaint the monitor without resetting samples', (
    tester,
  ) async {
    Future<void> show(ThemeData theme, int rtt) => tester.pumpWidget(
      MaterialApp(
        theme: theme,
        themeAnimationDuration: Duration.zero,
        home: SessionTrends(
          session: _live.copyWith(rttMs: rtt),
          visible: true,
          panelBuilder: (chart) => SessionFlyout(
            title: '会话监控',
            icon: Icons.insights_rounded,
            onClose: () {},
            child: chart,
          ),
        ),
      ),
    );

    final panel = find
        .descendant(
          of: find.byType(SessionFlyout),
          matching: find.byType(Material),
        )
        .first;
    await show(YqTheme.light(), 56);
    expect(tester.widget<Material>(panel).color, YqPalette.light.cardBg);
    expect(
      tester.widget<Text>(find.text('56 ms')).style?.color,
      YqPalette.light.okFg,
    );
    await show(YqTheme.dark(), 20);
    expect(tester.widget<Material>(panel).color, YqPalette.dark.cardBg);
    expect(
      tester.widget<Text>(find.text('56 ms')).style?.color,
      YqPalette.dark.okFg,
    );
    await tester.pump(second);
    expect(find.text('20 ms'), findsOneWidget);
    expect(find.text('峰值 56 ms'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('the session clock alone never refreshes legacy readings', (
    tester,
  ) async {
    await _show(tester, _live);
    await _show(tester, _live.copyWith(sessionTime: '00:00:13'));
    await tester.pump(second);
    expect(find.text('—'), findsNWidgets(3));
    expect(expand, findsNothing);
    await _show(tester, _live.copyWith(sessionTime: '00:00:14', rttMs: 61));
    await tester.pump(second);
    expect(find.text('61 ms'), findsOneWidget);
    expect(find.text('60 FPS'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('narrow expanded frame times support larger text', (
    tester,
  ) async {
    await _show(tester, _metrics(1, decodeMs: 12345), width: 265, scale: 1.5);
    await tester.tap(expand);
    await tester.pump();
    expect(find.text('12345.0 ms'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets(
    'network and frame clocks are independent even with identical readings',
    (tester) async {
      await _show(tester, _metrics(0));
      expect(find.text('—'), findsNWidgets(5));
      await _show(tester, _metrics(1));
      await tester.pump(second);
      expect(find.text('20 ms'), findsOneWidget);
      expect(find.text('60 FPS'), findsOneWidget);
      expect(find.text('6.0 Mbps'), findsOneWidget);
      await _show(tester, _metrics(2, videoSeq: 1));
      await tester.pump(second);
      expect(find.text('20 ms'), findsOneWidget);
      expect(find.text('60 FPS'), findsNothing);
      expect(find.text('6.0 Mbps'), findsNothing);
      expect(find.text('暂无新画面数据'), findsOneWidget);
      await _show(tester, _metrics(2, videoSeq: 3));
      await tester.pump(second);
      expect(find.text('20 ms'), findsNothing);
      expect(find.text('60 FPS'), findsOneWidget);
      expect(find.text('6.0 Mbps'), findsOneWidget);
      expect(find.text('暂无新画面数据'), findsNothing);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );

  testWidgets(
    'expanded timings use per-stage counts and never invent missing samples',
    (tester) async {
      await _show(tester, _metrics(1));
      expect(find.text('采集至收齐'), findsNothing);
      await tester.tap(expand);
      await tester.pump();
      for (final label in [
        '采集至收齐',
        '解码',
        '渲染',
        '整帧',
        '13.0 ms',
        '4.0 ms',
        '2.0 ms',
        '27.5 ms',
        '84 帧',
        '71 帧',
      ]) {
        expect(find.text(label), findsOneWidget);
      }
      expect(find.text('120 帧'), findsNWidgets(2));
      await _show(
        tester,
        _metrics(2, receiveMs: null, renderMs: null, decodeMs: 0),
      );
      await tester.pump(second);
      expect(find.text('0.0 ms'), findsOneWidget);
      expect(find.text('—'), findsNWidgets(5));
      expect(find.text('27.5 ms'), findsNothing);
      await tester.pump(second);
      expect(find.text('—'), findsNWidgets(9));
      expect(find.text('暂无新画面数据'), findsOneWidget);
      await tester.tap(expand);
      await tester.pump();
      expect(find.text('整帧'), findsNothing);
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );

  testWidgets(
    'a switch to a different screen clears peaks, timings and hint history',
    (tester) async {
      YqSessionState screen(int id) => _metrics(1).copyWith(
        displays: [
          YqDisplayInfo(
            rawId: id,
            name: '同尺寸',
            width: 1920,
            height: 1080,
            primary: false,
            active: true,
          ),
        ],
      );
      await _show(tester, screen(1));
      await tester.tap(expand);
      await tester.pump();
      expect(find.text('峰值 20 ms'), findsOneWidget);
      expect(find.text('4.0 ms'), findsOneWidget);
      await _show(tester, screen(2));
      expect(find.text('峰值 —'), findsNWidgets(3));
      expect(find.text('4.0 ms'), findsNothing);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );

  testWidgets(
    'hints need 10 baseline samples then 3 consistent, unambiguous readings',
    (tester) async {
      Future<void> scenario(
        YqSessionState Function(int) high,
        String? hint,
      ) async {
        const hints = ['本机解码等待较长', '本机显示等待较长', '网络往返变慢，收帧耗时上升'];
        for (var seq = 1; seq <= 13; seq++) {
          await _show(tester, seq <= 10 ? _metrics(seq) : high(seq));
          if (seq > 1) await tester.pump(second);
          for (final candidate in hints) {
            expect(
              find.text(candidate),
              seq == 13 && hint == candidate ? findsOneWidget : findsNothing,
            );
          }
        }
        await tester.pump(second);
        for (final candidate in hints) {
          expect(find.text(candidate), findsNothing);
        }
        await tester.pumpWidget(const SizedBox.shrink());
      }

      await scenario((i) => _metrics(i, decodeMs: 44), '本机解码等待较长');
      await scenario(
        (i) => _metrics(i, targetFps: 0, decodeMs: 44),
        '本机解码等待较长',
      );
      await scenario(
        (i) => _metrics(i, rtt: 65, receiveMs: 53),
        '网络往返变慢，收帧耗时上升',
      );
      await scenario((i) => _metrics(i, renderMs: 42), '本机显示等待较长');
      await scenario((i) => _metrics(i, decodeMs: 44, renderMs: 42), null);
      await scenario((i) => _metrics(i, decodeMs: 15), null);
      await scenario((i) => _metrics(i, rtt: 65), null);
      await scenario(
        (i) => _metrics(i, videoSeq: i == 11 ? 10 : i, decodeMs: 44),
        null,
      );
    },
  );

  testWidgets(
    'hidden chart samples once a second, stays empty and expires history',
    (tester) async {
      await _show(tester, _live, visible: false);
      expect(tester.getSize(find.byType(SessionTrends)).height, 0);
      expect(find.byType(SessionTrends).hitTestable(), findsNothing);
      expect(find.text('往返延迟'), findsNothing);

      final low = _live.copyWith(rttMs: 8, fps: 30, bitrateKbps: 650);
      await _show(tester, low, visible: false);
      await tester.pump(second);
      await _show(tester, low);
      expect(find.text('8 ms'), findsOneWidget);
      expect(find.text('30 FPS'), findsOneWidget);
      expect(find.text('650 kbps'), findsOneWidget);
      expect(find.text('峰值 56 ms'), findsOneWidget);
      expect(find.text('均值 32 ms'), findsOneWidget);
      expect(find.text('峰值 60 FPS'), findsOneWidget);
      expect(find.text('峰值 6.0 Mbps'), findsOneWidget);

      await tester.pump(second);
      // No newer HUD receipt means gaps, even on a connected session.
      expect(find.text('—'), findsNWidgets(3));
      expect(find.text('峰值 56 ms'), findsOneWidget);
      expect(find.text('均值 32 ms'), findsOneWidget);
      await tester.pump(const Duration(seconds: 57));
      expect(find.text('峰值 56 ms'), findsOneWidget);
      await tester.pump(second);
      expect(find.text('峰值 8 ms'), findsOneWidget);
      await tester.pump(second);
      expect(find.text('峰值 —'), findsNWidgets(3));
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump(second);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'sample the latest HUD receipt, skip zeros and respect per-field peaks',
    (tester) async {
      await _show(tester, _live);
      await _show(tester, _live.copyWith(rttMs: 500));
      await _show(tester, _live.copyWith(rttMs: 1, fps: 0, bitrateKbps: 7200));
      expect(find.text('56 ms'), findsOneWidget);
      await tester.pump(second);
      expect(find.text('≤1 ms'), findsOneWidget);
      expect(find.text('—'), findsOneWidget);
      expect(find.text('7.2 Mbps'), findsOneWidget);
      expect(find.text('峰值 56 ms'), findsOneWidget);
      expect(find.text('峰值 60 FPS'), findsOneWidget);
      expect(find.text('峰值 7.2 Mbps'), findsOneWidget);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );

  testWidgets('reconnect, peer changes and a restarted clock clear old peaks', (
    tester,
  ) async {
    await _show(tester, _live);
    await _show(tester, _live.copyWith(phase: YqSessionPhase.reconnecting));
    await tester.pump(second);
    expect(find.text('—'), findsNWidgets(3));
    expect(find.text('峰值 —'), findsNWidgets(3));
    expect(find.textContaining('正在重连'), findsOneWidget);
    await _show(tester, _live);
    expect(find.text('峰值 —'), findsNWidgets(3));
    await _show(tester, _live.copyWith(rttMs: 20));
    await tester.pump(second);
    expect(find.text('峰值 20 ms'), findsOneWidget);
    final other = _live.copyWith(peerLabel: '办公室', rttMs: 15);
    await _show(tester, other);
    expect(find.text('峰值 15 ms'), findsOneWidget);
    await _show(tester, other.copyWith(sessionTime: '00:00:01', rttMs: 8));
    expect(find.text('峰值 8 ms'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('narrow dashboards fit large values and text scaling', (
    tester,
  ) async {
    final high = _live.copyWith(rttMs: 12345, fps: 240, bitrateKbps: 125400);
    await _show(tester, high, width: 265, scale: 1.5);
    expect(find.text('125.4 Mbps'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await _show(tester, high, width: 420);
    expect(tester.getSize(find.byType(SessionTrends)).height, lessThan(240));
    await tester.pumpWidget(const SizedBox.shrink());
  });
}
