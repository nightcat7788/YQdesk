import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Finder _key(String value) => find.byKey(Key(value));

Future<YqFfiBridge> _home(
  WidgetTester tester, {
  Size size = const Size(1280, 800),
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

YqRecentDevice _recent(int index) {
  final id = '10000000$index';
  return YqRecentDevice(
    id: id,
    displayId: formatGroupedDeviceId(id),
    name: '工作站 $index',
    platform: 'Windows',
    online: true,
  );
}

void main() {
  final target = _key('partner_id_field');
  final code = _key('partner_code_field');
  final local = _key('assist_local_device_card');
  final partner = _key('assist_partner_connect_card');
  final recent = _key('recent_devices_grid');

  testWidgets('local info jump and Escape move focus without enabling access', (
    tester,
  ) async {
    final bridge = await _home(
      tester,
      size: const Size(360, 640),
      state: const YqState(allowRemote: false),
    );
    final jump = _key('jump_to_local');
    await tester.tap(jump);
    await tester.pumpAndSettle();
    expect(FocusManager.instance.primaryFocus?.debugLabel, 'assist_local');
    expect(find.textContaining('本机未开启被控'), findsOneWidget);
    expect(bridge.state.allowRemote, isFalse);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(FocusManager.instance.primaryFocus?.debugLabel, 'assist_jump');
    expect(jump.hitTestable(), findsOneWidget);
    expect(bridge.state.allowRemote, isFalse);
    expect(tester.takeException(), isNull);
  });

  testWidgets('reduced motion jumps to the local controls in a single frame', (
    tester,
  ) async {
    final platform = tester.binding.platformDispatcher;
    platform.accessibilityFeaturesTestValue = const FakeAccessibilityFeatures(
      disableAnimations: true,
    );
    addTearDown(platform.clearAccessibilityFeaturesTestValue);
    final bridge = await _home(tester, size: const Size(360, 720));
    bridge.clearMockInputLogs();
    await tester.tap(_key('jump_to_local'));
    await tester.pump();
    expect(_key('copy_device_id_button').hitTestable(), findsOneWidget);
    expect(bridge.mockDispatchedCommands, isEmpty);
  });

  for (final size in [const Size(360, 800), const Size(1280, 800)]) {
    testWidgets('recent devices stay compact and expand at $size', (
      tester,
    ) async {
      final phone = size.width == 360;
      await _home(
        tester,
        size: size,
        state: YqState(
          themeMode: phone ? 'light' : 'dark',
          recentDevices: List.generate(8, _recent),
        ),
      );
      final first = _key('recent_device_card_100000000');
      expect(first.hitTestable(), findsOneWidget);
      expect(_key('connect_partner_button').hitTestable(), findsOneWidget);
      if (phone) {
        expect(
          tester.getBottomLeft(partner).dy,
          lessThan(tester.getTopLeft(recent).dy),
        );
        expect(
          tester.getBottomLeft(recent).dy,
          lessThan(tester.getTopLeft(local).dy),
        );
      } else {
        expect(
          tester.getBottomLeft(recent).dy,
          lessThan(tester.getTopLeft(partner).dy),
        );
        expect(
          tester.getTopRight(partner).dx,
          lessThan(tester.getTopLeft(local).dx),
        );
      }
      final toggle = _key('assist_recent_toggle');
      final last = _key('recent_device_card_100000007');
      expect(last, findsNothing);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(last, findsOneWidget);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(last, findsNothing);
      expect(tester.takeException(), isNull);
    });
  }

  testWidgets(
    'typed id with an old Mac hint still negotiates a view-only desktop',
    (tester) async {
      final bridge = await _home(
        tester,
        state: const YqState(
          account: YqAccountState(loggedIn: true, thisDeviceBound: true),
          devices: [
            YqDeviceItem(
              id: '100000001',
              name: 'Mac Studio',
              platform: 'macos',
              online: true,
              controlled: false,
              accountBound: true,
            ),
          ],
        ),
      );
      await tester.tap(_key('nav_item_assist'));
      await tester.pumpAndSettle();
      await tester.enterText(target, '100000001');
      await tester.tap(find.text('仅观看'));
      await tester.pumpAndSettle();
      expect(find.text('对方暂不支持桌面'), findsNothing);
      await tester.tap(_key('connect_partner_button'));
      await tester.pumpAndSettle();
      final request = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(request['permission'], 'view');
      expect(request['target'], '100000001');
      expect(request['headlessFiles'], isFalse);
      expect(request['headlessTerminal'], isFalse);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.windows),
  );

  testWidgets(
    'prefill keeps view permission, clears credentials and waits for submit',
    (tester) async {
      final bridge = await _home(tester);
      await tester.enterText(target, '738491205');
      await tester.enterText(code, 'previous-secret');
      await tester.tap(_key('toggle_partner_code'));
      await tester.tap(find.text('仅观看'));
      await tester.pumpAndSettle();
      await tester.tap(_key('recent_fill_id_619204831'));
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(target).controller!.text, '619 204 831');
      final field = tester.widget<TextField>(code);
      expect(field.controller!.text, isEmpty);
      expect(field.obscureText, isTrue);
      expect(field.focusNode!.hasFocus, isTrue);
      Iterable<Map<String, dynamic>> connects() =>
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect');
      expect(connects(), isEmpty);
      await tester.enterText(code, 'new-code');
      await tester.tap(_key('connect_partner_button'));
      await tester.pumpAndSettle();
      expect(connects().single['target'], '619204831');
      expect(connects().single['code'], 'new-code');
      expect(connects().single['permission'], 'view');
    },
  );

  testWidgets(
    'live access overrides stale recent state and reflects the selected routing policy',
    (tester) async {
      final bridge = await _home(
        tester,
        state: YqState(
          networkRouteMode: 'standard',
          devices: const [
            YqDeviceItem(
              id: '100000001',
              name: 'Mac Studio',
              platform: 'macos-desktop',
              online: false,
              controlled: false,
            ),
          ],
          recentDevices: [_recent(1)],
        ),
      );
      final policy = _key('assist_route_policy');
      expect(tester.widget<Text>(policy).data, '仅限局域网直连');
      expect(find.text('Mac Studio'), findsOneWidget);
      expect(find.byTooltip('macOS'), findsOneWidget);
      expect(find.text('设备离线'), findsOneWidget);
      expect(_key('recent_fill_id_100000001'), findsNothing);
      await tester.tap(_key('recent_device_card_100000001'));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
      final before = bridge.state;
      bridge.setMockState(
        before.copyWith(
          networkRouteMode: 'gnb_first',
          devices: [before.devices.single.copyWith(online: true)],
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.widget<Text>(policy).data, '优先局域网直连 · GNB 未运行');
      bridge.setMockState(
        bridge.state.copyWith(
          gnb: const YqGnbState(enabled: true, running: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.widget<Text>(policy).data, '优先局域网直连，跨网使用 GNB');
      expect(find.text('设备离线'), findsNothing);
      expect(_key('recent_fill_id_100000001'), findsOneWidget);
      expect(find.textContaining('已连接'), findsNothing);
    },
  );

  testWidgets(
    'local identity stays out of history and a virtual IP never becomes a LAN label',
    (tester) async {
      final bridge = await _home(
        tester,
        state: YqState(
          deviceId: '100 000 001',
          deviceName: 'YQ-NB',
          localLanIp: '192.168.31.20',
          gnb: const YqGnbState(
            enabled: true,
            running: true,
            virtualIp: '10.199.0.1',
          ),
          recentDevices: [_recent(1), _recent(2)],
        ),
      );
      expect(_key('recent_device_card_100000001'), findsNothing);
      expect(_key('recent_device_card_100000002'), findsOneWidget);
      expect(find.text('YQ-NB · 局域网 192.168.31.20'), findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          localLanIp: '10.199.0.1',
          recentDevices: [_recent(1)],
        ),
      );
      await tester.pumpAndSettle();
      expect(recent, findsNothing);
      expect(find.textContaining('局域网 10.199.0.1'), findsNothing);
      expect(find.byKey(const Key('assist_local_gnb_badge')), findsOneWidget);
    },
  );
}
