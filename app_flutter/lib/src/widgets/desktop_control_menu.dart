part of 'stream_hud.dart';

enum _Group {
  displays('显示器与分辨率', Icons.desktop_windows_outlined),
  quality('画质', Icons.photo_outlined),
  window('窗口', Icons.fit_screen_outlined),
  audio('声音', Icons.volume_up_outlined),
  security('安全', Icons.shield_outlined),
  input('外设', Icons.usb_rounded),
  tools('工具', Icons.inventory_2_outlined),
  more('更多', Icons.grid_view_rounded);

  const _Group(this.title, this.icon);
  final String title;
  final IconData icon;
}

/// Both columns stay inside the session's input barrier. The canvas and the
/// rolling telemetry stay mounted even when switching between submenus.
class _DesktopControlMenu extends StatefulWidget {
  const _DesktopControlMenu({
    required this.hud,
    required this.close,
    required this.monitor,
    required this.textFocus,
    required this.textBar,
    required this.shortcuts,
  });
  final YqStreamHud hud;
  final VoidCallback close;
  final VoidCallback monitor;
  final FocusNode textFocus;
  final WidgetBuilder textBar;
  final WidgetBuilder shortcuts;

  @override
  State<_DesktopControlMenu> createState() => _DesktopControlMenuState();
}

class _DesktopControlMenuState extends State<_DesktopControlMenu> {
  final _focus = FocusNode(debugLabel: 'SessionMenu', skipTraversal: true);
  _Group? _active;
  Timer? _hover;
  bool _inlineOpen = false;

  YqStreamHud get hud => widget.hud;
  YqSessionState get s => hud.session;
  bool get _live => s.phase == YqSessionPhase.connected;
  bool get _control => _live && !s.desktopReadOnly;
  bool get _mac => defaultTargetPlatform == TargetPlatform.macOS;
  YqPalette get p => YqTheme.paletteOf(context);

  @override
  void dispose() {
    _hover?.cancel();
    _focus.dispose();
    super.dispose();
  }

  void _choose(_Group? group) {
    _hover?.cancel();
    if (_active == group) return;
    _focus.requestFocus();
    setState(() {
      _active = group;
      _inlineOpen = false;
    });
  }

  void _toggleInline() {
    if (_inlineOpen) _focus.requestFocus();
    setState(() => _inlineOpen = !_inlineOpen);
  }

  VoidCallback? _launch(VoidCallback? action) => action == null
      ? null
      : () {
          widget.close();
          action();
        };

  @override
  Widget build(BuildContext context) {
    final active = _active;
    return Focus(
      focusNode: _focus,
      onKeyEvent: (_, event) {
        if (event is KeyDownEvent &&
            event.logicalKey == LogicalKeyboardKey.escape &&
            _active != null) {
          if (_inlineOpen) {
            _toggleInline();
          } else {
            _choose(null);
          }
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: MediaQuery.withClampedTextScaling(
        maxScaleFactor: 1.25,
        child: LayoutBuilder(
          builder: (context, constraints) {
            final menuHeight = constraints.maxHeight;
            final count = _mac ? 9 : 11;
            final rowHeight = ((menuHeight - 36) / count).clamp(30.0, 44.0);
            final subWidth = math.min(constraints.maxWidth - 312.0, 390.0);
            return Row(
              key: const Key('hud_control_center'),
              mainAxisAlignment: MainAxisAlignment.end,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (active != null) ...[
                  SizedBox(
                    width: subWidth,
                    height: math.min(menuHeight, rowHeight * count + 36),
                    child: Align(
                      alignment: Alignment(
                        1,
                        -1 + 2 * active.index / (_Group.values.length - 1),
                      ),
                      child: _card(Key('hud_submenu_${active.name}'), [
                        Padding(
                          padding: const EdgeInsets.only(left: 12),
                          child: Row(
                            children: [
                              Icon(active.icon, size: 18, color: p.navActiveFg),
                              const SizedBox(width: 9),
                              Expanded(
                                child: Text(
                                  active.title,
                                  style: TextStyle(
                                    fontSize: 14,
                                    fontWeight: FontWeight.w600,
                                    color: p.textPrimary,
                                  ),
                                ),
                              ),
                              IconButton(
                                tooltip: '返回主菜单',
                                onPressed: () => _choose(null),
                                icon: const Icon(Icons.close_rounded, size: 17),
                              ),
                            ],
                          ),
                        ),
                        _divider(),
                        ..._content(active),
                      ]),
                    ),
                  ),
                  const SizedBox(width: 8),
                ],
                SizedBox(
                  width: 304,
                  child: _card(const Key('hud_menu_root'), _root(rowHeight)),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _card(Key key, List<Widget> children) => Material(
    key: key,
    color: p.cardBg,
    elevation: 6,
    shadowColor: p.cardShadow,
    surfaceTintColor: Colors.transparent,
    shape: RoundedRectangleBorder(
      borderRadius: BorderRadius.circular(12),
      side: BorderSide(color: p.border),
    ),
    clipBehavior: Clip.antiAlias,
    child: SingleChildScrollView(
      primary: false,
      padding: const EdgeInsets.all(7),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: children,
      ),
    ),
  );

  Widget _divider() =>
      Divider(color: p.border, height: 10, indent: 9, endIndent: 9);
  Widget _caption(String label) => Padding(
    padding: const EdgeInsets.fromLTRB(11, 8, 8, 5),
    child: Text(
      label,
      style: TextStyle(fontSize: 12, color: p.textSecondary, height: 1.4),
    ),
  );

  Widget _item(
    String id,
    String label,
    IconData icon,
    VoidCallback? action, {
    String? detail,
    bool? checked,
    _Group? group,
    bool danger = false,
    double height = 39,
  }) {
    final chosen = group != null && group == _active;
    final color = action == null
        ? p.textMuted
        : danger
        ? p.errorFg
        : chosen
        ? p.navActiveFg
        : p.textPrimary;
    final tile = Material(
      color: chosen ? p.navActiveBg : Colors.transparent,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(8),
        side: danger ? BorderSide(color: p.border) : BorderSide.none,
      ),
      child: InkWell(
        key: Key(id),
        onTap: action,
        borderRadius: BorderRadius.circular(8),
        hoverColor: p.cardHoverBg,
        child: SizedBox(
          height: height,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 11),
            child: Row(
              children: [
                Icon(icon, size: 19, color: color),
                const SizedBox(width: 13),
                Expanded(
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: chosen ? FontWeight.w600 : FontWeight.w500,
                      color: color,
                    ),
                  ),
                ),
                if (detail != null)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 110),
                    child: Text(
                      detail,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 12,
                        color: action == null ? p.textMuted : p.textSecondary,
                      ),
                    ),
                  ),
                if (group != null) ...[
                  const SizedBox(width: 8),
                  Icon(
                    Icons.chevron_right_rounded,
                    size: 18,
                    color: chosen ? p.navActiveFg : p.textSecondary,
                  ),
                ],
                if (checked == true)
                  Icon(
                    Icons.check_rounded,
                    size: 19,
                    color: action == null ? p.textMuted : p.infoFg,
                  ),
              ],
            ),
          ),
        ),
      ),
    );
    if (group == null) return tile;
    return MouseRegion(
      onEnter: (_) {
        _hover?.cancel();
        if (!widget.textFocus.hasFocus && !chosen) {
          _hover = Timer(
            const Duration(milliseconds: 160),
            () => _choose(group),
          );
        }
      },
      onExit: (_) => _hover?.cancel(),
      child: tile,
    );
  }

  List<Widget> _root(double h) {
    final index = s.displays.indexWhere((d) => d.active);
    final name = index < 0 ? '' : s.displays[index].name.trim();
    final number = '显示屏 ${index + 1}';
    final title = index < 0
        ? '远程显示器'
        : name.isEmpty || name == number || name == '显示器 ${index + 1}'
        ? number
        : '$number（$name）';
    Widget entry(_Group g, {String? detail, String? label}) => _item(
      'hud_menu_${g.name}',
      label ?? g.title,
      g.icon,
      () => _choose(g),
      group: g,
      detail: detail,
      height: h,
    );
    return [
      entry(_Group.displays, label: title),
      _item(
        'hud_next_display',
        '切换下一个屏幕',
        Icons.screen_share_outlined,
        _live && s.displays.length > 1 ? _launch(hud.onNextDisplay) : null,
        detail: 'Ctrl+Alt+→',
        height: h,
      ),
      _divider(),
      entry(_Group.quality, detail: _live ? s.qualityTier.label : '重连中'),
      entry(_Group.window, detail: hud.localView),
      if (!_mac)
        entry(_Group.audio, detail: _live ? (s.audioOn ? '已开启' : '已关闭') : null),
      entry(
        _Group.security,
        detail: s.desktopReadOnly
            ? '仅观看'
            : s.privacyMode
            ? '隐私屏'
            : null,
      ),
      entry(_Group.input),
      entry(
        _Group.tools,
        detail: s.fileTransfer.activeTransferCount > 0
            ? '${s.fileTransfer.activeTransferCount} 项传输'
            : null,
      ),
      entry(_Group.more),
      _divider(),
      if (!_mac)
        _item(
          'hud_fullscreen_button',
          '全屏',
          Icons.fullscreen_rounded,
          _launch(hud.onToggleFullscreen),
          detail: 'Ctrl+Alt+F',
          height: h,
        ),
      _item(
        'hud_disconnect_button',
        '退出远控',
        Icons.logout_rounded,
        _launch(hud.onRequestDisconnect),
        danger: true,
        height: h,
      ),
    ];
  }

  Widget _segments(List<Widget> children) => Container(
    margin: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
    padding: const EdgeInsets.all(3),
    decoration: BoxDecoration(
      color: p.cardSubtleBg,
      borderRadius: BorderRadius.circular(9),
    ),
    child: Row(
      children: [for (final child in children) Expanded(child: child)],
    ),
  );

  List<Widget> _content(_Group group) {
    switch (group) {
      case _Group.displays:
        return [
          Padding(
            padding: const EdgeInsets.all(10),
            child: SessionDisplaySettings(
              session: s,
              localView: hud.localView,
              request: hud.displayRequest,
              followWindow: hud.followWindow,
              onFollowWindow: hud.onFollowWindow,
              onMonitor: widget.monitor,
              onDisplay: hud.onSelectDisplay,
              onMode: hud.onSelectVirtualDisplayMode,
              onResolution: hud.onSelectResolution,
            ),
          ),
          _divider(),
          _item(
            'hud_vdisplay_extend',
            '扩展副屏',
            Icons.add_to_queue_rounded,
            _control &&
                    s.virtualDisplaySupported &&
                    s.remoteVddReady &&
                    hud.onSelectVirtualDisplayMode != null
                ? () => hud.onSelectVirtualDisplayMode!(
                    YqVirtualDisplayMode.extend,
                  )
                : null,
            checked: s.virtualDisplayMode == YqVirtualDisplayMode.extend,
          ),
        ];
      case _Group.quality:
        return [
          _segments([
            for (final tier in YqQualityTier.values)
              _QualityTierPill(
                key: Key('hud_quality_${tier.wireValue}'),
                label: tier.label,
                enabled: _live && s.qualitySupported,
                selected: tier == s.qualityTier,
                onTap: () => hud.onSelectQualityTier(tier),
              ),
          ]),
          _caption('目标帧率'),
          _segments([
            for (final fps in [60, 120, 144])
              _QualityTierPill(
                key: Key('hud_fps_$fps'),
                label: '$fps FPS',
                enabled:
                    _control &&
                    s.highFpsSupported &&
                    hud.onSelectTargetFps != null,
                selected: fps == (s.targetFps > 0 ? s.targetFps : 60),
                onTap: () => hud.onSelectTargetFps!(fps),
              ),
          ]),
          _caption('色彩采样'),
          for (final mode in YqColorMode.values)
            _item(
              'hud_color_${mode.wireValue}',
              mode == YqColorMode.yuv444 ? '4:4:4 真彩 · 清晰文字' : '4:2:0 均衡',
              Icons.palette_outlined,
              _control && s.colorSupported && hud.onSelectColorMode != null
                  ? () => hud.onSelectColorMode!(mode)
                  : null,
              checked: s.colorMode == mode,
            ),
        ];
      case _Group.window:
        return [
          for (final scale in kYqViewportZoomPresets) ...[
            _item(
              'hud_zoom_${(scale * 100).round()}',
              scale == 1 ? '适应窗口' : '${(scale * 100).round()}%',
              scale == 1 ? Icons.fit_screen_outlined : Icons.zoom_in_rounded,
              hud.onSelectViewportScale == null
                  ? null
                  : () => hud.onSelectViewportScale!(scale),
              checked:
                  !hud.nativePixels && (hud.viewportScale - scale).abs() < .05,
            ),
            if (scale == 1 && hud.onSelectNativePixels != null)
              _item(
                'hud_zoom_native',
                '原始像素 1:1',
                Icons.aspect_ratio_rounded,
                hud.onSelectNativePixels,
                checked: hud.nativePixels,
              ),
          ],
          if (hud.onToggleBorderless != null) ...[
            _divider(),
            _item(
              'hud_borderless_button',
              '无边框窗口',
              Icons.crop_free_rounded,
              _launch(hud.onToggleBorderless),
            ),
          ],
        ];
      case _Group.audio:
        return [
          _item(
            'hud_action_audio',
            '播放远端声音',
            s.audioOn ? Icons.volume_up_outlined : Icons.volume_off_outlined,
            _live ? () => hud.onToggleAudio(!s.audioOn) : null,
            checked: s.audioOn,
          ),
          _item(
            'hud_action_remote_mute',
            '被控端扬声器静音',
            Icons.speaker_outlined,
            _control ? () => hud.onToggleRemoteMute(!s.remoteMuted) : null,
            checked: s.remoteMuted,
          ),
        ];
      case _Group.security:
        return [
          _item(
            'hud_action_privacy',
            '隐私屏',
            Icons.visibility_off_outlined,
            _control && s.privacySupported
                ? () => hud.onTogglePrivacyMode(!s.privacyMode)
                : null,
            checked: s.privacyMode,
          ),
          _item(
            'hud_action_clipboard',
            '剪贴板同步',
            Icons.content_paste_rounded,
            _live && !s.readOnly
                ? () => hud.onToggleClipboard(!s.clipboardOn)
                : null,
            checked: s.clipboardOn,
          ),
          if (s.desktopReadOnly)
            _caption('仅观看模式下，远端控制功能受限。')
          else if (s.privacySupported)
            _caption('开启隐私屏后，可在被控端按 Ctrl+Alt+P 关闭。')
          else
            _caption('被控端暂不支持隐私屏。'),
        ];
      case _Group.input:
        final pointer = s.touchMode == YqTouchMode.pointer;
        return [
          if (hud.onEnableChineseIme != null)
            _item(
              'hud_action_chinese_ime',
              '中文输入',
              Icons.translate_rounded,
              _control && !s.relativeMouse && s.frameSeq > 0
                  ? _launch(hud.onEnableChineseIme)
                  : null,
              detail: '在主控端选词',
            ),
          _item(
            'hud_action_shortcuts',
            '系统热键',
            Icons.keyboard_command_key_rounded,
            _control ? _toggleInline : null,
            checked: _inlineOpen,
          ),
          if (_inlineOpen && _control) Builder(builder: widget.shortcuts),
          _item(
            'hud_action_virtual_keybar',
            '功能按键',
            Icons.keyboard_alt_outlined,
            _control ? _launch(hud.onToggleVirtualKeybar) : null,
            checked: hud.isKeybarOpen,
          ),
          _item(
            'hud_action_touch_mode',
            '触控方式',
            Icons.touch_app_outlined,
            hud.onToggleTouchMode == null
                ? null
                : () => hud.onToggleTouchMode!(
                    pointer ? YqTouchMode.direct : YqTouchMode.pointer,
                  ),
            detail: s.touchMode.label,
          ),
          _item(
            'hud_action_mac_swap',
            '交换 Ctrl 与 Win / Cmd',
            Icons.swap_horiz_rounded,
            _control && hud.onToggleMacKeySwap != null
                ? () => hud.onToggleMacKeySwap!(!s.macKeySwap)
                : null,
            checked: s.macKeySwap,
          ),
          _divider(),
          if (!_mac)
            _item(
              'hud_action_game_mouse',
              '锁定游戏鼠标',
              Icons.mouse_outlined,
              _control ? _launch(() => hud.onToggleRelativeMouse(true)) : null,
              detail: 'Ctrl+Alt+M 解锁',
            ),
          _item(
            'hud_action_gamepad',
            'XInput 手柄',
            Icons.sports_esports_outlined,
            _control && s.gamepadSupported
                ? _launch(hud.onToggleGamepadOverlay)
                : null,
            checked: hud.isGamepadOpen || s.gamepadEnabled,
          ),
          _item(
            'hud_action_keymap',
            '云键位',
            Icons.grid_view_rounded,
            _control ? _launch(hud.onToggleKeymapOverlay) : null,
            checked: hud.isKeymapOpen,
          ),
          _item(
            'hud_action_macro',
            '快捷键录制',
            Icons.fiber_manual_record_outlined,
            _control ? _launch(hud.onOpenMacroRecorder) : null,
          ),
        ];
      case _Group.tools:
        return [
          _item(
            'hud_action_files',
            '文件传输',
            Icons.folder_copy_outlined,
            _live && !s.readOnly && s.fileSupported
                ? _launch(hud.onToggleFileDrawer)
                : null,
            detail: s.fileTransfer.activeTransferCount > 0
                ? '${s.fileTransfer.activeTransferCount} 项传输'
                : null,
          ),
          _item(
            'hud_action_send_text',
            '发送文本',
            Icons.text_fields_rounded,
            _control ? _toggleInline : null,
            checked: _inlineOpen,
          ),
          if (_inlineOpen && _control)
            Padding(
              padding: const EdgeInsets.all(8),
              child: Builder(builder: widget.textBar),
            ),
          _item(
            'hud_action_terminal',
            '远程终端',
            Icons.terminal_rounded,
            _live && !s.readOnly && s.terminalSupported
                ? _launch(hud.onToggleTerminalDrawer)
                : null,
          ),
          _item(
            'hud_action_port_forward',
            '端口映射',
            Icons.lan_outlined,
            _live && !s.readOnly && s.portForwardSupported
                ? _launch(hud.onTogglePortForwardDrawer)
                : null,
            detail: hud.activePortForwardCount > 0
                ? '${hud.activePortForwardCount} 条启用'
                : null,
          ),
          _item(
            'hud_action_wol',
            '远程唤醒',
            Icons.power_settings_new_rounded,
            _live && !s.readOnly ? _launch(hud.onOpenWolModal) : null,
          ),
          if (hud.onSelectDropTarget != null) ...[
            _divider(),
            _caption('拖入文件时发送到'),
            for (final target in YqDropTarget.values)
              _item(
                'hud_drop_${target.wireValue}',
                target.shortLabel,
                Icons.drive_file_move_outlined,
                _live && !s.readOnly && s.fileSupported
                    ? () => hud.onSelectDropTarget!(target)
                    : null,
                checked: hud.dropTarget == target,
              ),
          ],
        ];
      case _Group.more:
        return [
          _item(
            'hud_device_preview',
            '桌面预览',
            Icons.preview_outlined,
            _live ? _launch(hud.onDesktopPreview) : null,
          ),
          _item('hud_monitor', '会话监控', Icons.insights_rounded, widget.monitor),
          _item(
            'hud_net_details_toggle',
            '网络详情',
            Icons.speed_rounded,
            _toggleInline,
            detail: s.resolvedLinkLabel,
          ),
          if (_inlineOpen)
            _NetworkDetailsCard(
              key: const Key('hud_network_details_card'),
              session: s,
              onClose: _toggleInline,
            ),
          if (_live && s.canUpgradeToGnb && hud.onTriggerGnbHotUpgrade != null)
            _item(
              'hud_gnb_hot_upgrade_btn',
              '切换至 GNB 跨网',
              Icons.bolt_rounded,
              hud.onTriggerGnbHotUpgrade,
            ),
        ];
    }
  }
}
