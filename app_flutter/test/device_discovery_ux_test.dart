import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _devices = [
  YqDeviceItem(
    id: '619204831',
    name: '工作室',
    alias: 'East',
    hostname: 'WS-07',
    tags: ['渲染'],
    platform: 'Windows',
    isLan: true,
    lanAddr: '192.168.1.24:2288',
    gnbIp: '10.1.1.7',
    online: true,
    controlled: false,
  ),
  YqDeviceItem(
    id: '831204619',
    name: '构建机',
    tags: ['渲染'],
    platform: 'Linux',
    online: false,
    controlled: false,
  ),
  YqDeviceItem(
    id: '102030405',
    name: '办公室',
    platform: 'Windows',
    online: true,
    controlled: false,
  ),
];

Future<void> _openDevices(WidgetTester tester, {bool compact = false}) async {
  final bridge = YqFfiBridge.mock(
    initialState: const YqState(deviceId: '200300400', devices: _devices),
  );
  addTearDown(bridge.dispose);
  tester.view.physicalSize = compact
      ? const Size(360, 800)
      : const Size(1280, 920);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  await tester.tap(
    compact ? find.text('我的设备') : find.byKey(const Key('nav_item_devices')),
  );
  await tester.pumpAndSettle();
}

void main() {
  final search = find.byKey(const Key('devices_search_field'));

  testWidgets(
    'matches grouped IDs in order and combines terms across device fields',
    (tester) async {
      await _openDevices(tester);
      for (final query in [
        '619\u2009204\u00a0831',
        '619-204-831  渲染',
        'wIN  渲染  192.168.1.24',
        'east WS-07 10.1.1.7',
      ]) {
        await tester.enterText(search, query);
        await tester.pumpAndSettle();
        expect(find.text('匹配 1 台'), findsOneWidget, reason: query);
        expect(
          find.byKey(const Key('device_more_menu_619204831')),
          findsOneWidget,
        );
        expect(
          find.byKey(const Key('device_more_menu_831204619')),
          findsNothing,
        );
      }
    },
  );

  testWidgets(
    'keyboard search selects existing text and Escape keeps filters intact',
    (tester) async {
      await _openDevices(tester);
      await tester.tap(find.byKey(const Key('devices_filter_online')));
      await tester.pumpAndSettle();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyF);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      final field = tester.widget<TextField>(search);
      expect(field.focusNode!.hasFocus, isTrue);
      await tester.enterText(search, 'east');
      await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyF);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
      await tester.pumpAndSettle();
      expect(field.controller!.selection.textInside('east'), 'east');
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(field.controller!.text, isEmpty);
      expect(find.text('匹配 2 台'), findsOneWidget);
      expect(find.byKey(const Key('device_more_menu_831204619')), findsNothing);
    },
  );

  testWidgets(
    'small screen can clear the query independently and recover from empty filters',
    (tester) async {
      await _openDevices(tester, compact: true);
      await tester.tap(find.byKey(const Key('devices_filter_lan')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_tag_filter_渲染')));
      await tester.pumpAndSettle();
      await tester.enterText(search, 'Linux');
      await tester.pumpAndSettle();
      expect(find.text('没有匹配“Linux”的设备'), findsOneWidget);
      await tester.tap(find.byKey(const Key('devices_clear_search')));
      await tester.pumpAndSettle();
      expect(find.text('匹配 1 台'), findsOneWidget);
      await tester.enterText(search, 'Linux');
      await tester.pumpAndSettle();
      final reset = find.byKey(const Key('devices_reset_filters'));
      await tester.ensureVisible(reset);
      await tester.pumpAndSettle();
      await tester.tap(reset);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(search).controller!.text, isEmpty);
      expect(reset, findsNothing);
      for (final device in _devices) {
        expect(
          find.byKey(Key('device_more_menu_${device.id}')),
          findsOneWidget,
        );
      }
      expect(tester.takeException(), isNull);
    },
  );
}
