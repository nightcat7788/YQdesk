import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/input/scancode_map.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  testWidgets(
    'Responsive layout switches between desktop sidebar and mobile NavigationBar',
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
    },
  );

  testWidgets(
    'Theme switcher in Settings > General toggles Light and Dark themes',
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
    },
  );

  testWidgets(
    'Assist screen smart share-text paste splits partner ID and verification code',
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
      await tester.enterText(idFieldFinder, '设备 ID：619 204 831\n验证码：K8P2M9');
      await tester.pumpAndSettle();

      final idField = tester.widget<TextField>(idFieldFinder);
      final codeField = tester.widget<TextField>(
        find.byKey(const Key('partner_code_field')),
      );
      expect(idField.controller?.text, '619204831');
      expect(codeField.controller?.text, 'K8P2M9');
      expect(find.textContaining('已自动拆分分享文案'), findsOneWidget);
    },
  );

  testWidgets(
    'Service delegation disables tickets and returns control on stop',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      OutlinedButton button(String key) =>
          tester.widget<OutlinedButton>(find.byKey(Key(key)));
      expect(button('refresh_ticket_button').onPressed, isNotNull);
      final local = bridge.state;
      bridge.setMockState(
        local.copyWith(
          service: local.service.copyWith(installed: true, running: true),
          ticket: '',
        ),
      );
      await tester.pumpAndSettle();
      expect(bridge.state.allowRemote, isTrue);
      expect(button('refresh_ticket_button').onPressed, isNull);
      expect(button('copy_ticket_button').onPressed, isNull);
      expect(find.textContaining('无法使用直连票据'), findsOneWidget);
      expect(bridge.newTicket().ok, isFalse);
      expect(bridge.state.ticket, isEmpty);

      bridge.setMockState(local.copyWith(ticket: ''));
      await tester.pumpAndSettle();
      expect(button('refresh_ticket_button').onPressed, isNotNull);
      expect(bridge.newTicket().ok, isTrue);
      await tester.pumpAndSettle();
      expect(button('copy_ticket_button').onPressed, isNotNull);
    },
  );

  testWidgets(
    'Settings > Network renders green OK and red Error StatusBanner on registration',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          deviceCode: 'A7K9M2',
          devices: [],
          serverUrl: 'https://saved.example',
          registrationCode: 'SAVED',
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

      await tester.tap(
        find.byKey(const Key('empty_devices_go_network_button')),
      );
      await tester.pumpAndSettle();

      // Trigger error banner (red) with invalid URL.
      await tester.enterText(
        find.byKey(const Key('network_server_url_field')),
        'not-a-valid-url',
      );
      await tester.enterText(
        find.byKey(const Key('network_reg_code_field')),
        'NEW-CODE',
      );
      await tester.tap(find.byKey(const Key('save_network_button')));
      await tester.pumpAndSettle();

      final errorBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('network_status_banner')),
      );
      expect(errorBanner.kind, YqNetworkStatusKind.error);
      expect(find.text('服务器注册失败'), findsOneWidget);
      expect(bridge.state.serverUrl, 'https://saved.example');
      expect(bridge.state.registrationCode, 'SAVED');
      String? fieldText(String key) =>
          tester.widget<TextField>(find.byKey(Key(key))).controller?.text;
      expect(fieldText('network_server_url_field'), 'not-a-valid-url');
      expect(fieldText('network_reg_code_field'), 'NEW-CODE');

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
      bridge.setMockState(
        bridge.state.copyWith(
          networkStatus: '目录请求超时',
          networkStatusKind: YqNetworkStatusKind.error,
        ),
      );
      await tester.pumpAndSettle();
      final diagnose = find.byKey(const Key('registration_run_doctor'));
      await tester.ensureVisible(diagnose);
      await tester.tap(diagnose);
      await tester.pumpAndSettle();
      expect(bridge.state.doctor.hasResult, isTrue);
      expect(
        fieldText('network_server_url_field'),
        'https://dir.yqdesk.example:8443',
      );
      expect(fieldText('network_reg_code_field'), 'TEAM-2026');
    },
  );

  testWidgets(
    'StreamScreen renders capsule HUD, disconnect confirm dialog, and Pin/Prompt modals',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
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

      // Collapsed UU-style floating ball renders fallback sessionTime when rttMs == 0.
      expect(find.byKey(const Key('stream_hud')), findsOneWidget);
      expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);
      expect(find.text('04:12'), findsOneWidget);

      // Tap floating ball to expand flat Level-1 control center.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_control_center')), findsOneWidget);
      expect(find.text('设计部渲染主机'), findsOneWidget);

      // Toggle Network Details overlay to reveal telemetry.
      await tester.tap(find.byKey(const Key('hud_net_details_toggle')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_network_details_card')), findsOneWidget);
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
      await tester.tap(find.byKey(const Key('hud_disconnect_button')));
      await tester.pumpAndSettle();
      expect(find.text('断开当前远程连接？'), findsOneWidget);

      // Confirm disconnect returns to HomeShell and triggers releaseAllInput.
      await tester.tap(find.text('断开连接'));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('desktop_sidebar')), findsOneWidget);
      expect(bridge.mockReleaseAllCount, greaterThan(0));
    },
  );

  test(
    'ScancodeMap maps standard and extended USB HID usages to PC AT Set-1',
    () {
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
    },
  );

  test('formatGroupedDeviceId only groups pure digit IDs and preserves tickets/labels', () {
    expect(formatGroupedDeviceId('482910635'), '482 910 635');
    expect(formatGroupedDeviceId('482\u2009910\u2009635'), '482 910 635');
    expect(formatGroupedDeviceId(''), '未注册');
    expect(formatGroupedDeviceId('未注册'), '未注册');
    expect(formatGroupedDeviceId('local'), 'local');
    expect(formatGroupedDeviceId('YQ1.abc123'), 'YQ1.abc123');
  });

  testWidgets(
    'DevicesScreen filters local/self entries and AssistScreen disables unregistered ID copy',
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
    },
  );

  testWidgets(
    'Settings > Security enforces 12-char password minimum with error/ok banner',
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
    },
  );

  test('YqSessionState.fromJson parses Phase 1 quality, privacy, metrics and fileTransfer fields', () {
    final session = YqSessionState.fromJson({
      'phase': 'connected',
      'peerLabel': '办公主力机',
      'rttMs': 18,
      'fps': 60,
      'bitrateKbps': 24000,
      'qualityTier': 'original',
      'qualitySupported': true,
      'privacyMode': true,
      'privacySupported': true,
      'fileSupported': true,
      'fileTransfer': {
        'receiveDir': r'C:\Users\Test\Downloads\YQdesk',
        'localPath': r'C:\Users\Test\Desktop',
        'localCanBack': true,
        'localEntries': [
          {
            'name': 'spec.pdf',
            'path': r'C:\Users\Test\Desktop\spec.pdf',
            'isDir': false,
            'size': 4096,
            'modifiedMs': 1735000000000,
          },
        ],
        'remotePath': r'D:\Work',
        'remoteCanBack': true,
        'remoteLoading': false,
        'remoteEntries': [],
        'transfers': [
          {
            'id': 'tx-1',
            'name': 'spec.pdf',
            'direction': 'send',
            'state': 'transferring',
            'stateLabel': '传输中',
            'size': 4096,
            'doneBytes': 2048,
            'progress': 0.5,
            'localPath': r'C:\Users\Test\Desktop\spec.pdf',
            'error': '',
            'canCancel': true,
            'canOpenFolder': false,
          },
          {
            'id': 'tx-2',
            'name': 'folder-drop',
            'direction': 'send',
            'state': 'failed',
            'stateLabel': '失败',
            'size': 0,
            'doneBytes': 0,
            'progress': 0,
            'error': '暂不支持直接拖拽文件夹，请选择文件',
            'canCancel': false,
            'canOpenFolder': false,
          },
        ],
      },
    });

    expect(session.rttMs, 18);
    expect(session.fps, 60);
    expect(session.bitrateKbps, 24000);
    expect(session.qualityTier, YqQualityTier.original);
    expect(session.qualitySupported, isTrue);
    expect(session.privacyMode, isTrue);
    expect(session.privacySupported, isTrue);
    expect(session.fileSupported, isTrue);
    expect(session.fileTransfer.localEntries.length, 1);
    expect(session.fileTransfer.localEntries.first.name, 'spec.pdf');
    expect(session.fileTransfer.activeTransferCount, 1);
    expect(session.fileTransfer.transfers.last.error, contains('暂不支持直接拖拽文件夹'));
  });

  testWidgets(
    'Floating ball expands, collapses, fades after 3s idle, switches 3-tier quality & toggles privacy',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '工作站 A',
            signal: YqSignalLevel.good,
            rttMs: 12,
            fps: 60,
            bitrateKbps: 8000,
            qualityTier: YqQualityTier.hd,
            qualitySupported: true,
            privacyMode: false,
            privacySupported: true,
            fileSupported: true,
            width: 1920,
            height: 1080,
            displays: [
              YqDisplayInfo(
                rawId: 0,
                name: '主屏',
                width: 1920,
                height: 1080,
                primary: true,
                active: true,
              ),
              YqDisplayInfo(
                rawId: 1,
                name: '副屏',
                width: 2560,
                height: 1440,
                primary: false,
                active: false,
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

      // Collapsed ball shows real-time RTT and starts at opacity 1.0.
      expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);
      expect(find.text('12ms'), findsOneWidget);
      expect(
        tester
            .widget<AnimatedOpacity>(
              find.byKey(const Key('hud_floating_ball_opacity')),
            )
            .opacity,
        1.0,
      );

      // After 3 seconds idle, floating ball fades to 0.55.
      await tester.pump(const Duration(seconds: 3, milliseconds: 50));
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<AnimatedOpacity>(
              find.byKey(const Key('hud_floating_ball_opacity')),
            )
            .opacity,
        closeTo(0.55, 0.01),
      );

      // Tap floating ball -> expands flat Level-1 control center with multi-display & 3-tier quality.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_control_center')), findsOneWidget);
      expect(find.text('屏1'), findsOneWidget);
      expect(find.text('屏2'), findsOneWidget);

      // Switch quality tiers: Smooth -> Original.
      await tester.tap(find.byKey(const Key('hud_quality_smooth')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.qualityTier, YqQualityTier.smooth);
      expect(bridge.state.session.bitrateKbps, 4000);

      await tester.tap(find.byKey(const Key('hud_quality_original')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.qualityTier, YqQualityTier.original);
      expect(bridge.state.session.bitrateKbps, 24000);

      // Toggle Privacy Mode on.
      await tester.tap(find.byKey(const Key('hud_action_privacy')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.privacyMode, isTrue);

      // Collapse back to floating ball -> privacy icon indicator is visible.
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);
      expect(find.byIcon(Icons.visibility_off_rounded), findsOneWidget);
    },
  );

  testWidgets(
    'FileTransferDrawer renders Loading, Error, Empty, Normal states and drag-drop toast',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: '渲染节点',
            signal: YqSignalLevel.good,
            rttMs: 9,
            fileSupported: true,
            privacySupported: true,
            fileTransfer: YqFileTransferState(
              receiveDir: r'C:\Users\Demo\Downloads\YQdesk',
              localPath: r'C:\Users\Demo\Desktop',
              localCanBack: true,
              localEntries: [
                YqFileEntry(
                  name: 'report.pdf',
                  path: r'C:\Users\Demo\Desktop\report.pdf',
                  size: 102400,
                ),
              ],
              remotePath: r'C:\Users\Remote\Desktop',
              remoteCanBack: true,
              remoteLoading: true,
            ),
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Simulate OS drag-drop of a file onto StreamScreen.
      bridge.videoTexture.emitDroppedFilesForTest([r'C:\Demo\bundle.zip']);
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('stream_toast_banner')), findsOneWidget);
      expect(find.textContaining('1 项已排队，远端确认后可粘贴'), findsOneWidget);
      expect(find.textContaining('不支持时保存到远端接收目录'), findsOneWidget);
      expect(find.byKey(const Key('hud_ball_transfer_badge')), findsOneWidget);

      // Open File Transfer Drawer via toast action button.
      await tester.tap(find.byKey(const Key('stream_toast_open_files_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);

      // 1. Normal state on Local tab + transfer queue item rendered.
      expect(find.byKey(const Key('file_browser_list')), findsOneWidget);
      expect(find.text('report.pdf'), findsOneWidget);
      expect(find.byKey(const Key('file_queue_list')), findsOneWidget);
      expect(find.text('bundle.zip'), findsOneWidget);

      // 2. Loading state on Remote tab.
      await tester.tap(find.byKey(const Key('file_tab_remote')));
      await tester.pump();
      expect(find.byKey(const Key('file_browser_loading')), findsOneWidget);

      // 3. Error state on Remote tab.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            fileTransfer: bridge.state.session.fileTransfer.copyWith(
              remoteLoading: false,
              remoteError: '无法读取远端目录：权限不足',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('file_browser_error')), findsOneWidget);
      expect(find.textContaining('权限不足'), findsOneWidget);

      // 4. Empty state on Remote tab.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            fileTransfer: bridge.state.session.fileTransfer.copyWith(
              remoteError: '',
              remoteEntries: const [],
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('file_browser_empty')), findsOneWidget);
      expect(find.text('远端当前目录为空'), findsOneWidget);

      // Read-only drop warning check.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(readOnly: true),
        ),
      );
      await tester.pumpAndSettle();
      bridge.videoTexture.emitDroppedFilesForTest([r'C:\Demo\blocked.txt']);
      await tester.pumpAndSettle();
      expect(find.textContaining('仅观看模式，无法拖拽发送文件'), findsOneWidget);

      // Local tab initial loading state before first list_dir returns.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            fileTransfer: const YqFileTransferState(
              receiveDir: r'C:\Users\Demo\Downloads\YQdesk',
            ),
          ),
        ),
      );
      await tester.tap(find.byKey(const Key('file_tab_local')));
      await tester.pump();
      expect(find.byKey(const Key('file_browser_loading')), findsOneWidget);
      expect(find.text('正在加载本机目录...'), findsOneWidget);
    },
  );

  testWidgets(
    'Narrow 360x800 viewport with readOnly+hudRelay expands near bottom-right without overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '超长设备名称-生产渲染主机-01',
            signal: YqSignalLevel.fair,
            rttMs: 42,
            hudRelay: true,
            readOnly: true,
            width: 1920,
            height: 1080,
            displays: [
              YqDisplayInfo(
                rawId: 0,
                name: '主屏',
                width: 1920,
                height: 1080,
                primary: true,
                active: true,
              ),
              YqDisplayInfo(
                rawId: 1,
                name: '副屏',
                width: 2560,
                height: 1440,
                primary: false,
                active: false,
              ),
            ],
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Drag floating ball toward bottom-right corner and snap.
      final ballFinder = find.byKey(const Key('hud_floating_ball'));
      expect(ballFinder, findsOneWidget);
      await tester.drag(ballFinder, const Offset(220, 680));
      await tester.pumpAndSettle();

      // Expand control center and verify zero layout overflow & strict clamping.
      await tester.tap(ballFinder);
      await tester.pumpAndSettle();

      expect(tester.takeException(), isNull);
      final panelFinder = find.byKey(const Key('hud_control_center'));
      expect(panelFinder, findsOneWidget);
      final rect = tester.getRect(panelFinder);
      expect(rect.left, greaterThanOrEqualTo(0.0));
      expect(rect.top, greaterThanOrEqualTo(0.0));
      expect(rect.right, lessThanOrEqualTo(360.0));
      expect(rect.bottom, lessThanOrEqualTo(800.0));
      expect(find.text('Relay 中继'), findsOneWidget);
      expect(find.text('仅观看'), findsOneWidget);
    },
  );

  testWidgets(
    'Game mouse releases Win32 cursor lock on reconnect/error and Ctrl+Alt+M emergency hotkey',
    (WidgetTester tester) async {
      const channel = MethodChannel('com.yqdesk/video_texture');
      final cursorLockCalls = <bool>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'setCursorLocked') {
              final args = call.arguments;
              final locked = args is Map
                  ? args['locked'] == true
                  : args == true;
              cursorLockCalls.add(locked);
              return locked;
            }
            if (call.method == 'ensureTexture') return 77;
            return true;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      });

      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '游戏主机',
            signal: YqSignalLevel.good,
            rttMs: 8,
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Enable game mouse via HUD control center -> invokes setCursorLocked(true).
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_game_mouse')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.relativeMouse, isTrue);
      expect(cursorLockCalls, contains(true));

      // Session drops to reconnecting -> bridge automatically unlocks ClipCursor.
      cursorLockCalls.clear();
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            phase: YqSessionPhase.reconnecting,
          ),
        ),
      );
      await tester.pump();
      expect(cursorLockCalls, contains(false));

      // Emergency Ctrl+Alt+M works even while reconnecting and relativeMouse==false.
      cursorLockCalls.clear();
      final beforeRelease = bridge.mockReleaseAllCount;
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(relativeMouse: false),
        ),
      );
      await tester.pump();

      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pump();

      expect(bridge.mockReleaseAllCount, greaterThan(beforeRelease));
      expect(cursorLockCalls, contains(false));
      expect(find.textContaining('已退出游戏鼠标锁定'), findsOneWidget);
    },
  );

  test(
    'YqState.fromJson parses Stage 2A/2B & 3A/3B fields 1:1 with FFI contract',
    () {
      final state = YqState.fromJson({
        'deviceName': 'DEV-HOST',
        'security': {'allowTerminal': false},
        'devices': [
          {
            'id': '111222333',
            'name': 'Render-01',
            'platform': 'Windows',
            'online': false,
            'controlled': false,
            'mac': 'AA:BB:CC:DD:EE:FF',
            'broadcast': '192.168.1.255',
          },
        ],
        'recentDevices': [
          {
            'id': '111222333',
            'displayId': '111 222 333',
            'name': 'Render-01',
            'platform': 'Windows',
            'online': false,
            'mac': 'AA:BB:CC:DD:EE:FF',
            'broadcast': '192.168.1.255',
          },
        ],
        'wolTargets': [
          {
            'id': '111222333',
            'name': 'Render-01',
            'mac': 'AA:BB:CC:DD:EE:FF',
            'broadcast': '192.168.1.255',
            'online': false,
          },
        ],
        'session': {
          'phase': 'connected',
          'peerLabel': 'Render-01',
          'headlessTerminal': true,
          'touchMode': 'direct',
          'macKeySwap': true,
          'terminalSupported': true,
          'terminal': {
            'phase': 'open',
            'termId': 7,
            'shell': 'PowerShell',
            'output': 'PS C:\\> ',
            'outputSeq': 12,
            'exitCode': 0,
            'error': '',
          },
        },
      });

      expect(state.security.allowTerminal, isFalse);
      expect(state.devices.first.mac, 'AA:BB:CC:DD:EE:FF');
      expect(state.devices.first.broadcast, '192.168.1.255');
      expect(state.recentDevices.first.mac, 'AA:BB:CC:DD:EE:FF');
      expect(state.wolTargets.length, 1);
      expect(state.wolTargets.first.mac, 'AA:BB:CC:DD:EE:FF');
      expect(state.session.headlessTerminal, isTrue);
      expect(state.session.touchMode, YqTouchMode.direct);
      expect(state.session.macKeySwap, isTrue);
      expect(state.session.terminalSupported, isTrue);
      expect(state.session.terminal.phase, YqTerminalPhase.open);
      expect(state.session.terminal.termId, 7);
      expect(state.session.terminal.shell, 'PowerShell');
      expect(state.session.terminal.outputSeq, 12);
    },
  );

  testWidgets(
    'Stage 2A Dual Touch Layer supports virtual trackpad gestures, direct pinch-zoom, and native mouse',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '触控测试机',
            signal: YqSignalLevel.good,
            width: 1920,
            height: 1080,
            touchMode: YqTouchMode.pointer,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1000, 600);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Pointer mode shows virtual cursor.
      expect(find.byKey(const Key('virtual_touch_cursor')), findsOneWidget);

      // 1-finger drag moves virtual cursor & sends mouseMove.
      bridge.clearMockInputLogs();
      final dragGesture = await tester.startGesture(const Offset(500, 300));
      await tester.pump(const Duration(milliseconds: 20));
      await dragGesture.moveBy(const Offset(60, 40));
      await tester.pump(const Duration(milliseconds: 20));
      await dragGesture.up();
      await tester.pump();
      expect(bridge.mockMouseMoves, isNotEmpty);

      // 1-finger tap sends Left click at virtual cursor.
      bridge.clearMockInputLogs();
      await tester.tapAt(const Offset(500, 300));
      await tester.pump();
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && e.down),
        isTrue,
      );
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && !e.down),
        isTrue,
      );

      // Double-tap-and-drag holds Left down while moving and releases on lift.
      bridge.clearMockInputLogs();
      final dtd = await tester.startGesture(const Offset(500, 300));
      await tester.pump(const Duration(milliseconds: 20));
      await dtd.moveBy(const Offset(30, 15));
      await tester.pump(const Duration(milliseconds: 20));
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && e.down),
        isTrue,
      );
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && !e.down),
        isFalse,
      );
      await dtd.up();
      await tester.pump();
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && !e.down),
        isTrue,
      );

      // 2-finger tap sends Right click.
      bridge.clearMockInputLogs();
      final f1 = await tester.startGesture(const Offset(460, 300), pointer: 10);
      final f2 = await tester.startGesture(const Offset(540, 300), pointer: 11);
      await tester.pump(const Duration(milliseconds: 30));
      await f1.up();
      await f2.up();
      await tester.pump();
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 2 && e.down),
        isTrue,
      );

      // 2-finger pan sends wheel.
      bridge.clearMockInputLogs();
      final s1 = await tester.startGesture(const Offset(460, 300), pointer: 12);
      final s2 = await tester.startGesture(const Offset(540, 300), pointer: 13);
      await tester.pump(const Duration(milliseconds: 20));
      await s1.moveBy(const Offset(0, 40));
      await s2.moveBy(const Offset(0, 40));
      await tester.pump(const Duration(milliseconds: 20));
      await s1.up();
      await s2.up();
      await tester.pump();
      expect(bridge.mockWheels, isNotEmpty);

      // Native physical desktop mouse still works unchanged.
      bridge.clearMockInputLogs();
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: const Offset(250, 200));
      await mouse.down(const Offset(250, 200));
      await mouse.up();
      await tester.pump();
      expect(
        bridge.mockMouseButtons.any((e) => e.button == 1 && e.down),
        isTrue,
      );
      await mouse.removePointer();

      // Switch to Direct Touch mode via HUD -> pinch zoom shows reset pill.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_touch_mode')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.touchMode, YqTouchMode.direct);
      expect(find.byKey(const Key('virtual_touch_cursor')), findsNothing);
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();

      // Pinch zoom out (spread two fingers).
      final p1 = await tester.startGesture(const Offset(460, 300), pointer: 20);
      final p2 = await tester.startGesture(const Offset(540, 300), pointer: 21);
      await tester.pump(const Duration(milliseconds: 20));
      await p1.moveTo(const Offset(360, 300));
      await p2.moveTo(const Offset(640, 300));
      await tester.pump(const Duration(milliseconds: 20));
      await p1.up();
      await p2.up();
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('touch_zoom_reset_pill')), findsOneWidget);

      // Tap reset pill returns to 1.0x.
      await tester.tap(find.byKey(const Key('touch_zoom_reset_pill')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('touch_zoom_reset_pill')), findsNothing);
    },
  );

  testWidgets(
    'Stage 2B Virtual Keybar latches/locks modifiers, swaps Mac keys, and releases on collapse',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'Mac 远控主机',
            signal: YqSignalLevel.good,
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1200, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Open virtual keybar from HUD.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_virtual_keybar')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('virtual_keybar')), findsOneWidget);

      // Single-tap Ctrl -> one-shot latch (key-down 0x1D); tap Esc -> auto-releases Ctrl!
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keybar_mod_ctrl')));
      await tester.pump();
      expect(find.text('Ctrl·单次'), findsOneWidget);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1D && k.down), isTrue);

      await tester.tap(find.byKey(const Key('keybar_key_esc')));
      await tester.pump();
      expect(find.text('Ctrl·单次'), findsNothing);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x01 && k.down), isTrue);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1D && !k.down), isTrue);

      // Double-tap Alt -> persistent lock; tap Tab keeps Alt held; collapse releases Alt!
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keybar_mod_alt')));
      await tester.pump(const Duration(milliseconds: 60));
      await tester.tap(find.byKey(const Key('keybar_mod_alt')));
      await tester.pump();
      expect(find.text('Alt·锁定'), findsOneWidget);

      await tester.tap(find.byKey(const Key('keybar_key_tab')));
      await tester.pump();
      // Still locked after Tab.
      expect(find.text('Alt·锁定'), findsOneWidget);
      expect(
        bridge.mockKeys.any((k) => k.scancode == 0x38 && !k.down),
        isFalse,
      );

      // Expand F1-F12 row and tap F5.
      await tester.tap(find.byKey(const Key('keybar_fn_toggle')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('keybar_fn_row')), findsOneWidget);
      await tester.tap(find.byKey(const Key('keybar_key_f5')));
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x3F && k.down), isTrue);

      // Lock Ctrl while macKeySwap==false, then toggle Mac key swap ->
      // MUST emit 0x1D (not remapped 0x5B) KeyUp BEFORE flipping macKeySwap!
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keybar_mod_ctrl')));
      await tester.pump(const Duration(milliseconds: 60));
      await tester.tap(find.byKey(const Key('keybar_mod_ctrl')));
      await tester.pump();
      expect(find.text('Ctrl·锁定'), findsOneWidget);
      bridge.clearMockInputLogs();

      await tester.tap(find.byKey(const Key('keybar_mac_swap_toggle')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.macKeySwap, isTrue);
      expect(find.text('Ctrl·锁定'), findsNothing);
      expect(find.text('Cmd+C'), findsOneWidget);
      // Verify 0x1D KeyUp was sent under the old (non-swapped) mapping!
      expect(
        bridge.mockKeys.any(
          (k) => k.scancode == 0x1D && !k.extended && !k.down,
        ),
        isTrue,
      );
      expect(
        bridge.mockKeys.any((k) => k.scancode == 0x5B && k.extended && !k.down),
        isFalse,
      );

      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keybar_combo_copy')));
      await tester.pump();
      expect(
        bridge.mockKeys.any((k) => k.scancode == 0x5B && k.extended && k.down),
        isTrue,
      );
      expect(bridge.mockKeys.any((k) => k.scancode == 0x2E && k.down), isTrue);

      // Re-lock Alt and verify collapsing keybar unconditionally releases Alt (0x38, down: false)!
      await tester.tap(find.byKey(const Key('keybar_mod_alt')));
      await tester.pump(const Duration(milliseconds: 60));
      await tester.tap(find.byKey(const Key('keybar_mod_alt')));
      await tester.pump();
      expect(find.text('Alt·锁定'), findsOneWidget);
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('keybar_close_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('virtual_keybar')), findsNothing);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x38 && !k.down), isTrue);
    },
  );

  testWidgets('terminal IME owns candidate navigation and confirmation', (
    tester,
  ) async {
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('nav_item_devices')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('device_terminal_619204831')));
    await tester.pumpAndSettle();
    final input = find.byKey(const Key('terminal_input_field'));
    await tester.enterText(input, 'first');
    await tester.tap(find.byKey(const Key('terminal_send_btn')));
    await tester.pumpAndSettle();
    await tester.showKeyboard(input);
    final controller = tester.widget<TextField>(input).controller!;
    const spelling = TextEditingValue(
      text: 'ni',
      selection: TextSelection.collapsed(offset: 2),
      composing: TextRange(start: 0, end: 2),
    );
    tester.testTextInput.updateEditingValue(spelling);
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
    await tester.pump();
    expect(controller.text, 'ni');
    tester.testTextInput.updateEditingValue(spelling);
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pump();
    expect(controller.value, spelling);
    expect(find.textContaining('executed: ni'), findsNothing);
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '你',
        selection: TextSelection.collapsed(offset: 1),
      ),
    );
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.textContaining('executed: 你'), findsOneWidget);
  });

  testWidgets(
    'Stage 3A Dual-Mode Remote Terminal covers headless full-screen, desktop upgrade, drawer & 4 states',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Navigate to DevicesScreen -> online card offers both 远程桌面 & 轻量终端.
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('device_desktop_619204831')), findsOneWidget);
      expect(
        find.byKey(const Key('device_terminal_619204831')),
        findsOneWidget,
      );

      // Tap 轻量终端 -> headless full-screen terminal with 开启远程桌面 CTA.
      await tester.tap(find.byKey(const Key('device_terminal_619204831')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('terminal_panel_fullscreen')),
        findsOneWidget,
      );
      expect(find.byKey(const Key('terminal_state_open')), findsOneWidget);
      expect(
        find.byKey(const Key('terminal_upgrade_desktop_btn')),
        findsOneWidget,
      );

      // Submit command and verify output & Ctrl+C & clear.
      await tester.enterText(
        find.byKey(const Key('terminal_input_field')),
        'whoami',
      );
      await tester.tap(find.byKey(const Key('terminal_send_btn')));
      await tester.pumpAndSettle();
      expect(find.textContaining('executed: whoami'), findsOneWidget);

      // Recall history with ArrowUp.
      await tester.tap(find.byKey(const Key('terminal_input_field')));
      await tester.pump();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowUp);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.arrowUp);
      await tester.pump();
      final inputField = tester.widget<TextField>(
        find.byKey(const Key('terminal_input_field')),
      );
      expect(inputField.controller?.text, 'whoami');

      // Ctrl+C interrupt.
      await tester.tap(find.byKey(const Key('terminal_ctrl_c_btn')));
      await tester.pumpAndSettle();
      expect(find.textContaining('^C'), findsOneWidget);

      // Upgrade from headless terminal -> live remote desktop.
      await tester.tap(find.byKey(const Key('terminal_upgrade_desktop_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.headlessTerminal, isFalse);
      expect(find.byKey(const Key('stream_hud')), findsOneWidget);

      // Open in-session Terminal Drawer from Level-1 HUD.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_terminal')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_panel_drawer')), findsOneWidget);

      // Verify all 4 terminal states inside drawer: opening, error, exited, open.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            terminal: const YqTerminalState(phase: YqTerminalPhase.opening),
          ),
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('terminal_state_opening')), findsOneWidget);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            terminal: const YqTerminalState(
              phase: YqTerminalPhase.error,
              error: '被控端已在安全设置中关闭远程终端权限',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_state_error')), findsOneWidget);
      expect(find.textContaining('关闭远程终端权限'), findsOneWidget);
      expect(find.byKey(const Key('terminal_retry_btn')), findsOneWidget);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            terminal: const YqTerminalState(
              phase: YqTerminalPhase.exited,
              exitCode: 0,
              output: 'bye',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_state_exited')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal_reopen_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_state_open')), findsOneWidget);
    },
  );

  testWidgets(
    'Stage 3B WOL bind/wake flow and Settings > Security allowTerminal toggle',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 860);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Open DevicesScreen.
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
      await tester.pumpAndSettle();

      // Offline device 738491205 already has bound MAC -> shows MAC badge & 一键开机 (WOL).
      expect(
        find.byKey(const Key('device_mac_badge_738491205')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('device_wol_wake_738491205')),
        findsOneWidget,
      );
      await tester.tap(find.byKey(const Key('device_wol_wake_738491205')));
      await tester.pumpAndSettle();
      expect(find.textContaining('AA:BB:CC:DD:EE:01'), findsWidgets);

      // Bind MAC on device 619204831 via top-right more menu & dialog.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_bind_mac_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('wol_bind_dialog')), findsOneWidget);
      await tester.enterText(
        find.byKey(const Key('wol_bind_mac_field')),
        '11-22-33-44-55-66',
      );
      await tester.tap(find.byKey(const Key('wol_bind_save_btn')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('device_mac_badge_619204831')),
        findsOneWidget,
      );
      expect(
        bridge.state.devices.firstWhere((d) => d.id == '619204831').mac,
        '11:22:33:44:55:66',
      );

      // Open top-bar WOL modal and wake manual MAC.
      await tester.tap(find.byKey(const Key('devices_wol_button')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('wol_modal_dialog')), findsOneWidget);
      await tester.enterText(
        find.byKey(const Key('wol_mac_field')),
        'AABBCCDDEEFF',
      );
      await tester.tap(find.byKey(const Key('wol_send_btn')));
      await tester.pumpAndSettle();
      expect(find.textContaining('AA:BB:CC:DD:EE:FF'), findsOneWidget);

      // Settings > Security -> toggle allowTerminal off and save.
      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('security_allow_terminal_tile')),
        findsOneWidget,
      );
      expect(bridge.state.security.allowTerminal, isTrue);

      await tester.ensureVisible(
        find.byKey(const Key('security_allow_terminal_tile')),
      );
      await tester.tap(find.byKey(const Key('security_allow_terminal_tile')));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.byKey(const Key('save_security_button')));
      await tester.tap(find.byKey(const Key('save_security_button')));
      await tester.pumpAndSettle();
      expect(bridge.state.security.allowTerminal, isFalse);
    },
  );

  testWidgets(
    'Narrow 360x800 viewport has zero overflow for touch pill, virtual keybar, terminal drawer, and headless terminal',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '窄屏测试主机-01',
            signal: YqSignalLevel.good,
            rttMs: 19,
            width: 1920,
            height: 1080,
            terminalSupported: true,
            terminal: YqTerminalState(
              phase: YqTerminalPhase.open,
              termId: 1,
              shell: 'PowerShell',
              output: 'PS C:\\> ok\n',
              outputSeq: 1,
            ),
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Narrow floating touch pill is visible & switches mode + opens keybar without overflow.
      expect(
        find.byKey(const Key('narrow_touch_controls_pill')),
        findsOneWidget,
      );
      await tester.tap(find.byKey(const Key('narrow_touch_mode_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.touchMode, YqTouchMode.direct);

      await tester.tap(find.byKey(const Key('narrow_keybar_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('virtual_keybar')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Expand HUD + open terminal drawer bottom sheet on 360x800.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await tester.tap(find.byKey(const Key('hud_action_terminal')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_panel_drawer')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Switch to headless full-screen terminal on 360x800.
      bridge.setVideoPaused(true);
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('terminal_panel_fullscreen')),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);

      // Long reconnecting notice at 360x800 must not overflow.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            phase: YqSessionPhase.reconnecting,
            notice: '网络波动较大，正在尝试自动重连远端渲染主机并恢复加密通道，请稍候...',
          ),
        ),
      );
      await tester.pump();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'Active session HUD & headless terminal open WOL modal pre-checked for viaActiveSession relay, and 360x800 WOL dialogs never overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          devices: [
            YqDeviceItem(
              id: '738491205',
              name: 'CI 构建节点 Ubuntu',
              platform: 'Linux',
              online: false,
              controlled: false,
              mac: 'AA:BB:CC:DD:EE:01',
            ),
          ],
          wolTargets: [
            YqWolTarget(
              id: '738491205',
              name: 'CI 构建节点 Ubuntu',
              mac: 'AA:BB:CC:DD:EE:01',
              online: false,
            ),
          ],
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '内网跳板主机',
            signal: YqSignalLevel.good,
            width: 1920,
            height: 1080,
            terminalSupported: true,
            terminal: YqTerminalState(
              phase: YqTerminalPhase.open,
              termId: 1,
              shell: 'PowerShell',
              output: 'PS C:\\> ',
              outputSeq: 1,
            ),
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Open WOL modal from active StreamScreen HUD at 360x800.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_wol')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('wol_modal_dialog')), findsOneWidget);
      expect(find.byKey(const Key('wol_via_session_check')), findsOneWidget);

      // Quick-select bound target and submit -> triggers viaActiveSession relay!
      await tester.tap(find.textContaining('CI 构建节点 Ubuntu'));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('wol_send_btn')));
      await tester.pumpAndSettle();
      expect(find.textContaining('已通过当前远控会话节点代发 WOL 魔术包'), findsOneWidget);

      // Drawer terminate process button calls terminalClose() cleanly.
      await tester.tap(find.byKey(const Key('hud_action_terminal')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal_terminate_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.terminal.phase, YqTerminalPhase.closed);

      // Headless full-screen terminal also exposes WOL relay button.
      bridge.setVideoPaused(true);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_wol_btn')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal_wol_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('wol_modal_dialog')), findsOneWidget);
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // Disconnect to HomeShell -> DevicesScreen WOL bind & modal dialogs at 360x800 zero overflow.
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      await tester.tap(find.text('我的设备'));
      await tester.pumpAndSettle();
      final moreMenu738 = find.byKey(const Key('device_more_menu_738491205'));
      await tester.ensureVisible(moreMenu738);
      await tester.tap(moreMenu738);
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_bind_mac_738491205')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('wol_bind_dialog')), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  test('YqServiceState.fromJson parses all 6 service phases, telemetry, and status fields', () {
    final runningState = YqState.fromJson({
      'deviceId': '482910635',
      'service': {
        'supported': true,
        'installed': true,
        'running': true,
        'busy': false,
        'state': 'running',
        'activeDesktop': 'Winlogon',
        'consoleSessionId': 2,
        'binaryFound': true,
        'statusMessage': '服务运行正常',
        'statusKind': 'ok',
      },
    });
    expect(runningState.service.supported, isTrue);
    expect(runningState.service.installed, isTrue);
    expect(runningState.service.running, isTrue);
    expect(runningState.service.busy, isFalse);
    expect(runningState.service.state, YqServicePhase.running);
    expect(runningState.service.activeDesktop, 'Winlogon');
    expect(runningState.service.consoleSessionId, 2);
    expect(runningState.service.binaryFound, isTrue);
    expect(runningState.service.statusMessage, '服务运行正常');
    expect(runningState.service.statusKind, YqNetworkStatusKind.ok);

    final phaseMap = <String, YqServicePhase>{
      'not_installed': YqServicePhase.notInstalled,
      'stopped': YqServicePhase.stopped,
      'starting': YqServicePhase.starting,
      'running': YqServicePhase.running,
      'stopping': YqServicePhase.stopping,
      'unsupported': YqServicePhase.unsupported,
    };
    for (final entry in phaseMap.entries) {
      final parsed = YqServiceState.fromJson({
        'supported': entry.key != 'unsupported',
        'state': entry.key,
      });
      expect(parsed.state, entry.value);
    }

    // Missing service field safely defaults to unsupported.
    final empty = YqState.fromJson(const {});
    expect(empty.service.supported, isFalse);
    expect(empty.service.state, YqServicePhase.unsupported);
    expect(empty.service.statusKind, YqNetworkStatusKind.none);
  });

  testWidgets(
    'Stage 3C Settings > Security service card covers install, sync, stop, start, and uninstall lifecycle',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();

      // Not installed initial state.
      expect(find.byKey(const Key('service_management_card')), findsOneWidget);
      expect(find.text('无人值守系统服务（穿透 UAC 与锁屏）'), findsOneWidget);
      expect(find.text('未安装（便携模式）'), findsOneWidget);
      expect(find.byKey(const Key('service_install_btn')), findsOneWidget);
      expect(find.byKey(const Key('service_telemetry_strip')), findsNothing);

      // Install -> running with telemetry + sync/stop/uninstall buttons.
      await tester.tap(find.byKey(const Key('service_install_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.service.installed, isTrue);
      expect(bridge.state.service.running, isTrue);
      expect(find.text('运行中 · 已开启 UAC 与锁屏穿透'), findsOneWidget);
      expect(find.byKey(const Key('service_telemetry_strip')), findsOneWidget);
      expect(find.text('守护会话 ID: 1'), findsOneWidget);
      expect(find.text('活跃输入桌面: Default'), findsOneWidget);
      expect(find.byKey(const Key('service_sync_btn')), findsOneWidget);
      expect(find.byKey(const Key('service_stop_btn')), findsOneWidget);
      expect(find.byKey(const Key('service_uninstall_btn')), findsOneWidget);

      // Sync config to service.
      await tester.tap(find.byKey(const Key('service_sync_btn')));
      await tester.pumpAndSettle();
      final syncBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('service_status_banner')),
      );
      expect(syncBanner.kind, YqNetworkStatusKind.ok);
      expect(find.textContaining('同步到系统服务'), findsOneWidget);

      // Stop service -> stopped state (amber badge, start + uninstall buttons).
      await tester.tap(find.byKey(const Key('service_stop_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.service.installed, isTrue);
      expect(bridge.state.service.running, isFalse);
      expect(find.text('已安装 · 未运行'), findsOneWidget);
      expect(find.byKey(const Key('service_start_btn')), findsOneWidget);
      expect(find.byKey(const Key('service_uninstall_btn')), findsOneWidget);
      expect(find.byKey(const Key('service_telemetry_strip')), findsNothing);

      // Start service -> running again.
      await tester.tap(find.byKey(const Key('service_start_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.service.running, isTrue);
      expect(find.text('运行中 · 已开启 UAC 与锁屏穿透'), findsOneWidget);

      // Uninstall service -> back to portable mode.
      await tester.tap(find.byKey(const Key('service_uninstall_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.service.installed, isFalse);
      expect(bridge.state.service.running, isFalse);
      expect(find.text('未安装（便携模式）'), findsOneWidget);
      expect(find.byKey(const Key('service_install_btn')), findsOneWidget);
    },
  );

  testWidgets(
    'Stage 3C Settings > Security handles busy anti-double-click, error banner, missing binary, and unsupported OS',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          service: YqServiceState(
            supported: true,
            installed: true,
            running: true,
            busy: true,
            state: YqServicePhase.stopping,
            activeDesktop: 'Winlogon',
            consoleSessionId: 1,
            binaryFound: true,
            statusMessage: '用户取消了 UAC 管理员授权',
            statusKind: YqNetworkStatusKind.error,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pump();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pump();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pump();

      // Busy state shows blue 处理中... badge, spinner, error banner, and disables all buttons.
      expect(find.text('处理中...'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsWidgets);
      final syncBtn = tester.widget<FilledButton>(
        find.byKey(const Key('service_sync_btn')),
      );
      final stopBtn = tester.widget<OutlinedButton>(
        find.byKey(const Key('service_stop_btn')),
      );
      final uninstallBtn = tester.widget<OutlinedButton>(
        find.byKey(const Key('service_uninstall_btn')),
      );
      expect(syncBtn.onPressed, isNull);
      expect(stopBtn.onPressed, isNull);
      expect(uninstallBtn.onPressed, isNull);

      final errBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('service_status_banner')),
      );
      expect(errBanner.kind, YqNetworkStatusKind.error);
      expect(find.text('用户取消了 UAC 管理员授权'), findsOneWidget);

      // Missing binary state shows dedicated warning banner & refuses mock install.
      bridge.setMockState(
        bridge.state.copyWith(
          service: const YqServiceState(
            supported: true,
            installed: false,
            running: false,
            busy: false,
            state: YqServicePhase.notInstalled,
            binaryFound: false,
          ),
        ),
      );
      await tester.pump();
      expect(
        find.byKey(const Key('service_binary_missing_banner')),
        findsOneWidget,
      );
      expect(find.text('未检测到同目录 yq-service.exe 服务组件'), findsOneWidget);

      await tester.tap(find.byKey(const Key('service_install_btn')));
      await tester.pump();
      expect(bridge.state.service.installed, isFalse);
      expect(
        tester
            .widget<YqStatusBanner>(
              find.byKey(const Key('service_status_banner')),
            )
            .kind,
        YqNetworkStatusKind.error,
      );

      // Unsupported OS state shows quiet info note and hides action buttons.
      bridge.setMockState(
        bridge.state.copyWith(
          service: const YqServiceState(
            supported: false,
            state: YqServicePhase.unsupported,
          ),
        ),
      );
      await tester.pump();
      expect(find.text('当前系统不支持'), findsOneWidget);
      expect(find.text('仅 Windows 被控端支持 SYSTEM 无人值守服务'), findsOneWidget);
      expect(find.byKey(const Key('service_install_btn')), findsNothing);
      expect(find.byKey(const Key('service_start_btn')), findsNothing);
    },
  );

  testWidgets(
    'Stage 3C AssistScreen renders service guard badge, non-owner code hint, and zero overflow at 360x800',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceName: 'OFFICE-PC',
          deviceId: '482910635',
          deviceCode: 'A7K9M2',
          allowRemote: true,
          service: YqServiceState(
            supported: true,
            installed: false,
            running: false,
            state: YqServicePhase.notInstalled,
            binaryFound: true,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Badge hidden when service is not running.
      expect(find.byKey(const Key('assist_service_guard_badge')), findsNothing);
      expect(find.byKey(const Key('local_device_code_text')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Running with owner code: badge visible, temporary code still shown.
      bridge.setMockState(
        bridge.state.copyWith(
          service: const YqServiceState(
            supported: true,
            installed: true,
            running: true,
            state: YqServicePhase.running,
            activeDesktop: 'Winlogon',
            consoleSessionId: 2,
            binaryFound: true,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('assist_service_guard_badge')),
        findsOneWidget,
      );
      expect(find.text('系统服务守护中（支持 UAC / 锁屏穿透）'), findsOneWidget);
      expect(find.byKey(const Key('local_device_code_text')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Running on non-owner Windows account (empty deviceCode): clear managed hint replaces empty code box.
      bridge.setMockState(bridge.state.copyWith(deviceCode: ''));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('assist_service_guard_badge')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('service_managed_code_hint')),
        findsOneWidget,
      );
      expect(find.text('已由系统服务托管，请使用固定访问密码或可信设备连接'), findsOneWidget);
      expect(find.byKey(const Key('local_device_code_text')), findsNothing);
      expect(tester.takeException(), isNull);

      // Also verify Settings > Security card has zero overflow at 360x800 across not-installed, running, and busy states.
      await tester.tap(find.text('设置'));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();
      expect(find.text('守护会话 ID: 2'), findsOneWidget);
      expect(find.text('活跃输入桌面: Winlogon'), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Switch to not-installed (longest button label: 一键安装并启动服务（需管理员授权）) at 360x800.
      bridge.setMockState(
        bridge.state.copyWith(
          service: const YqServiceState(
            supported: true,
            installed: false,
            running: false,
            state: YqServicePhase.notInstalled,
            binaryFound: true,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('service_install_btn')), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'UI Polish: sidebar & mobile theme toggles cycle modes, Assist dual cards equalize height, and Security shows unsaved badge',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceName: 'STUDIO-MAIN',
          deviceId: '482910635',
          deviceCode: 'A7K9M2',
          allowRemote: true,
          recentDevices: [
            YqRecentDevice(
              id: '619204831',
              displayId: '619 204 831',
              name: '渲染主机 A',
              platform: 'Windows',
              online: true,
            ),
            YqRecentDevice(
              id: '738491205',
              displayId: '738 491 205',
              name: 'Linux 节点 B',
              platform: 'Linux',
              online: false,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      // 1. Desktop width (>= 940px): sidebar_theme_toggle cycles system -> light -> dark -> system.
      tester.view.physicalSize = const Size(1280, 860);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(
        YqDeskApp(bridge: bridge, initialThemeMode: ThemeMode.system),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final sidebarToggle = find.byKey(const Key('sidebar_theme_toggle'));
      expect(sidebarToggle, findsOneWidget);
      expect(find.text('外观 · 自动'), findsOneWidget);

      // system -> light
      await tester.tap(sidebarToggle);
      await tester.pumpAndSettle();
      expect(find.text('外观 · 浅色'), findsOneWidget);
      expect(
        Theme.of(tester.element(sidebarToggle)).brightness,
        Brightness.light,
      );

      // light -> dark
      await tester.tap(sidebarToggle);
      await tester.pumpAndSettle();
      expect(find.text('外观 · 深色'), findsOneWidget);
      expect(
        Theme.of(tester.element(sidebarToggle)).brightness,
        Brightness.dark,
      );

      // dark -> system
      await tester.tap(sidebarToggle);
      await tester.pumpAndSettle();
      expect(find.text('外观 · 自动'), findsOneWidget);

      // 2. AssistScreen dual cards have strictly equal bottom alignment / height on wide desktop.
      final localCardRect = tester.getRect(
        find.byKey(const Key('assist_local_device_card')),
      );
      final partnerCardRect = tester.getRect(
        find.byKey(const Key('assist_partner_connect_card')),
      );
      expect(localCardRect.height, closeTo(partnerCardRect.height, 0.5));
      expect(localCardRect.bottom, closeTo(partnerCardRect.bottom, 0.5));

      // Recent devices grid renders cards + quick copy ID button.
      String? copiedId;
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          copiedId = (call.arguments as Map)['text'] as String?;
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );
      expect(find.byKey(const Key('recent_devices_grid')), findsOneWidget);
      expect(find.byKey(const Key('recent_copy_id_619204831')), findsOneWidget);
      await tester.tap(find.byKey(const Key('recent_copy_id_619204831')));
      await tester.pumpAndSettle();
      expect(copiedId, '619204831');
      expect(find.text('已复制设备 ID'), findsOneWidget);

      // 3. Settings > Security shows unsaved changes badge when _securityDirty is true and clears on save.
      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_security')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('security_unsaved_badge')), findsNothing);

      final allowTermTile = find.byKey(
        const Key('security_allow_terminal_tile'),
      );
      await tester.ensureVisible(allowTermTile);
      await tester.tap(allowTermTile);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('security_unsaved_badge')), findsOneWidget);
      expect(find.text('未保存更改'), findsOneWidget);

      final saveSecBtn = find.byKey(const Key('save_security_button'));
      await tester.ensureVisible(saveSecBtn);
      await tester.tap(saveSecBtn);
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('security_unsaved_badge')), findsNothing);

      // 4. Mobile 360x800: mobile_theme_toggle exists & switches Light <-> Dark with zero overflow.
      tester.view.physicalSize = const Size(360, 800);
      await tester.pumpWidget(
        YqDeskApp(
          key: const ValueKey('mobile_theme_app'),
          bridge: bridge,
          initialThemeMode: ThemeMode.light,
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final mobileToggle = find.byKey(const Key('mobile_theme_toggle'));
      expect(mobileToggle, findsOneWidget);
      expect(
        Theme.of(tester.element(mobileToggle)).brightness,
        Brightness.light,
      );
      await tester.tap(mobileToggle);
      await tester.pumpAndSettle();
      expect(
        Theme.of(tester.element(mobileToggle)).brightness,
        Brightness.dark,
      );
      expect(tester.takeException(), isNull);
    },
  );
}
