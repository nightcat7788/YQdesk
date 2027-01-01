import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/settings_screen.dart';

class _RejectSave extends ChangeNotifier implements YqFfiBridge {
  @override
  YqState get state => const YqState();
  @override
  YqColorMode get defaultColorMode => YqColorMode.yuv420;
  @override
  int get defaultTargetFps => 60;
  @override
  bool get defaultGamepadAutoEnable => false;
  @override
  YqCommandResult displayRecoveryStatus() => const YqCommandResult(ok: true);
  @override
  YqCommandResult saveHostVideoPreferences({
    bool? prioritizeMotion,
    bool? adaptiveText,
  }) => const YqCommandResult(ok: false, message: '无法写入设置');
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  final motion = find.byKey(const Key('settings_prioritize_motion'));
  final text = find.byKey(const Key('settings_adaptive_text'));
  Future<void> open(WidgetTester tester, YqFfiBridge bridge) async {
    addTearDown(bridge.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListenableBuilder(
            listenable: bridge,
            builder: (_, child) => SettingsScreen(
              bridge: bridge,
              section: YqSettingsSection.general,
              onSectionChanged: (_) {},
              themeMode: ThemeMode.light,
              onThemeModeChanged: (_) {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  Future<void> tap(WidgetTester tester, Finder finder) async {
    await tester.ensureVisible(finder);
    await tester.pumpAndSettle();
    await tester.tap(finder);
    await tester.pumpAndSettle();
  }

  testWidgets(
    'host experiments are opt-in, independent and survive unrelated updates',
    (tester) async {
      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final bridge = YqFfiBridge.mock(initialState: YqState.fromJson({}));
      await open(tester, bridge);
      bridge.clearMockInputLogs();
      expect(tester.widget<SwitchListTile>(motion).value, isFalse);
      expect(tester.widget<SwitchListTile>(text).value, isFalse);
      await tap(tester, motion);
      expect(bridge.state.prioritizeMotion, isTrue);
      expect(bridge.state.adaptiveText, isFalse);
      await tap(tester, text);
      expect(bridge.state.prioritizeMotion, isTrue);
      expect(bridge.state.adaptiveText, isTrue);
      await tap(tester, motion);
      expect(bridge.mockDispatchedCommands, [
        {'op': 'save_ui_preferences', 'prioritizeMotion': true},
        {'op': 'save_ui_preferences', 'adaptiveText': true},
        {'op': 'save_ui_preferences', 'prioritizeMotion': false},
      ]);
      bridge.saveThemeMode(ThemeMode.dark);
      await tester.pumpAndSettle();
      expect(bridge.state.adaptiveText, isTrue);
      expect(bridge.state.prioritizeMotion, isFalse);
      expect(tester.takeException(), isNull);
    },
    variant: windows,
  );

  testWidgets('delegated sessions show saved choices and disable experiments', (
    tester,
  ) async {
    final state = YqState.fromJson({
      'prioritizeMotion': true,
      'adaptiveText': true,
      'service': {'running': true},
    });
    await open(tester, YqFfiBridge.mock(initialState: state));
    for (final item in [motion, text]) {
      final tile = tester.widget<SwitchListTile>(item);
      expect(tile.value, isTrue);
      expect(tile.onChanged, isNull);
    }
  }, variant: windows);

  testWidgets('failed save preserves the last confirmed value', (tester) async {
    await open(tester, _RejectSave());
    await tap(tester, motion);
    expect(find.text('无法写入设置'), findsOneWidget);
    expect(tester.widget<SwitchListTile>(motion).value, isFalse);
  }, variant: windows);

  testWidgets('non-Windows settings omit desktop host experiments', (
    tester,
  ) async {
    await open(tester, YqFfiBridge.mock(initialState: const YqState()));
    expect(motion, findsNothing);
    expect(text, findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));
}
