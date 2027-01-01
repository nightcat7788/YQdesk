import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';
import 'package:yqdesk_flutter/src/widgets/connect_transition_overlay.dart';
import 'package:yqdesk_flutter/src/widgets/motion_primitives.dart';

import 'support/desktop_texture.dart';

bool _isForbiddenPurpleOrIndigo(Color color) {
  if (color.a == 0) return false;
  final hsl = HSLColor.fromColor(color);
  return hsl.saturation > 0.20 && hsl.hue >= 246.0 && hsl.hue <= 322.0;
}

void main() {
  setUp(mockDesktopTexture);
  testWidgets(
    'Motion primitives: YqWaterfallItem staggers entrance & respects disableAnimations, YqSpringPressable rebounds, and YqRadarRipple converges in pumpAndSettle()',
    (WidgetTester tester) async {
      expect(isFlutterTestEnvironment, isTrue);

      var tappedCount = 0;
      await tester.pumpWidget(
        MaterialApp(
          theme: YqTheme.dark(),
          home: Scaffold(
            body: Column(
              children: [
                const YqWaterfallItem(
                  key: Key('wf_item_0'),
                  index: 0,
                  child: SizedBox(
                    width: 120,
                    height: 40,
                    child: Text('Card 0'),
                  ),
                ),
                const YqWaterfallItem(
                  key: Key('wf_item_4'),
                  index: 4,
                  child: SizedBox(
                    width: 120,
                    height: 40,
                    child: Text('Card 4'),
                  ),
                ),
                YqSpringPressable(
                  key: const Key('spring_btn'),
                  onTap: () => tappedCount++,
                  child: const SizedBox(
                    width: 120,
                    height: 40,
                    child: Center(child: Text('Press Me')),
                  ),
                ),
                const YqRadarRipple(
                  key: Key('standalone_radar'),
                  color: Color(0xFF8EAFDA),
                  stagePulseToken: 1,
                  child: YqBrandMark(size: 36),
                ),
              ],
            ),
          ),
        ),
      );

      // At t = 20ms, index 4 (delay 180ms) is still waiting at opacity 0.0,
      // while index 0 (delay 0ms) is already animating in.
      await tester.pump(const Duration(milliseconds: 20));
      final item4Opacity = tester.widget<Opacity>(
        find.descendant(
          of: find.byKey(const Key('wf_item_4')),
          matching: find.byType(Opacity),
        ),
      );
      expect(item4Opacity.opacity, equals(0.0));

      // Press down on YqSpringPressable -> compresses scale to 0.95.
      final pressCenter = tester.getCenter(find.byKey(const Key('spring_btn')));
      final gesture = await tester.startGesture(pressCenter);
      await tester.pump(const Duration(milliseconds: 120));
      final pressedScale = tester.widget<AnimatedScale>(
        find.descendant(
          of: find.byKey(const Key('spring_btn')),
          matching: find.byType(AnimatedScale),
        ),
      );
      expect(pressedScale.scale, closeTo(0.95, 0.001));

      await gesture.up();
      // pumpAndSettle() MUST converge cleanly (< 900ms) even with YqRadarRipple mounted!
      final frames = await tester.pumpAndSettle();
      expect(frames, lessThan(30));
      expect(tappedCount, 1);
      expect(tester.takeException(), isNull);

      // Verify MediaQuery(disableAnimations: true) renders YqWaterfallItem statically without Opacity wrapper.
      await tester.pumpWidget(
        MaterialApp(
          theme: YqTheme.light(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context).copyWith(disableAnimations: true),
            child: child!,
          ),
          home: const Scaffold(
            body: YqWaterfallItem(
              key: Key('wf_disabled'),
              index: 5,
              child: Text('Static Waterfall'),
            ),
          ),
        ),
      );
      expect(
        find.descendant(
          of: find.byKey(const Key('wf_disabled')),
          matching: find.byType(Opacity),
        ),
        findsNothing,
      );
    },
  );

  testWidgets(
    'Connection radar follows reported paths in both themes and cancels on Escape',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      for (final theme in [YqTheme.light(), YqTheme.dark()]) {
        var cancelCount = 0;

        Future<void> showOverlay(YqSessionState session, {bool? hint}) async {
          await tester.pumpWidget(
            MaterialApp(
              theme: theme,
              home: Scaffold(
                body: YqConnectTransitionOverlay(
                  session: session,
                  isLanOrGnbHint: hint,
                  onCancel: () => cancelCount++,
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
        }

        // Neither a peer name, a message nor telemetry proves the active path.
        const pending = YqSessionState(
          phase: YqSessionPhase.connecting,
          peerLabel: '内网工作站 (10.199.0.2)',
          notice: '正在尝试 GNB，等待对方确认授权…',
          hudTelemetry: 'LAN: 192.168.0.2',
          hudGnbUpgradeReady: true,
        );
        await showOverlay(pending);

        expect(
          find.byKey(const Key('connect_transition_overlay')),
          findsOneWidget,
        );
        expect(find.byType(BackdropFilter), findsOneWidget);
        expect(find.byKey(const Key('connect_radar_ripple')), findsOneWidget);
        expect(
          find.byKey(const Key('connect_stage_brand_mark')),
          findsOneWidget,
        );
        expect(find.text('正在确认线路'), findsOneWidget);
        expect(find.text(pending.notice), findsOneWidget);
        expect(find.text('GNB 跨网'), findsNothing);
        expect(find.text('已完成'), findsNothing);
        expect(find.text('硬解管线就绪'), findsNothing);

        final pendingRadar = tester.widget<YqRadarRipple>(
          find.byKey(const Key('connect_radar_ripple')),
        );
        expect(
          pendingRadar.color,
          theme.brightness == Brightness.dark
              ? YqTheme.primaryHover
              : YqTheme.primary,
        );
        if (theme.brightness == Brightness.dark) {
          final scrimBox = tester.widget<ColoredBox>(
            find.byKey(const Key('connect_transition_overlay')),
          );
          expect(scrimBox.color, YqPalette.dark.canvasBg.withAlpha(204));
        }

        // Inspect all Container/ColoredBox colors in overlay to verify 0 purple/indigo residue.
        for (final box in tester.widgetList<ColoredBox>(
          find.byType(ColoredBox),
        )) {
          expect(_isForbiddenPurpleOrIndigo(box.color), isFalse);
        }

        // Pressing Escape triggers onCancel immediately.
        await tester.sendKeyEvent(LogicalKeyboardKey.escape);
        await tester.pump();
        expect(cancelCount, 1);

        await showOverlay(pending, hint: true);
        expect(find.text('正在尝试内网连接'), findsOneWidget);
        expect(find.text('GNB 跨网'), findsNothing);
        await showOverlay(
          pending.copyWith(hudPathKind: 'public_relay'),
          hint: true,
        );
        expect(find.text('公共中继'), findsOneWidget);
        expect(find.text('正在尝试内网连接'), findsNothing);

        await showOverlay(pending.copyWith(hudPathKind: 'gnb'));
        expect(find.text('GNB 跨网'), findsOneWidget);
        final gnbRadar = tester.widget<YqRadarRipple>(
          find.byKey(const Key('connect_radar_ripple')),
        );
        expect(gnbRadar.color, YqTheme.emerald);
        expect(gnbRadar.stagePulseToken, isNot(pendingRadar.stagePulseToken));

        await showOverlay(
          pending.copyWith(
            phase: YqSessionPhase.reconnecting,
            notice: '链路波动，正在切换 GNB 隧道...',
          ),
        );
        expect(find.text('正在确认线路'), findsOneWidget);
        expect(find.text('GNB 跨网'), findsNothing);
        expect(find.textContaining('正在重连'), findsOneWidget);
        expect(
          tester.widget<YqRadarRipple>(find.byType(YqRadarRipple)).color,
          theme.brightness == Brightness.dark
              ? const Color(0xFFD1AB73)
              : YqPalette.light.warnFg,
        );
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.sendKeyEvent(LogicalKeyboardKey.escape);
        expect(cancelCount, 1);
      }
    },
  );

  testWidgets(
    'StreamHud snaps magnetically to nearest left/right safe edge, blooms from quadrant anchor, shows GNB/P2P/Relay & mono telemetry, and damps drawer slide',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'YQ-AMD (10.199.0.2)',
            hudPathKind: 'gnb',
            signal: YqSignalLevel.good,
            fps: 144,
            targetFps: 144,
            rttMs: 7,
            width: 1920,
            height: 1080,
            fileSupported: true,
            fileTransfer: YqFileTransferState(
              localPath: r'C:\Users\Demo\Desktop',
              remotePath: r'C:\Users\Remote\Desktop',
            ),
            terminalSupported: true,
            portForwardSupported: true,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      final ballFinder = find.byKey(const Key('hud_floating_ball'));
      expect(ballFinder, findsOneWidget);

      // 1. Drag floating ball toward left-middle (dx ~ 240 < 640) and release ->
      // magnetically snaps to left safe margin (12.0).
      await tester.drag(ballFinder, const Offset(-360, 140));
      await tester.pumpAndSettle();
      final snappedLeftRect = tester.getRect(ballFinder);
      expect(snappedLeftRect.left, closeTo(12.0, 0.5));

      // Expand from top-left quadrant -> bloom Transform.scale uses Alignment.topLeft.
      await tester.tap(ballFinder);
      await tester.pump(const Duration(milliseconds: 80));
      final leftBloom = tester.widget<Transform>(
        find.byKey(const Key('hud_control_center_bloom')),
      );
      expect(leftBloom.alignment, Alignment.topLeft);
      await tester.pumpAndSettle();

      // Verify the GNB link capsule and monospace FPS · RTT ms chip.
      expect(find.byKey(const Key('hud_top_link_capsule')), findsOneWidget);
      expect(find.text('GNB 跨网'), findsOneWidget);
      final telemetryFinder = find.byKey(const Key('hud_top_telemetry_chip'));
      expect(telemetryFinder, findsOneWidget);
      expect(find.text('144 FPS · 7 ms'), findsOneWidget);
      final telemetryText = tester.widget<Text>(
        find.descendant(of: telemetryFinder, matching: find.byType(Text)),
      );
      expect(
        telemetryText.style?.fontFeatures,
        contains(const FontFeature.tabularFigures()),
      );

      // Open and close File Transfer Drawer while HUD is on left -> damped SlideTransition + FadeTransition settles cleanly.
      await tester.tap(find.byKey(const Key('hud_action_files')));
      await tester.pump(const Duration(milliseconds: 80));
      expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      await tester.tap(find.byKey(const Key('hud_action_files')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('file_transfer_drawer')), findsNothing);

      // Collapse, drag toward bottom-right quadrant, and verify right-edge magnetic snap + bottomRight anchor.
      await tester.tap(find.byKey(const Key('hud_collapse_button')));
      await tester.pumpAndSettle();

      await tester.drag(ballFinder, const Offset(920, 520));
      await tester.pumpAndSettle();
      final snappedRightRect = tester.getRect(ballFinder);
      expect(snappedRightRect.right, closeTo(1280.0 - 12.0, 0.5));
      expect(snappedRightRect.left, greaterThan(1000.0));

      await tester.tap(ballFinder);
      await tester.pump(const Duration(milliseconds: 80));
      final rightBloom = tester.widget<Transform>(
        find.byKey(const Key('hud_control_center_bloom')),
      );
      expect(rightBloom.alignment, Alignment.bottomRight);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'AssistScreen & DevicesScreen waterfall entrance, 1.5s inline ✓ 已复制 feedback, and 360x800 / 1280x800 zero overflow (${themeMode.name})',
      (WidgetTester tester) async {
        String? clipboardValue;
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, (call) async {
              if (call.method == 'Clipboard.setData') {
                final args = call.arguments as Map<dynamic, dynamic>?;
                clipboardValue = args?['text']?.toString();
                return null;
              }
              if (call.method == 'Clipboard.getData') {
                return <String, dynamic>{'text': clipboardValue};
              }
              return null;
            });
        addTearDown(() {
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
              .setMockMethodCallHandler(SystemChannels.platform, null);
        });

        final base = YqFfiBridge.mock().state;
        final stateWithShare = base.copyWith(
          serverUrl: 'http://127.0.0.1:8710',
          share: YqShareLinkState(
            active: true,
            shareUrl: 'http://127.0.0.1:8710/s/ux_motion_demo',
            expiresUnixMs:
                DateTime.now().millisecondsSinceEpoch + 15 * 60 * 1000,
          ),
        );
        final bridge = YqFfiBridge.mock(initialState: stateWithShare);
        addTearDown(bridge.dispose);
        addTearDown(tester.view.reset);

        // 1. Desktop 1280x800 verification + inline 1.5s ✓ 已复制 feedback on ID / Code / Share URL.
        tester.view.physicalSize = const Size(1280, 800);
        tester.view.devicePixelRatio = 1.0;

        await tester.pumpWidget(
          YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Copy Device ID -> immediate inline ✓ 已复制 -> reverts after 1.5s.
        await tester.tap(find.byKey(const Key('copy_device_id_button')));
        await tester.pumpAndSettle();
        expect(clipboardValue, '482910635');
        expect(find.text('✓ 已复制'), findsOneWidget);

        await tester.pump(const Duration(milliseconds: 1600));
        await tester.pumpAndSettle();
        expect(find.text('✓ 已复制'), findsNothing);

        // Copy Verification Code -> immediate inline ✓ 已复制 -> reverts after 1.5s.
        await tester.tap(find.byKey(const Key('copy_device_code_button')));
        await tester.pumpAndSettle();
        expect(clipboardValue, bridge.state.deviceCode);
        expect(find.text('✓ 已复制'), findsOneWidget);

        await tester.pump(const Duration(milliseconds: 1600));
        await tester.pumpAndSettle();
        expect(find.text('✓ 已复制'), findsNothing);

        // Copy Share Link -> immediate inline ✓ 已复制 -> reverts after 1.5s.
        await tester.tap(find.byKey(const Key('assist_share_copy_btn')));
        await tester.pumpAndSettle();
        expect(clipboardValue, 'http://127.0.0.1:8710/s/ux_motion_demo');
        expect(find.text('✓ 已复制'), findsOneWidget);

        await tester.pump(const Duration(milliseconds: 1600));
        await tester.pumpAndSettle();
        expect(find.text('复制链接'), findsOneWidget);

        // Switch to DevicesScreen -> waterfall cards settle cleanly in Grid & List.
        await tester.tap(find.byKey(const Key('nav_item_devices')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.byKey(const Key('devices_list_view')), findsOneWidget);
        await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
        await tester.pumpAndSettle();
        expect(find.byKey(const Key('devices_grid_view')), findsOneWidget);

        // 2. Narrow 360x800 verification across AssistScreen, DevicesScreen, ConnectOverlay & StreamHud.
        tester.view.physicalSize = const Size(360, 800);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        await tester.tap(
          find.descendant(
            of: find.byKey(const Key('mobile_navigation_bar')),
            matching: find.text('远程协助'),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Connecting stage at 360x800.
        bridge.setMockState(
          bridge.state.copyWith(
            session: const YqSessionState(
              phase: YqSessionPhase.connecting,
              peerLabel: '内网渲染节点 (192.168.31.88)',
              hudPathKind: 'lan',
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.text('局域网直连'), findsOneWidget);

        // Connected StreamHud expanded at 360x800.
        bridge.setMockState(
          bridge.state.copyWith(
            session: const YqSessionState(
              phase: YqSessionPhase.connected,
              frameSeq: 1,
              peerLabel: '超长设备名称-内网渲染节点-01',
              signal: YqSignalLevel.good,
              fps: 60,
              rttMs: 14,
              hudRelay: true,
              readOnly: true,
              width: 1920,
              height: 1080,
            ),
          ),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const Key('hud_floating_ball')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        final hudRect = tester.getRect(
          find.byKey(const Key('hud_control_center')),
        );
        expect(hudRect.left, greaterThanOrEqualTo(0.0));
        expect(hudRect.top, greaterThanOrEqualTo(0.0));
        expect(hudRect.right, lessThanOrEqualTo(360.0));
        expect(hudRect.bottom, lessThanOrEqualTo(800.0));
      },
    );
  }

  testWidgets(
    'Headless files workbench focusing file_local_filter_input then switching to desktop clears _hudTextFocused and restores remote keyboard forwarding',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(
        target: '619204831',
        code: '',
        permission: 'control',
        headlessFiles: true,
      );

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. Focus file_local_filter_input inside headless full-screen file workbench.
      final filterFinder = find.byKey(const Key('file_local_filter_input'));
      expect(filterFinder, findsOneWidget);
      await tester.tap(filterFinder);
      await tester.pumpAndSettle();

      // While filter input is focused, typing must NOT leak to remote desktop.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys, isEmpty);

      // 2. Click headless_files_switch_desktop_btn without manually blurring the filter field.
      final switchBtn = find.byKey(
        const Key('headless_files_switch_desktop_btn'),
      );
      expect(switchBtn, findsOneWidget);
      await tester.tap(switchBtn);
      await tester.pumpAndSettle();
      expect(bridge.state.session.headlessFiles, isFalse);

      // 3. Canvas focus & keyboard scancode forwarding MUST be active immediately!
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && k.down), isTrue);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && !k.down), isTrue);
    },
  );
}
