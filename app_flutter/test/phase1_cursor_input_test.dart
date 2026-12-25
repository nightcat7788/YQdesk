import 'dart:ui' show AppExitResponse;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/touch_trackpad_layer.dart';

void main() {
  test(
    'YqSessionState supports cursorShape & remoteCursorLocked in fromJson, copyWith, ==, and hashCode',
    () {
      const defaults = YqSessionState();
      expect(defaults.cursorShape, 'default');
      expect(defaults.remoteCursorLocked, isFalse);

      final parsedA = YqSessionState.fromJson({
        'phase': 'connected',
        'peerLabel': 'Render-Node',
        'width': 1920,
        'height': 1080,
        'cursorShape': 'pointer',
        'remoteCursorLocked': true,
        'displays': [
          {
            'id': 0,
            'name': 'Main',
            'width': 1920,
            'height': 1080,
            'primary': true,
            'active': true,
          },
        ],
      });
      final parsedB = YqSessionState.fromJson({
        'phase': 'connected',
        'peerLabel': 'Render-Node',
        'width': 1920,
        'height': 1080,
        'cursorShape': 'pointer',
        'remoteCursorLocked': true,
        'displays': [
          {
            'id': 0,
            'name': 'Main',
            'width': 1920,
            'height': 1080,
            'primary': true,
            'active': true,
          },
        ],
      });

      expect(parsedA.cursorShape, 'pointer');
      expect(parsedA.remoteCursorLocked, isTrue);
      expect(parsedA, equals(parsedB));
      expect(parsedA.hashCode, equals(parsedB.hashCode));

      final updated = parsedA.copyWith(
        cursorShape: 'not_allowed',
        remoteCursorLocked: false,
      );
      expect(updated.cursorShape, 'not_allowed');
      expect(updated.remoteCursorLocked, isFalse);
      expect(updated == parsedA, isFalse);

      final fallback = YqSessionState.fromJson({
        'cursorShape': '  ',
      });
      expect(fallback.cursorShape, 'default');
      expect(fallback.remoteCursorLocked, isFalse);
    },
  );

  testWidgets(
    'YqTouchTrackpadLayer maps all 14 cursorShape names inside videoRect and restores basic cursor in black bars',
    (WidgetTester tester) async {
      const expectedMapping = <String, MouseCursor>{
        'default': SystemMouseCursors.basic,
        'text': SystemMouseCursors.text,
        'pointer': SystemMouseCursors.click,
        'wait': SystemMouseCursors.wait,
        'progress': SystemMouseCursors.progress,
        'crosshair': SystemMouseCursors.precise,
        'nwse': SystemMouseCursors.resizeUpLeftDownRight,
        'nesw': SystemMouseCursors.resizeUpRightDownLeft,
        'ew': SystemMouseCursors.resizeLeftRight,
        'ns': SystemMouseCursors.resizeUpDown,
        'move': SystemMouseCursors.move,
        'not_allowed': SystemMouseCursors.forbidden,
        'help': SystemMouseCursors.help,
        'hidden': SystemMouseCursors.none,
      };
      expect(expectedMapping.length, 14);

      for (final entry in expectedMapping.entries) {
        expect(
          YqTouchTrackpadLayer.mapCursorShape(entry.key),
          entry.value,
          reason: 'Direct cursor mapping mismatch for ${entry.key}',
        );
      }

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      var currentShape = 'default';
      var relativeMouse = false;
      late StateSetter hostSetState;

      // 16:9 video fitted inside 1280x800 leaves 40px letterbox bars top & bottom.
      const videoRect = Rect.fromLTWH(0, 40, 1280, 720);
      const canvasSize = Size(1280, 800);

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: StatefulBuilder(
              builder: (context, setState) {
                hostSetState = setState;
                return SizedBox(
                  width: canvasSize.width,
                  height: canvasSize.height,
                  child: YqTouchTrackpadLayer(
                    key: const Key('test_trackpad_layer'),
                    touchMode: YqTouchMode.pointer,
                    readOnly: false,
                    connected: true,
                    relativeMouse: relativeMouse,
                    cursorShape: currentShape,
                    videoRect: videoRect,
                    canvasSize: canvasSize,
                    onRequestCanvasFocus: () {},
                    onMouseMove: (_, _) {},
                    onMouseRel: (_, _) {},
                    onMouseButton: (_, _, _, _) {},
                    onWheel: (_, _, _, _) {},
                    onReleaseAll: () {},
                    child: const ColoredBox(color: Colors.black),
                  ),
                );
              },
            ),
          ),
        ),
      );

      MouseCursor readActiveCursor() {
        final region = tester.widget<MouseRegion>(
          find.descendant(
            of: find.byKey(const Key('test_trackpad_layer')),
            matching: find.byType(MouseRegion),
          ),
        );
        return region.cursor;
      }

      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      addTearDown(mouse.removePointer);

      // Hover inside videoRect -> verifies all 14 shapes map 1:1.
      await mouse.addPointer(location: const Offset(640, 400));
      await tester.pump();

      for (final entry in expectedMapping.entries) {
        hostSetState(() => currentShape = entry.key);
        await tester.pump();
        expect(
          readActiveCursor(),
          entry.value,
          reason: 'Mounted MouseRegion cursor mismatch for ${entry.key}',
        );
      }

      // Hover into top black bar while remote cursor is 'hidden' -> local cursor
      // must become visible SystemMouseCursors.basic so user can see window edges.
      await mouse.moveTo(const Offset(640, 15));
      await tester.pump();
      expect(readActiveCursor(), SystemMouseCursors.basic);

      // Move back into videoRect -> hides cursor again ('hidden' -> none).
      await mouse.moveTo(const Offset(640, 300));
      await tester.pump();
      expect(readActiveCursor(), SystemMouseCursors.none);

      // Relative mouse mode always hides cursor even when hovering over black bars.
      hostSetState(() {
        currentShape = 'pointer';
        relativeMouse = true;
      });
      await tester.pump();
      await mouse.moveTo(const Offset(640, 10));
      await tester.pump();
      expect(readActiveCursor(), SystemMouseCursors.none);
    },
  );

  testWidgets(
    'Black-bar region blocks PointerDown/Hover/Scroll misclicks while preserving focus and drag-out MouseUp release',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      var focusRequestCount = 0;
      final moves = <({double nx, double ny})>[];
      final buttons = <({int button, bool down, double nx, double ny})>[];
      final wheels = <({int dx120, int dy120, double nx, double ny})>[];

      const videoRect = Rect.fromLTWH(0, 40, 1280, 720);
      const canvasSize = Size(1280, 800);

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(
              width: canvasSize.width,
              height: canvasSize.height,
              child: YqTouchTrackpadLayer(
                touchMode: YqTouchMode.pointer,
                readOnly: false,
                connected: true,
                relativeMouse: false,
                cursorShape: 'default',
                videoRect: videoRect,
                canvasSize: canvasSize,
                onRequestCanvasFocus: () => focusRequestCount++,
                onMouseMove: (nx, ny) => moves.add((nx: nx, ny: ny)),
                onMouseRel: (_, _) {},
                onMouseButton: (btn, down, nx, ny) => buttons.add((
                  button: btn,
                  down: down,
                  nx: nx,
                  ny: ny,
                )),
                onWheel: (dx, dy, nx, ny) => wheels.add((
                  dx120: dx,
                  dy120: dy,
                  nx: nx,
                  ny: ny,
                )),
                onReleaseAll: () {},
                child: const ColoredBox(color: Colors.black),
              ),
            ),
          ),
        ),
      );

      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      addTearDown(mouse.removePointer);

      // 1. Hover in top black bar (y=16 < 40) -> no remote move.
      await mouse.addPointer(location: const Offset(640, 16));
      await mouse.moveTo(const Offset(700, 20));
      await tester.pump();
      expect(moves, isEmpty);

      // 2. Scroll wheel in top black bar -> no remote wheel.
      tester.binding.handlePointerEvent(
        const PointerScrollEvent(
          position: Offset(700, 20),
          scrollDelta: Offset(0, -40),
          kind: PointerDeviceKind.mouse,
        ),
      );
      await tester.pump();
      expect(wheels, isEmpty);

      // 3. Click and drag inside top black bar -> requests focus only, zero remote clicks.
      await mouse.down(const Offset(700, 20));
      await mouse.moveTo(const Offset(720, 25));
      await mouse.up();
      await tester.pump();
      expect(focusRequestCount, 1);
      expect(buttons, isEmpty);
      expect(moves, isEmpty);

      // 4. Move & click & wheel inside videoRect (640, 400 -> nx=0.5, ny=0.5) -> forwarded.
      await mouse.moveTo(const Offset(640, 400));
      await tester.pump();
      expect(moves, isNotEmpty);
      expect(moves.last.nx, closeTo(0.5, 1e-3));
      expect(moves.last.ny, closeTo(0.5, 1e-3));

      tester.binding.handlePointerEvent(
        const PointerScrollEvent(
          position: Offset(640, 400),
          scrollDelta: Offset(0, -40),
          kind: PointerDeviceKind.mouse,
        ),
      );
      await tester.pump();
      expect(wheels.length, 1);
      expect(wheels.single.dy120, 120);

      // 5. Press inside videoRect -> drag out into bottom black bar (y=790 > 760) -> release!
      // Move while held MUST clamp ny to 1.0, and MouseUp MUST fire to prevent stuck button!
      moves.clear();
      buttons.clear();

      await mouse.down(const Offset(640, 400));
      await tester.pump();
      expect(buttons.length, 1);
      expect(buttons.single.button, 1);
      expect(buttons.single.down, isTrue);

      await mouse.moveTo(const Offset(640, 790));
      await tester.pump();
      expect(moves, isNotEmpty);
      expect(moves.last.nx, closeTo(0.5, 1e-3));
      expect(moves.last.ny, closeTo(1.0, 1e-6));

      await mouse.up();
      await tester.pump();
      expect(buttons.length, 2);
      expect(buttons.last.button, 1);
      expect(buttons.last.down, isFalse);
      expect(buttons.last.nx, closeTo(0.5, 1e-3));
      expect(buttons.last.ny, closeTo(1.0, 1e-6));

      // 6. After button release, further hover inside bottom black bar does not emit moves.
      moves.clear();
      await mouse.moveTo(const Offset(680, 792));
      await tester.pump();
      expect(moves, isEmpty);
    },
  );

  testWidgets(
    'nativeRawMouseActive skips duplicate Dart delta onMouseRel when Win32 WM_INPUT is active and preserves fallback otherwise',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      // Part A: Default mock/test environment (no native runner channel -> MissingPluginException)
      // keeps nativeRawMouseActive == false so Dart delta -> onMouseRel fallback works.
      final fallbackBridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: 'FallbackHost',
            signal: YqSignalLevel.good,
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(fallbackBridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: fallbackBridge));
      await tester.pumpAndSettle();

      fallbackBridge.setRelativeMouse(true);
      await tester.pumpAndSettle();
      expect(fallbackBridge.state.session.relativeMouse, isTrue);
      expect(fallbackBridge.nativeRawMouseActive, isFalse);

      fallbackBridge.clearMockInputLogs();
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      addTearDown(mouse.removePointer);
      await mouse.addPointer(location: const Offset(500, 360));
      await mouse.moveTo(const Offset(535, 340));
      await tester.pump();

      expect(fallbackBridge.mockMouseRels, isNotEmpty);
      expect(fallbackBridge.mockMouseRels.last.dx, 35);
      expect(fallbackBridge.mockMouseRels.last.dy, -20);

      // Part B: Native Win32 runner responds true to setCursorLocked(true) ->
      // nativeRawMouseActive becomes true and Dart delta onMouseRel is skipped.
      const channel = MethodChannel('com.yqdesk/video_texture');
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'setCursorLocked') {
              final args = call.arguments;
              final locked =
                  args is Map ? args['locked'] == true : args == true;
              return locked;
            }
            if (call.method == 'ensureTexture') return null;
            return true;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      });

      final nativeSimBridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: 'Win32RawHost',
            signal: YqSignalLevel.good,
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(nativeSimBridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: nativeSimBridge));
      await tester.pumpAndSettle();

      nativeSimBridge.setRelativeMouse(true);
      await tester.pumpAndSettle();
      expect(nativeSimBridge.state.session.relativeMouse, isTrue);
      expect(nativeSimBridge.nativeRawMouseActive, isTrue);

      nativeSimBridge.clearMockInputLogs();
      await mouse.moveTo(const Offset(600, 380));
      await tester.pump();
      expect(nativeSimBridge.mockMouseRels, isEmpty);

      // Simulating native Win32 focus-loss unlock clears nativeRawMouseActive and relativeMouse.
      nativeSimBridge.videoTexture.emitCursorUnlockedForTest();
      await tester.pumpAndSettle();
      expect(nativeSimBridge.nativeRawMouseActive, isFalse);
      expect(nativeSimBridge.state.session.relativeMouse, isFalse);
    },
  );

  testWidgets(
    'StreamScreen shows one-time hint toast on remoteCursorLocked false->true and releases input/lock on exit request',
    (WidgetTester tester) async {
      const channel = MethodChannel('com.yqdesk/video_texture');
      final cursorLockCalls = <bool>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'setCursorLocked') {
              final args = call.arguments;
              final locked =
                  args is Map ? args['locked'] == true : args == true;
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
            peerLabel: '3D-Workstation',
            signal: YqSignalLevel.good,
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

      const hintText = '检测到远端 3D/游戏窗口捕获鼠标，可在悬浮球开启游戏鼠标锁定';
      expect(find.text(hintText), findsNothing);

      // Transition remoteCursorLocked false -> true triggers toast once.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(remoteCursorLocked: true),
        ),
      );
      await tester.pump();
      await tester.pump();
      expect(find.text(hintText), findsOneWidget);

      // Dismiss toast; staying true across subsequent state polls does not re-popup.
      await tester.pump(const Duration(seconds: 5));
      expect(find.text(hintText), findsNothing);

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            remoteCursorLocked: true,
            frameSeq: 42,
          ),
        ),
      );
      await tester.pump();
      await tester.pump();
      expect(find.text(hintText), findsNothing);

      // Enable relativeMouse, then trigger AppLifecycleListener.onExitRequested ->
      // releases input & unlocks cursor cleanly before exiting.
      bridge.setRelativeMouse(true);
      await tester.pumpAndSettle();
      expect(bridge.nativeRawMouseActive, isTrue);

      cursorLockCalls.clear();
      final beforeRelease = bridge.mockReleaseAllCount;
      final exitResponse = await tester.binding.handleRequestAppExit();
      await tester.pump();

      expect(exitResponse, AppExitResponse.exit);
      expect(bridge.mockReleaseAllCount, greaterThan(beforeRelease));
      expect(bridge.state.session.relativeMouse, isFalse);
      expect(bridge.nativeRawMouseActive, isFalse);
      expect(cursorLockCalls, contains(false));
    },
  );
}
