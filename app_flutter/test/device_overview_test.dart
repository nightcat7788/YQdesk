import 'dart:async';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/devices_screen.dart';
import 'package:yqdesk_flutter/src/widgets/device_cover.dart';

const _pc = YqDeviceItem(
  id: '710001002',
  name: '办公室',
  platform: 'windows',
  online: true,
  accountBound: true,
  controlled: false,
);
const _mac = YqDeviceItem(
  id: '710001003',
  name: '书房',
  platform: 'macos-desktop',
  online: true,
  accountBound: true,
  controlled: false,
);

Finder _key(String name) => find.byKey(Key(name));

Future<YqFfiBridge> _openDevices(
  WidgetTester tester, {
  bool dark = false,
  bool showAll = true,
  List<YqDeviceItem> devices = const [_pc, _mac],
}) async {
  tester.view.physicalSize = const Size(1280, 860);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  const channel = MethodChannel('com.yqdesk/video_texture');
  final messenger = tester.binding.defaultBinaryMessenger;
  messenger.setMockMethodCallHandler(channel, (call) async {
    if (call.method == 'ensureTexture') return 77;
    return null;
  });
  addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
  final bridge = YqFfiBridge.mock(
    initialState: YqState(
      deviceId: '710001000',
      themeMode: dark ? 'dark' : 'light',
      account: const YqAccountState(
        loggedIn: true,
        thisDeviceBound: true,
        username: '工作组',
      ),
      devices: devices,
    ),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  if (showAll) {
    await tester.tap(_key('nav_item_devices'));
    await tester.pumpAndSettle();
  }
  return bridge;
}

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  final mac = TargetPlatformVariant.only(TargetPlatform.macOS);
  const controlEnabled = bool.fromEnvironment('YQ_MAC_CONTROL');

  for (final action in RemotePowerAction.values) {
    testWidgets(
      '${action.name} needs a fresh confirmation for the selected desktop',
      (tester) async {
        final bridge = await _openDevices(
          tester,
          showAll: false,
          devices: [_pc],
        );
        final commands = bridge.mockDispatchedCommands.where(
          (c) => c['op'] == 'remote_power',
        );
        await tester.tap(_key('device_${action.name}'));
        await tester.pumpAndSettle();
        expect(bridge.mockLastConnectTarget, _pc.id);
        expect(_key('remote_power_dialog'), findsOneWidget);
        expect(find.textContaining('办公室'), findsWidgets);
        expect(find.text('确认${action.label}'), findsOneWidget);
        expect(commands, isEmpty);
        await tester.tap(_key('remote_power_cancel'));
        await tester.pumpAndSettle();
        expect(commands, isEmpty);
        bridge.disconnectSession();
        await tester.pumpAndSettle();
        await tester.tap(_key('device_${action.name}'));
        await tester.pumpAndSettle();
        final id = bridge.powerSessionId;
        expect(id, isNotEmpty);
        await tester.tap(_key('remote_power_confirm'));
        await tester.pumpAndSettle();
        expect(commands.single, {
          'op': 'remote_power',
          'action': action.name,
          'powerSessionId': id,
        });
      },
      variant: windows,
    );
  }

  testWidgets(
    'power waits for desktop feature negotiation without sending a command',
    (tester) async {
      final bridge = await _openDevices(tester, showAll: false, devices: [_pc]);
      await tester.tap(_key('device_restart'));
      final connected = bridge.state;
      bridge.setMockState(
        connected.copyWith(
          session: connected.session.copyWith(powerSessionId: ''),
        ),
      );
      await tester.pumpAndSettle();
      FilledButton confirm() =>
          tester.widget<FilledButton>(_key('remote_power_confirm'));
      expect(confirm().onPressed, isNull);
      bridge.setMockState(connected);
      await tester.pumpAndSettle();
      expect(confirm().onPressed, isNotNull);
      await tester.tap(_key('remote_power_cancel'));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'remote_power'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets(
    'power cannot follow a reconnect or run on a view-only or old peer',
    (tester) async {
      final bridge = await _openDevices(tester, showAll: false, devices: [_pc]);
      await tester.tap(_key('device_shutdown'));
      await tester.pumpAndSettle();
      final state = bridge.state;
      final id = bridge.powerSessionId;
      expect(id, isNotEmpty);
      for (final changed in [
        state.session.copyWith(powerSessionId: 'another-connection'),
        state.session.copyWith(readOnly: true),
        state.session.copyWith(powerSessionId: ''),
        state.session.copyWith(headlessTerminal: true),
        state.session.copyWith(headlessFiles: true),
        state.session.copyWith(phase: YqSessionPhase.reconnecting),
      ]) {
        bridge.setMockState(state.copyWith(session: changed));
        await tester.pump();
        expect(
          tester.widget<FilledButton>(_key('remote_power_confirm')).onPressed,
          isNull,
        );
        expect(bridge.remotePower(RemotePowerAction.shutdown, id).ok, isFalse);
      }
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'remote_power'),
        isEmpty,
      );
      await tester.tap(_key('remote_power_cancel'));
      bridge.disconnectSession();
      await tester.pumpAndSettle();
    },
    variant: windows,
  );

  testWidgets(
    'the active device raises its window without starting another session',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 860);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '710001000',
          devices: [_pc, _mac],
        ),
      )..managingSessionWindow = true;
      addTearDown(bridge.dispose);
      const channel = MethodChannel('com.yqdesk/video_texture');
      final messenger = tester.binding.defaultBinaryMessenger;
      final actions = <Object?>[];
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'sessionWindowAction') actions.add(call.arguments);
        return true;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      Future<void> show(YqDeviceItem? selected) async {
        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: DevicesScreen(
                bridge: bridge,
                selected: selected,
                onSelectDevice: (_) {},
                onOpenNetworkSettings: () {},
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
      }

      bridge.connect(target: _pc.id, code: '', permission: 'control');
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(peerLabel: _mac.name),
        ),
      );
      await show(_pc);
      expect(find.text('显示远控窗口'), findsOneWidget);
      await tester.tap(_key('device_restart'));
      await tester.pumpAndSettle();
      expect(find.textContaining('办公室'), findsWidgets);
      await tester.tap(_key('remote_power_cancel'));
      await tester.pumpAndSettle();
      await tester.tap(_key('device_enter'));
      for (final key in [
        'device_preview',
        'device_overview_files',
        'device_overview_terminal',
      ]) {
        final button = find.descendant(
          of: _key(key),
          matching: find.byType(TextButton),
        );
        expect(tester.widget<TextButton>(button).onPressed, isNull);
      }
      await show(_mac);
      expect(find.text('显示远控窗口'), findsNothing);
      expect(_key('device_restart'), findsNothing);
      expect(_key('device_shutdown'), findsNothing);
      expect(
        tester.widget<FilledButton>(_key('device_enter')).onPressed,
        isNull,
      );
      await show(null);
      expect(find.text('显示远控窗口'), findsOneWidget);
      await tester.tap(_key('device_desktop_${_pc.id}'));
      expect(
        tester
            .widget<FilledButton>(_key('device_desktop_${_mac.id}'))
            .onPressed,
        isNull,
      );
      expect(
        tester
            .widget<OutlinedButton>(_key('device_terminal_${_pc.id}'))
            .onPressed,
        isNull,
      );
      expect(actions, ['show', 'show']);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        hasLength(1),
      );
      bridge.disconnectSession();
      await show(_pc);
      expect(find.text('进入桌面'), findsOneWidget);
      expect(
        tester.widget<FilledButton>(_key('device_enter')).onPressed,
        isNotNull,
      );
    },
    variant: windows,
  );

  testWidgets(
    'Mac preview paints a submitted texture before its first receipt',
    (tester) async {
      final bridge = await _openDevices(tester, showAll: false);
      await tester.tap(_key('device_preview'));
      final live = bridge.state;
      expect(live.session.readOnly, isTrue);
      bridge.setMockState(
        live.copyWith(
          session: live.session.copyWith(frameSeq: 0, width: 0, height: 0),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byType(Texture), findsNothing);
      bridge.setMockState(
        live.copyWith(session: live.session.copyWith(frameSeq: 0)),
      );
      await tester.pumpAndSettle();
      expect(_key('device_live_texture'), findsOneWidget);
      expect(find.text('等待桌面画面…'), findsOneWidget);
      expect(find.text('实时画面'), findsNothing);
      expect(bridge.canControlDesktop, isFalse);
      bridge.sendKey(30, false, false);
      bridge.sendMouseButton(1, false, .5, .5);
      expect(bridge.mockKeys, isEmpty);
      expect(bridge.mockMouseButtons, isEmpty);
      bridge.setMockState(live);
      await tester.pumpAndSettle();
      expect(find.text('实时画面'), findsOneWidget);
      await tester.tap(_key('device_enter'));
      await tester.pumpAndSettle();
      expect(bridge.canControlDesktop, isFalse);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        hasLength(1),
      );
      await tester.tap(_key('session_controls'));
      await tester.pumpAndSettle();
      expect(_key('hud_menu_audio'), findsNothing);
      expect(_key('hud_action_audio'), findsNothing);
      expect(_key('hud_action_remote_mute'), findsNothing);
    },
    variant: mac,
  );

  testWidgets('Mac desktop honors the rollout gate, first receipt and focus', (
    tester,
  ) async {
    final bridge = await _openDevices(tester, showAll: false);
    await tester.tap(_key('device_enter'));
    final live = bridge.state;
    expect(live.session.readOnly, !controlEnabled);
    expect(
      bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      )['permission'],
      controlEnabled ? 'control' : 'view',
    );
    bridge.setMockState(
      live.copyWith(session: live.session.copyWith(frameSeq: 0)),
    );
    await tester.pumpAndSettle();
    expect(find.byType(Texture), findsOneWidget);
    expect(find.textContaining('DXGI 纹理'), findsNothing);
    expect(bridge.canControlDesktop, isFalse);
    bridge.sendKey(30, false, true);
    expect(bridge.mockKeys, isEmpty);
    bridge.setMockState(live);
    await tester.pumpAndSettle();
    expect(bridge.canControlDesktop, controlEnabled);
    if (!controlEnabled) {
      // Even a stale grant may not turn the viewing build into a controller.
      bridge.setMockState(
        live.copyWith(session: live.session.copyWith(readOnly: false)),
      );
      await tester.pumpAndSettle();
      bridge.sendMouseButton(1, true, .5, .5);
      expect(bridge.mockMouseButtons, isEmpty);
      return;
    }
    // A Retina scale change keeps the same logical video and pointer rect.
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    await mouse.addPointer(location: Offset.zero);
    for (final scale in [1.0, 2.0]) {
      tester.view.devicePixelRatio = scale;
      tester.view.physicalSize = Size(1280 * scale, 860 * scale);
      await tester.pumpAndSettle();
      bridge.mockMouseButtons.clear();
      // The 48 dp session bar leaves 46 dp of top letterbox on this canvas.
      await mouse.down(const Offset(320, 60));
      await mouse.up();
      expect(bridge.mockMouseButtons, isEmpty);
      await mouse.down(const Offset(320, 454));
      await mouse.up();
      expect(bridge.mockMouseButtons, hasLength(2));
      final press = bridge.mockMouseButtons.first;
      expect(press.nx, closeTo(.25, 1 / 1920));
      expect(press.ny, closeTo(.5, 1 / 1080));
    }
    await mouse.removePointer();
    bridge.sendKey(30, false, true);
    expect(bridge.mockKeys, hasLength(1));
    final releases = bridge.mockReleaseAllCount;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pumpAndSettle();
    expect(bridge.canControlDesktop, isFalse);
    expect(bridge.mockReleaseAllCount, greaterThan(releases));
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(bridge.canControlDesktop, isTrue);
    bridge.selectDisplay(1);
    await tester.pumpAndSettle();
    expect(bridge.canControlDesktop, isFalse);
    bridge.setMockState(
      bridge.state.copyWith(
        session: bridge.state.session.copyWith(
          frameSeq: 2,
          width: 2560,
          height: 1440,
        ),
      ),
    );
    expect(bridge.canControlDesktop, isFalse);
    await tester.pumpAndSettle();
    expect(bridge.canControlDesktop, isTrue);
    bridge.setMockState(
      live.copyWith(
        session: live.session.copyWith(phase: YqSessionPhase.reconnecting),
      ),
    );
    await tester.pump();
    expect(bridge.canControlDesktop, isFalse);
    expect(find.byType(Texture), findsNothing);
  }, variant: mac);

  testWidgets(
    'Mac assist retains headless tools without upgrading desktop access',
    (tester) async {
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: const [],
      );
      expect(_key('partner_files_button'), findsOneWidget);
      expect(_key('partner_terminal_button'), findsOneWidget);
      if (!controlEnabled) {
        expect(find.text('控制桌面'), findsNothing);
        expect(find.text('仅观看屏幕'), findsWidgets);
      }
      bridge.connect(
        target: _pc.id,
        code: 'test',
        permission: 'control',
        headlessFiles: true,
      );
      expect(bridge.state.session.headlessFiles, isTrue);
      expect(bridge.state.session.readOnly, isFalse);
      expect(bridge.canControlDesktop, isFalse);
      await tester.pumpAndSettle();
      await tester.tap(_key('headless_files_switch_desktop_btn'));
      await tester.pumpAndSettle();
      expect(bridge.canControlDesktop, controlEnabled);
      expect(bridge.state.session.readOnly, isFalse);
      await tester.tap(_key('session_controls'));
      await tester.pumpAndSettle();
      if (!controlEnabled) {
        expect(
          find.descendant(of: _key('session_bar'), matching: find.text('仅观看')),
          findsOneWidget,
        );
        expect(
          find.descendant(
            of: _key('hud_control_center'),
            matching: find.text('仅观看'),
          ),
          findsOneWidget,
        );
      }
      await tester.tap(_key('hud_menu_tools'));
      await tester.pumpAndSettle();
      await tester.tap(_key('hud_action_files'));
      await tester.pumpAndSettle();
      expect(_key('file_transfer_drawer'), findsOneWidget);
      expect(bridge.canControlDesktop, isFalse);
    },
    variant: mac,
  );

  for (final variant in [
    'control',
    'preview',
    'removed',
    'account',
    'server',
  ]) {
    testWidgets('returning from session respects device identity: $variant', (
      tester,
    ) async {
      final bridge = await _openDevices(tester, showAll: false);
      await tester.tap(_key('sidebar_device_${_mac.id}'));
      await tester.pumpAndSettle();
      await tester.tap(
        _key(variant == 'preview' ? 'device_preview' : 'device_enter'),
      );
      await tester.pumpAndSettle();
      expect(bridge.mockLastConnectTarget, _mac.id);
      final active = bridge.state;
      bridge.setMockState(switch (variant) {
        'removed' => active.copyWith(devices: [_pc]),
        'account' => active.copyWith(
          account: active.account.copyWith(username: '另一个账号'),
        ),
        'server' => active.copyWith(serverUrl: 'https://new.example.test'),
        _ => active.copyWith(devices: [_mac, _pc]),
      });
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      if (variant == 'control' || variant == 'preview') {
        expect(_key('device_overview'), findsOneWidget);
        expect(find.text(_mac.name), findsOneWidget);
      } else {
        expect(_key('device_overview'), findsNothing);
        expect(_key('devices_search_field'), findsOneWidget);
      }
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        hasLength(1),
      );
    }, variant: windows);
  }

  testWidgets(
    'a stale directory flag cannot keep a disconnected desktop active',
    (tester) async {
      final bridge = await _openDevices(tester, showAll: false, devices: [_pc]);
      await tester.tap(_key('device_enter'));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(_key('device_overview'), findsNothing);

      // The directory may still describe the last session after it ends.
      bridge.setMockState(
        bridge.state.copyWith(devices: [_pc.copyWith(controlled: true)]),
      );
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      expect(bridge.state.devices.single.controlled, isTrue);
      expect(
        find.descendant(
          of: _key('device_overview'),
          matching: find.text('在线 · 线路待确认'),
        ),
        findsOneWidget,
      );
      expect(find.text('远控中'), findsNothing);
      expect(
        find.descendant(
          of: _key('sidebar_device_${_pc.id}'),
          matching: find.byIcon(Icons.cast_connected_rounded),
        ),
        findsNothing,
      );

      await tester.tap(_key('sidebar_all_devices'));
      await tester.pumpAndSettle();
      expect(_key('device_presence_${_pc.id}'), findsOneWidget);
      expect(find.text('远控中'), findsNothing);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        hasLength(1),
      );
    },
    variant: windows,
  );

  testWidgets('a remote Mac only shows its hostname once known', (
    tester,
  ) async {
    final peer = _mac.copyWith(platform: 'macos', name: '本机', hostname: '本机');
    final bridge = await _openDevices(tester, showAll: false, devices: [peer]);
    expect(_key('device_overview'), findsOneWidget);
    expect(find.text('主机名'), findsNothing);
    expect(bridge.state.devices.single.hostname, '本机');
    bridge.setMockState(
      bridge.state.copyWith(devices: [peer.copyWith(hostname: 'Studio-Mac')]),
    );
    await tester.pumpAndSettle();
    expect(find.text('主机名'), findsOneWidget);
    expect(find.text('Studio-Mac'), findsOneWidget);
  }, variant: windows);

  testWidgets('directory presence alone cannot confirm the desktop route', (
    tester,
  ) async {
    final mac = _mac.copyWith(gnbIp: '10.199.0.3');
    final bridge = await _openDevices(tester, showAll: false, devices: [mac]);
    expect(find.text('在线 · 线路待确认', findRichText: true), findsNWidgets(2));
    expect(_key('device_preview'), findsOneWidget);
    bridge.setMockState(
      bridge.state.copyWith(
        devices: [mac.copyWith(isLan: true, lanAddr: '192.168.1.6:65057')],
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('在线 · 局域网已发现', findRichText: true), findsNWidgets(2));
    expect(find.text('在线 · 线路待确认', findRichText: true), findsNothing);
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
  }, variant: windows);

  testWidgets(
    'sidebar follows desktop availability without hiding offline management',
    (tester) async {
      final offline = _mac.copyWith(online: false);
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: [
          _pc.copyWith(platform: 'android'),
          offline,
        ],
      );
      expect(_key('sidebar_device_${_pc.id}'), findsNothing);
      expect(_key('sidebar_device_${_mac.id}'), findsNothing);
      expect(_key('device_overview'), findsNothing);
      await tester.tap(_key('sidebar_all_devices'));
      await tester.pumpAndSettle();
      expect(_key('device_card_${_mac.id}'), findsOneWidget);
      bridge.setMockState(bridge.state.copyWith(devices: [_pc, offline]));
      await tester.pumpAndSettle();
      expect(_key('sidebar_device_${_pc.id}'), findsOneWidget);
      expect(_key('sidebar_device_${_mac.id}'), findsNothing);

      await tester.tap(_key('sidebar_device_${_pc.id}'));
      await tester.pumpAndSettle();
      bridge.setMockState(
        bridge.state.copyWith(devices: [_pc.copyWith(online: false), _mac]),
      );
      await tester.pumpAndSettle();
      expect(_key('sidebar_device_${_pc.id}'), findsNothing);
      expect(_key('sidebar_device_${_mac.id}'), findsOneWidget);
      expect(_key('device_overview'), findsOneWidget);
      expect(_key('device_enter'), findsNothing);

      bridge.setMockState(bridge.state.copyWith(devices: [_pc, _mac]));
      await tester.pumpAndSettle();
      expect(_key('sidebar_device_${_pc.id}'), findsOneWidget);
      expect(_key('device_enter'), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets(
    'only desktop targets appear and the initial selection skips blocked peers',
    (tester) async {
      const lan = YqDeviceItem(
        id: 'lan:nearby',
        name: '邻桌',
        platform: 'windows',
        online: true,
        controlled: false,
        isLan: true,
        lanAddr: '192.168.1.10:2222',
      );
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: [
          _pc.copyWith(name: 'A', platform: 'linux'),
          _mac,
          lan,
        ],
      );
      expect(_key('sidebar_device_${_pc.id}'), findsNothing);
      expect(_key('sidebar_device_${lan.id}'), findsOneWidget);
      expect(_key('sidebar_device_${_mac.id}'), findsOneWidget);
      expect(find.text(_mac.name), findsOneWidget);
      expect(_key('device_enter'), findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          devices: [
            _pc.copyWith(isSelf: true),
            // The account row cannot use a discovery key as a dial target.
            _mac.copyWith(lanTarget: 'lan:other'),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(_key('sidebar_desktop_devices'), findsNothing);
      expect(_key('sidebar_all_devices'), findsOneWidget);
    },
    variant: windows,
  );

  testWidgets(
    'sidebar search filters online desktops locally and preserves selection',
    (tester) async {
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: [
          _pc,
          _mac.copyWith(name: 'Studio Mac', alias: '编辑室'),
        ],
      );
      final search = _key('sidebar_device_search');
      final first = _key('sidebar_device_${_pc.id}');
      final second = _key('sidebar_device_${_mac.id}');
      for (final term in ['STUDIO mac', '编辑室', '710 001 003']) {
        await tester.enterText(search, term);
        await tester.pumpAndSettle();
        expect(first, findsNothing);
        expect(second, findsOneWidget);
      }
      await tester.enterText(search, 'no results');
      await tester.pumpAndSettle();
      expect(find.text('没有匹配的在线桌面'), findsOneWidget);
      expect(_key('sidebar_all_devices'), findsOneWidget);
      await tester.tap(_key('sidebar_search_clear'));
      await tester.pumpAndSettle();
      expect(first, findsOneWidget);
      expect(second, findsOneWidget);
      expect(find.text(_pc.name), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets('sidebar can reach online desktops beyond the first five', (
    tester,
  ) async {
    final peers = List.generate(
      60,
      (i) => YqDeviceItem(
        id: '${810000000 + i}',
        name: 'Desk ${i.toString().padLeft(2, '0')}',
        platform: 'windows',
        online: true,
        controlled: false,
        accountBound: true,
      ),
    );
    final bridge = await _openDevices(tester, showAll: false, devices: peers);
    final last = _key('sidebar_device_${peers.last.id}');
    expect(last, findsNothing);
    final scroll = find.descendant(
      of: _key('sidebar_desktop_devices'),
      matching: find.byType(Scrollable),
    );
    await tester.scrollUntilVisible(last, 180, scrollable: scroll);
    await tester.pumpAndSettle();
    await tester.tap(last);
    await tester.pumpAndSettle();
    expect(find.text(peers.last.name), findsOneWidget);
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
    expect(tester.takeException(), isNull);
  }, variant: windows);

  testWidgets(
    'a late directory opens the first bound peer only on an idle home',
    (tester) async {
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: const [],
      );
      expect(_key('device_overview'), findsNothing);
      bridge.setMockState(bridge.state.copyWith(devices: [_pc]));
      await tester.pumpAndSettle();
      expect(_key('device_overview'), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets(
    'an arriving peer never replaces a manual connection in progress',
    (tester) async {
      final bridge = await _openDevices(
        tester,
        showAll: false,
        devices: const [],
      );
      await tester.tap(_key('partner_id_field'));
      await tester.enterText(_key('partner_id_field'), '123456789');
      bridge.setMockState(bridge.state.copyWith(devices: [_pc]));
      await tester.pumpAndSettle();
      expect(_key('partner_id_field'), findsOneWidget);
      expect(_key('sidebar_device_${_pc.id}'), findsOneWidget);
      expect(_key('device_overview'), findsNothing);
    },
    variant: windows,
  );

  testWidgets(
    'desktop opens a bound device locally and Ctrl+F searches all devices',
    (tester) async {
      final bridge = await _openDevices(tester, showAll: false);
      expect(_key('device_overview'), findsOneWidget);
      expect(_key('device_enter'), findsOneWidget);
      expect(find.byType(Texture), findsNothing);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.keyF);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      final field = tester.widget<TextField>(_key('devices_search_field'));
      expect(field.focusNode!.hasFocus, isTrue);
      bridge.refresh();
      await tester.pumpAndSettle();
      expect(_key('device_overview'), findsNothing);
      await tester.tap(_key('nav_item_assist'));
      await tester.pumpAndSettle();
      await tester.tap(_key('sidebar_device_${_mac.id}'));
      await tester.pumpAndSettle();
      expect(_key('device_overview'), findsOneWidget);
      expect(find.text(_mac.name), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets('sidebar device navigation respects unsaved settings', (
    tester,
  ) async {
    final bridge = await _openDevices(tester, showAll: false);
    Future<void> tap(String key) async {
      await tester.ensureVisible(_key(key));
      await tester.pumpAndSettle();
      await tester.tap(_key(key));
      await tester.pumpAndSettle();
    }

    await tap('nav_item_settings');
    await tap('settings_tab_machine');
    await tester.enterText(_key('machine_alias_field'), '保留草稿');
    await tap('sidebar_device_${_pc.id}');
    await tap('settings_keep_editing');
    expect(find.text('保留草稿'), findsOneWidget);
    await tap('sidebar_device_${_pc.id}');
    bridge.setMockState(bridge.state.copyWith(devices: [_mac]));
    await tester.pumpAndSettle();
    await tap('settings_discard_changes');
    expect(_key('device_overview'), findsNothing);
    expect(_key('devices_search_field'), findsOneWidget);
  }, variant: windows);

  testWidgets(
    'Android preview waits for decoder output and discards late replies',
    (tester) async {
      final bridge = await _openDevices(tester);
      await tester.tap(_key('sidebar_device_${_pc.id}'));
      await tester.pumpAndSettle();
      await tester.tap(_key('device_preview'));
      final connected = bridge.state.copyWith(
        session: bridge.state.session.copyWith(frameSeq: 0),
      );
      bridge.setMockState(connected);
      await tester.pumpAndSettle();
      expect(_key('live_device_overview'), findsOneWidget);
      expect(find.byType(Texture), findsNothing);

      final lateOutput = Completer<bool>();
      var attempts = 0;
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('com.yqdesk/video_texture'),
        (call) async {
          if (call.method == 'ensureTexture') return 77;
          if (call.method != 'pushVideoFrame') return null;
          attempts++;
          if (attempts == 3) return lateOutput.future;
          return attempts > 1;
        },
      );
      Future<bool> push() => bridge.videoTexture.pushAndroidVideoFrame(
        codec: 0,
        keyframe: true,
        width: 1280,
        height: 720,
        ptsUs: 0,
        data: Uint8List(1),
      );
      expect(await push(), isFalse);
      expect(bridge.videoTexture.hasAndroidFrame, isFalse);
      expect(await push(), isTrue);
      bridge.refresh();
      await tester.pumpAndSettle();
      expect(_key('device_live_texture'), findsOneWidget);
      final pending = push();
      bridge.setMockState(
        connected.copyWith(
          session: connected.session.copyWith(
            phase: YqSessionPhase.reconnecting,
          ),
        ),
      );
      bridge.setMockState(connected);
      lateOutput.complete(true);
      expect(await pending, isFalse);
      await tester.pumpAndSettle();
      expect(bridge.videoTexture.hasAndroidFrame, isFalse);
      expect(find.byType(Texture), findsNothing);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.android),
  );

  testWidgets('a control session returns to preview without redialing', (
    tester,
  ) async {
    final bridge = await _openDevices(tester);
    await tester.tap(_key('sidebar_device_${_pc.id}'));
    await tester.pumpAndSettle();
    await tester.tap(_key('device_enter'));
    await tester.pumpAndSettle();
    expect(bridge.state.session.readOnly, isFalse);
    await tester.tap(_key('session_controls'));
    await tester.pumpAndSettle();
    await tester.tap(_key('hud_menu_more'));
    await tester.pumpAndSettle();
    await tester.tap(_key('hud_device_preview'));
    await tester.pumpAndSettle();
    expect(_key('device_live_texture'), findsOneWidget);
    expect(_key('session_controls'), findsNothing);
    expect(find.byType(Texture), findsOneWidget);
    final keys = bridge.mockKeys.length;
    final clicks = bridge.mockMouseButtons.length;
    await tester.tapAt(tester.getCenter(_key('device_live_texture')));
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
    expect(bridge.mockKeys, hasLength(keys));
    expect(bridge.mockMouseButtons, hasLength(clicks));
    await tester.tap(_key('device_enter'));
    await tester.pumpAndSettle();
    expect(_key('session_controls'), findsOneWidget);
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      hasLength(1),
    );
    expect(bridge.state.session.readOnly, isFalse);
  }, variant: windows);

  testWidgets(
    'selecting a device is local and preview enters the same read-only session',
    (tester) async {
      final bridge = await _openDevices(tester);
      final connects = bridge.mockDispatchedCommands.where(
        (c) => c['op'] == 'connect',
      );
      for (final device in [_mac, _pc]) {
        await tester.tap(_key('sidebar_device_${device.id}'));
        await tester.pumpAndSettle();
        expect(_key('device_overview'), findsOneWidget);
        expect(find.byType(Texture), findsNothing);
        expect(
          find.descendant(
            of: _key('device_enter'),
            matching: find.byIcon(device == _mac ? Icons.apple : Icons.window),
          ),
          findsOneWidget,
        );
        expect(
          tester.getRect(find.byType(DeviceCover)).right,
          lessThan(tester.getRect(_key('device_enter')).left),
        );
        expect(connects, isEmpty);
      }

      await tester.tap(_key('device_preview'));
      await tester.pumpAndSettle();
      expect(connects.single['permission'], 'view');
      expect(connects.single['target'], _pc.id);
      expect(_key('live_device_overview'), findsOneWidget);
      expect(_key('device_live_texture'), findsOneWidget);
      expect(tester.widget<Texture>(find.byType(Texture)).textureId, 77);
      expect(
        tester.getRect(_key('device_live_texture')).right,
        lessThan(tester.getRect(_key('device_disconnect')).left),
      );

      await tester.tap(_key('device_enter'));
      await tester.pumpAndSettle();
      expect(_key('live_device_overview'), findsNothing);
      expect(tester.widget<Texture>(find.byType(Texture)).textureId, 77);
      expect(bridge.state.session.readOnly, isTrue);
      expect(connects, hasLength(1));
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      expect(find.byType(Texture), findsNothing);
      expect(_key('sidebar_all_devices'), findsOneWidget);
    },
    variant: windows,
  );

  testWidgets('selection follows identity and clears on an account change', (
    tester,
  ) async {
    final bridge = await _openDevices(tester);
    await tester.tap(_key('sidebar_device_${_pc.id}'));
    await tester.pumpAndSettle();
    bridge.setMockState(
      bridge.state.copyWith(devices: [_mac, _pc.copyWith(online: false)]),
    );
    await tester.pumpAndSettle();
    expect(_key('device_overview'), findsOneWidget);
    expect(_key('device_enter'), findsNothing);
    await tester.tap(_key('device_preview'));
    await tester.pumpAndSettle();
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
    bridge.setMockState(
      bridge.state.copyWith(
        account: bridge.state.account.copyWith(username: '其他用户'),
      ),
    );
    await tester.pumpAndSettle();
    expect(_key('device_overview'), findsNothing);
    expect(_key('sidebar_all_devices'), findsOneWidget);
  }, variant: windows);

  testWidgets(
    'preview waits for the first authorized frame and clears on disconnect',
    (tester) async {
      final bridge = await _openDevices(tester, dark: true);
      await tester.tap(_key('sidebar_device_${_mac.id}'));
      await tester.pumpAndSettle();
      await tester.tap(_key('device_preview'));
      final connected = bridge.state;
      expect(connected.session.readOnly, isTrue);
      bridge.setMockState(
        connected.copyWith(session: connected.session.copyWith(frameSeq: 0)),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      expect(_key('live_device_overview'), findsOneWidget);
      expect(find.byType(Texture), findsNothing);

      bridge.setMockState(connected);
      tester.view.physicalSize = const Size(360, 800);
      await tester.pumpAndSettle();
      expect(_key('device_live_texture'), findsOneWidget);
      expect(
        tester.getRect(_key('device_live_texture')).bottom,
        lessThan(tester.getRect(_key('device_enter')).top),
      );
      expect(tester.takeException(), isNull);

      // A reconnect can still carry the old frame dimensions and sequence.
      bridge.setMockState(
        connected.copyWith(
          session: connected.session.copyWith(
            phase: YqSessionPhase.reconnecting,
          ),
        ),
      );
      await tester.pump();
      expect(find.byType(Texture), findsNothing);
      expect(_key('touch_trackpad_layer'), findsNothing);
      bridge.setMockState(
        connected.copyWith(
          prompt: const YqPromptRequest(text: '请求连接', trustOffered: false),
        ),
      );
      await tester.pump();
      expect(find.byType(Texture), findsNothing);
      bridge.setMockState(connected);
      await tester.pumpAndSettle();
      expect(_key('device_live_texture'), findsOneWidget);

      bridge.disconnectSession();
      await tester.pumpAndSettle();
      expect(_key('live_device_overview'), findsNothing);
      expect(find.byType(Texture), findsNothing);
    },
    variant: windows,
  );

  testWidgets('a device going offline during approval cannot start a preview', (
    tester,
  ) async {
    final bridge = await _openDevices(tester);
    bridge.setMockState(
      bridge.state.copyWith(
        account: bridge.state.account.copyWith(requirePassword: true),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(_key('sidebar_device_${_pc.id}'));
    await tester.pumpAndSettle();
    await tester.tap(_key('device_preview'));
    await tester.pumpAndSettle();
    await tester.enterText(_key('password_connect_code_field'), '12345678');
    bridge.setMockState(
      bridge.state.copyWith(devices: [_pc.copyWith(online: false), _mac]),
    );
    await tester.pumpAndSettle();
    await tester.tap(_key('password_connect_submit_btn'));
    await tester.pumpAndSettle();
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
    expect(find.byType(Texture), findsNothing);
  }, variant: windows);
}
