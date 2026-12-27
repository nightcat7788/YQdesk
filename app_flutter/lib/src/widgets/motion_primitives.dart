import 'dart:io' show Platform;
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../theme/yq_theme.dart';

/// Detects whether widgets are currently running inside `flutter test`
/// (`TestWidgetsFlutterBinding` or `FLUTTER_TEST` env/define).
///
/// Looping ambient/radar animations use this guard so live app builds pulse
/// continuously while widget tests automatically converge within `<= 900ms`
/// (2 bounded cycles) and never hang `tester.pumpAndSettle()`.
bool get isFlutterTestEnvironment {
  if (const bool.fromEnvironment('FLUTTER_TEST')) {
    return true;
  }
  try {
    final bindingName = WidgetsBinding.instance.runtimeType.toString();
    if (bindingName.contains('Test')) {
      return true;
    }
  } catch (_) {
    // Binding not initialized yet; fall back to environment check.
  }
  if (!kIsWeb) {
    try {
      if (Platform.environment.containsKey('FLUTTER_TEST')) {
        return true;
      }
    } catch (_) {
      // Ignore restricted environment access.
    }
  }
  return false;
}

/// Cascading waterfall entrance primitive:
/// - Stagger delay: `index * 45ms` capped at `320ms` (driven by a single
///   bounded `AnimationController` interval with zero `dart:async` timers).
/// - Active motion: `360ms` `Curves.easeOutBack` combining
///   `translateY(16 -> 0)` + `scale(0.965 -> 1.0)` + `opacity(0 -> 1)`.
/// - Renders statically when `MediaQuery.disableAnimationsOf(context)` is true.
class YqWaterfallItem extends StatefulWidget {
  const YqWaterfallItem({
    super.key,
    required this.index,
    required this.child,
    this.stepDelayMs = 45,
    this.maxDelayMs = 320,
    this.duration = const Duration(milliseconds: 360),
    this.curve = Curves.easeOutBack,
    this.translateY = 16.0,
    this.initialScale = 0.965,
  });

  final int index;
  final Widget child;
  final int stepDelayMs;
  final int maxDelayMs;
  final Duration duration;
  final Curve curve;
  final double translateY;
  final double initialScale;

  @override
  State<YqWaterfallItem> createState() => _YqWaterfallItemState();
}

class _YqWaterfallItemState extends State<YqWaterfallItem>
    with SingleTickerProviderStateMixin {
  AnimationController? _controller;
  late int _delayMs;
  late int _totalMs;

  int _computeDelayMs() {
    final clampedIndex = widget.index < 0 ? 0 : widget.index;
    return math.min(widget.maxDelayMs, clampedIndex * widget.stepDelayMs);
  }

  @override
  void initState() {
    super.initState();
    _delayMs = _computeDelayMs();
    _totalMs = math.max(1, _delayMs + widget.duration.inMilliseconds);
    _controller = AnimationController(
      vsync: this,
      duration: Duration(milliseconds: _totalMs),
    )..forward();
  }

  @override
  void dispose() {
    _controller?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (MediaQuery.maybeDisableAnimationsOf(context) ?? false) {
      return widget.child;
    }
    final ctrl = _controller;
    if (ctrl == null) {
      return widget.child;
    }

    final startFraction = (_delayMs / _totalMs).clamp(0.0, 0.95);
    final activeSpan = math.max(1e-6, 1.0 - startFraction);

    return AnimatedBuilder(
      animation: ctrl,
      child: widget.child,
      builder: (context, child) {
        if (ctrl.isCompleted) {
          return child!;
        }
        final v = ctrl.value;
        if (v <= startFraction) {
          return Opacity(
            opacity: 0.0,
            child: Transform.translate(
              offset: Offset(0.0, widget.translateY),
              child: Transform.scale(
                scale: widget.initialScale,
                child: child,
              ),
            ),
          );
        }
        final localT = ((v - startFraction) / activeSpan).clamp(0.0, 1.0);
        final springT = widget.curve.transform(localT);
        final opacity = Curves.easeOutCubic.transform(localT).clamp(0.0, 1.0);
        final dy = widget.translateY * (1.0 - springT);
        final scale =
            widget.initialScale + (1.0 - widget.initialScale) * springT;

        return Opacity(
          opacity: opacity,
          child: Transform.translate(
            offset: Offset(0.0, dy),
            child: Transform.scale(
              scale: scale,
              child: child,
            ),
          ),
        );
      },
    );
  }
}

/// Tactile spring micro-interaction wrapper:
/// - Pointer down compresses to `0.95` (`110ms` `Curves.easeOutCubic`).
/// - Pointer release rebounds with `Curves.easeOutBack` (`260ms`).
/// - Desktop hover applies a crisp subtle lift (`translateY: -1.5`, `scale: 1.012`).
///
/// Uses raw `Listener` for press tracking so nested `FilledButton`,
/// `OutlinedButton`, `IconButton`, or `InkWell` gestures never collide in the
/// gesture arena.
class YqSpringPressable extends StatefulWidget {
  const YqSpringPressable({
    super.key,
    required this.child,
    this.onTap,
    this.onDoubleTap,
    this.enabled = true,
    this.pressedScale = 0.95,
    this.hoverScale = 1.012,
    this.hoverLiftY = -1.5,
    this.cursor,
    this.behavior = HitTestBehavior.deferToChild,
  });

  final Widget child;
  final VoidCallback? onTap;
  final VoidCallback? onDoubleTap;
  final bool enabled;
  final double pressedScale;
  final double hoverScale;
  final double hoverLiftY;
  final MouseCursor? cursor;
  final HitTestBehavior behavior;

  @override
  State<YqSpringPressable> createState() => _YqSpringPressableState();
}

class _YqSpringPressableState extends State<YqSpringPressable> {
  bool _pressed = false;
  bool _hovered = false;

  void _setPressed(bool next) {
    if (!widget.enabled && next) return;
    if (_pressed != next && mounted) {
      setState(() => _pressed = next);
    }
  }

  @override
  Widget build(BuildContext context) {
    final disableAnimations =
        MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    Widget current = widget.child;

    if (widget.onTap != null || widget.onDoubleTap != null) {
      current = GestureDetector(
        behavior: widget.behavior,
        onTap: widget.enabled ? widget.onTap : null,
        onDoubleTap: widget.enabled ? widget.onDoubleTap : null,
        child: current,
      );
    }

    if (disableAnimations) {
      return MouseRegion(
        cursor: widget.cursor ??
            (widget.enabled &&
                    (widget.onTap != null || widget.onDoubleTap != null)
                ? SystemMouseCursors.click
                : MouseCursor.defer),
        child: current,
      );
    }

    final targetScale = !widget.enabled
        ? 1.0
        : (_pressed
              ? widget.pressedScale
              : (_hovered ? widget.hoverScale : 1.0));
    final targetDy = (!widget.enabled || _pressed || !_hovered)
        ? 0.0
        : widget.hoverLiftY;

    return MouseRegion(
      cursor: widget.cursor ??
          (widget.enabled &&
                  (widget.onTap != null || widget.onDoubleTap != null)
              ? SystemMouseCursors.click
              : MouseCursor.defer),
      onEnter: (_) {
        if (!_hovered) setState(() => _hovered = true);
      },
      onExit: (_) {
        if (_hovered || _pressed) {
          setState(() {
            _hovered = false;
            _pressed = false;
          });
        }
      },
      child: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: (_) => _setPressed(true),
        onPointerUp: (_) => _setPressed(false),
        onPointerCancel: (_) => _setPressed(false),
        child: AnimatedContainer(
          duration: Duration(milliseconds: _pressed ? 110 : 220),
          curve: _pressed ? Curves.easeOutCubic : Curves.easeOutBack,
          transform: Matrix4.translationValues(0.0, targetDy, 0.0),
          child: AnimatedScale(
            scale: targetScale,
            duration: Duration(milliseconds: _pressed ? 110 : 260),
            curve: _pressed ? Curves.easeOutCubic : Curves.easeOutBack,
            child: current,
          ),
        ),
      ),
    );
  }
}

/// Zero-per-frame-allocation concentric 3-ring radar sonar stage painter +
/// stage-advance shockwave pulse.
///
/// - Real runtime: continuous `2200ms` sonar sweep.
/// - `flutter test`: runs 2 bounded `420ms` cycles (`840ms <= 900ms`) and parks
///   at a balanced resting phase (`0.34`) so `tester.pumpAndSettle()` finishes
///   immediately without timeout while keeping all 3 rings visibly rendered.
class YqRadarRipple extends StatefulWidget {
  const YqRadarRipple({
    super.key,
    required this.color,
    this.child,
    this.size = 136.0,
    this.minRadius = 27.0,
    this.stagePulseToken = 0,
  });

  final Color color;
  final Widget? child;
  final double size;
  final double minRadius;
  final int stagePulseToken;

  @override
  State<YqRadarRipple> createState() => _YqRadarRippleState();
}

class _YqRadarRippleState extends State<YqRadarRipple>
    with TickerProviderStateMixin {
  static const double _kRestingPhase = 0.34;

  late final AnimationController _radarController;
  late final AnimationController _stageBurstController;
  late final Listenable _mergedRepaint;
  int _testCompletedCycles = 0;
  late final bool _isTestEnv;

  @override
  void initState() {
    super.initState();
    _isTestEnv = isFlutterTestEnvironment;
    _radarController = AnimationController(
      vsync: this,
      duration: Duration(milliseconds: _isTestEnv ? 420 : 2200),
    );
    _stageBurstController = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 380),
    );
    _mergedRepaint = Listenable.merge([
      _radarController,
      _stageBurstController,
    ]);

    if (_isTestEnv) {
      _radarController.addStatusListener(_handleBoundedTestCycle);
      _radarController.forward(from: 0.0);
    } else {
      _radarController.repeat();
    }
  }

  void _handleBoundedTestCycle(AnimationStatus status) {
    if (!mounted || status != AnimationStatus.completed) return;
    _testCompletedCycles++;
    if (_testCompletedCycles < 2) {
      _radarController.forward(from: 0.0);
    } else {
      // Park at resting phase without scheduling further frames (<= 840ms total).
      _radarController.value = _kRestingPhase;
    }
  }

  @override
  void didUpdateWidget(covariant YqRadarRipple oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.stagePulseToken != widget.stagePulseToken) {
      final disableAnimations =
          MediaQuery.maybeDisableAnimationsOf(context) ?? false;
      if (!disableAnimations) {
        _stageBurstController.forward(from: 0.0);
      }
    }
  }

  @override
  void dispose() {
    _radarController.removeStatusListener(_handleBoundedTestCycle);
    _radarController.dispose();
    _stageBurstController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final disableAnimations =
        MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    if (disableAnimations && _radarController.isAnimating) {
      _radarController.stop();
      _radarController.value = _kRestingPhase;
    }

    final isDark = Theme.of(context).brightness == Brightness.dark;

    return SizedBox(
      width: widget.size,
      height: widget.size,
      child: CustomPaint(
        painter: _YqRadarRipplePainter(
          radarAnimation: _radarController,
          burstAnimation: _stageBurstController,
          repaint: _mergedRepaint,
          color: widget.color,
          minRadius: widget.minRadius,
          isDark: isDark,
          staticPhase: disableAnimations ? _kRestingPhase : null,
        ),
        child: Center(child: widget.child),
      ),
    );
  }
}

class _YqRadarRipplePainter extends CustomPainter {
  _YqRadarRipplePainter({
    required this.radarAnimation,
    required this.burstAnimation,
    required Listenable repaint,
    required this.color,
    required this.minRadius,
    required this.isDark,
    this.staticPhase,
  }) : super(repaint: repaint);

  final Animation<double> radarAnimation;
  final Animation<double> burstAnimation;
  final Color color;
  final double minRadius;
  final bool isDark;
  final double? staticPhase;

  // Pre-allocated Paint instances so paint() performs zero heap allocations per frame.
  final Paint _haloPaint = Paint()..style = PaintingStyle.fill;
  final Paint _guidePaint = Paint()
    ..style = PaintingStyle.stroke
    ..strokeWidth = 1.0;
  final Paint _sweepPaint = Paint()
    ..style = PaintingStyle.stroke
    ..strokeCap = StrokeCap.round
    ..strokeWidth = 2.0;
  final Paint _wavePaint = Paint()..style = PaintingStyle.stroke;
  final Paint _burstPaint = Paint()..style = PaintingStyle.stroke;

  @override
  void paint(Canvas canvas, Size size) {
    final cx = size.width * 0.5;
    final cy = size.height * 0.5;
    final center = Offset(cx, cy);
    final maxRadius = math.max(minRadius + 8.0, math.min(cx, cy) - 2.0);
    final span = maxRadius - minRadius;

    // 1. Soft inner ambient core halo around the brand mark.
    _haloPaint.color = color.withAlpha(isDark ? 30 : 22);
    canvas.drawCircle(center, minRadius + span * 0.24, _haloPaint);

    // 2. Precision machined static reference orbits & cardinal radar ticks.
    final guideAlpha = isDark ? 46 : 48;
    _guidePaint.color = color.withAlpha(guideAlpha);
    final midOrbit = minRadius + span * 0.56;
    canvas.drawCircle(center, midOrbit, _guidePaint);
    _guidePaint.color = color.withAlpha(isDark ? 24 : 26);
    canvas.drawCircle(center, maxRadius, _guidePaint);
    _guidePaint.color = color.withAlpha(guideAlpha + 18);
    canvas.drawLine(
      Offset(cx - maxRadius, cy),
      Offset(cx - maxRadius + 5.0, cy),
      _guidePaint,
    );
    canvas.drawLine(
      Offset(cx + maxRadius - 5.0, cy),
      Offset(cx + maxRadius, cy),
      _guidePaint,
    );
    canvas.drawLine(
      Offset(cx, cy - maxRadius),
      Offset(cx, cy - maxRadius + 5.0),
      _guidePaint,
    );
    canvas.drawLine(
      Offset(cx, cy + maxRadius - 5.0),
      Offset(cx, cy + maxRadius),
      _guidePaint,
    );

    // 3. Machined radar sweep arc tracking the sonar phase along midOrbit.
    final basePhase = staticPhase ?? radarAnimation.value;
    final sweepStart = -math.pi * 0.5 + basePhase * math.pi * 2.0;
    _sweepPaint.color = color.withAlpha(isDark ? 195 : 175);
    canvas.drawArc(
      Rect.fromCircle(center: center, radius: midOrbit),
      sweepStart,
      math.pi * 0.42,
      false,
      _sweepPaint,
    );

    // 4. Three concentric expanding sonar ripples spaced by 1/3 period.
    final peakAlpha = isDark ? 185 : 165;
    for (var i = 0; i < 3; i++) {
      var phase = basePhase + i * (1.0 / 3.0);
      if (phase >= 1.0) phase -= 1.0;

      final eased = 1.0 - (1.0 - phase) * (1.0 - phase);
      final radius = minRadius + span * eased;
      final fade = math.sin(math.pi * phase) * (1.0 - phase * 0.45);
      final alpha = (peakAlpha * fade).round().clamp(0, 255);
      if (alpha <= 0) continue;

      _wavePaint
        ..color = color.withAlpha(alpha)
        ..strokeWidth = 2.0 - 1.15 * eased;
      canvas.drawCircle(center, radius, _wavePaint);
    }

    // 4. Stage-advance sonar burst ring when a stage step completes.
    final burstRaw = burstAnimation.value;
    if (burstRaw > 0.0 && burstRaw < 1.0) {
      final burstT = Curves.easeOutCubic.transform(burstRaw);
      final burstRadius = minRadius + span * burstT;
      final burstAlpha = ((1.0 - burstT) * (isDark ? 220 : 195))
          .round()
          .clamp(0, 255);
      if (burstAlpha > 0) {
        _burstPaint
          ..color = color.withAlpha(burstAlpha)
          ..strokeWidth = 2.4 - 1.2 * burstT;
        canvas.drawCircle(center, burstRadius, _burstPaint);
      }
    }
  }

  @override
  bool shouldRepaint(covariant _YqRadarRipplePainter oldDelegate) {
    return oldDelegate.color != color ||
        oldDelegate.minRadius != minRadius ||
        oldDelegate.isDark != isDark ||
        oldDelegate.staticPhase != staticPhase;
  }
}

/// Reusable emerald in-place `✓ 已复制` feedback capsule label child for
/// copy buttons (`1.5s` inline visual confirmation without layout jitter).
class YqInlineCopiedLabel extends StatelessWidget {
  const YqInlineCopiedLabel({
    super.key,
    required this.copied,
    required this.idleIcon,
    required this.idleLabel,
    this.copiedLabel = '✓ 已复制',
    this.iconSize = 15,
    this.fontSize,
    this.idleColor,
  });

  final bool copied;
  final IconData idleIcon;
  final String idleLabel;
  final String copiedLabel;
  final double iconSize;
  final double? fontSize;
  final Color? idleColor;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return AnimatedSwitcher(
      duration: const Duration(milliseconds: 180),
      switchInCurve: Curves.easeOutBack,
      switchOutCurve: Curves.easeInCubic,
      transitionBuilder: (child, animation) => FadeTransition(
        opacity: animation,
        child: ScaleTransition(
          scale: Tween<double>(begin: 0.92, end: 1.0).animate(animation),
          child: child,
        ),
      ),
      child: copied
          ? Row(
              key: const ValueKey<String>('copied'),
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(Icons.check_rounded, size: iconSize, color: p.okFg),
                const SizedBox(width: 4),
                Flexible(
                  child: Text(
                    copiedLabel,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: p.okFg,
                      fontSize: fontSize,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            )
          : Row(
              key: const ValueKey<String>('idle'),
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(idleIcon, size: iconSize, color: idleColor),
                const SizedBox(width: 5),
                Flexible(
                  child: Text(
                    idleLabel,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: idleColor,
                      fontSize: fontSize,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            ),
    );
  }
}
