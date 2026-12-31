import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/session_bar.dart';

void main() {
  testWidgets(
    'signal holds for 1.5 seconds without delaying RTT or disconnect',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      Future<void> update(int rtt, {bool live = true, int attempt = 1}) =>
          tester.pumpWidget(
            MaterialApp(
              home: Scaffold(
                body: DesktopSessionBar(
                  session: (
                    attemptId: attempt,
                    audioOn: false,
                    peerLabel: '设备',
                    live: live,
                    desktopReadOnly: false,
                    display: null,
                    desktopSize: null,
                    sessionTime: '00:10',
                    rttMs: rtt,
                    signal: YqSignalLevel.fair,
                    fps: 30,
                    bitrateKbps: 2000,
                  ),
                  active: null,
                  onPane: (_) {},
                  onDisconnect: () {},
                  onFullscreen: null,
                  onToggleAudio: null,
                ),
              ),
            ),
          );
      Color? current() => tester
          .widget<Icon>(find.byIcon(Icons.signal_cellular_alt_rounded))
          .color;
      await update(149);
      final good = current();
      for (final rtt in [151, 149, 151, 149]) {
        await update(rtt);
        expect(find.text('$rtt ms'), findsOneWidget);
        await tester.pump(const Duration(milliseconds: 500));
        expect(current(), good);
      }
      await update(151);
      await tester.pump(const Duration(milliseconds: 1499));
      expect(current(), good);
      await tester.pump(const Duration(milliseconds: 1));
      final poor = current();
      expect(poor, isNot(good));
      await update(149);
      await tester.pump(const Duration(milliseconds: 1500));
      expect(current(), good);
      await update(151, attempt: 2);
      expect(current(), poor);
      await update(151, live: false, attempt: 2);
      final unknown = current();
      expect(unknown, isNot(good));
      expect(unknown, isNot(poor));
      await update(0, attempt: 2);
      expect(current(), unknown);
    },
  );
}
