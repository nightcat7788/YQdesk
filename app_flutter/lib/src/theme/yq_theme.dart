import 'package:material_ui/material_ui.dart';

/// Semantic high-contrast palette tokens shared across Light & Dark themes.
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

  static const YqPalette light = YqPalette(
    canvasBg: Color(0xFFF3F6FB),
    sidebarBg: Color(0xFFFFFFFF),
    cardBg: Color(0xFFFFFFFF),
    cardSubtleBg: Color(0xFFF8FAFD),
    cardHoverBg: Color(0xFFF0F5FF),
    cardShadow: Color(0x120F172A),
    border: Color(0xFFD8E1EE),
    borderStrong: Color(0xFF94A3B8),
    textPrimary: Color(0xFF0F172A),
    textSecondary: Color(0xFF334155),
    textMuted: Color(0xFF64748B),
    navActiveBg: Color(0xFFE8F0FF),
    navActiveBorder: Color(0xFF3370FF),
    navActiveFg: Color(0xFF1D4ED8),
    okBg: Color(0xFFECFDF3),
    okBorder: Color(0xFF16A34A),
    okFg: Color(0xFF14532D),
    errorBg: Color(0xFFFEF2F2),
    errorBorder: Color(0xFFDC2626),
    errorFg: Color(0xFF7F1D1D),
    infoBg: Color(0xFFEFF6FF),
    infoBorder: Color(0xFF2563EB),
    infoFg: Color(0xFF1E3A8A),
    warnBg: Color(0xFFFFFBEB),
    warnBorder: Color(0xFFD97706),
    warnFg: Color(0xFF78350F),
  );

  static const YqPalette dark = YqPalette(
    canvasBg: Color(0xFF0B111B),
    sidebarBg: Color(0xFF111827),
    cardBg: Color(0xFF161F2E),
    cardSubtleBg: Color(0xFF1D283A),
    cardHoverBg: Color(0xFF213047),
    cardShadow: Color(0x45000000),
    border: Color(0xFF2B394F),
    borderStrong: Color(0xFF64748B),
    textPrimary: Color(0xFFF8FAFC),
    textSecondary: Color(0xFFCBD5E1),
    textMuted: Color(0xFF94A3B8),
    navActiveBg: Color(0xFF1B3363),
    navActiveBorder: Color(0xFF5B93FF),
    navActiveFg: Color(0xFF93C5FD),
    okBg: Color(0xFF0B2E1E),
    okBorder: Color(0xFF22C55E),
    okFg: Color(0xFF86EFAC),
    errorBg: Color(0xFF341319),
    errorBorder: Color(0xFFF87171),
    errorFg: Color(0xFFFCA5A5),
    infoBg: Color(0xFF112647),
    infoBorder: Color(0xFF60A5FA),
    infoFg: Color(0xFFBFDBFE),
    warnBg: Color(0xFF33240C),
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

class YqTheme {
  YqTheme._();

  static const Color primary = Color(0xFF3370FF);
  static const Color primaryDark = Color(0xFF5B93FF);
  static const Color uuIndigo = Color(0xFF2B6CB0);
  static const Color uuDeepSurface = Color(0xFF0B111B);
  static const Color uuPanelSurface = Color(0xFF111827);
  static const double desktopBreakpoint = 760;

  /// High-clarity CJK + desktop UI font fallback stack.
  static const List<String> cjkFontFallback = [
    'Microsoft YaHei UI',
    'PingFang SC',
    'Noto Sans CJK SC',
    'Segoe UI',
    'sans-serif',
  ];

  /// Monospace tabular-figures style for device IDs, codes, MACs, and telemetry.
  static TextStyle monoStyle({
    required Color color,
    double fontSize = 14,
    FontWeight fontWeight = FontWeight.w600,
    double? letterSpacing,
    double? height,
  }) {
    return TextStyle(
      color: color,
      fontFamily: 'Consolas',
      fontFamilyFallback: const [
        'JetBrains Mono',
        'SF Mono',
        'Menlo',
        'monospace',
      ],
      fontSize: fontSize,
      fontWeight: fontWeight,
      letterSpacing: letterSpacing,
      height: height,
      fontFeatures: const [FontFeature.tabularFigures()],
    );
  }

  static const LinearGradient uuAccentGradient = LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: [Color(0xFF3370FF), Color(0xFF2B6CB0)],
  );

  static LinearGradient uuHeroGradient(bool isDark) => LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: isDark
        ? const [Color(0xFF132240), Color(0xFF111827)]
        : const [Color(0xFFEEF4FF), Color(0xFFFFFFFF)],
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
    final brand = isDark ? primaryDark : primary;
    final colorScheme = ColorScheme(
      brightness: brightness,
      primary: brand,
      onPrimary: isDark ? const Color(0xFF061229) : Colors.white,
      secondary: isDark ? const Color(0xFF38BDF8) : const Color(0xFF0284C7),
      onSecondary: isDark ? const Color(0xFF051824) : Colors.white,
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
          side: BorderSide(color: palette.border, width: 1.2),
        ),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: palette.cardBg,
        surfaceTintColor: Colors.transparent,
        elevation: isDark ? 10 : 6,
        shadowColor: palette.cardShadow,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: palette.border, width: 1.2),
        ),
        textStyle: TextStyle(
          color: palette.textPrimary,
          fontSize: 13.5,
          fontWeight: FontWeight.w500,
          fontFamilyFallback: cjkFontFallback,
        ),
      ),
      tooltipTheme: TooltipThemeData(
        decoration: BoxDecoration(
          color: isDark ? const Color(0xFF1E293B) : const Color(0xFF0F172A),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: isDark ? palette.border : Colors.transparent,
          ),
        ),
        textStyle: const TextStyle(
          color: Colors.white,
          fontSize: 12,
          fontWeight: FontWeight.w500,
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
        hintStyle: TextStyle(color: palette.textMuted, fontSize: 14),
        labelStyle: TextStyle(
          color: palette.textSecondary,
          fontWeight: FontWeight.w500,
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: palette.border, width: 1.3),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: brand, width: 2),
        ),
        errorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: palette.errorBorder, width: 1.5),
        ),
        focusedErrorBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: BorderSide(color: palette.errorBorder, width: 2),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          backgroundColor: brand,
          foregroundColor: isDark ? const Color(0xFF061229) : Colors.white,
          padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 13),
          textStyle: const TextStyle(fontSize: 14, fontWeight: FontWeight.w700),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
          ),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          foregroundColor: palette.textPrimary,
          side: BorderSide(color: palette.borderStrong, width: 1.2),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          textStyle: const TextStyle(fontSize: 14, fontWeight: FontWeight.w600),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
          ),
        ),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return Colors.white;
          }
          return isDark ? const Color(0xFFCBD5E1) : const Color(0xFF64748B);
        }),
        trackColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return brand;
          }
          return isDark ? const Color(0xFF283548) : const Color(0xFFE2E8F0);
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
          side: BorderSide(color: palette.border, width: 1.2),
        ),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: isDark
            ? const Color(0xFF1E293B)
            : const Color(0xFF0F172A),
        contentTextStyle: const TextStyle(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
      ),
    );
  }
}
