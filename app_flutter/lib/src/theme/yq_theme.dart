import 'package:material_ui/material_ui.dart';

/// Semantic Titanium Graphite & Signal Amber palette tokens shared across
/// Warm Sandstone (Light) and Titanium Graphite (Dark) themes.
@immutable
class YqPalette extends ThemeExtension<YqPalette> {
  const YqPalette({
    required this.canvasBg,
    required this.sidebarBg,
    required this.cardBg,
    required this.cardSubtleBg,
    required this.cardHoverBg,
    required this.cardShadow,
    required this.border,
    required this.borderStrong,
    required this.textPrimary,
    required this.textSecondary,
    required this.textMuted,
    required this.navActiveBg,
    required this.navActiveBorder,
    required this.navActiveFg,
    required this.okBg,
    required this.okBorder,
    required this.okFg,
    required this.errorBg,
    required this.errorBorder,
    required this.errorFg,
    required this.infoBg,
    required this.infoBorder,
    required this.infoFg,
    required this.warnBg,
    required this.warnBorder,
    required this.warnFg,
  });

  final Color canvasBg;
  final Color sidebarBg;
  final Color cardBg;
  final Color cardSubtleBg;
  final Color cardHoverBg;
  final Color cardShadow;
  final Color border;
  final Color borderStrong;
  final Color textPrimary;
  final Color textSecondary;
  final Color textMuted;
  final Color navActiveBg;
  final Color navActiveBorder;
  final Color navActiveFg;
  final Color okBg;
  final Color okBorder;
  final Color okFg;
  final Color errorBg;
  final Color errorBorder;
  final Color errorFg;
  final Color infoBg;
  final Color infoBorder;
  final Color infoFg;
  final Color warnBg;
  final Color warnBorder;
  final Color warnFg;

  /// Warm Sandstone light palette — crisp tactile sandstone surfaces, zero purple.
  static const YqPalette light = YqPalette(
    canvasBg: Color(0xFFF6F5F2),
    sidebarBg: Color(0xFFFCFBF9),
    cardBg: Color(0xFFFFFFFF),
    cardSubtleBg: Color(0xFFF1EFEA),
    cardHoverBg: Color(0xFFEAE7E0),
    cardShadow: Color(0x1418181B),
    border: Color(0xFFE4E2DC),
    borderStrong: Color(0xFFC8C5BC),
    textPrimary: Color(0xFF18181B),
    textSecondary: Color(0xFF52525B),
    textMuted: Color(0xFF71717A),
    navActiveBg: Color(0xFFFFF3EB),
    navActiveBorder: Color(0xFFEA580C),
    navActiveFg: Color(0xFFC2410C),
    okBg: Color(0xFFECFDF5),
    okBorder: Color(0xFF10B981),
    okFg: Color(0xFF047857),
    errorBg: Color(0xFFFEF2F2),
    errorBorder: Color(0xFFDC2626),
    errorFg: Color(0xFF7F1D1D),
    infoBg: Color(0xFFFFF3EB),
    infoBorder: Color(0xFFEA580C),
    infoFg: Color(0xFF9A3412),
    warnBg: Color(0xFFFFFBEB),
    warnBorder: Color(0xFFD97706),
    warnFg: Color(0xFF78350F),
  );

  /// Titanium Graphite dark palette — machined carbon-zinc surfaces + Signal Amber, zero purple.
  static const YqPalette dark = YqPalette(
    canvasBg: Color(0xFF111214),
    sidebarBg: Color(0xFF17181B),
    cardBg: Color(0xFF1B1C20),
    cardSubtleBg: Color(0xFF141518),
    cardHoverBg: Color(0xFF23252B),
    cardShadow: Color(0x52000000),
    border: Color(0xFF2A2C32),
    borderStrong: Color(0xFF3F424B),
    textPrimary: Color(0xFFF4F4F5),
    textSecondary: Color(0xFFA1A1AA),
    textMuted: Color(0xFF71717A),
    navActiveBg: Color(0xFF2B190E),
    navActiveBorder: Color(0xFFEA580C),
    navActiveFg: Color(0xFFFDBA74),
    okBg: Color(0xFF0A2118),
    okBorder: Color(0xFF10B981),
    okFg: Color(0xFF6EE7B7),
    errorBg: Color(0xFF2E1218),
    errorBorder: Color(0xFFF87171),
    errorFg: Color(0xFFFCA5A5),
    infoBg: Color(0xFF26180E),
    infoBorder: Color(0xFFF97316),
    infoFg: Color(0xFFFED7AA),
    warnBg: Color(0xFF2E200A),
    warnBorder: Color(0xFFF59E0B),
    warnFg: Color(0xFFFDE68A),
  );

  @override
  YqPalette copyWith({
    Color? canvasBg,
    Color? sidebarBg,
    Color? cardBg,
    Color? cardSubtleBg,
    Color? cardHoverBg,
    Color? cardShadow,
    Color? border,
    Color? borderStrong,
    Color? textPrimary,
    Color? textSecondary,
    Color? textMuted,
    Color? navActiveBg,
    Color? navActiveBorder,
    Color? navActiveFg,
    Color? okBg,
    Color? okBorder,
    Color? okFg,
    Color? errorBg,
    Color? errorBorder,
    Color? errorFg,
    Color? infoBg,
    Color? infoBorder,
    Color? infoFg,
    Color? warnBg,
    Color? warnBorder,
    Color? warnFg,
  }) {
    return YqPalette(
      canvasBg: canvasBg ?? this.canvasBg,
      sidebarBg: sidebarBg ?? this.sidebarBg,
      cardBg: cardBg ?? this.cardBg,
      cardSubtleBg: cardSubtleBg ?? this.cardSubtleBg,
      cardHoverBg: cardHoverBg ?? this.cardHoverBg,
      cardShadow: cardShadow ?? this.cardShadow,
      border: border ?? this.border,
      borderStrong: borderStrong ?? this.borderStrong,
      textPrimary: textPrimary ?? this.textPrimary,
      textSecondary: textSecondary ?? this.textSecondary,
      textMuted: textMuted ?? this.textMuted,
      navActiveBg: navActiveBg ?? this.navActiveBg,
      navActiveBorder: navActiveBorder ?? this.navActiveBorder,
      navActiveFg: navActiveFg ?? this.navActiveFg,
      okBg: okBg ?? this.okBg,
      okBorder: okBorder ?? this.okBorder,
      okFg: okFg ?? this.okFg,
      errorBg: errorBg ?? this.errorBg,
      errorBorder: errorBorder ?? this.errorBorder,
      errorFg: errorFg ?? this.errorFg,
      infoBg: infoBg ?? this.infoBg,
      infoBorder: infoBorder ?? this.infoBorder,
      infoFg: infoFg ?? this.infoFg,
      warnBg: warnBg ?? this.warnBg,
      warnBorder: warnBorder ?? this.warnBorder,
      warnFg: warnFg ?? this.warnFg,
    );
  }

  @override
  YqPalette lerp(ThemeExtension<YqPalette>? other, double t) {
    if (other is! YqPalette) return this;
    return YqPalette(
      canvasBg: Color.lerp(canvasBg, other.canvasBg, t)!,
      sidebarBg: Color.lerp(sidebarBg, other.sidebarBg, t)!,
      cardBg: Color.lerp(cardBg, other.cardBg, t)!,
      cardSubtleBg: Color.lerp(cardSubtleBg, other.cardSubtleBg, t)!,
      cardHoverBg: Color.lerp(cardHoverBg, other.cardHoverBg, t)!,
      cardShadow: Color.lerp(cardShadow, other.cardShadow, t)!,
      border: Color.lerp(border, other.border, t)!,
      borderStrong: Color.lerp(borderStrong, other.borderStrong, t)!,
      textPrimary: Color.lerp(textPrimary, other.textPrimary, t)!,
      textSecondary: Color.lerp(textSecondary, other.textSecondary, t)!,
      textMuted: Color.lerp(textMuted, other.textMuted, t)!,
      navActiveBg: Color.lerp(navActiveBg, other.navActiveBg, t)!,
      navActiveBorder: Color.lerp(navActiveBorder, other.navActiveBorder, t)!,
      navActiveFg: Color.lerp(navActiveFg, other.navActiveFg, t)!,
      okBg: Color.lerp(okBg, other.okBg, t)!,
      okBorder: Color.lerp(okBorder, other.okBorder, t)!,
      okFg: Color.lerp(okFg, other.okFg, t)!,
      errorBg: Color.lerp(errorBg, other.errorBg, t)!,
      errorBorder: Color.lerp(errorBorder, other.errorBorder, t)!,
      errorFg: Color.lerp(errorFg, other.errorFg, t)!,
      infoBg: Color.lerp(infoBg, other.infoBg, t)!,
      infoBorder: Color.lerp(infoBorder, other.infoBorder, t)!,
      infoFg: Color.lerp(infoFg, other.infoFg, t)!,
      warnBg: Color.lerp(warnBg, other.warnBg, t)!,
      warnBorder: Color.lerp(warnBorder, other.warnBorder, t)!,
      warnFg: Color.lerp(warnFg, other.warnFg, t)!,
    );
  }
}

/// Reusable Nano Banana super-ellipse brand mark rendered from
/// `assets/brand/yqdesk_icon.png` with a 1px specular micro-shimmer rim and
/// resilient `errorBuilder` fallback.
class YqBrandMark extends StatelessWidget {
  const YqBrandMark({super.key, this.size = 34, this.borderRadius});

  static const String assetPath = 'assets/brand/yqdesk_icon.png';

  final double size;
  final double? borderRadius;

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final radius = BorderRadius.circular(borderRadius ?? (size * 0.27));
    final rimColor = isDark ? const Color(0x2EFFFFFF) : const Color(0x1F18181B);

    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        borderRadius: radius,
        boxShadow: [
          BoxShadow(
            color: isDark ? const Color(0x4A000000) : const Color(0x1A18181B),
            blurRadius: size * 0.24,
            offset: const Offset(0, 2),
          ),
        ],
      ),
      foregroundDecoration: BoxDecoration(
        borderRadius: radius,
        border: Border.all(color: rimColor, width: 1.0),
      ),
      child: ClipRRect(
        borderRadius: radius,
        child: Image.asset(
          assetPath,
          width: size,
          height: size,
          fit: BoxFit.cover,
          filterQuality: FilterQuality.high,
          errorBuilder: (context, error, stackTrace) {
            return DecoratedBox(
              decoration: const BoxDecoration(
                gradient: YqTheme.uuAccentGradient,
              ),
              child: Center(
                child: Icon(
                  Icons.desktop_windows_rounded,
                  color: Colors.white,
                  size: size * 0.54,
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}

class YqTheme {
  YqTheme._();

  static const Color primary = Color(0xFFEA580C);
  static const Color primaryDark = Color(0xFFC2410C);
  static const Color primaryHover = Color(0xFFF97316);
  // White labels need a deeper amber than the accent used on icons and strokes.
  static const Color actionFill = Color(0xFFCC480B);
  static const Color emerald = Color(0xFF10B981);
  static const Color emeraldBright = Color(0xFF34D399);
  static const Color uuDeepSurface = Color(0xFF111214);
  static const Color uuPanelSurface = Color(0xFF17181B);
  static const double desktopBreakpoint = 760;

  static const uiFontFamily = 'Microsoft YaHei UI';

  /// High-clarity CJK + desktop UI font fallback stack.
  static const List<String> cjkFontFallback = [
    'PingFang SC',
    'Noto Sans CJK SC',
    'Segoe UI',
    'sans-serif',
  ];

  /// Precision monospace font fallback stack.
  static const List<String> monoFontFallback = [
    'JetBrains Mono',
    'Consolas',
    'SF Mono',
    'Menlo',
    'monospace',
    uiFontFamily,
    ...cjkFontFallback,
  ];

  /// Monospace tabular-figures style for 9-digit device IDs, codes, virtual IPs,
  /// latency ms, MAC addresses, and frame-rate telemetry.
  static TextStyle monoStyle({
    required Color color,
    double fontSize = 14,
    FontWeight fontWeight = FontWeight.w600,
    double? letterSpacing,
    double? height,
  }) {
    return TextStyle(
      color: color,
      fontFamily: 'Cascadia Mono',
      fontFamilyFallback: monoFontFallback,
      fontSize: fontSize,
      fontWeight: fontWeight,
      letterSpacing: letterSpacing,
      height: height,
      fontFeatures: const [FontFeature.tabularFigures()],
    );
  }

  /// Anodized Signal Amber hardware-accent gradient (strictly zero purple/neon).
  static const LinearGradient uuAccentGradient = LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: [Color(0xFFEA580C), Color(0xFFD97706)],
  );

  /// Brushed titanium / sandstone elevated card surface gradient.
  static LinearGradient glassCardGradient(bool isDark) => LinearGradient(
    begin: Alignment.topCenter,
    end: Alignment.bottomCenter,
    colors: isDark
        ? const [Color(0xFF1E2025), Color(0xFF191A1E)]
        : const [Color(0xFFFFFFFF), Color(0xFFFAF9F6)],
  );

  /// Top 1px brushed-chamfer inner highlight color for floating titanium surfaces.
  static Color glassSpecularHighlight(bool isDark) =>
      isDark ? const Color(0x14FFFFFF) : const Color(0xE6FFFFFF);

  /// Recessed machined-titanium / warm-sandstone chamber gradient for hero pods.
  static LinearGradient uuHeroGradient(bool isDark) => LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: isDark
        ? const [Color(0xFF18191D), Color(0xFF141518)]
        : const [Color(0xFFF7F5F0), Color(0xFFFFFFFF)],
  );

  static YqPalette paletteOf(BuildContext context) {
    return Theme.of(context).extension<YqPalette>() ??
        (Theme.of(context).brightness == Brightness.dark
            ? YqPalette.dark
            : YqPalette.light);
  }

  static ThemeData light() => _build(Brightness.light, YqPalette.light);

  static ThemeData dark() => _build(Brightness.dark, YqPalette.dark);

  static ThemeData _build(Brightness brightness, YqPalette palette) {
    final isDark = brightness == Brightness.dark;
    const brand = primary;
    final colorScheme =
        ColorScheme.fromSeed(
          seedColor: const Color(0xFFEA580C),
          brightness: brightness,
        ).copyWith(
          primary: brand,
          onPrimary: Colors.white,
          secondary: isDark ? primaryHover : const Color(0xFFD97706),
          onSecondary: Colors.white,
          error: isDark ? const Color(0xFFF87171) : const Color(0xFFDC2626),
          onError: isDark ? const Color(0xFF2D0707) : Colors.white,
          surface: palette.cardBg,
          onSurface: palette.textPrimary,
          surfaceContainerHighest: palette.cardSubtleBg,
          outline: palette.border,
          outlineVariant: palette.borderStrong,
        );

    return ThemeData(
      useMaterial3: true,
      brightness: brightness,
      fontFamily: uiFontFamily,
      fontFamilyFallback: cjkFontFallback,
      colorScheme: colorScheme,
      scaffoldBackgroundColor: palette.canvasBg,
      dividerColor: palette.border,
      extensions: [palette],
      cardTheme: CardThemeData(
        color: palette.cardBg,
        elevation: 0,
        margin: EdgeInsets.zero,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(14),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: palette.cardBg,
        surfaceTintColor: Colors.transparent,
        elevation: isDark ? 12 : 8,
        shadowColor: palette.cardShadow,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
        textStyle: TextStyle(
          color: palette.textPrimary,
          fontSize: 13.5,
          fontWeight: FontWeight.w500,
          fontFamily: uiFontFamily,
          fontFamilyFallback: cjkFontFallback,
        ),
      ),
      tooltipTheme: TooltipThemeData(
        decoration: BoxDecoration(
          color: isDark ? const Color(0xFF23252B) : const Color(0xFF18181B),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: isDark ? palette.borderStrong : const Color(0xFF27272A),
          ),
        ),
        textStyle: const TextStyle(
          color: Colors.white,
          fontSize: 12,
          fontWeight: FontWeight.w500,
          fontFamily: uiFontFamily,
          fontFamilyFallback: cjkFontFallback,
        ),
      ),
      appBarTheme: AppBarTheme(
        backgroundColor: palette.sidebarBg,
        foregroundColor: palette.textPrimary,
        elevation: 0,
        scrolledUnderElevation: 0,
        surfaceTintColor: Colors.transparent,
        titleTextStyle: TextStyle(
          color: palette.textPrimary,
          fontSize: 17,
          fontWeight: FontWeight.w700,
          fontFamily: uiFontFamily,
          fontFamilyFallback: cjkFontFallback,
        ),
      ),
      navigationBarTheme: NavigationBarThemeData(
        backgroundColor: palette.sidebarBg,
        indicatorColor: palette.navActiveBg,
        surfaceTintColor: Colors.transparent,
        labelTextStyle: WidgetStateProperty.resolveWith((states) {
          final selected = states.contains(WidgetState.selected);
          return TextStyle(
            fontSize: 12,
            fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
            color: selected ? palette.navActiveFg : palette.textSecondary,
          );
        }),
        iconTheme: WidgetStateProperty.resolveWith((states) {
          final selected = states.contains(WidgetState.selected);
          return IconThemeData(
            size: 22,
            color: selected ? palette.navActiveFg : palette.textSecondary,
          );
        }),
      ),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: palette.cardSubtleBg,
        contentPadding: const EdgeInsets.symmetric(
          horizontal: 14,
          vertical: 12,
        ),
        hintStyle: TextStyle(color: palette.textMuted, fontSize: 13.5),
        labelStyle: TextStyle(
          color: palette.textSecondary,
          fontWeight: FontWeight.w500,
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: palette.border, width: 1.0),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: brand, width: 1.6),
        ),
        errorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: palette.errorBorder, width: 1.2),
        ),
        focusedErrorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: palette.errorBorder, width: 1.6),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style:
            FilledButton.styleFrom(
              backgroundColor: actionFill,
              foregroundColor: Colors.white,
              elevation: 0,
              padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 13),
              textStyle: const TextStyle(
                fontFamily: uiFontFamily,
                fontFamilyFallback: cjkFontFallback,
                fontSize: 13.5,
                fontWeight: FontWeight.w700,
                letterSpacing: 0.2,
              ),
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(10),
                side: BorderSide(
                  color: isDark
                      ? const Color(0x55FDBA74)
                      : const Color(0x2EFFFFFF),
                  width: 1.0,
                ),
              ),
            ).copyWith(
              backgroundColor: WidgetStateProperty.resolveWith((states) {
                if (states.contains(WidgetState.disabled)) {
                  return palette.cardHoverBg;
                }
                if (states.contains(WidgetState.pressed)) {
                  return const Color(0xFF9A3412);
                }
                if (states.contains(WidgetState.hovered)) {
                  return primaryDark;
                }
                return actionFill;
              }),
            ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          foregroundColor: palette.textPrimary,
          backgroundColor: isDark
              ? const Color(0x991B1C20)
              : const Color(0xCCFFFFFF),
          side: BorderSide(color: palette.border, width: 1.0),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          textStyle: const TextStyle(
            fontFamily: uiFontFamily,
            fontFamilyFallback: cjkFontFallback,
            fontSize: 13.5,
            fontWeight: FontWeight.w600,
          ),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
          ),
        ),
      ),
      chipTheme: ChipThemeData(
        backgroundColor: palette.cardSubtleBg,
        selectedColor: palette.navActiveBg,
        disabledColor: palette.cardSubtleBg,
        side: BorderSide(color: palette.border, width: 1.0),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(9)),
        labelStyle: TextStyle(
          fontFamily: uiFontFamily,
          fontFamilyFallback: cjkFontFallback,
          color: palette.textSecondary,
          fontSize: 12.5,
          fontWeight: FontWeight.w600,
        ),
        secondaryLabelStyle: TextStyle(
          fontFamily: uiFontFamily,
          fontFamilyFallback: cjkFontFallback,
          color: palette.navActiveFg,
          fontSize: 12.5,
          fontWeight: FontWeight.w700,
        ),
        checkmarkColor: palette.navActiveFg,
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return Colors.white;
          }
          return isDark ? const Color(0xFFA1A1AA) : const Color(0xFF71717A);
        }),
        trackColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return brand;
          }
          return isDark ? const Color(0xFF23252B) : const Color(0xFFE4E2DC);
        }),
        trackOutlineColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return brand;
          }
          return palette.borderStrong;
        }),
      ),
      dialogTheme: DialogThemeData(
        backgroundColor: palette.cardBg,
        surfaceTintColor: Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: isDark
            ? const Color(0xFF23252B)
            : const Color(0xFF18181B),
        contentTextStyle: const TextStyle(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: BorderSide(
            color: isDark ? palette.borderStrong : const Color(0xFF27272A),
          ),
        ),
      ),
    );
  }
}
