import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/support_summary.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _newProfile = YqState(
  deviceId: '123456789',
  deviceCode: 'SECRET',
  needsAccessSetup: true,
  allowRemote: false,
  serverUrl: kYqBuiltinServerUrl,
  registrationCode: 'MUST-NOT-COPY',
);

class _Unwritable extends ChangeNotifier implements YqFfiBridge {
  @override
  YqState get state => _newProfile;
  @override
  YqCommandResult saveNetwork({
    required String serverUrl,
    required String registrationCode,
  }) => const YqCommandResult(ok: true);
  @override
  YqCommandResult setAllowRemote(bool enabled) =>
      const YqCommandResult(ok: false);
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

Finder key(String name) => find.byKey(Key(name));
String value(WidgetTester tester, String name) =>
    tester.widget<TextField>(key(name)).controller!.text;

Future<void> tap(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

Future<YqFfiBridge> open(
  WidgetTester tester, {
  YqState state = _newProfile,
  Size size = const Size(1200, 800),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(initialState: state);
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  return bridge;
}

void main() {
  testWidgets(
    'changing team address clears and masks a displayed registration code',
    (tester) async {
      final bridge = await open(tester);
      await tap(tester, find.text('团队自建'));
      final field = key('setup_registration');
      await tester.enterText(key('setup_server_url'), 'https://team.example');
      await tester.enterText(field, 'EXAMPLE');
      expect(tester.widget<TextField>(field).obscureText, isTrue);
      await tap(tester, key('setup_toggle_registration'));
      expect(tester.widget<TextField>(field).obscureText, isFalse);
      await tester.enterText(key('setup_server_url'), 'https://other.example');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(field).obscureText, isTrue);
      expect(value(tester, 'setup_registration'), isEmpty);
      expect(bridge.state.needsAccessSetup, isTrue);
      expect(bridge.state.allowRemote, isFalse);
    },
  );

  testWidgets('system palette follows brightness without losing setup edits', (
    tester,
  ) async {
    tester.binding.platformDispatcher.platformBrightnessTestValue =
        Brightness.light;
    addTearDown(
      tester.binding.platformDispatcher.clearPlatformBrightnessTestValue,
    );
    final bridge = await open(
      tester,
      state: _newProfile.copyWith(themeMode: 'system'),
    );
    await tap(tester, find.text('团队自建'));
    final field = key('setup_server_url');
    await tester.enterText(field, 'https://team.example');
    expect(Theme.of(tester.element(field)).brightness, Brightness.light);
    tester.binding.platformDispatcher.platformBrightnessTestValue =
        Brightness.dark;
    await tester.pumpAndSettle();
    expect(Theme.of(tester.element(field)).brightness, Brightness.dark);
    expect(value(tester, 'setup_server_url'), 'https://team.example');
    expect(bridge.state.needsAccessSetup, isTrue);
  });

  test('release version matches the manifest without a build suffix', () {
    final version = File('pubspec.yaml')
        .readAsLinesSync()
        .singleWhere((s) => s.startsWith('version:'));
    expect(clientVersion, matches(RegExp(r'^\d+\.\d+\.\d+$')));
    expect(version.trim(), 'version: $clientVersion');
  });

  test('pending native setup survives unrelated state updates', () {
    final state = YqState.fromJsonString(
      '{"needsAccessSetup":true,"allowRemote":false}',
    );
    expect(state.copyWith(footerOnline: true).needsAccessSetup, isTrue);
    expect(state.allowRemote, isFalse);
  });

  testWidgets(
    'setup waits for consent, cannot be bypassed by search, and defaults to outbound only',
    (tester) async {
      final bridge = await open(tester);
      expect(key('access_setup'), findsOneWidget);
      expect(key('partner_id_field'), findsNothing);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyK);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      expect(key('quick_connect_search_field'), findsNothing);
      expect(bridge.mockDispatchedCommands, isEmpty);
      await tap(tester, key('setup_finish'));
      expect(bridge.mockDispatchedCommands, [
        {
          'op': 'save_network',
          'serverUrl': kYqBuiltinServerUrl,
          'registrationCode': '',
        },
        {'op': 'toggle_allow_remote', 'enabled': false},
      ]);
      expect(bridge.state.allowRemote, isFalse);
      expect(bridge.state.needsAccessSetup, isFalse);
      expect(key('partner_id_field'), findsOneWidget);
      expect(
        tester.widget<TextButton>(key('copy_share_text_button')).onPressed,
        isNull,
      );
      await tap(tester, key('allow_remote_switch'));
      expect(bridge.mockDispatchedCommands.last['enabled'], isTrue);
      expect(bridge.state.allowRemote, isTrue);
    },
  );

  testWidgets(
    'team setup validates the server, resets the secret, and never grants access after a failed save',
    (tester) async {
      final bridge = await open(tester);
      await tap(tester, find.text('团队自建'));
      expect(value(tester, 'setup_registration'), isEmpty);
      for (final url in [
        'not a host',
        'https://alice:secret@example.org',
        'https://server/?token=secret',
        'https://server:70000',
      ]) {
        await tester.enterText(key('setup_server_url'), url);
        await tap(tester, key('setup_finish'));
        expect(bridge.mockDispatchedCommands, isEmpty);
        expect(key('access_setup'), findsOneWidget);
      }
      await tester.enterText(key('setup_server_url'), 'https://other.example');
      await tester.enterText(key('setup_registration'), 'old');
      await tester.enterText(key('setup_server_url'), 'https://team.example');
      expect(value(tester, 'setup_registration'), isEmpty);
      await tap(tester, key('setup_receive'));
      await tester.enterText(key('setup_registration'), 'invalid');
      await tap(tester, key('setup_finish'));
      expect(find.textContaining('无法保存目录设置'), findsOneWidget);
      expect(bridge.state.needsAccessSetup, isTrue);
      expect(bridge.state.allowRemote, isFalse);
      expect(bridge.mockDispatchedCommands.single['op'], 'save_network');
      await tester.enterText(key('setup_registration'), 'NEW-TEAM');
      await tap(tester, key('setup_finish'));
      expect(bridge.state.serverUrl, 'https://team.example');
      expect(bridge.state.registrationCode, 'NEW-TEAM');
      expect(bridge.state.allowRemote, isTrue);
      expect(key('access_setup'), findsNothing);
    },
  );

  testWidgets(
    'no directory is an explicit option on small screens with large text',
    (tester) async {
      tester.platformDispatcher.textScaleFactorTestValue = 1.35;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final bridge = await open(tester, size: const Size(320, 640));
      await tap(tester, find.text('不使用'));
      await tap(tester, key('setup_finish'));
      expect(bridge.state.serverUrl, isEmpty);
      expect(bridge.state.registrationCode, isEmpty);
      expect(bridge.state.allowRemote, isFalse);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets('unwritable access settings keep the setup screen open', (
    tester,
  ) async {
    final bridge = _Unwritable();
    addTearDown(bridge.dispose);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tap(tester, key('setup_finish'));
    expect(find.textContaining('无法保存本机访问权限'), findsOneWidget);
    expect(key('partner_id_field'), findsNothing);
  });

  testWidgets('changing login or network server clears old credentials', (
    tester,
  ) async {
    final bridge = await open(
      tester,
      state: _newProfile.copyWith(
        needsAccessSetup: false,
        serverUrl: 'https://original.example',
      ),
    );
    await tap(tester, key('account_sidebar_card'));
    await tester.enterText(key('account_password_field'), 'sensitive');
    await tester.enterText(
      key('account_server_url_field'),
      'https://new.example',
    );
    expect(value(tester, 'account_password_field'), isEmpty);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    await tap(tester, key('nav_item_settings'));
    await tap(tester, key('settings_tab_network'));
    expect(value(tester, 'network_reg_code_field'), 'MUST-NOT-COPY');
    await tester.enterText(
      key('network_server_url_field'),
      'https://new.example',
    );
    expect(value(tester, 'network_reg_code_field'), isEmpty);
    await tap(tester, key('save_network_button'));
    expect(bridge.state.registrationCode, isEmpty);
  });

  testWidgets(
    'the support clipboard contains only approved fields, with no automatic export',
    (tester) async {
      final bridge = await open(
        tester,
        state: _newProfile.copyWith(
          needsAccessSetup: false,
          deviceName: 'Private computer',
          serverUrl: 'https://corp.private',
          networkStatus: 'confidential',
          footerStatus: 'Private address',
          ticket: 'YQ1.fake',
        ),
      );
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      String? copied;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = (call.arguments as Map)['text'] as String?;
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );
      await tap(tester, key('nav_item_settings'));
      await tap(tester, key('settings_tab_about'));
      expect(copied, isNull);
      await tap(tester, key('settings_copy_support_btn'));
      expect(copied?.split('\n').first, 'YQdesk $clientVersion');
      expect(copied, contains('团队自建'));
      for (final secret in [
        '123456789',
        'SECRET',
        'MUST-NOT-COPY',
        'Private',
        'corp.private',
        'confidential',
        'YQ1.fake',
      ]) {
        expect(copied, isNot(contains(secret)));
      }
      expect(
        bridge.mockDispatchedCommands.where(
          (c) => c['op'] == 'export_diagnostic_bundle',
        ),
        isEmpty,
      );
      expect(key('settings_licenses_btn'), findsOneWidget);
    },
  );
}
