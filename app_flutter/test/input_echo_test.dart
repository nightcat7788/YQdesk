import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/session_bar.dart';
import 'package:yqdesk_flutter/src/widgets/session_trends.dart';

const _live = YqSessionState(
  phase: YqSessionPhase.connected,
  peerLabel: '书房',
  rttMs: 420,
);

Future<void> _show(
  WidgetTester tester,
  YqSessionState session, {
  bool visible = true,
}) => tester.pumpWidget(
  MaterialApp(
    home: Material(
      child: Center(
        child: SizedBox(
          width: 340,
          child: SessionTrends(session: session, visible: visible),
        ),
      ),
    ),
  ),
);

void main() {
  test(
    'frame metrics compare and parse input receipts independently of RTT',
    () {
      final old = YqFrameStats.fromJson(<String, dynamic>{});
      final input = YqFrameStats.fromJson({'inputEchoNs': 37100000});
      final acknowledged = YqFrameStats.fromJson({'inputAckRttNs': 0});
      expect(old.inputAckRttNs, isNull);
      expect(acknowledged.inputAckRttNs, 0);
      expect(acknowledged.inputEchoNs, isNull);
      expect(acknowledged, isNot(old));
      expect(old.inputEchoNs, isNull);
      expect(input.inputEchoNs, 37100000);
      expect(input, isNot(old));
      expect(
        _live.copyWith(frameStats: input),
        isNot(_live.copyWith(frameStats: old)),
      );
      expect({
        old,
        input,
        acknowledged,
        const YqFrameStats(supported: true, inputAckRttNs: 0),
        const YqFrameStats(supported: true, inputEchoNs: 37100000),
      }, hasLength(3));
    },
  );

  testWidgets('submission age advances on a still desktop without a warning', (
    tester,
  ) async {
    YqSessionState sample(int age) => _live.copyWith(
      frameStats: YqFrameStats.fromJson({
        'lastSubmitAgeNs': age,
        'submitIntervalP95Ns': 17500000,
        'submitIntervalSamples': 32,
      }),
    );
    await _show(tester, sample(0));
    expect(find.text('提交间隔 P95'), findsOneWidget);
    expect(find.text('32 次  17.5 ms'), findsOneWidget);
    expect(find.text('距末次提交'), findsOneWidget);
    expect(find.text('0.0 ms'), findsOneWidget);
    expect(sample(0), isNot(sample(1)));
    await _show(tester, sample(73500000000));
    await tester.pump(const Duration(seconds: 4));
    expect(find.text('73.5 秒'), findsOneWidget);
    expect(find.text('暂无新画面数据'), findsOneWidget);
    expect(find.text('本次不再提醒'), findsNothing);
    await _show(
      tester,
      _live.copyWith(
        frameStats: YqFrameStats.fromJson({'submitIntervalP95Ns': 17500000}),
      ),
    );
    expect(find.text('73.5 秒'), findsNothing);
    expect(find.textContaining('17.5 ms'), findsNothing);
    expect(find.text('—'), findsNWidgets(5));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('first frame updates and expires without a video or RTT tick', (
    tester,
  ) async {
    await _show(tester, _live);
    expect(find.text('输入确认往返'), findsOneWidget);
    expect(find.text('含回程  —'), findsOneWidget);
    expect(find.text('最近一次  —'), findsOneWidget);
    final sample = _live.copyWith(
      frameStats: const YqFrameStats(
        supported: true,
        inputAckRttNs: 25800000,
        inputEchoNs: 37200000,
      ),
    );
    await _show(tester, sample);
    expect(find.text('含回程  25.8 ms'), findsOneWidget);
    expect(find.text('最近一次  37.2 ms'), findsOneWidget);
    await tester.tap(find.byKey(const Key('session_frame_timings')));
    await tester.pump();
    expect(find.textContaining('无法确认应用已处理'), findsOneWidget);
    await _show(
      tester,
      _live.copyWith(
        frameStats: YqFrameStats.fromJson({'inputAckRttNs': 19400000}),
      ),
    );
    expect(find.text('含回程  19.4 ms'), findsOneWidget);
    expect(find.text('最近一次  —'), findsOneWidget);
    expect(find.textContaining('37.2 ms'), findsNothing);
    await _show(
      tester,
      sample.copyWith(frameStats: const YqFrameStats(supported: true)),
    );
    expect(find.text('含回程  —'), findsOneWidget);
    expect(find.text('最近一次  —'), findsOneWidget);
    await _show(tester, sample.copyWith(phase: YqSessionPhase.reconnecting));
    expect(find.text('输入确认往返'), findsNothing);
    expect(find.text('操作后首帧'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets(
    'short monitor flyout scrolls to both readings and expanded explanations',
    (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          home: MediaQuery(
            data: const MediaQueryData(textScaler: TextScaler.linear(1.5)),
            child: Center(
              child: SizedBox(
                width: 280,
                height: 210,
                child: SessionTrends(
                  visible: true,
                  session: _live.copyWith(
                    frameStats: const YqFrameStats(
                      supported: true,
                      inputAckRttNs: 123400000,
                      inputEchoNs: 150500000,
                      submitIntervalP95Ns: 77900000,
                      submitIntervalSamples: 32,
                    ),
                  ),
                  panelBuilder: (chart) => SessionFlyout(
                    icon: Icons.insights_rounded,
                    title: '会话监控',
                    onClose: () {},
                    child: chart,
                  ),
                ),
              ),
            ),
          ),
        ),
      );
      for (final text in ['输入确认往返', '操作后首帧', '帧耗时']) {
        await tester.ensureVisible(find.text(text));
        await tester.pump();
        expect(find.text(text).hitTestable(), findsOneWidget);
      }
      await tester.tap(find.text('帧耗时'));
      await tester.pump();
      await tester.ensureVisible(find.textContaining('收到远端注入回执'));
      await tester.pump();
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );

  testWidgets(
    'only sustained fresh RTT samples warn and muting ends on a new peer',
    (tester) async {
      Future<void> sample(
        int seq, {
        bool visible = true,
        String peer = '书房',
      }) async {
        await _show(
          tester,
          _live.copyWith(
            peerLabel: peer,
            frameStats: YqFrameStats(supported: true, networkSeq: seq),
          ),
          visible: visible,
        );
        await tester.pump(const Duration(seconds: 1));
      }

      final warning = find.text('网络往返延迟持续偏高');
      await sample(1);
      await sample(2);
      await sample(3);
      expect(warning, findsNothing);
      await sample(4);
      expect(warning, findsOneWidget);
      expect(find.text('最近一次  —'), findsOneWidget);
      await tester.tap(find.text('本次不再提醒'));
      await tester.pump();
      await sample(5, visible: false);
      await sample(6);
      expect(warning, findsNothing);
      expect(find.text('420 ms'), findsOneWidget);
      await sample(7, peer: '客厅');
      await sample(8, peer: '客厅');
      await sample(9, peer: '客厅');
      await sample(10, peer: '客厅');
      expect(warning, findsOneWidget);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );
}
