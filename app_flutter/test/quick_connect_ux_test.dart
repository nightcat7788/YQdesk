import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';
import 'package:yqdesk_flutter/src/widgets/dialogs.dart';

final _search = find.byKey(const Key('quick_connect_search_field'));
final _direct = find.byKey(const Key('quick_connect_direct_action'));

Future<YqFfiBridge> _open(
  WidgetTester tester,
  YqState state, {
  Size size = const Size(840, 640),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(initialState: state);
  addTearDown(bridge.dispose);
  await tester.pumpWidget(
    MaterialApp(
      theme: YqTheme.dark(),
      home: Scaffold(
        body: Builder(
          builder: (context) => TextButton(
            onPressed: () => showDialog<YqCommandResult>(
              context: context,
              builder: (_) => YqQuickConnectDialog(bridge: bridge),
            ),
            child: const Text('Open'),
          ),
        ),
      ),
    ),
  );
  await tester.tap(find.text('Open'));
  await tester.pumpAndSettle();
  return bridge;
}

Iterable<Map<String, dynamic>> _connects(YqFfiBridge bridge) =>
    bridge.mockDispatchedCommands.where((e) => e['op'] == 'connect');

YqState _catalog() => YqState(
  deviceId: '000 000 001',
  devices: List.generate(
    20,
    (i) => YqDeviceItem(
      id: '${100000000 + i}',
      name: 'Workstation ${i.toString().padLeft(2, '0')}',
      platform: 'Windows',
      online: true,
      controlled: false,
      tags: i == 19 ? ['设计'] : [],
    ),
  ),
);

void main() {
  testWidgets(
    'keyboard selection scrolls with the active row and Enter uses that target',
    (tester) async {
      final bridge = await _open(tester, _catalog());
      for (var i = 0; i < 15; i++) {
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
        await tester.pump();
      }
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_item_100000014')).hitTestable(),
        findsOneWidget,
      );
      expect(find.text('15 / 20'), findsOneWidget);
      expect(_connects(bridge), isEmpty);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], '100000014');
    },
  );

  testWidgets(
    'refining a search resets selection and no-match Enter never connects',
    (tester) async {
      final bridge = await _open(tester, _catalog());
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
      await tester.enterText(_search, 'missing');
      await tester.pumpAndSettle();
      expect(find.text('未找到匹配设备'), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      expect(_connects(bridge), isEmpty);
      await tester.tap(find.byTooltip('清空'));
      await tester.pumpAndSettle();
      expect(find.text('1 / 20'), findsOneWidget);
      await tester.enterText(_search, '设计 Workstation');
      await tester.pumpAndSettle();
      expect(find.text('1 / 1'), findsOneWidget);
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], '100000019');
    },
  );

  testWidgets('grouped ID wins over an unrelated matching device alias', (
    tester,
  ) async {
    final bridge = await _open(
      tester,
      const YqState(
        devices: [
          YqDeviceItem(
            id: '111222333',
            name: 'Label 123456789',
            platform: 'Linux',
            online: true,
            controlled: false,
          ),
        ],
      ),
    );
    await tester.enterText(_search, '123-456-789');
    await tester.pumpAndSettle();
    expect(_direct, findsOneWidget);
    expect(_connects(bridge), isEmpty);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pumpAndSettle();
    expect(_connects(bridge).single['target'], '123456789');
  });

  testWidgets(
    'local IDs and invalid tickets are rejected, pasted codes are hidden and retained',
    (tester) async {
      final bridge = await _open(
        tester,
        _catalog(),
        size: const Size(320, 260),
      );
      for (final value in ['000-000-001', 'YQ1.']) {
        await tester.enterText(_search, value);
        await tester.pumpAndSettle();
        expect(_direct, findsNothing);
        await tester.sendKeyEvent(LogicalKeyboardKey.enter);
        expect(_connects(bridge), isEmpty);
      }
      await tester.enterText(_search, '设备 ID：123 456 789 验证码：Z9K5');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(_search).obscureText, isTrue);
      expect(_connects(bridge), isEmpty);
      await tester.tap(_direct);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], '123456789');
      expect(_connects(bridge).single['code'], 'Z9K5');
    },
  );

  testWidgets(
    'legacy links hide codes and use the same parser as the home form',
    (tester) async {
      final bridge = await _open(tester, _catalog());
      await tester.enterText(_search, 'yq1://123456789?code=hello%2Bworld');
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(_search).obscureText, isTrue);
      await tester.tap(_direct);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], '123456789');
      expect(_connects(bridge).single['code'], 'hello+world');
    },
  );

  testWidgets(
    'a ticket stays masked on a short screen until the user confirms it',
    (tester) async {
      final bridge = await _open(
        tester,
        _catalog(),
        size: const Size(320, 174),
      );
      const ticket = 'YQ1.dGlja2V0';
      await tester.enterText(_search, ticket);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(_search).obscureText, isTrue);
      expect(
        find
            .textContaining(ticket, findRichText: true, skipOffstage: true)
            .evaluate()
            .where((e) => e.widget is Text),
        isEmpty,
      );
      expect(_connects(bridge), isEmpty);
      await tester.sendKeyEvent(LogicalKeyboardKey.numpadEnter);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], ticket);
    },
  );

  testWidgets(
    'a bare exact ID keeps its known LAN route and repeated entries appear once',
    (tester) async {
      const peer = YqLanDevice(
        id: 'lan:Station',
        endpointId: 'host',
        shortId: '123456789',
        name: 'Studio',
        accountBound: true,
      );
      final bridge = await _open(
        tester,
        YqState(devices: [peer.toDeviceItem()], lanDevices: const [peer]),
      );
      expect(find.text('1 / 1'), findsOneWidget);
      await tester.enterText(_search, '123 456 789');
      await tester.pumpAndSettle();
      await tester.tap(_direct);
      await tester.pumpAndSettle();
      expect(_connects(bridge).single['target'], 'lan:Station');
    },
  );

  testWidgets(
    'password-required LAN device still asks for credentials and cancellation restores search',
    (tester) async {
      final bridge = await _open(
        tester,
        const YqState(
          security: YqSecurityState(accountRequirePassword: true),
          devices: [
            YqDeviceItem(
              id: '123456789',
              name: 'Studio',
              platform: 'Windows',
              online: true,
              controlled: false,
              isLan: true,
              accountBound: true,
              lanTarget: 'lan:Station',
            ),
          ],
        ),
      );
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(_connects(bridge), isEmpty);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(_search).focusNode!.hasFocus, isTrue);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(_search, findsNothing);
      expect(_connects(bridge), isEmpty);
    },
  );
}
