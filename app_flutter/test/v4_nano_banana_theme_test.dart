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
  // Hue 248°..318° covers indigo / violet / purple when noticeably saturated.
  return hsl.saturation > 0.22 && hsl.hue >= 248.0 && hsl.hue <= 318.0;
}

void main() {
  test(
    'YqPalette.dark (Obsidian Liquid Glass) and YqPalette.light (Frosted Porcelain) match exact tokens and ban purple/indigo gradients',
    () {
      const dark = YqPalette.dark;
      expect(dark.canvasBg, const Color(0xFF080C14));
      expect(dark.canvasBg, isNot(const Color(0xFF000000)));
      expect(dark.sidebarBg, const Color(0xFF0C121E));
      expect(dark.cardBg, const Color(0xFF111927));
      expect(dark.cardSubtleBg, const Color(0xFF162032));
      expect(dark.cardHoverBg, const Color(0xFF1B283E));
      expect(dark.border, const Color(0xFF223047));
      expect(dark.borderStrong, const Color(0xFF3B4F6E));
      expect(dark.navActiveBg, const Color(0xFF15284B));
      expect(dark.navActiveBorder, const Color(0xFF4F8BFF));
      expect(dark.navActiveFg, const Color(0xFF93C5FD));
      expect(dark.okBg, const Color(0xFF08271C));
      expect(dark.okBorder, const Color(0xFF10B981));
      expect(dark.okFg, const Color(0xFF6EE7B7));

      const light = YqPalette.light;
      expect(light.canvasBg, const Color(0xFFF4F7FB));
      expect(light.sidebarBg, const Color(0xFFFAFCFF));
      expect(light.cardBg, const Color(0xFFFFFFFF));
      expect(light.cardSubtleBg, const Color(0xFFF7FAFF));
      expect(light.cardHoverBg, const Color(0xFFEDF3FC));
      expect(light.border, const Color(0xFFDCE4F0));
      expect(light.borderStrong, const Color(0xFF94A3B8));
      expect(light.navActiveBg, const Color(0xFFEAF1FF));
      expect(light.navActiveBorder, const Color(0xFF2563EB));
      expect(light.navActiveFg, const Color(0xFF1D4ED8));

      final inspectedColors = <Color>[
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
    },
  );

  test(
    'YqTheme.monoStyle enables FontFeature.tabularFigures() and Cascadia Mono / JetBrains Mono / Consolas fallback stack',
    () {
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
    },
  );

  testWidgets(
    'YqBrandMark renders assets/brand/yqdesk_icon.png cleanly and YqSectionCard renders 1px specular highlight in Light & Dark themes',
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
                  child: YqBrandMark(key: Key('test_brand_mark'), size: 42),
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
        expect(
          (img.image as AssetImage).assetName,
          'assets/brand/yqdesk_icon.png',
        );
        expect(img.errorBuilder, isNotNull);

        expect(
          find.byKey(const Key('section_card_specular_highlight')),
          findsOneWidget,
        );
      }
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'All 4 core screens + StreamHud & ClipboardSync frosted BackdropFilter render with zero overflow at 360x800 and 1280x800 in ${themeMode.name} theme',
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
            find.byKey(const Key('home_ambient_glow_layer')),
            findsOneWidget,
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
          expect(find.text('QUIC · 低延迟就绪'), findsOneWidget);
          expect(find.text('GNB 直连'), findsOneWidget);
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
          // Verify real frosted glass BackdropFilter is mounted on StreamScreen HUD & capsule.
          expect(find.byType(BackdropFilter), findsAtLeastNWidgets(2));

          // Expand StreamHud control center and verify viewport clamping & zero overflow.
          await tester.tap(find.byKey(const Key('hud_floating_ball')));
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 180));
          expect(tester.takeException(), isNull);

          final hudRect = tester.getRect(
            find.byKey(const Key('hud_control_center')),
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
}
