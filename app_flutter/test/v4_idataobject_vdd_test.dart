import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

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
  test(
    'YqVddState.busy and YqClipboardSyncState virtual_ready serialize cleanly with safe defaults, copyWith, ==, and hashCode',
    () {
      // 1. Legacy VDD payload omitting busy defaults to false.
      final legacyVdd = YqState.fromJson(const {
        'vdd': {
          'supported': true,
          'installed': false,
          'backend': '',
          'statusMessage': '',
        },
      }).vdd;
      expect(legacyVdd.busy, isFalse);

      // 2. Active VDD download/install payload with busy: true round-trips cleanly.
      final busyVdd = YqState.fromJson(const {
        'vdd': {
          'supported': true,
          'installed': false,
          'busy': true,
          'backend': 'MttVDD',
          'statusMessage': '正在下载并校验 SHA-256 驱动包…',
        },
      }).vdd;
      expect(busyVdd.supported, isTrue);
      expect(busyVdd.installed, isFalse);
      expect(busyVdd.busy, isTrue);
      expect(busyVdd.backend, 'MttVDD');
      expect(busyVdd.statusMessage, '正在下载并校验 SHA-256 驱动包…');

      final roundTrippedVdd = YqVddState.fromJson(busyVdd.toJson());
      expect(roundTrippedVdd, equals(busyVdd));
      expect(roundTrippedVdd.hashCode, equals(busyVdd.hashCode));
      expect(busyVdd.copyWith(busy: false), isNot(equals(busyVdd)));

      // 3. YqClipboardSyncState phase == 'virtual_ready' parses strictly and marks isVisible.
      final virtualClip = YqState.fromJson(const {
        'session': {
          'phase': 'connected',
          'clipboardSync': {
            'phase': ' VIRTUAL_READY ',
            'direction': 'remote_to_local',
            'kind': 'files',
            'batchId': 19,
            'fileCount': 6,
            'doneCount': 0,
            'totalBytes': 4294967296,
            'transferredBytes': 0,
            'message': '远端文件已就绪 · 按 Ctrl+V 按需流式粘贴',
            'primaryPath': '',
          },
        },
      }).session.clipboardSync;

      expect(virtualClip.phase, 'virtual_ready');
      expect(virtualClip.isVirtualReady, isTrue);
      expect(virtualClip.isVisible, isTrue);
      expect(virtualClip.isReady, isFalse);
      expect(virtualClip.isSyncing, isFalse);
      expect(virtualClip.isConfirm, isFalse);
      expect(virtualClip.isError, isFalse);
      expect(virtualClip.progress, 0.0);
      expect(virtualClip.primaryPath, isEmpty);

      final roundTrippedClip = YqClipboardSyncState.fromJson(
        virtualClip.toJson(),
      );
      expect(roundTrippedClip, equals(virtualClip));
      expect(roundTrippedClip.hashCode, equals(virtualClip.hashCode));
      expect(
        virtualClip.copyWith(phase: 'syncing', transferredBytes: 1024),
        isNot(equals(virtualClip)),
      );
    },
  );

  testWidgets(
    'SettingsScreen > 常规 VDD card disables install & refresh buttons with spinner while busy, surfaces SHA-256 errors, and transitions to ready',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();

      // Subtitle describes offline-first + SHA-256 verified signed MttVDD online download.
      expect(
        find.textContaining('本地离线包优先，缺失时自动下载 SHA-256 校验的开源签名 MttVDD 驱动'),
        findsOneWidget,
      );

      // 1. Enter busy state (downloading / verifying SHA-256 / pnputil installing).
      bridge.setMockState(
        bridge.state.copyWith(
          vdd: const YqVddState(
            supported: true,
            installed: false,
            busy: true,
            backend: 'MttVDD',
            statusMessage: '本地未检出离线包，正在在线下载并校验 SHA-256 驱动包…',
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 120));

      final installBtnFinder = find.byKey(const Key('vdd_install_btn'));
      final refreshBtnFinder = find.byKey(const Key('vdd_refresh_btn'));
      expect(installBtnFinder, findsOneWidget);
      expect(refreshBtnFinder, findsOneWidget);

      // Both buttons are disabled (onPressed == null) and install button displays spinner + anti-double-click label.
      expect(
        tester.widget<ButtonStyleButton>(installBtnFinder).onPressed,
        isNull,
      );
      expect(
        tester.widget<ButtonStyleButton>(refreshBtnFinder).onPressed,
        isNull,
      );
      expect(
        find.descendant(
          of: installBtnFinder,
          matching: find.byType(CircularProgressIndicator),
        ),
        findsOneWidget,
      );
      expect(find.text('正在下载/安装…'), findsOneWidget);
      expect(
        tester.widget<YqStatusBanner>(
          find.byKey(const Key('vdd_status_banner')),
        ).kind,
        YqNetworkStatusKind.info,
      );

      // Tapping disabled buttons dispatches nothing; bridge mock also guards concurrent calls.
      bridge.clearMockInputLogs();
      await tester.ensureVisible(installBtnFinder);
      await tester.tap(installBtnFinder, warnIfMissed: false);
      await tester.tap(refreshBtnFinder, warnIfMissed: false);
      await tester.pump();
      expect(bridge.mockDispatchedCommands, isEmpty);
      expect(bridge.vddInstall().ok, isFalse);
      expect(bridge.vddRefresh().ok, isFalse);

      // 2. SHA-256 mismatch / failure unlocks buttons and renders error banner.
      bridge.setMockState(
        bridge.state.copyWith(
          vdd: const YqVddState(
            supported: true,
            installed: false,
            busy: false,
            backend: '',
            statusMessage: '驱动包 SHA-256 指纹不匹配，已阻断安装并清理临时文件',
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(
        tester.widget<ButtonStyleButton>(installBtnFinder).onPressed,
        isNotNull,
      );
      expect(
        tester.widget<ButtonStyleButton>(refreshBtnFinder).onPressed,
        isNotNull,
      );
      expect(find.text('安装驱动'), findsOneWidget);
      expect(
        tester.widget<YqStatusBanner>(
          find.byKey(const Key('vdd_status_banner')),
        ).kind,
        YqNetworkStatusKind.error,
      );

      // 3. Successful install hides install button and marks MttVDD ready.
      bridge.clearMockInputLogs();
      await tester.tap(installBtnFinder);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.last['op'], 'vdd_install');
      expect(bridge.state.vdd.installed, isTrue);
      expect(bridge.state.vdd.busy, isFalse);
      expect(find.text('已就绪 · MttVDD'), findsOneWidget);
      expect(find.byKey(const Key('vdd_install_btn')), findsNothing);
      expect(
        tester.widget<YqStatusBanner>(
          find.byKey(const Key('vdd_status_banner')),
        ).kind,
        YqNetworkStatusKind.ok,
      );
    },
  );

  testWidgets(
    'StreamScreen capsule virtual_ready -> syncing -> ready lifecycle omits invalid open-location button when primaryPath is empty',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          clipboardSync: const YqClipboardSyncState(
            phase: 'virtual_ready',
            direction: 'remote_to_local',
            kind: 'files',
            batchId: 31,
            fileCount: 5,
            totalBytes: 3 * 1024 * 1024 * 1024,
            message: '',
            primaryPath: '',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. virtual_ready state: emerald/cyan ready capsule, item count + default zero-preallocation subline, NO open-location button.
      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(find.textContaining('远端文件已挂入剪贴板（5 项'), findsOneWidget);
      expect(
        find.text('按 Ctrl+V 即可按需流式粘贴，零预占本地空间'),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsNothing,
      );
      expect(
        find.byKey(const Key('clipboard_sync_progress_bar')),
        findsNothing,
      );
      expect(
        find.byKey(const Key('clipboard_sync_dismiss_btn')),
        findsOneWidget,
      );

      // Custom message from Rust FFI overrides subline cleanly while keeping headline crisp.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: bridge.state.session.clipboardSync.copyWith(
              message: '远端目录与文件已挂载 IDataObject，按 Ctrl+V 实时拉流',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        find.text('远端目录与文件已挂载 IDataObject，按 Ctrl+V 实时拉流'),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsNothing,
      );

      // 2. Explorer presses Ctrl+V -> transitions to syncing with live progress bar.
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'syncing',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 31,
              fileCount: 5,
              doneCount: 2,
              totalBytes: 200 * 1024 * 1024,
              transferredBytes: 100 * 1024 * 1024,
              message: '正在按需流式粘贴远端文件…',
              primaryPath: '',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('clipboard_sync_progress_bar')),
        findsOneWidget,
      );
      expect(
        tester
            .widget<LinearProgressIndicator>(
              find.byKey(const Key('clipboard_sync_progress_bar')),
            )
            .value,
        closeTo(0.5, 1e-6),
      );
      expect(find.textContaining('2/5 个文件'), findsOneWidget);
      expect(find.textContaining('50%'), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_cancel_btn')),
        findsOneWidget,
      );

      // 3. On-demand IStream paste completes -> phase: 'ready' with empty primaryPath MUST NOT render open-location button!
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(
              phase: 'ready',
              direction: 'remote_to_local',
              kind: 'files',
              batchId: 31,
              fileCount: 5,
              doneCount: 5,
              totalBytes: 200 * 1024 * 1024,
              transferredBytes: 200 * 1024 * 1024,
              message: '已完成 5 项远端文件按需流式粘贴（可继续 Ctrl+V 粘贴）',
              primaryPath: '   ',
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('clipboard_sync_capsule')), findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsNothing,
      );
      expect(
        find.byKey(const Key('clipboard_sync_dismiss_btn')),
        findsOneWidget,
      );

      // Dismiss capsule -> returns to idle.
      bridge.clearMockInputLogs();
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
    'Narrow 360x800 viewport renders virtual_ready capsule and busy VDD card with zero overflow in Light & Dark themes',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock(
        initialState: _connectedStreamState(
          clipboardSync: const YqClipboardSyncState(
            phase: 'virtual_ready',
            direction: 'remote_to_local',
            kind: 'files',
            batchId: 88,
            fileCount: 128,
            totalBytes: 18 * 1024 * 1024 * 1024,
            message: '按 Ctrl+V 即可按需流式粘贴完整目录树，零预占本地磁盘空间',
            primaryPath: '',
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final capsuleFinder = find.byKey(const Key('clipboard_sync_capsule'));
      expect(capsuleFinder, findsOneWidget);
      expect(
        find.byKey(const Key('clipboard_sync_open_loc_btn')),
        findsNothing,
      );
      final capsuleRect = tester.getRect(capsuleFinder);
      expect(capsuleRect.left, greaterThanOrEqualTo(0.0));
      expect(capsuleRect.right, lessThanOrEqualTo(360.0));

      // Switch to SettingsScreen > 常规 with vdd.busy == true on 360x800.
      bridge.disconnectSession();
      bridge.setMockState(
        bridge.state.copyWith(
          vdd: const YqVddState(
            supported: true,
            installed: false,
            busy: true,
            backend: 'MttVDD',
            statusMessage: '正在在线下载开源签名 MttVDD 26.12.3 驱动包并执行 SHA-256 完整性校验…',
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 250));
      expect(tester.takeException(), isNull);

      await tester.tap(
        find.descendant(
          of: find.byKey(const Key('mobile_navigation_bar')),
          matching: find.text('设置'),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 250));
      expect(tester.takeException(), isNull);

      expect(find.byKey(const Key('settings_vdd_card')), findsOneWidget);
      await tester.ensureVisible(find.byKey(const Key('vdd_install_btn')));
      await tester.pump();
      expect(tester.takeException(), isNull);

      // Toggle dark/light theme on 360x800 while busy spinner is active.
      await tester.tap(find.byKey(const Key('mobile_theme_toggle')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 250));
      expect(tester.takeException(), isNull);
    },
  );
}
