import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_link_artwork.dart';
import '../widgets/status_banner.dart';

enum _Directory { builtin, team, none }

/// Only shown when the native engine has not recorded a decision for this profile.
class AccessSetupScreen extends StatefulWidget {
  const AccessSetupScreen({super.key, required this.bridge});
  final YqFfiBridge bridge;

  @override
  State<AccessSetupScreen> createState() => _AccessSetupScreenState();
}

class _AccessSetupScreenState extends State<AccessSetupScreen> {
  final _url = TextEditingController();
  final _registration = TextEditingController();
  final _serverFocus = FocusNode();
  late _Directory _directory;
  bool _receive = false;
  bool _showRegistration = false;
  String? _addressError;
  String? _saveError;

  @override
  void initState() {
    super.initState();
    final saved = widget.bridge.state;
    final server = saved.serverUrl.trim();
    _directory = server.isEmpty
        ? _Directory.none
        : server == kYqBuiltinServerUrl
        ? _Directory.builtin
        : _Directory.team;
    if (_directory == _Directory.team) {
      _url.text = server;
      _registration.text = saved.registrationCode;
    }
  }

  @override
  void dispose() {
    _serverFocus.dispose();
    _url.dispose();
    _registration.dispose();
    super.dispose();
  }

  void _save() {
    final bridge = widget.bridge;
    final state = bridge.state;
    if (!state.needsAccessSetup ||
        state.service.running ||
        state.session.isActive) {
      return;
    }
    final team = _directory == _Directory.team;
    final server = switch (_directory) {
      _Directory.builtin => kYqBuiltinServerUrl,
      _Directory.none => '',
      _Directory.team => _url.text.trim(),
    };
    if (team && !isDirectoryAddress(server)) {
      setState(() {
        _saveError = null;
        _addressError = '请填写完整的服务器地址，不要包含账号、密码或查询参数';
      });
      _serverFocus.requestFocus();
      return;
    }

    // Persist the selected directory before the engine can start registration.
    // A failed second write leaves setup pending; retry with the same choices.
    final result = bridge.saveNetwork(
      serverUrl: server,
      registrationCode: team ? _registration.text.trim() : '',
    );
    if (!result.ok) {
      setState(() => _saveError = '无法保存目录设置，请检查服务器地址、注册码和本机写入权限。');
      return;
    }
    if (!bridge.state.needsAccessSetup || bridge.state.service.running) return;
    final decision = bridge.setAllowRemote(_receive);
    if (!decision.ok) {
      setState(() => _saveError = '无法保存本机访问权限，请检查设置目录的写入权限后重试。');
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final dark = Theme.of(context).brightness == Brightness.dark;
    final width = MediaQuery.sizeOf(context).width;
    final wide = width >= 850;
    final inset = width < 450 ? 12.0 : 30.0;
    final content = Padding(
      padding: EdgeInsets.all(width < 450 ? 18 : 34),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (!wide) ...[const YqBrandLogo(), const SizedBox(height: 22)],
          Text(
            '设置这台设备',
            style: TextStyle(
              fontSize: 23,
              fontWeight: FontWeight.w800,
              color: p.textPrimary,
            ),
          ),
          const SizedBox(height: 6),
          _detail('稍后可在「远程协助」中更改本机访问权限。', p),
          const SizedBox(height: 22),
          _choice(
            false,
            Icons.north_east_rounded,
            '仅连接其他设备',
            '可以发起连接，不接收远程访问请求。',
            p,
          ),
          const SizedBox(height: 10),
          _choice(
            true,
            Icons.sync_alt_rounded,
            '也允许他人连接本机',
            '通过验证码或本机确认授权。只向信任的人提供验证码。',
            p,
          ),
          const SizedBox(height: 24),
          Text(
            '目录服务器',
            style: TextStyle(
              fontSize: 15,
              fontWeight: FontWeight.w700,
              color: p.textPrimary,
            ),
          ),
          const SizedBox(height: 10),
          YqSegmentedPills<_Directory>(
            value: _directory,
            expand:
                width >= 450 &&
                MediaQuery.textScalerOf(context).scale(13) <= 17,
            onChanged: (value) => setState(() {
              _directory = value;
              _showRegistration = false;
              _addressError = _saveError = null;
            }),
            options: const [
              YqPillOption(value: _Directory.builtin, label: '内置服务'),
              YqPillOption(value: _Directory.team, label: '团队自建'),
              YqPillOption(value: _Directory.none, label: '不使用'),
            ],
          ),
          const SizedBox(height: 12),
          if (_directory == _Directory.team) ...[
            TextField(
              key: const Key('setup_server_url'),
              controller: _url,
              focusNode: _serverFocus,
              keyboardType: TextInputType.url,
              textInputAction: TextInputAction.next,
              autocorrect: false,
              enableSuggestions: false,
              onChanged: (_) => setState(() {
                _registration.clear();
                _showRegistration = false;
                _addressError = _saveError = null;
              }),
              decoration: InputDecoration(
                labelText: '团队服务器地址',
                hintText: 'https://desk.example.com',
                errorText: _addressError,
                errorMaxLines: 4,
                prefixIcon: const Icon(Icons.dns_outlined, size: 19),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              key: const Key('setup_registration'),
              controller: _registration,
              obscureText: !_showRegistration,
              textInputAction: TextInputAction.next,
              autocorrect: false,
              enableSuggestions: false,
              onChanged: (_) {
                if (_saveError != null) setState(() => _saveError = null);
              },
              decoration: InputDecoration(
                labelText: '团队注册码（可选）',
                prefixIcon: const Icon(Icons.key_rounded, size: 19),
                suffixIcon: IconButton(
                  key: const Key('setup_toggle_registration'),
                  tooltip: _showRegistration ? '隐藏注册码' : '显示注册码',
                  onPressed: () =>
                      setState(() => _showRegistration = !_showRegistration),
                  icon: Icon(
                    _showRegistration
                        ? Icons.visibility_off_outlined
                        : Icons.visibility_outlined,
                    size: 20,
                  ),
                ),
              ),
            ),
            const SizedBox(height: 10),
            _detail(
              _url.text.trim().startsWith('http://')
                  ? 'HTTP 不会加密注册码。请向管理员索取 HTTPS 地址。'
                  : '请使用管理员提供的地址和注册码。修改地址会清除注册码。',
              p,
            ),
          ] else
            _detail(
              _directory == _Directory.builtin
                  ? '将向 desktop.homedns.net 注册设备，使用 9 位设备 ID 连接。'
                  : '不向目录服务器注册。可通过局域网发现或直连票据连接。',
              p,
            ),
          if (_saveError != null) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              kind: YqNetworkStatusKind.error,
              message: _saveError!,
            ),
          ],
          const SizedBox(height: 24),
          FilledButton.icon(
            key: const Key('setup_finish'),
            style: FilledButton.styleFrom(minimumSize: const Size(0, 48)),
            onPressed: _save,
            icon: Icon(
              _receive
                  ? Icons.verified_user_outlined
                  : Icons.arrow_forward_rounded,
              size: 18,
            ),
            label: Text(_receive ? '允许远控并进入' : '保存并进入'),
          ),
        ],
      ),
    );

    return Scaffold(
      key: const Key('access_setup'),
      body: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
            padding: EdgeInsets.all(inset),
            child: Container(
              constraints: BoxConstraints(maxWidth: wide ? 920 : 550),
              decoration: BoxDecoration(
                color: p.cardBg,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(20),
              ),
              child: wide
                  ? IntrinsicHeight(
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          Expanded(flex: 4, child: _welcome(p, dark)),
                          Expanded(flex: 6, child: content),
                        ],
                      ),
                    )
                  : content,
            ),
          ),
        ),
      ),
    );
  }

  Widget _welcome(YqPalette p, bool dark) => DecoratedBox(
    decoration: BoxDecoration(
      borderRadius: const BorderRadius.horizontal(left: Radius.circular(19)),
      gradient: LinearGradient(
        begin: Alignment.topLeft,
        end: Alignment.bottomRight,
        colors: [p.cardSubtleBg, p.navActiveBg],
      ),
    ),
    child: Padding(
      padding: const EdgeInsets.all(32),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisAlignment: MainAxisAlignment.spaceBetween,
        children: [
          const YqBrandLogo(),
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 20),
            child: Center(
              child: FittedBox(
                child: SizedBox(
                  width: 258,
                  height: 258,
                  child: Transform.scale(
                    scale: 1.55,
                    child: Center(
                      child: CustomPaint(
                        size: const Size(146, 166),
                        painter: YqDeviceLinkArtwork(dark),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
          Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                '欢迎使用 YQdesk',
                style: TextStyle(
                  color: p.textPrimary,
                  fontSize: 23,
                  fontWeight: FontWeight.w800,
                ),
              ),
              const SizedBox(height: 8),
              _detail('同一局域网优先直连，跨网使用 GNB。连接后可查看实际线路。', p),
            ],
          ),
        ],
      ),
    ),
  );

  Widget _detail(String text, YqPalette p) => Text(
    text,
    style: TextStyle(color: p.textSecondary, fontSize: 13, height: 1.55),
  );

  Widget _choice(
    bool receive,
    IconData icon,
    String label,
    String detail,
    YqPalette p,
  ) {
    final selected = _receive == receive;
    return Semantics(
      selected: selected,
      button: true,
      inMutuallyExclusiveGroup: true,
      child: Material(
        color: selected ? p.navActiveBg : p.cardBg,
        shape: RoundedRectangleBorder(
          side: BorderSide(
            color: selected ? p.navActiveBorder : p.borderStrong,
          ),
          borderRadius: BorderRadius.circular(12),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          key: Key(receive ? 'setup_receive' : 'setup_outgoing'),
          onTap: () => setState(() => _receive = receive),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
            child: Row(
              children: [
                Icon(
                  icon,
                  size: 21,
                  color: selected ? p.navActiveFg : p.textSecondary,
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        label,
                        style: TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w700,
                          color: p.textPrimary,
                        ),
                      ),
                      const SizedBox(height: 4),
                      _detail(detail, p),
                    ],
                  ),
                ),
                const SizedBox(width: 10),
                Icon(
                  selected
                      ? Icons.check_circle_rounded
                      : Icons.radio_button_unchecked,
                  size: 19,
                  color: selected ? p.navActiveFg : p.textMuted,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
