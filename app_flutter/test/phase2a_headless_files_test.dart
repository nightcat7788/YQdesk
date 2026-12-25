import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  test(
    'YqSessionState supports headlessFiles in fromJson, copyWith, ==, and hashCode with default false',
    () {
      const defaults = YqSessionState();
      expect(defaults.headlessFiles, isFalse);

      final legacy = YqSessionState.fromJson(const {
        'phase': 'connected',
        'peerLabel': 'LegacyHost',
      });
      expect(legacy.headlessFiles, isFalse);

      final parsedA = YqSessionState.fromJson(const {
        'phase': 'connected',
        'peerLabel': 'FileHost',
        'headlessFiles': true,
        'fileSupported': true,
      });
      final parsedB = YqSessionState.fromJson(const {
        'phase': 'connected',
        'peerLabel': 'FileHost',
        'headlessFiles': true,
        'fileSupported': true,
      });

      expect(parsedA.headlessFiles, isTrue);
      expect(parsedA, equals(parsedB));
      expect(parsedA.hashCode, equals(parsedB.hashCode));

      final exitedHeadless = parsedA.copyWith(headlessFiles: false);
      expect(exitedHeadless.headlessFiles, isFalse);
      expect(exitedHeadless, isNot(equals(parsedA)));
    },
  );

  test(
    'YqFfiBridge.mock simulates connect(headlessFiles: true), setVideoPaused(false) desktop upgrade, and folder fileSend/filePull completion',
    () {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      // Backward-compatible default connect passes headlessFiles: false.
      bridge.clearMockInputLogs();
      final normalRes = bridge.connect(
        target: '619204831',
        code: '',
        permission: 'view',
      );
      expect(normalRes.ok, isTrue);
      expect(bridge.mockDispatchedCommands.last['headlessFiles'], isFalse);
      expect(bridge.mockDispatchedCommands.last['permission'], 'view');
      expect(bridge.state.session.headlessFiles, isFalse);
      expect(bridge.state.session.readOnly, isTrue);

      bridge.disconnectSession();
      bridge.clearMockInputLogs();

      // Headless files connect forces control permission and populates local & remote entries.
      final headlessRes = bridge.connect(
        target: '619204831',
        code: '',
        permission: 'view',
        headlessFiles: true,
      );
      expect(headlessRes.ok, isTrue);
      expect(bridge.mockDispatchedCommands.last['headlessFiles'], isTrue);
      expect(bridge.mockDispatchedCommands.last['permission'], 'control');
      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.state.session.headlessFiles, isTrue);
      expect(bridge.state.session.headlessTerminal, isFalse);
      expect(bridge.state.session.readOnly, isFalse);
      expect(
        bridge.state.session.fileTransfer.localEntries.any((e) => e.isDir),
        isTrue,
      );
      expect(
        bridge.state.session.fileTransfer.remoteEntries.any((e) => e.isDir),
        isTrue,
      );

      // Sending a folder generates a completed send transfer record.
      final localDir = bridge.state.session.fileTransfer.localEntries
          .firstWhere((e) => e.isDir);
      final sendRes = bridge.fileSend([localDir.path]);
      expect(sendRes.ok, isTrue);
      final sentItem = bridge.state.session.fileTransfer.transfers.first;
      expect(sentItem.name, localDir.name);
      expect(sentItem.direction, YqTransferDirection.send);
      expect(sentItem.state, YqTransferState.done);
      expect(sentItem.progress, 1.0);

      // Pulling a remote folder generates a completed receive transfer record.
      final remoteDir = bridge.state.session.fileTransfer.remoteEntries
          .firstWhere((e) => e.isDir);
      final pullRes = bridge.filePull([remoteDir.path]);
      expect(pullRes.ok, isTrue);
      final recvItem = bridge.state.session.fileTransfer.transfers.first;
      expect(recvItem.name, remoteDir.name);
      expect(recvItem.direction, YqTransferDirection.recv);
      expect(recvItem.state, YqTransferState.done);
      expect(recvItem.progress, 1.0);

      // Calling setVideoPaused(false) clears both headlessTerminal and headlessFiles.
      final resumeRes = bridge.setVideoPaused(false);
      expect(resumeRes.ok, isTrue);
      expect(bridge.state.session.headlessFiles, isFalse);
      expect(bridge.state.session.headlessTerminal, isFalse);
    },
  );

  testWidgets(
    'DevicesScreen ⋯ -> 后台文件 connects passwordless peer directly and opens YqPasswordConnectDialog(headlessFiles: true) for unbound LAN peer',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: YqFfiBridge.mock().state.copyWith(
          account: const YqAccountState(
            loggedIn: true,
            username: 'alice',
            thisDeviceBound: true,
            peerCount: 1,
          ),
          devices: const [
            YqDeviceItem(
              id: '619204831',
              name: '设计部渲染主机',
              platform: 'Windows',
              online: true,
              controlled: false,
              accountBound: true,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);
      bridge.refreshLan();

      final pureLan = bridge.state.lanDevices.firstWhere(
        (d) => !d.accountBound,
      );

      tester.view.physicalSize = const Size(1280, 860);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      // Online card preserves 2-CTA layout (远程桌面 + 轻量终端) without front clutter.
      expect(find.byKey(const Key('device_desktop_619204831')), findsOneWidget);
      expect(
        find.byKey(const Key('device_terminal_619204831')),
        findsOneWidget,
      );

      // 1. Account-bound passwordless peer: ⋯ -> 后台文件 connects directly to workbench.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('device_menu_headless_files_619204831')),
        findsOneWidget,
      );
      await tester.tap(
        find.byKey(const Key('device_menu_headless_files_619204831')),
      );
      await tester.pumpAndSettle();

      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.state.session.headlessFiles, isTrue);
      expect(
        find.byKey(const Key('headless_files_workbench')),
        findsOneWidget,
      );
      expect(
        bridge.mockDispatchedCommands.any((c) => c['op'] == 'file_browse_local'),
        isTrue,
      );
      expect(
        bridge.mockDispatchedCommands.any(
          (c) => c['op'] == 'file_browse_remote',
        ),
        isTrue,
      );

      // Disconnect via workbench disconnect button & confirmation dialog.
      await tester.tap(
        find.byKey(const Key('headless_files_disconnect_btn')),
      );
      await tester.pumpAndSettle();
      expect(find.text('断开当前远程连接？'), findsOneWidget);
      await tester.tap(
        find.descendant(
          of: find.byType(AlertDialog),
          matching: find.text('断开连接'),
        ),
      );
      await tester.pumpAndSettle();
      expect(bridge.state.session.phase, YqSessionPhase.idle);

      // 2. Same-account peer when requirePassword is enabled also opens YqPasswordConnectDialog(headlessFiles: true).
      bridge.saveSecurity(
        authCode: true,
        authPrompt: true,
        authDual: false,
        refreshMode: 0,
        accountRequirePassword: true,
      );
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      // Switch to List view to verify List layout card menu also exposes 后台文件.
      await tester.tap(find.byKey(const Key('devices_view_list_btn')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(
        find.byKey(const Key('device_menu_headless_files_619204831')),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(find.textContaining('验证后直接进入免画面后台文件管理'), findsOneWidget);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // Restore grid view and requirePassword: false, then test unbound LAN peer.
      bridge.saveSecurity(
        authCode: true,
        authPrompt: true,
        authDual: false,
        refreshMode: 0,
        accountRequirePassword: false,
      );
      await tester.tap(find.byKey(const Key('devices_view_grid_btn')));
      await tester.pumpAndSettle();

      // 3. Unbound LAN peer: ⋯ -> 后台文件 opens YqPasswordConnectDialog(headlessFiles: true).
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      final pureMoreMenu = find.byKey(Key('device_more_menu_${pureLan.id}'));
      await tester.ensureVisible(pureMoreMenu);
      await tester.tap(pureMoreMenu);
      await tester.pumpAndSettle();

      await tester.tap(
        find.byKey(Key('device_menu_headless_files_${pureLan.id}')),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('password_connect_dialog')), findsOneWidget);
      expect(find.textContaining('验证后直接进入免画面后台文件管理'), findsOneWidget);
      // Read-only permission toggle is hidden because headlessFiles requires control.
      expect(find.text('仅观看'), findsNothing);

      await tester.enterText(
        find.byKey(const Key('password_connect_code_field')),
        '88990011',
      );
      await tester.tap(find.byKey(const Key('password_connect_submit_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.phase, YqSessionPhase.connected);
      expect(bridge.state.session.headlessFiles, isTrue);
      expect(
        find.byKey(const Key('headless_files_workbench')),
        findsOneWidget,
      );
    },
  );

  testWidgets(
    'Wide workbench renders side-by-side dual panes, supports one-click folder send/pull, file drop, and seamless switch to live remote desktop + drawer folder buttons',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 820);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(
        target: '619204831',
        code: '',
        permission: 'control',
        headlessFiles: true,
      );

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('headless_files_workbench')),
        findsOneWidget,
      );
      expect(find.text('免画面后台文件'), findsOneWidget);

      // Wide (>= 820px) displays BOTH local and remote directory panes side by side!
      expect(find.text('项目资料'), findsOneWidget);
      expect(find.text('架构说明.pdf'), findsOneWidget);
      expect(find.text('渲染导出'), findsOneWidget);
      expect(find.text('demo_preview.mp4'), findsOneWidget);

      final localTitleRect = tester.getRect(find.text('项目资料'));
      final remoteTitleRect = tester.getRect(find.text('渲染导出'));
      expect(localTitleRect.left, lessThan(remoteTitleRect.left));

      // One-click folder send button on local folder '项目资料' dispatches file_send without navigating into folder.
      final prevLocalPath = bridge.state.session.fileTransfer.localPath;
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_entry_transfer_项目资料')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.fileTransfer.localPath, prevLocalPath);
      expect(
        bridge.mockDispatchedCommands.last,
        equals({
          'op': 'file_send',
          'paths': [r'C:\Users\Demo\Desktop\项目资料'],
        }),
      );
      expect(
        bridge.state.session.fileTransfer.transfers.any(
          (t) =>
              t.name == '项目资料' &&
              t.direction == YqTransferDirection.send &&
              t.state == YqTransferState.done,
        ),
        isTrue,
      );

      // One-click folder pull button on remote folder '渲染导出' dispatches file_pull without navigating into folder.
      final prevRemotePath = bridge.state.session.fileTransfer.remotePath;
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_entry_transfer_渲染导出')));
      await tester.pumpAndSettle();

      expect(bridge.state.session.fileTransfer.remotePath, prevRemotePath);
      expect(
        bridge.mockDispatchedCommands.last,
        equals({
          'op': 'file_pull',
          'paths': [r'C:\Users\Remote\Desktop\渲染导出'],
        }),
      );
      expect(
        bridge.state.session.fileTransfer.transfers.any(
          (t) =>
              t.name == '渲染导出' &&
              t.direction == YqTransferDirection.recv &&
              t.state == YqTransferState.done,
        ),
        isTrue,
      );

      // Tapping the folder row itself inside local pane still enters the subdirectory.
      bridge.clearMockInputLogs();
      await tester.tap(
        find.descendant(
          of: find.byKey(const Key('headless_files_local_pane')),
          matching: find.text('项目资料'),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        bridge.state.session.fileTransfer.localPath,
        r'C:\Users\Demo\Desktop\项目资料',
      );

      // Creating a remote folder inside right pane works cleanly.
      await tester.tap(find.byKey(const Key('file_remote_mkdir_btn')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const Key('file_remote_mkdir_input')),
        '远端新建目录',
      );
      await tester.tap(find.byKey(const Key('file_remote_mkdir_confirm_btn')));
      await tester.pumpAndSettle();
      expect(find.text('远端新建目录'), findsOneWidget);

      // Dropping a local folder onto the headless workbench window dispatches file_send with mountClipboard: true.
      bridge.clearMockInputLogs();
      bridge.videoTexture.emitDroppedFilesForTest([
        r'C:\Users\Demo\Desktop\交付源码目录',
      ]);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_send',
        'paths': [r'C:\Users\Demo\Desktop\交付源码目录'],
        'mountClipboard': true,
      });
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.byKey(const Key('stream_toast_banner')), findsOneWidget);

      // Seamless upgrade: 切换到远程桌面 calls setVideoPaused(false) and reveals live desktop HUD.
      await tester.tap(
        find.byKey(const Key('headless_files_switch_desktop_btn')),
      );
      await tester.pumpAndSettle();

      expect(bridge.state.session.headlessFiles, isFalse);
      expect(find.byKey(const Key('headless_files_workbench')), findsNothing);
      expect(find.byKey(const Key('stream_hud')), findsOneWidget);

      // Open slide-over FileTransferDrawer (fullScreen: false) and confirm folder transfer button works there too!
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_files')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);
      expect(
        find.byKey(const Key('file_entry_transfer_项目资料')),
        findsOneWidget,
      );
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_entry_transfer_项目资料')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_send',
        'paths': [r'C:\Users\Demo\Desktop\项目资料'],
      });
    },
  );

  testWidgets(
    'Narrow 360x800 viewport folds headless_files_workbench into single-pane tab switcher with zero RenderFlex overflow',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(
        target: '619204831',
        code: '',
        permission: 'control',
        headlessFiles: true,
      );
      // Set a long peer label + active clipboard capsule to stress-test 360x800 layout.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            peerLabel: '超长远端主机名称-生产存储服务器-Node-09',
            clipboardSync: const YqClipboardSyncState(
              phase: 'syncing',
              direction: 'local_to_remote',
              kind: 'files',
              batchId: 3,
              fileCount: 1,
              totalBytes: 10485760,
              transferredBytes: 5242880,
              message: '正在打包并传输文件夹到远端剪贴板',
            ),
          ),
        ),
      );

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pump();
      expect(tester.takeException(), isNull);

      expect(
        find.byKey(const Key('headless_files_workbench')),
        findsOneWidget,
      );
      // Single-pane tabs exist on < 820px.
      expect(find.byKey(const Key('file_tab_local')), findsOneWidget);
      expect(find.byKey(const Key('file_tab_remote')), findsOneWidget);
      expect(find.text('项目资料'), findsOneWidget);

      // Dismiss syncing capsule so animations settle, then switch to Remote tab & toggle mkdir input at 360x800.
      bridge.clipboardCancelSync();
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      await tester.tap(find.byKey(const Key('file_tab_remote')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.text('渲染导出'), findsOneWidget);
      expect(
        find.byKey(const Key('file_entry_transfer_渲染导出')),
        findsOneWidget,
      );

      await tester.tap(find.byKey(const Key('file_remote_mkdir_btn')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('file_remote_mkdir_input')), findsOneWidget);
    },
  );
}
