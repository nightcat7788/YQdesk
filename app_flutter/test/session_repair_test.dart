import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Finder _key(String name) => find.byKey(Key(name));

YqConnectionTrace _trace(List<Map<String, String>> events) =>
    YqConnectionTrace.tryParse({
      'attemptId': '98ab65cd',
      'events': [
        for (var i = 0; i < events.length; i++)
          {...events[i], 'elapsedMs': i * 50},
      ],
    })!;

const _check = {'stage': 'checking'};
const _failedLan = {
  'stage': 'unavailable',
  'route': 'lan',
  'reason': 'no_lan_address',
};
const _gnb = YqGnbState(
  supported: true,
  enabled: true,
  running: true,
  binaryFound: true,
  wintunFound: true,
);

Future<YqFfiBridge> _open(
  WidgetTester tester,
  String reason, {
  Size size = const Size(1120, 800),
  YqGnbState network = _gnb,
  ThemeMode theme = ThemeMode.light,
  String? lanFailure,
  String? peerPlatform,
  bool preview = false,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(
    initialState: YqState(
      deviceId: '123456789',
      networkRouteMode: reason == 'gnb_disabled' ? 'standard' : 'gnb_first',
      gnb: network,
      devices: [
        if (peerPlatform != null)
          YqDeviceItem(
            id: '987654321',
            name: '书房',
            platform: peerPlatform,
            online: true,
            accountBound: true,
            controlled: false,
          ),
        if (lanFailure != null)
          const YqDeviceItem(
            id: '987654321',
            name: '工作站',
            platform: 'windows',
            online: true,
            controlled: false,
            isLan: true,
            lanAddr: '192.168.1.3:65057',
          ),
      ],
    ),
  );
  addTearDown(bridge.dispose);
  bridge.connect(
    target: '987654321',
    code: '',
    permission: 'view',
    preview: preview,
  );
  bridge.setMockState(
    bridge.state.copyWith(
      session: const YqSessionState(
        phase: YqSessionPhase.error,
        error: '旧版提示密码不正确',
      ),
      connectionTrace: _trace([
        _check,
        if (lanFailure != null) ...[
          {'stage': 'candidate', 'route': 'lan'},
          {..._failedLan, 'reason': lanFailure},
          {'stage': 'unavailable', 'route': 'gnb', 'reason': 'gnb_not_running'},
        ] else if (reason.startsWith('gnb_')) ...[
          _failedLan,
          {'stage': 'unavailable', 'route': 'gnb', 'reason': reason},
        ],
        {
          'stage': reason == 'cancelled' ? 'cancelled' : 'failed',
          'reason': reason,
        },
      ]),
    ),
  );
  bridge.mockDispatchedCommands.clear();
  await tester.pumpWidget(YqDeskApp(bridge: bridge, initialThemeMode: theme));
  await tester.pumpAndSettle();
  return bridge;
}

void main() {
  for (final platform in ['macos', 'macos-desktop', 'windows']) {
    testWidgets('route advice for an online $platform without a LAN address', (
      tester,
    ) async {
      final bridge = await _open(
        tester,
        'gnb_not_ready',
        peerPlatform: platform,
      );
      expect(find.text('两条线路均不可用'), findsOneWidget);
      expect(find.text('未找到同网段地址'), findsOneWidget);
      expect(find.text('GNB 尚未打通'), findsOneWidget);
      final mac = platform != 'windows';
      expect(find.textContaining('Mac 端'), mac ? findsOneWidget : findsNothing);
      expect(find.textContaining('保存并应用'), mac ? findsOneWidget : findsNothing);
      await tester.tap(find.text('查看 GNB 节点'));
      await tester.pumpAndSettle();
      expect(_key('gnb_refresh_status'), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
    });
  }

  for (final (failure, terminal, title) in [
    ('lan_failed', 'gnb_not_running', '局域网直连失败'),
    ('timeout', 'lan_failed', '局域网直连超时'),
  ]) {
    testWidgets(
      'an attempted LAN dial remains actionable when $terminal ends the trace',
      (tester) async {
        final bridge = await _open(
          tester,
          terminal,
          lanFailure: failure,
          network: const YqGnbState(supported: true, serviceManaged: true),
          size: const Size(360, 800),
          theme: ThemeMode.dark,
        );
        expect(find.text(title), findsOneWidget);
        expect(find.text('$title · GNB 未运行'), findsOneWidget);
        expect(find.text('GNB 未运行'), findsOneWidget);
        expect(find.textContaining('局域网直连无需 GNB'), findsOneWidget);
        expect(find.textContaining('防火墙'), findsOneWidget);
        expect(find.text('打开组网设置'), findsNothing);
        expect(find.textContaining('旧版提示密码'), findsNothing);
        expect(bridge.state.connectionTrace!.events.last.reason, terminal);
        await tester.tap(_key('session_repair_action'));
        await tester.pumpAndSettle();
        expect(bridge.state.session.phase, YqSessionPhase.idle);
        expect(_key('devices_filter_lan'), findsOneWidget);
        expect(
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
          isEmpty,
        );
        expect(tester.takeException(), isNull);
      },
    );
  }

  test('earlier LAN errors never override a later refusal or retry', () {
    final failed = {..._failedLan, 'reason': 'timeout'};
    for (final reason in ['identity_changed', 'permission_denied']) {
      final trace = _trace([
        _check,
        failed,
        {'stage': 'failed', 'reason': reason},
      ]);
      expect(trace.lanDialFailureLabel, isNull);
      expect(trace.summary, trace.events.last.description);
    }
    final retry = _trace([
      _check,
      failed,
      {'stage': 'retrying'},
      _check,
      _failedLan,
      {'stage': 'failed', 'reason': 'gnb_not_running'},
    ]);
    expect(retry.lanDialFailureLabel, isNull);
    expect(retry.summary, '连接失败 · GNB 未运行');
  });

  test('new dial clears earlier lane errors and frame evidence', () {
    final trace = _trace([
      _check,
      _failedLan,
      {'stage': 'first_frame'},
      {'stage': 'disconnected'},
      {'stage': 'retrying'},
      _check,
      {'stage': 'selected', 'route': 'lan'},
    ]);
    expect(trace.failureOn(YqSessionRoute.lan), isNull);
    expect(trace.firstFrameSubmitted, isFalse);
  });
  testWidgets(
    'mobile shows both paths, runs diagnostics in place and previews events',
    (tester) async {
      final bridge = await _open(
        tester,
        'gnb_failed',
        size: const Size(320, 568),
        theme: ThemeMode.dark,
      );
      expect(find.text('局域网直连'), findsOneWidget);
      expect(find.text('未找到同网段地址'), findsOneWidget);
      expect(find.text('GNB 跨网'), findsOneWidget);
      expect(find.text('旧版提示密码不正确'), findsNothing);
      await tester.ensureVisible(_key('session_run_doctor'));
      await tester.tap(_key('session_run_doctor'));
      await tester.pumpAndSettle();
      expect(find.text('物理局域网 IPv4'), findsOneWidget);
      expect(bridge.state.session.phase, YqSessionPhase.error);
      await tester.ensureVisible(find.text('最近一次连接'));
      await tester.tap(find.text('最近一次连接'));
      await tester.pumpAndSettle();
      expect(_key('copy_connection_trace'), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where(
          (c) => c['op'] == 'network_doctor_run',
        ),
        hasLength(1),
      );
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
      expect(tester.takeException(), isNull);
    },
  );

  for (final reason in [
    'identity_changed',
    'cancelled',
    'permission_denied',
    'authorization_timeout',
  ]) {
    testWidgets(
      '$reason blocks the credential retry despite misleading old text',
      (tester) async {
        final bridge = await _open(tester, reason);
        expect(_key('stream_error_retry_code_input'), findsNothing);
        expect(_key('stream_error_retry_connect_btn'), findsNothing);
        await tester.tap(
          _key(
            reason == 'cancelled'
                ? 'stream_error_back_home_btn'
                : 'session_repair_action',
          ),
        );
        await tester.pumpAndSettle();
        expect(bridge.state.session.phase, YqSessionPhase.idle);
        expect(
          bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
          isEmpty,
        );
        if (reason != 'cancelled') {
          expect(_key('global_quick_connect_btn'), findsNothing);
        }
      },
    );
  }

  testWidgets(
    'an explicit password retry preserves the original read-only grant',
    (tester) async {
      final bridge = await _open(tester, 'password_required');
      await tester.enterText(_key('stream_error_retry_code_input'), 'ABCD');
      await tester.tap(_key('stream_error_retry_connect_btn'));
      await tester.pumpAndSettle();
      final request = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(request['permission'], 'view');
      expect(request['target'], '987654321');
      expect(request['code'], 'ABCD');
    },
  );

  testWidgets(
    'preview identifies the selected device and preserves read-only mode',
    (tester) async {
      final bridge = await _open(
        tester,
        'password_required',
        peerPlatform: 'windows',
        preview: true,
        size: const Size(360, 640),
      );
      expect(find.text('书房'), findsOneWidget);
      expect(find.text('桌面预览 · 仅观看'), findsOneWidget);
      expect(tester.takeException(), isNull);
      await tester.enterText(_key('stream_error_retry_code_input'), 'ABCD');
      await tester.tap(_key('stream_error_retry_connect_btn'));
      await tester.pump();
      expect(bridge.startInDesktopPreview, isTrue);
      expect(
        bridge.mockDispatchedCommands.lastWhere(
          (c) => c['op'] == 'connect',
        )['permission'],
        'view',
      );
    },
  );

  testWidgets('unlisted targets never expose the raw dial target', (
    tester,
  ) async {
    await _open(tester, 'password_required');
    expect(find.text('仅观看'), findsOneWidget);
    expect(find.textContaining('987654321'), findsNothing);
  });

  testWidgets('a changed room invalidates a credential request', (
    tester,
  ) async {
    final bridge = await _open(tester, 'password_required');
    await tester.enterText(_key('stream_error_retry_code_input'), 'ABCD');
    bridge.setMockState(
      bridge.state.copyWith(
        gnb: const YqGnbState(generation: 1, roomId: 'other'),
      ),
    );
    await tester.pumpAndSettle();
    expect(_key('stream_error_retry_connect_btn'), findsNothing);
    expect(find.textContaining('设备或网络状态已变化'), findsOneWidget);
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
  });

  testWidgets('local GNB setup takes priority over advice for a Mac peer', (
    tester,
  ) async {
    await _open(
      tester,
      'gnb_not_ready',
      peerPlatform: 'macos',
      network: const YqGnbState(supported: true, serviceManaged: true),
    );
    expect(find.text('打开组网设置'), findsOneWidget);
    expect(find.textContaining('Mac 端'), findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('Mac repair only requires the bundled OpenGNB tools', (
    tester,
  ) async {
    final bridge = await _open(
      tester,
      'gnb_not_ready',
      peerPlatform: 'macos-desktop',
      network: const YqGnbState(supported: true),
    );
    expect(find.textContaining('包含 OpenGNB 的 Mac 版'), findsOneWidget);
    bridge.setMockState(
      bridge.state.copyWith(gnb: bridge.state.gnb.copyWith(binaryFound: true)),
    );
    await tester.pumpAndSettle();
    expect(find.text('打开组网设置'), findsOneWidget);
    expect(find.textContaining('Wintun'), findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('missing Wintun jumps to the actual component settings', (
    tester,
  ) async {
    final bridge = await _open(
      tester,
      'gnb_not_running',
      network: const YqGnbState(supported: true, binaryFound: true),
    );
    expect(find.text('检查组件'), findsOneWidget);
    expect(find.textContaining('Wintun'), findsOneWidget);
    await tester.tap(_key('session_repair_action'));
    await tester.pumpAndSettle();
    expect(find.text('GNB 组网').hitTestable(), findsOneWidget);
    expect(bridge.state.networkRouteMode, 'gnb_first');
  });

  testWidgets('LAN-only policy stays intact when inspecting route settings', (
    tester,
  ) async {
    final bridge = await _open(tester, 'gnb_disabled');
    await tester.tap(_key('session_repair_action'));
    await tester.pumpAndSettle();
    expect(_key('route_mode_gnb_first_btn').hitTestable(), findsOneWidget);
    expect(bridge.state.networkRouteMode, 'standard');
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'gnb_refresh'),
      isEmpty,
    );
  });

  testWidgets('invalid lease refreshes once without redialing', (tester) async {
    final bridge = await _open(tester, 'gnb_lease_invalid');
    await tester.tap(_key('session_repair_action'));
    await tester.pumpAndSettle();
    expect(_key('gnb_refresh_status'), findsOneWidget);
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'gnb_refresh'),
      hasLength(1),
    );
    expect(
      bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
      isEmpty,
    );
  });

  testWidgets('a confirmed route does not imply a first frame', (tester) async {
    final bridge = await _open(tester, 'gnb_lease_invalid');
    const selected = {'stage': 'selected', 'route': 'lan'};
    bridge.setMockState(
      bridge.state.copyWith(
        connectionTrace: _trace([_check, selected]),
        session: const YqSessionState(
          phase: YqSessionPhase.connected,
          hudPathKind: 'lan',
        ),
      ),
    );
    await tester.pump();
    expect(find.text('已连接 · 局域网直连'), findsOneWidget);
    expect(find.text('等待首帧确认'), findsOneWidget);
    bridge.setMockState(
      bridge.state.copyWith(
        connectionTrace: _trace([
          _check,
          selected,
          {'stage': 'first_frame'},
        ]),
      ),
    );
    await tester.pump();
    expect(find.text('首帧已提交'), findsOneWidget);
  });
}
