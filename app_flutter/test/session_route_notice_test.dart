import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _notice = Key('session_route_notice');
const _connected = YqSessionState(
  phase: YqSessionPhase.connected,
  peerLabel: '测试设备',
  width: 1920,
  height: 1080,
  hudPathKind: 'lan',
  hudPeerGnbIp: '10.199.0.2',
);

Future<YqFfiBridge> _open(
  WidgetTester tester,
  YqSessionState session, {
  Size size = const Size(1200, 740),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(
    initialState: YqState(deviceId: '310031137', session: session),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pump();
  return bridge;
}

void main() {
  testWidgets('desktop HUD replaces the toast and clears stale RTT', (
    tester,
  ) async {
    final live = _connected.copyWith(rttMs: 150);
    final bridge = await _open(tester, live, size: const Size(1280, 780));
    final stage = find.byKey(const Key('touch_trackpad_layer'));
    final canvas = tester.widget(stage);
    final metric = find.byKey(const Key('session_monitor'));
    final bar = tester.widget(metric);
    bridge.setMockState(
      bridge.state.copyWith(session: live.copyWith(frameSeq: 99)),
    );
    await tester.pump();
    expect(tester.widget(stage), same(canvas));
    expect(tester.widget(metric), same(bar));
    expect(find.byKey(_notice), findsOneWidget);
    await tester.tap(find.byKey(const Key('session_controls')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('hud_menu_more')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('hud_net_details_toggle')));
    await tester.pumpAndSettle();
    expect(find.byKey(_notice), findsNothing);
    expect(find.byKey(const Key('hud_action_soft_keyboard')), findsNothing);
    expect(find.byKey(const Key('hud_latency_advice')), findsOneWidget);
    expect(
      find.descendant(
        of: find.byKey(const Key('hud_control_center')),
        matching: find.text('150 ms'),
      ),
      findsOneWidget,
    );
    expect(
      find.descendant(of: metric, matching: find.text('150 ms')),
      findsOneWidget,
    );
    bridge.setMockState(
      bridge.state.copyWith(
        session: live.copyWith(phase: YqSessionPhase.reconnecting),
      ),
    );
    await tester.pump();
    expect(find.byKey(const Key('hud_latency_advice')), findsNothing);
    expect(find.textContaining('150 ms'), findsNothing);
    expect(tester.widget(stage), isNot(same(canvas)));
  }, variant: const TargetPlatformVariant({TargetPlatform.windows}));

  testWidgets('only a confirmed route in a connected session is announced', (
    tester,
  ) async {
    final bridge = await _open(
      tester,
      _connected.copyWith(phase: YqSessionPhase.connecting),
    );
    expect(find.byKey(_notice), findsNothing);
    bridge.setMockState(
      bridge.state.copyWith(
        session: _connected.copyWith(hudPathKind: 'unknown', hudRelay: true),
      ),
    );
    await tester.pump();
    expect(find.byKey(_notice), findsNothing);
    bridge.setMockState(bridge.state.copyWith(session: _connected));
    await tester.pump();
    expect(find.text('已连接 · 局域网直连'), findsOneWidget);
    expect(tester.widget<IgnorePointer>(find.byKey(_notice)).ignoring, isTrue);
    await tester.pump(const Duration(seconds: 2));
    bridge.setMockState(
      bridge.state.copyWith(
        session: _connected.copyWith(frameSeq: 123, rttMs: 11),
      ),
    );
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));
    expect(find.byKey(_notice), findsNothing);
    bridge.setMockState(
      bridge.state.copyWith(
        session: _connected.copyWith(hudPathKind: 'unknown'),
      ),
    );
    await tester.pump();
    bridge.setMockState(bridge.state.copyWith(session: _connected));
    await tester.pump(const Duration(seconds: 1));
    expect(find.byKey(_notice), findsNothing);
  });

  testWidgets(
    'changed routes settle before display and reconnect starts fresh',
    (tester) async {
      final bridge = await _open(tester, _connected);
      expect(find.text('已连接 · 局域网直连'), findsOneWidget);
      final mesh = _connected.copyWith(hudPathKind: 'gnb');
      bridge.setMockState(bridge.state.copyWith(session: mesh));
      await tester.pump();
      expect(find.byKey(_notice), findsNothing);
      await tester.pump(const Duration(milliseconds: 200));
      bridge.setMockState(bridge.state.copyWith(session: _connected));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 500));
      expect(find.text('已切换至 GNB 跨网'), findsNothing);
      bridge.setMockState(bridge.state.copyWith(session: mesh));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(find.text('已切换至 GNB 跨网'), findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          session: mesh.copyWith(phase: YqSessionPhase.reconnecting),
        ),
      );
      await tester.pump();
      expect(find.byKey(_notice), findsNothing);
      bridge.setMockState(bridge.state.copyWith(session: mesh));
      await tester.pump();
      expect(find.text('已连接 · GNB 跨网'), findsOneWidget);
      await tester.pump(const Duration(seconds: 3));
      expect(find.byKey(_notice), findsNothing);
    },
  );

  testWidgets(
    'phone shows the actual route above controls, preserving alerts',
    (tester) async {
      final bridge = await _open(
        tester,
        _connected,
        size: const Size(320, 700),
      );
      final message = find.text('已连接 · 局域网直连');
      expect(
        tester.getBottomLeft(message).dy,
        lessThan(
          tester.getTopLeft(find.byKey(const Key('snug_bottom_thumb_dock'))).dy,
        ),
      );
      bridge.setMockState(
        bridge.state.copyWith(session: _connected.copyWith(notice: '隐私屏开启失败')),
      );
      await tester.pump();
      await tester.pump();
      final warning = find.byKey(const Key('stream_toast_banner'));
      expect(
        tester.getBottomLeft(message).dy,
        lessThan(tester.getTopLeft(warning).dy),
      );
      await tester.pump(const Duration(seconds: 3));
      expect(find.byKey(_notice), findsNothing);
      expect(warning, findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  for (final files in [true, false]) {
    testWidgets('headless ${files ? "files" : "terminal"} reports once', (
      tester,
    ) async {
      final bridge = await _open(
        tester,
        _connected.copyWith(
          headlessFiles: files,
          headlessTerminal: !files,
          fileSupported: files,
          terminalSupported: !files,
          hudPathKind: 'gnb',
        ),
      );
      expect(find.text('已连接 · GNB 跨网'), findsOneWidget);
      await tester.pump(const Duration(seconds: 3));
      bridge.setMockState(
        bridge.state.copyWith(session: _connected.copyWith(hudPathKind: 'gnb')),
      );
      await tester.pump();
      expect(find.byKey(_notice), findsNothing);
      expect(tester.takeException(), isNull);
    });
  }

  testWidgets('old relay sessions never borrow the assigned GNB route', (
    tester,
  ) async {
    await _open(tester, _connected.copyWith(hudPathKind: '', hudRelay: true));
    expect(find.text('已连接 · 中继'), findsOneWidget);
    expect(find.text('已连接 · GNB 跨网'), findsNothing);
  });
}
