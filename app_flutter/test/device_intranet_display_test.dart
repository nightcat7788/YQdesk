import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _mac = YqDeviceItem(
  id: '475960368',
  name: '本机',
  platform: 'macos',
  online: true,
  controlled: false,
  accountBound: true,
  gnbIp: '10.199.0.3',
  gnbDirect: false,
);

const _state = YqState(
  deviceId: '310 031 137',
  deviceName: 'YQ-NB',
  localLanIp: '192.168.31.81',
  account: YqAccountState(loggedIn: true, thisDeviceBound: true),
  devices: [
    YqDeviceItem(
      id: '310031137',
      name: 'YQ-NB',
      platform: 'windows',
      online: true,
      controlled: false,
      accountBound: true,
      gnbIp: '10.199.0.1',
    ),
    YqDeviceItem(
      id: '730534867',
      name: 'YQ-AMD',
      platform: 'windows',
      online: true,
      controlled: false,
      accountBound: true,
      isLan: true,
      lanAddr: '192.168.31.92:65057',
      gnbIp: '10.199.0.2',
    ),
    _mac,
  ],
);

Future<YqFfiBridge> _open(WidgetTester tester, Size size) async {
  final bridge = YqFfiBridge.mock(initialState: _state);
  addTearDown(bridge.dispose);
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  await tester.tap(
    size.width < 760
        ? find.text('我的设备')
        : find.byKey(const Key('nav_item_devices')),
  );
  await tester.pumpAndSettle();
  return bridge;
}

Finder _onCard(String id, String text) => find.descendant(
  of: find.byKey(Key('device_card_$id')),
  matching: find.text(text),
);

void main() {
  testWidgets(
    'remote Mac placeholder stays consistent in the mesh and quick search',
    (tester) async {
      final bridge = await _open(tester, const Size(1280, 900));
      await tester.tap(find.byKey(const Key('nav_item_gnb')));
      await tester.pumpAndSettle();
      expect(find.text('macOS 设备'), findsOneWidget);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyK);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      expect(find.text('macOS 设备'), findsNWidgets(2));
      expect(bridge.state.devices.last.name, '本机');
      expect(bridge.state.devices.last.id, '475960368');
    },
  );

  testWidgets('removal confirmation also identifies the remote Mac', (
    tester,
  ) async {
    final bridge = await _open(tester, const Size(1280, 900));
    final menu = find.byKey(const Key('device_more_menu_475960368'));
    await tester.ensureVisible(menu);
    await tester.tap(menu);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('device_unbind_475960368')));
    await tester.pumpAndSettle();
    expect(find.textContaining('「macOS 设备」'), findsOneWidget);
    expect(bridge.state.devices.last.name, '本机');
  });

  for (final size in [const Size(1280, 900), const Size(360, 800)]) {
    testWidgets('local IPv4 is informational in both device layouts at $size', (
      tester,
    ) async {
      final bridge = await _open(tester, size);
      for (final view in ['grid', 'list']) {
        if (view == 'list') {
          await tester.tap(find.byKey(const Key('devices_view_list_btn')));
          await tester.pumpAndSettle();
        }
        expect(tester.takeException(), isNull);
        expect(_onCard('310031137', '本机'), findsOneWidget);
        expect(_onCard('310031137', '192.168.31.81'), findsOneWidget);
        expect(_onCard('310031137', '10.199.0.1'), findsOneWidget);
        expect(find.text('192.168.31.81'), findsOneWidget);
        expect(find.byKey(const Key('device_desktop_310031137')), findsNothing);
        expect(
          find.byKey(const Key('device_lan_badge_310031137')),
          findsNothing,
        );
        expect(_onCard('730534867', '192.168.31.92'), findsOneWidget);
        expect(_onCard('475960368', 'macOS 设备'), findsOneWidget);
        expect(_onCard('475960368', '本机'), findsNothing);
        expect(_onCard('475960368', 'GNB 待确认'), findsOneWidget);
        expect(_onCard('475960368', 'QUIC · 低延迟就绪'), findsNothing);
        expect(
          find.byKey(const Key('device_desktop_475960368')),
          findsOneWidget,
        );
        expect(_onCard('475960368', '对方暂不支持桌面'), findsNothing);
        expect(_onCard('475960368', '尝试远程桌面'), findsOneWidget);
        expect(_onCard('475960368', '轻量终端'), findsOneWidget);
      }
      expect(bridge.state.devices.last.name, '本机');
      expect(bridge.state.devices.first.isLan, isFalse);
      await tester.tap(find.byKey(const Key('devices_filter_lan')));
      await tester.pumpAndSettle();
      expect(find.text('YQ-AMD'), findsOneWidget);
      expect(find.text('192.168.31.81'), findsNothing);
      expect(find.text('macOS 设备'), findsNothing);
    });
  }

  testWidgets('missing local address clears the card and a Mac alias wins', (
    tester,
  ) async {
    final bridge = await _open(tester, const Size(1280, 900));
    final search = find.byKey(const Key('devices_search_field'));
    await tester.enterText(search, '192.168.31.81');
    await tester.pumpAndSettle();
    expect(find.text('YQ-NB'), findsOneWidget);
    expect(find.text('YQ-AMD'), findsNothing);
    await tester.enterText(search, '');
    for (final alias in ['客厅 Mac', '本机']) {
      bridge.setMockState(
        _state.copyWith(
          localLanIp: '',
          devices: [
            _state.devices.first,
            _mac.copyWith(alias: alias),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(_onCard('310031137', '192.168.31.81'), findsNothing);
      expect(_onCard('310031137', '10.199.0.1'), findsOneWidget);
      expect(_onCard('475960368', alias), findsOneWidget);
      expect(
        find.byKey(const Key('device_self_badge_475960368')),
        findsNothing,
      );
    }
  });
}
