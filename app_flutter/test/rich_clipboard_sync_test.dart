import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

YqState _connectedStreamState({
  YqClipboardSyncState clipboardSync = const YqClipboardSyncState(),
}) {
  return YqState(
    deviceName: 'YQ-WORKSTATION',
    deviceId: '482910635',
    session: YqSessionState(
      phase: YqSessionPhase.connected,
      peerLabel: '设计部渲染主机 (619 204 831)',
      signal: YqSignalLevel.good,
      width: 1920,
      height: 1080,
      fps: 60,
      rttMs: 9,
      bitrateKbps: 6400,
      fileSupported: true,
      clipboardOn: true,
      clipboardSync: clipboardSync,
      fileTransfer: const YqFileTransferState(
        receiveDir: r'C:\Users\Demo\Downloads\YQdesk',
      ),
    ),
  );
}

void main() {
  test('YqClipboardSyncState parses JSON strictly, falls back safely to idle, and implements copyWith/==/hashCode', () {
    // Missing clipboardSync in legacy session payload falls back to idle.
    final legacy = YqState.fromJson(const {
      'deviceId': '482910635',
      'session': {'phase': 'connected', 'clipboardOn': true},
    });
    expect(legacy.session.clipboardSync, const YqClipboardSyncState());
    expect(legacy.session.clipboardSync.phase, 'idle');
    expect(legacy.session.clipboardSync.direction, 'none');
    expect(legacy.session.clipboardSync.kind, 'none');
    expect(legacy.session.clipboardSync.transferIds, isEmpty);
    expect(legacy.session.clipboardSync.isVisible, isFalse);
    expect(legacy.session.clipboardSync.progress, 0.0);

    // Unknown enum strings and negative numbers normalize safely.
    final malformed = YqClipboardSyncState.fromJson(const {
      'phase': 'UNKNOWN_PHASE',
      'direction': 'sideways',
      'kind': 'folder',
      'batchId': -3,
      'transferIds': [null, 123, ''],
      'fileCount': -1,
      'doneCount': -2,
      'totalBytes': -100,
      'transferredBytes': -50,
    });
    expect(malformed.phase, 'idle');
    expect(malformed.direction, 'none');
    expect(malformed.kind, 'none');
    expect(malformed.batchId, 0);
    expect(malformed.transferIds, isEmpty);
    expect(malformed.fileCount, 0);
    expect(malformed.totalBytes, 0);
    expect(malformed.isVisible, isFalse);

    // Full contract payload matching Rust ClipboardSyncSnapshot camelCase fields.
    final parsed = YqState.fromJson(const {
      'session': {
        'phase': 'connected',
        'clipboardSync': {
          'phase': 'syncing',
          'direction': 'remote_to_local',
          'kind': 'files',
          'batchId': 42,
          'transferIds': ['transfer-1', 'transfer-2'],
          'fileCount': 4,
          'doneCount': 2,
          'totalBytes': 104857600,
          'transferredBytes': 52428800,
          'message': '正在拉取远端剪贴板文件',
          'primaryPath': r'C:\Users\Demo\Downloads\YQdesk\assets.zip',
        },
      },
    }).session.clipboardSync;

    expect(parsed.isVisible, isTrue);
    expect(parsed.isSyncing, isTrue);
    expect(parsed.isRemoteToLocal, isTrue);
    expect(parsed.kind, 'files');
    expect(parsed.batchId, 42);
    expect(parsed.transferIds, ['transfer-1', 'transfer-2']);
    expect(parsed.fileCount, 4);
    expect(parsed.doneCount, 2);
    expect(parsed.totalBytes, 104857600);
    expect(parsed.transferredBytes, 52428800);
    expect(parsed.progress, closeTo(0.5, 1e-6));
    expect(parsed.message, '正在拉取远端剪贴板文件');
    expect(parsed.primaryPath, r'C:\Users\Demo\Downloads\YQdesk\assets.zip');

    final cloned = YqClipboardSyncState.fromJson(parsed.toJson());
    expect(cloned, equals(parsed));
    expect(cloned.hashCode, equals(parsed.hashCode));
    expect(parsed.copyWith(transferIds: const []), isNot(equals(parsed)));

    final ready = parsed.copyWith(phase: 'ready');
    expect(ready, isNot(equals(parsed)));
    expect(ready.progress, 1.0);
  });

  test('YqFfiBridge.mock keeps default initialState idle and supports backward-compatible fileSend mountClipboard flag', () {
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);

    expect(bridge.state.session.clipboardSync.phase, 'idle');
    expect(bridge.state.session.clipboardSync.isVisible, isFalse);

    bridge.setMockState(_connectedStreamState());
    bridge.clearMockInputLogs();

    // Default fileSend (e.g. from FileTransferDrawer) omits mountClipboard.
    final normalRes = bridge.fileSend([r'C:\Demo\doc.pdf']);
    expect(normalRes.ok, isTrue);
    expect(bridge.mockDispatchedCommands.last, {
      'op': 'file_send',
      'paths': [r'C:\Demo\doc.pdf'],
    });
    expect(
      bridge.mockDispatchedCommands.last.containsKey('mountClipboard'),
      isFalse,
    );
    expect(bridge.state.session.clipboardSync.phase, 'idle');

    // Drag-drop fileSend with mountClipboard: true attaches flag and enters syncing.
    final mountedRes = bridge.fileSend([
      r'C:\Demo\archive.7z',
    ], mountClipboard: true);
    expect(mountedRes.ok, isTrue);
    expect(bridge.mockDispatchedCommands.last, {
      'op': 'file_send',
      'paths': [r'C:\Demo\archive.7z'],
      'mountClipboard': true,
    });
    expect(bridge.state.session.clipboardSync.phase, 'syncing');
    expect(bridge.state.session.clipboardSync.direction, 'local_to_remote');
    final tasks = bridge.state.session.fileTransfer.transfers;
    final archive = tasks.singleWhere((item) => item.name == 'archive.7z');
    expect(bridge.state.session.clipboardSync.transferIds, [archive.id]);
    expect(bridge.clipboardCancelSync().ok, isTrue);
    final after = bridge.state.session.fileTransfer.transfers;
    expect(
      after.singleWhere((item) => item.id == archive.id).isActive,
      isFalse,
    );
    expect(
      after.singleWhere((item) => item.name == 'doc.pdf').isActive,
      isTrue,
    );
  });

  testWidgets(
    'desktop preview retains clipboard actions and yields to approval dialogs',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);
      bridge.connect(
        target: '619204831',
        code: '',
        permission: 'view',
        preview: true,
      );
      const confirm = YqClipboardSyncState(
        phase: 'confirm',
        direction: 'remote_to_local',
        kind: 'files',
        batchId: 91,
        fileCount: 1,
        totalBytes: 1024,
      );
      bridge.setMockState(_connectedStreamState(clipboardSync: confirm));
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      Finder key(String name) => find.byKey(Key(name));
      expect(key('live_device_overview'), findsOneWidget);
      expect(key('clipboard_sync_confirm_btn').hitTestable(), findsOneWidget);
      final virtual = confirm.copyWith(
        phase: 'virtual_ready',
        canPullResumable: true,
      );
      bridge.setMockState(_connectedStreamState(clipboardSync: virtual));
      await tester.pumpAndSettle();
      expect(key('clipboard_sync_dismiss_btn').hitTestable(), findsOneWidget);
      await tester.tap(key('clipboard_sync_resumable_pull_btn'));
      await tester.pumpAndSettle();
      expect(key('live_device_overview'), findsOneWidget);
      expect(key('transfer_progress_window'), findsOneWidget);
      expect(key('clipboard_sync_cancel_btn'), findsOneWidget);
      final active = bridge.state;
      expect(active.session.clipboardSync.transferIds, [
        active.session.fileTransfer.transfers.single.id,
      ]);
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      bridge.setMockState(
        active.copyWith(
          session: active.session.copyWith(
            pinAlert: const YqPinAlert(
              peerId: '619204831',
              expectedKey: 'a',
              actualKey: 'b',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(key('transfer_progress_window'), findsNothing);
      expect(find.text('远端设备公钥已变更'), findsOneWidget);
      bridge.setMockState(
        active.copyWith(
          prompt: const YqPromptRequest(text: '等待授权', trustOffered: false),
        ),
      );
      await tester.pumpAndSettle();
      expect(key('transfer_progress_window'), findsNothing);
      bridge.setMockState(active);
      await tester.pumpAndSettle();
      expect(key('live_device_overview'), findsOneWidget);
      expect(key('clipboard_sync_cancel_btn').hitTestable(), findsOneWidget);
    },
  );

  testWidgets(
    'StreamScreen capsule lifecycle: confirm -> syncing -> ready (open location) -> dismiss',
    (WidgetTester tester) async {
      const targetPath = r'C:\Users\Demo\Downloads\YQdesk\render_pack.7z';
      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          clipboardSync: const YqClipboardSyncState(
            phase: 'confirm',
            direction: 'remote_to_local',
            kind: 'files',
            batchId: 7,
            fileCount: 3,
            totalBytes: 120 * 1024 * 1024,
            message: '远端剪贴板包含 3 个大文件（120.0 MB）',
            primaryPath: targetPath,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. Confirm state (remote_to_local -> 拉取到本地剪贴板).
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.textContaining('120.0 MB'), findsOneWidget);
      expect(
        find.descendant(
          of: find.byKey(const Key('clipboard_sync_confirm_btn')),
          matching: find.text('拉取到本地剪贴板'),
        ),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('clipboard_sync_dismiss_btn')),
        findsOneWidget,
      );

      // Verify local_to_remote confirm button copy switches to 同步到远端剪贴板.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: bridge.state.session.clipboardSync.copyWith(
              direction: 'local_to_remote',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        find.descendant(
          of: find.byKey(const Key('clipboard_sync_confirm_btn')),
          matching: find.text('同步到远端剪贴板'),
        ),
        findsOneWidget,
      );

      // Restore remote_to_local and tap confirm -> transitions to syncing.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: bridge.state.session.clipboardSync.copyWith(
              direction: 'remote_to_local',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('clipboard_sync_confirm_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_confirm_sync'}),
      );
      expect(bridge.state.session.clipboardSync.phase, 'syncing');
      expect(
        find.byKey(const Key('clipboard_sync_progress_bar')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('clipboard_sync_cancel_btn')),
        findsOneWidget,
      );
      expect(find.textContaining('0/3 个文件'), findsOneWidget);

      // 2. Transition syncing -> ready (remote_to_local with primaryPath).
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'ready',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 7,
              fileCount: 3,
              doneCount: 3,
              totalBytes: 120 * 1024 * 1024,
              transferredBytes: 120 * 1024 * 1024,
              message: '已同步 3 个文件到本地剪贴板',
              primaryPath: targetPath,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.textContaining('Ctrl+V'), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsOneWidget,
      );

      // Tap 打开位置 -> dispatches file_open_location with primaryPath.
      await tester.tap(find.byKey(const Key('clipboard_sync_open_loc_btn')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_open_location',
        'path': targetPath,
      });

      // Tap dismiss -> dispatches clipboard_dismiss and hides capsule.
      await tester.tap(find.byKey(const Key('clipboard_sync_dismiss_btn')));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_dismiss'}),
      );
      expect(bridge.state.session.clipboardSync.phase, 'idle');
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsNothing);
    },
  );

  testWidgets(
    'StreamScreen capsule supports syncing -> cancel and error -> dismiss transitions',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          clipboardSync: const YqClipboardSyncState(
            phase: 'syncing',
            direction: 'local_to_remote',
            kind: 'files',
            batchId: 11,
            fileCount: 2,
            doneCount: 1,
            totalBytes: 40 * 1024 * 1024,
            transferredBytes: 20 * 1024 * 1024,
            message: '正在同步 2 个文件到远端剪贴板',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.textContaining('50%'), findsOneWidget);

      // Cancel syncing batch.
      await tester.tap(find.byKey(const Key('clipboard_sync_cancel_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_cancel_sync'}),
      );
      expect(bridge.state.session.clipboardSync.phase, 'idle');
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsNothing);

      // Inject error state (e.g. skipped pure folder) and dismiss.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'error',
              direction: 'local_to_remote',
              kind: 'files',
              batchId: 12,
              message: '已跳过纯文件夹，剪贴板仅支持普通文件跨机复制',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.textContaining('已跳过纯文件夹'), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_dismiss_btn')),
        findsOneWidget,
      );

      await tester.tap(find.byKey(const Key('clipboard_sync_dismiss_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_dismiss'}),
      );
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsNothing);
    },
  );

  testWidgets(
    'Dropping files waits for the clipboard mount before Ctrl+V guidance; narrow 360x800 has zero overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(initialState: _connectedStreamState());
      addTearDown(bridge.dispose);

      // Run directly in narrow 360x800 viewport to guard against RenderFlex overflow!
      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // 1. OS file drop -> dispatches file_send with mountClipboard: true.
      bridge.clearMockInputLogs();
      bridge.videoTexture.emitDroppedFilesForTest([
        r'C:\Demo\design_spec.fig',
        r'C:\Demo\hero_shot.png',
      ]);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_send',
        'paths': [r'C:\Demo\design_spec.fig', r'C:\Demo\hero_shot.png'],
        'mountClipboard': true,
      });
      expect(find.byKey(const Key('stream_toast_banner')), findsOneWidget);
      expect(find.textContaining('远端确认后可粘贴'), findsOneWidget);
      expect(find.textContaining('不支持时保存到远端接收目录'), findsOneWidget);
      expect(find.textContaining('Ctrl+V'), findsNothing);
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);

      Rect capsuleRect = tester.getRect(
        find.byKey(const Key('clipboard_sync_capsule')),
      );
      expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
      expect(capsuleRect.right, lessThanOrEqualTo(360.0));

      // 2. Verify confirm state with long filename/message on 360x800.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'confirm',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 99,
              fileCount: 18,
              totalBytes: 640 * 1024 * 1024,
              message: '检测到远端剪贴板包含 18 个超大工程文件（640.0 MB），点击确认后拉取到本地系统剪贴板',
              primaryPath: r'C:\Users\Demo\Downloads\YQdesk\very_long_project_archive_2026_final_v2.7z',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      capsuleRect = tester.getRect(
        find.byKey(const Key('clipboard_sync_capsule')),
      );
      expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
      expect(capsuleRect.right, lessThanOrEqualTo(360.0));

      // 3. Verify ready state with 打开位置 button on 360x800.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'ready',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 99,
              fileCount: 18,
              doneCount: 18,
              totalBytes: 640 * 1024 * 1024,
              transferredBytes: 640 * 1024 * 1024,
              message: '18 个大文件已写入本地剪贴板，可在任意资源管理器直接 Ctrl+V 粘贴',
              primaryPath: r'C:\Users\Demo\Downloads\YQdesk\very_long_project_archive_2026_final_v2.7z',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsOneWidget,
      );
      capsuleRect = tester.getRect(
        find.byKey(const Key('clipboard_sync_capsule')),
      );
      expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
      expect(capsuleRect.right, lessThanOrEqualTo(360.0));

      // 4. Verify error state with long message on 360x800.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'error',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 100,
              message: '磁盘剩余空间不足或目标文件被占用，无法完成跨机剪贴板文件同步，请清理后重试',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      capsuleRect = tester.getRect(
        find.byKey(const Key('clipboard_sync_capsule')),
      );
      expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
      expect(capsuleRect.right, lessThanOrEqualTo(360.0));
    },
  );
}
