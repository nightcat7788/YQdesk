import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../input/scancode_map.dart';
import '../models/yq_state.dart';
import '../widgets/dialogs.dart';
import '../widgets/file_transfer_drawer.dart';
import '../widgets/stream_hud.dart';

/// Full-bleed remote desktop streaming canvas with zero-copy DXGI `Texture`,
/// normalized mouse/wheel/keyboard scancode forwarding, focus-loss input
/// release, floating dark capsule HUD, and 4-state session UI.
class StreamScreen extends StatefulWidget {
  const StreamScreen({super.key, required this.bridge});

  final YqFfiBridge bridge;

  @override
  State<StreamScreen> createState() => _StreamScreenState();
}

class _StreamScreenState extends State<StreamScreen>
    with WidgetsBindingObserver {
  final FocusNode _canvasFocusNode = FocusNode(debugLabel: 'StreamCanvasFocus');
  StreamSubscription<List<String>>? _dropSub;
  Timer? _toastTimer;
  int? _textureId;
  bool _isFullscreen = false;
  bool _isFileDrawerOpen = false;
  bool _hudTextFocused = false;
  int _pressedButtonsMask = 0;

  String? _toastMessage;
  bool _toastIsWarning = false;
  bool _toastOfferOpenFiles = false;
  String _lastSeenNotice = '';

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _lastSeenNotice = widget.bridge.state.session.notice;
    _dropSub = widget.bridge.onFilesDropped.listen(_handleFilesDropped);
    unawaited(_ensureTexture());
  }

  Future<void> _ensureTexture() async {
    final id = await widget.bridge.videoTexture.ensureTexture();
    if (!mounted) return;
    setState(() => _textureId = id);
  }

  void _showToast(
    String message, {
    bool isWarning = false,
    bool offerOpenFiles = false,
  }) {
    _toastTimer?.cancel();
    setState(() {
      _toastMessage = message;
      _toastIsWarning = isWarning;
      _toastOfferOpenFiles = offerOpenFiles;
    });
    _toastTimer = Timer(const Duration(seconds: 4), () {
      if (!mounted) return;
      setState(() => _toastMessage = null);
    });
  }

  void _handleFilesDropped(List<String> paths) {
    if (!mounted || paths.isEmpty) return;
    final session = widget.bridge.state.session;
    if (session.phase != YqSessionPhase.connected) {
      _showToast('请先建立远端连接后再拖拽传输文件', isWarning: true);
      return;
    }
    if (session.readOnly) {
      _showToast('当前为仅观看模式，无法拖拽发送文件', isWarning: true);
      return;
    }
    if (!session.fileSupported) {
      _showToast('远端设备暂不支持文件传输', isWarning: true);
      return;
    }
    final res = widget.bridge.fileSend(paths);
    if (res.ok) {
      _showToast(
        '已添加 ${paths.length} 个文件到发送队列',
        isWarning: false,
        offerOpenFiles: true,
      );
    } else {
      _showToast(
        res.message.isNotEmpty ? res.message : '拖拽发送文件失败',
        isWarning: true,
      );
    }
  }

  Future<void> _pickAndSendFiles() async {
    final res = await widget.bridge.pickAndSendFiles();
    if (!mounted || res == null) return;
    if (res.ok) {
      _showToast('已加入文件发送队列', isWarning: false);
    } else {
      _showToast(
        res.message.isNotEmpty ? res.message : '发送文件失败',
        isWarning: true,
      );
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.inactive ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.detached) {
      _pressedButtonsMask = 0;
      widget.bridge.releaseAllInput();
      if (widget.bridge.state.session.relativeMouse) {
        widget.bridge.setRelativeMouse(false);
      } else {
        unawaited(widget.bridge.videoTexture.setCursorLocked(false));
      }
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _dropSub?.cancel();
    _toastTimer?.cancel();
    _pressedButtonsMask = 0;
    widget.bridge.releaseAllInput();
    unawaited(widget.bridge.videoTexture.setCursorLocked(false));
    if (_isFullscreen) {
      unawaited(widget.bridge.videoTexture.setFullscreen(false));
    }
    unawaited(widget.bridge.videoTexture.disposeTexture());
    _canvasFocusNode.dispose();
    super.dispose();
  }

  Future<void> _toggleFullscreen() async {
    final next = await widget.bridge.videoTexture.setFullscreen(!_isFullscreen);
    if (!mounted) return;
    setState(() => _isFullscreen = next);
  }

  Future<void> _confirmDisconnect() async {
    final session = widget.bridge.state.session;
    if (session.phase == YqSessionPhase.connected ||
        session.phase == YqSessionPhase.reconnecting) {
      final confirmed = await showDialog<bool>(
        context: context,
        builder: (_) => YqDisconnectConfirmDialog(peerLabel: session.peerLabel),
      );
      if (confirmed != true || !mounted) return;
    }
    widget.bridge.releaseAllInput();
    widget.bridge.disconnectSession();
  }

  /// Computes the fitted aspect-ratio destination rect inside [canvasSize].
  Rect _computeVideoRect(Size canvasSize, YqSessionState session) {
    if (canvasSize.isEmpty) return Rect.zero;
    final videoW = session.width > 0 ? session.width.toDouble() : 16.0;
    final videoH = session.height > 0 ? session.height.toDouble() : 9.0;
    final videoAspect = videoW / videoH;
    final canvasAspect = canvasSize.width / canvasSize.height;

    double w;
    double h;
    if (canvasAspect > videoAspect) {
      h = canvasSize.height;
      w = h * videoAspect;
    } else {
      w = canvasSize.width;
      h = w / videoAspect;
    }
    final left = (canvasSize.width - w) / 2.0;
    final top = (canvasSize.height - h) / 2.0;
    return Rect.fromLTWH(left, top, w, h);
  }

  (double, double) _normalizePoint(Offset localPos, Rect videoRect) {
    if (videoRect.width <= 0 || videoRect.height <= 0) {
      return (0.0, 0.0);
    }
    final nx = ((localPos.dx - videoRect.left) / videoRect.width).clamp(
      0.0,
      1.0,
    );
    final ny = ((localPos.dy - videoRect.top) / videoRect.height).clamp(
      0.0,
      1.0,
    );
    return (nx, ny);
  }

  void _handlePointerMoveOrHover(
    PointerEvent event,
    Rect videoRect,
    YqSessionState session,
  ) {
    if (session.readOnly || session.phase != YqSessionPhase.connected) return;
    if (session.relativeMouse) {
      final dx = event.delta.dx.round();
      final dy = event.delta.dy.round();
      if (dx != 0 || dy != 0) {
        widget.bridge.sendMouseRel(dx, dy);
      }
      return;
    }
    final (nx, ny) = _normalizePoint(event.localPosition, videoRect);
    widget.bridge.sendMouseMove(nx, ny);
  }

  void _handlePointerDown(
    PointerDownEvent event,
    Rect videoRect,
    YqSessionState session,
  ) {
    if (!_canvasFocusNode.hasFocus) {
      _canvasFocusNode.requestFocus();
    }
    if (session.readOnly || session.phase != YqSessionPhase.connected) return;
    final (nx, ny) = _normalizePoint(event.localPosition, videoRect);
    final added = event.buttons & ~_pressedButtonsMask;
    _pressedButtonsMask = event.buttons;
    for (final button in _decodeButtons(added == 0 ? event.buttons : added)) {
      widget.bridge.sendMouseButton(button, true, nx, ny);
    }
  }

  void _handlePointerUp(
    PointerUpEvent event,
    Rect videoRect,
    YqSessionState session,
  ) {
    if (session.readOnly || session.phase != YqSessionPhase.connected) return;
    final (nx, ny) = _normalizePoint(event.localPosition, videoRect);
    final released = _pressedButtonsMask & ~event.buttons;
    _pressedButtonsMask = event.buttons;
    for (final button in _decodeButtons(released)) {
      widget.bridge.sendMouseButton(button, false, nx, ny);
    }
  }

  void _handlePointerCancel(PointerCancelEvent event) {
    _pressedButtonsMask = 0;
    widget.bridge.releaseAllInput();
  }

  void _handlePointerSignal(
    PointerSignalEvent event,
    Rect videoRect,
    YqSessionState session,
  ) {
    if (session.readOnly || session.phase != YqSessionPhase.connected) return;
    if (event is PointerScrollEvent) {
      final (nx, ny) = _normalizePoint(event.localPosition, videoRect);
      // Flutter positive scrollDelta.dy scrolls down; Windows wheel up is +120.
      final dx120 = (event.scrollDelta.dx * 3).round();
      final dy120 = (-event.scrollDelta.dy * 3).round();
      if (dx120 != 0 || dy120 != 0) {
        widget.bridge.sendWheel(dx120, dy120, nx, ny);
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

  KeyEventResult _handleKeyEvent(FocusNode node, KeyEvent event) {
    // Local Ctrl+Alt+M emergency hotkey unconditionally unlocks relative/game
    // mouse mode regardless of session phase or readOnly state (as long as the
    // user is not typing in a HUD/drawer text field).
    if (!_hudTextFocused &&
        event is KeyDownEvent &&
        (event.logicalKey == LogicalKeyboardKey.keyM ||
            event.physicalKey == PhysicalKeyboardKey.keyM) &&
        HardwareKeyboard.instance.isControlPressed &&
        HardwareKeyboard.instance.isAltPressed) {
      widget.bridge.releaseAllInput();
      widget.bridge.setRelativeMouse(false);
      unawaited(widget.bridge.videoTexture.setCursorLocked(false));
      _showToast('已退出游戏鼠标锁定 (Ctrl+Alt+M)');
      return KeyEventResult.handled;
    }

    final session = widget.bridge.state.session;
    if (session.readOnly ||
        _hudTextFocused ||
        session.phase != YqSessionPhase.connected) {
      return KeyEventResult.ignored;
    }

    final mapped = YqScancodeMap.fromUsbHidUsage(event.physicalKey.usbHidUsage);
    if (mapped == null) {
      return KeyEventResult.ignored;
    }

    if (event is KeyDownEvent || event is KeyRepeatEvent) {
      widget.bridge.sendKey(mapped.code, mapped.extended, true);
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) {
      widget.bridge.sendKey(mapped.code, mapped.extended, false);
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _syncNoticeToast(YqSessionState session) {
    final notice = session.notice;
    if (notice.isNotEmpty &&
        notice != _lastSeenNotice &&
        session.phase == YqSessionPhase.connected) {
      _lastSeenNotice = notice;
      if (notice.contains('隐私屏') || notice.contains('画质')) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            _showToast(notice);
          }
        });
      }
    } else if (notice.isEmpty) {
      _lastSeenNotice = '';
    }
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.bridge.state.session;
    _syncNoticeToast(session);

    return Scaffold(
      backgroundColor: const Color(0xFF050811),
      body: Stack(
        fit: StackFit.expand,
        children: [
          _buildVideoStage(context, session),
          if (session.phase == YqSessionPhase.connecting)
            _buildConnectingOverlay(session),
          if (session.phase == YqSessionPhase.reconnecting)
            _buildReconnectingOverlay(session),
          if (session.phase == YqSessionPhase.error)
            _buildErrorOverlay(session),
          if (session.phase == YqSessionPhase.connected ||
              session.phase == YqSessionPhase.reconnecting)
            YqStreamHud(
              key: const Key('stream_hud'),
              session: session,
              isFullscreen: _isFullscreen,
              isFileDrawerOpen: _isFileDrawerOpen,
              onSelectDisplay: widget.bridge.selectDisplay,
              onSelectQualityTier: (tier) {
                final res = widget.bridge.setQualityTier(tier);
                if (!res.ok && res.message.isNotEmpty) {
                  _showToast(res.message, isWarning: true);
                }
              },
              onTogglePrivacyMode: (enabled) {
                final res = widget.bridge.setPrivacyMode(enabled);
                if (!res.ok && res.message.isNotEmpty) {
                  _showToast(res.message, isWarning: true);
                }
              },
              onToggleFileDrawer: () =>
                  setState(() => _isFileDrawerOpen = !_isFileDrawerOpen),
              onToggleAudio: widget.bridge.setAudio,
              onToggleRemoteMute: widget.bridge.setRemoteMute,
              onToggleRelativeMouse: (enabled) {
                final res = widget.bridge.setRelativeMouse(enabled);
                if (res.ok && enabled) {
                  _showToast('已锁定游戏鼠标，按 Ctrl+Alt+M 可随时解锁');
                } else if (!res.ok && res.message.isNotEmpty) {
                  _showToast(res.message, isWarning: true);
                }
              },
              onToggleClipboard: widget.bridge.setClipboard,
              onSendShortcut: widget.bridge.sendShortcut,
              onSendText: widget.bridge.sendText,
              onToggleFullscreen: _toggleFullscreen,
              onRequestDisconnect: _confirmDisconnect,
              onTextInputFocusChanged: (focused) {
                setState(() => _hudTextFocused = focused);
                if (focused) {
                  widget.bridge.releaseAllInput();
                } else {
                  _canvasFocusNode.requestFocus();
                }
              },
            ),
          if (_isFileDrawerOpen &&
              (session.phase == YqSessionPhase.connected ||
                  session.phase == YqSessionPhase.reconnecting))
            YqFileTransferDrawer(
              key: const Key('file_transfer_drawer'),
              session: session,
              onClose: () => setState(() => _isFileDrawerOpen = false),
              onPickAndSendFiles: () => unawaited(_pickAndSendFiles()),
              onOpenLocation: widget.bridge.fileOpenLocation,
              onBrowseLocal: widget.bridge.fileBrowseLocal,
              onBackLocal: widget.bridge.fileBackLocal,
              onBrowseRemote: widget.bridge.fileBrowseRemote,
              onBackRemote: widget.bridge.fileBackRemote,
              onMkdirRemote: widget.bridge.fileMkdirRemote,
              onSendFiles: widget.bridge.fileSend,
              onPullFiles: widget.bridge.filePull,
              onCancelTransfer: widget.bridge.fileCancel,
              onTextInputFocusChanged: (focused) {
                setState(() => _hudTextFocused = focused);
                if (focused) {
                  widget.bridge.releaseAllInput();
                } else {
                  _canvasFocusNode.requestFocus();
                }
              },
            ),
          if (_toastMessage != null) _buildToastBanner(),
        ],
      ),
    );
  }

  Widget _buildToastBanner() {
    return Align(
      alignment: Alignment.bottomCenter,
      child: Padding(
        padding: const EdgeInsets.only(bottom: 24, left: 16, right: 16),
        child: Material(
          key: const Key('stream_toast_banner'),
          color: _toastIsWarning
              ? const Color(0xF033240C)
              : const Color(0xF00F172A),
          borderRadius: BorderRadius.circular(12),
          elevation: 12,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(12),
              border: Border.all(
                color: _toastIsWarning
                    ? const Color(0xFFF59E0B)
                    : const Color(0xFF3370FF),
                width: 1.2,
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  _toastIsWarning
                      ? Icons.warning_amber_rounded
                      : Icons.check_circle_outline_rounded,
                  size: 17,
                  color: _toastIsWarning
                      ? const Color(0xFFFBBF24)
                      : const Color(0xFF60A5FA),
                ),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    _toastMessage ?? '',
                    style: const TextStyle(
                      color: Colors.white,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                if (_toastOfferOpenFiles) ...[
                  const SizedBox(width: 10),
                  TextButton(
                    key: const Key('stream_toast_open_files_btn'),
                    style: TextButton.styleFrom(
                      foregroundColor: const Color(0xFF93C5FD),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      minimumSize: Size.zero,
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () {
                      setState(() {
                        _isFileDrawerOpen = true;
                        _toastMessage = null;
                      });
                    },
                    child: const Text('查看进度'),
                  ),
                ],
                const SizedBox(width: 4),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => setState(() => _toastMessage = null),
                  child: const Padding(
                    padding: EdgeInsets.all(2),
                    child: Icon(
                      Icons.close_rounded,
                      size: 15,
                      color: Color(0xFF94A3B8),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildVideoStage(BuildContext context, YqSessionState session) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final canvasSize = Size(constraints.maxWidth, constraints.maxHeight);
        final videoRect = _computeVideoRect(canvasSize, session);
        final aspectRatio = (session.width > 0 && session.height > 0)
            ? session.width / session.height
            : 16 / 9;

        return Focus(
          focusNode: _canvasFocusNode,
          autofocus: true,
          onFocusChange: (hasFocus) {
            if (!hasFocus) {
              _pressedButtonsMask = 0;
              widget.bridge.releaseAllInput();
            }
          },
          onKeyEvent: _handleKeyEvent,
          child: MouseRegion(
            cursor: session.readOnly
                ? SystemMouseCursors.basic
                : SystemMouseCursors.precise,
            onHover: (e) => _handlePointerMoveOrHover(e, videoRect, session),
            child: Listener(
              behavior: HitTestBehavior.opaque,
              onPointerDown: (e) => _handlePointerDown(e, videoRect, session),
              onPointerMove: (e) =>
                  _handlePointerMoveOrHover(e, videoRect, session),
              onPointerUp: (e) => _handlePointerUp(e, videoRect, session),
              onPointerCancel: _handlePointerCancel,
              onPointerSignal: (e) =>
                  _handlePointerSignal(e, videoRect, session),
              child: Center(
                child: AspectRatio(
                  aspectRatio: aspectRatio,
                  child: _textureId != null && session.width > 0
                      ? Texture(
                          textureId: _textureId!,
                          filterQuality: FilterQuality.medium,
                        )
                      : _buildFallbackSurface(session),
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  Widget _buildFallbackSurface(YqSessionState session) {
    return Container(
      decoration: BoxDecoration(
        gradient: const LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF0B1325), Color(0xFF111C35)],
        ),
        border: Border.all(color: const Color(0x3360A5FA)),
      ),
      child: Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.desktop_windows_rounded,
              size: 46,
              color: Color(0xFF60A5FA),
            ),
            const SizedBox(height: 12),
            Text(
              session.peerLabel.isNotEmpty
                  ? '已连接至 ${session.peerLabel}'
                  : '远端画面准备中',
              style: const TextStyle(
                color: Colors.white,
                fontSize: 16,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 6),
            Text(
              _textureId == null
                  ? '等待 DXGI 硬件纹理就绪（当前为离线/软件占位画布）'
                  : '已挂载零拷贝 DXGI 纹理 #$_textureId，等待首帧渲染...',
              style: const TextStyle(color: Color(0xFF94A3B8), fontSize: 12.5),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildConnectingOverlay(YqSessionState session) {
    return Container(
      color: const Color(0xCC050811),
      child: Center(
        child: Container(
          width: 360,
          padding: const EdgeInsets.all(24),
          decoration: BoxDecoration(
            color: const Color(0xFF111827),
            borderRadius: BorderRadius.circular(16),
            border: Border.all(color: const Color(0xFF334155)),
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              const SizedBox(
                width: 34,
                height: 34,
                child: CircularProgressIndicator(
                  strokeWidth: 3,
                  color: Color(0xFF5B93FF),
                ),
              ),
              const SizedBox(height: 16),
              Text(
                '正在连接 ${session.peerLabel.isNotEmpty ? session.peerLabel : "伙伴设备"}',
                textAlign: TextAlign.center,
                style: const TextStyle(
                  color: Colors.white,
                  fontSize: 16,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(height: 8),
              Text(
                session.notice.isNotEmpty
                    ? session.notice
                    : '正在完成端到端密钥握手与硬解视频管线协商...',
                textAlign: TextAlign.center,
                style: const TextStyle(
                  color: Color(0xFF94A3B8),
                  fontSize: 13,
                  height: 1.4,
                ),
              ),
              const SizedBox(height: 18),
              OutlinedButton(
                style: OutlinedButton.styleFrom(
                  foregroundColor: Colors.white,
                  side: const BorderSide(color: Color(0xFF475569)),
                ),
                onPressed: widget.bridge.disconnectSession,
                child: const Text('取消连接'),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildReconnectingOverlay(YqSessionState session) {
    return Align(
      alignment: Alignment.bottomCenter,
      child: Padding(
        padding: const EdgeInsets.only(bottom: 24),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 12),
          decoration: BoxDecoration(
            color: const Color(0xE81E293B),
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: const Color(0xFFF59E0B)),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const SizedBox(
                width: 16,
                height: 16,
                child: CircularProgressIndicator(
                  strokeWidth: 2,
                  color: Color(0xFFF59E0B),
                ),
              ),
              const SizedBox(width: 12),
              Text(
                session.notice.isNotEmpty
                    ? session.notice
                    : '网络波动，正在自动重连远端桌面...',
                style: const TextStyle(
                  color: Colors.white,
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildErrorOverlay(YqSessionState session) {
    return Container(
      color: const Color(0xDF050811),
      child: Center(
        child: Container(
          width: 400,
          padding: const EdgeInsets.all(24),
          decoration: BoxDecoration(
            color: const Color(0xFF1A1116),
            borderRadius: BorderRadius.circular(16),
            border: Border.all(color: const Color(0xFFDC2626), width: 1.4),
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Icon(
                Icons.error_outline_rounded,
                size: 40,
                color: Color(0xFFF87171),
              ),
              const SizedBox(height: 12),
              const Text(
                '远程连接已中断',
                style: TextStyle(
                  color: Colors.white,
                  fontSize: 17,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(height: 8),
              Text(
                session.error.isNotEmpty ? session.error : '连接超时或被远端拒绝',
                textAlign: TextAlign.center,
                style: const TextStyle(
                  color: Color(0xFFFCA5A5),
                  fontSize: 13.5,
                  height: 1.45,
                ),
              ),
              const SizedBox(height: 18),
              FilledButton.icon(
                onPressed: widget.bridge.disconnectSession,
                icon: const Icon(Icons.arrow_back_rounded, size: 17),
                label: const Text('返回主界面'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
