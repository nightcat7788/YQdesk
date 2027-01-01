import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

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
  // Hue 246°..322° covers indigo / violet / purple when noticeably saturated.
  return hsl.saturation > 0.22 && hsl.hue >= 246.0 && hsl.hue <= 322.0;
}

double _contrast(Color foreground, Color background) {
  final fg = foreground.computeLuminance() + 0.05;
  final bg = background.computeLuminance() + 0.05;
  return fg > bg ? fg / bg : bg / fg;
}

void main() {
  test('Small labels and controls stay legible on both surfaces', () {
    for (final theme in [YqTheme.light(), YqTheme.dark()]) {
      final p = theme.extension<YqPalette>()!;
      final scheme = theme.colorScheme;
      final button = theme.filledButtonTheme.style!;
      for (final pair in [
        (p.navActiveFg, p.navActiveBg),
        (p.infoFg, p.infoBg),
        (p.warnFg, p.warnBg),
        (p.okFg, p.okBg),
        (p.errorFg, p.errorBg),
        (scheme.onPrimary, scheme.primary),
        (scheme.onSecondary, scheme.secondary),
        (scheme.onError, scheme.error),
        (Colors.white, YqTheme.dangerFill),
        (
          YqTheme.emeraldBright,
          Color.alphaBlend(
            YqTheme.emeraldBright.withAlpha(42),
            YqPalette.dark.cardBg,
          ),
        ),
        for (final c in YqTheme.uuAccentGradient.colors) (Colors.white, c),
        for (final state in [
          <WidgetState>{},
          {WidgetState.hovered},
          {WidgetState.pressed},
        ])
          (
            button.foregroundColor!.resolve(state)!,
            button.backgroundColor!.resolve(state)!,
          ),
        for (final surface in [
          p.cardBg,
          p.canvasBg,
          p.cardSubtleBg,
          p.cardHoverBg,
        ])
          for (final fg in [
            p.textPrimary,
            p.textSecondary,
            p.textMuted,
            scheme.primary,
          ])
            (fg, surface),
      ]) {
        expect(
          _contrast(pair.$1, pair.$2),
          greaterThanOrEqualTo(4.5),
          reason: '${theme.brightness} $pair',
        );
      }
    }
  });

  test('Workspace surfaces stay neutral and actions remain blue', () {
    const light = YqPalette.light;
    const dark = YqPalette.dark;
    expect(light.canvasBg, Colors.white);
    expect(light.sidebarBg, const Color(0xFFFAFAFA));
    expect(light.border, const Color(0xFFE5E5E5));
    expect(dark.canvasBg, const Color(0xFF0A0A0A));
    expect(dark.sidebarBg, const Color(0xFF171717));
    expect(dark.cardBg, const Color(0xFF171717));
    expect(YqTheme.actionFill, const Color(0xFF2563EB));
    for (final p in [light, dark]) {
      for (final c in [
        p.canvasBg,
        p.sidebarBg,
        p.cardBg,
        p.cardSubtleBg,
        p.cardHoverBg,
        p.border,
        p.navActiveBg,
      ]) {
        expect(c.r, c.g);
        expect(c.g, c.b);
      }
      expect(p.navActiveBg, isNot(p.sidebarBg));
      expect(p.navActiveFg, isNot(p.infoFg));
    }

    final inspectedColors = <Color>[
      YqTheme.actionFill,
      YqTheme.primaryHover,
      YqTheme.primary,
      YqTheme.primaryDark,
      YqTheme.emerald,
      YqTheme.emeraldBright,
      ...YqTheme.uuAccentGradient.colors,
      ...YqTheme.glassCardGradient(true).colors,
      ...YqTheme.glassCardGradient(false).colors,
      ...YqTheme.uuHeroGradient(true).colors,
      ...YqTheme.uuHeroGradient(false).colors,
      dark.canvasBg,
      dark.sidebarBg,
      dark.cardBg,
      dark.cardSubtleBg,
      dark.cardHoverBg,
      dark.border,
      dark.borderStrong,
      dark.navActiveBg,
      dark.navActiveBorder,
      dark.navActiveFg,
      dark.okBg,
      dark.okBorder,
      dark.okFg,
      dark.infoBg,
      dark.infoBorder,
      dark.infoFg,
      light.canvasBg,
      light.sidebarBg,
      light.cardBg,
      light.cardSubtleBg,
      light.cardHoverBg,
      light.border,
      light.borderStrong,
      light.navActiveBg,
      light.navActiveBorder,
      light.navActiveFg,
      light.okBg,
      light.okBorder,
      light.okFg,
      light.infoBg,
      light.infoBorder,
      light.infoFg,
    ];

    for (final c in inspectedColors) {
      expect(
        _isForbiddenPurpleOrIndigo(c),
        isFalse,
        reason:
            'Color 0x${c.toARGB32().toRadixString(16).toUpperCase()} violates anti-purple rule',
      );
    }
  });

  test('YqTheme.monoStyle enables FontFeature.tabularFigures() and Cascadia Mono / JetBrains Mono / Consolas fallback stack', () {
    final style = YqTheme.monoStyle(
      color: const Color(0xFFF8FAFC),
      fontSize: 28,
      fontWeight: FontWeight.w800,
      letterSpacing: 1.6,
    );
    expect(style.fontFamily, 'Cascadia Mono');
    expect(style.fontFamilyFallback, isNotNull);
    expect(
      style.fontFamilyFallback,
      containsAll(<String>['JetBrains Mono', 'Consolas']),
    );
    expect(style.fontFeatures, contains(const FontFeature.tabularFigures()));
    expect(style.fontSize, 28);
    expect(style.fontWeight, FontWeight.w800);
  });

  testWidgets(
    'Brand tile, horizontal logo and flat section card follow light and dark themes',
    (WidgetTester tester) async {
      for (final theme in [YqTheme.light(), YqTheme.dark()]) {
        await tester.pumpWidget(
          MaterialApp(
            theme: theme,
            home: const Scaffold(
              body: Center(
                child: YqSectionCard(
                  title: 'Liquid Glass Card',
                  subtitle: 'Precision Industrial Surface',
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      YqBrandMark(key: Key('test_brand_mark'), size: 42),
                      YqBrandLogo(),
                    ],
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        final brandFinder = find.byKey(const Key('test_brand_mark'));
        expect(brandFinder, findsOneWidget);
        expect(tester.getSize(brandFinder), const Size(42, 42));

        final imgFinder = find.descendant(
          of: brandFinder,
          matching: find.byType(Image),
        );
        expect(imgFinder, findsOneWidget);
        final img = tester.widget<Image>(imgFinder);
        expect(img.image, isA<AssetImage>());
        final suffix = theme.brightness == Brightness.dark ? '_dark' : '';
        final tileAsset = 'assets/brand/yqdesk_icon$suffix.png';
        final logoAsset = 'assets/brand/yqdesk_logo$suffix.png';
        expect((img.image as AssetImage).assetName, tileAsset);
        expect(img.errorBuilder, isNotNull);
        final logo = tester.widget<Image>(
          find.descendant(
            of: find.byType(YqBrandLogo),
            matching: find.byType(Image),
          ),
        );
        expect(logo.semanticLabel, 'YQdesk');
        expect((logo.image as AssetImage).assetName, logoAsset);
        for (final asset in [tileAsset, logoAsset]) {
          expect((await rootBundle.load(asset)).lengthInBytes, greaterThan(0));
        }

        final surface = tester.widget<Material>(
          find.byKey(const Key('section_card_surface')),
        );
        expect(surface.color, theme.extension<YqPalette>()!.cardBg);
        expect(surface.elevation, 0);
      }
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'All 4 core screens, HUD and clipboard controls fit 360x800 and 1280x800 in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final baseState = YqFfiBridge.mock().state;
        final richIdleState = baseState.copyWith(
          deviceHealth: '16核 · 内存 18/64 GB · 磁盘余 512 GB · 运行 14天',
          lanDiscovery: true,
          lanDevices: const [
            YqLanDevice(
              id: 'lan:ZGVzaWduLXJlbmRlci1ob3N0',
              endpointId: '1122334455667788',
              shortId: '619204831',
              name: '设计部渲染主机',
              platform: 'Windows',
              lanAddr: '192.168.31.93:65057',
              ip: '192.168.31.93',
              accountBound: true,
              gnbIp: '10.199.0.2',
            ),
          ],
          devices: [
            for (final d in baseState.devices)
              d.online
                  ? d.copyWith(
                      gnbIp: '10.199.0.2',
                      tags: const ['公司', '开发机', '服务器'],
                      healthSummary: '24核 · 内存 28/64 GB · 磁盘余 512 GB',
                    )
                  : d,
          ],
          share: YqShareLinkState(
            active: true,
            shareUrl: 'https://desktop.homedns.net/s/nb_glass_token',
            expiresUnixMs:
                DateTime.now().millisecondsSinceEpoch + 12 * 60 * 1000,
          ),
          doctor: const YqNetworkDoctorState(
            grade: 'good',
            summary: '全链路畅通',
            advice: '支持 QUIC P2P 零中继直连',
            items: [
              YqDoctorItem(
                id: 'directory',
                label: '目录服务器 HTTPS',
                status: 'ok',
                latencyMs: 18,
                detail: 'TLS 1.3 握手正常',
              ),
              YqDoctorItem(
                id: 'relay_udp',
                label: '自建中继 UDP 快速通道',
                status: 'ok',
                latencyMs: 22,
                detail: '1380B MTU 零分片通过',
              ),
            ],
          ),
          gnb: const YqGnbState(
            supported: true,
            binaryFound: true,
            wintunFound: true,
            enabled: true,
            running: true,
            localNodeId: 1001,
            virtualIp: '10.199.0.1',
            directPeerCount: 1,
            peers: [
              YqGnbPeer(
                nodeId: 1002,
                label: 'YQ-AMD',
                virtualIp: '10.199.0.2',
                direct: true,
                latencyMs: 6,
                rxBytes: 262144,
                txBytes: 131072,
              ),
            ],
          ),
        );

        final bridge = YqFfiBridge.mock(initialState: richIdleState);
        addTearDown(bridge.dispose);
        addTearDown(tester.view.reset);

        for (final size in [const Size(360, 800), const Size(1280, 800)]) {
          final isNarrow = size.width < YqTheme.desktopBreakpoint;
          tester.view.physicalSize = size;
          tester.view.devicePixelRatio = 1.0;

          bridge.setMockState(richIdleState);

          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 1. Screen 1: HomeShell + AssistScreen
          expect(
            Theme.of(
              tester.element(
                find.byKey(const Key('assist_partner_connect_card')),
              ),
            ).scaffoldBackgroundColor,
            themeMode == ThemeMode.light
                ? YqPalette.light.canvasBg
                : YqPalette.dark.canvasBg,
          );
          if (isNarrow) {
            expect(find.byKey(const Key('mobile_brand_mark')), findsOneWidget);
          } else {
            expect(find.byKey(const Key('sidebar_brand_mark')), findsOneWidget);
          }
          expect(
            find.byKey(const Key('assist_local_device_card')),
            findsOneWidget,
          );
          expect(
            find.byKey(const Key('assist_partner_connect_card')),
            findsOneWidget,
          );
          expect(
            find.byKey(const Key('assist_share_active_card')),
            findsOneWidget,
          );

          // 2. Screen 2: DevicesScreen (Grid & List)
          if (isNarrow) {
            await tester.tap(
              find.descendant(
                of: find.byKey(const Key('mobile_navigation_bar')),
                matching: find.text('我的设备'),
              ),
            );
          } else {
            await tester.tap(find.byKey(const Key('nav_item_devices')));
          }
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.text('在线'), findsOneWidget);
          expect(find.text('QUIC · 低延迟就绪'), findsNothing);
          expect(find.text('GNB 可用'), findsOneWidget);
          expect(find.text('10.199.0.2'), findsOneWidget);

          final listBtn = find.byKey(const Key('devices_view_list_btn'));
          await tester.ensureVisible(listBtn);
          await tester.tap(listBtn);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          final gridBtn = find.byKey(const Key('devices_view_grid_btn'));
          await tester.ensureVisible(gridBtn);
          await tester.tap(gridBtn);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 3. Screen 3: SettingsScreen (General, Network Doctor + OpenGNB, About)
          if (isNarrow) {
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

          final netTab = find.byKey(const Key('settings_tab_network'));
          await tester.ensureVisible(netTab);
          await tester.tap(netTab);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.text('6 ms'), findsOneWidget);
          expect(find.text('18 ms'), findsOneWidget);

          final aboutTab = find.byKey(const Key('settings_tab_about'));
          await tester.ensureVisible(aboutTab);
          await tester.tap(aboutTab);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.byKey(const Key('about_brand_mark')), findsOneWidget);

          // 4. Screen 4: StreamScreen + Frosted StreamHud + ClipboardSyncCapsule
          bridge.setMockState(
            richIdleState.copyWith(
              session: const YqSessionState(
                phase: YqSessionPhase.connected,
                peerLabel: '设计部渲染主机',
                width: 2560,
                height: 1440,
                fps: 144,
                targetFps: 144,
                bitrateKbps: 18400,
                rttMs: 9,
                signal: YqSignalLevel.good,
                colorMode: YqColorMode.yuv444,
                colorSupported: true,
                highFpsSupported: true,
                privacySupported: true,
                clipboardSync: YqClipboardSyncState(
                  phase: 'syncing',
                  kind: 'files',
                  direction: 'local_to_remote',
                  fileCount: 3,
                  doneCount: 1,
                  transferredBytes: 4194304,
                  totalBytes: 12582912,
                ),
              ),
            ),
          );
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 120));
          expect(tester.takeException(), isNull);

          expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);
          expect(
            find.byKey(const Key('clipboard_sync_capsule')),
            findsOneWidget,
          );
          final palette = themeMode == ThemeMode.light
              ? YqPalette.light
              : YqPalette.dark;
          final capsule = tester.widget<Material>(
            find.byKey(const Key('clipboard_sync_capsule')),
          );
          expect(capsule.color, palette.cardBg);

          // Expand StreamHud control center and verify viewport clamping & zero overflow.
          await tester.tap(find.byKey(const Key('hud_floating_ball')));
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 180));
          expect(tester.takeException(), isNull);

          final hudRect = tester.getRect(
            find.byKey(const Key('hud_control_center')),
          );
          expect(
            tester
                .widget<Material>(find.byKey(const Key('hud_control_center')))
                .color,
            palette.cardBg,
          );
          expect(hudRect.left, greaterThanOrEqualTo(0.0));
          expect(hudRect.top, greaterThanOrEqualTo(0.0));
          expect(hudRect.right, lessThanOrEqualTo(size.width));
          expect(hudRect.bottom, lessThanOrEqualTo(size.height));

          await tester.tap(find.byKey(const Key('hud_collapse_button')));
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 180));
          expect(tester.takeException(), isNull);
          expect(find.byKey(const Key('hud_floating_ball')), findsOneWidget);

          // While HUD is collapsed, clipboard_sync_capsule buttons remain directly clickable.
          expect(
            find.byKey(const Key('clipboard_sync_cancel_btn')),
            findsOneWidget,
          );
          await tester.tap(find.byKey(const Key('clipboard_sync_cancel_btn')));
          await tester.pump();
          expect(tester.takeException(), isNull);
        }
      },
    );
  }

  testWidgets(
    'Compact rail keeps the saved theme and clears search on account change',
    (tester) async {
      tester.view.physicalSize = const Size(820, 580);
      tester.view.devicePixelRatio = 1;
      tester.platformDispatcher.textScaleFactorTestValue = 1.35;
      addTearDown(tester.view.reset);
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          themeMode: 'dark',
          account: YqAccountState(loggedIn: true, username: 'Studio 01'),
          devices: [
            YqDeviceItem(
              id: '402861753',
              name: '剪辑工作站',
              platform: 'windows',
              online: true,
              accountBound: true,
              controlled: false,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);
      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      final search = find.byKey(const Key('sidebar_device_search'));
      expect(Theme.of(tester.element(search)).brightness, Brightness.dark);
      await tester.enterText(search, 'Studio');
      await tester.pumpAndSettle();
      bridge.setMockState(
        bridge.state.copyWith(
          account: const YqAccountState(loggedIn: true, username: 'Studio 02'),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(search).controller!.text, isEmpty);
      expect(find.byKey(const Key('sidebar_device_402861753')), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.windows),
  );

  testWidgets(
    'Desktop starts light with an edge-aligned sidebar and Ctrl+K quick connect',
    (WidgetTester tester) async {
      final base = YqFfiBridge.mock().state;
      final bridge = YqFfiBridge.mock(
        initialState: base.copyWith(
          lanDiscovery: true,
          lanDevices: const [
            YqLanDevice(
              id: 'lan:d29ya3N0YXRpb24tMQ',
              endpointId: 'aabbccddeeff0011',
              shortId: '777888999',
              name: '渲染节点 Alpha',
              platform: 'Windows',
              lanAddr: '192.168.10.22:65057',
              ip: '192.168.10.22',
              accountBound: true,
              gnbIp: '10.199.0.8',
            ),
          ],
          recentDevices: const [
            YqRecentDevice(
              id: '555666777',
              displayId: '555 666 777',
              name: 'Mac Studio 剪辑台',
              platform: 'macOS',
              online: true,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);
      addTearDown(tester.view.reset);

      tester.view.physicalSize = const Size(1280, 820);
      tester.view.devicePixelRatio = 1.0;

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      final sidebarFinder = find.byKey(const Key('desktop_sidebar'));
      expect(sidebarFinder, findsOneWidget);
      expect(
        Theme.of(tester.element(sidebarFinder)).brightness,
        Brightness.light,
      );
      expect(tester.getTopLeft(sidebarFinder), Offset.zero);
      expect(tester.getSize(sidebarFinder).width, inInclusiveRange(220, 252));
      expect(
        find.byKey(const Key('desktop_precision_top_bar')),
        findsOneWidget,
      );
      expect(find.byKey(const Key('global_quick_connect_btn')), findsOneWidget);

      // Asymmetric 11:9 Bento dual hero keeps equal bottom & height while local card is wider.
      final localRect = tester.getRect(
        find.byKey(const Key('assist_local_device_card')),
      );
      final partnerRect = tester.getRect(
        find.byKey(const Key('assist_partner_connect_card')),
      );
      expect(localRect.width, greaterThan(partnerRect.width + 20));
      expect(localRect.height, closeTo(partnerRect.height, 0.5));
      expect(localRect.bottom, closeTo(partnerRect.bottom, 0.5));
      expect(find.byKey(const Key('assist_device_id_well')), findsOneWidget);

      // Open Ctrl+K Quick-Connect Palette via keyboard shortcut.
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyK);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyK);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_palette_dialog')),
        findsOneWidget,
      );

      // Fuzzy search filters LAN + recent entries and tapping connects immediately.
      await tester.enterText(
        find.byKey(const Key('quick_connect_search_field')),
        '渲染节点',
      );
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_item_lan:d29ya3N0YXRpb24tMQ')),
        findsOneWidget,
      );
      await tester.tap(
        find.byKey(const Key('quick_connect_item_lan:d29ya3N0YXRpb24tMQ')),
      );
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.any(
          (c) =>
              c['op'] == 'connect' && c['target'] == 'lan:d29ya3N0YXRpb24tMQ',
        ),
        isTrue,
      );

      // Return to idle and test top-bar button + direct 9-digit ID Enter dispatch.
      bridge.setMockState(
        bridge.state.copyWith(session: const YqSessionState()),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('global_quick_connect_btn')));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_palette_dialog')),
        findsOneWidget,
      );
      await tester.enterText(
        find.byKey(const Key('quick_connect_search_field')),
        '310 031 137',
      );
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('quick_connect_direct_action')),
        findsOneWidget,
      );
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.any(
          (c) => c['op'] == 'connect' && c['target'] == '310031137',
        ),
        isTrue,
      );

      // Return to idle, verify Settings floating subnav island & Devices double-click connect.
      bridge.setMockState(
        bridge.state.copyWith(session: const YqSessionState()),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('settings_subnav_island')), findsOneWidget);

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();
      final onlineDevice = bridge.state.devices.firstWhere(
        (d) => d.online && !d.isSelf,
      );
      final identityFinder = find.byKey(
        Key('device_card_identity_${onlineDevice.id}'),
      );
      expect(identityFinder, findsOneWidget);
      await tester.tap(identityFinder);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.tap(identityFinder);
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.any(
          (c) =>
              c['op'] == 'connect' &&
              c['target'] == onlineDevice.effectiveTarget,
        ),
        isTrue,
      );
    },
  );
}
