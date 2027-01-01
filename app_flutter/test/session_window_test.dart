import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/screens/home_shell.dart';
import 'package:yqdesk_flutter/src/screens/stream_screen.dart';

class _View extends TestFlutterView {
  _View(TestFlutterView parent)
    : super(
        view: parent,
        platformDispatcher: parent.platformDispatcher,
        display: parent.display,
      );
  @override
  int get viewId => 42;
}

class _Windows extends YqVideoTextureChannel {
  _Windows(TestFlutterView parent) : sessionView = _View(parent);
  @override
  final TestFlutterView sessionView;
  final actions = <String>[];
  bool available = true;
  Completer<bool>? pending;

  @override
  Future<bool> sessionWindowAction(String action) async {
    actions.add(action);
    if (action.startsWith('open:') && pending != null) return pending!.future;
    return available;
  }
}

void main() {
  test('connection tickets never become visible window titles', () {
    expect(
      YqSessionState.fromJson({'peerLabel': 'YQ1.private-ticket'}).peerLabel,
      '远程桌面',
    );
  });

  const session = YqSessionState(
    phase: YqSessionPhase.connected,
    peerLabel: '工作电脑',
    sessionTime: '02:16',
  );
  late _Windows channel;
  late YqFfiBridge bridge;

  Future<void> start(WidgetTester tester) async {
    tester.view.physicalSize = const Size(1220, 780);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    channel = _Windows(tester.view);
    bridge = YqFfiBridge.mock(videoTextureChannel: channel);
    addTearDown(bridge.dispose);
    await tester.pumpWidget(YqDeskApp(bridge: bridge, role: YqWindowRole.home));
    await tester.pump();
  }

  testWidgets(
    'an old approval cannot grant access to an identical new request',
    (tester) async {
      await start(tester);
      void receive(String id) {
        final prompt = YqPromptRequest.fromJson({
          'requestId': id,
          'text': '工作电脑请求连接',
          'trustOffered': true,
        });
        bridge.setMockState(bridge.state.copyWith(prompt: prompt));
      }

      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
      receive('0001');
      expect(channel.actions, ['home']);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      await tester.tap(find.text('记住并信任该设备'));
      await tester.pumpAndSettle();
      final approve = tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, '允许控制桌面'))
          .onPressed!;
      receive('0001');
      receive('0002');
      await tester.pumpAndSettle();
      expect(channel.actions, ['home', 'home']);
      approve();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'prompt_answer',
        'requestId': '0001',
        'decision': 'control',
        'trust': true,
      });
      expect(bridge.state.prompt?.requestId, '0002');
      expect(bridge.state.beingControlled, isFalse);
      await tester.tap(find.text('仅允许观看'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'prompt_answer',
        'requestId': '0002',
        'decision': 'view',
        'trust': false,
      });
      expect(find.text('收到远程协助请求'), findsNothing);
      expect(channel.actions, ['home', 'home']);
    },
  );

  testWidgets('a withdrawn prompt and failed focus leave the session open', (
    tester,
  ) async {
    await start(tester);
    bridge.setMockState(bridge.state.copyWith(session: session));
    await tester.pumpAndSettle();
    channel.available = false;
    bridge.setMockState(
      bridge.state.copyWith(
        prompt: const YqPromptRequest(
          requestId: 'request-a',
          text: '工作电脑请求连接',
          trustOffered: false,
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('收到远程协助请求'), findsOneWidget);
    bridge.setMockState(bridge.state.copyWith(clearPrompt: true));
    await tester.pumpAndSettle();
    expect(find.text('收到远程协助请求'), findsNothing);
    expect(
      bridge.answerPrompt('control', requestId: 'request-a', trust: false).ok,
      isFalse,
    );
    expect(bridge.state.beingControlled, isFalse);
    expect(channel.actions, ['open:1', 'ready', 'show']);
    expect(bridge.managingSessionWindow, isTrue);
    expect(bridge.state.session.isActive, isTrue);
    bridge.disconnectSession();
    await tester.pump();
  });

  testWidgets(
    'home keeps selection, restores one window and requests confirmation',
    (tester) async {
      await start(tester);
      final home = tester.state(find.byType(HomeShell));
      bridge.connect(
        target: '123456789',
        code: 'private-code',
        permission: 'view',
        preview: true,
      );
      await tester.pump();
      await tester.pump();
      await tester.pump();
      expect(channel.actions, ['open:1', 'ready']);
      expect(find.byType(StreamScreen), findsOneWidget);
      expect(View.of(tester.element(find.byType(StreamScreen))).viewId, 42);
      bridge.setMockState(bridge.state.copyWith(session: session));
      await tester.pump();
      expect(tester.state(find.byType(HomeShell)), same(home));
      expect(find.textContaining('正在控制  工作电脑  02:16'), findsOneWidget);
      expect(
        bridge.connect(target: 'other', code: '', permission: 'control').ok,
        isFalse,
      );
      final banner = find.byKey(const Key('session_window_banner'));
      for (final action in ['显示远控窗口', '断开']) {
        await tester.tap(
          find.descendant(of: banner, matching: find.text(action)),
        );
        await tester.pump();
      }
      expect(channel.actions.skip(2), ['show', 'disconnect']);
      expect(bridge.state.session.isActive, isTrue);
      bridge.disconnectSession();
      await tester.pump();
      expect(channel.actions.last, 'close');
      expect(find.byKey(const Key('session_window_banner')), findsNothing);
      bridge.connect(
        target: 'YQ1.private-ticket',
        code: '',
        permission: 'control',
      );
      await tester.pump();
      expect(channel.actions.where((action) => action.startsWith('open:')), [
        'open:1',
        'open:1',
      ]);
      expect(channel.actions.join(), isNot(contains('private-ticket')));
      expect(find.textContaining('private-ticket'), findsNothing);
      bridge.disconnectSession();
      await tester.pump();
    },
  );

  for (final failure in ['unavailable', 'timeout', 'failed']) {
    testWidgets('falls back to the live desktop on $failure', (tester) async {
      await start(tester);
      channel.available = failure != 'unavailable';
      if (channel.available) channel.pending = Completer<bool>();
      bridge.setMockState(bridge.state.copyWith(session: session));
      if (failure == 'failed') channel.onSessionWindow!('failed');
      await tester.pump(const Duration(seconds: 11));
      await tester.pump();
      expect(channel.actions.last, 'close');
      expect(bridge.managingSessionWindow, isFalse);
      expect(find.byType(StreamScreen), findsOneWidget);
      expect(bridge.state.session.isActive, isTrue);
      bridge.disconnectSession();
      await tester.pump();
      expect(find.byType(HomeShell), findsOneWidget);
    });
  }

  testWidgets('headless sessions stay in the workbench', (tester) async {
    await start(tester);
    bridge.setMockState(
      bridge.state.copyWith(session: session.copyWith(headlessFiles: true)),
    );
    await tester.pump();
    expect(channel.actions, isEmpty);
    expect(find.byType(StreamScreen), findsOneWidget);
    bridge.disconnectSession();
    await tester.pump();
  });

  testWidgets('child reports the first frame and never shows the device list', (
    tester,
  ) async {
    await start(tester);
    bridge.setMockState(bridge.state.copyWith(session: session));
    await tester.pump();
    await tester.pump();
    await tester.pump();
    expect(channel.actions, ['open:1', 'ready']);
    expect(find.byType(StreamScreen), findsOneWidget);
    expect(find.byTooltip('返回设备（保持连接）'), findsOneWidget);
    tester.widget<StreamScreen>(find.byType(StreamScreen)).onShowHome!();
    expect(channel.actions, ['open:1', 'ready', 'home']);
    expect(bridge.state.session.isActive, isTrue);
    bridge.disconnectSession();
    await tester.pump();
    expect(find.byType(StreamScreen), findsNothing);
    expect(find.byType(HomeShell), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
