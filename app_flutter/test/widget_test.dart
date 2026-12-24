import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/input/scancode_map.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
  testWidgets('Responsive layout switches between desktop sidebar and mobile NavigationBar',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);

    // Desktop breakpoint (>= 760px): left sidebar visible, bottom NavigationBar absent.
    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    expect(find.byKey(const Key('desktop_sidebar')), findsOneWidget);
    expect(find.byKey(const Key('mobile_navigation_bar')), findsNothing);

    // Narrow mobile breakpoint (< 760px): bottom NavigationBar visible, desktop sidebar absent.
    tester.view.physicalSize = const Size(420, 840);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    expect(find.byKey(const Key('mobile_navigation_bar')), findsOneWidget);
    expect(find.byKey(const Key('desktop_sidebar')), findsNothing);
  });

  testWidgets('Theme switcher in Settings > General toggles Light and Dark themes',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);

    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(
      YqDeskApp(bridge: bridge, initialThemeMode: ThemeMode.light),
    );
    await tester.pumpAndSettle();

    // Open Settings tab (defaults to General section).
    await tester.tap(find.byKey(const Key('nav_item_settings')));
    await tester.pumpAndSettle();

    expect(
      Theme.of(tester.element(find.byKey(const Key('theme_mode_switcher'))))
          .brightness,
      Brightness.light,
    );

    // Switch to Dark mode.
    await tester.tap(find.text('深色'));
    await tester.pumpAndSettle();

    expect(
      Theme.of(tester.element(find.byKey(const Key('theme_mode_switcher'))))
          .brightness,
      Brightness.dark,
    );

    // Switch back to Light mode.
    await tester.tap(find.text('浅色'));
    await tester.pumpAndSettle();

    expect(
      Theme.of(tester.element(find.byKey(const Key('theme_mode_switcher'))))
          .brightness,
      Brightness.light,
    );
  });

  testWidgets('Assist screen smart share-text paste splits partner ID and verification code',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);

    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    // Local device ID is formatted in 3-digit groups.
    expect(find.text('482 910 635'), findsOneWidget);

    // Paste structured share text into partner ID field.
    final idFieldFinder = find.byKey(const Key('partner_id_field'));
    await tester.enterText(
      idFieldFinder,
      '设备 ID：619 204 831\n验证码：K8P2M9',
    );
    await tester.pumpAndSettle();

    final idField = tester.widget<TextField>(idFieldFinder);
    final codeField = tester.widget<TextField>(
      find.byKey(const Key('partner_code_field')),
    );
    expect(idField.controller?.text, '619204831');
    expect(codeField.controller?.text, 'K8P2M9');
    expect(find.textContaining('已自动拆分分享文案'), findsOneWidget);
  });

  testWidgets('Settings > Network renders green OK and red Error StatusBanner on registration',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        deviceId: '482910635',
        deviceCode: 'A7K9M2',
        devices: [],
      ),
    );
    addTearDown(bridge.dispose);

    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    // Navigate to Devices empty state and click shortcut to Settings > Network.
    await tester.tap(find.byKey(const Key('nav_item_devices')));
    await tester.pumpAndSettle();
    expect(find.text('暂无可管理的目录设备'), findsOneWidget);

    await tester.tap(find.byKey(const Key('empty_devices_go_network_button')));
    await tester.pumpAndSettle();

    // Trigger error banner (red) with invalid URL.
    await tester.enterText(
      find.byKey(const Key('network_server_url_field')),
      'not-a-valid-url',
    );
    await tester.tap(find.byKey(const Key('save_network_button')));
    await tester.pumpAndSettle();

    final errorBanner = tester.widget<YqStatusBanner>(
      find.byKey(const Key('network_status_banner')),
    );
    expect(errorBanner.kind, YqNetworkStatusKind.error);
    expect(find.text('服务器注册失败'), findsOneWidget);

    // Trigger success banner (green) with valid URL & registration code.
    await tester.enterText(
      find.byKey(const Key('network_server_url_field')),
      'https://dir.yqdesk.example:8443',
    );
    await tester.enterText(
      find.byKey(const Key('network_reg_code_field')),
      'TEAM-2026',
    );
    await tester.tap(find.byKey(const Key('save_network_button')));
    await tester.pumpAndSettle();

    final okBanner = tester.widget<YqStatusBanner>(
      find.byKey(const Key('network_status_banner')),
    );
    expect(okBanner.kind, YqNetworkStatusKind.ok);
    expect(find.text('服务器注册成功'), findsOneWidget);
  });

  testWidgets('StreamScreen renders capsule HUD, disconnect confirm dialog, and Pin/Prompt modals',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        deviceId: '482910635',
        session: YqSessionState(
          phase: YqSessionPhase.connected,
          peerLabel: '设计部渲染主机',
          signal: YqSignalLevel.good,
          sessionTime: '04:12',
          hudTelemetry: '60 fps · 11 ms · H.265',
          width: 1920,
          height: 1080,
          displays: [
            YqDisplayInfo(
              rawId: 0,
              name: '主显示器',
              width: 1920,
              height: 1080,
              primary: true,
              active: true,
            ),
          ],
        ),
      ),
    );
    addTearDown(bridge.dispose);

    tester.view.physicalSize = const Size(1280, 760);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    // Floating dark translucent capsule HUD renders peer, time, telemetry.
    expect(find.byKey(const Key('stream_hud')), findsOneWidget);
    expect(find.text('设计部渲染主机'), findsOneWidget);
    expect(find.text('04:12'), findsOneWidget);
    expect(find.text('60 fps · 11 ms · H.265'), findsOneWidget);

    // Pin mismatch modal appears when pinAlert is present.
    bridge.setMockState(
      bridge.state.copyWith(
        session: bridge.state.session.copyWith(
          pinAlert: const YqPinAlert(
            peerId: '619204831',
            expectedKey: 'sha256:AAAA1111',
            actualKey: 'sha256:BBBB2222',
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('远端设备公钥已变更'), findsOneWidget);

    // Trust new key clears pin alert.
    await tester.tap(find.text('信任新公钥并继续'));
    await tester.pumpAndSettle();
    expect(find.text('远端设备公钥已变更'), findsNothing);

    // Disconnect opens secondary confirmation dialog.
    await tester.tap(find.text('断开'));
    await tester.pumpAndSettle();
    expect(find.text('断开当前远程连接？'), findsOneWidget);

    // Confirm disconnect returns to HomeShell and triggers releaseAllInput.
    await tester.tap(find.text('断开连接'));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('desktop_sidebar')), findsOneWidget);
    expect(bridge.mockReleaseAllCount, greaterThan(0));
  });

  test('ScancodeMap maps standard and extended USB HID usages to PC AT Set-1', () {
    final keyA = YqScancodeMap.fromUsbHidUsage(0x00070004);
    expect(keyA, isNotNull);
    expect(keyA!.code, 0x1E);
    expect(keyA.extended, isFalse);

    final arrowUp = YqScancodeMap.fromUsbHidUsage(0x00070052);
    expect(arrowUp, isNotNull);
    expect(arrowUp!.code, 0x48);
    expect(arrowUp.extended, isTrue);

    final rightCtrl = YqScancodeMap.fromUsbHidUsage(0x000700E4);
    expect(rightCtrl, isNotNull);
    expect(rightCtrl!.code, 0x1D);
    expect(rightCtrl.extended, isTrue);
  });

  test('formatGroupedDeviceId only groups pure digit IDs and preserves tickets/labels', () {
    expect(formatGroupedDeviceId('482910635'), '482 910 635');
    expect(formatGroupedDeviceId('482\u2009910\u2009635'), '482 910 635');
    expect(formatGroupedDeviceId(''), '未注册');
    expect(formatGroupedDeviceId('未注册'), '未注册');
    expect(formatGroupedDeviceId('local'), 'local');
    expect(formatGroupedDeviceId('YQ1.abc123'), 'YQ1.abc123');
  });

  testWidgets('DevicesScreen filters local/self entries and AssistScreen disables unregistered ID copy',
      (WidgetTester tester) async {
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        deviceId: '',
        deviceCode: '',
        ticket: '',
        devices: [
          YqDeviceItem(
            id: 'local',
            name: 'Local Synthetic',
            platform: 'Windows',
            online: true,
            controlled: false,
          ),
        ],
      ),
    );
    addTearDown(bridge.dispose);

    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    // Unregistered ID displays '未注册' and disables copy buttons.
    expect(find.text('未注册'), findsOneWidget);
    final copyIdBtn = tester.widget<IconButton>(
      find.byKey(const Key('copy_device_id_button')),
    );
    expect(copyIdBtn.onPressed, isNull);

    // DevicesScreen ignores synthetic 'local' row and renders Empty state.
    await tester.tap(find.byKey(const Key('nav_item_devices')));
    await tester.pumpAndSettle();
    expect(find.text('暂无可管理的目录设备'), findsOneWidget);
    expect(find.text('Local Synthetic'), findsNothing);

    // Also filters self deviceId row when registered.
    bridge.setMockState(
      bridge.state.copyWith(
        deviceId: '482910635',
        devices: const [
          YqDeviceItem(
            id: '482910635',
            name: 'Self Machine',
            platform: 'Windows',
            online: true,
            controlled: false,
          ),
        ],
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('暂无可管理的目录设备'), findsOneWidget);
    expect(find.text('Self Machine'), findsNothing);
  });

  testWidgets('Settings > Security enforces 12-char password minimum with error/ok banner',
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

    expect(find.text('至少 12 位字符'), findsOneWidget);

    // Short 8-char password triggers error banner.
    bridge.changePassword(password: 'short123', confirm: 'short123');
    await tester.pumpAndSettle();
    final errBanner = tester.widget<YqStatusBanner>(
      find.byKey(const Key('password_status_banner')),
    );
    expect(errBanner.kind, YqNetworkStatusKind.error);

    // Generated 16-char password triggers ok banner.
    final generated = bridge.generatePassword();
    expect(generated, isNotNull);
    expect(generated!.length, greaterThanOrEqualTo(12));
    bridge.changePassword(password: generated, confirm: generated);
    await tester.pumpAndSettle();
    final okBanner = tester.widget<YqStatusBanner>(
      find.byKey(const Key('password_status_banner')),
    );
    expect(okBanner.kind, YqNetworkStatusKind.ok);
  });
}
