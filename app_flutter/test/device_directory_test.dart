import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/device_directory.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _peer = YqGnbPeer(nodeId: 2, virtualIp: '10.199.0.2', direct: true);
const _desktop = YqDeviceItem(
  id: '111222333',
  name: '工作站',
  platform: 'windows',
  online: true,
  controlled: false,
  accountBound: true,
  gnbIp: '10.199.0.2',
  gnbDirect: true,
);
const _lan = YqDeviceItem(
  id: '111222334',
  name: '工作站',
  platform: 'windows',
  online: true,
  controlled: false,
  isLan: true,
  lanTarget: 'lan:other',
  lanAddr: '192.168.1.5:3999',
);
const _state = YqState(
  account: YqAccountState(loggedIn: true, username: 'demo'),
  deviceId: '111 222 330',
  gnb: YqGnbState(
    enabled: true,
    running: true,
    mode: 'room',
    generation: 3,
    virtualIp: '10.199.0.1',
    roomId: 'initial',
    peers: [_peer],
  ),
  devices: [_desktop, _lan],
);

Future<YqFfiBridge> _devices(WidgetTester tester, YqState state) async {
  final bridge = YqFfiBridge.mock(initialState: state);
  addTearDown(bridge.dispose);
  tester.view.physicalSize = const Size(1280, 850);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const Key('nav_item_devices')));
  await tester.pumpAndSettle();
  bridge.clearMockInputLogs();
  return bridge;
}

Future<void> _quick(WidgetTester tester) async {
  await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
  await tester.sendKeyEvent(LogicalKeyboardKey.keyK);
  await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
  await tester.pumpAndSettle();
}

void main() {
  test('only an unaliased remote Mac placeholder hides the hostname', () {
    final directory = DeviceDirectory(_state);
    final mac = _desktop.copyWith(
      platform: 'macos-desktop',
      name: '本机',
      hostname: '本机',
    );
    expect(directory.access(mac).displayHostname, isEmpty);
    for (final device in [
      mac.copyWith(isSelf: true),
      mac.copyWith(alias: '书房'),
      mac.copyWith(name: '书房'),
      mac.copyWith(platform: 'windows'),
    ]) {
      expect(directory.access(device).displayHostname, '本机');
    }
  });

  test(
    'repeated directory rows count once without hiding target conflicts',
    () {
      final pc = _desktop.copyWith(tags: ['工作', '渲染'], alias: '剪辑室');
      final state = YqState.fromJson({
        'devices': [pc.toJson(), _lan.toJson(), pc.toJson()],
      });
      final index = DeviceListIndex(state);
      expect(index.online, 2);
      expect(index.desktopRows, unorderedEquals([pc, _lan]));
      expect(index.availableTags, ['工作', '渲染']);
      expect(
        desktopPeerTitle(
          state.copyWith(session: state.session.copyWith(peerLabel: pc.id)),
        ),
        '剪辑室',
      );

      final conflict = DeviceListIndex(
        YqState.fromJson({
          'devices': [
            pc.toJson(),
            pc.copyWith(isLan: true, lanTarget: 'lan:other').toJson(),
          ],
        }),
      );
      expect(conflict.rows, hasLength(2));
      expect(conflict.desktopRows, isEmpty);
      expect(conflict.directory.lookup(pc.id)?.unavailable, '设备身份冲突');
    },
  );

  test(
    'reuse ordering and search only for an unchanged directory and identity',
    () {
      final index = DeviceListIndex(_state);
      expect(index.rows, [_lan, _desktop]);
      expect(index.online, 2);
      expect(index.lan, 1);
      final text = index.searchText(_desktop);
      expect(text, contains('10.199.0.2'));
      expect(identical(text, index.searchText(_desktop)), isTrue);
      expect(index.matches(_state.copyWith(footerStatus: '更新状态')), isTrue);
      for (final changed in [
        _state.copyWith(devices: [_desktop]),
        _state.copyWith(gnb: _state.gnb.copyWith(running: false)),
        _state.copyWith(account: const YqAccountState()),
        _state.copyWith(serverUrl: 'https://other.invalid'),
        _state.copyWith(localLanIp: '192.168.1.99'),
        _state.copyWith(deviceId: '999888777'),
      ]) {
        expect(index.matches(changed), isFalse);
      }
    },
  );

  testWidgets('stopped GNB preserves a discovered account LAN target', (
    tester,
  ) async {
    final device = _desktop.copyWith(
      isLan: true,
      lanAddr: '192.168.1.3:65057',
      lanTarget: 'lan:known',
      gnbDirect: false,
    );
    final bridge = await _devices(
      tester,
      _state.copyWith(
        devices: [device],
        gnb: _state.gnb.copyWith(running: false),
      ),
    );
    expect(find.text('局域网已发现'), findsOneWidget);
    expect(find.text('局域网可用'), findsNothing);
    await tester.tap(find.byKey(const Key('device_desktop_111222333')));
    await tester.pump();
    final request = bridge.mockDispatchedCommands.singleWhere(
      (c) => c['op'] == 'connect',
    );
    expect(request['target'], device.lanTarget);
  });

  testWidgets('dual candidates are distinct from the selected route', (
    tester,
  ) async {
    final both = _desktop.copyWith(isLan: true, lanAddr: '192.168.1.3:65057');
    final bridge = await _devices(tester, _state.copyWith(devices: [both]));
    expect(find.text('局域网已发现'), findsOneWidget);
    expect(find.text('局域网可用'), findsNothing);
    expect(find.text('GNB 可用'), findsOneWidget);
    expect(find.byKey(const Key('global_quick_connect_btn')), findsNothing);
    expect(find.text('GNB 直连'), findsNothing);
    expect(find.text('局域网直连'), findsNothing);
    expect(find.text('QUIC · 低延迟就绪'), findsNothing);
    expect(
      tester.getBottomLeft(find.text('192.168.1.3')).dy,
      lessThan(tester.getTopLeft(find.text('10.199.0.2')).dy),
    );
    bridge.setMockState(bridge.state.copyWith(networkRouteMode: 'standard'));
    await tester.pumpAndSettle();
    expect(find.text('局域网已发现'), findsOneWidget);
    expect(find.text('GNB 可用'), findsNothing);
    expect(find.text('GNB 未选用'), findsOneWidget);
    expect(find.text('10.199.0.2'), findsOneWidget);
    expect(find.byKey(const Key('devices_filter_gnb')), findsNothing);
  });

  testWidgets(
    'stale Mac directory label tries desktop without granting access',
    (tester) async {
      final mac = _desktop.copyWith(platform: 'macos');
      final bridge = await _devices(tester, _state.copyWith(devices: [mac]));
      expect(find.text('尝试远程桌面'), findsOneWidget);
      await tester.tap(find.byKey(const Key('device_desktop_111222333')));
      await tester.pumpAndSettle();
      final request = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(request['target'], mac.id);
      expect(request['headlessFiles'], isNot(true));
      expect(request['headlessTerminal'], isNot(true));
    },
  );

  testWidgets('Mac file shortcut opens only the file workbench', (
    tester,
  ) async {
    final mac = _desktop.copyWith(platform: 'macos');
    final bridge = await _devices(tester, _state.copyWith(devices: [mac]));
    await tester.tap(find.byKey(const Key('device_more_menu_111222333')));
    await tester.pumpAndSettle();
    await tester.tap(
      find.byKey(const Key('device_menu_headless_files_111222333')),
    );
    await tester.pumpAndSettle();
    expect(bridge.state.session.headlessFiles, isTrue);
    expect(bridge.state.session.headlessTerminal, isFalse);
    expect(find.byKey(const Key('headless_files_workbench')), findsOneWidget);
    final request = bridge.mockDispatchedCommands.singleWhere(
      (c) => c['op'] == 'connect',
    );
    expect(request['target'], mac.id);
  });

  test(
    'assigned but unavailable overlay preserves directory LAN lookup only',
    () {
      final original = DeviceDirectory(_state).lookup(_desktop.id)!;
      for (final state in [
        _state.copyWith(networkRouteMode: 'standard'),
        _state.copyWith(gnb: _state.gnb.copyWith(running: false)),
        _state.copyWith(gnb: _state.gnb.copyWith(busy: true)),
        _state.copyWith(gnb: _state.gnb.copyWith(peers: [])),
        _state.copyWith(devices: [_desktop.copyWith(gnbDirect: false)]),
      ]) {
        final current = state.copyWith(lanDiscovery: false);
        final access = DeviceDirectory(current).lookup(_desktop.id)!;
        expect(access.target, _desktop.id);
        expect(access.lan, isFalse);
        expect(access.gnbReady, isFalse);
        expect(access.canDesktop, isTrue);
        expect(access.stillValid(current), isTrue);
        expect(access.stillValid(current, viaGnb: true), isFalse);
        expect(access.stillValid(_state), isFalse);
        expect(original.stillValid(current), isFalse);
      }
    },
  );

  testWidgets(
    'standard mode attempts the directory ID even with an assigned GNB IP',
    (tester) async {
      final bridge = await _devices(
        tester,
        _state.copyWith(networkRouteMode: 'standard', lanDiscovery: false),
      );
      await tester.tap(find.byKey(const Key('device_desktop_111222333')));
      await tester.pump();
      final request = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(request['target'], _desktop.id);
    },
  );

  testWidgets(
    'manual LAN key and known unbound ID require an inline password, tickets do not',
    (tester) async {
      final bridge = YqFfiBridge.mock(initialState: _state);
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(1280, 850);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('nav_item_assist')));
      await tester.pumpAndSettle();
      for (final id in [_lan.id, _lan.lanTarget]) {
        await tester.enterText(find.byKey(const Key('partner_id_field')), id);
        await tester.tap(find.byKey(const Key('connect_partner_button')));
        await tester.pumpAndSettle();
        expect(find.text('该设备需要验证码或访问密码'), findsOneWidget);
        expect(
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
          isEmpty,
        );
      }
      await tester.enterText(
        find.byKey(const Key('partner_id_field')),
        'YQ1.dGlja2V0',
      );
      await tester.tap(find.byKey(const Key('connect_partner_button')));
      await tester.pump();
      expect(
        bridge.mockDispatchedCommands.singleWhere(
          (c) => c['op'] == 'connect',
        )['target'],
        'YQ1.dGlja2V0',
      );
    },
  );

  testWidgets(
    'unsupported controller rejects unlisted IDs and tickets but keeps headless tools',
    (tester) async {
      final bridge = YqFfiBridge.mock(initialState: _state);
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(1280, 850);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('nav_item_assist')));
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<FilledButton>(
              find.byKey(const Key('connect_partner_button')),
            )
            .onPressed,
        isNull,
      );
      for (final key in ['partner_files_button', 'partner_terminal_button']) {
        expect(
          tester.widget<OutlinedButton>(find.byKey(Key(key))).onPressed,
          isNotNull,
        );
      }
      for (final input in ['192.168.1.12', '222333444', 'YQ1.dGlja2V0']) {
        await tester.enterText(
          find.byKey(const Key('partner_id_field')),
          input,
        );
        await tester.enterText(
          find.byKey(const Key('partner_code_field')),
          'test',
        );
        await tester.testTextInput.receiveAction(TextInputAction.done);
        await tester.pumpAndSettle();
        expect(
          tester
              .widget<TextField>(find.byKey(const Key('partner_id_field')))
              .decoration!
              .errorText,
          '本机暂不支持远程桌面',
        );
      }
      await _quick(tester);
      for (final input in ['222333444', 'YQ1.dGlja2V0']) {
        await tester.enterText(
          find.byKey(const Key('quick_connect_search_field')),
          input,
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const Key('quick_connect_direct_action')),
          findsNothing,
        );
        await tester.sendKeyEvent(LogicalKeyboardKey.enter);
        await tester.pumpAndSettle();
        expect(
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
          isEmpty,
        );
      }
    },
    variant: const TargetPlatformVariant({
      TargetPlatform.iOS,
      TargetPlatform.linux,
    }),
  );

  test('unbound beacon reusing a trusted short ID and GNB address cannot take over', () {
    final state = _state.copyWith(
      lanDevices: const [
        YqLanDeviceItem(
          id: 'lan:otherkey',
          endpointId: 'different',
          shortId: '111222333',
          name: '工作站',
          lanAddr: '10.199.0.2:2000',
          gnbIp: '10.199.0.2',
        ),
      ],
    );
    final directory = DeviceDirectory(state);
    expect(directory.overlay.at(_desktop.gnbIp)!.conflict, isTrue);
    expect(directory.lookup('lan:otherkey')!.canConnect, isFalse);
    expect(directory.lookup(_desktop.id)!.canConnect, isFalse);
  });

  testWidgets(
    'live quick search cannot move Enter to another same-name device',
    (tester) async {
      final bridge = await _devices(tester, _state);
      await _quick(tester);
      bridge.setMockState(
        _state.copyWith(devices: [_desktop.copyWith(online: false), _lan]),
      );
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<InkWell>(
              find.byKey(const Key('quick_connect_item_111222333')),
            )
            .onTap,
        isNull,
      );
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsNothing);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
  );

  test(
    'same names do not coalesce and GNB conflict leaves physical LAN usable',
    () {
      final duplicateIp = _lan.copyWith(gnbIp: _desktop.gnbIp);
      final directory = DeviceDirectory(
        _state.copyWith(devices: [_desktop, duplicateIp]),
      );
      final physical = directory.lookup(_lan.lanTarget)!;
      final remote = directory.lookup('111-222-333')!;
      expect(physical.device.name, remote.device.name);
      expect(remote.gnbConflict, isTrue);
      expect(remote.canConnect, isFalse);
      expect(physical.canDesktop, isTrue);
      expect(physical.lan, isTrue);
      expect(physical.gnbReady, isFalse);
      expect(physical.target, _lan.lanTarget);
      expect(physical.needsPassword, isTrue);
      expect(directory.overlay.at(_desktop.gnbIp)!.canConnect, isFalse);
    },
  );

  test('GNB discovery socket is never evidence of physical LAN', () {
    final device = _lan.copyWith(
      gnbIp: _desktop.gnbIp,
      lanAddr: '10.199.0.2:3999',
    );
    final state = _state.copyWith(devices: [device]);
    final access = DeviceDirectory(state).lookup(device.id)!;
    expect(access.gnbReady, isTrue);
    expect(access.lan, isFalse);
    expect(access.canDesktop, isTrue);
    for (final next in [
      state.copyWith(networkRouteMode: 'standard'),
      state.copyWith(gnb: state.gnb.copyWith(busy: true)),
      state.copyWith(gnb: state.gnb.copyWith(running: false)),
      state.copyWith(gnb: state.gnb.copyWith(peers: [])),
      state.copyWith(devices: [device.copyWith(gnbDirect: false)]),
    ]) {
      final now = DeviceDirectory(next).lookup(device.id)!;
      expect(now.lan, isFalse);
      expect(now.canConnect, isFalse);
      expect(access.stillValid(next), isFalse);
    }
  });

  test(
    'selected endpoint cannot survive account, room, lease, peer or ID changes',
    () {
      final access = DeviceDirectory(_state).lookup(_desktop.id)!;
      expect(access.stillValid(_state), isTrue);
      expect(
        access.stillValid(
          _state.copyWith(
            gnb: _state.gnb.copyWith(peers: [_peer.copyWith(latencyMs: 97)]),
          ),
        ),
        isTrue,
      );
      for (final next in [
        _state.copyWith(account: const YqAccountState()),
        _state.copyWith(account: _state.account.copyWith(username: 'other')),
        _state.copyWith(gnb: _state.gnb.copyWith(roomId: 'new')),
        _state.copyWith(gnb: _state.gnb.copyWith(generation: 4)),
        _state.copyWith(
          gnb: _state.gnb.copyWith(peers: [_peer.copyWith(nodeId: 8)]),
        ),
        _state.copyWith(devices: [_lan.copyWith(gnbIp: _desktop.gnbIp)]),
        _state.copyWith(devices: [_desktop.copyWith(online: false)]),
        _state.copyWith(
          devices: [_desktop.copyWith(lanTarget: 'lan:new', isLan: true)],
        ),
      ]) {
        expect(access.stillValid(next), isFalse);
      }
    },
  );

  test('unverified beacon cannot replace a trusted directory target', () {
    final state = _state.copyWith(
      lanDevices: const [
        YqLanDeviceItem(
          id: 'lan:imposter',
          endpointId: 'different',
          shortId: '111222333',
          name: '工作站',
          lanAddr: '192.168.1.33:1234',
        ),
      ],
    );
    final known = DeviceDirectory(state).lookup(_desktop.id)!;
    expect(known.target, _desktop.id);
    expect(known.lan, isFalse);
    expect(known.stillValid(state), isTrue);
  });

  testWidgets(
    'Ctrl+K and device wall disable offline and unsupported desktops',
    (tester) async {
      final unsupported = _desktop.copyWith(
        name: 'Linux PC',
        platform: 'linux',
      );
      final bridge = await _devices(
        tester,
        _state.copyWith(devices: [unsupported, _lan.copyWith(online: false)]),
      );
      expect(find.text('Linux PC'), findsOneWidget);
      expect(find.byKey(const Key('device_desktop_111222333')), findsNothing);
      expect(find.text('对方暂不支持桌面'), findsOneWidget);
      final button = tester.widget<FilledButton>(
        find.byKey(const Key('device_files_111222333')),
      );
      expect(button.onPressed, isNotNull);
      await tester.tap(find.text('Linux PC'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, isEmpty);
      expect(
        tester
            .widget<OutlinedButton>(
              find.byKey(const Key('device_terminal_111222333')),
            )
            .onPressed,
        isNotNull,
      );
      await _quick(tester);
      for (final id in [_desktop.id, _lan.id]) {
        final row = tester.widget<InkWell>(
          find.byKey(Key('quick_connect_item_$id')),
        );
        expect(row.onTap, isNull);
      }
      await tester.enterText(
        find.byKey(const Key('quick_connect_search_field')),
        '111 222 333',
      );
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_direct_action')),
        findsNothing,
      );
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
  );

  for (final quick in [true, false]) {
    testWidgets(
      'logout during authorization stops ${quick ? 'Ctrl+K' : 'device card'} dispatch',
      (tester) async {
        final state = _state.copyWith(
          account: _state.account.copyWith(requirePassword: true),
        );
        final bridge = await _devices(tester, state);
        if (quick) await _quick(tester);
        await tester.tap(
          find.byKey(
            Key(
              quick
                  ? 'quick_connect_item_111222333'
                  : 'device_desktop_111222333',
            ),
          ),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const Key('password_connect_code_field')),
          '12345678',
        );
        bridge.setMockState(
          state.copyWith(account: const YqAccountState(requirePassword: true)),
        );
        await tester.pump();
        await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
        await tester.pumpAndSettle();
        expect(
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
          isEmpty,
        );
        expect(find.textContaining('状态已改变'), findsOneWidget);
      },
    );
  }

  testWidgets('view-only menu retains permission through LAN password prompt', (
    tester,
  ) async {
    final bridge = await _devices(tester, _state);
    await tester.tap(find.byKey(const Key('device_more_menu_111222334')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('仅观看'));
    await tester.pumpAndSettle();
    await tester.enterText(
      find.byKey(const Key('password_connect_code_field')),
      '12345678',
    );
    await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
    await tester.pump();
    final request = bridge.mockDispatchedCommands.singleWhere(
      (c) => c['op'] == 'connect',
    );
    expect(request['target'], _lan.lanTarget);
    expect(request['permission'], 'view');
  });
}
