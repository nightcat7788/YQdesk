import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const int _kGiB = 1024 * 1024 * 1024;
const int _kTiB = 1024 * 1024 * 1024 * 1024;

bool _isForbiddenPurpleOrIndigo(Color color) {
  if (color.a == 0) return false;
  const bannedExact = <int>{
    0xFF6366F1,
    0xFF4F46E5,
    0xFF8B5CF6,
    0xFF7C3AED,
    0xFF9D74F7,
    0xFFC4B5FD,
    0xFF6D28D9,
    0xFFA855F7,
  };
  if (bannedExact.contains(color.toARGB32())) return true;
  final hsl = HSLColor.fromColor(color);
  return hsl.saturation > 0.22 && hsl.hue >= 246.0 && hsl.hue <= 322.0;
}

YqState _connectedStreamState({
  bool headlessFiles = false,
  List<YqTransferItem> transfers = const [],
  YqClipboardSyncState clipboardSync = const YqClipboardSyncState(),
}) {
  final temp = YqFfiBridge.mock();
  temp.connect(
    target: '619204831',
    code: '',
    permission: 'control',
    headlessFiles: headlessFiles,
  );
  final base = temp.state;
  temp.dispose();
  return base.copyWith(
    session: base.session.copyWith(
      phase: YqSessionPhase.connected,
      peerLabel: 'UltraWorkstation',
      readOnly: false,
      fileSupported: true,
      clipboardOn: true,
      headlessFiles: headlessFiles,
      headlessTerminal: false,
      fileTransfer: base.session.fileTransfer.copyWith(
        receiveDir: r'C:\Users\Demo\Downloads\YQdesk',
        transfers: transfers,
      ),
      clipboardSync: clipboardSync,
    ),
  );
}

void main() {
  test(
    'YqTransferItem & YqClipboardSyncState parse JSON with safe defaults, round-trip, and format >= 1024 GiB as TB',
    () {
      // 1. Omitted flags infer canPause/canResume from state and default canRetry/isFolder to false.
      final transferringDefault = YqTransferItem.fromJson(const {
        'id': 'tx-1',
        'name': 'dataset.tar',
        'direction': 'send',
        'state': 'transferring',
        'size': _kTiB,
        'doneBytes': 512 * _kGiB,
      });
      expect(transferringDefault.canPause, isTrue);
      expect(transferringDefault.canResume, isFalse);
      expect(transferringDefault.canRetry, isFalse);
      expect(transferringDefault.isFolder, isFalse);
      expect(transferringDefault.progress, closeTo(0.5, 1e-6));

      final pausedDefault = YqTransferItem.fromJson(const {
        'id': 'tx-2',
        'name': 'backup.iso',
        'direction': 'recv',
        'state': 'paused',
        'size': _kTiB,
        'doneBytes': 256 * _kGiB,
      });
      expect(pausedDefault.canPause, isFalse);
      expect(pausedDefault.canResume, isTrue);
      expect(pausedDefault.canRetry, isFalse);
      expect(pausedDefault.isFolder, isFalse);

      // 2. Explicit flags override inferred defaults and round-trip cleanly.
      final explicitFolder = YqTransferItem.fromJson(const {
        'id': 'tx-folder',
        'name': 'huge-dataset-dir',
        'direction': 'recv',
        'state': 'failed',
        'stateLabel': '连接中断',
        'size': _kTiB,
        'doneBytes': 384 * _kGiB,
        'canCancel': false,
        'canPause': false,
        'canResume': false,
        'canRetry': true,
        'isFolder': true,
        'error': '网络抖动，支持从断点重试',
      });
      expect(explicitFolder.canRetry, isTrue);
      expect(explicitFolder.isFolder, isTrue);
      expect(explicitFolder.canPause, isFalse);
      expect(explicitFolder.canResume, isFalse);
      final roundTrippedTransfer = YqTransferItem.fromJson(
        explicitFolder.toJson(),
      );
      expect(roundTrippedTransfer, equals(explicitFolder));
      expect(roundTrippedTransfer.hashCode, equals(explicitFolder.hashCode));
      expect(
        explicitFolder.copyWith(canRetry: false, isFolder: false).isFolder,
        isFalse,
      );

      // 3. YqClipboardSyncState defaults and explicit canPullResumable + truncated.
      final legacyClip = YqClipboardSyncState.fromJson(const {
        'phase': 'virtual_ready',
        'direction': 'remote_to_local',
        'kind': 'files',
        'batchId': 7,
        'fileCount': 3,
        'totalBytes': 1024 * 1024,
      });
      expect(legacyClip.canPullResumable, isFalse);
      expect(legacyClip.truncated, isFalse);

      final ultraClip = YqClipboardSyncState.fromJson(const {
        'phase': 'error',
        'direction': 'remote_to_local',
        'kind': 'files',
        'batchId': 9,
        'fileCount': 4200,
        'totalBytes': _kTiB,
        'canPullResumable': true,
        'truncated': true,
        'message': '复制条目超过 2,048 项上限，已截断',
      });
      expect(ultraClip.canPullResumable, isTrue);
      expect(ultraClip.truncated, isTrue);
      final roundTrippedClip = YqClipboardSyncState.fromJson(
        ultraClip.toJson(),
      );
      expect(roundTrippedClip, equals(ultraClip));
      expect(roundTrippedClip.hashCode, equals(ultraClip.hashCode));
      expect(
        ultraClip.copyWith(canPullResumable: false).canPullResumable,
        isFalse,
      );

      // 4. Byte formatting handles >= 1024 GiB cleanly as TB.
      expect(formatYqBytes(0), '0 B');
      expect(formatYqBytes(512), '512 B');
      expect(formatYqBytes(1536), '1.5 KB');
      expect(formatYqBytes(10 * 1024 * 1024), '10.0 MB');
      expect(formatYqBytes(512 * _kGiB), '512.00 GB');
      expect(formatYqBytes(_kTiB), '1.00 TB');
      expect(formatYqBytes(_kTiB + 512 * _kGiB), '1.50 TB');
    },
  );

  testWidgets(
    'Pause -> Resume -> Failed Retry preserves doneBytes breakpoint in both side drawer and headlessFiles workbench',
    (WidgetTester tester) async {
      const doneCheckpoint = 400 * _kGiB;
      final initialTransfer = YqTransferItem(
        id: 'ultra-1',
        name: 'models-archive',
        direction: YqTransferDirection.recv,
        state: YqTransferState.transferring,
        stateLabel: '传输中',
        size: _kTiB,
        doneBytes: doneCheckpoint,
        progress: doneCheckpoint / _kTiB,
        localPath: r'C:\Users\Demo\Downloads\YQdesk\models-archive',
        canCancel: true,
        canPause: true,
        canResume: false,
        canRetry: false,
        isFolder: true,
      );

      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          headlessFiles: false,
          transfers: [initialTransfer],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Open side FileTransferDrawer via floating HUD ball.
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_files')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);
      expect(
        find.byKey(const Key('transfer_folder_icon_ultra-1')),
        findsOneWidget,
      );
      expect(find.textContaining('1.00 TB'), findsOneWidget);
      expect(find.byKey(const Key('transfer_pause_ultra-1')), findsOneWidget);
      expect(find.byKey(const Key('transfer_resume_ultra-1')), findsNothing);
      expect(find.byKey(const Key('transfer_retry_ultra-1')), findsNothing);

      // 1. Pause in side drawer.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('transfer_pause_ultra-1')));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'file_pause', 'id': 'ultra-1'}),
      );
      expect(
        bridge.state.session.fileTransfer.transfers.first.state,
        YqTransferState.paused,
      );
      expect(
        bridge.state.session.fileTransfer.transfers.first.doneBytes,
        doneCheckpoint,
      );
      expect(find.byKey(const Key('transfer_pause_ultra-1')), findsNothing);
      expect(find.byKey(const Key('transfer_resume_ultra-1')), findsOneWidget);

      // 2. Resume in side drawer.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('transfer_resume_ultra-1')));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'file_resume', 'id': 'ultra-1'}),
      );
      expect(
        bridge.state.session.fileTransfer.transfers.first.state,
        YqTransferState.transferring,
      );
      expect(
        bridge.state.session.fileTransfer.transfers.first.doneBytes,
        doneCheckpoint,
      );
      expect(find.byKey(const Key('transfer_pause_ultra-1')), findsOneWidget);

      // 3. Switch to headlessFiles full-screen workbench and test Failed -> Retry preserving doneBytes.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            headlessFiles: true,
            fileTransfer: bridge.state.session.fileTransfer.copyWith(
              transfers: [
                bridge.state.session.fileTransfer.transfers.first.copyWith(
                  state: YqTransferState.failed,
                  stateLabel: '连接中断',
                  error: '网络断开，可断点重试',
                  canCancel: false,
                  canPause: false,
                  canResume: false,
                  canRetry: true,
                ),
              ],
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('headless_files_workbench')), findsOneWidget);
      expect(
        find.byKey(const Key('transfer_folder_icon_ultra-1')),
        findsOneWidget,
      );
      expect(find.byKey(const Key('transfer_retry_ultra-1')), findsOneWidget);

      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('transfer_retry_ultra-1')));
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'file_retry', 'id': 'ultra-1'}),
      );
      final retried = bridge.state.session.fileTransfer.transfers.first;
      expect(retried.state, YqTransferState.transferring);
      expect(retried.doneBytes, doneCheckpoint);
      expect(retried.canPause, isTrue);
      expect(retried.canRetry, isFalse);
      expect(find.byKey(const Key('transfer_pause_ultra-1')), findsOneWidget);
      expect(find.byKey(const Key('transfer_retry_ultra-1')), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'Smart Dual-Mode clipboard capsule renders resumable pull pill in > 2 GiB virtual_ready and > 2,048 truncated error states and dispatches clipboard_pull_resumable',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          clipboardSync: const YqClipboardSyncState(
            phase: 'virtual_ready',
            direction: 'remote_to_local',
            kind: 'files',
            batchId: 42,
            fileCount: 2,
            totalBytes: 3 * _kGiB,
            canPullResumable: true,
            truncated: false,
            primaryPath: r'C:\Remote\BigModel.gguf',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. > 2 GiB virtual_ready shows the resumable pull pill.
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
        findsOneWidget,
      );
      expect(find.text('断点续传拉取'), findsOneWidget);

      bridge.clearMockInputLogs();
      await tester.tap(
        find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
      );
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_pull_resumable'}),
      );
      expect(bridge.state.session.clipboardSync.phase, 'syncing');
      expect(bridge.state.session.fileTransfer.transfers, isNotEmpty);
      expect(
        bridge.state.session.fileTransfer.transfers.first.id,
        'mock-clip-resumable-42',
      );
      expect(
        find.byKey(const Key('clipboard_sync_progress_bar')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
        findsNothing,
      );

      // 2. > 2,048 truncated error state also renders the resumable pull pill and dispatches cleanly.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'error',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 43,
              fileCount: 5120,
              totalBytes: _kTiB,
              canPullResumable: true,
              truncated: true,
              message: '远端目录含 5,120 项超过虚拟剪贴板上限',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.textContaining('1.00 TB'), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
        findsOneWidget,
      );

      bridge.clearMockInputLogs();
      await tester.tap(
        find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
      );
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'clipboard_pull_resumable'}),
      );
      expect(bridge.state.session.clipboardSync.phase, 'syncing');
      expect(
        bridge.state.session.fileTransfer.transfers.first.isFolder,
        isTrue,
      );
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'Zero layout overflow at 360x800 and 1280x800 in Light & Dark themes with COLOR_HSL_VIOLATIONS = 0',
    (WidgetTester tester) async {
      // Verify all newly introduced accent colors satisfy COLOR_HSL_VIOLATIONS = 0.
      const newAccentColors = <Color>[
        Color(0xFFFBBF24), // dark folder & pause amber
        Color(0xFFD97706), // light folder & pause amber
        Color(0xFF34D399), // dark resume emerald
        Color(0xFF059669), // light resume emerald
        Color(0xFF38BDF8), // dark retry sky
        Color(0xFF0284C7), // light retry sky
        Color(0x2E06B6D4), // resumable pill cyan bg
        Color(0xFF67E8F9), // resumable pill cyan fg
        Color(0x8810B981), // resumable pill emerald border
      ];
      for (final c in newAccentColors) {
        expect(
          _isForbiddenPurpleOrIndigo(c),
          isFalse,
          reason:
              'Color 0x${c.toARGB32().toRadixString(16).toUpperCase()} violates COLOR_HSL_VIOLATIONS = 0',
        );
      }

      final transfers = <YqTransferItem>[
        const YqTransferItem(
          id: 't-pause',
          name: 'very-long-1tb-training-checkpoint-folder-20261227',
          direction: YqTransferDirection.recv,
          state: YqTransferState.transferring,
          stateLabel: '传输中',
          size: _kTiB,
          doneBytes: 512 * _kGiB,
          progress: 0.5,
          canCancel: true,
          canPause: true,
          isFolder: true,
        ),
        const YqTransferItem(
          id: 't-resume',
          name: 'paused-dataset-bundle.tar.zst',
          direction: YqTransferDirection.send,
          state: YqTransferState.paused,
          stateLabel: '已暂停',
          size: 256 * _kGiB,
          doneBytes: 128 * _kGiB,
          progress: 0.5,
          canCancel: true,
          canResume: true,
        ),
        const YqTransferItem(
          id: 't-retry',
          name: 'interrupted-repo-tree',
          direction: YqTransferDirection.recv,
          state: YqTransferState.failed,
          stateLabel: '失败',
          size: _kTiB,
          doneBytes: 768 * _kGiB,
          progress: 0.75,
          error: '传输中断，保留断点 768.00 GB',
          canRetry: true,
          canOpenFolder: true,
          isFolder: true,
        ),
      ];

      for (final themeMode in const [ThemeMode.dark, ThemeMode.light]) {
        for (final viewport in const [Size(360, 800), Size(1280, 800)]) {
          final bridge = YqFfiBridge.mock(
            initialState: _connectedStreamState(
              headlessFiles: true,
              transfers: transfers,
              clipboardSync: const YqClipboardSyncState(
                phase: 'confirm',
                direction: 'remote_to_local',
                kind: 'files',
                batchId: 99,
                fileCount: 3200,
                totalBytes: _kTiB,
                canPullResumable: true,
                truncated: true,
                message: '远端复制了 3,200 个文件（1.00 TB），支持断点续传拉取',
              ),
            ),
          );

          tester.view.physicalSize = viewport;
          tester.view.devicePixelRatio = 1.0;

          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();

          expect(
            tester.takeException(),
            isNull,
            reason:
                'Unexpected layout overflow in $themeMode at ${viewport.width}x${viewport.height}',
          );

          final capsuleFinder = find.byKey(const Key('clipboard_sync_capsule'));
          expect(capsuleFinder, findsOneWidget);
          final capsuleRect = tester.getRect(capsuleFinder);
          expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
          expect(capsuleRect.right, lessThanOrEqualTo(viewport.width));

          expect(
            find.byKey(const Key('clipboard_sync_resumable_pull_btn')),
            findsOneWidget,
          );
          expect(
            find.byKey(const Key('clipboard_sync_confirm_btn')),
            findsOneWidget,
          );
          expect(
            find.byKey(const Key('transfer_pause_t-pause')),
            findsOneWidget,
          );
          expect(
            find.byKey(const Key('transfer_folder_icon_t-pause')),
            findsOneWidget,
          );
          final queueScrollable = find.descendant(
            of: find.byKey(const Key('file_queue_list')),
            matching: find.byType(Scrollable),
          );
          await tester.scrollUntilVisible(
            find.byKey(const Key('transfer_resume_t-resume')),
            80,
            scrollable: queueScrollable,
          );
          expect(
            find.byKey(const Key('transfer_resume_t-resume')),
            findsOneWidget,
          );
          await tester.scrollUntilVisible(
            find.byKey(const Key('transfer_retry_t-retry')),
            80,
            scrollable: queueScrollable,
          );
          expect(
            find.byKey(const Key('transfer_retry_t-retry')),
            findsOneWidget,
          );
          expect(tester.takeException(), isNull);

          await tester.pumpWidget(const SizedBox.shrink());
          await tester.pumpAndSettle();
          bridge.dispose();
        }
      }
      tester.view.reset();
    },
  );
}
