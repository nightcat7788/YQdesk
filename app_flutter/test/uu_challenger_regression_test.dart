import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  testWidgets(
    'REGRESSION BUG-1a: Unmounting MacroRecorderDialog on session error/disconnect must not call setState during locked tree',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_macro')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('macro_recorder_dialog')), findsOneWidget);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            phase: YqSessionPhase.error,
            error: '连接中断',
          ),
        ),
      );
      await tester.pump();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'REGRESSION BUG-1b: Unmounting KeymapOverlay in EditMode on readOnly/disconnect must not call setState during locked tree',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_keymap')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('keymap_edit_mode_btn')));
      await tester.pumpAndSettle();

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(readOnly: true),
        ),
      );
      await tester.pump();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'REGRESSION BUG-2: Opening PortForwardDrawer or MacroRecorderDialog with relativeMouse active unlocks cursor and preserves Ctrl+Alt+M emergency unlock',
    (WidgetTester tester) async {
      const channel = MethodChannel('com.yqdesk/video_texture');
      final cursorLockCalls = <bool>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'setCursorLocked') {
              final args = call.arguments;
              final locked = args is Map
                  ? args['locked'] == true
                  : args == true;
              cursorLockCalls.add(locked);
              return locked;
            }
            if (call.method == 'ensureTexture') return 77;
            return true;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      });

      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_game_mouse')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.relativeMouse, isTrue);
      expect(cursorLockCalls.last, isTrue);
      // Enabling Game Mouse auto-collapses the HUD panel and ignores pointer
      // events on the floating HUD while cursor-locked.
      expect(find.byKey(const Key('hud_action_port_forward')), findsNothing);
      final hudIgnore = tester.widget<IgnorePointer>(
        find
            .ancestor(
              of: find.byKey(const Key('stream_hud')),
              matching: find.byType(IgnorePointer),
            )
            .first,
      );
      expect(hudIgnore.ignoring, isTrue);

      // Emergency Ctrl+Alt+M unlocks relativeMouse and restores HUD hit-testing.
      cursorLockCalls.clear();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      expect(bridge.state.session.relativeMouse, isFalse);
      expect(cursorLockCalls, contains(false));

      // Open PortForwardDrawer, focus its TextField, re-enable relativeMouse,
      // and verify Ctrl+Alt+M still unlocks even while a drawer TextField is focused.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_port_forward')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('pf_local_port_field')));
      await tester.pumpAndSettle();

      cursorLockCalls.clear();
      bridge.setRelativeMouse(true);
      await tester.pumpAndSettle();
      expect(bridge.state.session.relativeMouse, isTrue);

      cursorLockCalls.clear();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();

      expect(bridge.state.session.relativeMouse, isFalse);
      expect(cursorLockCalls, contains(false));
    },
  );

  testWidgets(
    'REGRESSION BUG-3: KeymapOverlay Play-mode single tap emits exactly one KeyDown and one KeyUp',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_keymap')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keymap_key_fps-r')));
      await tester.pumpAndSettle();

      expect(bridge.mockKeys.length, 2);
      expect(bridge.mockKeys[0], (scancode: 0x13, extended: false, down: true));
      expect(bridge.mockKeys[1], (
        scancode: 0x13,
        extended: false,
        down: false,
      ));
    },
  );
}
