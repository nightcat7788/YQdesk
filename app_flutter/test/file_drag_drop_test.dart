import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Future<YqFfiBridge> _open(
  WidgetTester tester, {
  bool full = true,
  Size size = const Size(1280, 820),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock();
  addTearDown(bridge.dispose);
  bridge.connect(
    target: '619204831',
    code: '',
    permission: 'control',
    headlessFiles: full,
  );
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  if (!full) {
    await tester.tap(find.byKey(const Key('hud_floating_ball')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('hud_action_files')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('file_tab_remote')));
    await tester.pumpAndSettle();
  }
  bridge.clearMockInputLogs();
  return bridge;
}

final _confirm = find.byKey(const Key('file_drop_confirm'));
final _nativeConfirm = find.byKey(const Key('native_file_drop_confirm'));
final _handle = find.byKey(const Key('transfer_drag_rx'));
const _received = YqTransferItem(
  id: 'rx',
  name: '报告.pdf',
  direction: YqTransferDirection.recv,
  state: YqTransferState.done,
  size: 128,
  doneBytes: 128,
  progress: 1,
  localPath: r'C:\Users\Demo\Downloads\YQdesk\报告 (1).pdf',
  canOpenFolder: true,
);

Future<void> _showItem(
  WidgetTester tester,
  YqFfiBridge bridge, [
  YqTransferItem item = _received,
]) async {
  final session = bridge.state.session;
  bridge.setMockState(
    bridge.state.copyWith(
      session: session.copyWith(
        fileTransfer: session.fileTransfer.copyWith(transfers: [item]),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

Future<void> _dragOut(WidgetTester tester) async {
  await tester.drag(
    _handle,
    const Offset(-40, 5),
    kind: PointerDeviceKind.mouse,
  );
  await tester.pumpAndSettle();
}

Future<void> _drag(WidgetTester tester, String name, String target) async {
  final from = find.text(name).first;
  final to = tester.getCenter(find.byKey(Key(target)));
  await tester.drag(from, to - tester.getCenter(from));
  await tester.pumpAndSettle();
}

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  for (final full in [true, false]) {
    testWidgets(
      'Mouse drag copies the final local file only once (full: $full)',
      (tester) async {
        final calls = <MethodCall>[];
        final result = Completer<String>();
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          const MethodChannel('com.yqdesk/video_texture'),
          (call) async {
            if (call.method == 'ensureTexture') return 77;
            if (call.method != 'startFileDrag') return null;
            calls.add(call);
            return result.future;
          },
        );
        final bridge = await _open(
          tester,
          full: full,
          size: full ? const Size(1280, 820) : const Size(720, 760),
        );
        await _showItem(tester, bridge);
        expect(find.byTooltip('打开所在文件夹'), findsOneWidget);
        await tester.tap(_handle, kind: PointerDeviceKind.mouse);
        final secondary = await tester.startGesture(
          tester.getCenter(_handle),
          kind: PointerDeviceKind.mouse,
          buttons: kSecondaryMouseButton,
        );
        await secondary.moveBy(const Offset(25, 0));
        await secondary.up();
        await tester.drag(_handle, const Offset(-30, 0));
        expect(calls, isEmpty);
        await _dragOut(tester);
        await _dragOut(tester);
        expect(calls.single.arguments, {
          'path': _received.localPath,
          'receiveDir': bridge.state.session.fileTransfer.receiveDir,
          'expectedSize': _received.size,
        });
        bridge.videoTexture.emitDroppedFilesForTest([_received.localPath]);
        await tester.pumpAndSettle();
        expect(_nativeConfirm, findsNothing);
        result.complete('copied');
        await tester.pumpAndSettle();
        expect(find.textContaining('已接收复制请求'), findsOneWidget);
        expect(
          bridge.mockDispatchedCommands.where((m) => m['op'] == 'file_send'),
          isEmpty,
        );
      },
      variant: windows,
    );
  }

  testWidgets('Closing the drawer cancels the pending Windows drag', (
    tester,
  ) async {
    final result = Completer<String>();
    final calls = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('com.yqdesk/video_texture'),
      (call) async {
        if (call.method == 'ensureTexture') return 77;
        if (call.method.endsWith('FileDrag')) calls.add(call.method);
        return call.method == 'startFileDrag' ? result.future : null;
      },
    );
    final bridge = await _open(tester, full: false, size: const Size(720, 760));
    await _showItem(tester, bridge);
    await _dragOut(tester);
    await tester.tap(find.byKey(const Key('file_drawer_close_btn')));
    await tester.pumpAndSettle();
    expect(calls, ['startFileDrag', 'cancelFileDrag']);
    result.complete('copied');
    await tester.pumpAndSettle();
    expect(find.textContaining('已接收复制请求'), findsNothing);
  }, variant: windows);

  testWidgets('Never drag sent, partial, failed or folder rows', (
    tester,
  ) async {
    final bridge = await _open(tester);
    for (final item in [
      _received.copyWith(state: YqTransferState.waiting),
      _received.copyWith(state: YqTransferState.transferring),
      _received.copyWith(state: YqTransferState.failed),
      _received.copyWith(doneBytes: 127),
      _received.copyWith(error: '校验未通过'),
      _received.copyWith(isFolder: true),
      YqTransferItem.fromJson({..._received.toJson(), 'direction': 'send'}),
      YqTransferItem.fromJson({..._received.toJson(), 'localPath': ''}),
    ]) {
      await _showItem(tester, bridge, item);
      expect(_handle, findsNothing);
    }
    await _showItem(
      tester,
      bridge,
      YqTransferItem.fromJson({
        ..._received.toJson(),
        'size': 0,
        'doneBytes': 0,
      }),
    );
    expect(_handle, findsOneWidget);
  }, variant: windows);

  testWidgets('Only Windows offers a drag source', (tester) async {
    final bridge = await _open(tester);
    await _showItem(tester, bridge);
    expect(_handle, findsNothing);
    expect(find.byTooltip('打开所在文件夹'), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Cancel and missing source leave the original queue unchanged', (
    tester,
  ) async {
    final bridge = await _open(tester);
    await _showItem(tester, bridge);
    var result = 'cancelled';
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('com.yqdesk/video_texture'),
      (call) async => call.method == 'startFileDrag' ? result : null,
    );
    await _dragOut(tester);
    expect(find.textContaining('已接收复制请求'), findsNothing);
    result = 'missing';
    await _dragOut(tester);
    expect(find.textContaining('文件已移动或删除'), findsOneWidget);
    expect(bridge.state.session.fileTransfer.transfers, [_received]);
    expect(bridge.mockDispatchedCommands, isEmpty);
  }, variant: windows);

  testWidgets(
    'Screen changes, reconnects and revocation invalidate file gestures',
    (tester) async {
      final bridge = await _open(tester);
      await _showItem(tester, bridge);
      final original = bridge.state;
      final session = original.session;
      late Completer<String> drag;
      final calls = <String>[];
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('com.yqdesk/video_texture'),
        (call) async {
          if (call.method == 'startFileDrag' ||
              call.method == 'cancelFileDrag') {
            calls.add(call.method);
          }
          return call.method == 'startFileDrag' ? drag.future : null;
        },
      );
      for (final changed in [
        session.copyWith(readOnly: true),
        session.copyWith(fileSupported: false),
        session.copyWith(phase: YqSessionPhase.reconnecting),
        session.copyWith(
          displays: [
            YqDisplayInfo.fromJson({'id': 88, 'active': true}),
          ],
        ),
      ]) {
        void invalidate() {
          bridge.setMockState(original.copyWith(session: changed));
          bridge.setMockState(original);
        }

        final press = await tester.startGesture(
          tester.getCenter(_handle),
          kind: PointerDeviceKind.mouse,
        );
        invalidate();
        await press.moveBy(const Offset(20, 0));
        await press.up();
        await tester.pumpAndSettle();
        expect(calls, isEmpty);
        drag = Completer<String>();
        await _dragOut(tester);
        invalidate();
        drag.complete('copied');
        await tester.pumpAndSettle();
        expect(calls, ['startFileDrag', 'cancelFileDrag']);
        expect(find.textContaining('已接收复制请求'), findsNothing);
        calls.clear();
        bridge.videoTexture.emitDroppedFilesForTest([r'C:\Demo\文件.txt']);
        await tester.pumpAndSettle();
        expect(_nativeConfirm, findsOneWidget);
        invalidate();
        await tester.pumpAndSettle();
        expect(_nativeConfirm, findsNothing);
      }
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'file_send'),
        isEmpty,
      );
    },
    variant: windows,
  );

  testWidgets(
    'Windows inbound drop confirms device and actual destination once',
    (tester) async {
      final bridge = await _open(tester);
      final original = bridge.state;
      const paths = [r'C:\Demo\设计稿.fig'];
      for (final session in [
        original.session.copyWith(readOnly: true),
        original.session.copyWith(phase: YqSessionPhase.reconnecting),
        original.session.copyWith(fileSupported: false),
      ]) {
        bridge.setMockState(original.copyWith(session: session));
        bridge.videoTexture.emitDroppedFilesForTest(paths);
        bridge.setMockState(original);
        await tester.pumpAndSettle();
        expect(_nativeConfirm, findsNothing);
      }
      bridge.videoTexture.emitDroppedFilesForTest(paths);
      await tester.pumpAndSettle();
      expect(find.textContaining('接收设备'), findsOneWidget);
      expect(find.textContaining('远端接收目录'), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(_nativeConfirm, findsNothing);
      bridge.setMockState(
        original.copyWith(
          session: original.session.copyWith(clipboardOn: false),
        ),
      );
      bridge.videoTexture.emitDroppedFilesForTest(paths);
      bridge.videoTexture.emitDroppedFilesForTest([r'C:\Demo\second.txt']);
      await tester.pumpAndSettle();
      final sent = bridge.mockDispatchedCommands.where(
        (m) => m['op'] == 'file_send',
      );
      expect(sent, isEmpty);
      await tester.tap(_nativeConfirm);
      await tester.pumpAndSettle();
      expect(sent.single, {'op': 'file_send', 'paths': paths});
      expect(find.textContaining('Ctrl+V'), findsNothing);
    },
    variant: windows,
  );

  testWidgets('Picker rejects same-name reconnects and revoked file access', (
    tester,
  ) async {
    final bridge = await _open(tester);
    final original = bridge.state;
    final session = original.session;
    late Completer<List<String>> selected;
    var pickerCalls = 0;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('com.yqdesk/video_texture'),
      (call) async {
        if (call.method != 'pickFiles') return null;
        pickerCalls++;
        return selected.future;
      },
    );
    const paths = [r'C:\Demo\design_spec.fig'];
    final nextAttempt = YqConnectionTrace.tryParse({
      'attemptId': '98765432',
      'events': [
        {'elapsedMs': 0, 'stage': 'start'},
      ],
    })!;
    selected = Completer<List<String>>();
    final pending = bridge.pickAndSendFiles();
    bridge.setMockState(original.copyWith(connectionTrace: nextAttempt));
    selected.complete(paths);
    expect(await pending, isNull);
    bridge.setMockState(original);

    for (final revoked in [
      session.copyWith(fileSupported: false),
      session.copyWith(readOnly: true),
      session.copyWith(phase: YqSessionPhase.reconnecting),
      session.copyWith(
        pinAlert: const YqPinAlert(
          peerId: '619204831',
          expectedKey: 'old',
          actualKey: 'new',
        ),
      ),
    ]) {
      selected = Completer<List<String>>();
      final transfer = bridge.pickAndSendFiles();
      bridge.setMockState(original.copyWith(session: revoked));
      bridge.setMockState(original);
      selected.complete(paths);
      expect(await transfer, isNull);
      bridge.setMockState(original.copyWith(session: revoked));
      final before = pickerCalls;
      expect(await bridge.pickAndSendFiles(), isNull);
      expect(pickerCalls, before);
      bridge.setMockState(original);
    }
    expect(
      bridge.mockDispatchedCommands.where((m) => m['op'] == 'file_send'),
      isEmpty,
    );
    selected = Completer<List<String>>()..complete(paths);
    expect((await bridge.pickAndSendFiles())?.ok, isTrue);
    expect(
      bridge.mockDispatchedCommands.where((m) => m['op'] == 'file_send'),
      hasLength(1),
    );
  });

  testWidgets('Both panes require confirmation, then queue a single transfer', (
    tester,
  ) async {
    final bridge = await _open(tester);
    const localPane = 'headless_files_local_pane';
    const remotePane = 'headless_files_remote_pane';
    await _drag(tester, '架构说明.pdf', localPane);
    expect(_confirm, findsNothing);
    await _drag(tester, '渲染导出', localPane);
    expect(
      find.textContaining(bridge.state.session.fileTransfer.receiveDir),
      findsWidgets,
    );
    expect(find.textContaining('整个文件夹'), findsOneWidget);
    expect(bridge.mockDispatchedCommands, isEmpty);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(_confirm, findsNothing);
    expect(bridge.mockDispatchedCommands, isEmpty);

    await _drag(tester, '渲染导出', localPane);
    await tester.tap(_confirm);
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands.single, {
      'op': 'file_pull',
      'paths': [r'C:\Users\Remote\Desktop\渲染导出'],
    });
    bridge.clearMockInputLogs();
    await _drag(tester, '架构说明.pdf', remotePane);
    expect(find.textContaining('远端接收目录'), findsOneWidget);
    expect(bridge.mockDispatchedCommands, isEmpty);
    await tester.tap(_confirm);
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands.single, {
      'op': 'file_send',
      'paths': [r'C:\Users\Demo\Desktop\架构说明.pdf'],
    });
    expect(
      bridge.state.session.fileTransfer.transfers.map((e) => e.direction),
      containsAll([YqTransferDirection.send, YqTransferDirection.recv]),
    );
  });

  testWidgets(
    'A changed peer or lost authorization invalidates a pending drop',
    (tester) async {
      final bridge = await _open(tester);
      const queue = 'file_queue_drop_zone';
      await _drag(tester, '渲染导出', queue);
      expect(_confirm, findsOneWidget);
      // Disconnect and enter a same-name session before the next UI frame.
      final original = bridge.state;
      bridge.setMockState(original.copyWith(session: const YqSessionState()));
      bridge.setMockState(original);
      await tester.pumpAndSettle();
      expect(_confirm, findsNothing);
      await _drag(tester, '渲染导出', queue);
      expect(_confirm, findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(peerLabel: 'Another host'),
        ),
      );
      await tester.pumpAndSettle();
      expect(_confirm, findsNothing);
      await _drag(tester, '渲染导出', queue);
      expect(_confirm, findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(readOnly: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(_confirm, findsNothing);
      await _drag(tester, '渲染导出', queue);
      expect(_confirm, findsNothing);
      expect(
        bridge.mockDispatchedCommands.where((m) => m['op'] == 'file_pull'),
        isEmpty,
      );
    },
  );

  testWidgets(
    'Remote files can be pulled into the queue of a live desktop drawer',
    (tester) async {
      final bridge = await _open(
        tester,
        full: false,
        size: const Size(1024, 640),
      );
      await _drag(tester, 'demo_preview.mp4', 'file_queue_drop_zone');
      expect(_confirm, findsOneWidget);
      await tester.tap(_confirm);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.single, {
        'op': 'file_pull',
        'paths': [r'C:\Users\Remote\Desktop\demo_preview.mp4'],
      });
    },
  );

  for (final full in [true, false]) {
    testWidgets(
      'Narrow tab can long-press and drag to the visible queue (full: $full)',
      (tester) async {
        final bridge = await _open(
          tester,
          full: full,
          size: const Size(360, 800),
        );
        if (full) {
          await tester.tap(find.byKey(const Key('file_tab_remote')));
          await tester.pumpAndSettle();
        }
        expect(find.textContaining('长按拖到此处'), findsOneWidget);
        final pointer = await tester.startGesture(
          tester.getCenter(find.text('渲染导出').first),
        );
        await tester.pump(const Duration(milliseconds: 620));
        await pointer.moveTo(
          tester.getCenter(find.byKey(const Key('file_queue_drop_zone'))),
        );
        await tester.pump();
        await pointer.up();
        await tester.pumpAndSettle();
        await tester.tap(_confirm);
        await tester.pumpAndSettle();
        expect(
          bridge.mockDispatchedCommands.where((m) => m['op'] == 'file_pull'),
          hasLength(1),
        );
      },
    );
  }

  testWidgets(
    'Native drops respect disabled clipboard and indicate actual destination',
    (tester) async {
      final bridge = await _open(tester);
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(clipboardOn: false),
        ),
      );
      await tester.pumpAndSettle();
      bridge.videoTexture.emitDroppedFilesForTest([r'C:\Demo\design_spec.fig']);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.single, {
        'op': 'file_send',
        'paths': [r'C:\Demo\design_spec.fig'],
      });
      expect(find.textContaining('已排队发送到远端接收目录'), findsOneWidget);
      expect(find.textContaining('Ctrl+V'), findsNothing);
    },
  );
}
