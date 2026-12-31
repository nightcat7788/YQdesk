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

  /// Neutral surfaces keep the blue selection and the connection state distinct.
  static const YqPalette light = YqPalette(
    canvasBg: Color(0xFFF4F6F9),
    sidebarBg: Color(0xFFFBFCFE),
    cardBg: Color(0xFFFFFFFF),
    cardSubtleBg: Color(0xFFF1F4F8),
    cardHoverBg: Color(0xFFE9EFF6),
    cardShadow: Color(0x10192940),
    border: Color(0xFFDFE5ED),
    borderStrong: Color(0xFFC1CCDB),
    textPrimary: Color(0xFF202B3A),
    textSecondary: Color(0xFF4F6074),
    textMuted: Color(0xFF5C6B80),
    navActiveBg: Color(0xFFE6EEF9),
    navActiveBorder: Color(0xFFBDCEE4),
    navActiveFg: Color(0xFF34547E),
    okBg: Color(0xFFE9F3EF),
    okBorder: Color(0xFFB4D2C7),
    okFg: Color(0xFF2E695A),
    errorBg: Color(0xFFFCF0F0),
    errorBorder: Color(0xFFBD8185),
    errorFg: Color(0xFF963D45),
    infoBg: Color(0xFFEFF4FA),
    infoBorder: Color(0xFFC3D3E6),
    infoFg: Color(0xFF385A82),
    warnBg: Color(0xFFFAF4E8),
    warnBorder: Color(0xFFE0CEAC),
    warnFg: Color(0xFF795922),
  );

  static const YqPalette dark = YqPalette(
    canvasBg: Color(0xFF15191F),
    sidebarBg: Color(0xFF1B2027),
    cardBg: Color(0xFF212730),
    cardSubtleBg: Color(0xFF191E25),
    cardHoverBg: Color(0xFF29323E),
    cardShadow: Color(0x38090F17),
    border: Color(0xFF303944),
    borderStrong: Color(0xFF455263),
    textPrimary: Color(0xFFE9EEF5),
    textSecondary: Color(0xFFB1BDCC),
    textMuted: Color(0xFF929FB0),
    navActiveBg: Color(0xFF2A3A50),
    navActiveBorder: Color(0xFF425C7B),
    navActiveFg: Color(0xFFB4CEEF),
    okBg: Color(0xFF203732),
    okBorder: Color(0xFF41665B),
    okFg: Color(0xFF90C6B6),
    errorBg: Color(0xFF402B30),
    errorBorder: Color(0xFF8F555B),
    errorFg: Color(0xFFE6A5A5),
    infoBg: Color(0xFF253445),
    infoBorder: Color(0xFF4C6582),
    infoFg: Color(0xFFB4CEEF),
    warnBg: Color(0xFF39332A),
    warnBorder: Color(0xFF726043),
    warnFg: Color(0xFFDEC290),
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
  static const Color primary = Color(0xFF476997);
  static const Color primaryDark = Color(0xFF34547E);
  static const Color primaryHover = Color(0xFF8EAFDA);
  static const Color actionFill = Color(0xFF466995);
  static const Color dangerFill = Color(0xFFA4474C);
  static const Color emerald = Color(0xFF65A795);
  static const Color emeraldBright = Color(0xFF90C6B6);
  static const Color uuDeepSurface = Color(0xFF15191F);
  static const Color uuPanelSurface = Color(0xFF1B2027);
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
    colors: [Color(0xFF58749A), Color(0xFF425E83)],
  );

  /// A small change in lightness separates cards from the page.
  static LinearGradient glassCardGradient(bool isDark) => LinearGradient(
    begin: Alignment.topCenter,
    end: Alignment.bottomCenter,
    colors: isDark
        ? const [Color(0xFF222932), Color(0xFF20262F)]
        : const [Color(0xFFFFFFFF), Color(0xFFFCFDFE)],
  );

  /// Subtle inner edge on elevated surfaces.
  static Color glassSpecularHighlight(bool isDark) =>
      isDark ? const Color(0x0CFFFFFF) : const Color(0xE6FFFFFF);

  /// Inset surface for connection details.
  static LinearGradient uuHeroGradient(bool isDark) => LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: isDark
        ? const [Color(0xFF202833), Color(0xFF191E25)]
        : const [Color(0xFFF1F5FA), Color(0xFFFFFFFF)],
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
          borderSide: BorderSide(color: accent, width: 1.6),
        ),
        errorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: palette.errorFg, width: 1.2),
        ),
        focusedErrorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(11),
          borderSide: BorderSide(color: palette.errorFg, width: 1.6),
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
                      ? const Color(0x558EAFDA)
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
                  return const Color(0xFF2E486A);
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
          backgroundColor: palette.cardBg.withAlpha(isDark ? 153 : 204),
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
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(color: palette.border, width: 1.0),
        ),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: isDark ? palette.cardHoverBg : palette.textPrimary,
        contentTextStyle: const TextStyle(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: BorderSide(
            color: isDark ? palette.borderStrong : palette.textPrimary,
          ),
        ),
      ),
    );
  }
}
