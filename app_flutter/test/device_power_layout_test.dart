import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/device_overview.dart';

void main() {
  Widget overview({VoidCallback? restart, VoidCallback? shutdown}) =>
      MaterialApp(
        home: LiveDeviceOverview(
          session: const YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: '办公室',
          ),
          textureId: null,
          hasFrame: false,
          onEnter: () {},
          onDisconnect: () {},
          onFiles: () {},
          onTerminal: () {},
          onPortForward: () {},
          onRestart: restart,
          onShutdown: shutdown,
        ),
      );

  final restart = find.byKey(const Key('device_restart'));
  final shutdown = find.byKey(const Key('device_shutdown'));

  testWidgets('the live overview only offers supplied power actions', (
    tester,
  ) async {
    await tester.pumpWidget(overview());
    expect(restart, findsNothing);
    expect(shutdown, findsNothing);
    await tester.pumpWidget(overview(restart: () {}));
    expect(restart, findsOneWidget);
    expect(shutdown, findsNothing);
    expect(
      tester.getTopLeft(restart).dy,
      greaterThan(tester.getBottomLeft(find.text('端口映射')).dy),
    );
  });

  testWidgets('narrow overview scrolls to independent power actions', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(320, 480);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final taps = <String>[];
    await tester.pumpWidget(
      overview(
        restart: () => taps.add('restart'),
        shutdown: () => taps.add('shutdown'),
      ),
    );
    for (final action in [restart, shutdown]) {
      await tester.ensureVisible(action);
      await tester.pumpAndSettle();
      await tester.tap(action);
      await tester.pumpAndSettle();
    }
    expect(taps, ['restart', 'shutdown']);
    expect(tester.takeException(), isNull);
  });
}
