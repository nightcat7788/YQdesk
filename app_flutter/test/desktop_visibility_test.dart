import 'dart:async';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/stream_screen.dart';

import 'support/desktop_texture.dart';

const _session = YqSessionState(
  phase: YqSessionPhase.connected,
  width: 1920,
  height: 1080,
  frameSeq: 42,
  peerLabel: 'Office',
  audioOn: true,
  remoteMuted: true,
  fileSupported: true,
  terminalSupported: true,
);

YqConnectionTrace _trace(String attempt) => YqConnectionTrace.tryParse({
  'attemptId': attempt,
  'events': [
    {'elapsedMs': 0, 'stage': 'start'},
  ],
})!;

Future<YqFfiBridge> _mount(
  WidgetTester tester, {
  YqSessionState session = _session,
  bool separateWindow = false,
}) async {
  tester.view.physicalSize = const Size(1280, 860);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(
    initialState: YqState(
      session: session,
      connectionTrace: _trace('12345678'),
    ),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(
    separateWindow
        ? MaterialApp(
            home: StreamScreen(bridge: bridge, onShowHome: () {}),
          )
        : YqDeskApp(bridge: bridge),
  );
  await tester.pumpAndSettle();
  return bridge;
}

extension on WidgetTester {
  Future<void> hide({int milliseconds = 600}) async {
    binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await pump(Duration(milliseconds: milliseconds));
  }

  Future<void> show() async {
    binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    // Reconnect and file progress animations may run indefinitely.
    await pump();
    await pump(const Duration(milliseconds: 250));
  }
}

extension on YqFfiBridge {
  List<bool> get videoChanges => [
    for (final cmd in mockDispatchedCommands)
      if (cmd['op'] == 'set_video_paused') cmd['paused'] as bool,
  ];
  List<bool> get audioChanges => [
    for (final cmd in mockDispatchedCommands)
      if (cmd['op'] == 'set_audio') cmd['enabled'] as bool,
  ];
}

void main() {
  setUp(mockDesktopTexture);
  const desktop = TargetPlatformVariant({
    TargetPlatform.windows,
    TargetPlatform.macOS,
  });
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  const inputDesktop = TargetPlatformVariant({
    TargetPlatform.windows,
    if (bool.fromEnvironment('YQ_MAC_CONTROL')) TargetPlatform.macOS,
  });

  void preedit(WidgetTester tester) {
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '  ni',
        selection: TextSelection.collapsed(offset: 4),
        composing: TextRange(start: 2, end: 4),
      ),
    );
  }

  void commit(WidgetTester tester) {
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '  你',
        selection: TextSelection.collapsed(offset: 3),
      ),
    );
  }

  testWidgets('the IME client identifies its view on attach and restore', (
    tester,
  ) async {
    await _mount(tester);
    expect(tester.testTextInput.setClientArgs?['viewId'], tester.view.viewId);
    tester.testTextInput.closeConnection();
    await tester.pumpAndSettle();
    expect(tester.testTextInput.hasAnyClients, isTrue);
    expect(tester.testTextInput.setClientArgs?['viewId'], tester.view.viewId);
  }, variant: inputDesktop);

  testWidgets('desktop IME reports a rejected commit without replaying it', (
    tester,
  ) async {
    final b = await _mount(tester);
    b.mockNextTextError = '远端输入尚未连接';
    preedit(tester);
    commit(tester);
    commit(tester);
    await tester.pump();
    expect(find.text('远端输入尚未连接'), findsOneWidget);
    expect(b.mockSentTexts, isEmpty);
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '  你好',
        selection: TextSelection.collapsed(offset: 4),
      ),
    );
    expect(b.mockSentTexts, ['好']);
  }, variant: inputDesktop);

  testWidgets('desktop IME keeps click position across hover and resize', (
    tester,
  ) async {
    await _mount(tester);
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    const click = Offset(320, 320);
    await mouse.addPointer(location: click);
    await mouse.down(click);
    await mouse.up();
    await mouse.moveTo(const Offset(920, 570));
    preedit(tester);
    await tester.pump();
    final pill = find.byKey(const Key('stream_ime_preedit_pill'));
    expect(tester.getTopLeft(pill), const Offset(328, 284));
    tester.view.physicalSize = const Size(960, 860);
    await tester.pump();
    expect(tester.getTopLeft(pill).dx, closeTo(248, 1));
    await mouse.removePointer();
  }, variant: inputDesktop);

  testWidgets(
    'desktop IME separates batched key echoes from Latin candidates',
    (tester) async {
      final b = await _mount(tester);
      // A previous key that produced no WM_CHAR must not block later echoes.
      await tester.sendKeyEvent(LogicalKeyboardKey.keyX, character: 'x');
      await tester.sendKeyEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyEvent(LogicalKeyboardKey.keyA, character: 'a');
      final ime = tester.testTextInput;
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  aa你好，',
          selection: TextSelection.collapsed(offset: 7),
        ),
      );
      expect(b.mockSentTexts, ['你好，']);
      // An unmatched hardware character must not suppress the same candidate.
      await tester.sendKeyEvent(LogicalKeyboardKey.keyU, character: 'U');
      b.clearMockInputLogs();
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  aa你好，U',
          selection: TextSelection.collapsed(offset: 8),
          composing: TextRange(start: 7, end: 8),
        ),
      );
      await tester.sendKeyEvent(LogicalKeyboardKey.digit1, character: '1');
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  aa你好，U',
          selection: TextSelection.collapsed(offset: 8),
        ),
      );
      expect(b.mockSentTexts, ['U']);
      expect(b.mockKeys, isEmpty);
    },
    variant: inputDesktop,
  );

  testWidgets(
    'desktop IME cancels with Esc and accepts a repeated letter candidate',
    (tester) async {
      final b = await _mount(tester);
      preedit(tester);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      final ime = tester.testTextInput;
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  ',
          selection: TextSelection.collapsed(offset: 2),
        ),
      );
      expect(b.mockSentTexts, isEmpty);
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  UU',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange(start: 2, end: 4),
        ),
      );
      await tester.sendKeyEvent(LogicalKeyboardKey.digit1, character: '1');
      ime.updateEditingValue(
        const TextEditingValue(
          text: '  UU',
          selection: TextSelection.collapsed(offset: 4),
        ),
      );
      expect(b.mockSentTexts, ['UU']);
      expect(b.mockKeys, isEmpty);
    },
    variant: inputDesktop,
  );

  testWidgets('desktop IME resumes without a new frame or focus change', (
    tester,
  ) async {
    final b = await _mount(tester);
    expect(tester.testTextInput.isVisible, isTrue);
    preedit(tester);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    b.setMockState(b.state);
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);
    expect(b.mockSentTexts, isEmpty);

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(b.canControlDesktop, isTrue);
    expect(tester.testTextInput.isVisible, isTrue);
    preedit(tester);
    commit(tester);
    commit(tester);
    await tester.pump();
    expect(b.mockSentTexts, ['你']);
  }, variant: inputDesktop);

  testWidgets(
    'desktop IME drops unfinished spelling immediately on focus loss',
    (tester) async {
      final b = await _mount(tester);
      preedit(tester);
      await tester.pump();
      expect(find.byKey(const Key('stream_ime_preedit_pill')), findsOneWidget);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      final attachedWhileInactive = tester.testTextInput.isVisible;
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(attachedWhileInactive, isFalse);
      expect(find.byKey(const Key('stream_ime_preedit_pill')), findsNothing);
      expect(b.mockSentTexts, isEmpty);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      expect(b.mockKeys.where((k) => k.down), hasLength(1));
    },
    variant: inputDesktop,
  );

  testWidgets(
    'desktop IME can commit again after platform closes the focused client',
    (tester) async {
      final b = await _mount(tester);
      preedit(tester);
      await tester.pump();
      tester.testTextInput.closeConnection();
      await tester.pumpAndSettle();
      preedit(tester);
      commit(tester);
      await tester.pump();
      expect(b.mockSentTexts, ['你']);
    },
    variant: inputDesktop,
  );

  testWidgets('desktop IME recovery cannot reclaim a read-only session', (
    tester,
  ) async {
    final b = await _mount(tester);
    preedit(tester);
    await tester.pump();
    // TestTextInput.closeConnection sends the platform callback but does
    // not clear its visibility flag. Check client attachment and delivery.
    tester.testTextInput.log.clear();
    tester.testTextInput.closeConnection();
    b.setMockState(
      b.state.copyWith(session: _session.copyWith(readOnly: true)),
    );
    await tester.pumpAndSettle();
    expect(
      tester.testTextInput.log.where(
        (call) => call.method == 'TextInput.setClient',
      ),
      isEmpty,
    );
    commit(tester);
    await tester.pump();
    expect(b.canControlDesktop, isFalse);
    expect(b.mockSentTexts, isEmpty);
  }, variant: inputDesktop);

  testWidgets('Windows IME owns keys from empty preedit through selection', (
    tester,
  ) async {
    final b = await _mount(tester);
    final ime = tester.testTextInput;
    ime.updateEditingValue(
      const TextEditingValue(
        text: '  ',
        selection: TextSelection.collapsed(offset: 2),
        composing: TextRange.collapsed(2),
      ),
    );
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.keyN, character: 'n');
    expect(b.mockKeys, isEmpty);
    ime.updateEditingValue(
      const TextEditingValue(
        text: '  nihao',
        selection: TextSelection.collapsed(offset: 7),
        composing: TextRange(start: 2, end: 7),
      ),
    );
    await tester.pump();
    expect(find.text('nihao'), findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.space, character: ' ');
    expect(await tester.sendKeyDownEvent(LogicalKeyboardKey.enter), isTrue);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.enter);
    ime.updateEditingValue(
      const TextEditingValue(
        text: '  你好',
        selection: TextSelection.collapsed(offset: 4),
        composing: TextRange(start: 2, end: 4),
      ),
    );
    await tester.pump();
    expect(b.mockSentTexts, isEmpty);
    ime.updateEditingValue(
      const TextEditingValue(
        text: '  你好',
        selection: TextSelection.collapsed(offset: 4),
      ),
    );
    await tester.pump();
    expect(b.mockSentTexts, ['你好']);
    expect(b.mockKeys, isEmpty);
    await tester.sendKeyEvent(LogicalKeyboardKey.digit1, character: '1');
    expect(b.mockKeys.map((key) => key.down), [true, false]);
  }, variant: windows);

  testWidgets('desktop IME ignores the delayed action of a candidate Enter', (
    tester,
  ) async {
    final b = await _mount(tester);
    preedit(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    commit(tester);
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    expect(b.mockSentTexts, ['你']);
    expect(b.mockKeys, isEmpty);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    expect(b.mockKeys.map((key) => key.down), [true, false]);
  }, variant: inputDesktop);

  testWidgets('desktop IME candidate confirmation never sends a remote Enter', (
    tester,
  ) async {
    final b = await _mount(tester);
    preedit(tester);
    await tester.pump();
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    commit(tester);
    await tester.pump();
    expect(b.mockSentTexts, ['你']);
    expect(b.mockKeys, isEmpty);
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    expect(b.mockKeys.where((k) => k.down), hasLength(1));
  }, variant: inputDesktop);

  testWidgets(
    'desktop IME full-width punctuation stays Unicode when the physical key is mapped',
    (tester) async {
      final b = await _mount(tester);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.comma, character: '，');
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ，',
          selection: TextSelection.collapsed(offset: 3),
        ),
      );
      await tester.sendKeyUpEvent(LogicalKeyboardKey.comma);
      await tester.pump();
      expect(b.mockSentTexts, ['，']);
      expect(b.mockKeys, isEmpty);
      await tester.sendKeyEvent(LogicalKeyboardKey.comma, character: ',');
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ，,',
          selection: TextSelection.collapsed(offset: 4),
        ),
      );
      await tester.pump();
      expect(b.mockSentTexts, ['，']);
      expect(b.mockKeys.map((k) => k.down), [true, false]);
    },
    variant: inputDesktop,
  );

  testWidgets(
    'desktop IME does not swallow the next key release after losing focus',
    (tester) async {
      final b = await _mount(tester);
      final canvas = tester.widget<Focus>(
        find
            .ancestor(
              of: find.byKey(const Key('touch_trackpad_layer')),
              matching: find.byType(Focus),
            )
            .first,
      );
      canvas.onKeyEvent!(
        canvas.focusNode!,
        const KeyDownEvent(
          physicalKey: PhysicalKeyboardKey.keyN,
          logicalKey: LogicalKeyboardKey.process,
          timeStamp: Duration.zero,
        ),
      );
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      await tester.sendKeyEvent(LogicalKeyboardKey.keyN, character: 'n');
      expect(b.mockKeys.map((k) => k.down), [true, false]);
    },
    variant: inputDesktop,
  );

  testWidgets(
    'focus loss releases input without pausing visible video or audio',
    (tester) async {
      final b = await _mount(tester);
      final releases = b.mockReleaseAllCount;
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump(const Duration(seconds: 2));
      expect(b.mockReleaseAllCount, greaterThan(releases));
      expect(b.canControlDesktop, isFalse);
      expect(b.videoChanges, isEmpty);
      expect(b.audioChanges, isEmpty);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
      await tester.pump(const Duration(milliseconds: 200));
      await tester.show();
      await tester.pump(const Duration(seconds: 1));
      expect(b.videoChanges, isEmpty);
      expect(b.audioChanges, isEmpty);
    },
    variant: desktop,
  );

  testWidgets('Escape cancels a pending connection only in the active window', (
    tester,
  ) async {
    final b = await _mount(tester, separateWindow: true);
    final window = b.videoTexture.onSessionLifecycle!;
    window(AppLifecycleState.resumed);
    b.setMockState(
      b.state.copyWith(
        session: _session.copyWith(phase: YqSessionPhase.connecting),
      ),
    );
    await tester.pump();
    expect(find.byKey(const Key('connect_transition_overlay')), findsOneWidget);
    window(AppLifecycleState.inactive);
    // The native key can arrive before the next rebuild.
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pump();
    expect(b.state.session.phase, YqSessionPhase.connecting);
    window(AppLifecycleState.resumed);
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    expect(b.state.session.phase, YqSessionPhase.idle);
    await tester.pumpWidget(const SizedBox.shrink());
  }, variant: windows);

  testWidgets('only the active session window owns remote keys and IME', (
    tester,
  ) async {
    final b = await _mount(tester, separateWindow: true);
    final window = b.videoTexture.onSessionLifecycle!;
    expect(b.canControlDesktop, isFalse);
    expect(tester.testTextInput.isVisible, isFalse);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA, character: 'a');
    expect(b.mockKeys, isEmpty);
    window(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(b.canControlDesktop, isTrue);
    expect(tester.testTextInput.isVisible, isTrue);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    preedit(tester);
    await tester.pump();
    expect(b.mockKeys.where((key) => key.down), hasLength(1));
    final releases = b.mockReleaseAllCount;
    window(AppLifecycleState.inactive);
    await tester.pumpAndSettle();
    expect(b.mockReleaseAllCount, greaterThan(releases));
    expect(tester.testTextInput.isVisible, isFalse);
    expect(find.byKey(const Key('stream_ime_preedit_pill')), findsNothing);
    b.clearMockInputLogs();
    // Ctrl+Alt+M is an engine-wide emergency handler in a single view.
    // It belongs to the main window while the remote window is inactive.
    final inactiveReleases = b.mockReleaseAllCount;
    await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyM);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.show();
    expect(b.mockReleaseAllCount, inactiveReleases);
    expect(b.mockKeys, isEmpty);
    expect(b.mockSentTexts, isEmpty);
    expect(b.canControlDesktop, isFalse);
    expect(tester.testTextInput.isVisible, isFalse);
    window(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    preedit(tester);
    commit(tester);
    expect(b.mockSentTexts, ['你']);
    const channel = MethodChannel('com.yqdesk/video_texture');
    final modes = <Object?>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
      call,
    ) async {
      if (call.method == 'setSessionWindow') modes.add(call.arguments);
      return true;
    });
    await tester.pumpWidget(const SizedBox.shrink());
    expect(
      modes,
      isEmpty,
      reason: 'A detached window must never reset the home HWND',
    );
    expect(b.videoTexture.onSessionClose, isNull);
    expect(b.videoTexture.onSessionLifecycle, isNull);
    expect(b.canControlDesktop, isFalse);
  }, variant: windows);

  testWidgets('session visibility is independent of the shared engine', (
    tester,
  ) async {
    final b = await _mount(tester, separateWindow: true);
    const channel = MethodChannel('com.yqdesk/video_texture');
    Future<void> window(String event) =>
        tester.binding.defaultBinaryMessenger.handlePlatformMessage(
          channel.name,
          channel.codec.encodeMethodCall(MethodCall('onSessionWindow', event)),
          (_) {},
        );
    await window('resumed');
    await tester.pumpAndSettle();
    await tester.hide();
    expect(b.videoChanges, isEmpty);
    expect(b.canControlDesktop, isTrue);
    await tester.show();
    await window('inactive');
    await tester.pump(const Duration(milliseconds: 600));
    expect(b.videoChanges, isEmpty);
    expect(b.canControlDesktop, isFalse);
    await window('hidden');
    await tester.pump(const Duration(milliseconds: 600));
    expect(b.videoChanges, [true]);
    await tester.show();
    expect(b.videoChanges, [true]);
    await window('resumed');
    await tester.pump();
    expect(b.videoChanges, [true, false]);
    expect(b.canControlDesktop, isFalse);
    b.setMockState(b.state.copyWith(session: _session.copyWith(frameSeq: 43)));
    await tester.pumpAndSettle();
    expect(b.canControlDesktop, isTrue);
    expect(tester.testTextInput.isVisible, isTrue);
  }, variant: windows);

  testWidgets('hidden desktop resumes once and rejects the previous receipt', (
    tester,
  ) async {
    final b = await _mount(tester);
    final mac = defaultTargetPlatform == TargetPlatform.macOS;
    final controllable = !mac || const bool.fromEnvironment('YQ_MAC_CONTROL');
    expect(b.canControlDesktop, controllable);
    await tester.hide();
    expect(b.videoChanges, [true]);
    expect(b.state.session.headlessTerminal, isFalse);
    expect(b.state.session.headlessFiles, isFalse);
    expect(b.audioChanges, mac ? isEmpty : equals([false]));
    await tester.show();
    expect(b.videoChanges, [true, false]);
    expect(b.audioChanges, mac ? isEmpty : equals([false, true]));
    expect(b.state.session.remoteMuted, isTrue);
    expect(find.text('正在恢复桌面，等待新画面…'), findsOneWidget);
    expect(find.byKey(const Key('retry_desktop_video')), findsOneWidget);
    b.setMockState(b.state.copyWith(session: _session));
    await tester.pumpAndSettle();
    expect(b.hasDesktopFrame, isFalse);
    b.sendKey(30, false, true);
    expect(b.mockKeys, isEmpty);
    b.setMockState(b.state.copyWith(session: _session.copyWith(frameSeq: 43)));
    await tester.pumpAndSettle();
    expect(b.hasDesktopFrame, isTrue);
    expect(b.canControlDesktop, controllable);
    expect(find.byKey(const Key('retry_desktop_video')), findsNothing);
  }, variant: desktop);

  testWidgets('the original mute and an explicit mute while hidden both win', (
    tester,
  ) async {
    final b = await _mount(tester, session: _session.copyWith(audioOn: false));
    await tester.hide();
    await tester.show();
    expect(b.audioChanges, isEmpty);
    b.setMockState(b.state.copyWith(session: _session.copyWith(frameSeq: 43)));
    await tester.hide();
    expect(b.audioChanges, [false]);
    b.setAudio(false);
    await tester.show();
    expect(b.audioChanges, [false, false]);
    expect(b.state.session.audioOn, isFalse);
  }, variant: windows);

  testWidgets(
    'a pending native file picker cannot trigger a background pause',
    (tester) async {
      final b = await _mount(tester);
      final selected = Completer<List<String>>();
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('com.yqdesk/video_texture'),
        (call) async => call.method == 'pickFiles' ? selected.future : null,
      );
      final transfer = b.pickAndSendFiles();
      await tester.hide();
      await tester.show();
      selected.complete([]);
      expect(await transfer, isNull);
      expect(b.videoChanges, isEmpty);
      expect(b.audioChanges, isEmpty);
    },
    variant: desktop,
  );

  testWidgets('a user pause is never reactivated by window visibility', (
    tester,
  ) async {
    final b = await _mount(tester);
    b.setVideoPaused(true);
    await tester.hide();
    await tester.show();
    expect(b.videoChanges, [true]);
    expect(b.audioChanges, isEmpty);
  }, variant: desktop);

  testWidgets(
    'files, terminal and pending approval do not start a video session',
    (tester) async {
      final b = await _mount(tester);
      for (final session in [
        _session.copyWith(headlessFiles: true),
        _session.copyWith(headlessTerminal: true),
        _session.copyWith(frameSeq: 0),
      ]) {
        b.setMockState(b.state.copyWith(session: session));
        await tester.pump();
        await tester.hide();
        await tester.show();
      }
      b.setMockState(
        b.state.copyWith(
          session: _session,
          prompt: const YqPromptRequest(text: '允许访问', trustOffered: false),
        ),
      );
      await tester.pump();
      await tester.hide();
      await tester.show();
      expect(b.videoChanges, isEmpty);
      expect(b.audioChanges, isEmpty);
    },
    variant: desktop,
  );

  testWidgets(
    'a new attempt with the same display name does not inherit a resume',
    (tester) async {
      final b = await _mount(tester);
      await tester.hide();
      b.setMockState(
        b.state.copyWith(
          session: _session.copyWith(audioOn: false),
          connectionTrace: _trace('12345679'),
        ),
      );
      await tester.show();
      expect(b.videoChanges, [true]);
      expect(b.audioChanges, [false]);
      expect(b.hasDesktopFrame, isTrue);
    },
    variant: windows,
  );

  testWidgets('resume waits for the current attempt to reconnect', (
    tester,
  ) async {
    final b = await _mount(tester);
    await tester.hide();
    b.setMockState(
      b.state.copyWith(
        session: b.state.session.copyWith(phase: YqSessionPhase.reconnecting),
      ),
    );
    await tester.show();
    expect(b.videoChanges, [true]);
    b.setMockState(
      b.state.copyWith(
        session: b.state.session.copyWith(phase: YqSessionPhase.connected),
      ),
    );
    await tester.pumpAndSettle();
    expect(b.videoChanges, [true, false]);
    expect(b.canControlDesktop, isFalse);
    expect(b.audioChanges, [false, true]);
  }, variant: windows);
}
