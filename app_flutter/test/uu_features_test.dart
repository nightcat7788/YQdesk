import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  test('YqState.fromJson parses R2/R3 session & persisted app fields and disconnect preserves rules/presets/macros', () {
    final parsed = YqState.fromJson({
      'deviceId': '482910635',
      'activeKeymapId': 'builtin-moba',
      'portForwards': [
        {
          'id': 'pf-1',
          'name': 'Web Dev',
          'localPort': 8080,
          'boundPort': 8080,
          'remoteHost': '127.0.0.1',
          'remotePort': 3000,
          'enabled': true,
          'activeConns': 2,
          'txBytes': 2048,
          'rxBytes': 8192,
          'error': '',
        },
      ],
      'keymapPresets': [
        {
          'id': 'builtin-moba',
          'name': 'MOBA 轮盘',
          'category': 'MOBA',
          'builtin': true,
          'bindings': [
            {
              'id': 'q',
              'label': 'Q',
              'kind': 'key',
              'scancode': 0x10,
              'x': 0.7,
              'y': 0.6,
            },
          ],
        },
      ],
      'shortcutMacros': [
        {
          'id': 'm-1',
          'name': '全选复制',
          'steps': [
            {'scancode': 0x1D, 'extended': false, 'down': true, 'delayMs': 5},
            {'scancode': 0x2E, 'extended': false, 'down': true, 'delayMs': 5},
            {'scancode': 0x2E, 'extended': false, 'down': false, 'delayMs': 5},
            {'scancode': 0x1D, 'extended': false, 'down': false, 'delayMs': 5},
          ],
        },
      ],
      'session': {
        'phase': 'connected',
        'peerLabel': '4K 工作站',
        'colorMode': 'yuv444',
        'colorSupported': true,
        'targetFps': 144,
        'highFpsSupported': true,
        'gamepadEnabled': true,
        'gamepadSupported': true,
        'gamepadBackend': 'vigem',
        'portForwardSupported': true,
      },
    });

    expect(parsed.session.colorMode, YqColorMode.yuv444);
    expect(parsed.session.colorSupported, isTrue);
    expect(parsed.session.targetFps, 144);
    expect(parsed.session.highFpsSupported, isTrue);
    expect(parsed.session.gamepadEnabled, isTrue);
    expect(parsed.session.gamepadSupported, isTrue);
    expect(parsed.session.gamepadBackend, 'vigem');
    expect(parsed.session.portForwardSupported, isTrue);
    expect(parsed.portForwards.length, 1);
    expect(parsed.portForwards.first.boundPort, 8080);
    expect(parsed.portForwards.first.activeConns, 2);
    expect(parsed.keymapPresets.single.name, 'MOBA 轮盘');
    expect(parsed.activeKeymapId, 'builtin-moba');
    expect(parsed.shortcutMacros.single.steps.length, 4);

    final bridge = YqFfiBridge.mock(initialState: parsed);
    addTearDown(bridge.dispose);
    bridge.disconnectSession();
    expect(bridge.state.session.phase, YqSessionPhase.idle);
    expect(bridge.state.portForwards.length, 1);
    expect(bridge.state.portForwards.first.boundPort, 0);
    expect(bridge.state.portForwards.first.activeConns, 0);
    expect(bridge.state.keymapPresets.length, 1);
    expect(bridge.state.shortcutMacros.length, 1);
  });

  testWidgets(
    'R1 Device Wall supports Grid/List toggle, Online/WOL filters, and 360x800 zero overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1200, 820);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('devices_list_view')), findsOneWidget);
      await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('devices_grid_view')), findsOneWidget);
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('CI 构建节点 Ubuntu'), findsOneWidget);
      expect(find.text('在线'), findsOneWidget);
      expect(find.text('QUIC · 低延迟就绪'), findsNothing);

      // Filter by Online only.
      await tester.tap(find.byKey(const Key('devices_filter_online')));
      await tester.pumpAndSettle();
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('CI 构建节点 Ubuntu'), findsNothing);

      // Filter by WOL-enabled only.
      await tester.tap(find.byKey(const Key('devices_filter_wol')));
      await tester.pumpAndSettle();
      expect(find.text('设计部渲染主机'), findsNothing);
      expect(find.text('CI 构建节点 Ubuntu'), findsOneWidget);

      // Back to All and switch to List view.
      await tester.tap(find.byKey(const Key('devices_filter_all')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('devices_view_list_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('devices_list_view')), findsOneWidget);

      // Narrow 360x800 check across Grid & List views.
      tester.view.physicalSize = const Size(360, 800);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'R1 Long waits keep the session pending, with cancel and reconnect at 360x800',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connecting,
            peerLabel: '渲染工作站 Pro',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('connect_transition_overlay')),
        findsOneWidget,
      );
      expect(find.text('正在连接 渲染工作站 Pro'), findsOneWidget);
      expect(find.text('正在确认线路'), findsOneWidget);
      expect(find.textContaining('连接时间较长'), findsNothing);
      expect(tester.takeException(), isNull);

      // Elapsed time alone cannot confirm a handshake, access or video.
      await tester.pump(const Duration(seconds: 30));
      await tester.pumpAndSettle();
      expect(find.textContaining('连接时间较长'), findsOneWidget);
      expect(find.text('正在确认线路'), findsOneWidget);
      expect(find.text('QUIC 端到端握手'), findsNothing);
      expect(find.text('身份鉴权'), findsNothing);
      expect(find.text('硬解管线就绪'), findsNothing);
      expect(find.text('已完成'), findsNothing);
      expect(
        find.byKey(const Key('connect_cancel_button')).hitTestable(),
        findsOneWidget,
      );
      expect(bridge.state.session.phase, YqSessionPhase.connecting);
      expect(tester.takeException(), isNull);

      // Reconnecting banner shows Relay 中继 badge cleanly without overflow.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            phase: YqSessionPhase.reconnecting,
            hudRelay: true,
            notice: '链路切换中，正在重连...',
          ),
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('reconnecting_banner')), findsOneWidget);
      expect(find.text('Relay 中继'), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Back to connecting and test cancel button.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            phase: YqSessionPhase.connecting,
            notice: '等待对方确认授权…',
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('连接时间较长'), findsNothing);
      expect(find.text('等待对方确认授权…'), findsOneWidget);
      expect(find.text('已完成'), findsNothing);
      await tester.tap(find.byKey(const Key('connect_cancel_button')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.idle);
    },
  );

  testWidgets(
    'R3 HUD switches 4:4:4 true-color & 120/144Hz FPS, reflects on floating ball, and respects readOnly gates at 360x800',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Switch to YUV 4:4:4 true-color and 144 Hz.
      await tester.tap(find.byKey(const Key('hud_color_yuv444')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.colorMode, YqColorMode.yuv444);

      await tester.tap(find.byKey(const Key('hud_fps_144')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.targetFps, 144);

      // Collapse ball -> 4:4:4 & 144Hz badges visible without overflow.
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_ball_color_badge')), findsOneWidget);
      expect(find.byKey(const Key('hud_ball_fps_badge')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Read-only session disables Color/FPS/Gamepad/Keymap/Macro/PortForward.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            readOnly: true,
            colorMode: YqColorMode.yuv420,
            targetFps: 60,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_color_yuv444')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.colorMode, YqColorMode.yuv420);
      await tester.tap(find.byKey(const Key('hud_fps_120')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.targetFps, 60);
    },
  );

  testWidgets(
    'R2 Gamepad distinguishes simulated, unknown and ViGEm input at 360x800',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_gamepad')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('gamepad_overlay')), findsOneWidget);
      expect(find.text('远端驱动不可用'), findsOneWidget);
      expect(find.text('仅模拟'), findsOneWidget);
      expect(bridge.state.session.gamepadEnabled, isTrue);
      expect(tester.takeException(), isNull);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(gamepadBackend: ''),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('远端状态未知'), findsOneWidget);
      expect(find.text('已请求'), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Switch backend to vigem and verify badge updates.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(gamepadBackend: 'vigem'),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('ViGEmBus'), findsOneWidget);
      expect(find.text('已开启'), findsOneWidget);

      // Tap A button and drag Left Stick.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('gamepad_btn_a')));
      await tester.pump();
      expect(
        bridge.mockGamepads.any((g) => (g.buttons & YqXInputButtons.a) != 0),
        isTrue,
      );

      await tester.drag(
        find.byKey(const Key('gamepad_left_stick')),
        const Offset(24, -18),
      );
      await tester.pumpAndSettle();
      expect(
        bridge.mockGamepads.any((g) => g.thumbLx > 0 && g.thumbLy > 0),
        isTrue,
      );

      await tester.tap(find.byKey(const Key('gamepad_close_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('gamepad_overlay')), findsNothing);
    },
  );

  testWidgets(
    'R2 Cloud Keymap overlay supports built-in presets, releases held keys on Play/Edit swap, and saves custom preset',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_keymap')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('keymap_overlay')), findsOneWidget);
      expect(find.text('FPS 射击'), findsOneWidget);
      expect(find.text('MOBA 轮盘'), findsOneWidget);
      expect(find.text('办公效率'), findsOneWidget);

      // Hold 'fps-r' key down, then switch to Edit Mode -> MUST emit KeyUp + releaseAllInput BEFORE mode flip!
      bridge.clearMockInputLogs();
      final beforeRelease = bridge.mockReleaseAllCount;
      final rKeyFinder = find.byKey(const Key('keymap_key_fps-r'));
      final g = await tester.startGesture(tester.getCenter(rKeyFinder));
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x13 && k.down), isTrue);

      await tester.tap(find.byKey(const Key('keymap_edit_mode_btn')));
      await tester.pumpAndSettle();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x13 && !k.down), isTrue);
      expect(bridge.mockReleaseAllCount, greaterThan(beforeRelease));
      await g.up();
      await tester.pump();

      // Add a custom key and save preset.
      await tester.tap(find.byKey(const Key('keymap_add_F')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const Key('keymap_preset_name_field')),
        '自定义竞技方案',
      );
      await tester.tap(find.byKey(const Key('keymap_save_btn')));
      await tester.pumpAndSettle();
      expect(
        bridge.state.keymapPresets.any((p) => p.name == '自定义竞技方案'),
        isTrue,
      );

      // Narrow 360x800 zero-overflow check.
      tester.view.physicalSize = const Size(360, 800);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'R2 MacroRecorder isolates focus, auto-balances held modifiers on Stop, and replays saved macro',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      final beforeRelease = bridge.mockReleaseAllCount;
      await tester.tap(find.byKey(const Key('hud_action_macro')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('macro_recorder_dialog')), findsOneWidget);
      expect(bridge.mockReleaseAllCount, greaterThan(beforeRelease));
      expect(tester.takeException(), isNull);

      // Start recording, press Ctrl + C while keeping Ctrl held, then click Stop.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('macro_record_start_btn')));
      await tester.pumpAndSettle();

      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyC);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyC);
      await tester.pump();
      // While recording, remote scancodes MUST NOT leak!
      expect(bridge.mockKeys, isEmpty);

      await tester.tap(find.byKey(const Key('macro_record_stop_btn')));
      await tester.pumpAndSettle();
      // Ctrl was still held -> Stop auto-balanced Ctrl↑ so steps == 4.
      expect(find.text('已捕获 4 个按键事件'), findsOneWidget);

      // Clean up test keyboard state before naming/saving.
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pump();

      await tester.enterText(find.byKey(const Key('macro_name_field')), '一键复制');
      await tester.tap(find.byKey(const Key('macro_save_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.shortcutMacros.single.name, '一键复制');
      expect(bridge.state.shortcutMacros.single.steps.last.down, isFalse);

      // Replay saved macro -> emits balanced 4-step sequence to remote!
      final macroId = bridge.state.shortcutMacros.single.id;
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(Key('macro_replay_$macroId')));
      await tester.pumpAndSettle();
      expect(bridge.mockKeys.length, 4);
      expect(bridge.mockKeys.last.down, isFalse);
    },
  );

  testWidgets(
    'R2 PortForwardDrawer validates 1..65535 ports, toggles/deletes rules, isolates TextField focus, and fits 360x800',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_port_forward')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('port_forward_drawer')), findsOneWidget);
      expect(find.byKey(const Key('pf_empty_state')), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Invalid port 70000 shows validation error & focuses field (releasing remote input).
      final beforeRelease = bridge.mockReleaseAllCount;
      bridge.clearMockInputLogs();
      await tester.enterText(
        find.byKey(const Key('pf_local_port_field')),
        '70000',
      );
      await tester.enterText(
        find.byKey(const Key('pf_remote_port_field')),
        '80',
      );
      await tester.tap(find.byKey(const Key('pf_add_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('pf_validation_error')), findsOneWidget);
      expect(bridge.mockReleaseAllCount, greaterThan(beforeRelease));

      // While TextField in drawer is focused, pressing 'A' must NOT leak to remote.
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys, isEmpty);

      // Valid rule 8080 -> 127.0.0.1:3000.
      await tester.enterText(find.byKey(const Key('pf_name_field')), '调试服务');
      await tester.enterText(
        find.byKey(const Key('pf_local_port_field')),
        '8080',
      );
      await tester.enterText(
        find.byKey(const Key('pf_remote_port_field')),
        '3000',
      );
      await tester.tap(find.byKey(const Key('pf_add_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.portForwards.length, 1);
      final rule = bridge.state.portForwards.first;
      expect(rule.boundPort, 8080);
      expect(find.text('调试服务'), findsOneWidget);
      expect(find.text('状态: 监听中'), findsOneWidget);

      // Toggle off then delete.
      await tester.tap(find.byKey(Key('pf_toggle_${rule.id}')));
      await tester.pumpAndSettle();
      expect(bridge.state.portForwards.first.enabled, isFalse);
      await tester.tap(find.byKey(Key('pf_delete_${rule.id}')));
      await tester.pumpAndSettle();
      expect(bridge.state.portForwards, isEmpty);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'R1 Settings > General configures default stream & gamepad preferences at 360x800 without overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.text('设置'));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('settings_stream_prefs_card')),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);

      await tester.ensureVisible(find.text('YUV 4:4:4 真彩无损'));
      await tester.tap(find.text('YUV 4:4:4 真彩无损'));
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.text('120 Hz'));
      await tester.tap(find.text('120 Hz'));
      await tester.pumpAndSettle();

      await tester.ensureVisible(
        find.byKey(const Key('settings_default_gamepad_switch')),
      );
      await tester.tap(
        find.byKey(const Key('settings_default_gamepad_switch')),
      );
      await tester.pumpAndSettle();

      expect(bridge.defaultColorMode, YqColorMode.yuv444);
      expect(bridge.defaultTargetFps, 120);
      expect(bridge.defaultGamepadAutoEnable, isTrue);

      // Connecting uses the configured default preferences.
      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpAndSettle();
      expect(bridge.state.session.colorMode, YqColorMode.yuv444);
      expect(bridge.state.session.targetFps, 120);
      expect(bridge.state.session.gamepadEnabled, isTrue);
    },
  );

  testWidgets(
    'Closing focused PortForwardDrawer or KeymapOverlay EditMode via HUD toggle restores canvas keyboard forwarding',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. Open PortForwardDrawer, focus its TextField, then close via HUD toggle button.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_port_forward')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('pf_local_port_field')));
      await tester.pumpAndSettle();

      // Typing while focused must not leak to remote.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys, isEmpty);

      // Close PortForwardDrawer via HUD toggle button -> canvas focus & keyboard forwarding restored!
      await tester.tap(find.byKey(const Key('hud_action_port_forward')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('port_forward_drawer')), findsNothing);

      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && k.down), isTrue);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && !k.down), isTrue);

      // 2. Enter KeymapOverlay EditMode, then close via HUD toggle -> keyboard forwarding restored!
      await tester.tap(find.byKey(const Key('hud_action_keymap')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('keymap_edit_mode_btn')));
      await tester.pumpAndSettle();

      // Re-open HUD and toggle Keymap off.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_keymap')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('keymap_overlay')), findsNothing);

      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyB);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyB);
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x30 && k.down), isTrue);
    },
  );

  testWidgets(
    'HUD semantic category filter pills (all/common/av/input/ops) switch sections cleanly with zero overflow at 360x800 and 1280x760',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final panelFinder = find.byKey(const Key('hud_control_center'));
      expect(panelFinder, findsOneWidget);
      final narrowRect = tester.getRect(panelFinder);
      expect(narrowRect.left, greaterThanOrEqualTo(0.0));
      expect(narrowRect.top, greaterThanOrEqualTo(0.0));
      expect(narrowRect.right, lessThanOrEqualTo(360.0));
      expect(narrowRect.bottom, lessThanOrEqualTo(800.0));

      // Default "全部" (hud_tab_all) renders all 4 semantic sections & all 17 action keys.
      expect(find.byKey(const Key('hud_tab_all')), findsOneWidget);
      expect(find.byKey(const Key('hud_tab_common')), findsOneWidget);
      expect(find.byKey(const Key('hud_tab_av')), findsOneWidget);
      expect(find.byKey(const Key('hud_tab_input')), findsOneWidget);
      expect(find.byKey(const Key('hud_tab_ops')), findsOneWidget);
      expect(find.text('音画设置'), findsOneWidget);
      expect(find.text('常用快捷'), findsOneWidget);
      expect(find.text('键鼠与外设'), findsOneWidget);
      expect(find.text('运维工具'), findsOneWidget);
      expect(find.byKey(const Key('hud_action_audio')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_remote_mute')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_files')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_game_mouse')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_wol')), findsOneWidget);

      // Focus "常用" (hud_tab_common).
      await tester.tap(find.byKey(const Key('hud_tab_common')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('hud_action_files')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_privacy')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_clipboard')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_send_text')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_audio')), findsNothing);
      expect(find.byKey(const Key('hud_action_game_mouse')), findsNothing);
      expect(find.byKey(const Key('hud_action_wol')), findsNothing);

      // Focus "运维" (hud_tab_ops).
      await tester.tap(find.byKey(const Key('hud_tab_ops')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('hud_action_terminal')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_port_forward')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_wol')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_files')), findsNothing);
      expect(find.byKey(const Key('hud_action_audio')), findsNothing);
      expect(find.byKey(const Key('hud_action_keymap')), findsNothing);

      // Focus "音画" (hud_tab_av) & "外设" (hud_tab_input).
      await tester.tap(find.byKey(const Key('hud_tab_av')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('hud_quality_switcher')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_audio')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_remote_mute')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_files')), findsNothing);

      await tester.tap(find.byKey(const Key('hud_tab_input')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('hud_action_shortcuts')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_macro')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_wol')), findsNothing);

      // Restore "全部" (hud_tab_all) and verify both 360x800 and 1280x760.
      await tester.tap(find.byKey(const Key('hud_tab_all')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('hud_action_audio')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_files')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_macro')), findsOneWidget);
      expect(find.byKey(const Key('hud_action_wol')), findsOneWidget);

      tester.view.physicalSize = const Size(1280, 760);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      final wideRect = tester.getRect(panelFinder);
      expect(wideRect.left, greaterThanOrEqualTo(0.0));
      expect(wideRect.top, greaterThanOrEqualTo(0.0));
      expect(wideRect.right, lessThanOrEqualTo(1280.0));
      expect(wideRect.bottom, lessThanOrEqualTo(760.0));
    },
  );
}
