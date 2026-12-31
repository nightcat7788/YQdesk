import 'dart:async';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/connect_transition_overlay.dart';

class _Textures extends YqVideoTextureChannel {
  final requests = <Completer<int?>>[];
  int releases = 0;

  @override
  Future<int?> ensureTexture() {
    final reply = Completer<int?>();
    requests.add(reply);
    return reply.future;
  }

  @override
  Future<void> disposeTexture() async {
    releases++;
  }
}

void main() {
  const desktop = YqSessionState(
    phase: YqSessionPhase.connected,
    peerLabel: 'Desktop',
    width: 1920,
    height: 1080,
    frameSeq: 1,
  );
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  testWidgets(
    'retry registration is bounded and an explicit retry restores control',
    (tester) async {
      final textures = _Textures();
      final bridge = YqFfiBridge.mock(
        videoTextureChannel: textures,
        initialState: const YqState(session: desktop),
      );
      addTearDown(bridge.dispose);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      for (var i = 0; i < 3; i++) {
        expect(textures.requests, hasLength(i + 1));
        textures.requests.last.complete(null);
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
      }
      bridge.setMockState(bridge.state);
      await tester.pump(const Duration(seconds: 5));
      expect(textures.requests, hasLength(3));
      expect(bridge.canControlDesktop, isFalse);
      await tester.tap(find.byKey(const Key('retry_desktop_video')));
      await tester.pump();
      expect(textures.requests, hasLength(4));
      textures.requests.last.complete(71);
      await tester.pumpAndSettle();
      expect(bridge.canControlDesktop, isTrue);
      expect(find.byKey(const Key('retry_desktop_video')), findsNothing);
    },
    variant: windows,
  );

  testWidgets(
    'screen input waits for both registration and a frame and releases on loss',
    (tester) async {
      final textures = _Textures();
      final bridge = YqFfiBridge.mock(
        videoTextureChannel: textures,
        initialState: const YqState(session: desktop),
      );
      addTearDown(bridge.dispose);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      Future<void> exercise() async {
        await tester.tapAt(
          const Offset(240, 240),
          kind: PointerDeviceKind.mouse,
        );
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
        await tester.pump();
      }

      await exercise();
      expect(bridge.mockMouseButtons, isEmpty);
      expect(bridge.mockKeys, isEmpty);
      expect(bridge.sendText('blocked').ok, isFalse);
      expect(bridge.sendShortcut('alt_tab').ok, isFalse);
      expect(bridge.macroReplay('blocked').ok, isFalse);
      final waiting = desktop.copyWith(frameSeq: 0, notice: '画面恢复失败，请重试');
      bridge.setMockState(bridge.state.copyWith(session: waiting));
      textures.requests.single.complete(73);
      await tester.pumpAndSettle();
      await exercise();
      expect(bridge.mockMouseButtons, isEmpty);
      expect(bridge.mockKeys, isEmpty);
      expect(find.byKey(const Key('retry_desktop_video')), findsOneWidget);
      await tester.tap(find.byKey(const Key('retry_desktop_video')));
      await tester.pump();
      expect(bridge.mockDispatchedCommands.last['op'], 'set_video_paused');
      bridge.setMockState(bridge.state.copyWith(session: desktop));
      await tester.pumpAndSettle();
      await exercise();
      expect(bridge.mockMouseButtons, hasLength(2));
      expect(bridge.mockKeys, hasLength(2));
      await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowLeft);
      final releases = bridge.mockReleaseAllCount;
      bridge.setMockState(bridge.state.copyWith(session: waiting));
      await tester.pump();
      expect(bridge.mockReleaseAllCount, greaterThan(releases));
      await tester.sendKeyUpEvent(LogicalKeyboardKey.arrowLeft);
      expect(bridge.canControlDesktop, isFalse);
    },
    variant: windows,
  );

  testWidgets(
    'desktop texture follows actual viewing and ignores stale registration replies',
    (tester) async {
      final textures = _Textures();
      const desktop = YqSessionState(
        phase: YqSessionPhase.connected,
        width: 1920,
        height: 1080,
        peerLabel: 'Desktop',
      );
      final bridge = YqFfiBridge.mock(
        videoTextureChannel: textures,
        initialState: YqState(
          session: desktop.copyWith(phase: YqSessionPhase.connecting),
        ),
      );
      addTearDown(bridge.dispose);
      Future<void> show(YqSessionState state) async {
        bridge.setMockState(bridge.state.copyWith(session: state));
        await tester.pump();
      }

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      expect(textures.requests, isEmpty);
      await show(desktop.copyWith(headlessTerminal: true));
      await show(desktop.copyWith(headlessFiles: true));
      expect(textures.requests, isEmpty);
      await show(desktop);
      expect(textures.requests, hasLength(1));
      await show(desktop.copyWith(headlessFiles: true));
      expect(textures.releases, 1);
      await show(desktop);
      expect(textures.requests, hasLength(2));
      textures.requests.last.complete(73);
      await tester.pump();
      await tester.pump();
      textures.requests.first.complete(29);
      await tester.pump();
      await tester.pump();
      expect(tester.widget<Texture>(find.byType(Texture)).textureId, 73);
      await show(desktop.copyWith(phase: YqSessionPhase.reconnecting));
      await show(desktop);
      expect(textures.requests, hasLength(2));
      expect(textures.releases, 1);
      await show(desktop.copyWith(phase: YqSessionPhase.error));
      expect(textures.releases, 2);
      await tester.pumpWidget(const SizedBox.shrink());
      expect(textures.releases, 2);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'Escape and click share cancellation and allow retry when unanswered',
    (tester) async {
      var cancels = 0;
      Future<void> show(String peer) => tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: MediaQuery(
              data: const MediaQueryData(disableAnimations: true),
              child: YqConnectTransitionOverlay(
                session: YqSessionState(
                  phase: YqSessionPhase.connecting,
                  peerLabel: peer,
                ),
                onCancel: () => cancels++,
              ),
            ),
          ),
        ),
      );
      await show('A');
      expect(
        tester.widget<BackdropFilter>(find.byType(BackdropFilter)).enabled,
        isFalse,
      );
      await tester.pump(const Duration(seconds: 8));
      await tester.pump();
      expect(find.textContaining('跨网请检查两端的 GNB 状态'), findsOneWidget);
      final button = find.byKey(const Key('connect_cancel_button'));
      await tester.ensureVisible(button);
      await tester.tap(button);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pump();
      expect(cancels, 1);
      expect(find.text('正在取消…'), findsOneWidget);
      await tester.pump(const Duration(seconds: 2));
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      expect(cancels, 2);
      await show('B');
      expect(find.textContaining('连接时间较长'), findsNothing);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      expect(cancels, 3);
      await tester.pumpWidget(const SizedBox.shrink());
    },
  );
}
