import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/support_summary.dart' show clientVersion;
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/stream_screen.dart';
import 'package:yqdesk_flutter/src/widgets/dialogs.dart';
import 'package:yqdesk_flutter/src/widgets/touch_trackpad_layer.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  testWidgets(
    'v0.2.0 Slice C #1: Security prompt/pinAlert unlocks cursor, releases input, isolates focus/semantics, and pops orphaned DialogRoute on session flip',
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
            peerLabel: 'Office-PC',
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

      bridge.setRelativeMouse(true);
      await tester.pumpAndSettle();
      expect(cursorLockCalls.last, isTrue);

      // Incoming approval prompt unlocks cursor, calls releaseAllInput, and
      // wraps activeScreen with IgnorePointer + ExcludeFocus + BlockSemantics.
      cursorLockCalls.clear();
      final releaseBefore = bridge.mockReleaseAllCount;
      bridge.setMockState(
        bridge.state.copyWith(
          prompt: const YqPromptRequest(
            text: 'Admin-Laptop (111 222 333) 请求远程控制此设备',
            trustOffered: true,
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(cursorLockCalls, contains(false));
      expect(bridge.mockReleaseAllCount, greaterThan(releaseBefore));

      final screenFinder = find.byType(StreamScreen);
      final ignoreAncestor = tester.widget<IgnorePointer>(
        find
            .ancestor(of: screenFinder, matching: find.byType(IgnorePointer))
            .first,
      );
      expect(ignoreAncestor.ignoring, isTrue);

      final excludeFocusAncestor = tester.widget<ExcludeFocus>(
        find
            .ancestor(of: screenFinder, matching: find.byType(ExcludeFocus))
            .first,
      );
      expect(excludeFocusAncestor.excluding, isTrue);

      final blockSemanticsAncestor = tester.widget<BlockSemantics>(
        find
            .ancestor(of: screenFinder, matching: find.byType(BlockSemantics))
            .first,
      );
      expect(blockSemanticsAncestor.blocking, isTrue);

      final modalFocusScope = tester.widget<FocusScope>(
        find
            .ancestor(
              of: find.byType(YqPromptApprovalDialog),
              matching: find.byType(FocusScope),
            )
            .first,
      );
      expect(modalFocusScope.autofocus, isTrue);

      // Hardware keys must not leak to remote canvas while modal is up.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys, isEmpty);

      // Dismiss prompt and open a DialogRoute (disconnect confirm dialog), then
      // flip session.isActive true -> false -> orphaned DialogRoute auto-pops.
      bridge.setMockState(bridge.state.copyWith(clearPrompt: true));
      await tester.pumpAndSettle();
      bridge.setRelativeMouse(false);
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_disconnect_button')));
      await tester.pumpAndSettle();
      expect(find.byType(YqDisconnectConfirmDialog), findsOneWidget);

      bridge.setMockState(
        bridge.state.copyWith(session: const YqSessionState()),
      );
      await tester.pumpAndSettle();
      expect(find.byType(YqDisconnectConfirmDialog), findsNothing);
    },
  );

  testWidgets(
    'v0.2.0 Slice C #2: Enabling Game Mouse auto-collapses HUD panel and applies IgnorePointer while relativeMouse is active',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'Game-Rig',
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

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_action_game_mouse')), findsOneWidget);

      await tester.tap(find.byKey(const Key('hud_action_game_mouse')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.relativeMouse, isTrue);
      // HUD control center panel auto-collapsed.
      expect(find.byKey(const Key('hud_action_game_mouse')), findsNothing);
      expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);

      final hudIgnore = tester.widget<IgnorePointer>(
        find
            .ancestor(
              of: find.byKey(const Key('stream_hud')),
              matching: find.byType(IgnorePointer),
            )
            .first,
      );
      expect(hudIgnore.ignoring, isTrue);

      // Ctrl+Alt+M unlocks and restores HUD interactivity.
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();

      expect(bridge.state.session.relativeMouse, isFalse);
      final hudIgnoreAfter = tester.widget<IgnorePointer>(
        find
            .ancestor(
              of: find.byKey(const Key('stream_hud')),
              matching: find.byType(IgnorePointer),
            )
            .first,
      );
      expect(hudIgnoreAfter.ignoring, isFalse);
    },
  );

  testWidgets(
    'v0.2.0 Slice C #3a: KeyRepeatEvent refreshes hardware char/backspace/enter dedup timestamps after >80ms hold',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'Win11-Host',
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

      // 1) Long-press 'a' beyond 80ms: KeyRepeatEvent must refresh dedup window
      // so the accompanying WM_CHAR echo does NOT double-send via sendText.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 110)),
      );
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
      expect(bridge.mockSentTexts, isEmpty);
      expect(bridge.mockKeys.where((k) => k.down).length, 1);
      expect(bridge.mockKeys.where((k) => !k.down).length, 1);

      // 2) Long-press Backspace beyond 80ms: KeyRepeatEvent refreshes
      // _lastHardwareBackspaceAt so IME sentinel deletion does not double-fire.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.backspace);
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 110)),
      );
      await tester.sendKeyRepeatEvent(LogicalKeyboardKey.backspace);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: ' ',
          selection: TextSelection.collapsed(offset: 1),
          composing: TextRange.empty,
        ),
      );
      await tester.sendKeyUpEvent(LogicalKeyboardKey.backspace);
      await tester.pump();
      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x0E && k.down).length,
        1,
      );

      // 3) Long-press Enter beyond 80ms: KeyRepeatEvent refreshes
      // _lastHardwareEnterAt so IME newline commit does not double-fire.
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.enter);
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 110)),
      );
      await tester.sendKeyRepeatEvent(LogicalKeyboardKey.enter);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  \n',
          selection: TextSelection.collapsed(offset: 3),
          composing: TextRange.empty,
        ),
      );
      await tester.sendKeyUpEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x1C && k.down).length,
        1,
      );
    },
  );

  testWidgets(
    'v0.2.0 Slice C #3b: CJK IME composing releases held non-modifier keys and always forwards KeyUpEvent for active down keys',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'CJK-Host',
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

      // Hold ShiftLeft (0x2A, modifier) and keyA (0x1E, non-modifier).
      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'A');
      await tester.pump();

      expect(bridge.mockKeys.any((k) => k.scancode == 0x2A && k.down), isTrue);
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && k.down), isTrue);

      // IME transitions false -> true: non-modifier keyA must auto-release,
      // while modifier ShiftLeft remains held until user releases it.
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ni',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange(start: 2, end: 4),
        ),
      );
      await tester.pump();

      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x1E && !k.down).length,
        1,
      );
      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x2A && !k.down),
        isEmpty,
      );

      // Releasing ShiftLeft WHILE _isImeComposing == true must still emit KeyUp.
      await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();

      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x2A && !k.down).length,
        1,
      );
      // keyA was already released when composing started, so no duplicate KeyUp.
      expect(
        bridge.mockKeys.where((k) => k.scancode == 0x1E && !k.down).length,
        1,
      );
    },
  );

  testWidgets(
    'v0.2.0 Slice C #4: Bridge guards dispatch() after dispose, pickAndSendFiles() across session switches, and resets cursor sync on native lock rejection',
    (WidgetTester tester) async {
      const channel = MethodChannel('com.yqdesk/video_texture');
      Completer<List<String>>? pickCompleter;
      var allowLock = false;
      var lockCalls = 0;

      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'pickFiles') {
              return pickCompleter!.future;
            }
            if (call.method == 'setCursorLocked') {
              final args = call.arguments;
              final locked = args is Map
                  ? args['locked'] == true
                  : args == true;
              if (locked) {
                lockCalls++;
                return allowLock;
              }
              return false;
            }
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
            peerLabel: 'Peer-A',
            width: 1920,
            height: 1080,
            frameSeq: 1,
            fileSupported: true,
          ),
        ),
      );

      bridge.setControlSurfaceMounted(true);
      // 1) Failed native setCursorLocked(true) resets _cursorLockedSynced so a
      // subsequent state refresh retries locking once native permits it.
      bridge.setRelativeMouse(true);
      await tester.pump();
      expect(lockCalls, 1);
      expect(bridge.nativeRawMouseActive, isFalse);

      allowLock = true;
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(rttMs: 12),
        ),
      );
      await tester.pump();
      expect(lockCalls, 2);
      expect(bridge.nativeRawMouseActive, isTrue);

      // 2) pickAndSendFiles() aborts if peer/session changes during await.
      bridge.clearMockInputLogs();
      pickCompleter = Completer<List<String>>();
      final pickFuture = bridge.pickAndSendFiles();

      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(peerLabel: 'Peer-B'),
        ),
      );
      pickCompleter.complete(const ['C:\\temp\\secret.txt']);
      final res = await pickFuture;
      expect(res, isNull);
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'file_send'),
        isEmpty,
      );

      // 3) dispatch() after dispose() returns safe failure without throwing.
      bridge.dispose();
      final afterDispose = bridge.dispatch({'op': 'refresh_devices'});
      expect(afterDispose.ok, isFalse);
    },
  );

  testWidgets(
    'v0.2.0 Slice C #5: Reconnect preserves macro dialog, trackpad releases buttons on disconnect, AuthDialog resets _submitted, low-height views do not overflow, and About shows the client version',
    (WidgetTester tester) async {
      // 1) YqTouchTrackpadLayer calls onReleaseAll when disconnected mid-click.
      var releaseAllCalls = 0;
      Widget buildTrackpad({required bool connected}) {
        return MaterialApp(
          home: Scaffold(
            body: SizedBox(
              width: 400,
              height: 300,
              child: YqTouchTrackpadLayer(
                touchMode: YqTouchMode.pointer,
                readOnly: false,
                connected: connected,
                relativeMouse: false,
                videoRect: const Rect.fromLTWH(0, 0, 400, 300),
                canvasSize: const Size(400, 300),
                onRequestCanvasFocus: () {},
                onMouseMove: (_, _) {},
                onMouseRel: (_, _) {},
                onMouseButton: (_, _, _, _) {},
                onWheel: (_, _, _, _) {},
                onReleaseAll: () => releaseAllCalls++,
                child: const SizedBox.expand(),
              ),
            ),
          ),
        );
      }

      await tester.pumpWidget(buildTrackpad(connected: true));
      final mouse = await tester.createGesture(
        kind: PointerDeviceKind.mouse,
        buttons: kPrimaryMouseButton,
      );
      addTearDown(mouse.removePointer);
      await mouse.down(const Offset(100, 100));
      await tester.pump();
      expect(releaseAllCalls, 0);

      await tester.pumpWidget(buildTrackpad(connected: false));
      await tester.pump();
      expect(releaseAllCalls, 1);

      // 2) YqAccountAuthDialog resets _submitted when !acct.busy && !acct.loggedIn
      // even if statusMessage is empty / non-error.
      final authBridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          serverUrl: 'https://desktop.homedns.net',
        ),
      );
      addTearDown(authBridge.dispose);

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(body: YqAccountAuthDialog(bridge: authBridge)),
        ),
      );
      await tester.pumpAndSettle();

      // Simulate busy -> idle (not logged in, no error message) transition.
      authBridge.setMockState(
        authBridge.state.copyWith(
          account: const YqAccountState(busy: true, loggedIn: false),
        ),
      );
      await tester.pump();
      authBridge.setMockState(
        authBridge.state.copyWith(
          account: const YqAccountState(
            busy: false,
            loggedIn: false,
            statusKind: YqNetworkStatusKind.none,
            statusMessage: '',
          ),
        ),
      );
      await tester.pump();
      final submitBtn = tester.widget<FilledButton>(
        find.byKey(const Key('account_auth_submit_btn')),
      );
      expect(submitBtn.onPressed, isNotNull);

      // 3) Transient reconnecting preserves open MacroRecorderDialog.
      final streamBridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '482910635',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'Dev-Box',
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(streamBridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: streamBridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_macro')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('macro_recorder_dialog')), findsOneWidget);

      streamBridge.setMockState(
        streamBridge.state.copyWith(
          session: streamBridge.state.session.copyWith(
            phase: YqSessionPhase.reconnecting,
          ),
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('macro_recorder_dialog')), findsOneWidget);

      // 4) Low-height desktop viewport (960x420): sidebar + Settings left nav +
      // The About page should show the current client version without overflow.
      final homeBridge = YqFfiBridge.mock();
      addTearDown(homeBridge.dispose);

      tester.view.physicalSize = const Size(960, 420);
      tester.view.devicePixelRatio = 1.0;

      await tester.pumpWidget(
        YqDeskApp(key: const ValueKey('low_height_app'), bridge: homeBridge),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      await tester.tap(find.text('设置'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      await tester.ensureVisible(find.text('关于'));
      await tester.tap(find.text('关于'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.text('v$clientVersion-flutter'), findsOneWidget);
      expect(find.textContaining('(Phase 1)'), findsNothing);
    },
  );

  testWidgets(
    'v0.2.0 Post-Release Fix: StreamScreen error overlay supports Esc, Back button, and inline verification code retry',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(deviceId: '310031137'),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Initiate connection to target 730534867 without code, then simulate
      // native PasswordRequired error overlay.
      bridge.connect(target: '730534867', code: '', permission: 'control');
      bridge.setMockState(
        bridge.state.copyWith(
          session: const YqSessionState(
            phase: YqSessionPhase.error,
            peerLabel: '730 534 867',
            error: '对方需要验证码或访问密码，请填写后再试',
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('远程连接已中断'), findsOneWidget);
      expect(
        find.byKey(const Key('stream_error_retry_code_input')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('stream_error_retry_connect_btn')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('stream_error_back_home_btn')),
        findsOneWidget,
      );

      // 1) Inline verification code retry reconnects directly to 730534867.
      await tester.enterText(
        find.byKey(const Key('stream_error_retry_code_input')),
        'ABCD2345',
      );
      await tester.tap(find.byKey(const Key('stream_error_retry_connect_btn')));
      await tester.pumpAndSettle();
      expect(bridge.mockLastConnectTarget, '730534867');
      expect(bridge.mockLastConnectCode, 'ABCD2345');
      expect(bridge.state.session.phase, YqSessionPhase.connected);

      // 2) Pressing Escape on the error overlay immediately returns to HomeShell.
      bridge.setMockState(
        bridge.state.copyWith(
          session: const YqSessionState(
            phase: YqSessionPhase.error,
            peerLabel: '730 534 867',
            error: '对方需要验证码或访问密码，请填写后再试',
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.escape);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.idle);

      // 3) Clicking Back button on error overlay also returns to HomeShell,
      // and DevicesScreen surfaces 1-click service sync when service lacks account binding.
      bridge.setMockState(
        bridge.state.copyWith(
          account: const YqAccountState(
            loggedIn: true,
            username: 'nightcat',
            thisDeviceBound: true,
          ),
          service: const YqServiceState(
            supported: true,
            installed: true,
            running: true,
            state: YqServicePhase.running,
            accountBound: false,
          ),
          session: const YqSessionState(
            phase: YqSessionPhase.error,
            peerLabel: '730 534 867',
            error: '对方需要验证码或访问密码，请填写后再试',
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('stream_error_back_home_btn')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.idle);

      await tester.tap(find.text('我的设备'));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('devices_service_sync_account_btn')),
        findsOneWidget,
      );
    },
  );

  testWidgets(
    'v0.2.0 Chinese IME Deep Fix: connecting->connected auto-attaches IME, blocks VK_PROCESSKEY leak, passes WM_CHAR via KeyEventResult.ignored, deduplicates double-commit & rapid keys, and shows preedit pill',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '310031137',
          session: YqSessionState(
            phase: YqSessionPhase.connecting,
            peerLabel: 'YQ-AMD',
            notice: '正在建立 QUIC 握手…',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pump(const Duration(milliseconds: 100));

      // 1) Transition connecting -> connected (YqConnectTransitionOverlay unmounts
      // after holding ConnectOverlayFocus): canvas MUST auto-reclaim focus and
      // attach TextInputClient without requiring a mouse click first!
      bridge.setMockState(
        bridge.state.copyWith(
          session: const YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: 'YQ-AMD',
            width: 1920,
            height: 1080,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // 2) Canvas MUST already hold focus and have attached TextInputClient
      // immediately after connecting -> connected without requiring a click!
      final canvasFocusWidget = tester.widget<Focus>(
        find
            .ancestor(
              of: find.byKey(const Key('touch_trackpad_layer')),
              matching: find.byType(Focus),
            )
            .first,
      );
      expect(
        canvasFocusWidget.focusNode!.hasFocus,
        isTrue,
        reason: 'Canvas must reclaim focus automatically when connecting overlay unmounts',
      );

      // First letter of Pinyin ("n"): Win32 sends KeyDownEvent with VK_PROCESSKEY
      // (LogicalKeyboardKey.process) BEFORE _isImeComposing turns true, followed
      // by KeyUpEvent with normal logicalKey. ZERO raw scancodes may leak!
      bridge.clearMockInputLogs();
      final procDownResult = canvasFocusWidget.onKeyEvent!(
        canvasFocusWidget.focusNode!,
        const KeyDownEvent(
          physicalKey: PhysicalKeyboardKey.keyN,
          logicalKey: LogicalKeyboardKey.process,
          timeStamp: Duration.zero,
        ),
      );
      expect(procDownResult, KeyEventResult.ignored);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: "  ni'hao",
          selection: TextSelection.collapsed(offset: 8),
          composing: TextRange(start: 2, end: 8),
        ),
      );
      await tester.pump();
      canvasFocusWidget.onKeyEvent!(
        canvasFocusWidget.focusNode!,
        const KeyUpEvent(
          physicalKey: PhysicalKeyboardKey.keyN,
          logicalKey: LogicalKeyboardKey.keyN,
          timeStamp: Duration.zero,
        ),
      );
      await tester.pump();

      expect(
        bridge.mockKeys,
        isEmpty,
        reason: 'VK_PROCESSKEY first Pinyin key must never leak raw scancode',
      );
      expect(find.byKey(const Key('stream_ime_preedit_pill')), findsOneWidget);
      expect(find.text("ni'hao"), findsOneWidget);

      // 3) Win32 FlutterWindowsView sends OnComposeCommit ("  你好") followed
      // immediately by OnComposeEnd ("  你好") with identical buffer before any
      // setEditingState round-trip: must emit "你好" ONCE, not twice!
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange.empty,
        ),
      );
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('stream_ime_preedit_pill')), findsNothing);
      expect(bridge.mockSentTexts, ['你好']);

      // Typing a second "你好" appends to C++ active_model_ ("  你好你好") -> emits second "你好"!
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好你好',
          selection: TextSelection.collapsed(offset: 6),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好', '你好']);

      // Continuous multi-phrase Pinyin partial lock ("  你好你好世界shijie", composing 8..14):
      // immediately commits "世界" while keeping "shijie" in live preedit!
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好你好世界shijie',
          selection: TextSelection.collapsed(offset: 14),
          composing: TextRange(start: 8, end: 14),
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好', '你好', '世界']);
      expect(find.text('shijie'), findsOneWidget);

      // Commit remaining "世界" ("  你好你好世界世界", composing empty).
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好你好世界世界',
          selection: TextSelection.collapsed(offset: 10),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(bridge.mockSentTexts, ['你好', '你好', '世界', '世界']);

      // 4) Character key onKeyEvent MUST return KeyEventResult.ignored so
      // flutter_windows.dll KeyboardManager never drops WM_CHAR / VK_PACKET,
      // while Tab returns KeyEventResult.handled to keep focus locked on canvas,
      // and rapid 'a' + 'b' before delayed WM_CHAR echoes never double-types!
      bridge.clearMockInputLogs();
      expect(canvasFocusWidget.focusNode!.hasFocus, isTrue);

      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyB, character: 'b');
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyB);
      // Delayed async WM_CHAR echoes for 'a' then 'b' arrive after both KeyDowns:
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好你好世界世界a',
          selection: TextSelection.collapsed(offset: 11),
          composing: TextRange.empty,
        ),
      );
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你好你好世界世界ab',
          selection: TextSelection.collapsed(offset: 12),
          composing: TextRange.empty,
        ),
      );
      await tester.pump();
      expect(
        bridge.mockSentTexts,
        isEmpty,
        reason: 'FIFO hardware char dedup must prevent delayed WM_CHAR double-typing',
      );
      expect(bridge.mockKeys.where((k) => k.down).length, 2);

      final keyAResult = canvasFocusWidget.onKeyEvent!(
        canvasFocusWidget.focusNode!,
        const KeyDownEvent(
          physicalKey: PhysicalKeyboardKey.keyC,
          logicalKey: LogicalKeyboardKey.keyC,
          character: 'c',
          timeStamp: Duration.zero,
        ),
      );
      expect(
        keyAResult,
        KeyEventResult.ignored,
        reason: 'Character keys must return ignored so Win32 KeyboardManager delivers WM_CHAR',
      );
      final tabResult = canvasFocusWidget.onKeyEvent!(
        canvasFocusWidget.focusNode!,
        const KeyDownEvent(
          physicalKey: PhysicalKeyboardKey.tab,
          logicalKey: LogicalKeyboardKey.tab,
          timeStamp: Duration.zero,
        ),
      );
      expect(tabResult, KeyEventResult.handled);
    },
  );
}
