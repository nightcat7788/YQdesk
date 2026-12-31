import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  test('YqState.fromJson parses account, security auto-trust, and device cloud fields with backward-compatible defaults', () {
    // Legacy payload without new fields keeps safe defaults.
    final legacy = YqState.fromJson(const {
      'deviceId': '482910635',
      'security': {'authCode': true, 'authPrompt': true},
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
    expect(legacy.account.loggedIn, isFalse);
    expect(legacy.account.username, isEmpty);
    expect(legacy.account.thisDeviceBound, isFalse);
    expect(legacy.account.autoTrustPeers, isTrue);
    expect(legacy.account.requirePassword, isFalse);
    expect(legacy.account.peerCount, 0);
    expect(legacy.account.busy, isFalse);
    expect(legacy.account.statusKind, YqNetworkStatusKind.none);
    expect(legacy.security.accountAutoTrust, isTrue);
    expect(legacy.security.accountRequirePassword, isFalse);
    expect(legacy.devices.single.alias, isEmpty);
    expect(legacy.devices.single.hostname, isEmpty);
    expect(legacy.devices.single.accountBound, isFalse);
    expect(legacy.devices.single.lastSeenUnixMs, 0);

    // Full account payload matches frozen FFI JSON contract.
    final full = YqState.fromJson(const {
      'deviceId': '482910635',
      'account': {
        'loggedIn': true,
        'username': 'alice@team',
        'thisDeviceBound': true,
        'autoTrustPeers': false,
        'requirePassword': true,
        'peerCount': 3,
        'busy': true,
        'statusMessage': '正在同步同账号设备',
        'statusKind': 'ok',
      },
      'security': {
        'authCode': true,
        'authPrompt': false,
        'authDual': false,
        'refreshMode': 1,
        'allowTerminal': true,
        'accountAutoTrust': false,
        'accountRequirePassword': true,
      },
      'devices': [
        {
          'id': '619204831',
          'name': '家里主力机',
          'alias': '家里主力机',
          'hostname': 'DESKTOP-HOME-01',
          'platform': 'Windows',
          'online': false,
          'controlled': false,
          'accountBound': true,
          'lastSeenUnixMs': 1766600000000,
        },
      ],
    });
    expect(full.account.loggedIn, isTrue);
    expect(full.account.username, 'alice@team');
    expect(full.account.thisDeviceBound, isTrue);
    expect(full.account.autoTrustPeers, isFalse);
    expect(full.account.requirePassword, isTrue);
    expect(full.account.peerCount, 3);
    expect(full.account.busy, isTrue);
    expect(full.account.statusMessage, '正在同步同账号设备');
    expect(full.account.statusKind, YqNetworkStatusKind.ok);
    expect(full.security.accountAutoTrust, isFalse);
    expect(full.security.accountRequirePassword, isTrue);
    expect(full.devices.single.alias, '家里主力机');
    expect(full.devices.single.hostname, 'DESKTOP-HOME-01');
    expect(full.devices.single.accountBound, isTrue);
    expect(full.devices.single.lastSeenUnixMs, 1766600000000);
  });

  testWidgets(
    'Account sidebar card opens YqAccountAuthDialog with validation, register/login toggle, busy guard, and login flow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          serverUrl: 'https://dir.yqdesk.test:8443',
          devices: [],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1200, 820);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Sidebar card shows logged-out CTA.
      expect(find.byKey(const Key('account_sidebar_card')), findsOneWidget);
      expect(find.text('登录 / 注册账号'), findsOneWidget);

      // Tap sidebar card -> opens YqAccountAuthDialog pre-filled with serverUrl.
      await tester.tap(find.byKey(const Key('account_sidebar_card')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('account_auth_dialog')), findsOneWidget);

      final urlField = tester.widget<TextField>(
        find.byKey(const Key('account_server_url_field')),
      );
      expect(urlField.controller?.text, 'https://dir.yqdesk.test:8443');

      // Login mode hides registrationCode & confirmPassword fields.
      expect(find.byKey(const Key('account_reg_code_field')), findsNothing);
      expect(
        find.byKey(const Key('account_confirm_password_field')),
        findsNothing,
      );

      // Client-side validation: invalid username shows inline error banner.
      await tester.enterText(
        find.byKey(const Key('account_username_field')),
        'ab',
      );
      await tester.enterText(
        find.byKey(const Key('account_password_field')),
        '12345678',
      );
      await tester.tap(find.byKey(const Key('account_auth_submit_btn')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('account_auth_error_banner')),
        findsOneWidget,
      );
      expect(
        find.descendant(
          of: find.byKey(const Key('account_auth_error_banner')),
          matching: find.textContaining('3~64'),
        ),
        findsOneWidget,
      );

      // Password show/hide toggle switches obscureText.
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('account_password_field')))
            .obscureText,
        isTrue,
      );
      await tester.tap(find.byKey(const Key('account_password_toggle')));
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('account_password_field')))
            .obscureText,
        isFalse,
      );

      // Switch to Register mode: registration code & confirm password appear.
      await tester.tap(find.text('注册账号'));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('account_reg_code_field')), findsOneWidget);
      expect(
        find.byKey(const Key('account_confirm_password_field')),
        findsOneWidget,
      );

      // Mismatched confirm password is rejected client-side.
      await tester.enterText(
        find.byKey(const Key('account_username_field')),
        'alice_dev',
      );
      await tester.enterText(
        find.byKey(const Key('account_password_field')),
        'StrongPass123!',
      );
      await tester.enterText(
        find.byKey(const Key('account_confirm_password_field')),
        'DifferentPass123!',
      );
      await tester.tap(find.byKey(const Key('account_auth_submit_btn')));
      await tester.pumpAndSettle();
      expect(find.textContaining('两次输入的密码不一致'), findsOneWidget);

      // Busy state disables submit button to prevent double clicks.
      bridge.setMockState(
        bridge.state.copyWith(
          account: bridge.state.account.copyWith(busy: true),
        ),
      );
      await tester.pump();
      final busyBtn = tester.widget<FilledButton>(
        find.byKey(const Key('account_auth_submit_btn')),
      );
      expect(busyBtn.onPressed, isNull);

      bridge.setMockState(
        bridge.state.copyWith(
          account: bridge.state.account.copyWith(busy: false),
        ),
      );
      await tester.pump();

      // Fix confirm password & submit registration.
      await tester.enterText(
        find.byKey(const Key('account_reg_code_field')),
        'TEAM-2026',
      );
      await tester.enterText(
        find.byKey(const Key('account_confirm_password_field')),
        'StrongPass123!',
      );
      await tester.tap(find.byKey(const Key('account_auth_submit_btn')));
      await tester.pumpAndSettle();

      // Dialog closed and account logged in + bound.
      expect(find.byKey(const Key('account_auth_dialog')), findsNothing);
      expect(bridge.state.account.loggedIn, isTrue);
      expect(bridge.state.account.username, 'alice_dev');
      expect(bridge.state.account.thisDeviceBound, isTrue);

      // Sidebar card displays username & bound badge; tapping opens Devices tab.
      expect(find.text('alice_dev'), findsOneWidget);
      expect(find.text('已绑定'), findsOneWidget);
      await tester.tap(find.byKey(const Key('account_sidebar_card')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('devices_account_banner')), findsOneWidget);
    },
  );

  testWidgets(
    'DevicesScreen account banner supports bind/unbind/logout, busy state, and logged-in empty state guidance',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          serverUrl: 'https://dir.yqdesk.test:8443',
          devices: [],
          account: YqAccountState(
            loggedIn: true,
            username: 'bob_ops',
            thisDeviceBound: true,
            peerCount: 0,
            statusMessage: '已连接账号同步服务',
            statusKind: YqNetworkStatusKind.ok,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1200, 820);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('devices_account_banner')), findsOneWidget);
      expect(find.text('本机已绑定'), findsOneWidget);
      expect(find.byKey(const Key('devices_unbind_local_btn')), findsOneWidget);
      expect(
        find.byKey(const Key('devices_account_status_banner')),
        findsOneWidget,
      );

      // Logged-in empty state guides the user to sign in on other devices.
      expect(
        find.textContaining('当前账号下暂无其他设备 · 在其他电脑或手机登录同一账号并勾选绑定本机'),
        findsOneWidget,
      );

      // Unbind local machine -> switches to unbound & shows bind button.
      await tester.tap(find.byKey(const Key('devices_unbind_local_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.account.thisDeviceBound, isFalse);
      expect(find.text('本机未绑定'), findsOneWidget);
      expect(find.byKey(const Key('devices_bind_local_btn')), findsOneWidget);

      // Busy state renders progress indicator and disables buttons.
      bridge.setMockState(
        bridge.state.copyWith(
          account: bridge.state.account.copyWith(busy: true),
        ),
      );
      await tester.pump();
      expect(
        find.byKey(const Key('devices_account_busy_indicator')),
        findsOneWidget,
      );
      final bindBtnBusy = tester.widget<ButtonStyleButton>(
        find.byKey(const Key('devices_bind_local_btn')),
      );
      expect(bindBtnBusy.onPressed, isNull);

      bridge.setMockState(
        bridge.state.copyWith(
          account: bridge.state.account.copyWith(busy: false),
        ),
      );
      await tester.pump();

      // Re-bind local machine.
      await tester.tap(find.byKey(const Key('devices_bind_local_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.account.thisDeviceBound, isTrue);
      expect(find.text('本机已绑定'), findsOneWidget);

      // Logout returns banner to logged-out CTA.
      await tester.tap(find.byKey(const Key('devices_logout_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.account.loggedIn, isFalse);
      expect(find.byKey(const Key('devices_login_button')), findsOneWidget);
    },
  );

  testWidgets(
    'Device wall card supports same-account badge, relative last-seen, cloud rename, password connect, and unbind confirm',
    (WidgetTester tester) async {
      final twoHoursAgoMs =
          DateTime.now().millisecondsSinceEpoch -
          const Duration(hours: 2).inMilliseconds;
      final bridge = YqFfiBridge.mock(
        initialState: YqState(
          deviceId: '482910635',
          account: const YqAccountState(
            loggedIn: true,
            username: 'alice',
            thisDeviceBound: true,
            peerCount: 2,
          ),
          devices: [
            const YqDeviceItem(
              id: '619204831',
              name: '工作室台式机',
              alias: '工作室台式机',
              hostname: 'WORKSTATION-WIN11',
              platform: 'Windows',
              online: true,
              controlled: false,
              accountBound: true,
            ),
            YqDeviceItem(
              id: '738491205',
              name: '家庭 NAS',
              alias: '',
              hostname: 'HOME-UBUNTU',
              platform: 'Linux',
              online: false,
              controlled: false,
              accountBound: true,
              lastSeenUnixMs: twoHoursAgoMs,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      // Same-account badge and offline relative last-seen text render.
      expect(
        find.byKey(const Key('device_account_badge_619204831')),
        findsOneWidget,
      );
      expect(find.text('最后在线 2 小时前'), findsOneWidget);

      // Cloud rename dialog via top-right more menu: pre-filled with alias, shows raw hostname, saves new alias.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_rename_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('device_rename_dialog')), findsOneWidget);
      expect(find.text('原始主机名：WORKSTATION-WIN11'), findsOneWidget);

      await tester.enterText(
        find.byKey(const Key('device_rename_field')),
        '渲染主力机-Pro',
      );
      await tester.tap(find.byKey(const Key('device_rename_save_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('device_rename_dialog')), findsNothing);
      expect(bridge.state.devices.first.alias, '渲染主力机-Pro');
      expect(bridge.state.devices.first.name, '渲染主力机-Pro');

      // Reset alias to default hostname via more menu.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_rename_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_rename_reset_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.devices.first.alias, '');
      expect(bridge.state.devices.first.name, 'WORKSTATION-WIN11');

      // Password connect dialog via more menu connects with entered password.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_pw_connect_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        'FixedSecretPass123',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.state.session.peerLabel, '619204831');

      // Disconnect back to HomeShell -> navigate to Devices tab to test unbind confirmation dialog.
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('device_more_menu_738491205')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_unbind_738491205')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('device_unbind_confirm_dialog')),
        findsOneWidget,
      );

      // Cancel keeps device.
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      expect(bridge.state.devices.length, 2);

      // Confirm removes device from account list.
      await tester.tap(find.byKey(const Key('device_more_menu_738491205')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_unbind_738491205')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_unbind_confirm_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.devices.length, 1);
      expect(bridge.state.devices.any((d) => d.id == '738491205'), isFalse);
    },
  );

  testWidgets(
    'Settings > Security toggles same-account mutual trust and password requirement via saveSecurity',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1200, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('security_account_trust_card')),
        findsOneWidget,
      );
      expect(bridge.state.security.accountAutoTrust, isTrue);
      expect(bridge.state.security.accountRequirePassword, isFalse);

      // Toggle auto-trust off.
      final autoTrustFinder = find.byKey(
        const Key('security_account_auto_trust'),
      );
      await tester.ensureVisible(autoTrustFinder);
      await tester.tap(autoTrustFinder);
      await tester.pumpAndSettle();
      expect(bridge.state.security.accountAutoTrust, isFalse);
      expect(bridge.state.account.autoTrustPeers, isFalse);

      // Toggle require-password on.
      final reqPwFinder = find.byKey(
        const Key('security_account_require_password'),
      );
      await tester.ensureVisible(reqPwFinder);
      await tester.tap(reqPwFinder);
      await tester.pumpAndSettle();
      expect(bridge.state.security.accountRequirePassword, isTrue);
      expect(bridge.state.account.requirePassword, isTrue);

      // Saving security strategy preserves both new flags.
      final saveBtn = find.byKey(const Key('save_security_button'));
      await tester.ensureVisible(saveBtn);
      await tester.tap(saveBtn);
      await tester.pumpAndSettle();
      expect(bridge.state.security.accountAutoTrust, isFalse);
      expect(bridge.state.security.accountRequirePassword, isTrue);
    },
  );

  testWidgets(
    'Narrow 360x800 mobile viewport renders account AppBar pill, auth dialog, devices banner/cards, and security card with zero overflow in Dark & Light themes',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: YqState(
          deviceId: '482910635',
          footerOnline: true,
          footerStatus: '已连接自建目录服务器 dir.company.internal',
          serverUrl: 'https://dir.company.internal:8443',
          account: const YqAccountState(
            loggedIn: true,
            username: 'very_long_username@enterprise.example.com',
            thisDeviceBound: true,
            peerCount: 4,
            statusMessage: '已同步 4 台同账号绑定设备',
            statusKind: YqNetworkStatusKind.ok,
          ),
          devices: [
            YqDeviceItem(
              id: '619204831',
              name: '工作室高端渲染节点主控台',
              alias: '工作室高端渲染节点主控台',
              hostname: 'STUDIO-RENDER-01',
              platform: 'Windows',
              online: true,
              controlled: false,
              accountBound: true,
              mac: 'AA:BB:CC:DD:EE:FF',
            ),
            YqDeviceItem(
              id: '738491205',
              name: '机房离线备份机',
              hostname: 'RACK-NODE-02',
              platform: 'Linux',
              online: false,
              controlled: false,
              accountBound: true,
              lastSeenUnixMs:
                  DateTime.now().millisecondsSinceEpoch -
                  const Duration(minutes: 15).inMilliseconds,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(
        YqDeskApp(bridge: bridge, initialThemeMode: ThemeMode.dark),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Mobile AppBar account button switches to Devices tab.
      expect(find.byKey(const Key('account_mobile_action')), findsOneWidget);
      await tester.tap(find.byKey(const Key('account_mobile_action')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('devices_account_banner')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Open rename dialog via more menu on narrow screen -> zero overflow.
      final moreMenuBtn = find.byKey(const Key('device_more_menu_619204831'));
      await tester.ensureVisible(moreMenuBtn);
      await tester.tap(moreMenuBtn);
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_rename_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('device_rename_dialog')), findsOneWidget);
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // Open password connect dialog via more menu on narrow screen -> zero overflow.
      await tester.ensureVisible(moreMenuBtn);
      await tester.tap(moreMenuBtn);
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_pw_connect_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // Switch to Settings > Security on narrow screen -> zero overflow.
      await tester.tap(find.text('设置'));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('security_account_trust_card')),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);

      // Open auth dialog in Register mode on 360x800 Light theme -> zero overflow.
      bridge.accountLogout();
      await tester.pumpWidget(
        YqDeskApp(bridge: bridge, initialThemeMode: ThemeMode.light),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('account_mobile_action')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('account_auth_dialog')), findsOneWidget);
      await tester.tap(find.text('注册账号'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'Logged-in DevicesScreen shows ALL account devices (including this machine, online peers, and offline peers) with offline filter',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '310031137',
          account: YqAccountState(
            loggedIn: true,
            username: 'nightcat',
            thisDeviceBound: true,
            peerCount: 2,
          ),
          devices: [
            YqDeviceItem(
              id: '310031137',
              name: 'YQ-NB',
              hostname: 'YQ-NB',
              platform: 'windows',
              online: true,
              controlled: false,
              accountBound: true,
            ),
            YqDeviceItem(
              id: '619204831',
              name: '工作室主机',
              hostname: 'STUDIO-PC',
              platform: 'windows',
              online: true,
              controlled: false,
              accountBound: true,
            ),
            YqDeviceItem(
              id: '730534867',
              name: 'YQ-AMD',
              hostname: 'YQ-AMD',
              platform: 'windows',
              online: false,
              controlled: false,
              accountBound: true,
              lastSeenUnixMs: 1766600000000,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      // ALL 3 bound devices (this machine + online peer + offline peer) are shown!
      expect(find.text('YQ-NB'), findsOneWidget);
      expect(find.text('工作室主机'), findsOneWidget);
      expect(find.text('YQ-AMD'), findsOneWidget);
      expect(
        find.byKey(const Key('device_self_badge_310031137')),
        findsOneWidget,
      );
      // Self device must NOT expose bottom connect buttons, while online peer exposes desktop & terminal.
      expect(find.byKey(const Key('device_desktop_310031137')), findsNothing);
      expect(find.byKey(const Key('device_terminal_310031137')), findsNothing);
      expect(
        find.byKey(const Key('device_more_menu_310031137')),
        findsOneWidget,
      );
      expect(find.byKey(const Key('device_desktop_619204831')), findsOneWidget);
      expect(
        find.byKey(const Key('device_terminal_619204831')),
        findsOneWidget,
      );

      // Offline filter chip exists and filters strictly to offline devices.
      expect(find.byKey(const Key('devices_filter_offline')), findsOneWidget);
      await tester.tap(find.byKey(const Key('devices_filter_offline')));
      await tester.pumpAndSettle();
      expect(find.text('YQ-AMD'), findsOneWidget);
      expect(find.text('YQ-NB'), findsNothing);
      expect(find.text('工作室主机'), findsNothing);
    },
  );

  testWidgets(
    'StreamScreen supports Chinese IME composition/commit via TextInputClient and suppresses duplicate KeyRepeatEvent',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '310031137',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'YQ-AMD (730 534 867)',
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Simulate Windows/macOS/Mobile IME composing "nihao" (uncommitted) -> nothing sent yet.
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  nihao',
          selection: TextSelection.collapsed(offset: 7),
          composing: TextRange(start: 2, end: 7),
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, isEmpty);

      // IME commits "你好世界！" (composing collapsed) -> forwarded to remote via sendText!
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好世界！',
          selection: TextSelection.collapsed(offset: 7),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好世界！']);

      // Direct full-width Chinese punctuation commit ("，。？") -> forwarded via sendText!
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ，。？',
          selection: TextSelection.collapsed(offset: 5),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好世界！', '，。？']);

      // Hardware English 'a' + KeyRepeatEvent + WM_CHAR duplicate 'a' echo:
      // sends 1 KeyDown + 1 KeyUp scancode, suppresses KeyRepeatEvent, and does NOT double-type 'a'!
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyRepeatEvent(LogicalKeyboardKey.keyA, character: 'a');
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  a',
          selection: TextSelection.collapsed(offset: 3),
          composing: TextRange.empty,
        ),
      );
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys.where((k) => k.down).length, 1);
      expect(bridge.mockKeys.where((k) => !k.down).length, 1);
      expect(bridge.mockSentTexts, isEmpty);
    },
  );
}
