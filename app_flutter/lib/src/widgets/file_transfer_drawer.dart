import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// Responsive bidirectional file manager & transfer queue component reused across
/// BOTH modes:
/// - `fullScreen: false`: 460px right-hand drawer on desktop (`>= 600px`) and
///   bottom sheet on narrow viewports (`< 600px`).
/// - `fullScreen: true`: standalone headless background file workbench
///   (`session.headlessFiles`) with side-by-side dual panes on wide viewports
///   (`>= 820px`) and compact single-pane tabs on narrow viewports (`< 820px`).
class YqFileTransferDrawer extends StatefulWidget {
  const YqFileTransferDrawer({
    super.key,
    this.fullScreen = false,
    required this.session,
    required this.onClose,
    required this.onPickAndSendFiles,
    required this.onOpenLocation,
    required this.onBrowseLocal,
    required this.onBackLocal,
    required this.onBrowseRemote,
    required this.onBackRemote,
    required this.onMkdirRemote,
    required this.onSendFiles,
    required this.onPullFiles,
    required this.onCancelTransfer,
    required this.onTextInputFocusChanged,
    this.onSwitchToDesktop,
    this.onRequestDisconnect,
  });

  final bool fullScreen;
  final YqSessionState session;
  final VoidCallback onClose;
  final VoidCallback onPickAndSendFiles;
  final ValueChanged<String> onOpenLocation;
  final ValueChanged<String> onBrowseLocal;
  final VoidCallback onBackLocal;
  final ValueChanged<String> onBrowseRemote;
  final VoidCallback onBackRemote;
  final ValueChanged<String> onMkdirRemote;
  final ValueChanged<List<String>> onSendFiles;
  final ValueChanged<List<String>> onPullFiles;
  final ValueChanged<String> onCancelTransfer;
  final ValueChanged<bool> onTextInputFocusChanged;
  final VoidCallback? onSwitchToDesktop;
  final VoidCallback? onRequestDisconnect;

  @override
  State<YqFileTransferDrawer> createState() => _YqFileTransferDrawerState();
}

class _YqFileTransferDrawerState extends State<YqFileTransferDrawer> {
  bool _isRemoteTab = false;
  bool _showMkdirBar = false;
  final TextEditingController _mkdirController = TextEditingController();
  final FocusNode _mkdirFocusNode = FocusNode(debugLabel: 'FileDrawerMkdir');

  bool get _canTransfer =>
      widget.session.fileSupported && !widget.session.readOnly;

  @override
  void initState() {
    super.initState();
    _mkdirFocusNode.addListener(_onMkdirFocusChanged);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final ft = widget.session.fileTransfer;
      if (widget.fullScreen) {
        widget.onBrowseLocal('');
        if (_canTransfer && !ft.remoteLoading) {
          widget.onBrowseRemote('');
        }
      } else if (ft.localPath.isEmpty &&
          ft.localEntries.isEmpty &&
          ft.localError.isEmpty) {
        widget.onBrowseLocal('');
      }
    });
  }

  @override
  void didUpdateWidget(covariant YqFileTransferDrawer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.fullScreen) {
      final becameFullScreen = !oldWidget.fullScreen;
      final becameTransferable =
          !(oldWidget.session.fileSupported && !oldWidget.session.readOnly) &&
          _canTransfer;
      if (becameFullScreen || becameTransferable) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted) return;
          if (becameFullScreen) {
            widget.onBrowseLocal('');
          }
          if (_canTransfer && !widget.session.fileTransfer.remoteLoading) {
            widget.onBrowseRemote('');
          }
        });
      }
    }
  }

  void _onMkdirFocusChanged() {
    widget.onTextInputFocusChanged(_mkdirFocusNode.hasFocus);
  }

  @override
  void dispose() {
    _mkdirFocusNode.removeListener(_onMkdirFocusChanged);
    _mkdirFocusNode.dispose();
    _mkdirController.dispose();
    super.dispose();
  }

  void _switchTab(bool remote) {
    if (_isRemoteTab == remote) return;
    setState(() {
      _isRemoteTab = remote;
      if (!remote) {
        _showMkdirBar = false;
        _mkdirFocusNode.unfocus();
      }
    });
    if (remote) {
      final ft = widget.session.fileTransfer;
      if (ft.remotePath.isEmpty &&
          ft.remoteEntries.isEmpty &&
          ft.remoteError.isEmpty &&
          !ft.remoteLoading &&
          _canTransfer) {
        widget.onBrowseRemote('');
      }
    }
  }

  void _submitMkdir() {
    final name = _mkdirController.text.trim();
    if (name.isEmpty) return;
    widget.onMkdirRemote(name);
    _mkdirController.clear();
    setState(() => _showMkdirBar = false);
    _mkdirFocusNode.unfocus();
  }

  void _refreshCurrentDir() {
    final ft = widget.session.fileTransfer;
    if (_isRemoteTab) {
      widget.onBrowseRemote(ft.remotePath);
    } else {
      widget.onBrowseLocal(ft.localPath);
    }
  }

  @override
  Widget build(BuildContext context) {
    final ft = widget.session.fileTransfer;
    if (widget.fullScreen) {
      return _buildFullScreenWorkbench(context, ft);
    }

    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;

    final panel = Material(
      color: const Color(0xF60B1222),
      elevation: 18,
      borderRadius: isDesktop
          ? const BorderRadius.horizontal(left: Radius.circular(18))
          : const BorderRadius.vertical(top: Radius.circular(18)),
      clipBehavior: Clip.antiAlias,
      child: Container(
        decoration: BoxDecoration(
          gradient: const LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [Color(0xFF10192D), Color(0xFF0A101E)],
          ),
          border: Border(
            left: isDesktop
                ? const BorderSide(color: Color(0xFF2D4061), width: 1.1)
                : BorderSide.none,
            top: isDesktop
                ? BorderSide.none
                : const BorderSide(color: Color(0xFF2D4061), width: 1.1),
          ),
        ),
        child: Column(
          children: [
            _buildHeader(ft),
            if (!_canTransfer) _buildCapabilityBanner(),
            _buildTabAndToolbar(ft),
            if (_isRemoteTab && _showMkdirBar && _canTransfer) _buildMkdirBar(),
            const Divider(height: 1, thickness: 1, color: Color(0xFF1F2D45)),
            Expanded(flex: 6, child: _buildDirectoryBrowser(ft)),
            const Divider(height: 1, thickness: 1, color: Color(0xFF24344E)),
            SizedBox(
              height: isDesktop ? 210 : math.min(185, screenSize.height * 0.28),
              child: _buildTransferQueue(ft),
            ),
          ],
        ),
      ),
    );

    if (isDesktop) {
      return Align(
        alignment: Alignment.centerRight,
        child: SizedBox(
          width: math.min(460.0, screenSize.width - 24.0),
          height: double.infinity,
          child: panel,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: double.infinity,
        height: math.min(screenSize.height * 0.84, 640.0),
        child: panel,
      ),
    );
  }

  Widget _buildFullScreenWorkbench(
    BuildContext context,
    YqFileTransferState ft,
  ) {
    return ColoredBox(
      key: const Key('headless_files_workbench'),
      color: const Color(0xFF070C18),
      child: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final isDualPane = constraints.maxWidth >= 820.0;
            final queueHeight = isDualPane
                ? math.min(195.0, constraints.maxHeight * 0.28)
                : math.min(165.0, constraints.maxHeight * 0.25);

            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _buildFullScreenHeader(ft),
                if (!_canTransfer) _buildCapabilityBanner(),
                const Divider(
                  height: 1,
                  thickness: 1,
                  color: Color(0xFF1F2D45),
                ),
                if (isDualPane)
                  Expanded(
                    child: Row(
                      key: const Key('headless_files_dual_pane'),
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Expanded(
                          child: _buildDualPaneColumn(
                            ft: ft,
                            isRemote: false,
                          ),
                        ),
                        const VerticalDivider(
                          width: 1,
                          thickness: 1,
                          color: Color(0xFF1F2D45),
                        ),
                        Expanded(
                          child: _buildDualPaneColumn(
                            ft: ft,
                            isRemote: true,
                          ),
                        ),
                      ],
                    ),
                  )
                else ...[
                  _buildTabAndToolbar(ft),
                  if (_isRemoteTab && _showMkdirBar && _canTransfer)
                    _buildMkdirBar(),
                  const Divider(
                    height: 1,
                    thickness: 1,
                    color: Color(0xFF1F2D45),
                  ),
                  Expanded(child: _buildDirectoryBrowser(ft)),
                ],
                const Divider(
                  height: 1,
                  thickness: 1,
                  color: Color(0xFF24344E),
                ),
                SizedBox(
                  height: queueHeight,
                  child: _buildTransferQueue(ft),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _buildFullScreenHeader(YqFileTransferState ft) {
    final session = widget.session;
    final activeCount = ft.activeTransferCount;
    final peerTitle = session.peerLabel.isNotEmpty
        ? session.peerLabel
        : '远程后台文件';

    return Container(
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF15213B), Color(0xFF0E1629)],
        ),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      child: Wrap(
        spacing: 10,
        runSpacing: 8,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 5,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Container(
                width: 30,
                height: 30,
                decoration: BoxDecoration(
                  gradient: const LinearGradient(
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight,
                    colors: [Color(0xFF2563EB), Color(0xFF1E3A8A)],
                  ),
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: const Color(0x6660A5FA)),
                ),
                child: const Icon(
                  Icons.folder_copy_rounded,
                  size: 16,
                  color: Color(0xFFDBEAFE),
                ),
              ),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 185),
                child: Text(
                  peerTitle,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: Colors.white,
                    fontSize: 14,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Container(
                key: const Key('headless_files_mode_badge'),
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                decoration: BoxDecoration(
                  color: const Color(0xFF132A24),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: const Color(0x6634D399)),
                ),
                child: const Text(
                  '免画面后台文件',
                  style: TextStyle(
                    color: Color(0xFF6EE7B7),
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (session.rttMs > 0)
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xFF131D30),
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: const Color(0xFF263652)),
                  ),
                  child: Text(
                    '${session.rttMs} ms',
                    style: const TextStyle(
                      color: Color(0xFF94A3B8),
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      fontFeatures: [FontFeature.tabularFigures()],
                    ),
                  ),
                ),
              if (activeCount > 0)
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xFF2563EB),
                    borderRadius: BorderRadius.circular(999),
                  ),
                  child: Text(
                    '$activeCount 进行中',
                    style: const TextStyle(
                      color: Colors.white,
                      fontSize: 10.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              OutlinedButton.icon(
                key: const Key('file_drawer_pick_upload_btn'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: const Color(0xFFBFDBFE),
                  side: const BorderSide(color: Color(0xFF3B82F6)),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 7,
                  ),
                  minimumSize: Size.zero,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: _canTransfer ? widget.onPickAndSendFiles : null,
                icon: const Icon(Icons.upload_file_rounded, size: 15),
                label: const Text(
                  '选择文件上传',
                  style: TextStyle(fontSize: 12, fontWeight: FontWeight.w700),
                ),
              ),
              OutlinedButton.icon(
                key: const Key('file_drawer_open_recv_btn'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: const Color(0xFFE2E8F0),
                  side: const BorderSide(color: Color(0xFF334155)),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 7,
                  ),
                  minimumSize: Size.zero,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: () => widget.onOpenLocation(''),
                icon: const Icon(Icons.folder_open_rounded, size: 15),
                label: const Text(
                  '打开接收目录',
                  style: TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
                ),
              ),
              if (widget.onSwitchToDesktop != null)
                FilledButton.icon(
                  key: const Key('headless_files_switch_desktop_btn'),
                  style: FilledButton.styleFrom(
                    backgroundColor: const Color(0xFF3370FF),
                    foregroundColor: Colors.white,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 11,
                      vertical: 7,
                    ),
                    minimumSize: Size.zero,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  ),
                  onPressed: widget.onSwitchToDesktop,
                  icon: const Icon(Icons.desktop_windows_rounded, size: 15),
                  label: const Text(
                    '切换到远程桌面',
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              if (widget.onRequestDisconnect != null)
                FilledButton.icon(
                  key: const Key('headless_files_disconnect_btn'),
                  style: FilledButton.styleFrom(
                    backgroundColor: const Color(0xFFDC2626),
                    foregroundColor: Colors.white,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 11,
                      vertical: 7,
                    ),
                    minimumSize: Size.zero,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  ),
                  onPressed: widget.onRequestDisconnect,
                  icon: const Icon(Icons.call_end_rounded, size: 14),
                  label: const Text(
                    '断开连接',
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildDualPaneColumn({
    required YqFileTransferState ft,
    required bool isRemote,
  }) {
    final canBack = isRemote ? ft.remoteCanBack : ft.localCanBack;
    final currentPath = isRemote ? ft.remotePath : ft.localPath;
    final paneKey = isRemote
        ? const Key('headless_files_remote_pane')
        : const Key('headless_files_local_pane');

    return ColoredBox(
      key: paneKey,
      color: isRemote ? const Color(0xFF0A101E) : const Color(0xFF0B1222),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.fromLTRB(12, 9, 12, 9),
            color: const Color(0xFF0E1729),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Icon(
                      isRemote
                          ? Icons.cloud_queue_rounded
                          : Icons.laptop_windows_rounded,
                      size: 15,
                      color: isRemote
                          ? const Color(0xFF38BDF8)
                          : const Color(0xFF60A5FA),
                    ),
                    const SizedBox(width: 6),
                    Text(
                      isRemote ? '远端目录' : '本机目录',
                      style: const TextStyle(
                        color: Colors.white,
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        !isRemote && ft.receiveDir.isNotEmpty
                            ? '接收目录：${ft.receiveDir}'
                            : (isRemote ? '点击文件夹进入 · 右侧按钮整夹拉取' : '点击文件夹进入 · 右侧按钮整夹发送'),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        textAlign: TextAlign.right,
                        style: const TextStyle(
                          color: Color(0xFF64748B),
                          fontSize: 11,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 7),
                Row(
                  children: [
                    _MiniIconButton(
                      key: Key(
                        isRemote
                            ? 'file_remote_back_btn'
                            : 'file_local_back_btn',
                      ),
                      icon: Icons.arrow_upward_rounded,
                      tooltip: '返回上级目录',
                      onPressed: canBack
                          ? (isRemote
                                ? widget.onBackRemote
                                : widget.onBackLocal)
                          : null,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Container(
                        height: 32,
                        padding: const EdgeInsets.symmetric(horizontal: 10),
                        alignment: Alignment.centerLeft,
                        decoration: BoxDecoration(
                          color: const Color(0xFF141E30),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(color: const Color(0xFF25344D)),
                        ),
                        child: Text(
                          currentPath.isNotEmpty ? currentPath : '根目录',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            color: Color(0xFFCBD5E1),
                            fontSize: 12,
                            fontFamily: 'Consolas',
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(width: 6),
                    _MiniIconButton(
                      key: Key(
                        isRemote
                            ? 'file_remote_refresh_btn'
                            : 'file_local_refresh_btn',
                      ),
                      icon: Icons.refresh_rounded,
                      tooltip: '刷新目录',
                      onPressed: () {
                        if (isRemote) {
                          widget.onBrowseRemote(ft.remotePath);
                        } else {
                          widget.onBrowseLocal(ft.localPath);
                        }
                      },
                    ),
                    if (isRemote) ...[
                      const SizedBox(width: 4),
                      _MiniIconButton(
                        key: const Key('file_remote_mkdir_btn'),
                        icon: Icons.create_new_folder_outlined,
                        tooltip: _canTransfer ? '在远端新建文件夹' : '当前会话不可新建文件夹',
                        active: _showMkdirBar,
                        onPressed: _canTransfer
                            ? () => setState(() {
                                _showMkdirBar = !_showMkdirBar;
                                if (!_showMkdirBar) {
                                  _mkdirFocusNode.unfocus();
                                }
                              })
                            : null,
                      ),
                    ],
                  ],
                ),
              ],
            ),
          ),
          if (isRemote && _showMkdirBar && _canTransfer)
            ColoredBox(
              color: const Color(0xFF0E1729),
              child: _buildMkdirBar(),
            ),
          const Divider(height: 1, thickness: 1, color: Color(0xFF1F2D45)),
          Expanded(
            child: _buildPaneDirectoryBrowser(
              ft,
              isRemote: isRemote,
              dualPane: true,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildHeader(YqFileTransferState ft) {
    final activeCount = ft.activeTransferCount;
    return Container(
      padding: const EdgeInsets.fromLTRB(16, 14, 12, 12),
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF16223C), Color(0xFF0F182B)],
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Container(
                width: 32,
                height: 32,
                decoration: BoxDecoration(
                  gradient: const LinearGradient(
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight,
                    colors: [Color(0xFF2563EB), Color(0xFF1E3A8A)],
                  ),
                  borderRadius: BorderRadius.circular(9),
                  border: Border.all(color: const Color(0x6660A5FA)),
                  boxShadow: const [
                    BoxShadow(color: Color(0x333370FF), blurRadius: 10),
                  ],
                ),
                child: const Icon(
                  Icons.swap_horiz_rounded,
                  size: 18,
                  color: Color(0xFFDBEAFE),
                ),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        const Text(
                          '双向文件传输',
                          style: TextStyle(
                            color: Colors.white,
                            fontSize: 15,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        if (activeCount > 0) ...[
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: const Color(0xFF2563EB),
                              borderRadius: BorderRadius.circular(999),
                            ),
                            child: Text(
                              '$activeCount 进行中',
                              style: const TextStyle(
                                color: Colors.white,
                                fontSize: 10.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                    if (ft.receiveDir.isNotEmpty)
                      Text(
                        '接收目录：${ft.receiveDir}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xFF94A3B8),
                          fontSize: 11,
                        ),
                      ),
                  ],
                ),
              ),
              IconButton(
                key: const Key('file_drawer_close_btn'),
                tooltip: '关闭文件面板',
                onPressed: widget.onClose,
                icon: const Icon(
                  Icons.close_rounded,
                  color: Color(0xFFCBD5E1),
                  size: 20,
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          Row(
            children: [
              Expanded(
                child: Tooltip(
                  message: _canTransfer
                      ? '选择本机文件并发送至远端'
                      : (widget.session.readOnly
                            ? '仅观看模式下不可上传文件'
                            : '远端暂不支持文件传输'),
                  child: FilledButton.icon(
                    key: const Key('file_drawer_pick_upload_btn'),
                    style: FilledButton.styleFrom(
                      backgroundColor: const Color(0xFF3370FF),
                      foregroundColor: Colors.white,
                      disabledBackgroundColor: const Color(0xFF1E293B),
                      disabledForegroundColor: const Color(0xFF64748B),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 12,
                        vertical: 10,
                      ),
                    ),
                    onPressed: _canTransfer ? widget.onPickAndSendFiles : null,
                    icon: const Icon(Icons.upload_file_rounded, size: 17),
                    label: const Text(
                      '选择文件上传',
                      style: TextStyle(
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              OutlinedButton.icon(
                key: const Key('file_drawer_open_recv_btn'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: const Color(0xFFE2E8F0),
                  side: const BorderSide(color: Color(0xFF334155)),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 10,
                  ),
                ),
                onPressed: () => widget.onOpenLocation(''),
                icon: const Icon(Icons.folder_open_rounded, size: 16),
                label: const Text(
                  '打开接收目录',
                  style: TextStyle(fontSize: 12.5, fontWeight: FontWeight.w600),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildCapabilityBanner() {
    final msg = widget.session.readOnly
        ? '当前为仅观看模式，已禁用文件上传、下载与目录写入'
        : '远端设备暂不支持双向文件传输协议';
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
      color: const Color(0xFF33240C),
      child: Row(
        children: [
          const Icon(
            Icons.info_outline_rounded,
            size: 16,
            color: Color(0xFFF59E0B),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              msg,
              style: const TextStyle(
                color: Color(0xFFFDE68A),
                fontSize: 12,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildTabAndToolbar(YqFileTransferState ft) {
    final canBack = _isRemoteTab ? ft.remoteCanBack : ft.localCanBack;
    final currentPath = _isRemoteTab ? ft.remotePath : ft.localPath;

    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 10, 12, 8),
      child: Column(
        children: [
          Container(
            padding: const EdgeInsets.all(3),
            decoration: BoxDecoration(
              color: const Color(0xFF0B1220),
              borderRadius: BorderRadius.circular(11),
              border: Border.all(color: const Color(0xFF253552)),
            ),
            child: Row(
              children: [
                Expanded(
                  child: _SegmentTab(
                    key: const Key('file_tab_local'),
                    label: '本机文件',
                    icon: Icons.laptop_windows_rounded,
                    selected: !_isRemoteTab,
                    onTap: () => _switchTab(false),
                  ),
                ),
                const SizedBox(width: 4),
                Expanded(
                  child: _SegmentTab(
                    key: const Key('file_tab_remote'),
                    label: '远端文件',
                    icon: Icons.cloud_queue_rounded,
                    selected: _isRemoteTab,
                    onTap: () => _switchTab(true),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 8),
          Row(
            children: [
              _MiniIconButton(
                key: const Key('file_nav_back_btn'),
                icon: Icons.arrow_upward_rounded,
                tooltip: '返回上级目录',
                onPressed: canBack
                    ? () {
                        if (_isRemoteTab) {
                          widget.onBackRemote();
                        } else {
                          widget.onBackLocal();
                        }
                      }
                    : null,
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Container(
                  height: 32,
                  padding: const EdgeInsets.symmetric(horizontal: 10),
                  alignment: Alignment.centerLeft,
                  decoration: BoxDecoration(
                    color: const Color(0xFF141E30),
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: const Color(0xFF25344D)),
                  ),
                  child: Text(
                    currentPath.isNotEmpty ? currentPath : '根目录',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xFFCBD5E1),
                      fontSize: 12,
                      fontFamily: 'Consolas',
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 6),
              _MiniIconButton(
                key: const Key('file_nav_refresh_btn'),
                icon: Icons.refresh_rounded,
                tooltip: '刷新目录',
                onPressed: _refreshCurrentDir,
              ),
              if (_isRemoteTab) ...[
                const SizedBox(width: 4),
                _MiniIconButton(
                  key: const Key('file_remote_mkdir_btn'),
                  icon: Icons.create_new_folder_outlined,
                  tooltip: _canTransfer ? '在远端新建文件夹' : '当前会话不可新建文件夹',
                  active: _showMkdirBar,
                  onPressed: _canTransfer
                      ? () => setState(() {
                          _showMkdirBar = !_showMkdirBar;
                          if (!_showMkdirBar) {
                            _mkdirFocusNode.unfocus();
                          }
                        })
                      : null,
                ),
              ],
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildMkdirBar() {
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: Row(
        children: [
          Expanded(
            child: TextField(
              key: const Key('file_remote_mkdir_input'),
              controller: _mkdirController,
              focusNode: _mkdirFocusNode,
              style: const TextStyle(color: Colors.white, fontSize: 12.5),
              decoration: const InputDecoration(
                isDense: true,
                filled: true,
                fillColor: Color(0xFF162033),
                hintText: '输入远端新建文件夹名称',
                hintStyle: TextStyle(color: Color(0xFF94A3B8), fontSize: 12),
                border: OutlineInputBorder(
                  borderRadius: BorderRadius.all(Radius.circular(8)),
                  borderSide: BorderSide(color: Color(0xFF334155)),
                ),
                contentPadding: EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 8,
                ),
              ),
              onSubmitted: (_) => _submitMkdir(),
            ),
          ),
          const SizedBox(width: 6),
          FilledButton(
            key: const Key('file_remote_mkdir_confirm_btn'),
            style: FilledButton.styleFrom(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
              backgroundColor: const Color(0xFF3370FF),
            ),
            onPressed: _submitMkdir,
            child: const Text('创建', style: TextStyle(fontSize: 12)),
          ),
        ],
      ),
    );
  }

  Widget _buildDirectoryBrowser(YqFileTransferState ft) {
    return _buildPaneDirectoryBrowser(
      ft,
      isRemote: _isRemoteTab,
      dualPane: false,
    );
  }

  Widget _buildPaneDirectoryBrowser(
    YqFileTransferState ft, {
    required bool isRemote,
    required bool dualPane,
  }) {
    final isLocalInitialLoading =
        !isRemote &&
        ft.localPath.isEmpty &&
        ft.localEntries.isEmpty &&
        ft.localError.isEmpty;
    final isLoading = (isRemote && ft.remoteLoading) || isLocalInitialLoading;
    final error = isRemote ? ft.remoteError : ft.localError;
    final entries = isRemote ? ft.remoteEntries : ft.localEntries;
    final keyPrefix = dualPane
        ? (isRemote ? 'file_remote_browser' : 'file_local_browser')
        : 'file_browser';

    // 1. Loading state
    if (isLoading) {
      return Center(
        key: Key('${keyPrefix}_loading'),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const SizedBox(
              width: 26,
              height: 26,
              child: CircularProgressIndicator(
                strokeWidth: 2.6,
                color: Color(0xFF5B93FF),
              ),
            ),
            const SizedBox(height: 12),
            Text(
              isRemote ? '正在加载远端目录...' : '正在加载本机目录...',
              style: const TextStyle(color: Color(0xFF94A3B8), fontSize: 12.5),
            ),
          ],
        ),
      );
    }

    // 2. Error state
    if (error.isNotEmpty) {
      return Center(
        key: Key('${keyPrefix}_error'),
        child: Padding(
          padding: const EdgeInsets.all(20),
          child: Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
              color: const Color(0xFF2B141A),
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: const Color(0xFFDC2626)),
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Icon(
                  Icons.error_outline_rounded,
                  color: Color(0xFFF87171),
                  size: 30,
                ),
                const SizedBox(height: 8),
                Text(
                  error,
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    color: Color(0xFFFCA5A5),
                    fontSize: 12.5,
                    height: 1.4,
                  ),
                ),
                const SizedBox(height: 12),
                OutlinedButton.icon(
                  key: Key('${keyPrefix}_retry_btn'),
                  style: OutlinedButton.styleFrom(
                    foregroundColor: Colors.white,
                    side: const BorderSide(color: Color(0xFFF87171)),
                  ),
                  onPressed: () {
                    if (isRemote) {
                      widget.onBrowseRemote(ft.remotePath);
                    } else {
                      widget.onBrowseLocal(ft.localPath);
                    }
                  },
                  icon: const Icon(Icons.refresh_rounded, size: 15),
                  label: const Text('重试'),
                ),
              ],
            ),
          ),
        ),
      );
    }

    // 3. Empty state
    if (entries.isEmpty) {
      return Center(
        key: Key('${keyPrefix}_empty'),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.folder_off_outlined,
              size: 34,
              color: Color(0xFF475569),
            ),
            const SizedBox(height: 8),
            Text(
              isRemote ? '远端当前目录为空' : '本机当前目录为空',
              style: const TextStyle(
                color: Color(0xFF94A3B8),
                fontSize: 13,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ),
      );
    }

    // 4. Normal state
    return ListView.separated(
      key: Key('${keyPrefix}_list'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      itemCount: entries.length,
      separatorBuilder: (_, _) => const SizedBox(height: 4),
      itemBuilder: (context, index) {
        final entry = entries[index];
        return _FileEntryTile(
          entry: entry,
          isRemote: isRemote,
          canTransfer: _canTransfer,
          onOpenDir: () {
            if (isRemote) {
              widget.onBrowseRemote(entry.path);
            } else {
              widget.onBrowseLocal(entry.path);
            }
          },
          onTransferFile: () {
            if (isRemote) {
              widget.onPullFiles([entry.path]);
            } else {
              widget.onSendFiles([entry.path]);
            }
          },
        );
      },
    );
  }

  Widget _buildTransferQueue(YqFileTransferState ft) {
    return Container(
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [Color(0xFF0D1526), Color(0xFF080D18)],
        ),
      ),
      padding: const EdgeInsets.fromLTRB(12, 9, 12, 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Icon(
                Icons.sync_alt_rounded,
                size: 15,
                color: Color(0xFF60A5FA),
              ),
              const SizedBox(width: 6),
              const Text(
                '传输队列',
                style: TextStyle(
                  color: Colors.white,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(width: 6),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xFF1E293B),
                  borderRadius: BorderRadius.circular(999),
                ),
                child: Text(
                  '${ft.transfers.length}',
                  style: const TextStyle(
                    color: Color(0xFFCBD5E1),
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              const Spacer(),
              const Text(
                '支持拖拽文件到画面直传',
                style: TextStyle(color: Color(0xFF64748B), fontSize: 11),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Expanded(
            child: ft.transfers.isEmpty
                ? const Center(
                    key: Key('file_queue_empty'),
                    child: Text(
                      '暂无传输任务，可直接拖拽文件到远控画面快速发送',
                      textAlign: TextAlign.center,
                      style: TextStyle(color: Color(0xFF64748B), fontSize: 12),
                    ),
                  )
                : ListView.separated(
                    key: const Key('file_queue_list'),
                    itemCount: ft.transfers.length,
                    separatorBuilder: (_, _) => const SizedBox(height: 6),
                    itemBuilder: (context, index) {
                      final item = ft.transfers[index];
                      return _TransferItemCard(
                        item: item,
                        onCancel: () => widget.onCancelTransfer(item.id),
                        onOpenFolder: () =>
                            widget.onOpenLocation(item.localPath),
                      );
                    },
                  ),
          ),
        ],
      ),
    );
  }
}

class _SegmentTab extends StatelessWidget {
  const _SegmentTab({
    super.key,
    required this.label,
    required this.icon,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final IconData icon;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: Colors.transparent,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 140),
          padding: const EdgeInsets.symmetric(vertical: 6),
          decoration: BoxDecoration(
            gradient: selected
                ? const LinearGradient(
                    colors: [Color(0xFF3B82F6), Color(0xFF2563EB)],
                  )
                : null,
            borderRadius: BorderRadius.circular(8),
            boxShadow: selected
                ? const [
                    BoxShadow(
                      color: Color(0x442563EB),
                      blurRadius: 8,
                      offset: Offset(0, 2),
                    ),
                  ]
                : null,
          ),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              Icon(
                icon,
                size: 15,
                color: selected ? Colors.white : const Color(0xFF94A3B8),
              ),
              const SizedBox(width: 6),
              Text(
                label,
                style: TextStyle(
                  color: selected ? Colors.white : const Color(0xFFCBD5E1),
                  fontSize: 12.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _MiniIconButton extends StatelessWidget {
  const _MiniIconButton({
    super.key,
    required this.icon,
    required this.tooltip,
    this.active = false,
    required this.onPressed,
  });

  final IconData icon;
  final String tooltip;
  final bool active;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    final enabled = onPressed != null;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: active ? const Color(0xFF1E3A8A) : const Color(0xFF162033),
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onPressed,
          child: Container(
            width: 32,
            height: 32,
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: active
                    ? const Color(0xFF5B93FF)
                    : const Color(0xFF283752),
              ),
            ),
            child: Icon(
              icon,
              size: 16,
              color: enabled
                  ? (active ? const Color(0xFF93C5FD) : const Color(0xFFE2E8F0))
                  : const Color(0xFF475569),
            ),
          ),
        ),
      ),
    );
  }
}

class _FileEntryTile extends StatelessWidget {
  const _FileEntryTile({
    required this.entry,
    required this.isRemote,
    required this.canTransfer,
    required this.onOpenDir,
    required this.onTransferFile,
  });

  final YqFileEntry entry;
  final bool isRemote;
  final bool canTransfer;
  final VoidCallback onOpenDir;
  final VoidCallback onTransferFile;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: const Color(0xFF131D32),
      borderRadius: BorderRadius.circular(11),
      child: InkWell(
        borderRadius: BorderRadius.circular(11),
        onTap: entry.isDir ? onOpenDir : null,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(11),
            border: Border.all(color: const Color(0xFF23334F)),
          ),
          child: Row(
            children: [
              Container(
                width: 32,
                height: 32,
                decoration: BoxDecoration(
                  color: entry.isDir
                      ? const Color(0x22F59E0B)
                      : const Color(0x223B82F6),
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(
                    color: entry.isDir
                        ? const Color(0x44F59E0B)
                        : const Color(0x443B82F6),
                  ),
                ),
                child: Icon(
                  entry.isDir
                      ? Icons.folder_rounded
                      : Icons.insert_drive_file_outlined,
                  size: 18,
                  color: entry.isDir
                      ? const Color(0xFFFBBF24)
                      : const Color(0xFF60A5FA),
                ),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      entry.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: Colors.white,
                        fontSize: 13,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      entry.isDir
                          ? '文件夹'
                          : _formatFileMeta(entry.size, entry.modifiedMs),
                      style: const TextStyle(
                        color: Color(0xFF94A3B8),
                        fontSize: 11,
                      ),
                    ),
                  ],
                ),
              ),
              if (entry.isDir) ...[
                _MiniIconButton(
                  key: Key('file_entry_transfer_${entry.name}'),
                  icon: isRemote
                      ? Icons.download_rounded
                      : Icons.upload_rounded,
                  tooltip: isRemote ? '下载整个文件夹' : '发送整个文件夹',
                  onPressed: canTransfer ? onTransferFile : null,
                ),
                const SizedBox(width: 4),
                const Icon(
                  Icons.chevron_right_rounded,
                  size: 18,
                  color: Color(0xFF64748B),
                ),
              ] else
                FilledButton.tonalIcon(
                  key: Key('file_entry_transfer_${entry.name}'),
                  style: FilledButton.styleFrom(
                    backgroundColor: const Color(0xFF1E3A8A),
                    foregroundColor: const Color(0xFFBFDBFE),
                    disabledBackgroundColor: const Color(0xFF1E293B),
                    disabledForegroundColor: const Color(0xFF64748B),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 4,
                    ),
                    minimumSize: const Size(0, 30),
                  ),
                  onPressed: canTransfer ? onTransferFile : null,
                  icon: Icon(
                    isRemote ? Icons.download_rounded : Icons.upload_rounded,
                    size: 14,
                  ),
                  label: Text(
                    isRemote ? '下载' : '上传',
                    style: const TextStyle(
                      fontSize: 11.5,
                      fontWeight: FontWeight.w700,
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

class _TransferItemCard extends StatelessWidget {
  const _TransferItemCard({
    required this.item,
    required this.onCancel,
    required this.onOpenFolder,
  });

  final YqTransferItem item;
  final VoidCallback onCancel;
  final VoidCallback onOpenFolder;

  Color _stateColor() {
    switch (item.state) {
      case YqTransferState.done:
        return const Color(0xFF22C55E);
      case YqTransferState.failed:
        return const Color(0xFFF87171);
      case YqTransferState.transferring:
        return const Color(0xFF60A5FA);
      case YqTransferState.paused:
        return const Color(0xFFF59E0B);
      case YqTransferState.waiting:
        return const Color(0xFF94A3B8);
    }
  }

  @override
  Widget build(BuildContext context) {
    final badgeColor = _stateColor();
    final pct = (item.progress * 100).round().clamp(0, 100);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        gradient: const LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF152137), Color(0xFF10192B)],
        ),
        borderRadius: BorderRadius.circular(11),
        border: Border.all(
          color: item.state == YqTransferState.failed
              ? const Color(0x88F87171)
              : const Color(0xFF263754),
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                item.direction == YqTransferDirection.send
                    ? Icons.north_east_rounded
                    : Icons.south_west_rounded,
                size: 15,
                color: badgeColor,
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  item.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: Colors.white,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                decoration: BoxDecoration(
                  color: badgeColor.withAlpha(38),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: badgeColor.withAlpha(140)),
                ),
                child: Text(
                  item.displayStateLabel,
                  style: TextStyle(
                    color: badgeColor,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (item.canCancel) ...[
                const SizedBox(width: 4),
                Tooltip(
                  message: '取消传输',
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: onCancel,
                    child: const Padding(
                      padding: EdgeInsets.all(3),
                      child: Icon(
                        Icons.close_rounded,
                        size: 15,
                        color: Color(0xFFFCA5A5),
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canOpenFolder) ...[
                const SizedBox(width: 4),
                Tooltip(
                  message: '打开所在文件夹',
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: onOpenFolder,
                    child: const Padding(
                      padding: EdgeInsets.all(3),
                      child: Icon(
                        Icons.folder_open_rounded,
                        size: 15,
                        color: Color(0xFF93C5FD),
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
          const SizedBox(height: 6),
          Row(
            children: [
              Expanded(
                child: ClipRRect(
                  borderRadius: BorderRadius.circular(999),
                  child: LinearProgressIndicator(
                    minHeight: 5,
                    value: item.progress,
                    backgroundColor: const Color(0xFF1E293B),
                    valueColor: AlwaysStoppedAnimation<Color>(badgeColor),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Text(
                item.size > 0
                    ? '${_formatBytes(item.doneBytes)} / ${_formatBytes(item.size)} ($pct%)'
                    : '$pct%',
                style: const TextStyle(
                  color: Color(0xFF94A3B8),
                  fontSize: 10.5,
                  fontFeatures: [FontFeature.tabularFigures()],
                ),
              ),
            ],
          ),
          if (item.error.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              item.error,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                color: Color(0xFFFCA5A5),
                fontSize: 11,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ],
      ),
    );
  }
}

String _formatBytes(int bytes) {
  if (bytes < 1024) return '$bytes B';
  if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KB';
  if (bytes < 1024 * 1024 * 1024) {
    return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GB';
}

String _formatFileMeta(int size, int modifiedMs) {
  final sizeLabel = _formatBytes(size);
  if (modifiedMs <= 0) return sizeLabel;
  final dt = DateTime.fromMillisecondsSinceEpoch(modifiedMs);
  final mm = dt.month.toString().padLeft(2, '0');
  final dd = dt.day.toString().padLeft(2, '0');
  final hh = dt.hour.toString().padLeft(2, '0');
  final min = dt.minute.toString().padLeft(2, '0');
  return '$sizeLabel · $mm-$dd $hh:$min';
}
