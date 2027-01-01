import 'dart:async';

import 'package:flutter/foundation.dart' show listEquals;
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// A non-modal overlay. Only the card intercepts pointer input.
class TransferProgressWindow extends StatelessWidget {
  const TransferProgressWindow({
    super.key,
    required this.bridge,
    required this.controlled,
  });

  final YqFfiBridge bridge;
  final bool controlled;

  static bool handles(YqClipboardSyncState sync) =>
      sync.kind == 'files' &&
      !sync.canPullResumable &&
      (sync.isSyncing || sync.isReady || sync.isError);

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: bridge,
    builder: (_, _) {
      final state = bridge.state;
      if (controlled
          ? !state.beingControlled
          : state.session.phase != YqSessionPhase.connected) {
        return const SizedBox.shrink();
      }
      return _Progress(
        key: ValueKey((
          bridge,
          controlled,
          controlled
              ? state.controlledSession?.startedAtMs
              : state.connectionTrace?.attemptId,
        )),
        bridge: bridge,
        controlled: controlled,
        files: controlled
            ? state.controlledTransfers
            : state.session.fileSupported
            ? state.session.fileTransfer.transfers
            : const [],
        clipboard: controlled
            ? const YqClipboardSyncState()
            : state.session.clipboardSync,
      );
    },
  );
}

class _Progress extends StatefulWidget {
  const _Progress({
    super.key,
    required this.bridge,
    required this.controlled,
    required this.files,
    required this.clipboard,
  });

  final YqFfiBridge bridge;
  final bool controlled;
  final List<YqTransferItem> files;
  final YqClipboardSyncState clipboard;

  @override
  State<_Progress> createState() => _ProgressState();
}

class _ProgressState extends State<_Progress> {
  bool _collapsed = false;
  YqTransferItem? _clipboard;
  Set<String> _clipboardFiles = const {};
  List<YqTransferItem> _rows = const [];
  int _activeCount = 0;
  Timer? _dismiss;
  Timer? _sample;
  int _speed = 0;

  Map<String, int> _sampleBytes() => {
    for (final item in _rows) item.id: item.doneBytes,
  };

  @override
  void initState() {
    super.initState();
    _observe(null);
  }

  @override
  void didUpdateWidget(_Progress oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.clipboard != oldWidget.clipboard ||
        !listEquals(widget.files, oldWidget.files)) {
      _observe(oldWidget);
    }
  }

  @override
  void dispose() {
    _dismiss?.cancel();
    _sample?.cancel();
    super.dispose();
  }

  void _observe(_Progress? old) {
    final sync = widget.clipboard;
    final previous = {
      for (final item in old?.files ?? const <YqTransferItem>[]) item.id: item,
    };
    // A batch and its engine rows can arrive in separate snapshots. Suppress
    // only known members, including lagging rows immediately after cancel.
    _clipboardFiles = {
      ...sync.transferIds,
      for (final item in widget.files)
        if (_clipboardFiles.contains(item.id) &&
            (!item.isActive || previous[item.id]?.isActive != false))
          item.id,
    };
    final files = [
      for (final item in widget.files)
        if (!_clipboardFiles.contains(item.id)) item,
    ];
    // A tiny file can finish between two UI snapshots. Historical results
    // already present when a window opens don't belong to this batch.
    final added =
        old != null &&
        files.any(
          (item) =>
              !previous.containsKey(item.id) ||
              item.isActive && !previous[item.id]!.isActive,
        );
    final clipboardChanged =
        sync.batchId != old?.clipboard.batchId ||
        sync.phase != old?.clipboard.phase ||
        sync.direction != old?.clipboard.direction ||
        sync.kind != old?.clipboard.kind ||
        sync.canPullResumable != old?.clipboard.canPullResumable;
    final showClipboard =
        TransferProgressWindow.handles(sync) &&
        (sync.isSyncing || clipboardChanged || _clipboard != null && !added);
    final newBatch =
        _activeCount == 0 && (added || showClipboard && clipboardChanged);
    if (newBatch) _collapsed = false;
    final visible = {
      if (!newBatch)
        for (final row in _rows) row.id,
    };
    _clipboard = showClipboard ? _clipboardRow(sync) : null;
    _rows = [
      ?_clipboard,
      for (final item in files)
        if (item.isActive ||
            visible.contains(item.id) ||
            (old != null && !previous.containsKey(item.id)))
          item,
    ];
    _activeCount = _rows.where((item) => item.isActive).length;
    final moving = _rows.any(
      (item) => item.state == YqTransferState.transferring,
    );
    if (!moving || newBatch) {
      _sample?.cancel();
      _sample = null;
      _speed = 0;
    }
    if (moving && _sample == null) {
      // Sampling independently of snapshots clears the last rate on a stall.
      var bytes = _sampleBytes();
      var tick = 0;
      _sample = Timer.periodic(const Duration(seconds: 1), (timer) {
        // History may be pruned and resumed transfers can already have bytes.
        // Count only observed progress on the same task.
        var delta = 0;
        for (final item in _rows) {
          final prior = bytes[item.id];
          if (prior != null && item.doneBytes > prior) {
            delta += item.doneBytes - prior;
          }
        }
        final rate = delta ~/ (timer.tick - tick);
        bytes = _sampleBytes();
        tick = timer.tick;
        if (rate != _speed) setState(() => _speed = rate);
      });
    }
    final complete =
        _rows.isNotEmpty &&
        _rows.every((item) => item.state == YqTransferState.done);
    if (newBatch || !complete) {
      _dismiss?.cancel();
      _dismiss = null;
    }
    if (_activeCount == 0) _collapsed = false;
    if (complete) {
      _dismiss ??= Timer(const Duration(seconds: 6), _hide);
    }
  }

  YqTransferItem _clipboardRow(YqClipboardSyncState sync) {
    final receive = sync.isRemoteToLocal;
    final direction = receive
        ? YqTransferDirection.recv
        : YqTransferDirection.send;
    final path = sync.primaryPath.trim();
    final id = 'clipboard-${sync.batchId}';
    final prior = _clipboard?.id == id ? _clipboard?.name : null;
    final file = sync.fileCount == 1
        ? widget.files
              .where((item) => sync.transferIds.contains(item.id))
              .singleOrNull
        : null;
    final name = sync.fileCount == 1
        ? (path.isEmpty
              ? file?.name ?? prior
              : path.split(RegExp(r'[/\\]')).last)
        : null;
    return YqTransferItem(
      id: id,
      name: name == null || name.isEmpty ? '剪贴板文件' : name,
      direction: direction,
      state: sync.isError
          ? YqTransferState.failed
          : sync.isReady
          ? YqTransferState.done
          : YqTransferState.transferring,
      progress: sync.progress,
      size: sync.totalBytes,
      doneBytes: sync.transferredBytes,
      localPath: path,
      canOpenFolder: sync.isReady && receive && path.isNotEmpty,
      canCancel: sync.isSyncing,
      error: sync.isError ? sync.message : '',
    );
  }

  void _hide() {
    _dismiss?.cancel();
    _dismiss = null;
    setState(() {
      _rows = const [];
      _clipboard = null;
    });
  }

  void _perform(YqCommandResult result) {
    if (!result.ok && mounted) {
      ScaffoldMessenger.maybeOf(context)
          ?.showSnackBar(SnackBar(content: Text(result.message)));
    }
  }

  @override
  Widget build(BuildContext context) {
    if (_rows.isEmpty) return const SizedBox.shrink();
    final p = YqTheme.paletteOf(context);
    final active = _activeCount;
    final title = _collapsed && _rows.length == 1
        ? '${_rows.first.displayStateLabel} · ${(_rows.first.progress * 100).floor()}%'
        : active > 0
        ? '文件传输${_rows.length > 1 ? ' · $active 项进行中' : ''}'
        : _rows.any((item) => item.state == YqTransferState.failed)
        ? '文件传输未完成'
        : '文件传输完成';
    final speed = _speed > 0 ? ' · ${formatYqBytes(_speed)}/s' : '';
    return SafeArea(
      minimum: const EdgeInsets.all(12),
      child: Align(
        alignment: Alignment.bottomRight,
        child: Focus(
          canRequestFocus: false,
          descendantsAreFocusable: false,
          child: Container(
            key: const Key('transfer_progress_window'),
            width: _collapsed ? 246 : 374,
            constraints: BoxConstraints(
              maxHeight: MediaQuery.sizeOf(context).height * .46,
            ),
            decoration: BoxDecoration(
              color: p.cardBg,
              borderRadius: BorderRadius.circular(14),
              border: Border.all(color: p.border),
              boxShadow: [
                BoxShadow(
                  color: p.cardShadow,
                  blurRadius: 24,
                  offset: const Offset(0, 5),
                ),
              ],
            ),
            child: Material(
              key: _clipboard != null
                  ? const Key('clipboard_sync_capsule')
                  : null,
              color: p.cardBg,
              borderRadius: BorderRadius.circular(13),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Padding(
                    padding: const EdgeInsets.only(left: 14, right: 4),
                    child: Row(
                      children: [
                        Icon(
                          Icons.swap_vert_rounded,
                          size: 20,
                          color: YqTheme.primary,
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            '$title$speed',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: p.textPrimary,
                              fontWeight: FontWeight.w600,
                              fontSize: 14,
                            ),
                          ),
                        ),
                        if (active > 0)
                          IconButton(
                            key: const Key('transfer_progress_toggle'),
                            tooltip: _collapsed ? '展开进度' : '收起进度',
                            onPressed: () =>
                                setState(() => _collapsed = !_collapsed),
                            icon: Icon(
                              _collapsed
                                  ? Icons.expand_less
                                  : Icons.expand_more,
                              size: 20,
                            ),
                          )
                        else
                          IconButton(
                            key: Key(
                              _clipboard != null
                                  ? 'clipboard_sync_dismiss_btn'
                                  : 'transfer_progress_close',
                            ),
                            tooltip: '关闭进度',
                            onPressed: () {
                              if (_clipboard != null) {
                                _perform(widget.bridge.clipboardDismiss());
                              }
                              _hide();
                            },
                            icon: const Icon(Icons.close_rounded, size: 18),
                          ),
                      ],
                    ),
                  ),
                  if (!_collapsed)
                    Flexible(
                      child: ListView.builder(
                        shrinkWrap: true,
                        primary: false,
                        padding: EdgeInsets.zero,
                        itemCount: _rows.length,
                        itemBuilder: (_, index) => _row(_rows[index], p),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _row(YqTransferItem item, YqPalette p) {
    final bridge = widget.bridge;
    final sync = widget.clipboard;
    final clipboard = identical(item, _clipboard);
    final done = item.state == YqTransferState.done;
    final color = switch (item.state) {
      YqTransferState.done => p.okFg,
      YqTransferState.failed => p.errorFg,
      YqTransferState.paused => p.warnFg,
      _ => YqTheme.primary,
    };
    final receive = item.direction == YqTransferDirection.recv;
    final ratio = done ? 1.0 : item.progress.clamp(0.0, 1.0);
    final count = clipboard && sync.fileCount > 0
        ? '${sync.doneCount}/${sync.fileCount} 个文件 · '
        : '';
    final size = item.size > 0
        ? '${formatYqBytes(done ? item.size : item.doneBytes)} / ${formatYqBytes(item.size)}'
        : formatYqBytes(item.doneBytes);
    String note = item.error;
    if (clipboard && done) {
      note = sync.message.trim();
      if (!note.toUpperCase().contains('CTRL+V')) {
        note =
            '${note.isEmpty ? '文件已同步' : note}，可在${receive ? '本地' : '远端'}按 Ctrl+V 粘贴';
      }
    }
    return Padding(
      key: ValueKey(item.id),
      padding: const EdgeInsets.fromLTRB(15, 0, 15, 13),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Divider(height: 1, color: p.border),
          Row(
            children: [
              Icon(
                receive ? Icons.south_west_rounded : Icons.north_east_rounded,
                color: color,
                size: 16,
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  '${receive ? '接收' : '发送'} · ${item.name}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              if (!widget.controlled && item.canCancel && item.isActive)
                IconButton(
                  key: Key(
                    clipboard
                        ? 'clipboard_sync_cancel_btn'
                        : 'progress_cancel_${item.id}',
                  ),
                  tooltip: '取消传输',
                  icon: const Icon(Icons.cancel_outlined, size: 18),
                  onPressed: () => _perform(
                    clipboard
                        ? bridge.clipboardCancelSync()
                        : bridge.fileCancel(item.id),
                  ),
                )
              else if (!widget.controlled &&
                  done &&
                  item.canOpenFolder &&
                  item.localPath.trim().isNotEmpty)
                IconButton(
                  key: Key(
                    clipboard
                        ? 'clipboard_sync_open_loc_btn'
                        : 'progress_open_${item.id}',
                  ),
                  tooltip: '打开位置',
                  icon: const Icon(Icons.folder_open_rounded, size: 18),
                  onPressed: () =>
                      _perform(bridge.fileOpenLocation(item.localPath)),
                )
              else
                const SizedBox(height: 40),
            ],
          ),
          LinearProgressIndicator(
            key: Key(
              clipboard
                  ? 'clipboard_sync_progress_bar'
                  : 'progress_bar_${item.id}',
            ),
            value: ratio,
            minHeight: 5,
            color: color,
            backgroundColor: p.cardSubtleBg,
            borderRadius: BorderRadius.circular(6),
          ),
          const SizedBox(height: 8),
          Text(
            '${item.displayStateLabel} · ${(ratio * 100).floor()}% · $count$size',
            style: TextStyle(fontSize: 12, color: p.textSecondary),
          ),
          if (note.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 5),
              child: Text(
                note,
                maxLines: 3,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 12,
                  color: item.error.isNotEmpty ? p.errorFg : p.textSecondary,
                ),
              ),
            ),
        ],
      ),
    );
  }
}
