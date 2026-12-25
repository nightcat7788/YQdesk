import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// High-contrast semantic feedback banner (green = ok, red = error, blue = info).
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
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
        decoration: BoxDecoration(
          color: bg,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: border, width: 1.4),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Padding(
              padding: const EdgeInsets.only(top: 1),
              child: Icon(icon, size: 19, color: border),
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
                      fontSize: 13,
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
/// Light and Dark themes.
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
    final brand = Theme.of(context).colorScheme.primary;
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
              width: value ? 1.5 : 1.1,
            ),
          ),
          child: Row(
            children: [
              AnimatedContainer(
                duration: const Duration(milliseconds: 140),
                width: 22,
                height: 22,
                decoration: BoxDecoration(
                  color: value ? brand : p.cardBg,
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(
                    color: value ? brand : p.borderStrong,
                    width: 1.8,
                  ),
                ),
                child: value
                    ? Icon(
                        Icons.check_rounded,
                        size: 16,
                        color: Theme.of(context).colorScheme.onPrimary,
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
                        fontSize: 14,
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

/// High-contrast segmented pill selector for Theme mode, permission, refresh mode, etc.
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
    final brand = Theme.of(context).colorScheme.primary;
    final onBrand = Theme.of(context).colorScheme.onPrimary;

    final children = options
        .map((opt) {
          final selected = opt.value == value;
          final pill = Material(
            color: selected ? brand : Colors.transparent,
            borderRadius: BorderRadius.circular(9),
            child: InkWell(
              borderRadius: BorderRadius.circular(9),
              onTap: () => onChanged(opt.value),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 9,
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    if (opt.icon != null) ...[
                      Icon(
                        opt.icon,
                        size: 16,
                        color: selected ? onBrand : p.textSecondary,
                      ),
                      const SizedBox(width: 6),
                    ],
                    Flexible(
                      child: Text(
                        opt.label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: selected
                              ? FontWeight.w700
                              : FontWeight.w600,
                          color: selected ? onBrand : p.textPrimary,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          );
          return expand ? Expanded(child: pill) : pill;
        })
        .toList(growable: false);

    return Container(
      padding: const EdgeInsets.all(4),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: p.border, width: 1.2),
      ),
      child: expand
          ? Row(children: children)
          : Wrap(spacing: 4, runSpacing: 4, children: children),
    );
  }
}

/// Desktop micro-interaction hover container with subtle ambient shadow & border highlight.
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
    final baseBg =
        widget.backgroundColor ?? (widget.elevated ? p.cardBg : p.cardSubtleBg);
    final hoverBg = widget.hoverBackgroundColor ?? p.cardHoverBg;
    final baseBorder = widget.borderColor ?? p.border;
    final hoverBorder =
        widget.hoverBorderColor ?? p.navActiveBorder.withAlpha(170);
    final radius = BorderRadius.circular(widget.borderRadius);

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
          color: _hovered ? hoverBg : baseBg,
          borderRadius: radius,
          border: Border.all(
            color: _hovered ? hoverBorder : baseBorder,
            width: _hovered ? 1.35 : 1.15,
          ),
          boxShadow: _hovered
              ? [
                  BoxShadow(
                    color: p.cardShadow,
                    blurRadius: 16,
                    offset: const Offset(0, 5),
                  ),
                ]
              : (widget.elevated
                    ? [
                        BoxShadow(
                          color: p.cardShadow,
                          blurRadius: 10,
                          offset: const Offset(0, 2),
                        ),
                      ]
                    : null),
        ),
        child: Material(
          color: Colors.transparent,
          borderRadius: radius,
          child: widget.onTap != null
              ? InkWell(
                  borderRadius: radius,
                  onTap: widget.onTap,
                  hoverColor: Colors.transparent,
                  child: Padding(padding: widget.padding, child: widget.child),
                )
              : Padding(padding: widget.padding, child: widget.child),
        ),
      ),
    );
  }
}

/// Consistent bordered card container with optional header title & action.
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
    return Container(
      decoration: BoxDecoration(
        color: p.cardBg,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: p.border, width: 1.2),
        boxShadow: [
          BoxShadow(
            color: p.cardShadow,
            blurRadius: 14,
            offset: const Offset(0, 3),
          ),
        ],
      ),
      child: Material(
        color: Colors.transparent,
        borderRadius: BorderRadius.circular(14),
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
                              fontSize: 16,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          if (subtitle != null && subtitle!.isNotEmpty) ...[
                            const SizedBox(height: 4),
                            Text(
                              subtitle!,
                              style: TextStyle(
                                color: p.textSecondary,
                                fontSize: 13,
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
      ),
    );
  }
}
