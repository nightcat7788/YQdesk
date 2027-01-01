import 'package:material_ui/material_ui.dart';

/// Shared semantic colors for the light and dark blue-grey themes.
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

  /// Neutral navigation keeps the primary action and online state distinct.
  static const YqPalette light = YqPalette(
    canvasBg: Color(0xFFFFFFFF),
    sidebarBg: Color(0xFFFAFAFA),
    cardBg: Color(0xFFFFFFFF),
    cardSubtleBg: Color(0xFFF5F5F5),
    cardHoverBg: Color(0xFFEEEEEE),
    cardShadow: Color(0x0F000000),
    border: Color(0xFFE5E5E5),
    borderStrong: Color(0xFFD4D4D4),
    textPrimary: Color(0xFF0A0A0A),
    textSecondary: Color(0xFF525252),
    textMuted: Color(0xFF666666),
    navActiveBg: Color(0xFFE7E7E7),
    navActiveBorder: Color(0xFFD4D4D4),
    navActiveFg: Color(0xFF101010),
    okBg: Color(0xFFECFDF5),
    okBorder: Color(0xFFA7E8CA),
    okFg: Color(0xFF04714D),
    errorBg: Color(0xFFFEF2F2),
    errorBorder: Color(0xFFFECACA),
    errorFg: Color(0xFFB91C1C),
    infoBg: Color(0xFFEFF6FF),
    infoBorder: Color(0xFFBFDBFE),
    infoFg: Color(0xFF1D4ED8),
    warnBg: Color(0xFFFFF8E8),
    warnBorder: Color(0xFFFAD9A1),
    warnFg: Color(0xFF925408),
  );

  static const YqPalette dark = YqPalette(
    canvasBg: Color(0xFF0A0A0A),
    sidebarBg: Color(0xFF171717),
    cardBg: Color(0xFF171717),
    cardSubtleBg: Color(0xFF242424),
    cardHoverBg: Color(0xFF2D2D2D),
    cardShadow: Color(0x38000000),
    border: Color(0xFF303030),
    borderStrong: Color(0xFF444444),
    textPrimary: Color(0xFFFAFAFA),
    textSecondary: Color(0xFFC6C6C6),
    textMuted: Color(0xFFA6A6A6),
    navActiveBg: Color(0xFF303030),
    navActiveBorder: Color(0xFF454545),
    navActiveFg: Color(0xFFFAFAFA),
    okBg: Color(0xFF102C21),
    okBorder: Color(0xFF21543E),
    okFg: Color(0xFF6EE7B7),
    errorBg: Color(0xFF351A1C),
    errorBorder: Color(0xFF642F32),
    errorFg: Color(0xFFFCA5A5),
    infoBg: Color(0xFF152846),
    infoBorder: Color(0xFF244A80),
    infoFg: Color(0xFF93C5FD),
    warnBg: Color(0xFF332710),
    warnBorder: Color(0xFF664D17),
    warnFg: Color(0xFFFCD38F),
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

/// Horizontal logo with the outlined YQdesk lettering for wide headers.
class YqBrandLogo extends StatelessWidget {
  const YqBrandLogo({super.key, this.height = 32});

  final double height;

  @override
  Widget build(BuildContext context) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    return Image.asset(
      dark
          ? 'assets/brand/yqdesk_logo_dark.png'
          : 'assets/brand/yqdesk_logo.png',
      semanticLabel: 'YQdesk',
      width: height * 539 / 111,
      height: height,
      fit: BoxFit.contain,
      alignment: Alignment.centerLeft,
      filterQuality: FilterQuality.medium,
      errorBuilder: (context, error, stackTrace) => const Text('YQdesk'),
    );
  }
}

/// Square application mark. The asset fills the tile so it is clipped only once.
class YqBrandMark extends StatelessWidget {
  const YqBrandMark({super.key, this.size = 34, this.borderRadius});

  static const String assetPath = 'assets/brand/yqdesk_icon.png';
  static const String darkAssetPath = 'assets/brand/yqdesk_icon_dark.png';

  final double size;
  final double? borderRadius;

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final radius = BorderRadius.circular(borderRadius ?? (size * 0.27));
    final rimColor = isDark ? const Color(0x2EFFFFFF) : const Color(0x1F202B3A);

    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        borderRadius: radius,
        boxShadow: [
          BoxShadow(
            color: isDark ? const Color(0x4A000000) : const Color(0x1A202B3A),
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
          isDark ? darkAssetPath : assetPath,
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

  // Keep filled controls dark enough for white labels on both surfaces.
  static const Color primary = Color(0xFF1D4ED8);
  static const Color primaryDark = Color(0xFF1E40AF);
  static const Color primaryHover = Color(0xFF93C5FD);
  static const Color actionFill = Color(0xFF2563EB);
  static const Color dangerFill = Color(0xFFB91C1C);
  static const Color emerald = Color(0xFF10B981);
  static const Color emeraldBright = Color(0xFF6EE7B7);
  static const Color uuDeepSurface = Color(0xFF0A0A0A);
  static const Color uuPanelSurface = Color(0xFF171717);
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

  /// A restrained tint for account avatars and the fallback logo.
  static const LinearGradient uuAccentGradient = LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: [actionFill, primary],
  );

  /// A small change in lightness separates cards from the page.
  static LinearGradient glassCardGradient(bool isDark) => LinearGradient(
    begin: Alignment.topCenter,
    end: Alignment.bottomCenter,
    colors: isDark
        ? const [Color(0xFF191919), Color(0xFF171717)]
        : const [Color(0xFFFFFFFF), Color(0xFFFEFEFE)],
  );

  /// Subtle inner edge on elevated surfaces.
  static Color glassSpecularHighlight(bool isDark) =>
      isDark ? const Color(0x0CFFFFFF) : const Color(0xE6FFFFFF);

  /// Inset surface for connection details.
  static LinearGradient uuHeroGradient(bool isDark) => LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: isDark
        ? const [Color(0xFF222222), Color(0xFF171717)]
        : const [Color(0xFFF5F5F5), Color(0xFFFFFFFF)],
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
    final accent = isDark ? primaryHover : primary;
    final colorScheme =
        ColorScheme.fromSeed(
          seedColor: primary,
          brightness: brightness,
        ).copyWith(
          primary: accent,
          onPrimary: isDark ? palette.canvasBg : Colors.white,
          primaryContainer: palette.navActiveBg,
          onPrimaryContainer: palette.navActiveFg,
          secondary: palette.navActiveFg,
          onSecondary: isDark ? palette.canvasBg : Colors.white,
          secondaryContainer: palette.navActiveBg,
          onSecondaryContainer: palette.navActiveFg,
          error: palette.errorFg,
          onError: isDark ? palette.canvasBg : Colors.white,
          errorContainer: palette.errorBg,
          onErrorContainer: palette.errorFg,
          surface: palette.cardBg,
          onSurface: palette.textPrimary,
          onSurfaceVariant: palette.textSecondary,
          surfaceContainerLowest: palette.canvasBg,
          surfaceContainerLow: palette.cardBg,
          surfaceContainer: palette.cardBg,
          surfaceContainerHigh: palette.cardHoverBg,
          surfaceTint: Colors.transparent,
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
      dividerTheme: DividerThemeData(color: palette.border, thickness: 1),
      splashFactory: NoSplash.splashFactory,
      hoverColor: palette.textPrimary.withAlpha(12),
      extensions: [palette],
      cardTheme: CardThemeData(
        color: palette.cardBg,
        elevation: 0,
        margin: EdgeInsets.zero,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: palette.cardBg,
        surfaceTintColor: Colors.transparent,
        elevation: 5,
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
          color: isDark ? palette.cardHoverBg : palette.textPrimary,
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: isDark ? palette.borderStrong : palette.textPrimary,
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
        fillColor: palette.canvasBg,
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
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: palette.border, width: 1.0),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: accent, width: 1.6),
        ),
        errorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: palette.errorFg, width: 1.2),
        ),
        focusedErrorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: palette.errorFg, width: 1.6),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style:
            FilledButton.styleFrom(
              backgroundColor: actionFill,
              foregroundColor: Colors.white,
              elevation: 0,
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 11),
              textStyle: const TextStyle(
                fontFamily: uiFontFamily,
                fontFamilyFallback: cjkFontFallback,
                fontSize: 13.5,
                fontWeight: FontWeight.w600,
              ),
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(8),
                side: BorderSide(
                  color: isDark
                      ? const Color(0x3593C5FD)
                      : const Color(0x14FFFFFF),
                  width: 1.0,
                ),
              ),
            ).copyWith(
              backgroundColor: WidgetStateProperty.resolveWith((states) {
                if (states.contains(WidgetState.disabled)) {
                  return palette.cardHoverBg;
                }
                if (states.contains(WidgetState.pressed)) {
                  return const Color(0xFF1E3A8A);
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
          backgroundColor: palette.cardBg,
          side: BorderSide(color: palette.border, width: 1.0),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          textStyle: const TextStyle(
            fontFamily: uiFontFamily,
            fontFamilyFallback: cjkFontFallback,
            fontSize: 13.5,
            fontWeight: FontWeight.w600,
          ),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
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
          return palette.textSecondary;
        }),
        trackColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return actionFill;
          }
          return isDark ? palette.cardHoverBg : palette.border;
        }),
        trackOutlineColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return actionFill;
          }
          return palette.borderStrong;
        }),
      ),
      dialogTheme: DialogThemeData(
        backgroundColor: palette.cardBg,
        surfaceTintColor: Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: isDark ? palette.cardHoverBg : palette.textPrimary,
        contentTextStyle: const TextStyle(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8),
          side: BorderSide(
            color: isDark ? palette.borderStrong : palette.textPrimary,
          ),
        ),
      ),
    );
  }
}
