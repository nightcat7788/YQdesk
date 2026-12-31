part of 'yq_ffi_bridge.dart';

/// A temporary stop belongs to one live desktop, never to the peer name
/// alone. File/terminal workbenches and explicit user choices take precedence.
class YqDesktopVisibility {
  YqDesktopVisibility._(this._bridge)
    : _attempt = _bridge.state.connectionTrace?.attemptId;

  final YqFfiBridge _bridge;
  String? _attempt;
  Timer? _grace;
  bool _visible = true;
  bool _pickerOpen = false;
  bool _userPaused = false;
  bool _userMuted = false;
  bool _paused = false;
  bool _restoreAudio = false;
  int? _beforePause;

  bool get waitingForFrame => _beforePause != null;
  bool get restoring => !_paused && waitingForFrame;

  void _observe(YqSessionState previous, YqSessionState next) {
    final attempt = _bridge.state.connectionTrace?.attemptId;
    final live =
        next.phase == YqSessionPhase.connected ||
        next.phase == YqSessionPhase.reconnecting;
    if (!live ||
        previous.peerLabel != next.peerLabel ||
        next.headlessTerminal ||
        next.headlessFiles ||
        _attempt != attempt) {
      _attempt = attempt;
      cancelPending();
      _paused = _restoreAudio = _userPaused = _userMuted = false;
      _beforePause = null;
      return;
    }
    if (next.phase == YqSessionPhase.reconnecting) {
      cancelPending();
      return;
    }
    if (_visible && _paused && previous.phase == YqSessionPhase.reconnecting) {
      // The native reconnect retains the pause on this attempt. Dispatch
      // outside the current snapshot notification, after the session exists.
      scheduleMicrotask(() {
        if (_visible && _paused) visible();
      });
    }
    // A fast hide/show can skip the zero snapshot. Both desktop receivers
    // issue monotonically increasing receipts across receiver rebuilds.
    if (restoring &&
        next.frameSeq > _beforePause! &&
        next.width > 0 &&
        next.height > 0) {
      _beforePause = null;
    }
  }

  void cancelPending() {
    _grace?.cancel();
    _grace = null;
  }

  bool get _canPause =>
      !_bridge._disposed &&
      !_userPaused &&
      !_pickerOpen &&
      _bridge.hasDesktopFrame &&
      _bridge.state.prompt == null &&
      _bridge.state.session.pinAlert == null;

  void hidden() {
    _visible = false;
    if (_grace != null || !_canPause) return;
    _grace = Timer(const Duration(milliseconds: 500), () {
      _grace = null;
      if (!_canPause) return;
      final session = _bridge.state.session;
      _beforePause = session.frameSeq;
      _paused = true;
      final result = _bridge.dispatch({
        'op': 'set_video_paused',
        'paused': true,
      });
      if (!result.ok) {
        _paused = false;
        _beforePause = null;
        return;
      }
      // An inline dispatch can replace the session or revoke ownership.
      if (_paused &&
          defaultTargetPlatform == TargetPlatform.windows &&
          !_userMuted &&
          session.audioOn) {
        final muted = _bridge.dispatch({'op': 'set_audio', 'enabled': false});
        _restoreAudio = _paused && muted.ok;
      }
    });
  }

  void visible() {
    _visible = true;
    cancelPending();
    if (!_paused ||
        _bridge._disposed ||
        _bridge.state.session.phase != YqSessionPhase.connected) {
      return;
    }
    // Leave the frame gate closed until a new frame, even if queuing the
    // resume fails. The user can retry without reconnecting the session.
    _paused = false;
    _bridge.dispatch({'op': 'set_video_paused', 'paused': false});
    if (_restoreAudio) {
      _restoreAudio = false;
      _bridge.dispatch({'op': 'set_audio', 'enabled': true});
    }
  }

  void _videoChoice(bool paused) {
    cancelPending();
    _userPaused = paused;
    _paused = false;
    _restoreAudio = false;
    if (paused) _beforePause = null;
  }

  void _audioChoice(bool enabled) {
    _userMuted = !enabled;
    _restoreAudio = false;
  }
}
