import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  testWidgets(
    'LAN empty state diagnoses locally and focuses manual entry without connecting',
    (tester) async {
      final bridge = YqFfiBridge.mock(initialState: const YqState());
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(320, 760);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      final doctor = find.byKey(const Key('assist_lan_doctor'));
      final manual = find.byKey(const Key('assist_lan_manual'));
      final target = find.byKey(const Key('partner_id_field'));
      await tester.ensureVisible(doctor);
      await tester.pumpAndSettle();
      bridge.clearMockInputLogs();
      await tester.tap(doctor);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, [{'op': 'network_doctor_run'}]);
      expect(find.textContaining('本机网卡和发现端口检查通过'), findsOneWidget);
      expect(bridge.state.session.phase, YqSessionPhase.idle);

      for (final (id, hint) in [
        ('lan_interface', '请检查网线或 Wi-Fi'),
        ('lan_beacon', '信标异常'),
        ('gnb_runtime', '暂未发现同局域网'),
      ]) {
        bridge.setMockState(
          bridge.state.copyWith(
            doctor: YqNetworkDoctorState(
              items: [YqDoctorItem(id: id, status: 'warn')],
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.textContaining(hint), findsOneWidget);
      }
      bridge.setMockState(
        bridge.state.copyWith(
          doctor: bridge.state.doctor.copyWith(running: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.widget<TextButton>(doctor).onPressed, isNull);
      await tester.ensureVisible(manual);
      await tester.tap(manual);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(target).focusNode!.hasFocus, isTrue);
      expect(target.hitTestable(), findsOneWidget);
      expect(bridge.mockDispatchedCommands, [{'op': 'network_doctor_run'}]);
      expect(tester.takeException(), isNull);
    },
  );

  test(
    'YqState.fromJson parses LAN discovery fields with backward-compatible defaults',
    () {
      // Legacy payload omits lanScanning, lanDevices, and DeviceSnapshot LAN fields.
      final legacy = YqState.fromJson(const {
        'deviceId': '482910635',
        'devices': [
          {
            'id': '619204831',
            'name': 'Legacy PC',
            'platform': 'Windows',
            'online': true,
            'controlled': false,
          },
        ],
      });
      expect(legacy.lanScanning, isFalse);
      expect(legacy.lanDevices, isEmpty);
      expect(legacy.devices.single.isLan, isFalse);
      expect(legacy.devices.single.lanAddr, isEmpty);
      expect(legacy.devices.single.lanTarget, isEmpty);
      expect(legacy.devices.single.effectiveTarget, '619204831');

      // Full LAN discovery payload matching cross-layer camelCase contract.
      final full = YqState.fromJson(const {
        'deviceId': '482910635',
        'lanDiscovery': true,
        'lanScanning': true,
        'lanDevices': [
          {
            'id': 'lan:dGVzdC1wZWVy',
            'endpointId':
                '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
            'shortId': '619204831',
            'name': '研发工作站',
            'platform': 'Windows',
            'lanAddr': '192.168.31.93:65057',
            'ip': '192.168.31.93',
            'accountBound': true,
            'lastSeenUnixMs': 1766680123456,
          },
        ],
        'devices': [
          {
            'id': '619204831',
            'name': '研发工作站',
            'platform': 'Windows',
            'online': true,
            'controlled': false,
            'accountBound': true,
            'isLan': true,
            'lanAddr': '192.168.31.93:65057',
            'lanTarget': 'lan:dGVzdC1wZWVy',
          },
        ],
      });
      expect(full.lanScanning, isTrue);
      expect(full.lanDevices, hasLength(1));
      final lan = full.lanDevices.single;
      expect(lan.id, 'lan:dGVzdC1wZWVy');
      expect(
        lan.endpointId,
        '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
      );
      expect(lan.shortId, '619204831');
      expect(lan.name, '研发工作站');
      expect(lan.platform, 'Windows');
      expect(lan.lanAddr, '192.168.31.93:65057');
      expect(lan.ip, '192.168.31.93');
      expect(lan.accountBound, isTrue);
      expect(lan.lastSeenUnixMs, 1766680123456);

      final dev = full.devices.single;
      expect(dev.isLan, isTrue);
      expect(dev.lanAddr, '192.168.31.93:65057');
      expect(dev.lanTarget, 'lan:dGVzdC1wZWVy');
      expect(dev.effectiveTarget, 'lan:dGVzdC1wZWVy');
      expect(dev.lanIp, '192.168.31.93');
    },
  );

  test(
    'YqFfiBridge.mock preserves default initialState and supports refreshLan merge & LAN connect validation',
    () {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      // Strict mock compatibility: default initial state keeps lanDevices empty and 2 directory devices.
      expect(bridge.state.lanDevices, isEmpty);
      expect(bridge.state.lanScanning, isFalse);
      expect(bridge.state.devices, hasLength(2));

      // Trigger refreshLan -> injects 2 deterministic LAN devices and merges 619204831 in-place.
      final res = bridge.refreshLan();
      expect(res.ok, isTrue);
      expect(bridge.state.lanDevices, hasLength(2));
      expect(bridge.state.devices, hasLength(3));

      final pureLan = bridge.state.lanDevices.firstWhere(
        (d) => !d.accountBound,
      );
      final boundLan = bridge.state.lanDevices.firstWhere(
        (d) => d.accountBound,
      );

      final mergedDevice = bridge.state.devices.firstWhere(
        (d) => d.id == '619204831',
      );
      expect(mergedDevice.isLan, isTrue);
      expect(mergedDevice.lanTarget, boundLan.id);
      expect(mergedDevice.accountBound, isTrue);

      // Pure LAN rejects empty verification code.
      final failRes = bridge.connect(
        target: pureLan.id,
        code: '',
        permission: 'control',
      );
      expect(failRes.ok, isFalse);
      expect(bridge.state.session.isActive, isFalse);

      // Pure LAN connects with non-empty verification code.
      final okRes = bridge.connect(
        target: pureLan.id,
        code: '84729103',
        permission: 'control',
      );
      expect(okRes.ok, isTrue);
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, pureLan.id);
      expect(bridge.mockLastConnectCode, '84729103');

      bridge.disconnectSession();
      expect(bridge.state.session.isActive, isFalse);

      // Account-bound LAN peer allows passwordless direct connect.
      final directRes = bridge.connect(
        target: boundLan.id,
        code: '',
        permission: 'control',
      );
      expect(directRes.ok, isTrue);
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, boundLan.id);
    },
  );

  testWidgets(
    'LAN uses the verified account endpoint and preserves view-only selection',
    (tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          account: YqAccountState(
            loggedIn: true,
            username: 'owner',
            thisDeviceBound: true,
          ),
        ),
      );
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      bridge.refreshLan();
      final peer = bridge.state.lanDevices.singleWhere((d) => d.accountBound);
      final card = find.byKey(Key('assist_lan_card_${peer.endpointId}'));
      // A directory match by short ID alone does not verify the LAN key.
      bridge.setMockState(
        bridge.state.copyWith(lanDevices: [peer.copyWith(accountBound: false)]),
      );
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('nav_item_assist')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('仅观看'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(card);
      await tester.tap(card);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'connect'),
        isEmpty,
      );
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      bridge.setMockState(bridge.state.copyWith(lanDevices: [peer]));
      await tester.pumpAndSettle();
      await tester.ensureVisible(card);
      await tester.tap(card);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsNothing);
      final command = bridge.mockDispatchedCommands.singleWhere(
        (c) => c['op'] == 'connect',
      );
      expect(command['target'], peer.id);
      expect(command['permission'], 'view');
      expect(command['code'], isEmpty);
    },
  );

  testWidgets(
    'AssistScreen covers all 4 LAN discovery states, code login dialog, and account-bound direct connect',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: YqFfiBridge.mock().state.copyWith(
          lanDiscovery: false,
          lanScanning: false,
          lanDevices: const [],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // (a) Disabled state shows enable button.
      expect(find.byKey(const Key('assist_lan_section')), findsOneWidget);
      expect(find.byKey(const Key('assist_lan_rescan_btn')), findsOneWidget);
      expect(find.byKey(const Key('assist_lan_enable_btn')), findsOneWidget);
      expect(find.text('一键开启'), findsOneWidget);

      // Tap 一键开启 -> enables LAN discovery and transitions to empty state.
      await tester.ensureVisible(
        find.byKey(const Key('assist_lan_enable_btn')),
      );
      await tester.tap(find.byKey(const Key('assist_lan_enable_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.lanDiscovery, isTrue);
      expect(find.byKey(const Key('assist_lan_enable_btn')), findsNothing);
      expect(find.textContaining('暂未发现同局域网内的其他 YQdesk 设备'), findsOneWidget);

      // (b) Scanning state displays progress indicator.
      bridge.setMockState(bridge.state.copyWith(lanScanning: true));
      await tester.pump();
      expect(find.textContaining('正在扫描同网段局域网设备'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsWidgets);

      // Back to idle empty state, then tap 重新扫描 to populate mock LAN devices.
      bridge.setMockState(bridge.state.copyWith(lanScanning: false));
      await tester.pumpAndSettle();
      await tester.ensureVisible(
        find.byKey(const Key('assist_lan_rescan_btn')),
      );
      await tester.tap(find.byKey(const Key('assist_lan_rescan_btn')));
      await tester.pumpAndSettle();

      // (d) Populated responsive grid shows both LAN cards.
      expect(find.byKey(const Key('assist_lan_grid')), findsOneWidget);
      final pureLan = bridge.state.lanDevices.firstWhere(
        (d) => !d.accountBound,
      );
      final boundLan = bridge.state.lanDevices.firstWhere(
        (d) => d.accountBound,
      );
      final pureCardKey = Key('assist_lan_card_${pureLan.endpointId}');
      final boundCardKey = Key('assist_lan_card_${boundLan.endpointId}');
      expect(find.byKey(pureCardKey), findsOneWidget);
      expect(find.byKey(boundCardKey), findsOneWidget);
      expect(find.text('会议室 4K 大屏'), findsOneWidget);
      expect(find.text('192.168.31.108'), findsOneWidget);

      // Tap pure LAN card -> opens extended YqPasswordConnectDialog(lanMode: true).
      await tester.ensureVisible(find.byKey(pureCardKey));
      await tester.tap(find.byKey(pureCardKey));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(find.text('局域网验证码连接 · 会议室 4K 大屏'), findsOneWidget);
      expect(
        find.textContaining('局域网直连地址：192.168.31.108:65057'),
        findsOneWidget,
      );
      expect(
        find.textContaining('输入对方屏幕上的临时验证码或固定访问密码即可建立内网超低延迟连接'),
        findsOneWidget,
      );
      expect(find.text('验证并登录'), findsOneWidget);
      expect(find.byKey(const Key('password_connect_direct_btn')), findsNothing);

      // Code input is autofocused and plaintext by default in lanMode.
      final codeField = tester.widget<TextField>(
        find.byKey(const Key('password_connect_code_field')),
      );
      expect(codeField.autofocus, isTrue);
      expect(codeField.obscureText, isFalse);

      // Toggle eye icon hides the code.
      await tester.tap(find.byIcon(Icons.visibility_off_rounded));
      await tester.pumpAndSettle();
      final obscuredField = tester.widget<TextField>(
        find.byKey(const Key('password_connect_code_field')),
      );
      expect(obscuredField.obscureText, isTrue);

      // Enter verification code and submit -> connects with lan:<b64> target.
      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        '95271024',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, pureLan.id);
      expect(bridge.mockLastConnectCode, '95271024');

      // Disconnect and test account-bound LAN card direct connect button.
      bridge.disconnectSession();
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.byKey(boundCardKey));
      await tester.tap(find.byKey(boundCardKey));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(
        find.byKey(const Key('password_connect_direct_btn')),
        findsOneWidget,
      );
      expect(find.text('同账号免密直连'), findsOneWidget);
      expect(find.textContaining('619 204 831'), findsWidgets);

      await tester.tap(find.byKey(const Key('password_connect_direct_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, boundLan.id);
      expect(bridge.mockLastConnectCode, isEmpty);
    },
  );

  testWidgets(
    'DevicesScreen supports LAN filter chip, LAN badges, pure-LAN code login/terminal, and account-bound LAN priority',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);
      bridge.refreshLan();

      final pureLan = bridge.state.lanDevices.firstWhere(
        (d) => !d.accountBound,
      );
      final boundLan = bridge.state.lanDevices.firstWhere(
        (d) => d.accountBound,
      );

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Switch to "我的设备" tab.
      await tester.tap(find.text('我的设备'));
      await tester.pumpAndSettle();

      // LAN filter chip displays count and filters down to 2 LAN devices.
      expect(find.byKey(const Key('devices_filter_lan')), findsOneWidget);
      expect(find.text('局域网 (2)'), findsOneWidget);
      await tester.tap(find.byKey(const Key('devices_filter_lan')));
      await tester.pumpAndSettle();

      // Offline non-LAN device is filtered out; both LAN addresses are offered as candidates.
      expect(find.text('CI 构建节点 Ubuntu'), findsNothing);
      expect(
        find.byKey(Key('device_lan_badge_${pureLan.id}')),
        findsOneWidget,
      );
      expect(find.byKey(const Key('device_lan_badge_619204831')), findsOneWidget);
      expect(find.text('局域网已发现'), findsNWidgets(2));
      expect(find.text('在线'), findsNWidgets(2));
      expect(find.text('QUIC · 低延迟就绪'), findsNothing);
      expect(find.text('192.168.31.108'), findsOneWidget);
      expect(find.text('192.168.31.93'), findsOneWidget);

      // Pure LAN primary button says 验证码连接 and opens lanMode dialog.
      final pureDesktopBtn = find.byKey(Key('device_desktop_${pureLan.id}'));
      expect(pureDesktopBtn, findsOneWidget);
      expect(
        find.descendant(of: pureDesktopBtn, matching: find.text('验证码连接')),
        findsOneWidget,
      );
      await tester.ensureVisible(pureDesktopBtn);
      await tester.tap(pureDesktopBtn);
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        '11223344',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, pureLan.id);
      expect(bridge.mockLastConnectCode, '11223344');
      expect(bridge.mockLastConnectHeadless, isFalse);

      // Disconnect and verify pure LAN terminal button requires verification code + headlessTerminal=true.
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      await tester.tap(find.text('我的设备'));
      await tester.pumpAndSettle();

      final pureTermBtn = find.byKey(Key('device_terminal_${pureLan.id}'));
      await tester.ensureVisible(pureTermBtn);
      await tester.tap(pureTermBtn);
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(find.textContaining('轻量加密终端会话'), findsOneWidget);
      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        '55667788',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.state.session.headlessTerminal, isTrue);
      expect(bridge.mockLastConnectTarget, pureLan.id);
      expect(bridge.mockLastConnectHeadless, isTrue);

      // Disconnect and verify merged account-bound LAN peer dials lanTarget directly without password.
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      await tester.tap(find.text('我的设备'));
      await tester.pumpAndSettle();

      final boundDesktopBtn = find.byKey(const Key('device_desktop_619204831'));
      expect(
        find.descendant(of: boundDesktopBtn, matching: find.text('远程桌面')),
        findsOneWidget,
      );
      await tester.ensureVisible(boundDesktopBtn);
      await tester.tap(boundDesktopBtn);
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.mockLastConnectTarget, boundLan.id);
      expect(bridge.mockLastConnectCode, isEmpty);
    },
  );

  for (final themeMode in const [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      '360x800 narrow viewport has zero overflow in ${themeMode.name} theme across AssistScreen LAN states, dialog, and DevicesScreen',
      (WidgetTester tester) async {
        final bridge = YqFfiBridge.mock(
          initialState: YqFfiBridge.mock().state.copyWith(lanDiscovery: false),
        );
        addTearDown(bridge.dispose);

        tester.view.physicalSize = const Size(360, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Disabled -> Enabled empty -> Scanning -> Populated.
        await tester.ensureVisible(
          find.byKey(const Key('assist_lan_enable_btn')),
        );
        await tester.tap(find.byKey(const Key('assist_lan_enable_btn')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        bridge.setMockState(bridge.state.copyWith(lanScanning: true));
        await tester.pump();
        expect(tester.takeException(), isNull);

        bridge.setMockState(bridge.state.copyWith(lanScanning: false));
        bridge.refreshLan();
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Open LAN verification dialog (with direct connect button) on 360x800.
        final boundLan = bridge.state.lanDevices.firstWhere(
          (d) => d.accountBound,
        );
        final cardFinder = find.byKey(
          Key('assist_lan_card_${boundLan.endpointId}'),
        );
        await tester.ensureVisible(cardFinder);
        await tester.tap(cardFinder);
        await tester.pumpAndSettle();
        expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
        expect(tester.takeException(), isNull);

        await tester.tap(find.text('取消'));
        await tester.pumpAndSettle();

        // Switch to DevicesScreen via bottom navigation bar and tap LAN filter chip.
        await tester.tap(find.text('我的设备'));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        await tester.ensureVisible(find.byKey(const Key('devices_filter_lan')));
        await tester.tap(find.byKey(const Key('devices_filter_lan')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
      },
    );
  }
}
