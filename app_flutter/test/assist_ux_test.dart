import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Finder byKey(String name) => find.byKey(Key(name));

Future<YqFfiBridge> open(
  WidgetTester tester, {
  Size size = const Size(1280, 820),
  YqState? state,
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

Iterable<Map<String, dynamic>> connects(YqFfiBridge b) =>
    b.mockDispatchedCommands.where((c) => c['op'] == 'connect');

void main() {
  final target = byKey('partner_id_field');
  final code = byKey('partner_code_field');
  final connect = byKey('connect_partner_button');

  testWidgets(
    'phone offers connect immediately, share jump, and global search',
    (tester) async {
      await open(tester, size: const Size(360, 800));
      expect(connect.hitTestable(), findsOneWidget);
      expect(target.hitTestable(), findsOneWidget);
      await tester.tap(byKey('jump_to_local'));
      await tester.pumpAndSettle();
      expect(byKey('copy_device_id_button').hitTestable(), findsOneWidget);
      expect(byKey('assist_qr_btn').hitTestable(), findsOneWidget);
      await tester.tap(byKey('global_quick_connect_btn'));
      await tester.pumpAndSettle();
      expect(byKey('quick_connect_search_field'), findsOneWidget);
    },
  );

  testWidgets(
    'empty, malformed and local targets stay in the form with an actionable error',
    (tester) async {
      final bridge = await open(tester);
      for (final value in ['', '618 102', '482-910-635', 'YQ1.']) {
        await tester.enterText(target, value);
        await tester.tap(connect);
        await tester.pumpAndSettle();
        expect(
          tester.widget<TextField>(target).decoration!.errorText,
          isNotEmpty,
        );
        expect(tester.widget<TextField>(target).focusNode!.hasFocus, isTrue);
        expect(connects(bridge), isEmpty);
      }
      await tester.enterText(target, '619 204 831');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(target).decoration!.errorText, isNull);
    },
  );

  testWidgets(
    'changing devices clears and hides the old password, formatting the same ID keeps it',
    (tester) async {
      await open(tester);
      await tester.enterText(target, '619204831');
      await tester.enterText(code, 'prior-code');
      await tester.tap(byKey('toggle_partner_code'));
      await tester.pumpAndSettle();
      await tester.enterText(target, '619 204 831');
      expect(tester.widget<TextField>(code).controller!.text, 'prior-code');
      await tester.enterText(target, '738491205');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(code).controller!.text, isEmpty);
      expect(tester.widget<TextField>(code).obscureText, isTrue);
      await tester.enterText(target, 'yq1://619204831?code=NEW123');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(code).controller!.text, 'NEW123');
      expect(tester.widget<TextField>(target).controller!.text, '619204831');
      await tester.tap(byKey('clear_partner_button'));
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(code).controller!.text, isEmpty);
      expect(tester.widget<TextField>(target).controller!.text, isEmpty);
    },
  );

  testWidgets(
    'a recent-device shortcut never forwards a different device password',
    (tester) async {
      final bridge = await open(tester);
      await tester.enterText(target, '738 491 205');
      await tester.enterText(code, 'must-not-leak');
      await tester.pumpAndSettle();
      await tester.tap(byKey('recent_device_card_619204831'));
      await tester.pumpAndSettle();
      final request = connects(bridge).single;
      expect(request['target'], '619204831');
      expect(request['code'], isEmpty);
    },
  );

  testWidgets(
    'view-only connection never promotes access through a file or terminal shortcut',
    (tester) async {
      final bridge = await open(tester);
      await tester.enterText(target, '619-204-831');
      await tester.tap(find.text('仅观看'));
      await tester.pumpAndSettle();
      expect(byKey('partner_files_button'), findsNothing);
      expect(byKey('partner_terminal_button'), findsNothing);
      await tester.tap(connect);
      await tester.pumpAndSettle();
      final request = connects(bridge).single;
      expect(request['permission'], 'view');
      expect(request['headlessFiles'], isFalse);
      expect(request['headlessTerminal'], isFalse);
    },
  );

  for (final files in [true, false]) {
    testWidgets(
      'direct ${files ? "file" : "terminal"} action sends only its selected session type',
      (tester) async {
        final bridge = await open(tester);
        await tester.enterText(target, '619-204-831');
        await tester.enterText(code, 'TST123');
        await tester.pumpAndSettle();
        await tester.tap(
          byKey(files ? 'partner_files_button' : 'partner_terminal_button'),
        );
        await tester.pumpAndSettle();
        final request = connects(bridge).single;
        expect(request['target'], '619204831');
        expect(request['code'], 'TST123');
        expect(request['permission'], 'control');
        expect(request['headlessFiles'], files);
        expect(request['headlessTerminal'], !files);
      },
    );
  }

  testWidgets(
    'a bound account device requiring a password cannot start an empty-code transfer',
    (tester) async {
      final bridge = await open(
        tester,
        state: const YqState(
          account: YqAccountState(requirePassword: true),
          devices: [
            YqDeviceItem(
              id: '619204831',
              name: 'Station',
              platform: 'Linux',
              online: true,
              controlled: false,
              accountBound: true,
            ),
          ],
        ),
      );
      await tester.enterText(target, '619204831');
      await tester.tap(byKey('partner_files_button'));
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(code).decoration!.errorText, isNotEmpty);
      expect(connects(bridge), isEmpty);
    },
  );

  testWidgets('an incomplete invitation is masked and cannot start a session', (
    tester,
  ) async {
    final bridge = await open(tester);
    for (final raw in ['yq1://abc?code=private', 'password:secret.example']) {
      await tester.enterText(target, raw);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(target).obscureText, isTrue);
      await tester.tap(connect);
      await tester.pumpAndSettle();
      expect(
        tester.widget<TextField>(target).decoration!.errorText,
        isNotEmpty,
      );
      expect(connects(bridge), isEmpty);
    }
  });

  testWidgets('late clipboard responses cannot replace newer input', (
    tester,
  ) async {
    await open(tester);
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final clipboard = Completer<Map<String, String>>();
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.getData') return clipboard.future;
      return null;
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
    );
    await tester.tap(byKey('paste_partner_button'));
    await tester.enterText(target, '619204831');
    await tester.enterText(code, 'new-code');
    clipboard.complete({'text': 'yq1://123456789?code=OLD123'});
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(target).controller!.text, '619204831');
    expect(tester.widget<TextField>(code).controller!.text, 'new-code');
  });

  testWidgets('clipboard failure does not report a successful copy', (
    tester,
  ) async {
    await open(tester);
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        throw PlatformException(code: 'denied');
      }
      return null;
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
    );
    await tester.tap(byKey('copy_device_id_button'));
    await tester.pumpAndSettle();
    expect(find.textContaining('无法写入剪贴板'), findsOneWidget);
    expect(find.text('✓ 已复制'), findsNothing);
  });
}
