import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/input/scancode_map.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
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
    'Settings > Network renders green OK and red Error StatusBanner on registration',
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

      await tester.tap(
        find.byKey(const Key('empty_devices_go_network_button')),
      );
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
      expect(find.textContaining('已添加 1 个文件到发送队列'), findsOneWidget);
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
            if (call.method == 'ensureTexture') return null;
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
}
