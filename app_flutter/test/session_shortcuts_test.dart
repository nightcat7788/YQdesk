import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

const _session = YqSessionState(
  phase: YqSessionPhase.connected,
  peerLabel: '测试主机',
  frameSeq: 2,
  width: 1920,
  height: 1080,
  displays: [
    YqDisplayInfo(
      rawId: 9,
      name: '内置屏',
      width: 1920,
      height: 1080,
      primary: true,
      active: false,
    ),
    YqDisplayInfo(
      rawId: 'DP-2',
      name: '副屏',
      width: 1920,
      height: 1080,
      primary: false,
      active: true,
    ),
  ],
);

Future<YqFfiBridge> _connect(
  WidgetTester tester, [
  YqSessionState session = _session,
]) async {
  tester.view.physicalSize = const Size(1280, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(
    initialState: YqState(deviceId: '482910635', session: session),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  return bridge;
}

Iterable<Object?> _switches(YqFfiBridge bridge) => bridge.mockDispatchedCommands
    .where((c) => c['op'] == 'select_display')
    .map((c) => c['id']);

Future<void> _chord(WidgetTester tester, LogicalKeyboardKey key) async {
  await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
  await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
  await tester.sendKeyDownEvent(key);
  await tester.sendKeyRepeatEvent(key);
  // Releasing modifiers first must not pass the shortcut key up to the host.
  await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
  await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
  await tester.sendKeyUpEvent(key);
  await tester.pump();
}

void main() {
  setUp(mockDesktopTexture);
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  const desktop = TargetPlatformVariant({
    TargetPlatform.windows,
    TargetPlatform.macOS,
  });

  testWidgets(
    'menu shortcuts stay local and are suspended inside the text editor',
    (tester) async {
      final b = await _connect(tester);
      Future<void> tapKey(String key) async {
        final button = find.byKey(Key(key));
        await tester.ensureVisible(button);
        await tester.tap(button);
        await tester.pumpAndSettle();
      }

      await tapKey('session_controls');
      await tapKey('hud_menu_quality');
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      await tester.pumpAndSettle();
      expect(_switches(b), [9]);
      expect(find.byKey(const Key('hud_control_center')), findsNothing);
      expect(b.mockKeys, isEmpty);
      await tapKey('session_controls');
      await tapKey('hud_menu_tools');
      await tapKey('hud_action_send_text');
      final field = find.descendant(
        of: find.byKey(const Key('hud_control_center')),
        matching: find.byType(TextField),
      );
      await tester.showKeyboard(field);
      await tester.pumpAndSettle();
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      await tester.pumpAndSettle();
      expect(_switches(b), [9]);
      expect(field, findsOneWidget);
      expect(b.mockKeys, isEmpty);
    },
    variant: windows,
  );
  testWidgets(
    'next screen wraps, keeps the wire ID and consumes repeats and releases',
    (tester) async {
      final b = await _connect(tester);
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      expect(_switches(b), [9]);
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      expect(_switches(b), [9, 'DP-2']);
      expect(b.mockKeys.where((k) => k.scancode == 0x4d), isEmpty);
      expect(b.mockSentTexts, isEmpty);
    },
    variant: desktop,
  );

  testWidgets('view-only permits switching displays without injecting input', (
    tester,
  ) async {
    final b = await _connect(tester, _session.copyWith(readOnly: true));
    await _chord(tester, LogicalKeyboardKey.arrowRight);
    expect(_switches(b), [9]);
    expect(b.mockKeys, isEmpty);
  }, variant: desktop);

  testWidgets(
    'Windows fullscreen toggles once per press and leaves normal Ctrl+F working',
    (tester) async {
      final fullscreen = <bool>[];
      const channel = MethodChannel('com.yqdesk/video_texture');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'ensureTexture') return 77;
        if (call.method == 'setFullscreen') {
          fullscreen.add(call.arguments as bool);
        }
        return call.arguments;
      });
      final b = await _connect(tester);
      await _chord(tester, LogicalKeyboardKey.keyF);
      await tester.pumpAndSettle();
      expect(fullscreen, [true]);
      expect(find.byKey(const Key('session_bar')), findsNothing);
      await _chord(tester, LogicalKeyboardKey.keyF);
      await tester.pumpAndSettle();
      expect(fullscreen, [true, false]);
      expect(find.byKey(const Key('session_bar')), findsOneWidget);
      expect(b.mockKeys.where((k) => k.scancode == 0x21), isEmpty);
      for (final code in [0x1d, 0x38]) {
        expect(b.mockKeys.where((k) => k.scancode == code).map((k) => k.down), [
          true,
          false,
          true,
          false,
        ]);
      }
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyF);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      expect(b.mockKeys.where((k) => k.scancode == 0x21).map((k) => k.down), [
        true,
        false,
      ]);
    },
    variant: windows,
  );

  testWidgets('single display and a reconnect never request a display change', (
    tester,
  ) async {
    final b = await _connect(
      tester,
      _session.copyWith(displays: [_session.displays.last]),
    );
    await _chord(tester, LogicalKeyboardKey.arrowRight);
    expect(_switches(b), isEmpty);
    expect(b.mockKeys.where((k) => k.scancode == 0x4d), isEmpty);
    b.setMockState(
      b.state.copyWith(
        session: _session.copyWith(phase: YqSessionPhase.reconnecting),
      ),
    );
    await tester.pump();
    await _chord(tester, LogicalKeyboardKey.arrowRight);
    expect(_switches(b), isEmpty);
  }, variant: windows);

  testWidgets(
    'IME composition, modal dialogs and an inactive window own their input',
    (tester) async {
      final b = await _connect(tester);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ni',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange(start: 2, end: 4),
        ),
      );
      await tester.pump();
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      expect(_switches(b), isEmpty);
      expect(b.mockKeys, isEmpty);
      await tester.tap(find.byKey(const Key('session_disconnect')));
      await tester.pumpAndSettle();
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      expect(_switches(b), isEmpty);
      await tester.tap(find.text('继续保持连接'));
      await tester.pumpAndSettle();
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      await _chord(tester, LogicalKeyboardKey.arrowRight);
      expect(_switches(b), isEmpty);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
    },
    variant: windows,
  );
}
