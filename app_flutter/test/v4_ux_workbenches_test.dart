import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';

import 'support/desktop_texture.dart';

void main() {
  setUp(mockDesktopTexture);
  String? installMockClipboard() {
    String? copied;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
          if (call.method == 'Clipboard.setData') {
            final args = call.arguments;
            if (args is Map) {
              copied = args['text']?.toString();
            }
            return null;
          }
          if (call.method == 'Clipboard.getData') {
            return <String, dynamic>{'text': copied ?? ''};
          }
          return null;
        });
    return copied;
  }

  testWidgets(
    'File workbench & drawer support interactive path breadcrumbs, double-click folder entry, instant filename filter with strict FocusNode isolation, and copy-path feedback',
    (WidgetTester tester) async {
      String? lastCopiedText;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments;
              if (args is Map) {
                lastCopiedText = args['text']?.toString();
              }
              return null;
            }
            if (call.method == 'Clipboard.getData') {
              return <String, dynamic>{'text': lastCopiedText ?? ''};
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, null);
      });

      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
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

      expect(find.byKey(const Key('headless_files_workbench')), findsOneWidget);
      expect(find.byKey(const Key('file_local_breadcrumbs')), findsOneWidget);
      expect(find.byKey(const Key('file_remote_breadcrumbs')), findsOneWidget);

      // 1. Double-click folder row enters subdirectory cleanly without duplicate RPC spam.
      final folderRow = find.descendant(
        of: find.byKey(const Key('file_local_browser_list')),
        matching: find.text('项目资料'),
      );
      bridge.clearMockInputLogs();
      await tester.tap(folderRow);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.tap(folderRow);
      await tester.pumpAndSettle();

      expect(
        bridge.state.session.fileTransfer.localPath,
        r'C:\Users\Demo\Desktop\项目资料',
      );
      final browseCalls = bridge.mockDispatchedCommands
          .where((c) => c['op'] == 'file_browse_local')
          .toList();
      expect(browseCalls.length, 1);

      // 2. Interactive breadcrumb jump: C: (0) > Users (1) > Demo (2) > Desktop (3) > 项目资料 (4).
      // Tapping 'Users' (crumb 1) jumps directly back to C:\Users!
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_local_crumb_1')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.fileTransfer.localPath, r'C:\Users');
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_browse_local',
        'path': r'C:\Users',
      });

      // Tapping root drive 'C:' (crumb 0) normalizes to 'C:\'.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_local_crumb_0')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.fileTransfer.localPath, r'C:\');

      // 3. Copy path button copies current path and shows emerald check for 1.5s.
      await tester.tap(find.byKey(const Key('file_local_copy_path_btn')));
      await tester.pump();
      expect(lastCopiedText, r'C:\');
      expect(
        find.descendant(
          of: find.byKey(const Key('file_local_copy_path_btn')),
          matching: find.byIcon(Icons.check_rounded),
        ),
        findsOneWidget,
      );
      await tester.pump(const Duration(milliseconds: 1600));
      await tester.pumpAndSettle();
      expect(
        find.descendant(
          of: find.byKey(const Key('file_local_copy_path_btn')),
          matching: find.byIcon(Icons.copy_rounded),
        ),
        findsOneWidget,
      );

      // 4. Switch to live remote desktop and open slide-over FileTransferDrawer.
      await tester.tap(
        find.byKey(const Key('headless_files_switch_desktop_btn')),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_files')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);

      // 5. Instant filter narrows visible entries AND isolates focus from remote desktop scancodes!
      final filterField = find.byKey(const Key('file_local_filter_input'));
      expect(filterField, findsOneWidget);
      await tester.tap(filterField);
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      // Keystrokes while typing in file filter box MUST NOT leak to remote peer!
      expect(bridge.mockKeys, isEmpty);

      await tester.enterText(filterField, 'pdf');
      await tester.pumpAndSettle();
      expect(find.text('架构说明.pdf'), findsOneWidget);
      expect(find.text('项目资料'), findsNothing);

      // Non-hovered transfer action pill remains directly clickable!
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('file_entry_transfer_架构说明.pdf')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'file_send',
        'paths': [r'C:\Users\Demo\Desktop\架构说明.pdf'],
      });

      // Clear filter button restores full list inside directory browser.
      await tester.tap(find.byKey(const Key('file_local_filter_clear_btn')));
      await tester.pumpAndSettle();
      final browserList = find.byKey(const Key('file_browser_list'));
      expect(
        find.descendant(of: browserList, matching: find.text('项目资料')),
        findsOneWidget,
      );
      expect(
        find.descendant(of: browserList, matching: find.text('架构说明.pdf')),
        findsOneWidget,
      );

      // Closing drawer releases focus isolation and restores canvas key forwarding.
      await tester.tap(find.byKey(const Key('file_drawer_close_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('file_transfer_drawer')), findsNothing);

      bridge.clearMockInputLogs();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
      await tester.pump();
      expect(bridge.mockKeys.any((k) => k.scancode == 0x1E && k.down), isTrue);
    },
  );

  testWidgets(
    'TerminalPanel quick command capsules send Ctrl+C / network snapshot / clear, copy output shows 1.5s emerald feedback, and scroll-up reveals latest-output pill',
    (WidgetTester tester) async {
      String? lastCopiedText;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments;
              if (args is Map) {
                lastCopiedText = args['text']?.toString();
              }
              return null;
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, null);
      });

      final longLines = List<String>.generate(
        45,
        (i) => '[line-${i + 1}] YQdesk encrypted UTF-8 stream telemetry OK',
      ).join('\n');

      final bridge = YqFfiBridge.mock(
        initialState: YqFfiBridge.mock().state.copyWith(
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            frameSeq: 1,
            peerLabel: '生产运维节点',
            width: 1920,
            height: 1080,
            terminalSupported: true,
            terminal: YqTerminalState(
              phase: YqTerminalPhase.open,
              termId: 1,
              shell: 'PowerShell',
              output: '$longLines\nPS C:\\Users\\Remote> ',
              outputSeq: 1,
            ),
          ),
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_terminal')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('terminal_panel_drawer')), findsOneWidget);
      expect(find.byKey(const Key('terminal_quick_bar')), findsOneWidget);

      // 1. Quick Ctrl+C capsule sends '\x03'.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('terminal_quick_ctrl_c')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'terminal_input',
        'data': '\x03',
      });
      expect(bridge.state.session.terminal.output, contains('^C'));

      // 2. Quick Network Status capsule sends 'ipconfig\n'.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('terminal_quick_net')));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last, {
        'op': 'terminal_input',
        'data': 'ipconfig\n',
      });
      expect(
        bridge.state.session.terminal.output,
        contains('executed: ipconfig'),
      );

      // 3. Copy output button flips in-place to '✓ 已复制' for 1.5s.
      await tester.tap(find.byKey(const Key('terminal_copy_btn')));
      await tester.pump();
      expect(lastCopiedText, contains('executed: ipconfig'));
      expect(find.text('✓ 已复制'), findsOneWidget);
      await tester.pump(const Duration(milliseconds: 1600));
      await tester.pumpAndSettle();
      expect(find.text('复制输出'), findsOneWidget);

      // 4. Scrolling up away from bottom reveals '↓ 最新输出' capsule; tapping scrolls back down.
      final outputScrollable = find.descendant(
        of: find.byKey(const Key('terminal_panel_drawer')),
        matching: find.byWidgetPredicate(
          (w) =>
              w is SingleChildScrollView && w.scrollDirection == Axis.vertical,
        ),
      );
      await tester.drag(outputScrollable, const Offset(0, 260));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('terminal_scroll_bottom_btn')),
        findsOneWidget,
      );
      expect(find.text('↓ 最新输出'), findsOneWidget);

      await tester.tap(find.byKey(const Key('terminal_scroll_bottom_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal_scroll_bottom_btn')), findsNothing);

      // 5. Quick Clear capsule triggers terminal_clear.
      await tester.tap(find.byKey(const Key('terminal_quick_clear')));
      await tester.pumpAndSettle();
      expect(bridge.state.session.terminal.output, isEmpty);
    },
  );

  testWidgets(
    'PortForwardDrawer 6 service preset chips auto-fill form and active rule 127.0.0.1:<port> capsule copies with 1.5s emerald feedback',
    (WidgetTester tester) async {
      String? lastCopiedText;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments;
              if (args is Map) {
                lastCopiedText = args['text']?.toString();
              }
              return null;
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, null);
      });

      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      bridge.connect(target: '619204831', code: '', permission: 'control');
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('hud_floating_ball')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('hud_action_port_forward')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('port_forward_drawer')), findsOneWidget);

      // Verify all 6 high-frequency service preset chips exist.
      const presets = <(int, String)>[
        (3000, 'Web 3000'),
        (8080, 'HTTP 8080'),
        (22, 'SSH 22'),
        (3389, 'RDP 3389'),
        (5432, 'Postgres 5432'),
        (6379, 'Redis 6379'),
      ];
      for (final (port, _) in presets) {
        expect(find.byKey(Key('pf_preset_$port')), findsOneWidget);
      }

      // Tap Postgres 5432 -> auto-fills name, localPort, and remotePort.
      await tester.tap(find.byKey(const Key('pf_preset_5432')));
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('pf_name_field')))
            .controller
            ?.text,
        'Postgres 5432',
      );
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('pf_local_port_field')))
            .controller
            ?.text,
        '5432',
      );
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('pf_remote_port_field')))
            .controller
            ?.text,
        '5432',
      );

      // Tap Web 3000 and immediately click Add -> creates listening rule on 127.0.0.1:3000.
      await tester.tap(find.byKey(const Key('pf_preset_3000')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('pf_add_btn')));
      await tester.pumpAndSettle();

      expect(bridge.state.portForwards.length, 1);
      final rule = bridge.state.portForwards.single;
      expect(rule.name, 'Web 3000');
      expect(rule.localPort, 3000);
      expect(rule.remotePort, 3000);
      expect(find.text('127.0.0.1:3000'), findsOneWidget);

      // One-click copy capsule copies '127.0.0.1:3000' and morphs to '✓ 已复制' for 1.5s.
      final copyCapsule = find.byKey(Key('pf_copy_addr_${rule.id}'));
      expect(copyCapsule, findsOneWidget);
      await tester.tap(copyCapsule);
      await tester.pump();

      expect(lastCopiedText, '127.0.0.1:3000');
      expect(find.text('✓ 已复制'), findsOneWidget);

      await tester.pump(const Duration(milliseconds: 1600));
      await tester.pumpAndSettle();
      expect(find.text('127.0.0.1:3000'), findsOneWidget);
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'Workbenches & drawers use themed surfaces without overflow at 360x800 and 1280x800 in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final palette = themeMode == ThemeMode.light
            ? YqPalette.light
            : YqPalette.dark;
        installMockClipboard();
        addTearDown(() {
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
              .setMockMethodCallHandler(SystemChannels.platform, null);
        });

        final bridge = YqFfiBridge.mock();
        addTearDown(bridge.dispose);
        addTearDown(tester.view.reset);

        bridge.connect(
          target: '619204831',
          code: '',
          permission: 'control',
          headlessFiles: true,
        );
        bridge.portForwardAdd(
          name: 'Web 3000',
          localPort: 3000,
          remoteHost: '127.0.0.1',
          remotePort: 3000,
        );

        for (final size in [const Size(360, 800), const Size(1280, 800)]) {
          tester.view.physicalSize = size;
          tester.view.devicePixelRatio = 1.0;

          // 1. Headless Files Workbench
          bridge.setMockState(
            bridge.state.copyWith(
              session: bridge.state.session.copyWith(
                headlessFiles: true,
                headlessTerminal: false,
              ),
            ),
          );
          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(
            find.byKey(const Key('headless_files_workbench')),
            findsOneWidget,
          );
          expect(
            tester
                .widget<ColoredBox>(
                  find.byKey(const Key('headless_files_workbench')),
                )
                .color,
            palette.canvasBg,
          );
          expect(
            tester
                .getSize(find.byKey(const Key('file_drawer_pick_upload_btn')))
                .height,
            greaterThanOrEqualTo(32),
          );
          expect(
            find.text('修改时间'),
            size.width >= 1080 ? findsNWidgets(2) : findsNothing,
          );

          // 2. Live Desktop + FileTransferDrawer
          bridge.setVideoPaused(false);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          await tester.tap(find.byKey(const Key('hud_floating_ball')));
          await tester.pumpAndSettle();
          await tester.tap(find.byKey(const Key('hud_action_files')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.byKey(const Key('file_transfer_drawer')), findsOneWidget);
          final drawer = find.byKey(const Key('file_transfer_drawer'));
          final panel = find
              .descendant(of: drawer, matching: find.byType(Material))
              .first;
          expect(tester.widget<Material>(panel).color, palette.cardBg);
          expect(
            find.descendant(of: drawer, matching: find.byType(BackdropFilter)),
            findsNothing,
          );
          await tester.tap(find.byKey(const Key('file_drawer_close_btn')));
          await tester.pumpAndSettle();

          // 3. Live Desktop + TerminalPanel Drawer (HUD control center remains expanded)
          if (find
              .byKey(const Key('hud_floating_ball'))
              .evaluate()
              .isNotEmpty) {
            await tester.tap(find.byKey(const Key('hud_floating_ball')));
            await tester.pumpAndSettle();
          }
          await tester.tap(find.byKey(const Key('hud_action_terminal')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(
            find.byKey(const Key('terminal_panel_drawer')),
            findsOneWidget,
          );
          await tester.tap(find.byKey(const Key('terminal_close_drawer_btn')));
          await tester.pumpAndSettle();

          // 4. Live Desktop + PortForwardDrawer
          if (find
              .byKey(const Key('hud_floating_ball'))
              .evaluate()
              .isNotEmpty) {
            await tester.tap(find.byKey(const Key('hud_floating_ball')));
            await tester.pumpAndSettle();
          }
          await tester.tap(find.byKey(const Key('hud_action_port_forward')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.byKey(const Key('port_forward_drawer')), findsOneWidget);
          await tester.tap(find.byKey(const Key('pf_close_btn')));
          await tester.pumpAndSettle();
        }
      },
    );
  }
}
