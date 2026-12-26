import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
  test(
    'YqAiSkillState serializes cleanly with 7 fields, safe empty defaults, resolvedStatusKind, copyWith, ==, and hashCode',
    () {
      const defaultState = YqState();
      expect(defaultState.aiSkill, const YqAiSkillState());
      expect(defaultState.aiSkill.cliFound, isFalse);
      expect(defaultState.aiSkill.cliPath, isEmpty);
      expect(defaultState.aiSkill.installedTargets, isEmpty);
      expect(defaultState.aiSkill.busy, isFalse);
      expect(defaultState.aiSkill.statusMessage, isEmpty);
      expect(defaultState.aiSkill.statusKind, 'none');
      expect(defaultState.aiSkill.lastAuditSummary, isEmpty);
      expect(
        defaultState.aiSkill.resolvedStatusKind,
        YqNetworkStatusKind.none,
      );

      // Missing, null, or malformed aiSkill payloads fall back to empty default state.
      final legacy = YqState.fromJson(const {'deviceId': '482910635'});
      expect(legacy.aiSkill, const YqAiSkillState());

      final malformed = YqState.fromJson(const {
        'deviceId': '482910635',
        'aiSkill': 'bad_ai_skill_payload',
      });
      expect(malformed.aiSkill, const YqAiSkillState());

      final malformedTargets = YqAiSkillState.fromJson(const {
        'cliFound': true,
        'cliPath': r'C:\Program Files\YQdesk\yq-cli.exe',
        'installedTargets': ['  Claude Code  ', '', null, 'Codex'],
        'statusKind': ' NONE ',
        'statusMessage': '   ',
      });
      expect(malformedTargets.installedTargets, ['Claude Code', 'Codex']);
      expect(malformedTargets.statusKind, 'none');
      expect(malformedTargets.resolvedStatusKind, YqNetworkStatusKind.none);

      // Full 7-field Rust <-> Dart camelCase snapshot round-trip.
      final parsed = YqState.fromJson(const {
        'aiSkill': {
          'cliFound': true,
          'cliPath': r'C:\Program Files\YQdesk\yq-cli.exe',
          'installedTargets': ['Claude Code', 'Codex', 'Antigravity'],
          'busy': false,
          'statusMessage': '已成功同步 3 项 AI Skill',
          'statusKind': ' OK ',
          'lastAuditSummary':
              '2026-12-26 13:45:12 · peer=研发主力机 · op=ui_tree · ok',
        },
      }).aiSkill;

      expect(parsed.cliFound, isTrue);
      expect(parsed.cliPath, r'C:\Program Files\YQdesk\yq-cli.exe');
      expect(parsed.installedTargets, [
        'Claude Code',
        'Codex',
        'Antigravity',
      ]);
      expect(parsed.busy, isFalse);
      expect(parsed.statusMessage, '已成功同步 3 项 AI Skill');
      expect(parsed.statusKind, 'ok');
      expect(parsed.resolvedStatusKind, YqNetworkStatusKind.ok);
      expect(
        parsed.lastAuditSummary,
        '2026-12-26 13:45:12 · peer=研发主力机 · op=ui_tree · ok',
      );

      final roundTripped = YqAiSkillState.fromJson(parsed.toJson());
      expect(roundTripped, equals(parsed));
      expect(roundTripped.hashCode, equals(parsed.hashCode));
      expect(parsed.copyWith(), equals(parsed));
      expect(parsed.copyWith(busy: true), isNot(equals(parsed)));
      expect(
        parsed.copyWith(statusKind: 'error').resolvedStatusKind,
        YqNetworkStatusKind.error,
      );
      expect(
        parsed.copyWith(statusKind: 'info').resolvedStatusKind,
        YqNetworkStatusKind.info,
      );
      expect(
        const YqAiSkillState(
          statusKind: 'none',
          statusMessage: '已检测到 yq-cli',
        ).resolvedStatusKind,
        YqNetworkStatusKind.info,
      );
    },
  );

  testWidgets(
    'SettingsScreen > 常规 AI Skill card covers uninstalled, clipboard copy, missing CLI error, busy spinner guard, 3-target install, and audit strip',
    (WidgetTester tester) async {
      String? lastCopiedText;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments as Map<dynamic, dynamic>?;
              lastCopiedText = args?['text']?.toString();
            } else if (call.method == 'Clipboard.getData') {
              return <String, dynamic>{'text': lastCopiedText};
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, null);
      });

      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 960);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();

      // 1. Uninstalled state with detected yq-cli, quick command examples, no audit strip, no status banner.
      final cardFinder = find.byKey(const Key('settings_ai_skill_card'));
      await tester.ensureVisible(cardFinder);
      await tester.pumpAndSettle();

      expect(cardFinder, findsOneWidget);
      expect(find.text('AI Agent 与命令行集成'), findsOneWidget);
      expect(find.text('yq-cli 已就绪'), findsOneWidget);
      expect(find.text('尚未安装 AI Skill'), findsOneWidget);
      expect(find.text('yq-cli devices'), findsOneWidget);
      expect(find.text('yq-cli shot'), findsOneWidget);
      expect(find.text('yq-cli ui tree'), findsOneWidget);
      expect(find.byKey(const Key('ai_skill_audit_strip')), findsNothing);
      expect(find.byKey(const Key('ai_skill_status_banner')), findsNothing);

      final installBtnFinder = find.byKey(const Key('ai_skill_install_btn'));
      final copyBtnFinder = find.byKey(const Key('ai_skill_copy_cli_btn'));
      final refreshBtnFinder = find.byKey(const Key('ai_skill_refresh_btn'));
      expect(find.text('一键安装 AI Skill'), findsOneWidget);

      // Copy CLI path writes to clipboard and displays SnackBar.
      await tester.ensureVisible(copyBtnFinder);
      await tester.tap(copyBtnFinder);
      await tester.pump();
      expect(lastCopiedText, bridge.state.aiSkill.cliPath);
      expect(find.textContaining('已复制 CLI 路径：'), findsOneWidget);
      ScaffoldMessenger.of(
        tester.element(cardFinder),
      ).hideCurrentSnackBar();
      await tester.pumpAndSettle();

      // 2. Missing yq-cli & error state disables copy button when cliPath is empty and renders error banner.
      bridge.setMockState(
        bridge.state.copyWith(
          aiSkill: const YqAiSkillState(
            cliFound: false,
            cliPath: '',
            installedTargets: [],
            busy: false,
            statusMessage: '未检测到同目录 yq-cli 组件，无法写入 SKILL.md',
            statusKind: 'error',
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('未检测到 yq-cli'), findsOneWidget);
      expect(
        tester.widget<ButtonStyleButton>(copyBtnFinder).onPressed,
        isNull,
      );
      expect(
        tester
            .widget<YqStatusBanner>(
              find.byKey(const Key('ai_skill_status_banner')),
            )
            .kind,
        YqNetworkStatusKind.error,
      );

      // Tapping refresh dispatches {'op': 'ai_skill_refresh'} and detects yq-cli in mock mode.
      bridge.clearMockInputLogs();
      await tester.ensureVisible(refreshBtnFinder);
      await tester.tap(refreshBtnFinder);
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'ai_skill_refresh'}),
      );
      expect(bridge.state.aiSkill.cliFound, isTrue);
      expect(bridge.state.aiSkill.cliPath, isNotEmpty);

      // 3. Busy state disables install & refresh buttons with spinner and guards duplicate dispatches.
      bridge.setMockState(
        bridge.state.copyWith(
          aiSkill: bridge.state.aiSkill.copyWith(
            busy: true,
            statusMessage: '正在写入 Claude Code、Codex 与 Antigravity SKILL.md…',
            statusKind: 'info',
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 120));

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
      expect(
        tester
            .widget<YqStatusBanner>(
              find.byKey(const Key('ai_skill_status_banner')),
            )
            .kind,
        YqNetworkStatusKind.info,
      );

      bridge.clearMockInputLogs();
      await tester.tap(installBtnFinder, warnIfMissed: false);
      await tester.tap(refreshBtnFinder, warnIfMissed: false);
      await tester.pump();
      expect(bridge.mockDispatchedCommands, isEmpty);
      expect(bridge.installAiSkill().ok, isFalse);
      expect(bridge.refreshAiSkill().ok, isFalse);

      // 4. Unlock busy -> tap install button -> dispatches {'op': 'ai_skill_install'} & renders 3 target badges + resync label.
      bridge.setMockState(
        bridge.state.copyWith(
          aiSkill: bridge.state.aiSkill.copyWith(
            busy: false,
            statusMessage: '',
            statusKind: 'none',
          ),
        ),
      );
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.ensureVisible(installBtnFinder);
      await tester.tap(installBtnFinder);
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'ai_skill_install'}),
      );
      expect(bridge.state.aiSkill.installedTargets, [
        'Claude Code',
        'Codex',
        'Antigravity',
      ]);
      expect(
        find.byKey(const Key('ai_skill_target_badge_Claude Code')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('ai_skill_target_badge_Codex')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('ai_skill_target_badge_Antigravity')),
        findsOneWidget,
      );
      expect(find.text('重新同步 AI Skill'), findsOneWidget);
      expect(
        tester
            .widget<YqStatusBanner>(
              find.byKey(const Key('ai_skill_status_banner')),
            )
            .kind,
        YqNetworkStatusKind.ok,
      );

      // 5. Controlled host audit summary strip renders iff lastAuditSummary is non-empty.
      bridge.setMockState(
        bridge.state.copyWith(
          aiSkill: bridge.state.aiSkill.copyWith(
            lastAuditSummary:
                '2026-12-26 13:45:12 · peer=研发主力机 (619 204 831) · op=shot(display=0) · ok',
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('ai_skill_audit_strip')), findsOneWidget);
      expect(
        find.textContaining('op=shot(display=0) · ok'),
        findsOneWidget,
      );
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'AI Skill settings card has zero layout overflow at 360x800 and 1280x800 across all states in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final bridge = YqFfiBridge.mock();
        addTearDown(bridge.dispose);

        for (final size in [const Size(360, 800), const Size(1280, 800)]) {
          tester.view.physicalSize = size;
          tester.view.devicePixelRatio = 1.0;

          bridge.setMockState(
            bridge.state.copyWith(
              aiSkill: const YqAiSkillState(
                cliFound: true,
                cliPath: r'C:\Program Files\YQdesk\yq-cli.exe',
              ),
            ),
          );

          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          if (size.width < 760) {
            await tester.tap(
              find.descendant(
                of: find.byKey(const Key('mobile_navigation_bar')),
                matching: find.text('设置'),
              ),
            );
          } else {
            await tester.tap(find.byKey(const Key('nav_item_settings')));
          }
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 1. Uninstalled state overflow check.
          await tester.ensureVisible(
            find.byKey(const Key('settings_ai_skill_card')),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 2. Busy spinner state overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              aiSkill: const YqAiSkillState(
                cliFound: true,
                cliPath:
                    r'C:\Users\Administrator\AppData\Local\Programs\YQdesk\bin\yq-cli.exe',
                busy: true,
                statusMessage:
                    '正在生成含本机 yq-cli 真实路径的 SKILL.md 并写入三大 AI 助手目录…',
                statusKind: 'info',
              ),
            ),
          );
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 120));
          expect(tester.takeException(), isNull);

          // 3. Error state overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              aiSkill: const YqAiSkillState(
                cliFound: false,
                cliPath: '',
                busy: false,
                statusMessage:
                    '未检测到同目录 yq-cli.exe 可执行文件，或目标 ~/.claude/skills/yqdesk-remote 目录拒绝写入',
                statusKind: 'error',
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 4. Installed 3 targets + long CLI path + long audit summary strip overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              aiSkill: const YqAiSkillState(
                cliFound: true,
                cliPath:
                    r'C:\Users\Administrator\AppData\Local\Programs\YQdesk\bin\yq-cli.exe',
                installedTargets: ['Claude Code', 'Codex', 'Antigravity'],
                busy: false,
                statusMessage:
                    '已成功为 Claude Code、Codex、Antigravity 安装并同步 YQdesk AI Skill',
                statusKind: 'ok',
                lastAuditSummary:
                    '2026-12-26 13:45:12 · peer=研发主力机 MacBook Pro (619 204 831) · op=ui_action(invoke, nodeId=n_42, bg=true) · ok',
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
        }
        addTearDown(tester.view.reset);
      },
    );
  }
}
