import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/settings_screen.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

class _RejectPolicy extends ChangeNotifier implements YqFfiBridge {
  @override
  YqState get state => const YqState();

  @override
  dynamic noSuchMethod(Invocation invocation) {
    if (invocation.memberName == #saveSecurity) {
      notifyListeners();
      return const YqCommandResult(ok: false);
    }
    return super.noSuchMethod(invocation);
  }
}

void main() {
  Finder byKey(String name) => find.byKey(Key(name));

  Future<void> tap(WidgetTester tester, String key) async {
    final item = byKey(key);
    await tester.ensureVisible(item);
    await tester.pumpAndSettle();
    await tester.tap(item);
    await tester.pumpAndSettle();
  }

  Future<YqFfiBridge> open(WidgetTester tester, String name) async {
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        machineAlias: '客厅',
        serverUrl: 'https://saved.example',
        registrationCode: 'SAVED',
      ),
    );
    addTearDown(bridge.dispose);
    tester.view.physicalSize = const Size(1200, 850);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();
    await tap(tester, 'nav_item_settings');
    await tap(tester, 'settings_tab_$name');
    return bridge;
  }

  String text(WidgetTester tester, String key) =>
      tester.widget<TextField>(byKey(key)).controller!.text;

  testWidgets('leaving settings requires an explicit choice for drafts', (
    tester,
  ) async {
    final bridge = await open(tester, 'machine');
    await tester.enterText(byKey('machine_alias_field'), 'New name');
    await tap(tester, 'nav_item_assist');
    await tap(tester, 'settings_keep_editing');
    expect(text(tester, 'machine_alias_field'), 'New name');
    await tap(tester, 'nav_item_assist');
    await tap(tester, 'settings_discard_changes');
    expect(byKey('partner_id_field'), findsOneWidget);
    expect(bridge.state.machineAlias, '客厅');
    await tap(tester, 'nav_item_settings');
    expect(text(tester, 'machine_alias_field'), '客厅');
  });

  testWidgets('canceling a quick connection protects an unsaved draft', (
    tester,
  ) async {
    final bridge = await open(tester, 'machine');
    await tester.enterText(byKey('machine_alias_field'), 'Draft');
    await tap(tester, 'global_quick_connect_btn');
    await tester.enterText(byKey('quick_connect_search_field'), '123456789');
    await tester.pumpAndSettle();
    await tap(tester, 'quick_connect_direct_action');
    await tap(tester, 'settings_keep_editing');
    expect(text(tester, 'quick_connect_search_field'), '123456789');
    expect(
      bridge.mockDispatchedCommands.any((c) => c['op'] == 'connect'),
      isFalse,
    );
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(text(tester, 'machine_alias_field'), 'Draft');
  });

  testWidgets('password fields clear only after a successful update', (
    tester,
  ) async {
    await open(tester, 'security');
    await tester.enterText(byKey('settings_new_password'), 'a long password');
    await tap(tester, 'settings_update_password');
    expect(text(tester, 'settings_new_password'), 'a long password');
    await tester.enterText(
      byKey('settings_confirm_password'),
      'a long password',
    );
    await tap(tester, 'settings_update_password');
    expect(text(tester, 'settings_new_password'), isEmpty);
    expect(text(tester, 'settings_confirm_password'), isEmpty);
    await tap(tester, 'nav_item_assist');
    expect(byKey('partner_id_field'), findsOneWidget);
  });

  testWidgets(
    'rejected alias stays editable until reset to latest saved value',
    (tester) async {
      final bridge = await open(tester, 'machine');
      await tester.enterText(byKey('machine_alias_field'), '');
      await tap(tester, 'save_alias_button');
      expect(find.text('设备别名不能为空'), findsOneWidget);
      bridge.setMockState(bridge.state.copyWith(machineAlias: '书房'));
      await tester.pumpAndSettle();
      expect(text(tester, 'machine_alias_field'), isEmpty);
      bridge.clearMockInputLogs();
      await tap(tester, 'discard_alias_button');
      expect(text(tester, 'machine_alias_field'), '书房');
      expect(find.text('设备别名不能为空'), findsNothing);
      expect(byKey('alias_unsaved_badge'), findsNothing);
      expect(bridge.mockDispatchedCommands, isEmpty);
      await tester.enterText(byKey('machine_alias_field'), '书房电脑');
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pumpAndSettle();
      expect(bridge.state.machineAlias, '书房电脑');
      expect(byKey('alias_unsaved_badge'), findsNothing);
    },
  );

  testWidgets('account switches never commit a pending terminal policy', (
    tester,
  ) async {
    final bridge = await open(tester, 'security');
    await tap(tester, 'security_allow_terminal_tile');
    await tap(tester, 'security_account_auto_trust');
    expect(bridge.state.security.accountAutoTrust, isFalse);
    expect(bridge.state.security.allowTerminal, isTrue);
    expect(byKey('security_unsaved_badge'), findsOneWidget);
    await tap(tester, 'discard_security_button');
    expect(bridge.state.security.accountAutoTrust, isFalse);
    expect(byKey('security_unsaved_badge'), findsNothing);
    await tap(tester, 'security_allow_terminal_tile');
    await tap(tester, 'save_security_button');
    expect(bridge.state.security.allowTerminal, isFalse);
    expect(bridge.state.security.accountAutoTrust, isFalse);
    expect(byKey('security_unsaved_badge'), findsNothing);
  });

  testWidgets('failed policy save keeps draft and reports failure', (
    tester,
  ) async {
    final bridge = _RejectPolicy();
    addTearDown(bridge.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListenableBuilder(
            listenable: bridge,
            builder: (_, child) => SettingsScreen(
              bridge: bridge,
              section: YqSettingsSection.security,
              onSectionChanged: (_) {},
              themeMode: ThemeMode.light,
              onThemeModeChanged: (_) {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tap(tester, 'security_allow_terminal_tile');
    await tap(tester, 'save_security_button');
    expect(find.text('保存失败，请重试'), findsOneWidget);
    expect(byKey('security_unsaved_badge'), findsOneWidget);
    expect(
      tester.widget<YqCheckTile>(byKey('security_allow_terminal_tile')).value,
      isFalse,
    );
    await tap(tester, 'security_allow_terminal_tile');
    expect(byKey('security_unsaved_badge'), findsNothing);
  });

  testWidgets(
    'network and OpenGNB can discard independently without reconnecting',
    (tester) async {
      final bridge = await open(tester, 'network');
      tester.view.physicalSize = const Size(360, 800);
      await tester.pumpAndSettle();
      await tester.enterText(byKey('network_server_url_field'), 'bad url');
      await tester.enterText(byKey('network_reg_code_field'), 'DRAFT');
      await tap(tester, 'save_network_button');
      expect(byKey('network_unsaved_badge'), findsOneWidget);
      final initial = text(tester, 'gnb_index_addr_field');
      await tester.enterText(byKey('gnb_index_addr_field'), 'staging/9999');
      await tester.pumpAndSettle();
      bridge.clearMockInputLogs();
      await tap(tester, 'discard_network_button');
      expect(text(tester, 'network_server_url_field'), 'https://saved.example');
      expect(text(tester, 'network_reg_code_field'), 'SAVED');
      expect(byKey('network_unsaved_badge'), findsNothing);
      expect(text(tester, 'gnb_index_addr_field'), 'staging/9999');
      await tap(tester, 'discard_gnb_button');
      expect(text(tester, 'gnb_index_addr_field'), initial);
      expect(bridge.mockDispatchedCommands, isEmpty);
      expect(tester.takeException(), isNull);
    },
  );
}
