import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

const _phones = TargetPlatformVariant({
  TargetPlatform.android,
  TargetPlatform.iOS,
});
const _desktops = TargetPlatformVariant({
  TargetPlatform.windows,
  TargetPlatform.linux,
  if (bool.fromEnvironment('YQ_MAC_CONTROL')) TargetPlatform.macOS,
});

Future<YqFfiBridge> _start(WidgetTester tester, Size size) async {
  final bridge = YqFfiBridge.mock(
    initialState: const YqState(
      deviceId: '310031137',
      session: YqSessionState(
        phase: YqSessionPhase.connected,
        frameSeq: 1,
        peerLabel: '测试主机',
        width: 1920,
        height: 1080,
      ),
    ),
  );
  addTearDown(bridge.dispose);
  tester.view.devicePixelRatio = 1.0;
  tester.view.physicalSize = size;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  return bridge;
}

Future<void> _tap(WidgetTester tester, String id) async {
  final button = find.byKey(Key(id));
  await tester.ensureVisible(button);
  await tester.tap(button);
  await tester.pumpAndSettle();
}

void main() {
  setUp(mockDesktopTexture);
  testWidgets('the phone dock and keybar toggle the same native keyboard', (
    tester,
  ) async {
    final bridge = await _start(tester, const Size(320, 700));
    expect(tester.testTextInput.isVisible, isFalse);
    await _tap(tester, 'narrow_ime_btn');
    expect(tester.testTextInput.isVisible, isTrue);
    expect(find.text('收起'), findsOneWidget);

    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '  你好',
        selection: TextSelection.collapsed(offset: 4),
      ),
    );
    await tester.pump();
    expect(bridge.mockSentTexts, ['你好']);
    await _tap(tester, 'narrow_keybar_btn');
    expect(find.text('收起键盘'), findsOneWidget);
    await _tap(tester, 'keybar_ime_btn');
    expect(tester.testTextInput.isVisible, isFalse);
    await _tap(tester, 'keybar_ime_btn');
    expect(tester.testTextInput.isVisible, isTrue);
    await _tap(tester, 'keybar_close_btn');
    await _tap(tester, 'narrow_ime_btn');
    expect(tester.testTextInput.isVisible, isFalse);
    expect(bridge.mockSentTexts, ['你好']);
    expect(tester.takeException(), isNull);
  }, variant: _phones);

  testWidgets(
    'system keyboard dismissal and lost control reset the mobile toggle',
    (tester) async {
      final bridge = await _start(tester, const Size(390, 844));
      await _tap(tester, 'narrow_ime_btn');
      tester.view.viewInsets = const FakeViewPadding(bottom: 300);
      await tester.pumpAndSettle();
      expect(find.text('收起'), findsOneWidget);
      tester.view.resetViewInsets();
      await tester.pumpAndSettle();
      expect(find.text('键盘'), findsOneWidget);

      await _tap(tester, 'narrow_ime_btn');
      expect(tester.testTextInput.isVisible, isTrue);
      tester.testTextInput.closeConnection();
      await tester.pumpAndSettle();
      expect(find.text('键盘'), findsOneWidget);
      await _tap(tester, 'narrow_ime_btn');
      expect(tester.testTextInput.isVisible, isTrue);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(readOnly: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.testTextInput.isVisible, isFalse);
      expect(find.byKey(const Key('narrow_ime_btn')), findsNothing);
      tester.view.physicalSize = const Size(1024, 768);
      await tester.pumpAndSettle();
      await _tap(tester, 'hud_floating_ball');
      expect(find.byKey(const Key('hud_action_soft_keyboard')), findsNothing);
    },
    variant: _phones,
  );

  testWidgets('wide mobile sessions expose the same toggle in the HUD', (
    tester,
  ) async {
    await _start(tester, const Size(1024, 768));
    expect(find.byKey(const Key('narrow_ime_btn')), findsNothing);
    await _tap(tester, 'hud_floating_ball');
    await _tap(tester, 'hud_action_soft_keyboard');
    expect(tester.testTextInput.isVisible, isTrue);
    await _tap(tester, 'hud_floating_ball');
    expect(find.text('收起键盘'), findsOneWidget);
    await _tap(tester, 'hud_action_soft_keyboard');
    expect(tester.testTextInput.isVisible, isFalse);
  }, variant: _phones);

  testWidgets(
    'narrow desktops retain IME and shortcut keys without a keyboard toggle',
    (tester) async {
      final bridge = await _start(tester, const Size(390, 844));
      expect(find.byKey(const Key('narrow_ime_btn')), findsNothing);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好',
          selection: TextSelection.collapsed(offset: 4),
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好']);
      await _tap(tester, 'narrow_keybar_btn');
      expect(find.byKey(const Key('keybar_key_esc')), findsOneWidget);
      expect(find.byKey(const Key('keybar_ime_btn')), findsNothing);
      tester.view.physicalSize = const Size(1024, 768);
      await tester.pumpAndSettle();
      await _tap(
        tester,
        defaultTargetPlatform == TargetPlatform.linux
            ? 'hud_floating_ball'
            : 'session_controls',
      );
      expect(find.byKey(const Key('hud_action_soft_keyboard')), findsNothing);
    },
    variant: _desktops,
  );
}
