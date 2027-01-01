import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/gnb_network.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _peer = YqGnbPeer(
  nodeId: 2,
  label: '工作站',
  virtualIp: '10.199.0.2',
  direct: true,
  latencyMs: 8,
);
const _device = YqDeviceItem(
  id: '619204831',
  name: '设计部渲染主机',
  platform: 'Windows',
  online: true,
  controlled: false,
  gnbIp: '10.199.0.2',
);
const _lan = YqLanDeviceItem(
  id: 'lan:ZGVzaWdu',
  endpointId: '1234',
  shortId: '619204831',
  name: '设计部渲染主机',
  gnbIp: '10.199.0.2',
);
const _state = YqState(
  deviceId: '482910635',
  networkRouteMode: 'gnb_first',
  gnb: YqGnbState(
    supported: true,
    enabled: true,
    running: true,
    binaryFound: true,
    wintunFound: true,
    localNodeId: 1,
    virtualIp: '10.199.0.1',
    directPeerCount: 2,
    peers: [
      _peer,
      YqGnbPeer(
        nodeId: 3,
        label: '异地节点',
        virtualIp: '10.199.0.3',
        direct: true,
      ),
    ],
  ),
  devices: [_device],
);
const _connectKey = Key('gnb_connect_10.199.0.2');

Future<YqFfiBridge> _pump(
  WidgetTester tester,
  YqState state, {
  Size size = const Size(1280, 860),
  ThemeMode mode = ThemeMode.light,
}) async {
  final bridge = YqFfiBridge.mock(initialState: state);
  addTearDown(bridge.dispose);
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(YqDeskApp(bridge: bridge, initialThemeMode: mode));
  await tester.pumpAndSettle();
  return bridge;
}

void main() {
  testWidgets(
    'device filter follows live GNB connectivity, not assigned addresses',
    (tester) async {
      const pending = YqDeviceItem(
        id: '567123432',
        name: '待确认的 Mac',
        platform: 'macos',
        online: true,
        controlled: false,
        gnbIp: '10.199.0.3',
        gnbDirect: false,
      );
      final bridge = await _pump(
        tester,
        _state.copyWith(devices: const [_device, pending]),
      );
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();
      expect(find.text('GNB 可用 (1)'), findsOneWidget);
      expect(find.text(pending.name), findsOneWidget);
      await tester.tap(find.byKey(const Key('devices_filter_gnb')));
      await tester.pumpAndSettle();
      expect(find.text(pending.name), findsNothing);
      expect(find.text(_device.name), findsOneWidget);
      bridge.setMockState(bridge.state.copyWith(gnb: const YqGnbState()));
      await tester.pumpAndSettle();
      expect(find.text('GNB 可用 (0)'), findsOneWidget);
      expect(find.text(_device.name), findsNothing);
      await tester.tap(find.byKey(const Key('devices_filter_all')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('devices_filter_gnb')), findsNothing);
      expect(find.text(_device.name), findsOneWidget);
    },
  );

  test('A subnet, notice or name is not evidence of a session path', () {
    expect(
      const YqSessionState(
        peerLabel: '10.199.0.2',
        notice: 'GNB 连接失败',
      ).resolvedLinkLabel,
      '正在确认线路',
    );
    expect(
      const YqSessionState(hudPathKind: 'p2p').resolvedLinkLabel,
      'P2P 直连',
    );
    expect(
      const YqSessionState(hudRelay: true, peerLabel: 'GNB').resolvedLinkLabel,
      'Relay 中继',
    );
    expect(_device.isGnbDirect, isFalse);
    expect(_lan.isGnbDirect, isFalse);
  });

  test('Only an active, positively reported tunnel and a known target enable connect', () {
    final network = GnbNetwork(_state);
    expect(network.nodes.first.device, _device);
    expect(network.nodes.first.canConnect, isTrue);
    expect(network.nodes.first.matches('619 204 831'), isTrue);
    final changed = GnbNetwork(
      _state.copyWith(gnb: _state.gnb.copyWith(generation: 1)),
    );
    expect(changed.stillMatches(network.nodes.first, _state.gnb), isFalse);
    expect(network.nodes.last.direct, isTrue);
    expect(network.nodes.last.canConnect, isFalse);
    for (final state in [
      _state.copyWith(gnb: _state.gnb.copyWith(running: false)),
      _state.copyWith(
        gnb: _state.gnb.copyWith(peers: []),
        devices: [_device.copyWith(gnbDirect: true)],
      ),
      _state.copyWith(
        gnb: _state.gnb.copyWith(peers: [_peer.copyWith(direct: false)]),
        devices: [_device.copyWith(gnbDirect: true)],
      ),
      _state.copyWith(devices: [_device.copyWith(gnbDirect: false)]),
    ]) {
      final node = GnbNetwork(state).at(_peer.virtualIp)!;
      expect(node.direct, isFalse);
      expect(node.canConnect, isFalse);
    }
    for (final state in [
      _state.copyWith(networkRouteMode: 'standard'),
      _state.copyWith(gnb: _state.gnb.copyWith(busy: true)),
      _state.copyWith(devices: [_device.copyWith(online: false)]),
      _state.copyWith(
        devices: [
          YqDeviceItem.fromJson({..._device.toJson(), 'id': '10.199.0.2'}),
        ],
      ),
    ]) {
      final node = GnbNetwork(state).at(_peer.virtualIp)!;
      expect(node.direct, isTrue);
      expect(node.canConnect, isFalse);
    }
  });

  test('Self and ambiguous addresses are never dialled. Aliases coalesce only with evidence', () {
    final lan = GnbNetwork(_state.copyWith(lanDevices: [_lan]));
    expect(lan.nodes, hasLength(2));
    expect(lan.nodes.first.device!.effectiveTarget, _lan.id);
    expect(lan.nodes.first.canConnect, isTrue);
    expect(
      GnbNetwork(_state.copyWith(deviceId: '619 204 831')).at(_peer.virtualIp),
      isNull,
    );
    expect(
      GnbNetwork(_state.copyWith(gnb: _state.gnb.copyWith(localNodeId: 2)))
          .at(_peer.virtualIp),
      isNull,
    );
    for (final state in [
      _state.copyWith(
        devices: [
          _device,
          YqDeviceItem.fromJson({..._device.toJson(), 'id': '111222333'}),
        ],
      ),
      _state.copyWith(lanDevices: [_lan.copyWith(shortId: '')]),
      _state.copyWith(
        lanDevices: [
          _lan,
          _lan.copyWith(id: 'lan:different'),
        ],
      ),
      _state.copyWith(
        devices: [
          _device,
          _device.copyWith(gnbIp: '10.199.0.3'),
        ],
      ),
      _state.copyWith(
        gnb: _state.gnb.copyWith(peers: [_peer, _peer.copyWith(nodeId: 5)]),
      ),
    ]) {
      final node = GnbNetwork(state).at(_peer.virtualIp)!;
      expect(node.conflict, isTrue);
      expect(node.canConnect, isFalse);
    }
  });

  const owner = YqAccountState(
    loggedIn: true,
    username: 'owner',
    thisDeviceBound: true,
  );
  Future<YqFfiBridge> tapGnbPeer(
    WidgetTester tester,
    YqAccountState account, {
    required bool bound,
  }) async {
    final bridge = await _pump(
      tester,
      _state.copyWith(
        account: account,
        devices: [_device.copyWith(accountBound: bound)],
      ),
    );
    await tester.tap(find.byKey(const Key('nav_item_gnb')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(_connectKey));
    await tester.pumpAndSettle();
    return bridge;
  }

  testWidgets(
    'GNB starts an authenticated dial for a bound account peer without asking for a code',
    (tester) async {
      final bridge = await tapGnbPeer(tester, owner, bound: true);
      expect(find.byKey(const Key('password_connect_dialog')), findsNothing);
      final command = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(command['target'], _device.id);
      expect(command['code'], isEmpty);
      expect(command['permission'], 'control');
    },
  );

  for (final (reason, account, bound) in [
    ('signed out', owner.copyWith(loggedIn: false), true),
    ('unbound controller', owner.copyWith(thisDeviceBound: false), true),
    ('unbound peer', owner, false),
    ('explicit password policy', owner.copyWith(requirePassword: true), true),
  ]) {
    testWidgets('GNB keeps the connection prompt for $reason', (tester) async {
      final bridge = await tapGnbPeer(tester, account, bound: bound);
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    });
  }

  testWidgets(
    'GNB-first opens directly. Filter and submit through normal authentication',
    (tester) async {
      final bridge = await _pump(tester, _state.copyWith(lanDevices: [_lan]));
      expect(find.text('已打通 2 个内网节点'), findsOneWidget);
      expect(find.textContaining('未匹配 YQdesk 设备'), findsOneWidget);
      expect(find.byKey(const Key('gnb_connect_10.199.0.3')), findsNothing);
      final search = find.byKey(const Key('gnb_search'));
      await tester.enterText(search, '10.199.0.3');
      await tester.pumpAndSettle();
      expect(find.byKey(_connectKey), findsNothing);
      await tester.enterText(search, '设计部');
      await tester.pumpAndSettle();
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(_connectKey));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, isEmpty);
      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        '12345678',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pump();
      final command = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(command['target'], _lan.id);
      expect(command['permission'], 'control');
      expect(command['code'], '12345678');
    },
  );

  testWidgets('Open the status badge without changing automatic routing', (
    tester,
  ) async {
    final bridge = await _pump(
      tester,
      _state.copyWith(networkRouteMode: 'auto'),
    );
    bridge.clearMockInputLogs();
    await tester.tap(find.byKey(const Key('open_gnb_status')));
    await tester.pumpAndSettle();
    expect(find.byKey(_connectKey), findsOneWidget);
    expect(bridge.mockDispatchedCommands, isEmpty);
    expect(bridge.state.networkRouteMode, 'auto');
    expect(find.text('GNB 跨网'), findsOneWidget);
    await tester.tap(find.byKey(const Key('gnb_refresh_status')));
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands.single['op'], 'gnb_refresh');
  });

  testWidgets('A changed room while entering a password prevents dispatch', (
    tester,
  ) async {
    final bridge = await _pump(tester, _state);
    await tester.tap(find.byKey(_connectKey));
    await tester.pumpAndSettle();
    await tester.enterText(
      find.byKey(const Key('password_connect_code_field')),
      '12345678',
    );
    bridge.clearMockInputLogs();
    bridge.setMockState(
      _state.copyWith(
        gnb: _state.gnb.copyWith(mode: 'room', roomId: 'new'),
      ),
    );
    await tester.pump();
    await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands, isEmpty);
    expect(find.textContaining('内网状态已改变'), findsOneWidget);
  });

  testWidgets(
    'Standard policy keeps normal home, shows why, and links to visible route controls',
    (tester) async {
      final bridge = await _pump(
        tester,
        _state.copyWith(networkRouteMode: 'standard'),
      );
      expect(find.byKey(_connectKey), findsNothing);
      await tester.tap(find.byKey(const Key('nav_item_gnb')));
      await tester.pumpAndSettle();
      expect(find.text('仅使用局域网直连'), findsOneWidget);
      expect(find.text('局域网直连'), findsOneWidget);
      expect(find.byKey(_connectKey), findsNothing);
      await tester.tap(find.byKey(const Key('gnb_setup')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('route_mode_gnb_first_btn')).hitTestable(),
        findsOneWidget,
      );
      expect(bridge.state.networkRouteMode, 'standard');
    },
  );

  testWidgets(
    'Mac can join a room without Wintun or a legacy custom configuration',
    (tester) async {
      final bridge = await _pump(
        tester,
        _state.copyWith(
          gnb: const YqGnbState(
            supported: true,
            binaryFound: true,
            mode: 'custom_conf',
            customConfDir: '/old/conf',
          ),
        ),
      );
      expect(find.text('配置内网'), findsOneWidget);
      expect(find.textContaining('自定义'), findsNothing);
      await tester.tap(find.byKey(const Key('gnb_refresh_status')));
      await tester.pumpAndSettle();
      expect(bridge.state.gnb.statusKind, 'info');
      await tester.tap(find.byKey(const Key('gnb_setup')));
      await tester.pumpAndSettle();
      expect(find.textContaining('管理员授权'), findsOneWidget);
      expect(find.textContaining('utun'), findsOneWidget);
      expect(find.textContaining('WinTun'), findsNothing);
      expect(find.text('自定义 conf 目录'), findsNothing);
      expect(find.byKey(const Key('gnb_conf_dir_field')), findsNothing);
      expect(find.byKey(const Key('gnb_account_mode_info')), findsOneWidget);
      await tester.tap(find.text('房间号组网'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byKey(const Key('gnb_room_id_field')), 'mac');
      final apply = find.byKey(const Key('gnb_apply_btn'));
      await tester.ensureVisible(apply);
      await tester.tap(apply);
      await tester.pumpAndSettle();
      final command = bridge.mockDispatchedCommands.last;
      expect(command['mode'], 'room');
      expect(command['customConfDir'], '');
      expect(bridge.state.gnb.customConfDir, isEmpty);
      expect(bridge.state.gnb.running, isTrue);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.macOS),
  );

  testWidgets('Mac distinguishes saved GNB settings from a running tunnel', (
    tester,
  ) async {
    const ready = YqGnbState(supported: true, binaryFound: true);
    final bridge = await _pump(tester, _state.copyWith(gnb: ready));
    await tester.tap(find.byKey(const Key('gnb_setup')));
    await tester.pumpAndSettle();
    expect(find.text('OpenGNB 组件就绪 · 未启用'), findsOneWidget);

    final saved = ready.copyWith(enabled: true);
    bridge.setMockState(bridge.state.copyWith(gnb: saved));
    await tester.pumpAndSettle();
    final toggle = find.byKey(const Key('gnb_enable_switch'));
    expect(tester.widget<Switch>(toggle).value, isTrue);
    expect(find.text('配置已保存 · GNB 尚未运行'), findsOneWidget);

    bridge.setMockState(bridge.state.copyWith(gnb: saved.copyWith(busy: true)));
    await tester.pump();
    expect(find.text('GNB 正在启动'), findsOneWidget);
    expect(tester.widget<Switch>(toggle).onChanged, isNull);

    const error = 'Mac 虚拟网卡创建或路由配置失败，请检查现有 VPN';
    bridge.setMockState(
      bridge.state.copyWith(
        gnb: saved.copyWith(statusKind: 'error', statusMessage: error),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('配置已保存 · GNB 尚未运行'), findsOneWidget);
    expect(find.text(error), findsOneWidget);

    bridge.setMockState(
      bridge.state.copyWith(
        gnb: saved.copyWith(running: true, virtualIp: '10.199.0.1'),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('已启用 · 本机 10.199.0.1'), findsOneWidget);
    expect(find.text('配置已保存 · GNB 尚未运行'), findsNothing);
    expect(find.text(error), findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Mac without bundled tools can stop GNB but cannot start it', (
    tester,
  ) async {
    final bridge = await _pump(
      tester,
      _state.copyWith(
        gnb: const YqGnbState(
          supported: true,
          enabled: true,
          mode: 'custom_conf',
          customConfDir: '/old/conf',
        ),
      ),
    );
    expect(find.textContaining('包含 OpenGNB 的 Mac 版'), findsOneWidget);
    expect(find.textContaining('.exe'), findsNothing);
    await tester.tap(find.byKey(const Key('gnb_setup')));
    await tester.pumpAndSettle();
    expect(find.textContaining('包含 OpenGNB 的 Mac 版'), findsOneWidget);
    final apply = find.byKey(const Key('gnb_apply_btn'));
    expect(tester.widget<FilledButton>(apply).onPressed, isNull);
    final toggle = find.byKey(const Key('gnb_enable_switch'));
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    expect(bridge.state.gnb.enabled, isFalse);
    expect(bridge.state.gnb.mode, 'custom_conf');
    expect(bridge.state.gnb.customConfDir, '/old/conf');
    expect(tester.widget<Switch>(toggle).onChanged, isNull);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets(
    'Missing components link to GNB configuration without starting a service',
    (tester) async {
      final bridge = await _pump(
        tester,
        _state.copyWith(gnb: const YqGnbState(supported: true)),
      );
      expect(find.text('组网组件不完整'), findsOneWidget);
      expect(find.textContaining('gnb.exe 和 wintun.dll'), findsOneWidget);
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('gnb_setup')));
      await tester.pumpAndSettle();
      expect(find.textContaining('本机缺少 GNB 组件'), findsOneWidget);
      final y = tester.getTopLeft(find.byKey(const Key('network_gnb_card'))).dy;
      expect(y, inInclusiveRange(0, 300));
      expect(bridge.mockDispatchedCommands, isEmpty);
    },
  );

  testWidgets('Unavailable GNB explains LAN-only access in settings', (
    tester,
  ) async {
    final bridge = await _pump(
      tester,
      _state.copyWith(gnb: const YqGnbState()),
    );
    bridge.clearMockInputLogs();
    await tester.tap(find.byKey(const Key('nav_item_settings')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('settings_tab_network')));
    await tester.pumpAndSettle();
    expect(find.textContaining('目前只能使用局域网直连'), findsOneWidget);
    expect(find.byKey(const Key('route_mode_configure_gnb')), findsNothing);
    expect(bridge.state.networkRouteMode, 'gnb_first');
    expect(bridge.mockDispatchedCommands, isEmpty);
  });

  for (final mode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets('Narrow GNB list, search and status updates in $mode', (
      tester,
    ) async {
      final bridge = await _pump(
        tester,
        _state,
        size: const Size(320, 720),
        mode: mode,
      );
      expect(find.text('已打通 2 个内网节点'), findsOneWidget);
      expect(find.text('内网'), findsOneWidget);
      expect(tester.takeException(), isNull);
      await tester.enterText(find.byKey(const Key('gnb_search')), 'no match');
      await tester.pumpAndSettle();
      expect(find.text('没有匹配的节点'), findsOneWidget);
      bridge.setMockState(
        _state.copyWith(gnb: _state.gnb.copyWith(running: false)),
      );
      await tester.pumpAndSettle();
      expect(find.text('内网尚未就绪'), findsOneWidget);
      const hint = '请用同一安装包升级系统服务，仍可使用局域网直连';
      bridge.setMockState(
        _state.copyWith(
          gnb: _state.gnb.copyWith(
            running: false,
            statusKind: 'error',
            statusMessage: hint,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text(hint), findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  }
}
