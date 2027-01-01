import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// Dual-mode touch layer (`YqTouchMode.pointer` Virtual Trackpad and
/// `YqTouchMode.direct` Direct Touch + Pinch Zoom) that keeps native desktop
/// `PointerDeviceKind.mouse` hover/click/wheel/relativeMouse 100% unchanged.
class YqTouchTrackpadLayer extends StatefulWidget {
  const YqTouchTrackpadLayer({
    super.key,
    required this.touchMode,
    required this.readOnly,
    required this.connected,
    required this.relativeMouse,
    this.cursorShape = 'default',
    this.nativeRawMouseActive = false,
    required this.videoRect,
    required this.canvasSize,
    required this.onRequestCanvasFocus,
    required this.onMouseMove,
    required this.onMouseRel,
    required this.onMouseButton,
    required this.onWheel,
    required this.onReleaseAll,
    this.onLocalPointerUpdate,
    this.onLocalPointerDown,
    this.localDragActive,
    required this.child,
  });

  final YqTouchMode touchMode;
  final bool readOnly;
  final bool connected;
  final bool relativeMouse;
  final String cursorShape;
  final bool nativeRawMouseActive;
  final Rect videoRect;
  final Size canvasSize;
  final VoidCallback onRequestCanvasFocus;
  final void Function(double nx, double ny) onMouseMove;
  final void Function(int dx, int dy) onMouseRel;
  final void Function(int button, bool down, double nx, double ny)
  onMouseButton;
  final void Function(int dx120, int dy120, double nx, double ny) onWheel;
  final VoidCallback onReleaseAll;
  final ValueChanged<Offset>? onLocalPointerUpdate;
  final ValueChanged<Offset>? onLocalPointerDown;
  // Wheel signals and other pointers are hit-tested independently of the
  // drag. Read this synchronously, including events between rendered frames.
  final bool Function()? localDragActive;
  final Widget child;

  /// Maps the 14 protocol `CursorShape` wire names to zero-latency local
  /// OS hardware cursors.
  static MouseCursor mapCursorShape(String shape) {
    switch (shape.trim().toLowerCase()) {
      case 'hidden':
        return SystemMouseCursors.none;
      case 'text':
        return SystemMouseCursors.text;
      case 'pointer':
        return SystemMouseCursors.click;
      case 'wait':
        return SystemMouseCursors.wait;
      case 'progress':
        return SystemMouseCursors.progress;
      case 'crosshair':
        return SystemMouseCursors.precise;
      case 'nwse':
        return SystemMouseCursors.resizeUpLeftDownRight;
      case 'nesw':
        return SystemMouseCursors.resizeUpRightDownLeft;
      case 'ew':
        return SystemMouseCursors.resizeLeftRight;
      case 'ns':
        return SystemMouseCursors.resizeUpDown;
      case 'move':
        return SystemMouseCursors.move;
      case 'not_allowed':
      case 'not-allowed':
      case 'notallowed':
        return SystemMouseCursors.forbidden;
      case 'help':
        return SystemMouseCursors.help;
      case 'default':
      default:
        return SystemMouseCursors.basic;
    }
  }

  @override
  State<YqTouchTrackpadLayer> createState() => _YqTouchTrackpadLayerState();
}

class _TouchPoint {
  _TouchPoint({
    required this.downPos,
    required this.lastPos,
    required this.downTime,
    required this.lastTime,
  });

  final Offset downPos;
  Offset lastPos;
  final DateTime downTime;
  DateTime lastTime;
  double totalDistance = 0.0;
}

class _YqTouchTrackpadLayerState extends State<YqTouchTrackpadLayer> {
  static const double _kVideoRectEpsilon = 0.5;

  // Desktop physical mouse button state (only buttons actually sent down).
  int _mouseButtonsMask = 0;
  bool _pointerInsideVideoRect = true;
  Offset? _lastMouseCanvasPos;

  // Virtual cursor normalized position in [0.0, 1.0].
  double _cursorNx = 0.5;
  double _cursorNy = 0.5;
  final ValueNotifier<Offset> _virtualCursorNorm = ValueNotifier<Offset>(
    const Offset(0.5, 0.5),
  );

  // Touch gesture tracking.
  final Map<int, _TouchPoint> _touches = {};
  int _gestureMaxPointers = 0;
  double _twoFingerMaxTravel = 0.0;
  bool _twoFingerScrolling = false;
  double _scrollAccumX = 0.0;
  double _scrollAccumY = 0.0;

  Timer? _longPressTimer;
  bool _longPressTriggered = false;

  DateTime? _lastSingleTapTime;
  Offset? _lastSingleTapPos;
  bool _pendingDoubleTapDrag = false;
  bool _isDoubleTapDragging = false;

  // Direct-touch pinch-zoom state backed by TransformationController.
  final TransformationController _transformController =
      TransformationController();
  double _zoomScale = 1.0;
  double _panX = 0.0;
  double _panY = 0.0;
  bool _directZoomPanning = false;
  double? _prevPinchDist;
  Offset? _prevPinchMid;

  bool get _canSendInput =>
      widget.connected &&
      !widget.readOnly &&
      widget.localDragActive?.call() != true;

  @override
  void didUpdateWidget(covariant YqTouchTrackpadLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.touchMode != widget.touchMode) {
      _cancelTouchGestures(releaseHeldDrag: true);
      if (widget.touchMode == YqTouchMode.pointer && _zoomScale > 1.001) {
        _resetZoom();
      }
    }
    if (oldWidget.readOnly != widget.readOnly ||
        oldWidget.connected != widget.connected) {
      if (!_canSendInput) {
        if (_mouseButtonsMask != 0) {
          widget.onReleaseAll();
          _mouseButtonsMask = 0;
        }
        _cancelTouchGestures(releaseHeldDrag: true);
      }
    }
    if (oldWidget.canvasSize != widget.canvasSize && _zoomScale > 1.001) {
      _clampAndApplyTransform(_zoomScale, _panX, _panY);
    }
    if ((oldWidget.videoRect != widget.videoRect ||
            oldWidget.canvasSize != widget.canvasSize) &&
        _lastMouseCanvasPos != null) {
      _pointerInsideVideoRect = _isPointInVideoRect(_lastMouseCanvasPos!);
    }
  }

  @override
  void dispose() {
    if (_mouseButtonsMask != 0) {
      widget.onReleaseAll();
      _mouseButtonsMask = 0;
    }
    _cancelTouchGestures(releaseHeldDrag: true);
    _transformController.dispose();
    _virtualCursorNorm.dispose();
    super.dispose();
  }

  bool _isTouchKind(PointerDeviceKind kind) {
    return kind == PointerDeviceKind.touch ||
        kind == PointerDeviceKind.stylus ||
        kind == PointerDeviceKind.invertedStylus;
  }

  Offset _toCanvasPoint(Offset localPos) {
    if (_zoomScale <= 1.0001 && _panX == 0.0 && _panY == 0.0) {
      return localPos;
    }
    return Offset(
      (localPos.dx - _panX) / _zoomScale,
      (localPos.dy - _panY) / _zoomScale,
    );
  }

  bool _isPointInVideoRect(Offset canvasPos) {
    final rect = widget.videoRect;
    if (rect.width <= 0 || rect.height <= 0) {
      return false;
    }
    return canvasPos.dx >= rect.left - _kVideoRectEpsilon &&
        canvasPos.dx <= rect.right + _kVideoRectEpsilon &&
        canvasPos.dy >= rect.top - _kVideoRectEpsilon &&
        canvasPos.dy <= rect.bottom + _kVideoRectEpsilon;
  }

  void _updatePointerInsideVideoRect(Offset localPos) {
    final canvasPos = _toCanvasPoint(localPos);
    _lastMouseCanvasPos = canvasPos;
    final inside = _isPointInVideoRect(canvasPos);
    if (_pointerInsideVideoRect != inside) {
      setState(() {
        _pointerInsideVideoRect = inside;
      });
    }
  }

  MouseCursor _resolveDesktopCursor() {
    if (widget.readOnly) {
      return SystemMouseCursors.basic;
    }
    if (widget.relativeMouse) {
      return SystemMouseCursors.none;
    }
    if (!_pointerInsideVideoRect) {
      return SystemMouseCursors.basic;
    }
    return YqTouchTrackpadLayer.mapCursorShape(widget.cursorShape);
  }

  (double, double) _normalizeCanvasPoint(Offset canvasPos) {
    final rect = widget.videoRect;
    if (rect.width <= 0 || rect.height <= 0) {
      return (0.0, 0.0);
    }
    final nx = ((canvasPos.dx - rect.left) / rect.width).clamp(0.0, 1.0);
    final ny = ((canvasPos.dy - rect.top) / rect.height).clamp(0.0, 1.0);
    return (nx, ny);
  }

  (double, double) _screenToVideoNorm(Offset localPos) {
    return _normalizeCanvasPoint(_toCanvasPoint(localPos));
  }

  void _clampAndApplyTransform(double scale, double tx, double ty) {
    final clampedScale = scale.clamp(1.0, 4.0);
    final minTx = math.min(0.0, widget.canvasSize.width * (1.0 - clampedScale));
    final minTy = math.min(
      0.0,
      widget.canvasSize.height * (1.0 - clampedScale),
    );
    final clampedTx = tx.clamp(minTx, 0.0);
    final clampedTy = ty.clamp(minTy, 0.0);

    _zoomScale = clampedScale;
    _panX = clampedTx;
    _panY = clampedTy;

    final matrix = Matrix4.diagonal3Values(clampedScale, clampedScale, 1.0)
      ..setTranslationRaw(clampedTx, clampedTy, 0.0);
    _transformController.value = matrix;
  }

  void _resetZoom() {
    setState(() {
      _zoomScale = 1.0;
      _panX = 0.0;
      _panY = 0.0;
      _transformController.value = Matrix4.identity();
    });
  }

  void _cancelTouchGestures({required bool releaseHeldDrag}) {
    _longPressTimer?.cancel();
    _longPressTimer = null;
    if (releaseHeldDrag && _isDoubleTapDragging) {
      _isDoubleTapDragging = false;
      widget.onMouseButton(1, false, _cursorNx, _cursorNy);
    }
    _touches.clear();
    _gestureMaxPointers = 0;
    _twoFingerMaxTravel = 0.0;
    _twoFingerScrolling = false;
    _scrollAccumX = 0.0;
    _scrollAccumY = 0.0;
    _longPressTriggered = false;
    _pendingDoubleTapDrag = false;
    _directZoomPanning = false;
    _prevPinchDist = null;
    _prevPinchMid = null;
  }

  // ---- Native desktop mouse handlers (hardware cursor & black-bar clamp) ----

  void _handleMouseHoverOrMove(PointerEvent event) {
    widget.onLocalPointerUpdate?.call(event.localPosition);
    _updatePointerInsideVideoRect(event.localPosition);
    if (!_canSendInput) return;
    if (widget.relativeMouse) {
      if (widget.nativeRawMouseActive) {
        return;
      }
      final dx = event.delta.dx.round();
      final dy = event.delta.dy.round();
      if (dx != 0 || dy != 0) {
        widget.onMouseRel(dx, dy);
      }
      return;
    }
    final canvasPos = _toCanvasPoint(event.localPosition);
    if (_mouseButtonsMask == 0 && !_isPointInVideoRect(canvasPos)) {
      return;
    }
    final (nx, ny) = _normalizeCanvasPoint(canvasPos);
    widget.onMouseMove(nx, ny);
  }

  void _handleMouseDown(PointerDownEvent event) {
    widget.onLocalPointerUpdate?.call(event.localPosition);
    widget.onLocalPointerDown?.call(event.localPosition);
    _updatePointerInsideVideoRect(event.localPosition);
    widget.onRequestCanvasFocus();
    if (!_canSendInput) return;
    final canvasPos = _toCanvasPoint(event.localPosition);
    if (!widget.relativeMouse && !_isPointInVideoRect(canvasPos)) {
      return;
    }
    final (nx, ny) = _normalizeCanvasPoint(canvasPos);
    final added = event.buttons & ~_mouseButtonsMask;
    final buttonsToPress = added == 0 ? event.buttons : added;
    _mouseButtonsMask |= buttonsToPress;
    for (final button in _decodeButtons(buttonsToPress)) {
      widget.onMouseButton(button, true, nx, ny);
    }
  }

  void _handleMouseUp(PointerUpEvent event) {
    _updatePointerInsideVideoRect(event.localPosition);
    if (!_canSendInput) {
      if (_mouseButtonsMask != 0) {
        widget.onReleaseAll();
        _mouseButtonsMask = 0;
      }
      return;
    }
    if (_mouseButtonsMask == 0) {
      return;
    }
    final canvasPos = _toCanvasPoint(event.localPosition);
    final (nx, ny) = _normalizeCanvasPoint(canvasPos);
    final released = _mouseButtonsMask & ~event.buttons;
    _mouseButtonsMask &= event.buttons;
    for (final button in _decodeButtons(released)) {
      widget.onMouseButton(button, false, nx, ny);
    }
  }

  void _handlePointerSignal(PointerSignalEvent event) {
    if (event is PointerScrollEvent) {
      if (!_isTouchKind(event.kind)) {
        _updatePointerInsideVideoRect(event.localPosition);
      }
      if (!_canSendInput) return;
      final canvasPos = _toCanvasPoint(event.localPosition);
      if (!widget.relativeMouse && !_isPointInVideoRect(canvasPos)) {
        return;
      }
      final (nx, ny) = _normalizeCanvasPoint(canvasPos);
      final dx120 = (event.scrollDelta.dx * 3).round();
      final dy120 = (-event.scrollDelta.dy * 3).round();
      if (dx120 != 0 || dy120 != 0) {
        widget.onWheel(dx120, dy120, nx, ny);
      }
    }
  }

  List<int> _decodeButtons(int mask) {
    final result = <int>[];
    if ((mask & kPrimaryMouseButton) != 0) result.add(1);
    if ((mask & kSecondaryMouseButton) != 0) result.add(2);
    if ((mask & kMiddleMouseButton) != 0) result.add(3);
    if ((mask & kBackMouseButton) != 0) result.add(4);
    if ((mask & kForwardMouseButton) != 0) result.add(5);
    return result;
  }

  // ---- Dual-mode Touch handlers ----

  void _handleTouchDown(PointerDownEvent event) {
    widget.onLocalPointerUpdate?.call(event.localPosition);
    widget.onLocalPointerDown?.call(event.localPosition);
    widget.onRequestCanvasFocus();
    final now = DateTime.now();
    _touches[event.pointer] = _TouchPoint(
      downPos: event.localPosition,
      lastPos: event.localPosition,
      downTime: now,
      lastTime: now,
    );
    _gestureMaxPointers = math.max(_gestureMaxPointers, _touches.length);

    if (_touches.length == 1) {
      _twoFingerScrolling = false;
      _twoFingerMaxTravel = 0.0;
      _scrollAccumX = 0.0;
      _scrollAccumY = 0.0;
      _longPressTriggered = false;
      _directZoomPanning = false;

      final isDoubleTapWindow =
          _lastSingleTapTime != null &&
          now.difference(_lastSingleTapTime!).inMilliseconds <= 320 &&
          _lastSingleTapPos != null &&
          (event.localPosition - _lastSingleTapPos!).distance <= 48.0;
      _pendingDoubleTapDrag =
          widget.touchMode == YqTouchMode.pointer && isDoubleTapWindow;

      _longPressTimer?.cancel();
      _longPressTimer = Timer(const Duration(milliseconds: 450), () {
        if (!mounted ||
            _touches.length != 1 ||
            _gestureMaxPointers != 1 ||
            _isDoubleTapDragging ||
            _directZoomPanning) {
          return;
        }
        final pt = _touches.values.first;
        if (pt.totalDistance >= 12.0) return;
        _longPressTriggered = true;
        _pendingDoubleTapDrag = false;
        if (!_canSendInput) return;

        if (widget.touchMode == YqTouchMode.pointer) {
          widget.onMouseButton(2, true, _cursorNx, _cursorNy);
          widget.onMouseButton(2, false, _cursorNx, _cursorNy);
        } else {
          final (nx, ny) = _screenToVideoNorm(pt.lastPos);
          widget.onMouseMove(nx, ny);
          widget.onMouseButton(2, true, nx, ny);
          widget.onMouseButton(2, false, nx, ny);
        }
      });
    } else {
      // Multi-touch started: cancel long-press & double-tap drag.
      _longPressTimer?.cancel();
      _pendingDoubleTapDrag = false;
      if (_isDoubleTapDragging) {
        _isDoubleTapDragging = false;
        if (_canSendInput) {
          widget.onMouseButton(1, false, _cursorNx, _cursorNy);
        }
      }
      if (_touches.length == 2 && widget.touchMode == YqTouchMode.direct) {
        final pts = _touches.values.toList(growable: false);
        _prevPinchDist = math.max(
          1.0,
          (pts[0].lastPos - pts[1].lastPos).distance,
        );
        _prevPinchMid = (pts[0].lastPos + pts[1].lastPos) / 2.0;
      }
    }
  }

  void _handleTouchMove(PointerMoveEvent event) {
    final pt = _touches[event.pointer];
    if (pt == null) return;

    final now = DateTime.now();
    final delta = event.localPosition - pt.lastPos;
    final dtMs = math.max(4, now.difference(pt.lastTime).inMilliseconds);
    pt.lastPos = event.localPosition;
    pt.lastTime = now;
    pt.totalDistance += delta.distance;

    if (pt.totalDistance >= 10.0) {
      _longPressTimer?.cancel();
    }

    if (widget.touchMode == YqTouchMode.pointer) {
      _handleTrackpadMove(pt, delta, dtMs);
    } else {
      _handleDirectMove(pt, delta);
    }
  }

  void _handleTrackpadMove(_TouchPoint pt, Offset delta, int dtMs) {
    if (_touches.length == 1 && _gestureMaxPointers == 1) {
      if (_pendingDoubleTapDrag &&
          !_isDoubleTapDragging &&
          pt.totalDistance >= 4.0) {
        _isDoubleTapDragging = true;
        _pendingDoubleTapDrag = false;
        _longPressTimer?.cancel();
        if (_canSendInput) {
          widget.onMouseButton(1, true, _cursorNx, _cursorNy);
        }
      }

      if (delta == Offset.zero) return;
      final speedPxPerSec = delta.distance / (dtMs / 1000.0);
      final accel = 1.0 + (speedPxPerSec / 700.0).clamp(0.0, 1.6);
      final vw = math.max(1.0, widget.videoRect.width);
      final vh = math.max(1.0, widget.videoRect.height);

      final nextNx = (_cursorNx + (delta.dx * accel) / vw).clamp(0.0, 1.0);
      final nextNy = (_cursorNy + (delta.dy * accel) / vh).clamp(0.0, 1.0);
      _cursorNx = nextNx;
      _cursorNy = nextNy;
      _virtualCursorNorm.value = Offset(nextNx, nextNy);
      if (_canSendInput) {
        widget.onMouseMove(_cursorNx, _cursorNy);
      }
      return;
    }

    if (_touches.length == 2) {
      _twoFingerMaxTravel = math.max(_twoFingerMaxTravel, pt.totalDistance);
      _scrollAccumX += delta.dx * 0.5;
      _scrollAccumY += delta.dy * 0.5;
      if (_scrollAccumX.abs() >= 3.0 || _scrollAccumY.abs() >= 3.0) {
        _twoFingerScrolling = true;
        final dx120 = (_scrollAccumX * 4.0).round();
        final dy120 = (_scrollAccumY * 4.0).round();
        _scrollAccumX = 0.0;
        _scrollAccumY = 0.0;
        if (_canSendInput && (dx120 != 0 || dy120 != 0)) {
          widget.onWheel(dx120, dy120, _cursorNx, _cursorNy);
        }
      }
    }
  }

  void _handleDirectMove(_TouchPoint pt, Offset delta) {
    if (_touches.length == 2) {
      _twoFingerMaxTravel = math.max(_twoFingerMaxTravel, pt.totalDistance);
      final pts = _touches.values.toList(growable: false);
      final newDist = math.max(1.0, (pts[0].lastPos - pts[1].lastPos).distance);
      final newMid = (pts[0].lastPos + pts[1].lastPos) / 2.0;
      final prevDist = _prevPinchDist ?? newDist;
      final prevMid = _prevPinchMid ?? newMid;

      final ratio = (newDist / prevDist).clamp(0.5, 2.0);
      final nextScale = (_zoomScale * ratio).clamp(1.0, 4.0);

      final worldFocalX = (prevMid.dx - _panX) / _zoomScale;
      final worldFocalY = (prevMid.dy - _panY) / _zoomScale;
      final nextTx = newMid.dx - worldFocalX * nextScale;
      final nextTy = newMid.dy - worldFocalY * nextScale;

      _prevPinchDist = newDist;
      _prevPinchMid = newMid;

      setState(() {
        _clampAndApplyTransform(nextScale, nextTx, nextTy);
      });
      return;
    }

    if (_touches.length == 1 && _gestureMaxPointers == 1 && _zoomScale > 1.02) {
      if (pt.totalDistance >= 8.0) {
        _directZoomPanning = true;
        setState(() {
          _clampAndApplyTransform(
            _zoomScale,
            _panX + delta.dx,
            _panY + delta.dy,
          );
        });
      }
    }
  }

  void _handleTouchUp(PointerUpEvent event) {
    final pt = _touches.remove(event.pointer);
    if (pt == null) return;

    final now = DateTime.now();
    final elapsedMs = now.difference(pt.downTime).inMilliseconds;

    if (_touches.length < 2) {
      _prevPinchDist = null;
      _prevPinchMid = null;
    }

    if (_touches.isEmpty) {
      _longPressTimer?.cancel();

      if (widget.touchMode == YqTouchMode.pointer) {
        if (_isDoubleTapDragging) {
          _isDoubleTapDragging = false;
          if (_canSendInput) {
            widget.onMouseButton(1, false, _cursorNx, _cursorNy);
          }
          setState(() {});
        } else if (_gestureMaxPointers == 1 &&
            !_longPressTriggered &&
            pt.totalDistance < 12.0 &&
            elapsedMs <= 340) {
          _lastSingleTapTime = now;
          _lastSingleTapPos = event.localPosition;
          if (_canSendInput) {
            widget.onMouseButton(1, true, _cursorNx, _cursorNy);
            widget.onMouseButton(1, false, _cursorNx, _cursorNy);
          }
        } else if (_gestureMaxPointers == 2 &&
            !_twoFingerScrolling &&
            _twoFingerMaxTravel < 18.0 &&
            elapsedMs <= 380) {
          if (_canSendInput) {
            widget.onMouseButton(2, true, _cursorNx, _cursorNy);
            widget.onMouseButton(2, false, _cursorNx, _cursorNy);
          }
        }
      } else {
        // Direct touch mode
        if (_gestureMaxPointers == 1 &&
            !_longPressTriggered &&
            !_directZoomPanning &&
            pt.totalDistance < 12.0 &&
            elapsedMs <= 340) {
          final isDoubleTap =
              _lastSingleTapTime != null &&
              now.difference(_lastSingleTapTime!).inMilliseconds <= 300 &&
              _lastSingleTapPos != null &&
              (event.localPosition - _lastSingleTapPos!).distance <= 36.0;
          if (isDoubleTap && _zoomScale > 1.05) {
            _lastSingleTapTime = null;
            _resetZoom();
          } else {
            _lastSingleTapTime = now;
            _lastSingleTapPos = event.localPosition;
            if (_canSendInput) {
              final (nx, ny) = _screenToVideoNorm(event.localPosition);
              widget.onMouseMove(nx, ny);
              widget.onMouseButton(1, true, nx, ny);
              widget.onMouseButton(1, false, nx, ny);
            }
          }
        } else if (_gestureMaxPointers == 2 &&
            _twoFingerMaxTravel < 16.0 &&
            elapsedMs <= 360 &&
            _zoomScale > 1.05) {
          _resetZoom();
        }
      }

      _gestureMaxPointers = 0;
      _twoFingerMaxTravel = 0.0;
      _twoFingerScrolling = false;
      _scrollAccumX = 0.0;
      _scrollAccumY = 0.0;
      _longPressTriggered = false;
      _pendingDoubleTapDrag = false;
      _directZoomPanning = false;
    }
  }

  void _handlePointerCancel(PointerCancelEvent event) {
    if (_isTouchKind(event.kind)) {
      _cancelTouchGestures(releaseHeldDrag: true);
    } else {
      _mouseButtonsMask = 0;
      widget.onReleaseAll();
    }
  }

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      cursor: _resolveDesktopCursor(),
      onEnter: (e) {
        if (!_isTouchKind(e.kind)) {
          _updatePointerInsideVideoRect(e.localPosition);
        }
      },
      onExit: (e) {
        if (!_isTouchKind(e.kind)) {
          _lastMouseCanvasPos = null;
          if (_pointerInsideVideoRect) {
            setState(() {
              _pointerInsideVideoRect = false;
            });
          }
        }
      },
      onHover: (e) {
        if (!_isTouchKind(e.kind)) {
          _handleMouseHoverOrMove(e);
        }
      },
      child: Listener(
        behavior: HitTestBehavior.opaque,
        onPointerDown: (e) {
          if (widget.localDragActive?.call() == true) return;
          if (_isTouchKind(e.kind)) {
            _handleTouchDown(e);
          } else {
            _handleMouseDown(e);
          }
        },
        onPointerMove: (e) {
          if (_isTouchKind(e.kind)) {
            _handleTouchMove(e);
          } else {
            _handleMouseHoverOrMove(e);
          }
        },
        onPointerUp: (e) {
          if (_isTouchKind(e.kind)) {
            _handleTouchUp(e);
          } else {
            _handleMouseUp(e);
          }
        },
        onPointerCancel: _handlePointerCancel,
        onPointerSignal: _handlePointerSignal,
        child: Stack(
          fit: StackFit.expand,
          children: [
            ClipRect(
              child: ValueListenableBuilder<Matrix4>(
                valueListenable: _transformController,
                builder: (context, matrix, child) {
                  return Transform(
                    transform: matrix,
                    alignment: Alignment.topLeft,
                    child: child,
                  );
                },
                child: widget.child,
              ),
            ),
            if (widget.touchMode == YqTouchMode.pointer &&
                widget.videoRect.width > 0 &&
                widget.videoRect.height > 0)
              ValueListenableBuilder<Offset>(
                valueListenable: _virtualCursorNorm,
                builder: (context, norm, child) {
                  final cx = widget.videoRect.left + norm.dx * widget.videoRect.width;
                  final cy = widget.videoRect.top + norm.dy * widget.videoRect.height;
                  return Positioned(
                    left: cx - 4,
                    top: cy - 4,
                    child: child!,
                  );
                },
                child: IgnorePointer(
                  child: SizedBox(
                    key: const Key('virtual_touch_cursor'),
                    width: 28,
                    height: 28,
                    child: CustomPaint(
                      painter: _VirtualCursorPainter(
                        dragging: _isDoubleTapDragging,
                      ),
                    ),
                  ),
                ),
              ),
            if (widget.touchMode == YqTouchMode.direct && _zoomScale > 1.02)
              Positioned(
                top: 14,
                left: 14,
                child: SafeArea(
                  child: Material(
                    color: const Color(0xE6171717),
                    borderRadius: BorderRadius.circular(999),
                    elevation: 8,
                    child: InkWell(
                      key: const Key('touch_zoom_reset_pill'),
                      borderRadius: BorderRadius.circular(999),
                      onTap: _resetZoom,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 6,
                        ),
                        decoration: BoxDecoration(
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: YqTheme.primaryHover,
                            width: 1.2,
                          ),
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            const Icon(
                              Icons.zoom_out_map_rounded,
                              size: 14,
                              color: Color(0xFFBFDBFE),
                            ),
                            const SizedBox(width: 6),
                            Text(
                              '${_zoomScale.toStringAsFixed(1)}x · 重置缩放',
                              style: const TextStyle(
                                color: Colors.white,
                                fontSize: 12,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ],
                        ),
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

class _VirtualCursorPainter extends CustomPainter {
  const _VirtualCursorPainter({required this.dragging});

  final bool dragging;

  @override
  void paint(Canvas canvas, Size size) {
    if (dragging) {
      final glowPaint = Paint()
        ..color = const Color(0x662563EB)
        ..style = PaintingStyle.fill;
      canvas.drawCircle(const Offset(6, 6), 10, glowPaint);
    }

    final path = Path()
      ..moveTo(4, 4)
      ..lineTo(4, 22)
      ..lineTo(9.5, 17.2)
      ..lineTo(13.5, 24.5)
      ..lineTo(16.4, 23.0)
      ..lineTo(12.4, 15.8)
      ..lineTo(19.5, 15.2)
      ..close();

    final shadowPaint = Paint()
      ..color = const Color(0x88000000)
      ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 2.2);
    canvas.drawPath(path.shift(const Offset(1, 1.5)), shadowPaint);

    final fillPaint = Paint()
      ..color = dragging ? YqPalette.dark.navActiveFg : Colors.white
      ..style = PaintingStyle.fill;
    final strokePaint = Paint()
      ..color = const Color(0xFF171717)
      ..strokeWidth = 1.8
      ..strokeJoin = StrokeJoin.round
      ..style = PaintingStyle.stroke;

    canvas.drawPath(path, fillPaint);
    canvas.drawPath(path, strokePaint);
  }

  @override
  bool shouldRepaint(covariant _VirtualCursorPainter oldDelegate) =>
      oldDelegate.dragging != dragging;
}
