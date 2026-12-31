import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/stream_viewport_controls.dart';

import 'support/desktop_texture.dart';

YqState _connectedState({
  YqQualityTier qualityTier = YqQualityTier.hd,
  List<YqDisplayInfo> displays = const [
    YqDisplayInfo(
      rawId: '0',
      name: '主屏 4K',
      width: 1920,
      height: 1080,
      primary: true,
      active: true,
    ),
    YqDisplayInfo(
      rawId: '1',
      name: '副屏',
      width: 1920,
      height: 1080,
      primary: false,
      active: false,
    ),
  ],
}) {
  return YqState(
    deviceName: 'YQ-WORKSTATION',
    deviceId: '482910635',
    session: YqSessionState(
      phase: YqSessionPhase.connected,
      frameSeq: 1,
      peerLabel: '工作站 (619 204 831)',
      signal: YqSignalLevel.good,
      width: 1920,
      height: 1080,
      fps: 60,
      rttMs: 11,
      bitrateKbps: 6800,
      qualityTier: qualityTier,
      qualitySupported: true,
      fileSupported: true,
      clipboardOn: true,
      displays: displays,
    ),
  );
}

void main() {
  setUp(mockDesktopTexture);
  test('computeZoomedVideoRect maps 200% zoom and clamps pan accurately', () {
    const base = Rect.fromLTWH(0, 100, 1280, 720);
    expect(computeZoomedVideoRect(base, 1.0, const Offset(50, 50)), base);

    final zoomed = computeZoomedVideoRect(base, 2.0, Offset.zero);
    expect(zoomed.width, closeTo(2560, 0.01));
    expect(zoomed.height, closeTo(1440, 0.01));
    expect(zoomed.center, base.center);

    // Clicking canvas center maps to normalized (0.5, 0.5).
    final nxCenter = (base.center.dx - zoomed.left) / zoomed.width;
    final nyCenter = (base.center.dy - zoomed.top) / zoomed.height;
    expect(nxCenter, closeTo(0.5, 0.0001));
    expect(nyCenter, closeTo(0.5, 0.0001));

    // Clicking left edge of baseRect at 200% zoom maps to normalized x = 0.25.
    final nxLeft = (base.left - zoomed.left) / zoomed.width;
    expect(nxLeft, closeTo(0.25, 0.0001));

    // Excessive pan is clamped so video edge never separates from canvas edge.
    final clamped = clampViewportPan(const Offset(9999, -9999), base, 2.0);
    expect(clamped.dx, closeTo(640, 0.01));
    expect(clamped.dy, closeTo(-360, 0.01));
  });

  testWidgets(
    'Desktop HUD toggles borderless, 200% zoom pill, and 3-target file drop mode',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      const channel = MethodChannel('com.yqdesk/video_texture');
      final borderlessCalls = <bool>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'setBorderless') {
              final enabled = call.arguments == true;
              borderlessCalls.add(enabled);
              return enabled;
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      });

      final bridge = YqFfiBridge.mock(initialState: _connectedState());
      addTearDown(bridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Open HUD panel from magnetic floating ball.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();

      // Toggle borderless mode.
      expect(find.byKey(const Key('hud_borderless_button')), findsOneWidget);
      await tester.tap(find.byKey(const Key('hud_borderless_button')));
      await tester.pumpAndSettle();
      expect(borderlessCalls, [true]);

      // Select 200% viewport zoom -> floating zoom pill appears.
      expect(find.byKey(const Key('hud_zoom_row')), findsOneWidget);
      await tester.tap(find.byKey(const Key('hud_zoom_200')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('stream_zoom_pill')), findsOneWidget);
      expect(find.text('200%'), findsWidgets);

      // Reset zoom back to 100% via floating zoom pill.
      await tester.tap(find.byKey(const Key('stream_zoom_reset_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('stream_zoom_pill')), findsNothing);

      // Switch drop target to Downloads -> dropped file omits mountClipboard.
      await tester.ensureVisible(
        find.byKey(const Key('drop_target_downloads_chip')),
      );
      await tester.tap(find.byKey(const Key('drop_target_downloads_chip')));
      await tester.pumpAndSettle();

      bridge.videoTexture.emitDroppedFilesForTest([r'C:\tmp\demo.pdf']);
      await tester.pumpAndSettle();
      final sendCmd = bridge.mockDispatchedCommands.lastWhere(
        (m) => m['op'] == 'file_send',
      );
      expect(sendCmd['mountClipboard'], isNull);

      // Switch back to Clipboard -> dropped file mounts remote clipboard.
      await tester.tap(find.byKey(const Key('drop_target_clipboard_chip')));
      await tester.pumpAndSettle();
      bridge.videoTexture.emitDroppedFilesForTest([r'C:\tmp\demo2.pdf']);
      await tester.pumpAndSettle();
      final clipCmd = bridge.mockDispatchedCommands.lastWhere(
        (m) => m['op'] == 'file_send',
      );
      expect(clipCmd['mountClipboard'], isTrue);
    },
  );

  testWidgets(
    'Mobile portrait Snug workspace renders cleanly at 390x844 and 360x800 with zero overflow',
    (tester) async {
      for (final viewport in const [Size(390, 844), Size(360, 800)]) {
        tester.view.physicalSize = viewport;
        tester.view.devicePixelRatio = 1.0;

        final bridge = YqFfiBridge.mock(initialState: _connectedState());
        await tester.pumpWidget(YqDeskApp(bridge: bridge));
        await tester.pumpAndSettle();

        expect(find.byKey(const Key('stream_hud')), findsOneWidget);
        expect(find.byKey(const Key('snug_top_capsule')), findsOneWidget);
        expect(find.byKey(const Key('snug_stream_mode_pill')), findsOneWidget);
        expect(find.byKey(const Key('snug_bottom_thumb_dock')), findsOneWidget);
        expect(find.byKey(const Key('narrow_touch_mode_btn')), findsOneWidget);
        expect(find.byKey(const Key('snug_zoom_btn')), findsOneWidget);
        expect(find.byKey(const Key('narrow_ime_btn')), findsOneWidget);
        expect(find.byKey(const Key('narrow_keybar_btn')), findsOneWidget);
        expect(find.byKey(const Key('snug_right_click_btn')), findsOneWidget);

        // 1-tap toggle Maxxing <-> Data Saver dispatches set_quality_tier.
        await tester.tap(find.byKey(const Key('snug_stream_mode_pill')));
        await tester.pumpAndSettle();
        expect(
          bridge.mockDispatchedCommands.any(
            (m) => m['op'] == 'set_quality_tier' && m['tier'] == 'smooth',
          ),
          isTrue,
        );

        // 1-tap zoom cycles 100% -> 150% and shows zoom pill.
        await tester.tap(find.byKey(const Key('snug_zoom_btn')));
        await tester.pumpAndSettle();
        expect(find.byKey(const Key('stream_zoom_pill')), findsOneWidget);

        // 1-tap right-click sends button 2 down+up.
        await tester.tap(find.byKey(const Key('snug_right_click_btn')));
        await tester.pump();
        expect(
          bridge.mockMouseButtons.where((e) => e.button == 2).length,
          greaterThanOrEqualTo(2),
        );

        expect(tester.takeException(), isNull);
        bridge.dispose();
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pumpAndSettle();
      }
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    },
  );
}
