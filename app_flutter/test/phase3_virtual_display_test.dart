import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
  test(
    'YqVirtualDisplayMode, YqVddState, and YqSessionState serialize cleanly with safe defaults, copyWith, ==, and hashCode',
    () {
      expect(YqVirtualDisplayMode.off.wireValue, 'off');
      expect(YqVirtualDisplayMode.off.label, '原屏');
      expect(YqVirtualDisplayMode.match.wireValue, 'match');
      expect(YqVirtualDisplayMode.match.label, '自适应');
      expect(YqVirtualDisplayMode.extend.wireValue, 'extend');
      expect(YqVirtualDisplayMode.extend.label, '扩展副屏');

      expect(YqVirtualDisplayMode.fromWire('off'), YqVirtualDisplayMode.off);
      expect(
        YqVirtualDisplayMode.fromWire(' MATCH '),
        YqVirtualDisplayMode.match,
      );
      expect(
        YqVirtualDisplayMode.fromWire('extend'),
        YqVirtualDisplayMode.extend,
      );
      expect(YqVirtualDisplayMode.fromWire(null), YqVirtualDisplayMode.off);
      expect(
        YqVirtualDisplayMode.fromWire('unknown_mode'),
        YqVirtualDisplayMode.off,
      );

      // Safe defaults when fields are omitted from JSON.
      const defaultState = YqState();
      expect(defaultState.vdd, const YqVddState());
      expect(defaultState.vdd.supported, isFalse);
      expect(defaultState.vdd.installed, isFalse);
      expect(defaultState.vdd.ready, isFalse);
      expect(defaultState.vdd.backend, isEmpty);
      expect(defaultState.vdd.statusMessage, isEmpty);
      expect(
        defaultState.session.virtualDisplayMode,
        YqVirtualDisplayMode.off,
      );
      expect(defaultState.session.virtualDisplaySupported, isFalse);
      expect(defaultState.session.remoteVddReady, isFalse);

      final fallbackParsed = YqState.fromJson(const {'deviceId': '482910635'});
      expect(fallbackParsed.vdd, const YqVddState());
      expect(
        fallbackParsed.session.virtualDisplayMode,
        YqVirtualDisplayMode.off,
      );
      expect(fallbackParsed.session.virtualDisplaySupported, isFalse);
      expect(fallbackParsed.session.remoteVddReady, isFalse);

      // Full JSON round-trip and value equality.
      final parsed = YqState.fromJson(const {
        'vdd': {
          'supported': true,
          'installed': true,
          'backend': 'MttVDD',
          'statusMessage': '虚拟显示器驱动已就绪',
        },
        'session': {
          'phase': 'connected',
          'width': 2560,
          'height': 1600,
          'virtualDisplayMode': 'extend',
          'virtualDisplaySupported': true,
          'remoteVddReady': true,
        },
      });

      expect(parsed.vdd.supported, isTrue);
      expect(parsed.vdd.installed, isTrue);
      // Older DLLs omit "ready" and expose only "installed".
      expect(parsed.vdd.ready, isTrue);
      expect(parsed.vdd.backend, 'MttVDD');
      expect(parsed.vdd.statusMessage, '虚拟显示器驱动已就绪');

      final roundTrippedVdd = YqVddState.fromJson(parsed.vdd.toJson());
      expect(roundTrippedVdd, equals(parsed.vdd));
      expect(roundTrippedVdd.hashCode, equals(parsed.vdd.hashCode));
      expect(
        parsed.vdd.copyWith(backend: 'ParsecVDA'),
        isNot(equals(parsed.vdd)),
      );

      expect(parsed.session.virtualDisplayMode, YqVirtualDisplayMode.extend);
      expect(parsed.session.virtualDisplaySupported, isTrue);
      expect(parsed.session.remoteVddReady, isTrue);

      final sameSession = parsed.session.copyWith();
      expect(sameSession, equals(parsed.session));
      expect(sameSession.hashCode, equals(parsed.session.hashCode));

      final diffMode = parsed.session.copyWith(
        virtualDisplayMode: YqVirtualDisplayMode.match,
      );
      expect(diffMode, isNot(equals(parsed.session)));
      expect(
        parsed.session.copyWith(remoteVddReady: false),
        isNot(equals(parsed.session)),
      );
      expect(
        parsed.session.copyWith(virtualDisplaySupported: false),
        isNot(equals(parsed.session)),
      );
    },
  );

  testWidgets(
    'an installed adapter without an output allows refresh and manual install',
    (tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);
      tester.view.physicalSize = const Size(1280, 880);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final inactive = YqVddState.fromJson(const {
        'supported': true,
        'installed': true,
        'ready': false,
        'backend': 'GameViewer',
        'statusMessage': '虚拟显示器暂无可用输出',
      });
      expect(inactive.ready, isFalse);
      expect(inactive.copyWith(ready: true), isNot(equals(inactive)));
      expect(YqVddState.fromJson(inactive.toJson()), inactive);
      bridge.setMockState(bridge.state.copyWith(vdd: inactive));
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();

      expect(find.text('已安装 · 暂无可用虚拟屏'), findsOneWidget);
      expect(find.text('已就绪 · GameViewer'), findsNothing);
      expect(find.text('安装 MttVDD'), findsOneWidget);
      expect(
        tester.widget<YqStatusBanner>(
          find.byKey(const Key('vdd_status_banner')),
        ).kind,
        YqNetworkStatusKind.info,
      );
      final refresh = find.byKey(const Key('vdd_refresh_btn'));
      await tester.ensureVisible(refresh);
      await tester.tap(refresh);
      await tester.pumpAndSettle();
      expect(bridge.state.vdd.installed, isTrue);
      expect(bridge.state.vdd.ready, isFalse);
      expect(bridge.state.vdd.statusMessage, contains('暂无可用虚拟屏'));

      final install = find.byKey(const Key('vdd_install_btn'));
      await tester.ensureVisible(install);
      await tester.tap(install);
      await tester.pumpAndSettle();
      expect(bridge.state.vdd.ready, isTrue);
      expect(find.text('已就绪 · MttVDD'), findsOneWidget);
      expect(install, findsNothing);

      bridge.setMockState(
        bridge.state.copyWith(
          vdd: inactive.copyWith(
            backend: 'MttVDD',
            statusMessage: '请按 Win+P 选择「扩展」后重新检测。',
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('Win+P'), findsOneWidget);
      expect(find.text('重新安装 MttVDD'), findsOneWidget);
      expect(find.text('已就绪 · MttVDD'), findsNothing);
    },
  );

  testWidgets(
    'StreamHud switches 原屏 -> 自适应 -> 扩展副屏 -> 原屏 with even-aligned physical resolution, clamp, target FPS, and readOnly/support guards',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      // Odd physical pixels (2133 x 1201) at 1.5x DPR -> must align down to even 2132 x 1200.
      tester.view.physicalSize = const Size(2133, 1201);
      tester.view.devicePixelRatio = 1.5;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      expect(bridge.state.session.virtualDisplaySupported, isTrue);
      expect(bridge.state.session.remoteVddReady, isTrue);
      expect(
        bridge.state.session.virtualDisplayMode,
        YqVirtualDisplayMode.off,
      );

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('hud_vdisplay_switcher')), findsOneWidget);
      expect(find.byKey(const Key('hud_vdisplay_off')), findsOneWidget);
      expect(find.byKey(const Key('hud_vdisplay_match')), findsOneWidget);
      expect(find.byKey(const Key('hud_vdisplay_extend')), findsOneWidget);

      // Switch target FPS to 120Hz so virtual display requests carry refreshHz: 120.
      await tester.tap(find.byKey(const Key('hud_fps_120')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.targetFps, 120);

      // 1. 原屏 -> 自适应 (match): 2133x1201 physical -> 2132x1200@120Hz.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('hud_vdisplay_match')));
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, hasLength(1));
      expect(bridge.mockDispatchedCommands.single, {
        'op': 'set_virtual_display',
        'mode': 'match',
        'width': 2132,
        'height': 1200,
        'refreshHz': 120,
      });
      expect(
        bridge.state.session.virtualDisplayMode,
        YqVirtualDisplayMode.match,
      );
      expect(bridge.state.session.width, 2132);
      expect(bridge.state.session.height, 1200);
      expect(find.byKey(const Key('stream_toast_banner')), findsOneWidget);
      expect(find.textContaining('2132×1200'), findsWidgets);

      // 2. Oversized 5K physical viewport (4201 x 2401 at 2.0x DPR) -> clamps to 3840 x 2160 on 扩展副屏 (extend).
      tester.view.physicalSize = const Size(4201, 2401);
      tester.view.devicePixelRatio = 2.0;
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('hud_vdisplay_extend')));
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.single, {
        'op': 'set_virtual_display',
        'mode': 'extend',
        'width': 3840,
        'height': 2160,
        'refreshHz': 120,
      });
      expect(
        bridge.state.session.virtualDisplayMode,
        YqVirtualDisplayMode.extend,
      );
      expect(bridge.state.session.width, 3840);
      expect(bridge.state.session.height, 2160);
      expect(find.textContaining('扩展副屏'), findsWidgets);

      // 3. Switch back to 原屏 (off) -> restores 1920x1080.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('hud_vdisplay_off')));
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.single['op'], 'set_virtual_display');
      expect(bridge.mockDispatchedCommands.single['mode'], 'off');
      expect(
        bridge.state.session.virtualDisplayMode,
        YqVirtualDisplayMode.off,
      );
      expect(bridge.state.session.width, 1920);
      expect(bridge.state.session.height, 1080);

      // 4. Disabled when readOnly or !virtualDisplaySupported.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(readOnly: true),
        ),
      );
      await tester.pumpAndSettle();
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('hud_vdisplay_match')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, isEmpty);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            readOnly: false,
            virtualDisplaySupported: false,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_vdisplay_extend')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, isEmpty);
    },
  );

  testWidgets(
    'Attempting 扩展副屏 when remoteVddReady is false gracefully falls back to off and surfaces Toast notice',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(remoteVddReady: false),
        ),
      );

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_vdisplay_extend')));
      await tester.pumpAndSettle();

      expect(
        bridge.state.session.virtualDisplayMode,
        YqVirtualDisplayMode.off,
      );
      expect(find.byKey(const Key('stream_toast_banner')), findsOneWidget);
      expect(
        find.text('被控端暂无可用虚拟屏，请在被控端设置中重新检测驱动。'),
        findsOneWidget,
      );
    },
  );

  testWidgets(
    'SettingsScreen > 常规 renders settings_vdd_card with refresh & install driver guidance workflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('settings_vdd_card')), findsOneWidget);
      expect(find.text('虚拟显示器与无屏远控'), findsOneWidget);
      expect(find.text('未安装虚拟屏驱动'), findsOneWidget);
      expect(find.textContaining('MttVDD'), findsWidgets);
      expect(find.byKey(const Key('vdd_refresh_btn')), findsOneWidget);
      expect(find.byKey(const Key('vdd_install_btn')), findsOneWidget);
      expect(find.byKey(const Key('vdd_status_banner')), findsNothing);

      // 1. Click 重新检测 -> dispatches vdd_refresh and shows YqStatusBanner.
      bridge.clearMockInputLogs();
      final refreshBtn = find.byKey(const Key('vdd_refresh_btn'));
      await tester.ensureVisible(refreshBtn);
      await tester.tap(refreshBtn);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.last['op'], 'vdd_refresh');
      expect(bridge.state.vdd.statusMessage, isNotEmpty);
      expect(find.byKey(const Key('vdd_status_banner')), findsOneWidget);
      expect(
        tester.widget<YqStatusBanner>(
          find.byKey(const Key('vdd_status_banner')),
        ).message,
        bridge.state.vdd.statusMessage,
      );

      // 2. Click 安装驱动 -> dispatches vdd_install, marks ready · MttVDD, hides install button.
      final installBtn = find.byKey(const Key('vdd_install_btn'));
      await tester.ensureVisible(installBtn);
      await tester.tap(installBtn);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.last['op'], 'vdd_install');
      expect(bridge.state.vdd.installed, isTrue);
      expect(find.text('已就绪 · MttVDD'), findsOneWidget);
      expect(find.byKey(const Key('vdd_install_btn')), findsNothing);
      expect(find.byKey(const Key('vdd_status_banner')), findsOneWidget);
    },
  );

  testWidgets(
    'Narrow 360x800 viewport expands StreamHud virtual display pills and SettingsScreen VDD card with zero overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // 1. Expand HUD from top position on 360x800.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final panelFinder = find.byKey(const Key('hud_control_center'));
      final topRect = tester.getRect(panelFinder);
      expect(topRect.left, greaterThanOrEqualTo(0.0));
      expect(topRect.top, greaterThanOrEqualTo(0.0));
      expect(topRect.right, lessThanOrEqualTo(360.0));
      expect(topRect.bottom, lessThanOrEqualTo(800.0));

      // Verify lower-bound clamping (360 -> 640 width, 800 height) on 360x800.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('hud_vdisplay_match')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(bridge.mockDispatchedCommands.single['width'], 640);
      expect(bridge.mockDispatchedCommands.single['height'], 800);

      // 2. Collapse, drag floating ball to bottom-right corner, and expand again on 360x800.
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      await tester.drag(
        find.byKey(const Key('hud_floating_ball')),
        const Offset(220, 680),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final bottomRect = tester.getRect(panelFinder);
      expect(bottomRect.left, greaterThanOrEqualTo(0.0));
      expect(bottomRect.top, greaterThanOrEqualTo(0.0));
      expect(bottomRect.right, lessThanOrEqualTo(360.0));
      expect(bottomRect.bottom, lessThanOrEqualTo(800.0));

      // 3. Disconnect and verify SettingsScreen > 常规 VDD card at 360x800 in Light & Dark themes.
      bridge.disconnectSession();
      await tester.pumpAndSettle();

      await tester.tap(
        find.descendant(
          of: find.byKey(const Key('mobile_navigation_bar')),
          matching: find.text('设置'),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('settings_vdd_card')), findsOneWidget);

      await tester.ensureVisible(find.byKey(const Key('vdd_refresh_btn')));
      await tester.tap(find.byKey(const Key('vdd_refresh_btn')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      await tester.tap(find.byKey(const Key('mobile_theme_toggle')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );
}
