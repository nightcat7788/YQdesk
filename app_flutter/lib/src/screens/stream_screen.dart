import 'dart:async';
import 'dart:ui' show AppExitResponse;

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../input/scancode_map.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/connect_transition_overlay.dart';
import '../widgets/device_overview.dart';
import '../widgets/dialogs.dart';
import '../widgets/display_readout.dart';
import '../widgets/file_transfer_drawer.dart';
import '../widgets/gamepad_overlay.dart';
import '../widgets/keymap_overlay.dart';
import '../widgets/macro_recorder_dialog.dart';
import '../widgets/mobile_snug_workspace.dart';
import '../widgets/port_forward_drawer.dart';
import '../widgets/session_repair.dart';
import '../widgets/stream_hud.dart';
import '../widgets/stream_viewport_controls.dart';
import '../widgets/terminal_panel.dart';
import '../widgets/touch_trackpad_layer.dart';
import '../widgets/transfer_progress_window.dart';
import '../widgets/viewport_minimap.dart';
import '../widgets/virtual_keybar.dart';

/// Full-bleed remote desktop streaming canvas with a native video `Texture`,
/// normalized mouse/wheel/keyboard scancode forwarding, focus-loss input
/// release, floating dark capsule HUD, and 4-state session UI.
class StreamScreen extends StatefulWidget {
  const StreamScreen({
    super.key,
    required this.bridge,
    this.onRepair,
    this.onShowHome,
  });

  final VoidCallback? onShowHome;
  final ValueChanged<YqRepairDestination>? onRepair;

  final YqFfiBridge bridge;

  @override
  State<StreamScreen> createState() => _StreamScreenState();
}

enum _WorkbenchDrawer { files, terminal, portForward }

(int, int) _windowResolution(Size canvas, double dpr) {
  final pixels = canvas * dpr;
  return (
    ((pixels.width + 1e-6).floor() & ~1).clamp(640, 3840),
    ((pixels.height + 1e-6).floor() & ~1).clamp(480, 2160),
  );
}

// Never persist this choice across connections, screen switches or retries.
class _WindowFollow {
  _WindowFollow(
    this.owner,
    this.displayId,
    this.mode,
    this.reportSeq,
    this.fit,
  );

  final Record owner;
  final int displayId;
  final YqVirtualDisplayMode mode;
  final DisplayFollowMode fit;
  double? requestedScale;
  Size? correctingCanvas;
  int reportSeq;
  int? requestId;
  int fallbacks = 0;
  Timer? debounce;
  (int, int)? canvas;
  bool dirty = false;
}

class _StreamScreenState extends State<StreamScreen>
    with WidgetsBindingObserver, TextInputClient {
  static const String _kImeSentinel = '  ';
  static const TextEditingValue _kImeSentinelValue = TextEditingValue(
    text: _kImeSentinel,
    selection: TextSelection.collapsed(offset: _kImeSentinel.length),
  );

  final FocusNode _canvasFocusNode = FocusNode(debugLabel: 'StreamCanvasFocus');
  final YqVirtualKeybarController _keybarController =
      YqVirtualKeybarController();
  final Set<(int, bool)> _activeDownKeys = <(int, bool)>{};
  final Set<int> _imeSwallowedHidUsages = <int>{};
  final List<({String ch, DateTime at})> _recentHardwareChars =
      <({String ch, DateTime at})>[];
  TextInputConnection? _imeConnection;
  bool _softKeyboardOpen = false;
  bool _softKeyboardHadInset = false;
  TextEditingValue _imeValue = _kImeSentinelValue;
  int _imeCommittedEnd = _kImeSentinel.length;
  String _imeComposingText = '';
  Timer? _imeCompactTimer;
  bool _isImeComposing = false;
  Offset _lastPointerLocalPos = const Offset(320, 240);
  ({Record target, Offset point})? _imeAnchor;
  DateTime? _lastHardwareBackspaceAt;
  DateTime? _lastHardwareEnterAt;
  YqSessionPhase _lastSessionPhase = YqSessionPhase.idle;

  StreamSubscription<List<String>>? _dropSub;
  Object? _fileDragOwner;
  DialogRoute<bool>? _dropDialog;
  AppLifecycleListener? _appLifecycleListener;
  Timer? _toastTimer;
  Timer? _displayTimeout;
  DisplayRequest? _displayRequest;
  Record? _displayOwner;
  static int _followSerial = 0;
  _WindowFollow? _follow;
  int? _textureId;
  YqVideoTextureChannel? _textureOwner;
  int _textureGeneration = 0;
  Timer? _textureRetry;
  int _textureFailures = 0;
  bool _hadControl = false;
  late bool _foreground;
  bool get _sessionWindow => widget.onShowHome != null;
  bool _acceptsWindowKeys() => mounted && (!_sessionWindow || _foreground);
  Record? _macCanvas;
  bool get _mac => defaultTargetPlatform == TargetPlatform.macOS;
  bool get _desktopLifecycle =>
      _mac || defaultTargetPlatform == TargetPlatform.windows;
  late bool _desktopPreview;
  String? _windowMode;
  bool _windowBarReady = false;
  bool _confirmingDisconnect = false;
  String? _titlePeer;
  String _peerTitle = '';
  Record? _stageInputs;
  Widget? _videoStage;
  bool _isFullscreen = false;
  bool _isBorderless = false;
  double _viewportScale = 1.0;
  bool _nativePixels = false;
  Offset _viewportPan = Offset.zero;
  Record? _viewportTarget;
  bool _mapOpen = false;
  final _minimapKey = GlobalKey<ViewportMinimapState>();
  YqDropTarget _dropTarget = YqDropTarget.clipboard;
  bool _isFileDrawerOpen = false;
  bool _isTerminalDrawerOpen = false;
  bool _isKeybarOpen = false;
  bool _isGamepadOpen = false;
  bool _isKeymapOpen = false;
  bool _isMacroRecorderOpen = false;
  bool _isPortForwardDrawerOpen = false;
  bool _hudTextFocused = false;
  bool _hudExpanded = false;
  bool _wasHeadlessWorkbench = false;

  String? _toastMessage;
  bool _toastIsWarning = false;
  bool _toastReadOnly = false;
  bool _toastOfferOpenFiles = false;
  String _lastSeenNotice = '';
  bool _lastRemoteCursorLocked = false;

  @override
  void initState() {
    super.initState();
    _bindWindowLifecycle();
    WidgetsBinding.instance.addObserver(this);
    _appLifecycleListener = AppLifecycleListener(
      onExitRequested: _handleExitRequested,
    );
    widget.bridge.addListener(_handleBridgeChanged);
    HardwareKeyboard.instance.addHandler(_handleGlobalKeyEvent);
    _canvasFocusNode.addListener(_handleCanvasFocusChanged);
    final initialSession = widget.bridge.state.session;
    _desktopPreview = widget.bridge.startInDesktopPreview;
    _lastSessionPhase = initialSession.phase;
    _lastSeenNotice = initialSession.desktopReadOnly
        ? ''
        : initialSession.notice;
    _lastRemoteCursorLocked =
        initialSession.phase == YqSessionPhase.connected &&
        initialSession.remoteCursorLocked;
    _wasHeadlessWorkbench = initialSession.isHeadless;
    _dropSub = widget.bridge.onFilesDropped.listen(_handleFilesDropped);
    _syncTexture(initialSession);
    if (initialSession.phase == YqSessionPhase.connected) {
      _restoreCanvasFocusIfIdle();
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) => _syncImeConnection());
    }
  }

  @override
  void didUpdateWidget(covariant StreamScreen oldWidget) {
    super.didUpdateWidget(oldWidget);
    final windowChanged = (oldWidget.onShowHome != null) != _sessionWindow;
    if (oldWidget.bridge != widget.bridge || windowChanged) {
      _cancelFileDrag(oldWidget.bridge);
      _unbindWindowLifecycle(oldWidget.bridge);
      _bindWindowLifecycle();
    }
    if (oldWidget.bridge != widget.bridge) {
      _resetSessionWindow(oldWidget);
      _titlePeer = null;
      _desktopPreview = widget.bridge.startInDesktopPreview;
      _detachImeConnection();
      _dropSub?.cancel();
      _dropSub = widget.bridge.onFilesDropped.listen(_handleFilesDropped);
      oldWidget.bridge.removeListener(_handleBridgeChanged);
      oldWidget.bridge.desktopVisibility.cancelPending();
      oldWidget.bridge.setControlSurfaceMounted(false);
      _releaseTexture();
      widget.bridge.addListener(_handleBridgeChanged);
    } else if (windowChanged) {
      _syncControlSurface();
    }
    _syncOverlayVisibilityWithSession();
  }

  void _bindWindowLifecycle() {
    // Both views share an engine. The app may already be resumed while the
    // devices window still has the keyboard. Wait for the session HWND.
    if (_sessionWindow) {
      _foreground = false;
      widget.bridge.videoTexture.onSessionLifecycle = _applyWindowLifecycle;
    } else {
      final state = WidgetsBinding.instance.lifecycleState;
      _foreground = state == null || state == AppLifecycleState.resumed;
    }
  }

  void _unbindWindowLifecycle(YqFfiBridge bridge) {
    final channel = bridge.videoTexture;
    if (channel.onSessionLifecycle == _applyWindowLifecycle) {
      channel.onSessionLifecycle = null;
    }
  }

  void _handleBridgeChanged() {
    if (!mounted) return;
    setState(_syncOverlayVisibilityWithSession);
  }

  void _syncOverlayVisibilityWithSession() {
    final session = widget.bridge.state.session;
    if (_fileDragOwner != null &&
        (!widget.bridge.canTransferFiles ||
            _fileDragOwner != widget.bridge.fileSessionIdentity())) {
      _cancelFileDrag(widget.bridge);
    }
    _syncDisplayRequest(session);
    final becameConnected =
        session.phase == YqSessionPhase.connected &&
        _lastSessionPhase != YqSessionPhase.connected;
    _lastSessionPhase = session.phase;
    final isHeadless = session.isHeadless;
    if (_viewportTarget != null &&
        (session.phase != YqSessionPhase.connected ||
            isHeadless ||
            (_nativePixels && !_sharpText(session)) ||
            _viewportTarget != _pixelTarget(session))) {
      _nativePixels = false;
      _viewportTarget = null;
      _viewportScale = 1;
      _mapOpen = false;
      _viewportPan = Offset.zero;
    }
    if (session.relativeMouse ||
        session.remoteCursorLocked ||
        !widget.bridge.hasDesktopFrame) {
      _mapOpen = false;
    }
    if (becameConnected && _textureId == null) _resetTextureRetries();
    _syncTexture(session);
    _syncMacCanvas();
    final lostControl = _hadControl && !widget.bridge.canControlDesktop;
    _hadControl = widget.bridge.canControlDesktop;
    if (lostControl) {
      _releaseAllRemoteInput();
      _imeComposingText = '';
      _imeSwallowedHidUsages.clear();
    }
    if (isHeadless ||
        session.relativeMouse ||
        !session.isConnectedOrReconnecting) {
      _hudExpanded = false;
    }
    if ((_wasHeadlessWorkbench && !isHeadless) ||
        (becameConnected && !isHeadless)) {
      if (!_hasInputOverlay) {
        _hudTextFocused = false;
        _restoreCanvasFocusIfIdle();
      }
    }
    _wasHeadlessWorkbench = isHeadless;
    final isTransientReconnect =
        session.phase == YqSessionPhase.reconnecting &&
        !session.desktopReadOnly;
    if (session.phase != YqSessionPhase.connected || session.desktopReadOnly) {
      _activeDownKeys.clear();
      _imeSwallowedHidUsages.clear();
      _imeComposingText = '';
      _isKeymapOpen = false;
      _isGamepadOpen = false;
      _isKeybarOpen = false;
      if (!isTransientReconnect) {
        _isMacroRecorderOpen = false;
        _hudTextFocused = false;
      }
    }
    if (_shouldAttachIme != (_imeConnection?.attached ?? false)) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _syncImeConnection());
    }
  }

  void _handleSwitchHeadlessToDesktop() {
    FocusScope.of(context).unfocus();
    final res = widget.bridge.setVideoPaused(false);
    if (!res.ok && res.message.isNotEmpty) {
      _showToast(res.message, isWarning: true);
    } else {
      if (_hudTextFocused) {
        setState(() => _hudTextFocused = false);
      }
      _restoreCanvasFocusIfIdle();
    }
  }

  void _releaseAllRemoteInput() {
    if (_softKeyboardOpen) _detachImeConnection();
    _keybarController.releaseAllModifiers();
    _activeDownKeys.clear();
    // KeyUp and WM_CHAR may be delivered to a different window after
    // focus loss. Never consume a fresh key using the previous focus.
    _imeSwallowedHidUsages.clear();
    _recentHardwareChars.clear();
    _lastHardwareBackspaceAt = null;
    _lastHardwareEnterAt = null;
    widget.bridge.releaseAllInput();
  }

  bool _isModifierScancode(int code, bool extended) {
    return code == 0x1D ||
        (code == 0x2A && !extended) ||
        (code == 0x36 && !extended) ||
        code == 0x38 ||
        ((code == 0x5B || code == 0x5C) && extended);
  }

  void _releaseActiveNonModifierKeys() {
    if (_activeDownKeys.isEmpty) return;
    final toRelease = _activeDownKeys
        .where((k) => !_isModifierScancode(k.$1, k.$2))
        .toList(growable: false);
    for (final key in toRelease) {
      _activeDownKeys.remove(key);
      widget.bridge.sendKey(key.$1, key.$2, false);
    }
  }

  void _recordHardwareKeyDedup(KeyEvent event, YqScancode mapped) {
    final now = DateTime.now();
    _recentHardwareChars.removeWhere(
      (item) => now.difference(item.at).inMilliseconds > 300,
    );
    if (!HardwareKeyboard.instance.isControlPressed &&
        !HardwareKeyboard.instance.isAltPressed &&
        !HardwareKeyboard.instance.isMetaPressed &&
        event.character != null &&
        event.character!.isNotEmpty) {
      if (_recentHardwareChars.length >= 16) {
        _recentHardwareChars.removeAt(0);
      }
      _recentHardwareChars.add((ch: event.character!, at: now));
    }
    if (mapped.code == 0x0E && !mapped.extended) {
      _lastHardwareBackspaceAt = now;
    } else if (mapped.code == 0x1C) {
      _lastHardwareEnterAt = now;
    }
  }

  String _stripHardwareEchoes(String committed, DateTime now) {
    _recentHardwareChars.removeWhere(
      (item) => now.difference(item.at).inMilliseconds > 300,
    );
    // One editing update can contain several WM_CHAR echoes followed by
    // new Unicode input. Only consume echoes in their original order.
    var offset = 0;
    var i = 0;
    while (i < _recentHardwareChars.length && offset < committed.length) {
      final ch = _recentHardwareChars[i].ch;
      if (committed.startsWith(ch, offset)) {
        offset += ch.length;
        _recentHardwareChars.removeAt(i);
      } else {
        // A filtered keystroke need not generate a WM_CHAR at all.
        i++;
      }
    }
    return committed.substring(offset);
  }

  Future<AppExitResponse> _handleExitRequested() async {
    _releaseAllRemoteInput();
    if (widget.bridge.state.session.relativeMouse) {
      widget.bridge.setRelativeMouse(false);
    }
    await widget.bridge.unlockCursor();
    return AppExitResponse.exit;
  }

  void _syncControlSurface() {
    if (_mac) {
      _syncMacCanvas();
    } else {
      widget.bridge.setControlSurfaceMounted(
        !_desktopPreview &&
            _textureId != null &&
            (!_desktopLifecycle || _foreground),
      );
    }
  }

  // The raster thread acknowledges a pixel buffer before the user can
  // interact with it. Wait for the matching Flutter layout as well, so a
  // resolution change cannot send a click using the previous video rectangle.
  Record? get _currentMacCanvas {
    final bridge = widget.bridge;
    final session = bridge.state.session;
    if (!_foreground ||
        !_canvasFocusNode.hasFocus ||
        _hasInputOverlay ||
        _hudTextFocused ||
        _textureId == null ||
        !bridge.hasDesktopFrame ||
        session.desktopReadOnly ||
        session.pinAlert != null ||
        bridge.state.prompt != null) {
      return null;
    }
    return (
      _textureGeneration,
      session.peerLabel,
      session.activeDisplay?.idLabel,
      session.width,
      session.height,
    );
  }

  void _syncMacCanvas() {
    if (!_mac) return;
    final canvas = _currentMacCanvas;
    if (_macCanvas == canvas) return;
    _macCanvas = canvas;
    widget.bridge.setControlSurfaceMounted(false);
    if (canvas == null) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _macCanvas != canvas || _currentMacCanvas != canvas) {
        return;
      }
      widget.bridge.setControlSurfaceMounted(true);
      setState(() => _hadControl = widget.bridge.canControlDesktop);
      _syncImeConnection();
    });
    WidgetsBinding.instance.ensureVisualUpdate();
  }

  // A terminal, file browser or error screen needs no GPU callback. Keep
  // the existing surface during transient reconnects to avoid a black flash.
  void _syncTexture(YqSessionState session) {
    final channel = widget.bridge.videoTexture;
    final desktop = !session.isHeadless && session.isConnectedOrReconnecting;
    if (_textureOwner != null &&
        (!desktop || !identical(_textureOwner, channel))) {
      _releaseTexture();
    }
    if (!desktop) {
      _resetTextureRetries();
      return;
    }
    if (_textureOwner != null ||
        _textureRetry != null ||
        _textureFailures >= 3 ||
        session.phase != YqSessionPhase.connected) {
      return;
    }
    _textureOwner = channel;
    unawaited(_registerTexture(channel, ++_textureGeneration));
  }

  Future<void> _registerTexture(
    YqVideoTextureChannel channel,
    int generation,
  ) async {
    final id = await channel.ensureTexture();
    // A delayed completion must not revive or unregister the next session.
    if (!mounted || generation != _textureGeneration) return;
    if (id == null) {
      _textureOwner = null;
      _textureFailures++;
      if (_textureFailures < 3) {
        _textureRetry = Timer(
          Duration(milliseconds: 400 * _textureFailures),
          () {
            _textureRetry = null;
            if (mounted) _syncTexture(widget.bridge.state.session);
          },
        );
      }
      setState(() {});
      return;
    }
    _resetTextureRetries();
    setState(() => _textureId = id);
    _syncControlSurface();
    _hadControl = widget.bridge.canControlDesktop;
    _syncImeConnection();
  }

  void _resetTextureRetries() {
    _textureRetry?.cancel();
    _textureRetry = null;
    _textureFailures = 0;
  }

  void _retryVideo() {
    final session = widget.bridge.state.session;
    if (session.phase != YqSessionPhase.connected) return;
    if (_follow != null) setState(_stopFollowing);
    if (_textureId == null) {
      _resetTextureRetries();
      _syncTexture(session);
      setState(() {});
    }
    if (!widget.bridge.hasDesktopFrame &&
        (_mac || defaultTargetPlatform == TargetPlatform.windows)) {
      final result = widget.bridge.setVideoPaused(false);
      if (!result.ok) _showToast(result.message, isWarning: true);
    }
  }

  void _releaseTexture() {
    _resetTextureRetries();
    _macCanvas = null;
    widget.bridge.setControlSurfaceMounted(false);
    final owner = _textureOwner;
    if (owner == null) return;
    ++_textureGeneration;
    _textureOwner = null;
    _textureId = null;
    _stageInputs = null;
    _videoStage = null;
    unawaited(owner.disposeTexture());
  }

  void _setToastFields(
    String message, {
    bool isWarning = false,
    bool offerOpenFiles = false,
    bool readOnlyNotice = false,
  }) {
    _toastTimer?.cancel();
    _toastMessage = message;
    _toastIsWarning = isWarning;
    _toastReadOnly = readOnlyNotice;
    _toastOfferOpenFiles = offerOpenFiles;
    _toastTimer = Timer(const Duration(seconds: 4), () {
      if (!mounted) return;
      setState(() => _toastMessage = null);
    });
  }

  void _showToast(
    String message, {
    bool isWarning = false,
    bool offerOpenFiles = false,
    bool readOnlyNotice = false,
  }) {
    setState(
      () => _setToastFields(
        message,
        isWarning: isWarning,
        offerOpenFiles: offerOpenFiles,
        readOnlyNotice: readOnlyNotice,
      ),
    );
  }

  void _cancelFileDrag(YqFfiBridge bridge) {
    if (_fileDragOwner == null) return;
    _fileDragOwner = null;
    final dialog = _dropDialog;
    if (dialog == null) {
      unawaited(bridge.videoTexture.cancelFileDrag());
    } else {
      _dropDialog = null;
      // A bridge replacement can happen while the navigator is rebuilding.
      scheduleMicrotask(() {
        if (dialog.isActive) dialog.navigator?.removeRoute(dialog);
      });
    }
  }

  ValueChanged<YqTransferItem>? get _dragFile =>
      defaultTargetPlatform == TargetPlatform.windows &&
          widget.bridge.canTransferFiles
      ? _startFileDrag
      : null;

  Future<void> _startFileDrag(YqTransferItem item) async {
    final bridge = widget.bridge;
    final session = bridge.state.session;
    if (_fileDragOwner != null ||
        _confirmingDisconnect ||
        _desktopPreview ||
        !bridge.canTransferFiles ||
        (!session.headlessFiles && !_isFileDrawerOpen) ||
        !session.fileTransfer.transfers.contains(item)) {
      return;
    }
    final owner = _fileDragOwner = bridge.fileSessionIdentity();
    final result = await bridge.videoTexture.startFileDrag(
      item,
      session.fileTransfer.receiveDir,
    );
    if (!mounted || _fileDragOwner != owner) return;
    _fileDragOwner = null;
    if (result == 'cancelled') return;
    _showToast(switch (result) {
      'copied' => '目标应用已接收复制请求，原件保留在接收目录',
      'missing' => '文件已移动或删除，请重新下载',
      'invalid' => '接收文件已更改或路径无效，请重新下载',
      'busy' => '已有文件正在拖出',
      _ => '无法拖出文件，请打开所在文件夹后复制',
    }, isWarning: result != 'copied');
  }

  Future<void> _handleFilesDropped(List<String> paths) async {
    if (!mounted ||
        _desktopPreview ||
        paths.isEmpty ||
        _fileDragOwner != null ||
        _confirmingDisconnect ||
        ModalRoute.isCurrentOf(context) == false) {
      return;
    }
    final bridge = widget.bridge;
    final session = bridge.state.session;
    if (session.phase != YqSessionPhase.connected || session.pinAlert != null) {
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
    if (!bridge.canTransferFiles) {
      _showToast('请等待当前操作完成后再拖入文件', isWarning: true);
      return;
    }
    var mountClipboard =
        _dropTarget == YqDropTarget.clipboard && session.clipboardOn;
    if (defaultTargetPlatform == TargetPlatform.windows) {
      final peer = _desktopPeerTitle;
      _fileDragOwner = bridge.fileSessionIdentity();
      _releaseAllRemoteInput();
      if (session.relativeMouse) _releaseCursorLockIfActive();
      final dialog = _dropDialog = DialogRoute<bool>(
        context: context,
        builder: (context) => AlertDialog(
          scrollable: true,
          title: Text('发送 ${paths.length} 项到远端'),
          content: Text(
            '接收设备　${peer.isEmpty ? '远端设备' : peer}\n'
            '接收位置　远端接收目录\n'
            '${mountClipboard ? '同时请求同步到远端剪贴板，不会自动粘贴。\n' : ''}'
            '\n${paths.join('\n')}',
          ),
          actions: [
            TextButton(
              autofocus: true,
              onPressed: () => Navigator.pop(context),
              child: const Text('取消'),
            ),
            FilledButton(
              key: const Key('native_file_drop_confirm'),
              onPressed: () {
                if (ModalRoute.isCurrentOf(context) == true) {
                  Navigator.pop(context, true);
                }
              },
              child: const Text('确认发送'),
            ),
          ],
        ),
      );
      final confirmed = await Navigator.of(context).push(dialog);
      if (!mounted || _dropDialog != dialog) return;
      _dropDialog = null;
      final owner = _fileDragOwner;
      _fileDragOwner = null;
      if (confirmed != true ||
          !bridge.canTransferFiles ||
          owner != bridge.fileSessionIdentity()) {
        return;
      }
      mountClipboard = mountClipboard && bridge.state.session.clipboardOn;
    }
    final res = bridge.fileSend(paths, mountClipboard: mountClipboard);
    if (res.ok) {
      if (_dropTarget == YqDropTarget.queue && !session.headlessFiles) {
        _setWorkbenchDrawer(_WorkbenchDrawer.files);
      }
      final msg = switch (_dropTarget) {
        YqDropTarget.clipboard when mountClipboard =>
          '${paths.length} 项已排队，远端确认后可粘贴，不支持时保存到远端接收目录',
        YqDropTarget.clipboard => '剪贴板同步已关闭，${paths.length} 项已排队发送到远端接收目录',
        YqDropTarget.downloads ||
        YqDropTarget.queue => '已添加 ${paths.length} 个文件到发送队列，目标为远端接收目录',
      };
      _showToast(
        msg,
        isWarning: false,
        offerOpenFiles:
            !session.headlessFiles && _dropTarget != YqDropTarget.queue,
      );
    } else {
      _showToast(
        res.message.isNotEmpty ? res.message : '拖拽发送文件失败',
        isWarning: true,
      );
    }
  }

  void _submitFileTransfer(List<String> paths, {required bool pull}) {
    if (!widget.bridge.canTransferFiles) {
      _showToast('当前会话无法传输文件', isWarning: true);
      return;
    }
    final result = pull
        ? widget.bridge.filePull(paths)
        : widget.bridge.fileSend(paths);
    if (!result.ok) {
      _showToast(
        result.message.isEmpty ? '文件任务未提交' : result.message,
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
    if (!_sessionWindow) _applyWindowLifecycle(state);
  }

  void _applyWindowLifecycle(AppLifecycleState state) {
    if (!mounted) return;
    if (_desktopLifecycle) {
      // Desktop inactive means visible but unfocused, including file pickers.
      // Only hidden means all views disappeared. Visibility can return before
      // keyboard focus, so video and input have different resume conditions.
      final visibility = widget.bridge.desktopVisibility;
      switch (state) {
        case AppLifecycleState.hidden:
          if (ModalRoute.isCurrentOf(context) != false) visibility.hidden();
        case AppLifecycleState.inactive:
        case AppLifecycleState.resumed:
          visibility.visible();
        case AppLifecycleState.detached:
        case AppLifecycleState.paused:
          visibility.cancelPending();
      }
      setState(() {
        _foreground = state == AppLifecycleState.resumed;
        if (!_foreground) _mapOpen = false;
      });
      _syncControlSurface();
      _syncImeConnection();
      if (_sessionWindow && _foreground) _restoreCanvasFocusIfIdle();
    }
    if (state == AppLifecycleState.inactive ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.detached) {
      _releaseAllRemoteInput();
      if (widget.bridge.state.session.relativeMouse) {
        widget.bridge.setRelativeMouse(false);
      } else {
        unawaited(widget.bridge.unlockCursor());
      }
    }
  }

  @override
  void dispose() {
    _cancelFileDrag(widget.bridge);
    _unbindWindowLifecycle(widget.bridge);
    _detachImeConnection(fromDispose: true);
    _canvasFocusNode.removeListener(_handleCanvasFocusChanged);
    HardwareKeyboard.instance.removeHandler(_handleGlobalKeyEvent);
    widget.bridge.desktopVisibility.cancelPending();
    widget.bridge.removeListener(_handleBridgeChanged);
    _appLifecycleListener?.dispose();
    _appLifecycleListener = null;
    WidgetsBinding.instance.removeObserver(this);
    _dropSub?.cancel();
    _toastTimer?.cancel();
    _displayTimeout?.cancel();
    _follow?.debounce?.cancel();
    _imeCompactTimer?.cancel();
    _releaseAllRemoteInput();
    unawaited(widget.bridge.unlockCursor());
    if (_isFullscreen) {
      unawaited(widget.bridge.videoTexture.setFullscreen(false));
    }
    if (_isBorderless) {
      unawaited(widget.bridge.videoTexture.setBorderless(false));
    }
    _resetSessionWindow(widget);
    _releaseTexture();
    _canvasFocusNode.dispose();
    super.dispose();
  }

  Future<void> _toggleFullscreen() async {
    final next = await widget.bridge.videoTexture.setFullscreen(!_isFullscreen);
    if (!mounted) return;
    setState(() {
      _isFullscreen = next;
      if (next) _isBorderless = false;
    });
  }

  Future<void> _toggleBorderless() async {
    final next = await widget.bridge.videoTexture.setBorderless(!_isBorderless);
    if (!mounted) return;
    setState(() {
      _isBorderless = next;
      if (next) _isFullscreen = false;
    });
  }

  bool _sharpText(YqSessionState session) =>
      _desktopLifecycle && session.qualityTier != YqQualityTier.smooth;

  Record _pixelTarget(YqSessionState session) => (
    widget.bridge,
    widget.bridge.state.connectionTrace?.attemptId,
    session.peerLabel,
    session.activeDisplay?.idLabel,
  );

  void _setViewportScale(double scale, {bool nativePixels = false}) {
    final clamped = scale.clamp(1.0, 3.0).toDouble();
    setState(() {
      _viewportTarget = nativePixels || clamped > 1.001
          ? _pixelTarget(widget.bridge.state.session)
          : null;
      _nativePixels = nativePixels;
      _mapOpen = false;
      _viewportScale = clamped;
      if (clamped <= 1.001) {
        _viewportPan = Offset.zero;
      }
    });
  }

  void _stepViewportScale(int direction) {
    var idx = kYqViewportZoomPresets.indexWhere(
      (v) => (v - _viewportScale).abs() < 0.05,
    );
    if (idx < 0) idx = 0;
    final nextIdx = (idx + direction).clamp(
      0,
      kYqViewportZoomPresets.length - 1,
    );
    _setViewportScale(kYqViewportZoomPresets[nextIdx]);
  }

  void _toggleMinimap() {
    setState(() => _mapOpen = !_mapOpen);
    if (!_mapOpen) _restoreCanvasFocusIfIdle();
  }

  void _cycleMobileViewportZoom() {
    const mobileSteps = <double>[1.0, 1.5, 2.0];
    final idx = mobileSteps.indexWhere(
      (v) => (v - _viewportScale).abs() < 0.05,
    );
    final next = mobileSteps[(idx + 1) % mobileSteps.length];
    _setViewportScale(next);
  }

  Size get _canvasSize =>
      _canvasFocusNode.context?.size ?? MediaQuery.sizeOf(context);

  void _panViewport(Offset delta) {
    if (!_nativePixels && _viewportScale <= 1.001) return;
    final canvas = _canvasSize;
    final session = widget.bridge.state.session;
    final visible = _layoutFor(context, canvas, session).rect;
    final center = canvas.center(Offset.zero);
    // Start at the current clamped position after a resize. Move by half a
    // window in native view so large desktops remain practical to inspect.
    final step = _nativePixels
        ? Offset(
            delta.dx.sign * canvas.width / 2,
            delta.dy.sign * canvas.height / 2,
          )
        : delta;
    final moved = _layoutFor(
      context,
      canvas,
      session,
      pan: visible.center - center + step,
    ).rect;
    setState(() => _viewportPan = moved.center - center);
  }

  void _cycleSnugDisplay(YqSessionState session, int step) {
    final displays = session.displays;
    if (displays.length <= 1) return;
    final cur = displays.indexWhere((d) => d.active);
    final next = cur < 0 ? 0 : (cur + step) % displays.length;
    _selectDisplay(displays[next].rawId);
  }

  void _selectDisplay(Object id) {
    final state = widget.bridge.state;
    if (state.session.phase != YqSessionPhase.connected ||
        _follow?.displayId.toString() == id.toString() ||
        state.session.pinAlert != null ||
        state.prompt != null ||
        (_desktopLifecycle && !_foreground)) {
      return;
    }
    if (_follow != null) setState(_stopFollowing);
    final result = widget.bridge.selectDisplay(id);
    if (result.ok) {
      if (_displayRequest != null) setState(_clearDisplayRequest);
    } else {
      _showToast(
        result.message.isEmpty ? '无法切换显示器' : result.message,
        isWarning: true,
      );
    }
  }

  void _toggleSnugStreamMode(YqSessionState session) {
    final next = session.qualityTier == YqQualityTier.smooth
        ? YqQualityTier.original
        : YqQualityTier.smooth;
    final res = widget.bridge.setQualityTier(next);
    if (!res.ok && res.message.isNotEmpty) {
      _showToast(res.message, isWarning: true);
    } else {
      _showToast(
        next == YqQualityTier.smooth ? '已切换至省流模式（低流量）' : '已切换至满血模式（高清画质）',
      );
    }
  }

  void _sendSnugRightClick(YqSessionState session) {
    if (!widget.bridge.canControlDesktop) return;
    final rect = _layoutFor(context, _canvasSize, session).rect;
    if (_nativePixels && !rect.contains(_lastPointerLocalPos)) return;
    final nx = rect.width > 0
        ? ((_lastPointerLocalPos.dx - rect.left) / rect.width).clamp(0.0, 1.0)
        : 0.5;
    final ny = rect.height > 0
        ? ((_lastPointerLocalPos.dy - rect.top) / rect.height).clamp(0.0, 1.0)
        : 0.5;
    widget.bridge.sendMouseButton(2, true, nx, ny);
    widget.bridge.sendMouseButton(2, false, nx, ny);
  }

  // Resolve a directory name once per peer, never on every video frame.
  String get _desktopPeerTitle {
    final state = widget.bridge.state;
    final peer = state.session.peerLabel;
    if (_titlePeer == peer) return _peerTitle;
    _titlePeer = peer;
    return _peerTitle = desktopPeerTitle(state);
  }

  void _resetSessionWindow(StreamScreen owner) {
    if (_windowMode == null) return;
    _windowMode = null;
    _windowBarReady = false;
    final channel = owner.bridge.videoTexture;
    channel.onSessionClose = null;
    // A detached HWND is destroyed. Resetting its chrome after teardown
    // could instead resize the still-open devices window.
    if (owner.onShowHome == null) unawaited(channel.setSessionWindow('home'));
  }

  Future<void> _syncSessionWindow(String mode) async {
    _windowMode = mode;
    final channel = widget.bridge.videoTexture;
    channel.onSessionClose = _confirmDisconnect;
    final ok = await channel.setSessionWindow(mode);
    if (!mounted ||
        _windowMode != mode ||
        channel != widget.bridge.videoTexture) {
      return;
    }
    final ready = mode == 'bar' && ok;
    if (_windowBarReady != ready) {
      setState(() => _windowBarReady = ready);
    }
  }

  Future<void> _confirmPower(PowerPrompt prompt) async {
    _cancelFileDrag(widget.bridge);
    _releaseCursorLockIfActive();
    _releaseAllRemoteInput();
    await confirmRemotePower(context, widget.bridge, prompt);
  }

  Future<void> _confirmDisconnect() async {
    final session = widget.bridge.state.session;
    if (_confirmingDisconnect || !session.isActive) return;
    _cancelFileDrag(widget.bridge);
    if (session.isConnectedOrReconnecting) {
      _confirmingDisconnect = true;
      try {
        if (session.relativeMouse) _releaseCursorLockIfActive();
        final confirmed = await showDialog<bool>(
          context: context,
          builder: (_) =>
              YqDisconnectConfirmDialog(peerLabel: _desktopPeerTitle),
        );
        if (confirmed != true ||
            !mounted ||
            !widget.bridge.state.session.isActive) {
          return;
        }
      } finally {
        _confirmingDisconnect = false;
      }
    }
    _releaseAllRemoteInput();
    widget.bridge.disconnectSession();
  }

  /// Computes the fitted aspect-ratio destination rect inside [canvasSize].
  ({Rect rect, FilterQuality filter}) _layoutFor(
    BuildContext context,
    Size canvas,
    YqSessionState session, {
    Offset? pan,
  }) {
    final hasSize = session.width > 0 && session.height > 0;
    return streamVideoLayout(
      canvas: canvas,
      source: hasSize
          ? Size(session.width.toDouble(), session.height.toDouble())
          : const Size(16, 9),
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      scale: _viewportScale,
      pan: pan ?? _viewportPan,
      sharpText: hasSize && _sharpText(session),
      nativePixels: _nativePixels,
    );
  }

  void _releaseCursorLockIfActive() {
    if (widget.bridge.state.session.relativeMouse) {
      widget.bridge.setRelativeMouse(false);
    }
    unawaited(widget.bridge.unlockCursor());
  }

  bool _handleGlobalKeyEvent(KeyEvent event) {
    if (!_acceptsWindowKeys()) return false;
    // Local Ctrl+Alt+M emergency hotkey unconditionally unlocks relative/game
    // mouse mode regardless of session phase, readOnly state, or overlay/drawer
    // text input focus.
    if (event is KeyDownEvent &&
        (event.logicalKey == LogicalKeyboardKey.keyM ||
            event.physicalKey == PhysicalKeyboardKey.keyM) &&
        HardwareKeyboard.instance.isControlPressed &&
        HardwareKeyboard.instance.isAltPressed) {
      _releaseAllRemoteInput();
      widget.bridge.setRelativeMouse(false);
      unawaited(widget.bridge.unlockCursor());
      if (mounted) {
        _showToast('已退出游戏鼠标锁定 (Ctrl+Alt+M)');
      }
      return true;
    }

    // Pressing Escape on the terminal error overlay immediately dismisses back
    // to HomeShell even when no canvas or retry field currently holds focus.
    if (event is KeyDownEvent &&
        event.logicalKey == LogicalKeyboardKey.escape &&
        widget.bridge.state.session.phase == YqSessionPhase.error) {
      widget.bridge.disconnectSession();
      return true;
    }

    // If a key was pressed while the stream canvas had focus and focus moved
    // away before KeyUp arrived, still forward KeyUp to prevent remote stuck keys.
    if (event is KeyUpEvent &&
        !_canvasFocusNode.hasFocus &&
        _activeDownKeys.isNotEmpty) {
      final mapped = YqScancodeMap.fromUsbHidUsage(
        event.physicalKey.usbHidUsage,
      );
      if (mapped != null &&
          _activeDownKeys.remove((mapped.code, mapped.extended))) {
        final session = widget.bridge.state.session;
        if (session.phase == YqSessionPhase.connected &&
            !session.desktopReadOnly) {
          widget.bridge.sendKey(mapped.code, mapped.extended, false);
        }
        if (!_isModifierUsage(event.physicalKey.usbHidUsage)) {
          _keybarController.consumeLatchedModifiers();
        }
      }
    }
    return false;
  }

  void _handleCanvasFocusChanged() {
    _syncMacCanvas();
    if (!_canvasFocusNode.hasFocus) {
      _isImeComposing = false;
    }
    _syncImeConnection();
  }

  bool get _canForwardIme {
    if (!mounted) return false;
    final session = widget.bridge.state.session;
    return widget.bridge.canControlDesktop &&
        !session.relativeMouse &&
        !_hudTextFocused &&
        !_hasInputOverlay;
  }

  bool get _shouldAttachIme => _canForwardIme && _canvasFocusNode.hasFocus;

  Future<void> _enableChineseIme() async {
    // Closing the control menu returns focus to the canvas on the next frame.
    await WidgetsBinding.instance.endOfFrame;
    if (!mounted || !_foreground || !_shouldAttachIme) return;
    final enabled = await widget.bridge.videoTexture.enableChineseIme();
    if (!mounted || !_shouldAttachIme) return;
    _showToast(
      enabled
          ? '本机已切到中文输入，候选框位置根据最近一次点击估算'
          : '请在主控电脑按 Win + 空格选择中文输入法，再按 Shift 切到「中」',
      isWarning: !enabled,
    );
  }

  bool get _supportsSoftKeyboard =>
      !kIsWeb &&
      (defaultTargetPlatform == TargetPlatform.android ||
          defaultTargetPlatform == TargetPlatform.iOS);

  bool get _isDesktopPlatform =>
      defaultTargetPlatform == TargetPlatform.windows ||
      defaultTargetPlatform == TargetPlatform.macOS ||
      defaultTargetPlatform == TargetPlatform.linux;

  void _syncImeConnection() {
    if (!mounted) return;
    if (_shouldAttachIme) {
      if (_imeConnection == null || !_imeConnection!.attached) {
        _imeConnection = TextInput.attach(
          this,
          TextInputConfiguration(
            // Windows rejects the entire text client without its Flutter view.
            viewId: View.of(context).viewId,
            inputType: TextInputType.text,
            autocorrect: false,
            enableSuggestions: false,
            inputAction: TextInputAction.newline,
          ),
        );
        _imeConnection!.updateStyle(
          const TextInputStyle(
            fontFamily: 'Segoe UI',
            fontSize: 14.0,
            fontWeight: FontWeight.w500,
            textDirection: TextDirection.ltr,
            textAlign: TextAlign.left,
          ),
        );
        _resetImeEditingState();
        _updateImeGeometry();
        if (_isDesktopPlatform || _softKeyboardOpen) {
          // Enables Win32 IMM32/TSF (Microsoft Pinyin / Sogou) & macOS/Linux IME
          // on the desktop canvas without popping an on-screen touch keyboard.
          _imeConnection!.show();
        }
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            _updateImeGeometry();
          }
        });
      }
    } else {
      _detachImeConnection();
    }
  }

  void _detachImeConnection({bool fromDispose = false}) {
    _imeCompactTimer?.cancel();
    _recentHardwareChars.clear();
    _isImeComposing = false;
    if (_imeComposingText.isNotEmpty || _softKeyboardOpen) {
      _softKeyboardOpen = false;
      _softKeyboardHadInset = false;
      if (!fromDispose &&
          mounted &&
          SchedulerBinding.instance.schedulerPhase !=
              SchedulerPhase.persistentCallbacks) {
        setState(() => _imeComposingText = '');
      } else {
        _imeComposingText = '';
      }
    }
    final conn = _imeConnection;
    _imeConnection = null;
    if (conn != null && conn.attached) {
      conn.close();
    }
  }

  void _resetImeEditingState() {
    _imeCompactTimer?.cancel();
    _imeValue = _kImeSentinelValue;
    _imeCommittedEnd = _kImeSentinel.length;
    _isImeComposing = false;
    _imeComposingText = '';
    final conn = _imeConnection;
    if (conn != null && conn.attached) {
      conn.setEditingState(_kImeSentinelValue);
    }
  }

  void _scheduleIdleImeCompaction() {
    _imeCompactTimer?.cancel();
    _imeCompactTimer = Timer(const Duration(milliseconds: 350), () {
      if (!mounted || _isImeComposing) return;
      _resetImeEditingState();
    });
  }

  void _sendCanvasButton(int button, bool down, double nx, double ny) {
    widget.bridge.sendMouseButton(button, down, nx, ny);
    final session = widget.bridge.state.session;
    if (!down ||
        button != 1 ||
        session.relativeMouse ||
        !widget.bridge.canControlDesktop) {
      return;
    }
    // Remote caret coordinates are not available. Estimate from the last
    // primary click sent to this display, never from subsequent mouse hover.
    _imeAnchor = (target: _pixelTarget(session), point: Offset(nx, ny));
    _updateImeGeometry();
    if (_imeComposingText.isNotEmpty) setState(() {});
  }

  Offset _imeLocalPoint(Size size) {
    final anchor = _imeAnchor;
    final session = widget.bridge.state.session;
    if (anchor == null || anchor.target != _pixelTarget(session)) {
      return size.center(Offset.zero);
    }
    final rect = _layoutFor(context, size, session).rect;
    return rect.topLeft +
        Offset(rect.width * anchor.point.dx, rect.height * anchor.point.dy);
  }

  void _updateImeGeometry() {
    final conn = _imeConnection;
    if (conn == null || !conn.attached || !mounted) return;
    final renderObj = _canvasFocusNode.context?.findRenderObject();
    if (renderObj is RenderBox && renderObj.hasSize) {
      final size = renderObj.size;
      final localPos = _imeLocalPoint(size);
      final cx = localPos.dx.clamp(0.0, size.width);
      final cy = localPos.dy.clamp(0.0, size.height);
      final caret = Rect.fromLTWH(cx, cy, 1, 20);
      conn.setEditableSizeAndTransform(size, renderObj.getTransformTo(null));
      conn.setCaretRect(caret);
      conn.setComposingRect(caret);
    }
  }

  void _toggleSoftKeyboard() {
    if (!_supportsSoftKeyboard || !_canForwardIme) return;
    if (_softKeyboardOpen) {
      _detachImeConnection();
      return;
    }
    setState(() => _softKeyboardOpen = true);
    if (!_canvasFocusNode.hasFocus) {
      // The focus listener attaches and shows the IME once focus arrives.
      _canvasFocusNode.requestFocus();
    } else if (_imeConnection?.attached ?? false) {
      _imeConnection!.show();
    } else {
      _syncImeConnection();
    }
  }

  @override
  void didChangeMetrics() {
    if (!mounted || !_softKeyboardOpen) return;
    // Android Back and iOS drag dismissal can hide the keyboard without
    // closing its client. Floating keyboards may never create an inset.
    if (View.of(context).viewInsets.bottom > 0) {
      _softKeyboardHadInset = true;
    } else if (_softKeyboardHadInset) {
      _detachImeConnection();
    }
  }

  // ---- TextInputClient implementation for CJK IME & soft keyboard ----

  @override
  TextEditingValue? get currentTextEditingValue => _imeValue;

  @override
  AutofillScope? get currentAutofillScope => null;

  @override
  void updateEditingValue(TextEditingValue value) {
    if (!_canForwardIme) {
      _resetImeEditingState();
      return;
    }
    _imeCompactTimer?.cancel();

    final wasComposing = _isImeComposing;
    // Windows starts composition at [caret, caret] and ends it at [-1, -1].
    final composing =
        value.isComposingRangeValid &&
        (!value.composing.isCollapsed ||
            defaultTargetPlatform == TargetPlatform.windows);
    _isImeComposing = composing;
    if (!wasComposing && composing) {
      _updateImeGeometry();
      _releaseActiveNonModifierKeys();
    }

    final nextPreedit = composing
        ? value.text.substring(value.composing.start, value.composing.end)
        : '';
    if (_imeComposingText != nextPreedit) {
      setState(() => _imeComposingText = nextPreedit);
    }

    final now = DateTime.now();
    final prevCommittedPrefix = _imeValue.text.substring(
      0,
      _imeCommittedEnd.clamp(0, _imeValue.text.length),
    );

    // Soft-keyboard / IME Backspace deleting into the already-committed prefix.
    if (!composing &&
        value.text.length < prevCommittedPrefix.length &&
        prevCommittedPrefix.startsWith(value.text)) {
      final deletedCount = prevCommittedPrefix.length - value.text.length;
      _imeValue = value;
      _imeCommittedEnd = value.text.length;
      if (_imeCommittedEnd < _kImeSentinel.length) {
        _resetImeEditingState();
      }
      final recentHwBs =
          _lastHardwareBackspaceAt != null &&
          now.difference(_lastHardwareBackspaceAt!).inMilliseconds <= 120;
      if (!recentHwBs) {
        final presses = deletedCount.clamp(1, 8);
        for (var i = 0; i < presses; i++) {
          widget.bridge.sendKey(0x0E, false, true);
          widget.bridge.sendKey(0x0E, false, false);
        }
        _keybarController.consumeLatchedModifiers();
      }
      return;
    }

    // Rebase if the platform or a test replaced the buffer from sentinel '  '
    // instead of appending onto `prevCommittedPrefix`.
    if (!value.text.startsWith(prevCommittedPrefix)) {
      if (value.text.startsWith(_kImeSentinel)) {
        _imeCommittedEnd = _kImeSentinel.length;
      } else if (value.text.startsWith(' ')) {
        _imeCommittedEnd = 1;
      } else {
        _imeCommittedEnd = 0;
      }
    }

    final commitLimit = composing ? value.composing.start : value.text.length;
    String committed = '';
    if (commitLimit > _imeCommittedEnd &&
        _imeCommittedEnd <= value.text.length) {
      committed = value.text.substring(_imeCommittedEnd, commitLimit);
      _imeCommittedEnd = commitLimit;
    }
    _imeValue = value;

    if (!composing && _imeValue.text.length > 64) {
      _scheduleIdleImeCompaction();
    }

    // A candidate may itself be Latin text identical to a recent key.
    // Pending hardware echoes belong only to the pre-composition prefix.
    if (!wasComposing && committed.isNotEmpty) {
      committed = _stripHardwareEchoes(committed, now);
    }
    if (composing) _recentHardwareChars.clear();
    if (committed.isEmpty) return;

    if (committed == '\n' || committed == '\r\n') {
      final recentHwEnter =
          _lastHardwareEnterAt != null &&
          now.difference(_lastHardwareEnterAt!).inMilliseconds <= 120;
      if (!recentHwEnter) {
        widget.bridge.sendKey(0x1C, false, true);
        widget.bridge.sendKey(0x1C, false, false);
        _keybarController.consumeLatchedModifiers();
      }
      return;
    }

    _sendInput(committed, shortcut: false);
    _keybarController.consumeLatchedModifiers();
  }

  @override
  void performAction(TextInputAction action) {
    // While the IME owns a candidate, Enter confirms the local choice.
    if (!_shouldAttachIme || _isImeComposing) return;
    if (action == TextInputAction.newline ||
        action == TextInputAction.done ||
        action == TextInputAction.send ||
        action == TextInputAction.go ||
        action == TextInputAction.search) {
      final now = DateTime.now();
      final recentHwEnter =
          _lastHardwareEnterAt != null &&
          now.difference(_lastHardwareEnterAt!).inMilliseconds <= 80;
      if (!recentHwEnter) {
        widget.bridge.sendKey(0x1C, false, true);
        widget.bridge.sendKey(0x1C, false, false);
        _keybarController.consumeLatchedModifiers();
      }
    }
  }

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}

  @override
  void connectionClosed() {
    if (_imeConnection?.attached ?? false) {
      _imeConnection!.connectionClosedReceived();
    }
    _detachImeConnection();
    // The platform can close its text client without changing Flutter
    // focus. A still desktop may not produce another bridge notification.
    // Wait for focus changes to settle before restoring the desktop client.
    if (_desktopLifecycle && _shouldAttachIme) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _shouldAttachIme) _syncImeConnection();
      });
      WidgetsBinding.instance.ensureVisualUpdate();
    }
  }

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  @override
  void insertTextPlaceholder(Size size) {}

  @override
  void removeTextPlaceholder() {}

  @override
  void showToolbar() {}

  @override
  void insertContent(KeyboardInsertedContent content) {}

  @override
  void didChangeInputControl(
    TextInputControl? oldControl,
    TextInputControl? newControl,
  ) {}

  @override
  void performSelector(String selectorName) {}

  bool _isImeInterceptedKey(KeyEvent event) {
    // A mapped key can produce a full-width character without a preceding
    // composition event. Its scan code cannot represent the committed text.
    final keyboard = HardwareKeyboard.instance;
    if (_desktopLifecycle &&
        (_imeConnection?.attached ?? false) &&
        !keyboard.isControlPressed &&
        !keyboard.isAltPressed &&
        !keyboard.isMetaPressed &&
        (event.character?.codeUnits.any((unit) => unit > 0x7f) ?? false)) {
      return true;
    }
    final key = event.logicalKey;
    final keyId = key.keyId;
    return key == LogicalKeyboardKey.process ||
        keyId == 0x0010000070f ||
        keyId == (LogicalKeyboardKey.windowsPlane | 0xE5) || // VK_PROCESSKEY
        keyId == (LogicalKeyboardKey.windowsPlane | 0xE7) || // VK_PACKET
        key == LogicalKeyboardKey.kanjiMode ||
        key == LogicalKeyboardKey.convert ||
        key == LogicalKeyboardKey.nonConvert ||
        key == LogicalKeyboardKey.modeChange ||
        key == LogicalKeyboardKey.hangulMode ||
        key == LogicalKeyboardKey.hanjaMode;
  }

  bool _shouldConsumeKeyForFocusLock(KeyEvent event) {
    if (HardwareKeyboard.instance.isControlPressed ||
        HardwareKeyboard.instance.isAltPressed ||
        HardwareKeyboard.instance.isMetaPressed) {
      return true;
    }
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.tab ||
        key == LogicalKeyboardKey.escape ||
        key == LogicalKeyboardKey.arrowUp ||
        key == LogicalKeyboardKey.arrowDown ||
        key == LogicalKeyboardKey.arrowLeft ||
        key == LogicalKeyboardKey.arrowRight ||
        key == LogicalKeyboardKey.altLeft ||
        key == LogicalKeyboardKey.altRight ||
        key == LogicalKeyboardKey.metaLeft ||
        key == LogicalKeyboardKey.metaRight) {
      return true;
    }
    final hid = event.physicalKey.usbHidUsage & 0xFFFF;
    if ((hid >= 0x3A && hid <= 0x45) || (hid >= 0x68 && hid <= 0x73)) {
      return true;
    }
    // Leave printable/character/IME keys as ignored so flutter_windows.dll
    // KeyboardManager always delivers WM_CHAR / VK_PACKET to TextInputPlugin.
    return false;
  }

  // Only the canvas and HUD may consume local chords. Never intercept
  // a composition, a workbench editor or a modal dialog.
  bool _handleSessionShortcut(KeyEvent event, {bool fromMenu = false}) {
    if (!_desktopLifecycle || event is! KeyDownEvent || event.synthesized) {
      return false;
    }
    final keyboard = HardwareKeyboard.instance;
    if (!keyboard.isControlPressed ||
        !keyboard.isAltPressed ||
        keyboard.isShiftPressed ||
        keyboard.isMetaPressed) {
      return false;
    }
    final session = widget.bridge.state.session;
    if (!_foreground ||
        (fromMenu
            ? !_hudExpanded || _hasWorkbenchOverlay
            : !_canvasFocusNode.hasPrimaryFocus || _hasInputOverlay) ||
        _hudTextFocused ||
        _isImeComposing ||
        _isImeInterceptedKey(event) ||
        session.relativeMouse ||
        session.phase != YqSessionPhase.connected ||
        session.pinAlert != null ||
        widget.bridge.state.prompt != null ||
        ModalRoute.of(context)?.isCurrent == false) {
      return false;
    }
    // Both actions are available in view-only sessions, like their menu entries.
    if (event.logicalKey == LogicalKeyboardKey.arrowRight) {
      if (session.displays.length > 1) {
        _cycleSnugDisplay(session, 1);
      } else {
        _showToast('当前没有其他显示器可切换');
      }
      return true;
    }
    if (!_mac && event.logicalKey == LogicalKeyboardKey.keyF) {
      unawaited(_toggleFullscreen());
      return true;
    }
    return false;
  }

  KeyEventResult _handleKeyEvent(FocusNode node, KeyEvent event) {
    if (!_acceptsWindowKeys()) return KeyEventResult.ignored;
    final session = widget.bridge.state.session;
    final hidUsage = event.physicalKey.usbHidUsage;
    if (event is KeyUpEvent && _imeSwallowedHidUsages.remove(hidUsage)) {
      return KeyEventResult.ignored;
    }
    if (_handleSessionShortcut(event)) return KeyEventResult.handled;

    final mapped = YqScancodeMap.fromUsbHidUsage(hidUsage);
    if (mapped != null) {
      final keyTuple = (mapped.code, mapped.extended);
      // Always forward KeyUp for keys we previously sent down, even if local IME
      // composition, HUD text focus, or a workbench drawer became active in the
      // meantime, so the remote host never gets stuck keys.
      if (event is KeyUpEvent && _activeDownKeys.remove(keyTuple)) {
        if (session.phase == YqSessionPhase.connected &&
            !session.desktopReadOnly) {
          widget.bridge.sendKey(mapped.code, mapped.extended, false);
        }
        if (!_isModifierUsage(hidUsage)) {
          _keybarController.consumeLatchedModifiers();
        }
        if (session.desktopReadOnly ||
            _hudTextFocused ||
            _hasInputOverlay ||
            _isImeComposing ||
            session.phase != YqSessionPhase.connected) {
          return KeyEventResult.ignored;
        }
        return _shouldConsumeKeyForFocusLock(event)
            ? KeyEventResult.handled
            : KeyEventResult.ignored;
      }
    }

    if (!widget.bridge.canControlDesktop ||
        _hudTextFocused ||
        _hasInputOverlay) {
      return KeyEventResult.ignored;
    }

    // While local CJK IME is composing OR Win32 marks WM_KEYDOWN with
    // VK_PROCESSKEY / VK_PACKET (including the very first Pinyin letter and
    // direct full-width Chinese punctuation), leave all keys strictly to OS IME.
    if (_isImeComposing || _isImeInterceptedKey(event)) {
      if (event is KeyDownEvent) {
        _releaseActiveNonModifierKeys();
        _imeSwallowedHidUsages.add(hidUsage);
      }
      // Action callbacks may arrive after Enter has committed the candidate.
      if (_isImeComposing && mapped?.code == 0x1C) {
        _lastHardwareEnterAt = DateTime.now();
        if (defaultTargetPlatform == TargetPlatform.windows) {
          return KeyEventResult.handled;
        }
      }
      return KeyEventResult.ignored;
    }

    if (mapped == null) {
      return KeyEventResult.ignored;
    }

    final keyTuple = (mapped.code, mapped.extended);
    // A local shortcut (including one that closed the menu) never sent a
    // remote down. Suppress its repeat and release even if Ctrl/Alt are up.
    if (_desktopLifecycle &&
        event is! KeyDownEvent &&
        !_activeDownKeys.contains(keyTuple)) {
      return KeyEventResult.handled;
    }
    final result = _shouldConsumeKeyForFocusLock(event)
        ? KeyEventResult.handled
        : KeyEventResult.ignored;

    // Remote OS already generates typematic auto-repeat while a key stays down;
    // swallowing local KeyRepeatEvent avoids double-speed repeat while still
    // refreshing hardware char/backspace/enter dedup timestamps for WM_CHAR.
    if (event is KeyRepeatEvent) {
      _recordHardwareKeyDedup(event, mapped);
      return result;
    }

    if (event is KeyDownEvent) {
      _recordHardwareKeyDedup(event, mapped);
      _activeDownKeys.add(keyTuple);
      widget.bridge.sendKey(mapped.code, mapped.extended, true);
      return result;
    }
    if (event is KeyUpEvent) {
      widget.bridge.sendKey(mapped.code, mapped.extended, false);
      if (!_isModifierUsage(hidUsage)) {
        _keybarController.consumeLatchedModifiers();
      }
      return result;
    }
    return KeyEventResult.ignored;
  }

  bool _isModifierUsage(int usage) {
    final code = usage & 0xFFFF;
    return code >= 0x00E0 && code <= 0x00E7;
  }

  void _syncNoticeToast(YqSessionState session) {
    final readOnlyDesktop =
        session.phase == YqSessionPhase.connected &&
        session.desktopReadOnly &&
        !session.isHeadless;
    if (!readOnlyDesktop && _toastReadOnly) {
      _toastTimer?.cancel();
      _toastReadOnly = false;
      _toastMessage = null;
      _lastSeenNotice = '';
    }
    final notice = readOnlyDesktop && session.notice.isEmpty
        ? '当前会话仅允许观看，无法操作远端键鼠。'
        : session.notice;
    if (notice.isNotEmpty &&
        notice != _lastSeenNotice &&
        session.phase == YqSessionPhase.connected) {
      _lastSeenNotice = notice;
      final permissionNotice =
          readOnlyDesktop &&
          (notice.contains('辅助功能') ||
              notice.contains('仅观看') ||
              notice.contains('仅允许观看'));
      if (permissionNotice ||
          session.powerNotice != null ||
          notice.contains('远端接收目录') ||
          notice.contains('隐私屏') ||
          notice.contains('画质') ||
          notice.contains('虚拟') ||
          notice.contains('副屏') ||
          notice.contains('分辨率')) {
        final isWarning =
            permissionNotice ||
            notice.contains('未授权') ||
            notice.contains('已过期') ||
            notice.contains('未安装') ||
            notice.contains('不可用') ||
            notice.contains('无法') ||
            notice.contains('失败') ||
            notice.contains('不支持') ||
            notice.contains('回退');
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && _lastSeenNotice == notice) {
            _showToast(
              notice,
              isWarning: isWarning,
              readOnlyNotice: permissionNotice,
            );
          }
        });
      }
    } else if (notice.isEmpty) {
      _lastSeenNotice = '';
    }
  }

  Record _displayIdentity(YqSessionState session) => (
    widget.bridge,
    widget.bridge.state.connectionTrace?.attemptId,
    session.peerLabel,
  );

  void _clearDisplayRequest() {
    _displayTimeout?.cancel();
    _displayTimeout = null;
    _displayRequest = null;
    _displayOwner = null;
  }

  void _syncDisplayRequest(YqSessionState session) {
    final follow = _follow;
    if (follow != null) {
      _syncFollow(follow, session);
      return;
    }
    final request = _displayRequest;
    if (request == null) return;
    if (session.phase != YqSessionPhase.connected ||
        session.isHeadless ||
        session.desktopReadOnly ||
        !session.virtualDisplaySupported ||
        (!session.remoteVddReady &&
            request.target.mode != YqVirtualDisplayMode.off) ||
        _displayOwner != _displayIdentity(session) ||
        session.displayReport.seq < request.afterSeq) {
      _clearDisplayRequest();
      return;
    }
    final report = session.currentDisplayReport;
    final target = request.target;
    // Old peers have no request ID. Even a newer matching observation
    // must not signal success or advance the renderer's first-frame gate.
    if ((request.status != DisplayRequestStatus.waiting &&
            request.status != DisplayRequestStatus.awaitingFrame &&
            request.status != DisplayRequestStatus.frameTimedOut) ||
        report == null ||
        report.requestId != 0 ||
        report.seq <= request.afterSeq ||
        report.width <= 0 ||
        report.height <= 0 ||
        session.virtualDisplayMode != target.mode ||
        (target.mode != YqVirtualDisplayMode.off &&
            (report.width != target.width || report.height != target.height))) {
      return;
    }
    final ready = widget.bridge.hasDesktopFrame;
    if (!ready && request.status == DisplayRequestStatus.frameTimedOut) return;
    if (ready) {
      _displayTimeout?.cancel();
      _displayTimeout = null;
    }
    _displayRequest = (
      target: target,
      afterSeq: request.afterSeq,
      status: ready
          ? DisplayRequestStatus.observed
          : DisplayRequestStatus.awaitingFrame,
    );
  }

  bool get _canStartFollowing =>
      _foreground &&
      !_desktopPreview &&
      widget.bridge.hasDesktopFrame &&
      widget.bridge.followDisplayId != null &&
      (_displayRequest == null ||
          _displayRequest!.status == DisplayRequestStatus.observed);

  void _setFollowWindow(DisplayFollowMode fit) {
    if (fit == DisplayFollowMode.off) {
      setState(_stopFollowing);
      return;
    }
    if (!_canStartFollowing || _follow?.fit == fit) return;
    final session = widget.bridge.state.session;
    if (fit == DisplayFollowMode.text) {
      if (session.remoteDpiScale == null) return;
      if (_viewportTarget != null) _setViewportScale(1);
    }
    setState(() {
      _follow?.debounce?.cancel();
      _clearDisplayRequest();
      _follow = _WindowFollow(
        _displayIdentity(session),
        widget.bridge.followDisplayId!,
        session.virtualDisplayMode,
        session.displayReport.seq,
        fit,
      );
    });
  }

  void _stopFollowing([String? reason]) {
    if (_follow == null) return;
    _follow!.debounce?.cancel();
    _follow = null;
    _clearDisplayRequest();
    if (reason != null) {
      _lastSeenNotice = widget.bridge.state.session.notice;
      // Callers always invoke `_stopFollowing` inside `setState` or
      // `didUpdateWidget`; mutate toast fields inline to avoid re-entrant `setState`.
      _setToastFields('$reason。已停止跟随，请手动选择分辨率。', isWarning: true);
    }
  }

  void _observeCanvas(_WindowFollow follow, Size size, double dpr) {
    // Flutter already supplies logical pixels. Matching text size uses the
    // remote DPI instead of the local one, never both. Pointer mapping stays
    // relative to the actual video rectangle.
    final scale = follow.fit == DisplayFollowMode.text
        ? widget.bridge.state.session.remoteDpiScale
        : dpr;
    final next = _foreground && !size.isEmpty && size.isFinite && scale != null
        ? _windowResolution(size, scale)
        : null;
    if (next == follow.canvas) return;
    follow.canvas = next;
    follow.debounce?.cancel();
    follow.dirty = next != null;
    if (next != null) {
      follow.debounce = Timer(
        const Duration(milliseconds: 300),
        () => _sendFollow(follow),
      );
    }
  }

  void _sendFollow(_WindowFollow follow) {
    final bridge = widget.bridge;
    if (!mounted ||
        follow != _follow ||
        !_foreground ||
        !follow.dirty ||
        follow.requestId != null ||
        !bridge.hasDesktopFrame) {
      return;
    }
    final session = bridge.state.session;
    if (follow.owner != _displayIdentity(session) ||
        follow.mode != session.virtualDisplayMode ||
        follow.displayId != bridge.followDisplayId ||
        follow.reportSeq != session.displayReport.seq) {
      setState(() => _stopFollowing('无法确认当前虚拟屏'));
      return;
    }
    follow.dirty = false;
    final (width, height) = follow.canvas!;
    if ((width, height) == session.remoteDesktopSize) return;
    if (follow.fit == DisplayFollowMode.text) {
      final scale = session.remoteDpiScale;
      if (scale == null ||
          _windowResolution(_canvasSize, scale) != follow.canvas) {
        return;
      }
      follow.requestedScale = scale;
    }
    final refreshHz = session.targetFps > 0 ? session.targetFps : 60;
    if (_followSerial < session.displayReport.requestId) {
      _followSerial = session.displayReport.requestId;
    }
    final id = ++_followSerial;
    // A mock or a synchronous native refresh can notify during dispatch.
    setState(() {
      follow.requestId = id;
      _displayRequest = (
        target: (
          mode: follow.mode,
          width: width,
          height: height,
          refreshHz: refreshHz,
        ),
        afterSeq: follow.reportSeq,
        status: DisplayRequestStatus.waiting,
      );
      _displayTimeout = Timer(const Duration(seconds: 5), () {
        if (mounted && follow == _follow && follow.requestId == id) {
          setState(() => _stopFollowing('等待远端回报或新画面超时'));
        }
      });
    });
    final result = bridge.resizeVirtualDisplay(
      requestId: id,
      displayId: follow.displayId,
      width: width,
      height: height,
      refreshHz: refreshHz,
    );
    if (!result.ok && follow == _follow) {
      setState(
        () => _stopFollowing(result.message.isEmpty ? '请求未发送' : result.message),
      );
    }
  }

  void _syncFollow(_WindowFollow follow, YqSessionState session) {
    if (follow.owner != _displayIdentity(session) ||
        session.phase != YqSessionPhase.connected ||
        session.desktopReadOnly ||
        session.isHeadless) {
      _stopFollowing();
      return;
    }
    final report = session.displayReport;
    final changed = report.seq != follow.reportSeq;
    if (changed &&
        (report.seq < follow.reportSeq ||
            report.requestId != follow.requestId ||
            report.displayId != follow.displayId)) {
      _stopFollowing('无法关联远端回报');
      return;
    }
    if (changed && !report.accepted) {
      _stopFollowing('远端拒绝调整分辨率');
      return;
    }
    if (follow.displayId != widget.bridge.followDisplayId ||
        follow.mode != session.virtualDisplayMode) {
      _stopFollowing('当前虚拟屏已不可用');
      return;
    }
    if (changed) {
      final target = _displayRequest!.target;
      final ready = widget.bridge.hasDesktopFrame;
      _displayRequest = (
        target: target,
        afterSeq: follow.reportSeq,
        status: ready
            ? DisplayRequestStatus.observed
            : DisplayRequestStatus.awaitingFrame,
      );
      if (!ready) return;
      _displayTimeout?.cancel();
      _displayTimeout = null;
      follow.reportSeq = report.seq;
      follow.requestId = null;
      if (follow.fit == DisplayFollowMode.text) {
        final scale = session.remoteDpiScale;
        if (scale == null) {
          _stopFollowing('未能确认当前屏幕的系统缩放');
          return;
        }
        // Windows can change DPI when the virtual mode changes. Allow one
        // correction, but stop if two mode changes would chase each other.
        if (scale == follow.requestedScale) {
          follow.correctingCanvas = null;
        } else if (follow.correctingCanvas == _canvasSize) {
          _stopFollowing('远端系统缩放连续变化');
          return;
        } else {
          follow.correctingCanvas = _canvasSize;
        }
      }
      if ((report.width, report.height) == (target.width, target.height)) {
        follow.fallbacks = 0;
      } else if (++follow.fallbacks >= 2) {
        _stopFollowing('远端连续两次改用其他分辨率');
        return;
      }
    }
    // Leave the listener before dispatching the latest stable size. A resize
    // still being dragged keeps its original debounce deadline.
    if (follow.dirty &&
        follow.requestId == null &&
        follow.debounce?.isActive != true &&
        widget.bridge.hasDesktopFrame) {
      follow.debounce = Timer(Duration.zero, () => _sendFollow(follow));
    }
  }

  void _handleSelectVirtualDisplayMode(
    BuildContext context,
    YqVirtualDisplayMode mode, {
    (int, int)? resolution,
  }) {
    final session = widget.bridge.state.session;
    if (session.phase != YqSessionPhase.connected ||
        session.desktopReadOnly ||
        !session.virtualDisplaySupported) {
      return;
    }
    if (mode != YqVirtualDisplayMode.off && !session.remoteVddReady) {
      _showToast('被控端暂无可用虚拟屏，请在被控端设置中重新检测驱动。', isWarning: true);
      return;
    }
    if (_follow != null) setState(_stopFollowing);
    final (width, height) =
        resolution ??
        _windowResolution(_canvasSize, MediaQuery.devicePixelRatioOf(context));
    final refreshHz = session.targetFps > 0 ? session.targetFps : 60;
    final target = (
      mode: mode,
      width: width,
      height: height,
      refreshHz: refreshHz,
    );
    final pending = _displayRequest;
    if (pending != null &&
        (pending.status == DisplayRequestStatus.waiting ||
            pending.status == DisplayRequestStatus.awaitingFrame) &&
        (pending.target == target ||
            (mode == YqVirtualDisplayMode.off &&
                pending.target.mode == mode))) {
      return;
    }
    final owner = _displayIdentity(session);
    final res = widget.bridge.setVirtualDisplay(
      mode: mode,
      width: width,
      height: height,
      refreshHz: refreshHz,
    );
    if (!res.ok) {
      _showToast(
        res.message.isEmpty ? '远程分辨率请求失败' : res.message,
        isWarning: true,
      );
      return;
    }
    _displayTimeout?.cancel();
    final afterSeq = session.displayReport.seq;
    setState(() {
      _displayOwner = owner;
      _displayRequest = (
        target: target,
        afterSeq: afterSeq,
        status: DisplayRequestStatus.waiting,
      );
      _displayTimeout = Timer(const Duration(seconds: 5), () {
        if (!mounted) return;
        setState(() {
          _displayRequest = (
            target: target,
            afterSeq: afterSeq,
            status:
                _displayRequest?.status == DisplayRequestStatus.awaitingFrame
                ? DisplayRequestStatus.frameTimedOut
                : DisplayRequestStatus.timedOut,
          );
          _displayTimeout = null;
        });
      });
      _syncDisplayRequest(widget.bridge.state.session);
    });
    if (resolution != null) {
      _showToast('已请求 $width × $height，等待远端回报');
    } else if (mode == YqVirtualDisplayMode.off) {
      _showToast('已请求恢复原屏');
    }
  }

  void _syncRemoteCursorLockHint(YqSessionState session) {
    if (_mac || session.phase != YqSessionPhase.connected) {
      _lastRemoteCursorLocked = false;
      return;
    }
    final becameLocked = !_lastRemoteCursorLocked && session.remoteCursorLocked;
    _lastRemoteCursorLocked = session.remoteCursorLocked;
    if (becameLocked && !session.relativeMouse && !session.desktopReadOnly) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          _showToast(
            _desktopLifecycle
                ? '检测到远端 3D/游戏窗口捕获鼠标，可在控制中心开启游戏鼠标锁定'
                : '检测到远端 3D/游戏窗口捕获鼠标，可在悬浮球开启游戏鼠标锁定',
          );
        }
      });
    }
  }

  bool get _hasInputOverlay =>
      (_hudExpanded && _desktopLifecycle) || _hasWorkbenchOverlay;

  bool get _hasWorkbenchOverlay =>
      _desktopPreview ||
      _isMacroRecorderOpen ||
      _isPortForwardDrawerOpen ||
      _isTerminalDrawerOpen ||
      _isFileDrawerOpen ||
      _isKeymapOpen;

  Future<bool> _sendHudInput(String value, {required bool shortcut}) async {
    if (_mac) {
      // macOS revokes the input surface while a local panel has focus.
      // Wait for the panel to close and the canvas to acknowledge focus.
      final target = _pixelTarget(widget.bridge.state.session);
      await WidgetsBinding.instance.endOfFrame;
      if (!mounted) return false;
      await WidgetsBinding.instance.endOfFrame;
      if (!mounted ||
          target != _pixelTarget(widget.bridge.state.session) ||
          !_foreground ||
          _hasInputOverlay ||
          !_canvasFocusNode.hasFocus) {
        return false;
      }
    }
    return _sendInput(value, shortcut: shortcut);
  }

  bool _sendInput(String value, {required bool shortcut}) {
    final result = shortcut
        ? widget.bridge.sendShortcut(value)
        : widget.bridge.sendText(value);
    if (!result.ok) {
      _showToast(
        result.message.isNotEmpty ? result.message : '发送失败，请确认控制权限',
        isWarning: true,
      );
    }
    return result.ok;
  }

  void _restoreCanvasFocusIfIdle() {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _hudTextFocused || _hasInputOverlay) return;
      if (_sessionWindow &&
          (!_foreground || ModalRoute.isCurrentOf(context) == false)) {
        return;
      }
      final session = widget.bridge.state.session;
      if (session.phase != YqSessionPhase.connected || session.isHeadless) {
        return;
      }
      if (!_canvasFocusNode.hasFocus) {
        _canvasFocusNode.requestFocus();
      }
      _syncImeConnection();
    });
  }

  void _openDesktopPreview() {
    _cancelFileDrag(widget.bridge);
    _releaseAllRemoteInput();
    _releaseCursorLockIfActive();
    _detachImeConnection();
    _canvasFocusNode.unfocus();
    setState(() {
      _stopFollowing();
      _desktopPreview = true;
      widget.bridge.setControlSurfaceMounted(false);
      _hadControl = false;
      _hudExpanded = false;
      _hudTextFocused = false;
      _isGamepadOpen = false;
      _isKeymapOpen = false;
      _isKeybarOpen = false;
      _isFileDrawerOpen = false;
      _isTerminalDrawerOpen = false;
      _isPortForwardDrawerOpen = false;
    });
  }

  void _setWorkbenchDrawer(_WorkbenchDrawer? target) {
    if (target != _WorkbenchDrawer.files) _cancelFileDrag(widget.bridge);
    if (target != null) {
      _releaseAllRemoteInput();
      _releaseCursorLockIfActive();
    }
    setState(() {
      _desktopPreview = false;
      _syncControlSurface();
      _hadControl = widget.bridge.canControlDesktop;
      _isFileDrawerOpen = target == _WorkbenchDrawer.files;
      _isTerminalDrawerOpen = target == _WorkbenchDrawer.terminal;
      _isPortForwardDrawerOpen = target == _WorkbenchDrawer.portForward;
      if (target == null) {
        _hudTextFocused = false;
      }
    });
    if (target == null) {
      _restoreCanvasFocusIfIdle();
    }
  }

  void _toggleWorkbenchDrawer(_WorkbenchDrawer target) {
    final alreadyOpen = switch (target) {
      _WorkbenchDrawer.files => _isFileDrawerOpen,
      _WorkbenchDrawer.terminal => _isTerminalDrawerOpen,
      _WorkbenchDrawer.portForward => _isPortForwardDrawerOpen,
    };
    _setWorkbenchDrawer(alreadyOpen ? null : target);
  }

  void _toggleFileDrawer() => _toggleWorkbenchDrawer(_WorkbenchDrawer.files);

  void _toggleTerminalDrawer() =>
      _toggleWorkbenchDrawer(_WorkbenchDrawer.terminal);

  void _togglePortForwardDrawer() =>
      _toggleWorkbenchDrawer(_WorkbenchDrawer.portForward);

  void _toggleGamepadOverlay() {
    final nextOpen = !_isGamepadOpen;
    if (nextOpen && !widget.bridge.state.session.gamepadEnabled) {
      widget.bridge.setGamepadEnabled(true);
    }
    setState(() {
      _isGamepadOpen = nextOpen;
      if (nextOpen) {
        _isKeymapOpen = false;
      }
    });
    if (!nextOpen) {
      _restoreCanvasFocusIfIdle();
    }
  }

  void _toggleKeymapOverlay() {
    final nextOpen = !_isKeymapOpen;
    _releaseAllRemoteInput();
    if (nextOpen) {
      _releaseCursorLockIfActive();
    }
    setState(() {
      _isKeymapOpen = nextOpen;
      if (_isKeymapOpen) {
        _isGamepadOpen = false;
      } else {
        _hudTextFocused = false;
      }
    });
    if (!nextOpen) {
      _restoreCanvasFocusIfIdle();
    }
  }

  void _openMacroRecorder() {
    _releaseAllRemoteInput();
    _releaseCursorLockIfActive();
    setState(() {
      _isMacroRecorderOpen = true;
      _hudTextFocused = true;
    });
  }

  void _toggleVirtualKeybar() {
    setState(() {
      if (_isKeybarOpen) {
        _keybarController.releaseAllModifiers();
        _isKeybarOpen = false;
      } else {
        _isKeybarOpen = true;
      }
    });
  }

  void _handleToggleMacKeySwap(bool enabled, {bool showToast = true}) {
    // Release any held virtual modifiers BEFORE switching key swap so paired
    // KeyUp uses the previous mapping and leaves zero stuck keys on remote.
    _keybarController.releaseAllModifiers();
    widget.bridge.setMacKeySwap(enabled);
    if (showToast) {
      _showToast(enabled ? '已开启 Mac 键位映射 (Ctrl ↔ Cmd)' : '已恢复默认键位映射');
    }
  }

  void _handleTextInputFocusChanged(bool focused) {
    if (!mounted) return;
    if (focused) {
      _releaseAllRemoteInput();
      _releaseCursorLockIfActive();
    }
    void apply() {
      if (!mounted) return;
      if (_hudTextFocused != focused) {
        setState(() => _hudTextFocused = focused);
      }
      if (!focused) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && !_hudTextFocused && !_hasInputOverlay) {
            _canvasFocusNode.requestFocus();
          }
          _syncImeConnection();
        });
      } else {
        _syncImeConnection();
      }
    }

    if (SchedulerBinding.instance.schedulerPhase ==
        SchedulerPhase.persistentCallbacks) {
      WidgetsBinding.instance.addPostFrameCallback((_) => apply());
    } else {
      apply();
    }
  }

  Future<void> _openSessionWolModal() async {
    final state = widget.bridge.state;
    final session = state.session;
    final canRelay =
        session.phase == YqSessionPhase.connected && !session.readOnly;
    _releaseAllRemoteInput();
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqWolModalDialog(
        wolTargets: state.wolTargets,
        hasActiveSession: canRelay,
        initialViaActiveSession: canRelay,
        onWake:
            ({
              required String id,
              required String mac,
              required String broadcast,
              required bool viaActiveSession,
            }) => widget.bridge.wolWake(
              id: id,
              mac: mac,
              broadcast: broadcast,
              viaActiveSession: viaActiveSession,
            ),
      ),
    );
    if (!mounted || res == null) return;
    _showToast(
      res.message.isNotEmpty
          ? res.message
          : (res.ok ? '已发送 WOL 唤醒魔术包' : '发送 WOL 唤醒包失败'),
      isWarning: !res.ok,
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = widget.bridge.state;
    final session = state.session;
    final filesVisible = _isFileDrawerOpen || session.headlessFiles;
    final allowProgress =
        session.phase == YqSessionPhase.connected &&
        session.pinAlert == null &&
        state.prompt == null;
    final showClipboard =
        allowProgress &&
        session.clipboardSync.isVisible &&
        (filesVisible ||
            !TransferProgressWindow.handles(session.clipboardSync));
    final screen = Stack(
      fit: StackFit.expand,
      children: [
        _buildStream(context, showClipboard: showClipboard),
        Offstage(
          offstage: filesVisible || !allowProgress,
          child: TransferProgressWindow(
            bridge: widget.bridge,
            controlled: false,
          ),
        ),
      ],
    );
    if (!_sessionWindow) return screen;
    // Keep the view and native texture alive while the user works in the
    // devices window. Neither HUD actions nor the canvas may claim its keys.
    return ExcludeFocus(excluding: !_foreground, child: screen);
  }

  Widget _buildStream(BuildContext context, {required bool showClipboard}) {
    _syncMacCanvas();
    final bridge = widget.bridge;
    final session = bridge.state.session;
    final prompt = bridge.powerPrompt;
    if (prompt != null &&
        session.phase == YqSessionPhase.connected &&
        session.pinAlert == null &&
        bridge.state.prompt == null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted ||
            bridge != widget.bridge ||
            bridge.powerPrompt != prompt) {
          return;
        }
        bridge.clearPowerPrompt();
        unawaited(_confirmPower(prompt));
      });
    }
    final window = MediaQuery.sizeOf(context);
    final isNarrow = window.width < 760.0;
    final showBar =
        _desktopLifecycle &&
        !isNarrow &&
        window.height >= 440 &&
        !_desktopPreview &&
        !session.isHeadless &&
        !_isFullscreen &&
        !_isBorderless &&
        !session.relativeMouse &&
        session.isConnectedOrReconnecting;
    final mode = showBar ? 'bar' : 'session';
    if (defaultTargetPlatform == TargetPlatform.windows &&
        _windowMode != mode) {
      unawaited(_syncSessionWindow(mode));
    }
    if (session.phase == YqSessionPhase.error) {
      return SessionRepair(
        key: ValueKey(widget.bridge.state.connectionTrace?.attemptId),
        bridge: widget.bridge,
        onRepair: widget.onRepair,
      );
    }
    // Keep the native texture registered for the whole session, but only
    // mount one surface. The overview has no remote input layer.
    if (_desktopPreview &&
        session.phase == YqSessionPhase.connected &&
        session.pinAlert == null &&
        widget.bridge.state.prompt == null &&
        !session.isHeadless) {
      final preview = LiveDeviceOverview(
        session: session,
        textureId: _textureId,
        hasFrame: widget.bridge.hasDesktopFrame,
        onRetry: _canRetryVideo ? _retryVideo : null,
        onEnter: () => _setWorkbenchDrawer(null),
        onDisconnect: _confirmDisconnect,
        onRestart: bridge.powerSessionId.isEmpty
            ? null
            : () => _confirmPower((
                action: RemotePowerAction.restart,
                name: _desktopPeerTitle,
              )),
        onShutdown: bridge.powerSessionId.isEmpty
            ? null
            : () => _confirmPower((
                action: RemotePowerAction.shutdown,
                name: _desktopPeerTitle,
              )),
        onFiles: !session.readOnly && session.fileSupported
            ? () => _setWorkbenchDrawer(_WorkbenchDrawer.files)
            : null,
        onTerminal: !session.readOnly && session.terminalSupported
            ? () => _setWorkbenchDrawer(_WorkbenchDrawer.terminal)
            : null,
        onPortForward: !session.readOnly && session.portForwardSupported
            ? () => _setWorkbenchDrawer(_WorkbenchDrawer.portForward)
            : null,
      );
      return Stack(
        fit: StackFit.expand,
        children: [
          preview,
          if (showClipboard) _buildClipboardSyncCapsule(session),
        ],
      );
    }
    _syncNoticeToast(session);
    _syncRemoteCursorLockHint(session);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    // Keep the start of the video on a physical pixel at fractional DPI.
    final barHeight = showBar ? (48 * dpr).round() / dpr : 0.0;
    late final canvas = Size(window.width, window.height - barHeight);
    late final region = ViewportRegion(
      canvas,
      _layoutFor(context, canvas, session).rect,
    );
    late final showNavigator =
        _desktopLifecycle &&
        _foreground &&
        !_hasInputOverlay &&
        !session.relativeMouse &&
        !session.remoteCursorLocked &&
        widget.bridge.hasDesktopFrame &&
        region.overflow;
    final toggleSoftKeyboard = _supportsSoftKeyboard && _canForwardIme
        ? _toggleSoftKeyboard
        : null;

    if (session.headlessTerminal && session.isConnectedOrReconnecting) {
      return Scaffold(
        backgroundColor: YqTheme.uuDeepSurface,
        body: Stack(
          fit: StackFit.expand,
          children: [
            YqTerminalPanel(
              fullScreen: true,
              session: session,
              onOpenTerminal: widget.bridge.terminalOpen,
              onSendInput: widget.bridge.terminalInput,
              onClearTerminal: widget.bridge.terminalClear,
              onCloseDrawer: () {},
              onOpenWolModal: session.readOnly
                  ? null
                  : () => unawaited(_openSessionWolModal()),
              onSwitchToDesktop: _handleSwitchHeadlessToDesktop,
              onRequestDisconnect: _confirmDisconnect,
            ),
            if (session.phase == YqSessionPhase.reconnecting)
              _buildReconnectingOverlay(session),
            if (showClipboard) _buildClipboardSyncCapsule(session),
            ..._sessionNotices(session),
          ],
        ),
      );
    }

    if (session.headlessFiles && session.isConnectedOrReconnecting) {
      return Scaffold(
        backgroundColor: YqTheme.paletteOf(context).canvasBg,
        body: Stack(
          fit: StackFit.expand,
          children: [
            YqFileTransferDrawer(
              fullScreen: true,
              session: session,
              fileSessionIdentity: widget.bridge.fileSessionIdentity,
              onDragFile: _dragFile,
              onClose: () {},
              onPickAndSendFiles: () => unawaited(_pickAndSendFiles()),
              onOpenLocation: widget.bridge.fileOpenLocation,
              onBrowseLocal: widget.bridge.fileBrowseLocal,
              onBackLocal: widget.bridge.fileBackLocal,
              onBrowseRemote: widget.bridge.fileBrowseRemote,
              onBackRemote: widget.bridge.fileBackRemote,
              onMkdirRemote: widget.bridge.fileMkdirRemote,
              onSendFiles: (paths) => _submitFileTransfer(paths, pull: false),
              onPullFiles: (paths) => _submitFileTransfer(paths, pull: true),
              onCancelTransfer: widget.bridge.fileCancel,
              onPauseTransfer: widget.bridge.filePause,
              onResumeTransfer: widget.bridge.fileResume,
              onRetryTransfer: widget.bridge.fileRetry,
              onTextInputFocusChanged: _handleTextInputFocusChanged,
              onSwitchToDesktop: _handleSwitchHeadlessToDesktop,
              onRequestDisconnect: _confirmDisconnect,
            ),
            if (session.phase == YqSessionPhase.reconnecting)
              _buildReconnectingOverlay(session),
            if (showClipboard) _buildClipboardSyncCapsule(session),
            ..._sessionNotices(session),
          ],
        ),
      );
    }

    return Scaffold(
      backgroundColor: YqTheme.uuDeepSurface,
      body: Stack(
        fit: StackFit.expand,
        children: [
          if (!_desktopPreview)
            Padding(
              padding: EdgeInsets.only(top: barHeight),
              child: _buildVideoStage(session),
            ),
          if (!_desktopPreview && _canRetryVideo)
            Center(child: _buildVideoRetry(session)),
          if (_imeComposingText.isNotEmpty &&
              !session.desktopReadOnly &&
              session.phase == YqSessionPhase.connected)
            _buildImePreeditOverlay(canvas, barHeight),
          if (_isKeymapOpen &&
              !session.desktopReadOnly &&
              session.phase == YqSessionPhase.connected)
            YqKeymapOverlay(
              session: session,
              presets: widget.bridge.state.keymapPresets,
              activePresetId: widget.bridge.state.activeKeymapId,
              onSelectPreset: widget.bridge.keymapSelect,
              onSavePreset: widget.bridge.keymapSave,
              onDeletePreset: widget.bridge.keymapDelete,
              onKey: widget.bridge.sendKey,
              onMouseButton: widget.bridge.sendMouseButton,
              onReleaseAllInput: _releaseAllRemoteInput,
              onTextInputFocusChanged: _handleTextInputFocusChanged,
              onClose: () {
                setState(() {
                  _isKeymapOpen = false;
                  _hudTextFocused = false;
                });
                _restoreCanvasFocusIfIdle();
              },
            ),
          if (_isGamepadOpen &&
              !session.desktopReadOnly &&
              session.phase == YqSessionPhase.connected)
            YqGamepadOverlay(
              session: session,
              onToggleEnabled: (enabled) {
                final res = widget.bridge.setGamepadEnabled(enabled);
                if (!res.ok && res.message.isNotEmpty) {
                  _showToast(res.message, isWarning: true);
                }
              },
              onSendGamepad:
                  ({
                    int padIndex = 0,
                    int buttons = 0,
                    int leftTrigger = 0,
                    int rightTrigger = 0,
                    int thumbLx = 0,
                    int thumbLy = 0,
                    int thumbRx = 0,
                    int thumbRy = 0,
                  }) => widget.bridge.sendGamepad(
                    padIndex: padIndex,
                    buttons: buttons,
                    leftTrigger: leftTrigger,
                    rightTrigger: rightTrigger,
                    thumbLx: thumbLx,
                    thumbLy: thumbLy,
                    thumbRx: thumbRx,
                    thumbRy: thumbRy,
                  ),
              onClose: () {
                setState(() => _isGamepadOpen = false);
                _restoreCanvasFocusIfIdle();
              },
            ),
          if (session.phase == YqSessionPhase.connecting)
            YqConnectTransitionOverlay(
              session: session,
              onCancel: widget.bridge.disconnectSession,
              acceptsWindowKeys: _acceptsWindowKeys,
            ),
          if (session.phase == YqSessionPhase.reconnecting)
            _buildReconnectingOverlay(session),
          if (showClipboard) _buildClipboardSyncCapsule(session),
          if (isNarrow &&
              session.phase == YqSessionPhase.connected &&
              !_isKeybarOpen &&
              !_isGamepadOpen &&
              !_isFileDrawerOpen &&
              !_isTerminalDrawerOpen &&
              !_isPortForwardDrawerOpen) ...[
            if (!showClipboard)
              YqMobileSnugTopCapsule(
                session: session,
                onCycleDisplay: (step) => _cycleSnugDisplay(session, step),
                onToggleStreamMode: () => _toggleSnugStreamMode(session),
              ),
            YqMobileSnugThumbDock(
              session: session,
              viewportScale: _viewportScale,
              onToggleTouchMode: () => widget.bridge.setTouchMode(
                session.touchMode == YqTouchMode.pointer
                    ? YqTouchMode.direct
                    : YqTouchMode.pointer,
              ),
              onCycleZoom: _cycleMobileViewportZoom,
              onToggleSoftKeyboard: toggleSoftKeyboard,
              softKeyboardOpen: _softKeyboardOpen,
              onToggleVirtualKeybar: _toggleVirtualKeybar,
              onRightClick: () => _sendSnugRightClick(session),
            ),
          ],
          if ((_nativePixels || _viewportScale > 1.001) &&
              session.phase == YqSessionPhase.connected &&
              !session.relativeMouse &&
              !_desktopPreview &&
              !_isFileDrawerOpen &&
              !_isTerminalDrawerOpen &&
              !_isPortForwardDrawerOpen) ...[
            if (_mapOpen && showNavigator)
              Positioned(
                right: 14,
                bottom: 106,
                child: ViewportMinimap(
                  key: _minimapKey,
                  region: region,
                  onPan: (pan) => setState(() => _viewportPan = pan),
                  onStep: _panViewport,
                  onClose: _toggleMinimap,
                ),
              ),
            YqViewportZoomBar(
              scale: _viewportScale,
              nativePixels: _nativePixels,
              panHorizontal: region.horizontal,
              panVertical: region.vertical,
              toggleMinimap: showNavigator ? _toggleMinimap : null,
              minimapOpen: _mapOpen,
              onZoomOut: () => _stepViewportScale(-1),
              onZoomReset: () => _setViewportScale(1.0),
              onZoomIn: () => _stepViewportScale(1),
              onPanStep: _panViewport,
            ),
          ],
          ..._sessionNotices(session, topInset: barHeight),
          if (session.isConnectedOrReconnecting)
            IgnorePointer(
              key: const Key('stream_hud_ignore_pointer'),
              ignoring: session.relativeMouse,
              child: YqStreamHud(
                key: const Key('stream_hud'),
                session:
                    _desktopLifecycle &&
                        session.frameSeq > 0 &&
                        !widget.bridge.hasDesktopFrame
                    ? session.copyWith(frameSeq: 0)
                    : session,
                displayRequest: _displayRequest,
                followWindow: _follow?.fit ?? DisplayFollowMode.off,
                onFollowWindow: _follow != null || _canStartFollowing
                    ? _setFollowWindow
                    : null,
                desktopBarHeight: barHeight,
                peerTitle: showBar ? _desktopPeerTitle : session.peerLabel,
                onShowHome: widget.onShowHome,
                onWindowAction: _windowBarReady
                    ? widget.bridge.videoTexture.sessionWindowAction
                    : null,
                attemptId: widget.bridge.state.connectionTrace?.attemptId,
                onInputFeedback:
                    _foreground &&
                        !_hasWorkbenchOverlay &&
                        !session.desktopReadOnly &&
                        session.pinAlert == null &&
                        widget.bridge.state.prompt == null &&
                        widget.bridge.hasDesktopFrame &&
                        ModalRoute.isCurrentOf(context) != false
                    ? widget.bridge.setInputFeedback
                    : null,
                onDesktopPreview: session.phase == YqSessionPhase.connected
                    ? _openDesktopPreview
                    : null,
                onExpansionChanged: (value) {
                  setState(() {
                    _hudExpanded = value;
                    if (value) _mapOpen = false;
                  });
                  if (_desktopLifecycle) {
                    if (value) {
                      _releaseAllRemoteInput();
                      _syncImeConnection();
                    } else {
                      _restoreCanvasFocusIfIdle();
                    }
                  }
                },
                isFullscreen: _isFullscreen,
                isBorderless: _isBorderless,
                viewportScale: _viewportScale,
                dropTarget: _dropTarget,
                isFileDrawerOpen: _isFileDrawerOpen,
                isTerminalDrawerOpen: _isTerminalDrawerOpen,
                isKeybarOpen: _isKeybarOpen,
                // On phones the dock (or open shortcut strip) already has it.
                onToggleSoftKeyboard: isNarrow ? null : toggleSoftKeyboard,
                softKeyboardOpen: _softKeyboardOpen,
                isGamepadOpen: _isGamepadOpen,
                isKeymapOpen: _isKeymapOpen,
                isPortForwardDrawerOpen: _isPortForwardDrawerOpen,
                activePortForwardCount: widget.bridge.state.portForwards
                    .where((r) => r.enabled)
                    .length,
                onSelectDisplay: _selectDisplay,
                onSessionShortcut: (event) =>
                    _handleSessionShortcut(event, fromMenu: true),
                onNextDisplay: () =>
                    _cycleSnugDisplay(widget.bridge.state.session, 1),
                onSelectQualityTier: (tier) {
                  final res = widget.bridge.setQualityTier(tier);
                  if (!res.ok && res.message.isNotEmpty) {
                    _showToast(res.message, isWarning: true);
                  }
                },
                onSelectColorMode: (mode) {
                  final res = widget.bridge.setColorMode(mode);
                  if (!res.ok && res.message.isNotEmpty) {
                    _showToast(res.message, isWarning: true);
                  } else {
                    _showToast(
                      mode == YqColorMode.yuv444
                          ? '已开启 4:4:4 真彩无损文字模式'
                          : '已切换为 4:2:0 均衡模式',
                    );
                  }
                },
                onSelectTargetFps: (fps) {
                  final res = widget.bridge.setTargetFps(fps);
                  if (!res.ok && res.message.isNotEmpty) {
                    _showToast(res.message, isWarning: true);
                  } else {
                    _showToast('目标刷新率已切换至 $fps Hz');
                  }
                },
                onSelectVirtualDisplayMode: (mode) =>
                    _handleSelectVirtualDisplayMode(context, mode),
                onSelectResolution: (w, h) {
                  final current = widget.bridge.state.session;
                  _handleSelectVirtualDisplayMode(
                    context,
                    current.virtualDisplayMode == YqVirtualDisplayMode.extend
                        ? YqVirtualDisplayMode.extend
                        : YqVirtualDisplayMode.match,
                    resolution: (w, h),
                  );
                },
                onTogglePrivacyMode: (enabled) {
                  final res = widget.bridge.setPrivacyMode(enabled);
                  if (!res.ok && res.message.isNotEmpty) {
                    _showToast(res.message, isWarning: true);
                  }
                },
                onToggleFileDrawer: _toggleFileDrawer,
                onTriggerGnbHotUpgrade: () {
                  final res = widget.bridge.triggerGnbHotUpgrade();
                  if (res.message.isNotEmpty) {
                    _showToast(res.message, isWarning: !res.ok);
                  }
                },
                onToggleTerminalDrawer: _toggleTerminalDrawer,
                onToggleTouchMode: (mode) {
                  widget.bridge.setTouchMode(mode);
                  _showToast(
                    mode == YqTouchMode.pointer
                        ? '已切换为指针模式（虚拟触控板）'
                        : '已切换为触屏直点模式（双指捏合缩放）',
                  );
                },
                onToggleVirtualKeybar: _toggleVirtualKeybar,
                onEnableChineseIme:
                    defaultTargetPlatform == TargetPlatform.windows
                    ? _enableChineseIme
                    : null,
                onToggleMacKeySwap: (enabled) =>
                    _handleToggleMacKeySwap(enabled, showToast: true),
                onToggleGamepadOverlay: _toggleGamepadOverlay,
                onToggleKeymapOverlay: _toggleKeymapOverlay,
                onOpenMacroRecorder: _openMacroRecorder,
                onTogglePortForwardDrawer: _togglePortForwardDrawer,
                onOpenWolModal: session.readOnly
                    ? null
                    : () => unawaited(_openSessionWolModal()),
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
                onSendShortcut: (combo) => _sendHudInput(combo, shortcut: true),
                onSendText: (text) => _sendHudInput(text, shortcut: false),
                onToggleFullscreen: _toggleFullscreen,
                onToggleBorderless: _mac ? null : _toggleBorderless,
                onSelectViewportScale: _setViewportScale,
                nativePixels: _nativePixels,
                onSelectNativePixels:
                    _sharpText(session) &&
                        session.phase == YqSessionPhase.connected &&
                        session.width > 0 &&
                        session.height > 0
                    ? () => _setViewportScale(1, nativePixels: true)
                    : null,
                onSelectDropTarget: (target) {
                  setState(() => _dropTarget = target);
                  _showToast('拖入落点已切换为：${target.description}');
                },
                onRequestDisconnect: _confirmDisconnect,
                onTextInputFocusChanged: _handleTextInputFocusChanged,
              ),
            ),
          if (_isKeybarOpen &&
              !session.desktopReadOnly &&
              session.phase == YqSessionPhase.connected)
            YqVirtualKeybar(
              controller: _keybarController,
              macKeySwap: session.macKeySwap,
              enabled:
                  !session.desktopReadOnly &&
                  session.phase == YqSessionPhase.connected,
              onKey: widget.bridge.sendKey,
              onToggleMacKeySwap: (enabled) =>
                  _handleToggleMacKeySwap(enabled, showToast: false),
              onToggleSoftKeyboard: toggleSoftKeyboard,
              softKeyboardOpen: _softKeyboardOpen,
              onClose: () => setState(() => _isKeybarOpen = false),
            ),
          _buildAnimatedWorkbenchDrawer(context, session),
          if (_isMacroRecorderOpen && session.isConnectedOrReconnecting)
            ColoredBox(
              color: Colors.black45,
              child: YqMacroRecorderDialog(
                session: session,
                macros: widget.bridge.state.shortcutMacros,
                onSaveMacro: widget.bridge.macroSave,
                onDeleteMacro: widget.bridge.macroDelete,
                onReplayMacro: (id) {
                  final res = widget.bridge.macroReplay(id);
                  _showToast(
                    res.message.isNotEmpty
                        ? res.message
                        : (res.ok ? '已执行快捷键宏' : '执行快捷键宏失败'),
                    isWarning: !res.ok,
                  );
                },
                onReleaseAll: _releaseAllRemoteInput,
                onTextInputFocusChanged: _handleTextInputFocusChanged,
                onClose: () {
                  setState(() {
                    _isMacroRecorderOpen = false;
                    _hudTextFocused = false;
                  });
                  _restoreCanvasFocusIfIdle();
                },
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildAnimatedWorkbenchDrawer(
    BuildContext context,
    YqSessionState session,
  ) {
    final disableAnimations =
        MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    final isDesktopDrawer = MediaQuery.sizeOf(context).width >= 600.0;

    Widget activeDrawer = const SizedBox.shrink(
      key: ValueKey<String>('workbench_drawer_none'),
    );

    if (session.isConnectedOrReconnecting) {
      if (_isFileDrawerOpen) {
        activeDrawer = KeyedSubtree(
          key: const ValueKey<String>('workbench_drawer_files'),
          child: YqFileTransferDrawer(
            key: const Key('file_transfer_drawer'),
            session: session,
            fileSessionIdentity: widget.bridge.fileSessionIdentity,
            onDragFile: _dragFile,
            onClose: () {
              _cancelFileDrag(widget.bridge);
              setState(() {
                _isFileDrawerOpen = false;
                _hudTextFocused = false;
              });
              _restoreCanvasFocusIfIdle();
            },
            onPickAndSendFiles: () => unawaited(_pickAndSendFiles()),
            onOpenLocation: widget.bridge.fileOpenLocation,
            onBrowseLocal: widget.bridge.fileBrowseLocal,
            onBackLocal: widget.bridge.fileBackLocal,
            onBrowseRemote: widget.bridge.fileBrowseRemote,
            onBackRemote: widget.bridge.fileBackRemote,
            onMkdirRemote: widget.bridge.fileMkdirRemote,
            onSendFiles: (paths) => _submitFileTransfer(paths, pull: false),
            onPullFiles: (paths) => _submitFileTransfer(paths, pull: true),
            onCancelTransfer: widget.bridge.fileCancel,
            onPauseTransfer: widget.bridge.filePause,
            onResumeTransfer: widget.bridge.fileResume,
            onRetryTransfer: widget.bridge.fileRetry,
            onTextInputFocusChanged: _handleTextInputFocusChanged,
          ),
        );
      } else if (_isTerminalDrawerOpen) {
        activeDrawer = KeyedSubtree(
          key: const ValueKey<String>('workbench_drawer_terminal'),
          child: YqTerminalPanel(
            fullScreen: false,
            session: session,
            onOpenTerminal: widget.bridge.terminalOpen,
            onSendInput: widget.bridge.terminalInput,
            onClearTerminal: widget.bridge.terminalClear,
            onCloseDrawer: () {
              setState(() {
                _isTerminalDrawerOpen = false;
                _hudTextFocused = false;
              });
              _restoreCanvasFocusIfIdle();
            },
            onCloseTerminalProcess: widget.bridge.terminalClose,
            onTextInputFocusChanged: _handleTextInputFocusChanged,
          ),
        );
      } else if (_isPortForwardDrawerOpen) {
        activeDrawer = KeyedSubtree(
          key: const ValueKey<String>('workbench_drawer_port_forward'),
          child: YqPortForwardDrawer(
            session: session,
            rules: widget.bridge.state.portForwards,
            onAddRule: widget.bridge.portForwardAdd,
            onToggleRule: widget.bridge.portForwardToggle,
            onRemoveRule: widget.bridge.portForwardRemove,
            onTextInputFocusChanged: _handleTextInputFocusChanged,
            onClose: () {
              setState(() {
                _isPortForwardDrawerOpen = false;
                _hudTextFocused = false;
              });
              _restoreCanvasFocusIfIdle();
            },
          ),
        );
      }
    }

    if (disableAnimations) {
      return activeDrawer;
    }

    final beginOffset = isDesktopDrawer
        ? const Offset(0.10, 0.0)
        : const Offset(0.0, 0.10);

    return AnimatedSwitcher(
      duration: const Duration(milliseconds: 240),
      reverseDuration: const Duration(milliseconds: 180),
      switchInCurve: Curves.easeOutCubic,
      switchOutCurve: Curves.easeInCubic,
      layoutBuilder: (currentChild, previousChildren) {
        return Stack(
          fit: StackFit.expand,
          children: [...previousChildren, ?currentChild],
        );
      },
      transitionBuilder: (child, animation) {
        if (child.key == const ValueKey<String>('workbench_drawer_none')) {
          return child;
        }
        final isExiting = animation.status == AnimationStatus.reverse;
        return IgnorePointer(
          ignoring: isExiting,
          child: ExcludeFocus(
            excluding: isExiting,
            child: FadeTransition(
              opacity: animation,
              child: SlideTransition(
                position: Tween<Offset>(
                  begin: beginOffset,
                  end: Offset.zero,
                ).animate(animation),
                child: child,
              ),
            ),
          ),
        );
      },
      child: activeDrawer,
    );
  }

  List<Widget> _sessionNotices(YqSessionState session, {double topInset = 0}) =>
      [
        if (session.phase == YqSessionPhase.connected)
          _RouteNotice(
            key: ObjectKey(widget.bridge),
            route: session.activeRoute,
            firstFrame: session.isHeadless
                ? null
                : widget.bridge.state.connectionTrace?.firstFrameSubmitted,
            aboveToast: _toastMessage != null && !_toastReadOnly,
            shownInHud: _hudExpanded,
          ),
        if (_toastMessage != null) _buildToastBanner(topInset),
      ];

  Widget _buildToastBanner(double topInset) {
    final p = YqTheme.paletteOf(context);
    final bottomInset = MediaQuery.sizeOf(context).width < 600.0 ? 64.0 : 24.0;
    return Align(
      alignment: _toastReadOnly ? Alignment.topCenter : Alignment.bottomCenter,
      child: Padding(
        padding: EdgeInsets.only(
          top: _toastReadOnly
              ? MediaQuery.paddingOf(context).top + topInset + 16
              : 0,
          bottom: _toastReadOnly ? 0 : bottomInset,
          left: 16,
          right: 16,
        ),
        child: Material(
          key: const Key('stream_toast_banner'),
          color: p.cardBg,
          surfaceTintColor: Colors.transparent,
          shadowColor: p.cardShadow,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
            side: BorderSide(color: _toastIsWarning ? p.warnBorder : p.border),
          ),
          elevation: 6,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  _toastIsWarning
                      ? Icons.warning_amber_rounded
                      : Icons.check_circle_outline_rounded,
                  size: 17,
                  color: _toastIsWarning ? p.warnFg : p.okFg,
                ),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    _toastMessage ?? '',
                    style: TextStyle(
                      color: p.textPrimary,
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
                      foregroundColor: p.infoFg,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      minimumSize: Size.zero,
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () {
                      _toastMessage = null;
                      _setWorkbenchDrawer(_WorkbenchDrawer.files);
                    },
                    child: const Text('查看进度'),
                  ),
                ],
                const SizedBox(width: 4),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => setState(() => _toastMessage = null),
                  child: Padding(
                    padding: const EdgeInsets.all(2),
                    child: Icon(
                      Icons.close_rounded,
                      size: 15,
                      color: p.textSecondary,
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

  Widget _buildClipboardSyncCapsule(YqSessionState session) {
    final sync = session.clipboardSync;
    final isError = sync.isError;
    final isReady = sync.isReady;
    final isVirtualReady = sync.isVirtualReady;
    final isConfirm = sync.isConfirm;
    final isSyncing = sync.isSyncing;

    final p = YqTheme.paletteOf(context);
    final (borderColor, accentColor) = isError
        ? (p.errorBorder, p.errorFg)
        : isConfirm
        ? (p.warnBorder, p.warnFg)
        : isVirtualReady || isReady
        ? (p.okBorder, p.okFg)
        : (p.infoBorder, p.infoFg);

    final headline = _clipboardSyncHeadline(sync);
    final subline = _clipboardSyncSubline(sync);
    final showOpenLoc =
        isReady &&
        sync.direction == 'remote_to_local' &&
        sync.primaryPath.trim().isNotEmpty;
    final showResumablePull =
        sync.canPullResumable && (isVirtualReady || isConfirm || isError);
    final confirmLabel = sync.direction == 'remote_to_local'
        ? '拉取到本地剪贴板'
        : '同步到远端剪贴板';
    final hasTopWorkbenchOrHud =
        (!session.headlessTerminal || session.headlessFiles) &&
        session.isConnectedOrReconnecting;

    return SafeArea(
      bottom: false,
      child: Align(
        alignment: Alignment.topCenter,
        child: Padding(
          padding: EdgeInsets.only(
            top: hasTopWorkbenchOrHud ? 58 : 12,
            left: 12,
            right: 12,
          ),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 560),
            child: LayoutBuilder(
              builder: (context, constraints) {
                final isCompact = constraints.maxWidth < 430.0;
                final leading = _buildClipboardSyncLeading(
                  sync: sync,
                  accentColor: accentColor,
                );
                final dismissBtn =
                    (isConfirm || isVirtualReady || isReady || isError)
                    ? InkWell(
                        key: const Key('clipboard_sync_dismiss_btn'),
                        borderRadius: BorderRadius.circular(8),
                        onTap: () => widget.bridge.clipboardDismiss(),
                        child: Padding(
                          padding: const EdgeInsets.all(4),
                          child: Icon(
                            Icons.close_rounded,
                            size: 16,
                            color: isError ? p.errorFg : p.textSecondary,
                          ),
                        ),
                      )
                    : null;

                final confirmBtn = isConfirm
                    ? FilledButton.tonal(
                        key: const Key('clipboard_sync_confirm_btn'),
                        style: FilledButton.styleFrom(
                          backgroundColor: YqTheme.actionFill,
                          foregroundColor: Colors.white,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 11,
                            vertical: 6,
                          ),
                          minimumSize: const Size(0, 30),
                          visualDensity: VisualDensity.standard,
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(7),
                          ),
                        ),
                        onPressed: () => widget.bridge.clipboardConfirmSync(),
                        child: Text(
                          confirmLabel,
                          style: const TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      )
                    : null;

                final cancelBtn = isSyncing
                    ? TextButton(
                        key: const Key('clipboard_sync_cancel_btn'),
                        style: TextButton.styleFrom(
                          foregroundColor: p.textPrimary,
                          backgroundColor: p.cardSubtleBg,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 5,
                          ),
                          minimumSize: const Size(0, 30),
                          visualDensity: VisualDensity.standard,
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(7),
                          ),
                        ),
                        onPressed: () => widget.bridge.clipboardCancelSync(),
                        child: const Text(
                          '取消',
                          style: TextStyle(
                            fontSize: 11.5,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      )
                    : null;

                final resumablePullBtn = showResumablePull
                    ? FilledButton.tonalIcon(
                        key: const Key('clipboard_sync_resumable_pull_btn'),
                        style: FilledButton.styleFrom(
                          backgroundColor: p.infoBg,
                          foregroundColor: p.infoFg,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 5,
                          ),
                          minimumSize: const Size(0, 30),
                          visualDensity: VisualDensity.standard,
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(7),
                          ),
                        ),
                        onPressed: () => widget.bridge.clipboardPullResumable(),
                        icon: const Icon(Icons.downloading_rounded, size: 14),
                        label: const Text(
                          '断点续传拉取',
                          style: TextStyle(
                            fontSize: 11.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      )
                    : null;

                final openLocBtn = showOpenLoc
                    ? TextButton.icon(
                        key: const Key('clipboard_sync_open_loc_btn'),
                        style: TextButton.styleFrom(
                          foregroundColor: p.okFg,
                          backgroundColor: p.okBg,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 5,
                          ),
                          minimumSize: const Size(0, 30),
                          visualDensity: VisualDensity.standard,
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(7),
                          ),
                        ),
                        onPressed: () =>
                            widget.bridge.fileOpenLocation(sync.primaryPath),
                        icon: const Icon(Icons.folder_open_rounded, size: 14),
                        label: const Text(
                          '打开位置',
                          style: TextStyle(
                            fontSize: 11.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      )
                    : null;

                final textColumn = Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      headline,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: isError ? p.errorFg : p.textPrimary,
                        fontSize: 12.5,
                        fontWeight: FontWeight.w600,
                        height: 1.3,
                      ),
                    ),
                    if (subline.isNotEmpty) ...[
                      const SizedBox(height: 2),
                      Text(
                        subline,
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: YqTheme.monoStyle(
                          color: p.textSecondary,
                          fontSize: 11.5,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                    ],
                  ],
                );

                final secondaryActions = <Widget>[
                  ?resumablePullBtn,
                  ?confirmBtn,
                  ?openLocBtn,
                ];
                final showInlineSecondary =
                    !isCompact && secondaryActions.length == 1;
                final showWrappedSecondary =
                    secondaryActions.isNotEmpty && !showInlineSecondary;

                return Material(
                  key: const Key('clipboard_sync_capsule'),
                  color: p.cardBg,
                  surfaceTintColor: Colors.transparent,
                  shadowColor: p.cardShadow,
                  elevation: 6,
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(10),
                    side: BorderSide(color: borderColor),
                  ),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 13,
                      vertical: 9,
                    ),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            leading,
                            const SizedBox(width: 10),
                            Expanded(child: textColumn),
                            if (showInlineSecondary) ...[
                              const SizedBox(width: 8),
                              secondaryActions.first,
                            ],
                            if (cancelBtn != null) ...[
                              const SizedBox(width: 8),
                              cancelBtn,
                            ],
                            if (dismissBtn != null) ...[
                              const SizedBox(width: 4),
                              dismissBtn,
                            ],
                          ],
                        ),
                        if (showWrappedSecondary) ...[
                          const SizedBox(height: 8),
                          Wrap(
                            alignment: WrapAlignment.end,
                            spacing: 8,
                            runSpacing: 6,
                            children: secondaryActions,
                          ),
                        ],
                        if (isSyncing) ...[
                          const SizedBox(height: 7),
                          ClipRRect(
                            borderRadius: BorderRadius.circular(999),
                            child: LinearProgressIndicator(
                              key: const Key('clipboard_sync_progress_bar'),
                              value: sync.progress.clamp(0.0, 1.0),
                              minHeight: 3.5,
                              backgroundColor: p.cardHoverBg,
                              valueColor: AlwaysStoppedAnimation<Color>(
                                accentColor,
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                );
              },
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildClipboardSyncLeading({
    required YqClipboardSyncState sync,
    required Color accentColor,
  }) {
    if (sync.isSyncing) {
      final ringValue = sync.progress <= 0.0
          ? 0.06
          : sync.progress.clamp(0.06, 1.0);
      return SizedBox(
        width: 24,
        height: 24,
        child: Stack(
          alignment: Alignment.center,
          children: [
            CircularProgressIndicator(
              value: ringValue,
              strokeWidth: 2.2,
              backgroundColor: accentColor.withAlpha(36),
              valueColor: AlwaysStoppedAnimation<Color>(accentColor),
            ),
            Icon(
              sync.kind == 'image' ? Icons.image_outlined : Icons.sync_rounded,
              size: 12.5,
              color: accentColor,
            ),
          ],
        ),
      );
    }

    final iconData = sync.isError
        ? Icons.error_outline_rounded
        : sync.isReady
        ? Icons.check_circle_rounded
        : Icons.content_paste_go_rounded;

    return Container(
      width: 26,
      height: 26,
      decoration: BoxDecoration(
        color: accentColor.withValues(alpha: 0.16),
        shape: BoxShape.circle,
      ),
      child: Icon(iconData, size: 15.5, color: accentColor),
    );
  }

  String _clipboardSyncHeadline(YqClipboardSyncState sync) {
    final raw = sync.message.trim();
    if (sync.isConfirm) {
      if (raw.isNotEmpty) return raw;
      final count = sync.fileCount > 0 ? sync.fileCount : 1;
      final sizeLabel = _formatClipboardBytes(sync.totalBytes);
      return sync.direction == 'remote_to_local'
          ? '远端复制了 $count 个大文件（$sizeLabel），确认后拉取'
          : '本机复制了 $count 个大文件（$sizeLabel），确认后同步';
    }
    if (sync.isVirtualReady) {
      final count = sync.fileCount;
      final sizeSuffix = sync.totalBytes > 0
          ? ' · ${_formatClipboardBytes(sync.totalBytes)}'
          : '';
      if (sync.direction == 'local_to_remote') {
        return count > 0 ? '本机文件已挂入远端剪贴板（$count 项$sizeSuffix）' : '本机文件已挂入远端剪贴板';
      }
      return count > 0 ? '远端文件已挂入剪贴板（$count 项$sizeSuffix）' : '远端文件已挂入剪贴板';
    }
    if (sync.isSyncing) {
      if (raw.isNotEmpty) return raw;
      if (sync.kind == 'image') {
        return sync.direction == 'remote_to_local'
            ? '正在拉取远端截图到本地剪贴板...'
            : '正在同步本地截图到远端剪贴板...';
      }
      final count = sync.fileCount > 0 ? ' ${sync.fileCount} 个' : '';
      return sync.direction == 'remote_to_local'
          ? '正在拉取$count文件到本地剪贴板...'
          : '正在同步$count文件到远端剪贴板...';
    }
    if (sync.isReady) {
      if (raw.isEmpty) {
        if (sync.kind == 'image') {
          return sync.direction == 'remote_to_local'
              ? '远端截图已同步，可直接按 Ctrl+V 粘贴'
              : '截图已同步到远端，可在远端直接 Ctrl+V 粘贴';
        }
        return sync.direction == 'remote_to_local'
            ? '文件已同步到本地剪贴板，可直接 Ctrl+V 粘贴'
            : '文件已同步到远端剪贴板，可在远端直接 Ctrl+V 粘贴';
      }
      if (raw.toUpperCase().contains('CTRL+V')) {
        return raw;
      }
      return sync.direction == 'remote_to_local'
          ? '$raw（可直接 Ctrl+V 粘贴）'
          : '$raw（可在远端直接 Ctrl+V 粘贴）';
    }
    if (sync.isError) {
      return raw.isNotEmpty ? raw : '剪贴板文件同步失败';
    }
    return raw;
  }

  String _clipboardSyncSubline(YqClipboardSyncState sync) {
    if (sync.isConfirm) {
      final parts = <String>[];
      if (sync.fileCount > 0) {
        parts.add('${sync.fileCount} 个文件');
      }
      if (sync.totalBytes > 0) {
        parts.add('共 ${_formatClipboardBytes(sync.totalBytes)}');
      }
      if (parts.isEmpty) return '';
      final summary = parts.join(' · ');
      if (sync.message.contains(_formatClipboardBytes(sync.totalBytes))) {
        return '';
      }
      return summary;
    }
    if (sync.isVirtualReady) {
      final raw = sync.message.trim();
      if (raw.isNotEmpty) {
        return raw;
      }
      if (sync.truncated) {
        return '条目超过 2,048 项上限，建议使用「断点续传拉取」完整同步';
      }
      if (sync.canPullResumable) {
        return sync.direction == 'local_to_remote'
            ? '在远端按 Ctrl+V 即可按需流式粘贴，零预占远端空间'
            : '按 Ctrl+V 流式粘贴，或点击「断点续传拉取」稳定续传大文件';
      }
      return sync.direction == 'local_to_remote'
          ? '在远端按 Ctrl+V 即可按需流式粘贴，零预占远端空间'
          : '按 Ctrl+V 即可按需流式粘贴，零预占本地空间';
    }
    if (sync.isError && sync.truncated) {
      if (sync.fileCount > 0) {
        final sizeSuffix = sync.totalBytes > 0
            ? ' · ${_formatClipboardBytes(sync.totalBytes)}'
            : '';
        return '共 ${sync.fileCount} 项$sizeSuffix · 支持目录级断点续传拉取';
      }
      return '条目超过 2,048 项上限 · 支持目录级断点续传拉取';
    }
    if (sync.isSyncing) {
      final pct = '${(sync.progress * 100).round()}%';
      if (sync.fileCount > 0 && sync.totalBytes > 0) {
        return '${sync.doneCount}/${sync.fileCount} 个文件 · '
            '${_formatClipboardBytes(sync.transferredBytes)} / '
            '${_formatClipboardBytes(sync.totalBytes)} ($pct)';
      }
      if (sync.totalBytes > 0) {
        return '${_formatClipboardBytes(sync.transferredBytes)} / '
            '${_formatClipboardBytes(sync.totalBytes)} ($pct)';
      }
      if (sync.fileCount > 0) {
        return '${sync.doneCount}/${sync.fileCount} 个文件 ($pct)';
      }
    }
    return '';
  }

  static String _formatClipboardBytes(int bytes) => formatYqBytes(bytes);

  bool get _canRetryVideo =>
      widget.bridge.state.session.phase == YqSessionPhase.connected &&
      (_textureFailures >= 3 ||
          (_textureId != null &&
              !widget.bridge.hasDesktopFrame &&
              (_mac || defaultTargetPlatform == TargetPlatform.windows)));

  Widget _buildVideoRetry(YqSessionState session) {
    return ColoredBox(
      // Keep the underlying texture drawable for the first macOS receipt.
      color: _mac ? Colors.black54 : YqTheme.uuDeepSurface,
      child: Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              session.notice.startsWith('画面恢复失败') ||
                      session.notice.startsWith('切屏') ||
                      session.notice.startsWith('分辨率请求未送达')
                  ? session.notice
                  : _textureId == null
                  ? '当前无法显示桌面画面'
                  : widget.bridge.awaitingDisplay
                  ? '正在切换显示，等待新画面…'
                  : widget.bridge.desktopVisibility.restoring
                  ? '正在恢复桌面，等待新画面…'
                  : '正在等待桌面首帧…',
              textAlign: TextAlign.center,
              style: const TextStyle(color: Colors.white70),
            ),
            const SizedBox(height: 12),
            OutlinedButton(
              key: const Key('retry_desktop_video'),
              onPressed: _retryVideo,
              child: const Text('重试画面'),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildVideoStage(YqSessionState session) {
    // Texture receives frames natively. Statistics and transfer progress need
    // not reconstruct the focus, pointer and texture subtree on each tick.
    final inputs = (
      widget.bridge,
      _foreground ? _follow : null,
      _follow?.fit == DisplayFollowMode.text ? session.remoteDpiScale : null,
      widget.bridge.nativeRawMouseActive,
      widget.bridge.canControlDesktop,
      _textureId,
      _nativePixels,
      _sharpText(session),
      _viewportScale,
      _viewportPan,
      session.width,
      session.height,
      session.peerLabel,
      session.phase,
      session.touchMode,
      session.desktopReadOnly,
      session.relativeMouse,
      session.cursorShape,
    );
    if (_stageInputs == inputs) return _videoStage!;
    _stageInputs = inputs;
    return _videoStage = LayoutBuilder(
      builder: (context, constraints) {
        // Keep responding to window resizes without retaining an old snapshot.
        final session = widget.bridge.state.session;
        final canvasSize = Size(constraints.maxWidth, constraints.maxHeight);
        if (_follow != null) {
          _observeCanvas(
            _follow!,
            canvasSize,
            MediaQuery.devicePixelRatioOf(context),
          );
        }
        final layout = _layoutFor(context, canvasSize, session);
        final videoRect = layout.rect;
        if (_isImeComposing) {
          WidgetsBinding.instance.addPostFrameCallback(
            (_) => _updateImeGeometry(),
          );
        }
        final surface =
            _textureId != null &&
                session.width > 0 &&
                session.height > 0 &&
                (!_mac || session.phase == YqSessionPhase.connected)
            ? Texture(textureId: _textureId!, filterQuality: layout.filter)
            : _buildFallbackSurface(session);

        return Focus(
          focusNode: _canvasFocusNode,
          autofocus: true,
          onFocusChange: (hasFocus) {
            if (!hasFocus) {
              _releaseAllRemoteInput();
            }
          },
          onKeyEvent: _handleKeyEvent,
          child: YqTouchTrackpadLayer(
            key: const Key('touch_trackpad_layer'),
            touchMode: session.touchMode,
            readOnly: session.desktopReadOnly,
            connected: widget.bridge.canControlDesktop,
            relativeMouse: session.relativeMouse,
            cursorShape: session.cursorShape,
            nativeRawMouseActive: widget.bridge.nativeRawMouseActive,
            videoRect: videoRect,
            canvasSize: canvasSize,
            onRequestCanvasFocus: () {
              // The monitor alone leaves the canvas exposed. Keep keyboard
              // focus in the panel until the user clicks the remote desktop.
              if (_desktopLifecycle && _hudExpanded) {
                setState(() => _hudExpanded = false);
              }
              if (!_canvasFocusNode.hasFocus) {
                _canvasFocusNode.requestFocus();
              }
            },
            onMouseMove: widget.bridge.sendMouseMove,
            onMouseRel: widget.bridge.sendMouseRel,
            onMouseButton: _sendCanvasButton,
            onWheel: widget.bridge.sendWheel,
            onReleaseAll: widget.bridge.releaseAllInput,
            onLocalPointerUpdate: (pos) => _lastPointerLocalPos = pos,
            localDragActive: () => _minimapKey.currentState?.dragging ?? false,
            child: ClipRect(
              child: Stack(
                clipBehavior: Clip.hardEdge,
                children: [
                  Positioned.fromRect(rect: videoRect, child: surface),
                ],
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
        color: YqTheme.uuDeepSurface,
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.desktop_windows_rounded,
              size: 46,
              color: YqTheme.primaryHover,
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
              _mac
                  ? (_textureId == null ? '正在注册桌面纹理…' : '正在等待桌面首帧…')
                  : _textureId == null
                  ? '等待 DXGI 硬件纹理就绪（当前为离线/软件占位画布）'
                  : '已挂载零拷贝 DXGI 纹理 #$_textureId，等待首帧渲染...',
              style: TextStyle(
                color: YqPalette.dark.textSecondary,
                fontSize: 12.5,
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildImePreeditOverlay(Size size, double barHeight) {
    final p = YqTheme.paletteOf(context);
    final maxLeft = (size.width - 220.0).clamp(12.0, 99999.0);
    final maxTop = (size.height - 56.0).clamp(12.0, 99999.0);
    final point = _imeLocalPoint(size);
    final left = (point.dx + 8.0).clamp(12.0, maxLeft);
    final top = (point.dy - 36.0).clamp(12.0, maxTop);

    return Positioned(
      left: left,
      top: top + barHeight,
      child: IgnorePointer(
        child: Container(
          key: const Key('stream_ime_preedit_pill'),
          constraints: const BoxConstraints(maxWidth: 260),
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            color: p.cardBg,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: p.infoBorder),
            boxShadow: [
              BoxShadow(
                color: p.cardShadow,
                blurRadius: 12,
                offset: const Offset(0, 4),
              ),
            ],
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                decoration: BoxDecoration(
                  color: p.infoBg,
                  borderRadius: BorderRadius.circular(4),
                ),
                child: Text(
                  '拼',
                  style: TextStyle(
                    color: p.infoFg,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Flexible(
                child: Text(
                  _imeComposingText,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                    decoration: TextDecoration.underline,
                    decorationColor: p.infoFg,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildReconnectingOverlay(YqSessionState session) {
    final p = YqTheme.paletteOf(context);
    final routeColor = session.activeRoute.badgeColorFor(p);
    return Align(
      alignment: Alignment.bottomCenter,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 0, 12, 24),
        child: Container(
          key: const Key('reconnecting_banner'),
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 11),
          decoration: BoxDecoration(
            color: p.cardBg,
            borderRadius: BorderRadius.circular(10),
            border: Border.all(color: p.warnBorder),
            boxShadow: [BoxShadow(color: p.cardShadow, blurRadius: 16)],
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              SizedBox(
                width: 16,
                height: 16,
                child: CircularProgressIndicator(
                  strokeWidth: 2,
                  color: p.warnFg,
                ),
              ),
              const SizedBox(width: 10),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: routeColor.withAlpha(14),
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: routeColor.withAlpha(80)),
                ),
                child: Text(
                  session.resolvedLinkLabel,
                  style: TextStyle(
                    color: routeColor,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              const SizedBox(width: 10),
              Flexible(
                child: Text(
                  session.notice.isNotEmpty
                      ? session.notice
                      : '网络波动，正在自动重连远端桌面...',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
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

/// Lives for one connected interval, including transitions between the
/// desktop, terminal and file views. Reconnecting starts a new interval.
class _RouteNotice extends StatefulWidget {
  const _RouteNotice({
    super.key,
    required this.route,
    required this.firstFrame,
    required this.aboveToast,
    required this.shownInHud,
  });

  final YqSessionRoute route;
  final bool? firstFrame;
  final bool aboveToast;
  final bool shownInHud;

  @override
  State<_RouteNotice> createState() => _RouteNoticeState();
}

class _RouteNoticeState extends State<_RouteNotice> {
  YqSessionRoute? _announced;
  String? _message;
  Timer? _settle;
  Timer? _hide;

  @override
  void initState() {
    super.initState();
    _syncRoute();
  }

  @override
  void didUpdateWidget(_RouteNotice oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.shownInHud) _message = null;
    if (oldWidget.route != widget.route) _syncRoute();
  }

  void _syncRoute() {
    _settle?.cancel();
    if (widget.route == YqSessionRoute.unknown || widget.route == _announced) {
      return;
    }
    if (_announced == null) {
      _announce();
    } else {
      // A path can oscillate briefly while QUIC changes interfaces.
      _settle = Timer(
        const Duration(milliseconds: 400),
        () => setState(_announce),
      );
    }
  }

  void _announce() {
    final label = widget.route.connectionLabel;
    _message = _announced == null ? '已连接 · $label' : '已切换至 $label';
    _announced = widget.route;
    _hide?.cancel();
    if (widget.shownInHud) {
      _message = null;
      return;
    }
    _hide = Timer(
      const Duration(seconds: 3),
      () => setState(() => _message = null),
    );
  }

  @override
  void dispose() {
    _settle?.cancel();
    _hide?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (_message == null || widget.route != _announced) {
      return const SizedBox.shrink();
    }
    final p = YqTheme.paletteOf(context);
    final narrow = MediaQuery.sizeOf(context).width < 760;
    return IgnorePointer(
      key: const Key('session_route_notice'),
      child: SafeArea(
        top: false,
        child: Align(
          alignment: Alignment.bottomCenter,
          child: Padding(
            padding: EdgeInsets.fromLTRB(
              12,
              0,
              12,
              (narrow ? 68.0 : 24.0) + (widget.aboveToast ? 64 : 0),
            ),
            child: Material(
              color: p.cardBg,
              surfaceTintColor: Colors.transparent,
              shadowColor: p.cardShadow,
              elevation: 6,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(10),
                side: BorderSide(color: p.border),
              ),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 9,
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(
                      Icons.check_circle_rounded,
                      size: 16,
                      color: widget.route.badgeColorFor(p),
                    ),
                    const SizedBox(width: 8),
                    Flexible(
                      child: Semantics(
                        liveRegion: true,
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Text(
                              _message!,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 13,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                            if (widget.firstFrame != null)
                              Text(
                                widget.firstFrame! ? '首帧已提交' : '等待首帧确认',
                                key: const Key('session_frame_status'),
                                style: TextStyle(
                                  color: p.textSecondary,
                                  fontSize: 12,
                                ),
                              ),
                          ],
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
