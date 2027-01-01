import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Future<YqFfiBridge> _open(
  WidgetTester tester,
  List<YqDeviceItem> devices, {
  bool compact = false,
}) async {
  final bridge = YqFfiBridge.mock(
    initialState: YqState(deviceId: '200300400', devices: devices),
  );
  addTearDown(bridge.dispose);
  tester.view.physicalSize = compact
      ? const Size(360, 800)
      : const Size(1280, 860);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  await tester.tap(
    compact ? find.text('我的设备') : find.byKey(const Key('nav_item_devices')),
  );
  await tester.pumpAndSettle();
  return bridge;
}

void main() {
  for (final view in ['grid', 'list']) {
    testWidgets('large $view builds and retains only viewport rows', (
      tester,
    ) async {
      final devices = List.generate(
        500,
        (i) => YqDeviceItem(
          id: '${600000000 + i}',
          name: '工作站 ${i.toString().padLeft(3, '0')}',
          platform: 'windows',
          online: true,
          controlled: false,
          healthSummary: i.isEven ? '8核 · 可用内存 8 GB' : '',
        ),
      );
      await _open(tester, devices);
      if (view == 'grid') {
        await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
        await tester.pumpAndSettle();
      }
      expect(find.byKey(Key('devices_${view}_view')), findsOneWidget);
      expect(
        find.byKey(const Key('devices_list_header')),
        view == 'list' ? findsOneWidget : findsNothing,
      );

      // Include cached and offstage widgets so clipping 500 live cards
      // cannot pass the same test as building a few visible rows.
      final cardKey = RegExp(r'^device_card_\d+$');
      final mounted = find.byWidgetPredicate(
        (w) =>
            w.key is ValueKey<String> &&
            cardKey.hasMatch((w.key! as ValueKey<String>).value),
        skipOffstage: false,
      );
      final first = find.byKey(
        const Key('device_card_600000000'),
        skipOffstage: false,
      );
      final last = find.byKey(
        const Key('device_card_600000499'),
        skipOffstage: false,
      );
      expect(first, findsOneWidget);
      expect(last, findsNothing);
      expect(mounted.evaluate().length, inInclusiveRange(1, 30));

      await tester.drag(
        find.byKey(const Key('devices_scroll_view')),
        const Offset(0, -2600),
      );
      await tester.pumpAndSettle();
      expect(first, findsNothing);
      expect(mounted.evaluate().length, inInclusiveRange(1, 30));

      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyF);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      final search = find.byKey(const Key('devices_search_field'));
      expect(search.hitTestable(), findsOneWidget);
      await tester.enterText(search, '600000499');
      await tester.pumpAndSettle();
      expect(last, findsOneWidget);
      expect(mounted, findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  }

  testWidgets('a compact card opens the LAN code dialog with one tap', (
    tester,
  ) async {
    final bridge = await _open(tester, const [
      YqDeviceItem(
        id: 'lan:ZGVza3RvcA==',
        name: '会议室',
        platform: 'windows',
        online: true,
        controlled: false,
        isLan: true,
        lanAddr: '192.168.31.92:65057',
      ),
    ], compact: true);
    expect(find.byKey(const Key('devices_grid_view')), findsOneWidget);
    expect(find.text('局域网已发现'), findsOneWidget);
    expect(find.text('局域网直连'), findsNothing);
    await tester.tap(find.text('会议室'));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
    expect(bridge.state.session.phase, YqSessionPhase.idle);
  });
}
