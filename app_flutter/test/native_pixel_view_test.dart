import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/stream_viewport_controls.dart';
import 'package:yqdesk_flutter/src/widgets/touch_trackpad_layer.dart';
import 'package:yqdesk_flutter/src/widgets/viewport_minimap.dart';

import 'support/desktop_texture.dart';

YqFfiBridge _bridge({
  int width = 3840,
  int height = 2160,
  YqQualityTier tier = YqQualityTier.hd,
}) {
  final bridge = YqFfiBridge.mock(
    initialState: YqState(
      deviceId: '123456789',
      deviceName: 'Local',
      session: YqSessionState(
        phase: YqSessionPhase.connected,
        peerLabel: 'Remote',
        frameSeq: 1,
        width: width,
        height: height,
        qualityTier: tier,
        qualitySupported: true,
      ),
    ),
  );
  addTearDown(bridge.dispose);
  return bridge;
}

void _size(WidgetTester tester, Size physical, double dpr) {
  tester.view.physicalSize = physical;
  tester.view.devicePixelRatio = dpr;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

Future<void> _selectNative(WidgetTester tester, {bool narrow = false}) async {
  await tester.tap(
    find.byKey(Key(narrow ? 'hud_floating_ball' : 'session_controls')),
  );
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(Key(narrow ? 'hud_tab_av' : 'hud_menu_window')));
  await tester.pumpAndSettle();
  final native = find.byKey(const Key('hud_zoom_native'));
  await tester.ensureVisible(native);
  await tester.tap(native);
  await tester.pumpAndSettle();
  await tester.tap(
    find.byKey(Key(narrow ? 'hud_collapse_button' : 'session_controls')),
  );
  await tester.pumpAndSettle();
}

void main() {
  setUp(mockDesktopTexture);
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  final mapToggle = find.byKey(const Key('stream_minimap_toggle'));
  final map = find.byKey(const Key('stream_minimap'));
  test('minimap reaches corners and center to within one decoded pixel', () {
    for (final dpr in [1.0, 1.25, 1.5, 2.0]) {
      for (final source in const [
        Size(3840, 2160),
        Size(5120, 720),
        Size(1080, 3840),
      ]) {
        final canvas = const Size(1601, 901) / dpr;
        for (final native in [true, false]) {
          ViewportRegion region(Offset pan) => ViewportRegion(
            canvas,
            streamVideoLayout(
              canvas: canvas,
              source: source,
              devicePixelRatio: dpr,
              scale: native ? 1 : 2,
              pan: pan,
              sharpText: true,
              nativePixels: native,
            ).rect,
          );
          final start = region(Offset.zero);
          expect(start.overflow, isTrue);
          for (final target in const [
            Offset.zero,
            Offset(1, 0),
            Offset(1, 1),
            Offset(0, 1),
            Offset(0.5, 0.5),
          ]) {
            final moved = region(start.panTo(target));
            final rect = moved.visible;
            final point = Offset(
              rect.left + rect.width * target.dx,
              rect.top + rect.height * target.dy,
            );
            expect(
              (point.dx - target.dx).abs() * source.width,
              lessThanOrEqualTo(1),
            );
            expect(
              (point.dy - target.dy).abs() * source.height,
              lessThanOrEqualTo(1),
            );
            if (!moved.horizontal) expect(moved.video.left, start.video.left);
            if (!moved.vertical) expect(moved.video.top, start.video.top);
          }
        }
      }
    }
  });
  Rect video(WidgetTester tester) => tester
      .widget<YqTouchTrackpadLayer>(find.byType(YqTouchTrackpadLayer))
      .videoRect;

  testWidgets(
    'native navigation uses local drag, keys and cancellation without sending input',
    (tester) async {
      _size(tester, const Size(1440, 900), 1);
      final bridge = _bridge();
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(mapToggle, findsNothing);
      await _selectNative(tester);
      await tester.tap(mapToggle);
      await tester.pumpAndSettle();
      final outline = tester.getRect(map);
      final original = video(tester);
      final canvas = tester.getSize(find.byType(YqTouchTrackpadLayer));
      expect(outline.width / outline.height, closeTo(16 / 9, 1e-6));
      bridge.clearMockInputLogs();
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      await tester.pump();
      expect(video(tester).left, lessThan(original.left));
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      await tester.pump();
      expect(video(tester), original);
      final grab = outline.center + const Offset(11, -8);
      final drag = await tester.startGesture(
        grab,
        kind: ui.PointerDeviceKind.mouse,
      );
      await tester.pump();
      expect(video(tester), original);
      await drag.moveBy(Offset(outline.width / 10, outline.height / 10));
      await tester.pump();
      expect(video(tester).left, closeTo(original.left - 384, 1));
      expect(video(tester).top, closeTo(original.top - 216, 1));
      await drag.moveTo(const Offset(30, 80));
      await tester.pump();
      expect(video(tester).topLeft, Offset.zero);
      await tester.sendEventToBinding(
        const PointerScrollEvent(
          position: Offset(30, 80),
          scrollDelta: Offset(0, 30),
        ),
      );
      await tester.tapAt(const Offset(320, 360), pointer: 55);
      await tester.pump();
      expect(bridge.mockWheels, isEmpty);
      expect(bridge.mockMouseButtons, isEmpty);
      await drag.cancel();
      await tester.pump();
      await tester.tapAt(outline.bottomRight - const Offset(1, 1));
      await tester.pump();
      expect(video(tester).bottomRight, canvas.bottomRight(Offset.zero));
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      await tester.pump();
      expect(video(tester).right, greaterThan(canvas.width));
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(map, findsNothing);
      expect(bridge.mockMouseMoves, isEmpty);
      expect(bridge.mockMouseButtons, isEmpty);
      expect(bridge.mockMouseRels, isEmpty);
      expect(bridge.mockWheels, isEmpty);
      expect(bridge.mockKeys, isEmpty);
      expect(bridge.mockDispatchedCommands, isEmpty);
    },
    variant: windows,
  );

  testWidgets(
    'letterboxed native navigation locks the fitted axis and disappears when it fits',
    (tester) async {
      _size(tester, const Size(1920, 1200), 1.5);
      final bridge = _bridge(width: 5120, height: 720);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await _selectNative(tester);
      await tester.tap(mapToggle);
      await tester.pumpAndSettle();
      final original = video(tester);
      final outline = tester.getRect(map);
      await tester.tapAt(outline.topLeft + const Offset(2, 2));
      await tester.pump();
      expect(video(tester).left, 0);
      expect(video(tester).top, original.top);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
      await tester.pump();
      expect(video(tester).top, original.top);
      tester.view.physicalSize = const Size(5400, 1200);
      await tester.pumpAndSettle();
      expect(map, findsNothing);
      expect(mapToggle, findsNothing);
      tester.view.physicalSize = const Size(1920, 1200);
      await tester.pumpAndSettle();
      expect(mapToggle, findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(relativeMouse: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(mapToggle, findsNothing);
    },
    variant: windows,
  );
  test(
    '1:1 snaps to real pixels, respects fractional DPI and clamps each axis',
    () {
      for (final dpr in [1.0, 1.25, 1.5, 2.0]) {
        for (final sign in [-1.0, 1.0]) {
          final layout = streamVideoLayout(
            canvas: const Size(1601, 901) / dpr,
            source: const Size(3840, 720),
            devicePixelRatio: dpr,
            scale: 1,
            pan: Offset(9999 * sign, 9999 * sign),
            sharpText: true,
            nativePixels: true,
          );
          expect(layout.rect.left * dpr, closeTo(sign == 1 ? 0 : -2239, 1e-7));
          expect(layout.rect.top * dpr, closeTo(91, 1e-7));
          expect(layout.rect.width * dpr, closeTo(3840, 1e-7));
          expect(layout.rect.height * dpr, closeTo(720, 1e-7));
          expect(layout.filter, FilterQuality.none);
        }
      }
    },
  );

  testWidgets(
    'rasterized single-pixel strokes survive the odd-width letterbox',
    (tester) async {
      // Synthetic black and white stems isolate resampling from codec losses.
      // A 23px canvas centres the 20px source at x=1.5px before pixel snapping.
      await tester.runAsync(() async {
        const source = Size(20, 11);
        final glyph = ui.PictureRecorder();
        final canvas = ui.Canvas(glyph)..drawColor(Colors.white, BlendMode.src);
        final ink = ui.Paint()..color = Colors.black;
        for (int x = 0; x < 20; x += 2) {
          canvas.drawRect(Rect.fromLTWH(x.toDouble(), 0, 1, 11), ink);
        }
        final stems = glyph.endRecording();
        final image = await stems.toImage(20, 11);
        stems.dispose();

        Future<int> grayPixels(double dpr, bool sharp) async {
          final layout = streamVideoLayout(
            canvas: const Size(23, 11) / dpr,
            source: source,
            devicePixelRatio: dpr,
            scale: 1,
            pan: Offset.zero,
            sharpText: sharp,
            nativePixels: false,
          );
          final picture = ui.PictureRecorder();
          ui.Canvas(picture)
            ..scale(dpr)
            ..drawImageRect(
              image,
              Offset.zero & source,
              layout.rect,
              ui.Paint()..filterQuality = layout.filter,
            );
          final drawing = picture.endRecording();
          final output = await drawing.toImage(23, 11);
          final pixels = (await output.toByteData())!;
          drawing.dispose();
          output.dispose();
          var gray = 0;
          var black = 0;
          for (var y = 0; y < 11; y++) {
            for (var x = 2; x < 21; x++) {
              final red = pixels.getUint8((y * 23 + x) * 4);
              if (red != 0 && red != 255) gray++;
              if (red == 0) black++;
            }
          }
          if (sharp) expect(black, 110);
          return gray;
        }

        try {
          for (final dpr in [1.0, 1.25, 1.5, 2.0]) {
            final before = await grayPixels(dpr, false);
            final after = await grayPixels(dpr, true);
            // The old fitted origin was half a physical pixel off-grid.
            expect(before, 19 * 11, reason: 'DPR $dpr');
            expect(after, 0, reason: 'DPR $dpr');
          }
        } finally {
          image.dispose();
        }
      });
    },
  );

  testWidgets(
    '4K HD fits first, pans at native pixels, maps clicks, resets to fit',
    (tester) async {
      _size(tester, const Size(1600, 1000), 1.25);
      final bridge = _bridge();
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      final texture = find.byType(Texture);
      Rect video() => tester
          .widget<YqTouchTrackpadLayer>(find.byType(YqTouchTrackpadLayer))
          .videoRect;
      final fitted = video();
      final canvas = tester.getRect(find.byType(YqTouchTrackpadLayer));
      expect(canvas, const Rect.fromLTWH(0, 48, 1280, 752));
      expect(fitted, const Rect.fromLTWH(0, 16, 1280, 720));
      expect(
        tester.widget<Texture>(texture).filterQuality,
        FilterQuality.medium,
      );
      await _selectNative(tester);
      expect(tester.widget<Texture>(texture).filterQuality, FilterQuality.none);
      expect(video().size, const Size(3072, 1728));
      expect(video().center, canvas.size.center(Offset.zero));
      expect(tester.getRect(texture), video().shift(canvas.topLeft));

      for (final direction in ['right', 'down']) {
        await tester.tap(find.byKey(Key('stream_pan_${direction}_btn')));
        await tester.pumpAndSettle();
      }
      final shifted = video();
      expect(shifted.center, Offset.zero);
      expect(tester.getRect(texture), shifted.shift(canvas.topLeft));
      final mouse = await tester.createGesture(
        kind: ui.PointerDeviceKind.mouse,
      );
      const point = Offset(400, 320);
      await mouse.addPointer(location: point);
      await mouse.down(point);
      await mouse.up();
      await mouse.removePointer();
      expect(bridge.mockMouseButtons, hasLength(2));
      final click = bridge.mockMouseButtons.first;
      expect(
        click.nx,
        closeTo((point.dx - shifted.left) / shifted.width, 1e-6),
      );
      expect(
        click.ny,
        closeTo((point.dy - canvas.top - shifted.top) / shifted.height, 1e-6),
      );

      tester.view.devicePixelRatio = 1.5;
      await tester.pumpAndSettle();
      expect(video().size, const Size(2560, 1440));
      expect(
        tester.getRect(texture).left * 1.5,
        closeTo((video().left * 1.5).round(), 1e-6),
      );
      await tester.tap(find.byKey(const Key('stream_zoom_reset_btn')));
      await tester.pumpAndSettle();
      expect(video().width, closeTo(1600 / 1.5, 1e-6));
      expect(find.byKey(const Key('stream_zoom_pill')), findsNothing);
    },
    variant: windows,
  );

  testWidgets(
    'narrow desktop can inspect 1:1 and a display change returns to fit',
    (tester) async {
      _size(tester, const Size(450, 1000), 1.25);
      final bridge = _bridge();
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await _selectNative(tester, narrow: true);
      await tester.tap(mapToggle);
      await tester.pumpAndSettle();
      expect(map, findsOneWidget);
      expect(tester.getSize(find.byType(Texture)), const Size(3072, 1728));
      expect(find.byKey(const Key('stream_pan_up_btn')), findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            width: 1280,
            height: 720,
            displays: const [
              YqDisplayInfo(
                rawId: 1,
                name: 'Second',
                width: 1280,
                height: 720,
                primary: false,
                active: true,
              ),
            ],
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.getSize(find.byType(Texture)), const Size(360, 202.5));
      expect(map, findsNothing);
      expect(find.byKey(const Key('stream_zoom_pill')), findsNothing);
      expect(tester.takeException(), isNull);
    },
    variant: windows,
  );

  testWidgets(
    'smaller original frame stays centred and ignores clicks on padding',
    (tester) async {
      _size(tester, const Size(1921, 1201), 1.5);
      final bridge = _bridge(
        width: 1280,
        height: 720,
        tier: YqQualityTier.original,
      );
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      await _selectNative(tester);
      final shown = tester.getRect(find.byType(Texture));
      expect(shown.left * 1.5, closeTo(321, .0001));
      // 72 physical pixels for the bar, then half of 1129 - 720, snapped.
      expect(shown.top * 1.5, closeTo(277, .0001));
      expect(find.byKey(const Key('stream_pan_left_btn')), findsNothing);
      final mouse = await tester.createGesture(
        kind: ui.PointerDeviceKind.mouse,
      );
      await mouse.addPointer(location: const Offset(120, 250));
      await mouse.down(const Offset(120, 250));
      await mouse.up();
      await mouse.removePointer();
      expect(bridge.mockMouseButtons, isEmpty);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            qualityTier: YqQualityTier.smooth,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('stream_zoom_pill')), findsNothing);
      expect(
        tester.widget<Texture>(find.byType(Texture)).filterQuality,
        FilterQuality.medium,
      );
    },
    variant: windows,
  );
}
