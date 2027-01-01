import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';
import 'package:yqdesk_flutter/src/widgets/transfer_progress_window.dart';

const _active = YqTransferItem(
  id: 'a',
  name: '报告.pdf',
  state: YqTransferState.transferring,
  size: 1024,
  doneBytes: 512,
  progress: .5,
  canCancel: true,
  localPath: 'report.pdf',
);

const _done = YqTransferItem(
  id: 'b',
  name: '交付.zip',
  direction: YqTransferDirection.recv,
  state: YqTransferState.done,
  progress: 1,
  size: 1024,
  doneBytes: 1024,
  localPath: r'C:\temp\交付.zip',
  canOpenFolder: true,
);

Finder _key(String value) => find.byKey(Key(value));

Future<YqFfiBridge> _mount(
  WidgetTester tester, {
  bool controlled = false,
  List<YqTransferItem> files = const [],
  VoidCallback? onTap,
}) async {
  final bridge = YqFfiBridge.mock(
    initialState: YqState(
      beingControlled: controlled,
      controlledSession: controlled
          ? const YqControlledSession(startedAtMs: 1, readOnly: false)
          : null,
      controlledTransfers: files,
      session: YqSessionState(
        phase: YqSessionPhase.connected,
        fileSupported: true,
        fileTransfer: YqFileTransferState(transfers: files),
      ),
    ),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(
    MaterialApp(
      theme: controlled ? YqTheme.dark() : YqTheme.light(),
      home: Scaffold(
        body: Stack(
          fit: StackFit.expand,
          children: [
            GestureDetector(behavior: HitTestBehavior.opaque, onTap: onTap),
            TransferProgressWindow(bridge: bridge, controlled: controlled),
          ],
        ),
      ),
    ),
  );
  return bridge;
}

void _update(
  YqFfiBridge bridge,
  List<YqTransferItem> files, {
  YqClipboardSyncState? sync,
}) {
  bridge.setMockState(
    bridge.state.copyWith(
      session: bridge.state.session.copyWith(
        fileTransfer: YqFileTransferState(transfers: files),
        clipboardSync: sync ?? const YqClipboardSyncState(),
      ),
    ),
  );
}

void main() {
  testWidgets(
    'does not reopen history but catches a fast file and opens its location',
    (tester) async {
      const prior = YqTransferItem(
        id: 'prior',
        name: '历史.zip',
        state: YqTransferState.done,
      );
      final bridge = await _mount(tester, files: [prior]);
      expect(_key('transfer_progress_window'), findsNothing);
      _update(bridge, [prior, _done]);
      await tester.pumpAndSettle();
      expect(find.textContaining('历史.zip'), findsNothing);
      expect(find.textContaining('接收 · 交付.zip'), findsOneWidget);
      await tester.tap(_key('progress_open_b'));
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_open_location',
        'path': _done.localPath,
      });
      await tester.tap(_key('transfer_progress_close'));
      await tester.pumpAndSettle();
      _update(bridge, [_done, prior]);
      await tester.pumpAndSettle();
      expect(_key('transfer_progress_window'), findsNothing);
    },
  );

  testWidgets(
    'sending stays non-modal, can minimize, pause and cancel, clears on disconnect',
    (tester) async {
      var taps = 0;
      final bridge = await _mount(
        tester,
        files: [_active],
        onTap: () => taps++,
      );
      expect(find.textContaining('发送 · 报告.pdf'), findsOneWidget);
      expect(find.textContaining('512 B / 1.0 KB'), findsOneWidget);
      await tester.tapAt(const Offset(10, 10));
      expect(taps, 1);
      await tester.tap(_key('transfer_progress_toggle'));
      await tester.pumpAndSettle();
      expect(_key('progress_bar_a'), findsNothing);
      _update(bridge, [_active.copyWith(state: YqTransferState.paused)]);
      await tester.pumpAndSettle();
      expect(find.textContaining('已暂停'), findsOneWidget);
      await tester.tap(_key('transfer_progress_toggle'));
      await tester.pumpAndSettle();
      await tester.tap(_key('progress_cancel_a'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_cancel',
        'id': 'a',
      });
      expect(find.text('用户已取消传输'), findsOneWidget);
      bridge.disconnectSession();
      await tester.pumpAndSettle();
      expect(_key('transfer_progress_window'), findsNothing);
    },
  );

  testWidgets('one clipboard batch shares the engine rows and cancels as one', (
    tester,
  ) async {
    final bridge = await _mount(tester);
    const sync = YqClipboardSyncState(
      phase: 'syncing',
      kind: 'files',
      direction: 'local_to_remote',
      batchId: 7,
      transferIds: ['a'],
      fileCount: 1,
      transferredBytes: 512,
      totalBytes: 1024,
    );
    _update(bridge, [_active], sync: sync);
    await tester.pumpAndSettle();
    expect(find.byType(LinearProgressIndicator), findsOneWidget);
    expect(find.textContaining('报告.pdf'), findsOneWidget);
    expect(find.textContaining('50%'), findsOneWidget);
    await tester.tap(_key('clipboard_sync_cancel_btn'));
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands.last, {'op': 'clipboard_cancel_sync'});
    expect(_key('transfer_progress_window'), findsNothing);
    for (final phase in ['confirm', 'virtual_ready']) {
      expect(
        TransferProgressWindow.handles(sync.copyWith(phase: phase)),
        isFalse,
      );
    }
    expect(
      TransferProgressWindow.handles(sync.copyWith(kind: 'image')),
      isFalse,
    );
    expect(
      TransferProgressWindow.handles(sync.copyWith(canPullResumable: true)),
      isFalse,
    );
  });

  testWidgets(
    'clipboard and regular tasks stay separate and cancel independently',
    (tester) async {
      final bridge = await _mount(tester, files: [_active]);
      const sync = YqClipboardSyncState(
        phase: 'syncing',
        kind: 'files',
        direction: 'remote_to_local',
        batchId: 9,
        transferIds: ['b'],
        fileCount: 1,
        transferredBytes: 512,
        totalBytes: 1024,
      );
      final incoming = _done.copyWith(
        state: YqTransferState.transferring,
        doneBytes: 512,
        progress: .5,
        canCancel: true,
      );
      _update(bridge, [_active, incoming], sync: sync);
      await tester.pumpAndSettle();
      expect(find.byType(LinearProgressIndicator), findsNWidgets(2));
      expect(_key('progress_cancel_a'), findsOneWidget);
      expect(_key('progress_cancel_b'), findsNothing);
      expect(find.textContaining('交付.zip'), findsOneWidget);
      await tester.tap(_key('progress_cancel_a'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_cancel',
        'id': 'a',
      });
      expect(find.text('用户已取消传输'), findsOneWidget);
      await tester.tap(_key('clipboard_sync_cancel_btn'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'clipboard_cancel_sync',
      });
      expect(_key('clipboard_sync_capsule'), findsNothing);
      expect(find.textContaining('交付.zip'), findsNothing);
      expect(find.text('用户已取消传输'), findsOneWidget);
    },
  );

  testWidgets(
    'same-size files are never guessed to belong to a clipboard batch',
    (tester) async {
      final bridge = await _mount(tester);
      const sync = YqClipboardSyncState(
        phase: 'syncing',
        kind: 'files',
        direction: 'local_to_remote',
        batchId: 10,
        fileCount: 1,
        totalBytes: 1024,
      );
      _update(bridge, [_active], sync: sync);
      await tester.pump();
      expect(_key('progress_cancel_a'), findsOneWidget);
      expect(_key('clipboard_sync_cancel_btn'), findsOneWidget);
      expect(find.textContaining('报告.pdf'), findsOneWidget);
      expect(find.textContaining('剪贴板文件'), findsOneWidget);
      await tester.tap(_key('clipboard_sync_cancel_btn'));
      await tester.pumpAndSettle();
      expect(_key('progress_cancel_a'), findsOneWidget);
      expect(_key('clipboard_sync_cancel_btn'), findsNothing);
      final linked = sync.copyWith(batchId: 11, transferIds: ['a']);
      _update(bridge, [
        _active,
      ], sync: YqClipboardSyncState.fromJson(linked.toJson()));
      await tester.pump();
      expect(_key('progress_cancel_a'), findsNothing);
      expect(find.textContaining('报告.pdf'), findsOneWidget);
      _update(bridge, [_active]);
      await tester.pump();
      expect(_key('transfer_progress_window'), findsNothing);
      _update(bridge, [_active.copyWith(state: YqTransferState.failed)]);
      await tester.pump();
      expect(_key('transfer_progress_window'), findsNothing);
    },
  );

  testWidgets(
    'fast clipboard results do not resurface as duplicate engine rows',
    (tester) async {
      final bridge = await _mount(tester);
      const ready = YqClipboardSyncState(
        phase: 'ready',
        kind: 'files',
        direction: 'remote_to_local',
        batchId: 11,
        transferIds: ['b'],
        fileCount: 1,
        doneCount: 1,
        totalBytes: 1024,
        transferredBytes: 1024,
      );
      _update(bridge, [], sync: ready);
      await tester.pump();
      expect(find.textContaining('Ctrl+V'), findsOneWidget);
      await tester.pump(const Duration(seconds: 4));
      _update(bridge, [_done], sync: ready);
      await tester.pump();
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      expect(find.textContaining('交付.zip'), findsOneWidget);
      expect(find.textContaining('Ctrl+V'), findsOneWidget);
      await tester.pump(const Duration(seconds: 3));
      expect(_key('transfer_progress_window'), findsNothing);

      final failed = ready.copyWith(
        phase: 'error',
        batchId: 12,
        transferIds: ['a'],
        message: '文件同步失败',
      );
      _update(bridge, [
        _active.copyWith(state: YqTransferState.failed),
      ], sync: failed);
      await tester.pump();
      await tester.pump(const Duration(seconds: 7));
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      expect(find.text('文件同步失败'), findsOneWidget);
      await tester.tap(_key('clipboard_sync_dismiss_btn'));
      await tester.pumpAndSettle();
      expect(_key('transfer_progress_window'), findsNothing);
    },
  );

  testWidgets(
    'rate ignores completed rows leaving the snapshot and new task baselines',
    (tester) async {
      final bridge = await _mount(tester, files: [_active]);
      await tester.pump(const Duration(milliseconds: 500));
      _update(bridge, [_active.copyWith(doneBytes: 768), _done]);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 500));
      expect(find.textContaining('256 B/s'), findsOneWidget);
      _update(bridge, [_active.copyWith(doneBytes: 896)]);
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      expect(find.textContaining('128 B/s'), findsOneWidget);
    },
  );

  testWidgets(
    'sampling clears on stalls, success fades, failed retries stay visible',
    (tester) async {
      final bridge = await _mount(tester, files: [_active]);
      _update(bridge, [_active.copyWith(doneBytes: 768, progress: .75)]);
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      expect(find.textContaining('256 B/s'), findsOneWidget);
      await tester.pump(const Duration(seconds: 1));
      expect(find.textContaining('256 B/s'), findsNothing);
      _update(bridge, [_active.copyWith(state: YqTransferState.done)]);
      await tester.pump();
      expect(find.textContaining('100%'), findsOneWidget);
      await tester.pump(const Duration(seconds: 7));
      expect(_key('transfer_progress_window'), findsNothing);

      // Even a transfer that fails between snapshots must be reported.
      final failed = _done.copyWith(
        state: YqTransferState.failed,
        error: '目标磁盘空间不足',
      );
      _update(bridge, [failed]);
      await tester.pump();
      await tester.pump(const Duration(seconds: 7));
      expect(find.text('目标磁盘空间不足'), findsOneWidget);
      await tester.tap(_key('transfer_progress_close'));
      await tester.pumpAndSettle();
      _update(bridge, [failed.copyWith(state: YqTransferState.transferring)]);
      await tester.pump();
      expect(_key('progress_bar_b'), findsOneWidget);
    },
  );

  testWidgets('narrow windows scroll without hiding the wrong cancel action', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(240, 320);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final second = _done.copyWith(
      state: YqTransferState.transferring,
      canCancel: true,
      progress: .5,
    );
    final bridge = await _mount(tester, files: [_active, second]);
    expect(find.textContaining('2 项进行中'), findsOneWidget);
    await tester.drag(find.byType(ListView), const Offset(0, -130));
    await tester.pumpAndSettle();
    await tester.tap(_key('progress_cancel_b'));
    await tester.pumpAndSettle();
    expect(bridge.mockDispatchedCommands.last, {
      'op': 'file_cancel',
      'id': 'b',
    });
    expect(find.textContaining('1 项进行中'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets(
    'controlled progress is read only, fits phones and never leaks across sessions',
    (tester) async {
      tester.view.physicalSize = const Size(320, 480);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final bridge = await _mount(tester, controlled: true);
      bridge.setMockState(
        bridge.state.copyWith(controlledTransfers: [_active]),
      );
      await tester.pumpAndSettle();
      expect(_key('progress_bar_a'), findsOneWidget);
      expect(_key('progress_cancel_a'), findsNothing);
      bridge.setMockState(
        bridge.state.copyWith(
          controlledTransfers: [
            _active.copyWith(
              state: YqTransferState.done,
              doneBytes: 1024,
              canOpenFolder: true,
            ),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(_key('progress_open_a'), findsNothing);
      expect(find.textContaining('100%'), findsOneWidget);
      bridge.setMockState(
        bridge.state.copyWith(
          controlledSession: const YqControlledSession(
            startedAtMs: 2,
            readOnly: false,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(_key('transfer_progress_window'), findsNothing);
      bridge.setMockState(
        bridge.state.copyWith(controlledTransfers: [_active]),
      );
      await tester.pumpAndSettle();
      expect(_key('progress_bar_a'), findsOneWidget);
      bridge.setMockState(bridge.state.copyWith(beingControlled: false));
      await tester.pumpAndSettle();
      expect(_key('transfer_progress_window'), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );
}
