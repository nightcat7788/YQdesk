import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// High-contrast semantic feedback banner (emerald = ok, red = error, sapphire = info).
class YqStatusBanner extends StatelessWidget {
  const YqStatusBanner({
    super.key,
    required this.kind,
    required this.message,
    this.title,
    this.trailing,
  });

  final YqNetworkStatusKind kind;
  final String message;
  final String? title;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) {
    if (kind == YqNetworkStatusKind.none || message.trim().isEmpty) {
      return const SizedBox.shrink();
    }

    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    late final Color bg;
    late final Color border;
    late final Color fg;
    late final IconData icon;

    switch (kind) {
      case YqNetworkStatusKind.ok:
        bg = p.okBg;
        border = p.okBorder;
        fg = p.okFg;
        icon = Icons.check_circle_rounded;
      case YqNetworkStatusKind.error:
        bg = p.errorBg;
        border = p.errorBorder;
        fg = p.errorFg;
        icon = Icons.error_rounded;
      case YqNetworkStatusKind.info:
      case YqNetworkStatusKind.none:
        bg = p.infoBg;
        border = p.infoBorder;
        fg = p.infoFg;
        icon = Icons.info_rounded;
    }

    return Semantics(
      liveRegion: true,
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 180),
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
        decoration: BoxDecoration(
          color: bg,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(
            color: border.withAlpha(isDark ? 190 : 210),
            width: 1.0,
          ),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Padding(
              padding: const EdgeInsets.only(top: 1),
              child: Icon(icon, size: 18, color: border),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (title != null && title!.isNotEmpty) ...[
                    Text(
                      title!,
                      style: TextStyle(
                        color: fg,
                        fontSize: 13,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 2),
                  ],
                  Text(
                    message,
                    style: TextStyle(
                      color: fg,
                      fontSize: 12.8,
                      height: 1.4,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
            ),
            if (trailing != null) ...[const SizedBox(width: 8), trailing!],
          ],
        ),
      ),
    );
  }
}

/// Custom high-contrast checkbox row with unmistakable active state in both
/// Frosted Porcelain and Obsidian Liquid Glass themes.
class YqCheckTile extends StatelessWidget {
  const YqCheckTile({
    super.key,
    required this.value,
    required this.title,
    this.subtitle,
    required this.onChanged,
  });

  final bool value;
  final String title;
  final String? subtitle;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final checkFill = isDark ? const Color(0xFF2F6FED) : YqTheme.primary;
    return Material(
      color: value ? p.navActiveBg : p.cardSubtleBg,
      borderRadius: BorderRadius.circular(12),
      child: InkWell(
        borderRadius: BorderRadius.circular(12),
        onTap: () => onChanged(!value),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(12),
            border: Border.all(
              color: value ? p.navActiveBorder : p.border,
              width: 1.0,
            ),
          ),
          child: Row(
            children: [
              AnimatedContainer(
                duration: const Duration(milliseconds: 140),
                width: 21,
                height: 21,
                decoration: BoxDecoration(
                  color: value ? checkFill : p.cardBg,
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(
                    color: value ? p.navActiveBorder : p.borderStrong,
                    width: 1.4,
                  ),
                ),
                child: value
                    ? const Icon(
                        Icons.check_rounded,
                        size: 15,
                        color: Colors.white,
                      )
                    : null,
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      title,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 13.8,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    if (subtitle != null && subtitle!.isNotEmpty) ...[
                      const SizedBox(height: 2),
                      Text(
                        subtitle!,
                        style: TextStyle(
                          color: p.textSecondary,
                          fontSize: 12.5,
                          height: 1.35,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class YqPillOption<T> {
  const YqPillOption({required this.value, required this.label, this.icon});

  final T value;
  final String label;
  final IconData? icon;
}

/// Precision liquid-glass segmented pill selector for Theme mode, permission,
/// refresh mode, color sampling, and GNB networking mode.
class YqSegmentedPills<T> extends StatelessWidget {
  const YqSegmentedPills({
    super.key,
    required this.options,
    required this.value,
    required this.onChanged,
    this.expand = false,
  });

  final List<YqPillOption<T>> options;
  final T value;
  final ValueChanged<T> onChanged;
  final bool expand;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final activeFill = isDark ? const Color(0xFF2F6FED) : YqTheme.primary;

    final children = options
        .map((opt) {
          final selected = opt.value == value;
          final pill = AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            curve: Curves.easeOutCubic,
            decoration: BoxDecoration(
              color: selected ? activeFill : Colors.transparent,
              borderRadius: BorderRadius.circular(9),
              border: Border.all(
                color: selected
                    ? (isDark
                          ? const Color(0x5593C5FD)
                          : const Color(0x26FFFFFF))
                    : Colors.transparent,
                width: 1.0,
              ),
              boxShadow: selected
                  ? [
                      BoxShadow(
                        color: activeFill.withAlpha(isDark ? 70 : 45),
                        blurRadius: 8,
                        offset: const Offset(0, 2),
                      ),
                    ]
                  : null,
            ),
            child: Material(
              color: Colors.transparent,
              borderRadius: BorderRadius.circular(9),
              child: InkWell(
                borderRadius: BorderRadius.circular(9),
                onTap: () => onChanged(opt.value),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 13,
                    vertical: 8.5,
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    mainAxisAlignment: MainAxisAlignment.center,
                    children: [
                      if (opt.icon != null) ...[
                        Icon(
                          opt.icon,
                          size: 15.5,
                          color: selected ? Colors.white : p.textSecondary,
                        ),
                        const SizedBox(width: 6),
                      ],
                      Flexible(
                        child: Text(
                          opt.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 12.8,
                            fontWeight: selected
                                ? FontWeight.w700
                                : FontWeight.w600,
                            color: selected ? Colors.white : p.textPrimary,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          );
          return expand ? Expanded(child: pill) : pill;
        })
        .toList(growable: false);

    return Container(
      padding: const EdgeInsets.all(3.5),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: p.border, width: 1.0),
      ),
      child: expand
          ? Row(children: children)
          : Wrap(spacing: 4, runSpacing: 4, children: children),
    );
  }
}

/// Liquid-glass desktop micro-interaction hover container with 1px specular
/// top highlight, crisp border, and subtle ambient depth shadow.
class YqHoverCard extends StatefulWidget {
  const YqHoverCard({
    super.key,
    required this.child,
    this.onTap,
    this.padding = const EdgeInsets.all(14),
    this.borderRadius = 12,
    this.backgroundColor,
    this.hoverBackgroundColor,
    this.borderColor,
    this.hoverBorderColor,
    this.elevated = false,
  });

  final Widget child;
  final VoidCallback? onTap;
  final EdgeInsetsGeometry padding;
  final double borderRadius;
  final Color? backgroundColor;
  final Color? hoverBackgroundColor;
  final Color? borderColor;
  final Color? hoverBorderColor;
  final bool elevated;

  @override
  State<YqHoverCard> createState() => _YqHoverCardState();
}

class _YqHoverCardState extends State<YqHoverCard> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final baseBg =
        widget.backgroundColor ?? (widget.elevated ? p.cardBg : p.cardSubtleBg);
    final hoverBg = widget.hoverBackgroundColor ?? p.cardHoverBg;
    final baseBorder = widget.borderColor ?? p.border;
    final hoverBorder =
        widget.hoverBorderColor ??
        p.navActiveBorder.withAlpha(isDark ? 165 : 135);
    final radius = BorderRadius.circular(widget.borderRadius);
    final useGlassGradient =
        widget.elevated && widget.backgroundColor == null && !_hovered;
    final specular = YqTheme.glassSpecularHighlight(isDark);

    return MouseRegion(
      cursor: widget.onTap != null
          ? SystemMouseCursors.click
          : MouseCursor.defer,
      onEnter: (_) {
        if (!_hovered) setState(() => _hovered = true);
      },
      onExit: (_) {
        if (_hovered) setState(() => _hovered = false);
      },
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 160),
        curve: Curves.easeOutCubic,
        decoration: BoxDecoration(
          color: useGlassGradient ? null : (_hovered ? hoverBg : baseBg),
          gradient: useGlassGradient
              ? YqTheme.glassCardGradient(isDark)
              : null,
          borderRadius: radius,
          border: Border.all(
            color: _hovered ? hoverBorder : baseBorder,
            width: 1.0,
          ),
          boxShadow: _hovered
              ? [
                  BoxShadow(
                    color: p.cardShadow,
                    blurRadius: isDark ? 20 : 14,
                    offset: const Offset(0, 6),
                  ),
                ]
              : (widget.elevated
                    ? [
                        BoxShadow(
                          color: p.cardShadow,
                          blurRadius: isDark ? 16 : 10,
                          offset: const Offset(0, 3),
                        ),
                      ]
                    : null),
        ),
        child: ClipRRect(
          borderRadius: radius,
          child: Stack(
            children: [
              Material(
                color: Colors.transparent,
                borderRadius: radius,
                child: widget.onTap != null
                    ? InkWell(
                        borderRadius: radius,
                        onTap: widget.onTap,
                        hoverColor: Colors.transparent,
                        child: Padding(
                          padding: widget.padding,
                          child: widget.child,
                        ),
                      )
                    : Padding(padding: widget.padding, child: widget.child),
              ),
              if (widget.elevated || _hovered)
                Positioned(
                  top: 0,
                  left: 0,
                  right: 0,
                  child: IgnorePointer(
                    child: Container(
                      height: 1,
                      decoration: BoxDecoration(
                        gradient: LinearGradient(
                          colors: [
                            specular.withAlpha(0),
                            specular,
                            specular,
                            specular.withAlpha(0),
                          ],
                          stops: const [0.0, 0.08, 0.92, 1.0],
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Liquid-Glass section card container featuring micro-gradient surface,
/// top 1px specular inner highlight strip (dark rgba(255,255,255,0.07) /
/// light rgba(255,255,255,0.9)), 1px crisp border, and soft depth shadow.
class YqSectionCard extends StatelessWidget {
  const YqSectionCard({
    super.key,
    this.title,
    this.subtitle,
    this.trailing,
    required this.child,
    this.padding = const EdgeInsets.all(20),
    this.expandChild = false,
  });

  final String? title;
  final String? subtitle;
  final Widget? trailing;
  final Widget child;
  final EdgeInsetsGeometry padding;
  final bool expandChild;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final radius = BorderRadius.circular(14);
    final specular = isDark
        ? const Color(0x12FFFFFF) // rgba(255, 255, 255, 0.07)
        : const Color(0xE6FFFFFF); // rgba(255, 255, 255, 0.90)

    final content = Material(
      color: Colors.transparent,
      borderRadius: radius,
      child: Padding(
        padding: padding,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: expandChild ? MainAxisSize.max : MainAxisSize.min,
          children: [
            if (title != null) ...[
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          title!,
                          style: TextStyle(
                            color: p.textPrimary,
                            fontSize: 15.5,
                            fontWeight: FontWeight.w700,
                            letterSpacing: 0.1,
                          ),
                        ),
                        if (subtitle != null && subtitle!.isNotEmpty) ...[
                          const SizedBox(height: 4),
                          Text(
                            subtitle!,
                            style: TextStyle(
                              color: p.textSecondary,
                              fontSize: 12.8,
                              height: 1.38,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                  if (trailing != null) ...[
                    const SizedBox(width: 12),
                    trailing!,
                  ],
                ],
              ),
              const SizedBox(height: 16),
            ],
            if (expandChild) Expanded(child: child) else child,
          ],
        ),
      ),
    );

    return Container(
      decoration: BoxDecoration(
        color: p.cardBg,
        gradient: YqTheme.glassCardGradient(isDark),
        borderRadius: radius,
        border: Border.all(color: p.border, width: 1.0),
        boxShadow: [
          BoxShadow(
            color: p.cardShadow,
            blurRadius: isDark ? 24 : 16,
            offset: Offset(0, isDark ? 8 : 4),
          ),
        ],
      ),
      child: ClipRRect(
        borderRadius: radius,
        child: Stack(
          fit: expandChild ? StackFit.expand : StackFit.loose,
          children: [
            content,
            Positioned(
              top: 0,
              left: 0,
              right: 0,
              child: IgnorePointer(
                child: Container(
                  key: const Key('section_card_specular_highlight'),
                  height: 1,
                  decoration: BoxDecoration(
                    gradient: LinearGradient(
                      colors: [
                        specular.withAlpha(0),
                        specular,
                        specular,
                        specular.withAlpha(0),
                      ],
                      stops: const [0.0, 0.06, 0.94, 1.0],
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
