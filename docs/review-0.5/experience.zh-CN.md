# YQdesk 0.5 界面与交互设计评审

**常用设备从「GNB 内网」进入，临时帮忙从「远程协助」进入。** 两条路径最后都应让用户看清连接的是谁、自己能做什么、当前走哪条线路。

对照 [OpenRemote 固定版本 cde297e](https://github.com/pepedd864/open-remote/tree/cde297effcdcad1f51556e9c8cffcb93df3fd3d2) 和 YQdesk 工作树进行静态审查，未运行上游应用。下文将本轮已接入的导航与后续设计建议分开，实际可用性仍需实机验证。

## 入口与用户旅程

本轮 [主导航](../../app_flutter/lib/src/screens/home_shell.dart#L16) 已加入「GNB 内网」，手机底栏简称「内网」。[初始选页](../../app_flutter/lib/src/screens/home_shell.dart#L54)依据平台能力和已保存的「专网优先」偏好，配置操作[跳转到原设置页](../../app_flutter/lib/src/screens/settings_screen.dart#L46)。保留首次访问设置流程，避免新用户误以为必须先建专网才能发起协助。

| 用户想做什么 | OpenRemote 的做法 | YQdesk 0.5 建议 |
| --- | --- | --- |
| 第一次打通两台机器 | [局域网配对](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/lan_ui.dart#L378-L467)分别处理搜索中、发现失败、无设备和地址连接失败，取消与重试留在原位置。 | 借鉴每个状态给出下一步的做法。GNB 页先回答本机能否组网，再列对端。缺组件提供安装指引，未配置跳转设置，已启动但无对端时提示在另一台设备加入同一专网，并提供刷新。普通局域网发现单独标识。 |
| 再次连接办公室电脑 | [手机设备页](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/device_list.dart#L39-L81)按在线与离线分组，单独标记忙碌。 | GNB 页将当前内网可达的设备排在前面。已知身份的设备按稳定标识合并，设备名相同不能据此合并。首行显示备注和连接动作，次行显示内网状态。IP 与复制按钮放到详情。「我的设备」保留[搜索、标签和唤醒筛选](../../app_flutter/lib/src/screens/devices_screen.dart#L421)。 |
| 临时协助或只看屏幕 | [协助页](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/assist.dart#L543-L562)将控制和观看分开，复制分享后[短暂显示完成状态](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/assist.dart#L167-L179)。 | 保留[粘贴分享信息](../../app_flutter/lib/src/screens/assist_screen.dart#L123)与[权限选择](../../app_flutter/lib/src/screens/assist_screen.dart#L1376)。同屏清晰区分「分享本机」和「连接对方」，主按钮跟随权限改名。验证码错误后保留设备 ID 和所选权限，焦点回到验证码。 |

## P0　连接反馈必须可信

首轮已修复。旧版每隔 520 毫秒推进一步，等约 1.56 秒就可能显示“硬解管线就绪”，还会从设备名和通知文字推断内网。[连接过渡层](../../app_flutter/lib/src/widgets/connect_transition_overlay.dart#L48)现在只在等候 8 秒后给出排查建议，[线路提示](../../app_flutter/lib/src/widgets/connect_transition_overlay.dart#L90)读取结构化路径。缺少证据时显示“正在确认线路”。[回归测试](../../app_flutter/test/v4_ux_stage_motion_test.dart)覆盖长时间等候、取消、重连和显式提示。

OpenRemote 的[重连提示](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/reconnect.dart#L226-L280)用计时器控制提示何时出现、何时补充说明，并标注读屏动态区域。建议 YQdesk 把同一原则用于连接与重连。

- 首行固定显示目标设备，次行显示已确认的进度。缺少明确事件时只写“正在连接”，等待变长后补充检查建议，始终保留取消和 Esc。
- 探测成功时设备行可写“内网可用”。会话顶部按[已选线路](media.zh-CN.md)显示“正在使用 GNB 内网”或“正在使用中继”。若中继会话具备切换条件，在原位置提供“切换到内网”，切换成功后再更新线路名。
- 失败后在目标旁显示原因和一个可执行动作。例如“对方未响应，请确认设备已开机”配“重试”。保留筛选条件和列表滚动位置，重试成功后清除旧提示。

## P1　统一控件和输入行为

**视觉层级。** OpenRemote 将[设备行](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/packages/openremote_ui/lib/src/components/device.dart#L333-L413)、[悬停、焦点与键盘激活](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/packages/openremote_ui/lib/src/components/pressable.dart#L54-L93)和[平台尺寸规则](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/packages/openremote_ui/lib/src/foundation/metrics.dart#L80-L100)分开。建议沿用 YQdesk [明暗主题](../../app_flutter/lib/src/theme/yq_theme.dart#L64)，把设备行、线路标记和带操作的状态提示统一到三个页面。品牌色突出主要操作，状态用图标和文字共同表达。连接和更多菜单分别获得焦点，触发菜单时不能连带发起连接。

**桌面键鼠。** 借鉴[工具栏按宽度收纳](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/session/session_toolbar.dart#L51-L75)及[退出指针锁时释放按键](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/remote_screen_input.dart#L104-L158)。建议窄窗口优先保留设备名、实际线路、只读提示和断开，画质、文件、终端放到更多菜单。沿用[失焦释放逻辑](../../app_flutter/lib/src/screens/stream_screen.dart#L195)，工具栏输入框获取焦点后，输入只作用于本地。

**手机触摸。** 参考[手势分流](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/phone_session_stage.dart#L492-L541)和[修饰键复位](https://github.com/pepedd864/open-remote/blob/cde297effcdcad1f51556e9c8cffcb93df3fd3d2/apps/openremote/lib/pages/phone_session_input.dart#L223-L259)。YQdesk 已有[指针与直点两种模式](../../app_flutter/lib/src/widgets/touch_trackpad_layer.dart#L9)。建议切换时就地提示“指针模式，双指滚动”或“直点模式，双指缩放”。[虚拟键盘](../../app_flutter/lib/src/screens/stream_screen.dart#L605)只在 Android、iOS 可控制会话中提供。桌面缩窗只改变排版。

## 建议验收场景

1. **无事件等待。** 固定连接状态并推进模拟时钟 10 秒，确认没有虚构阶段或线路，取消只触发一次，读屏软件不重复播报计时。
2. **设备与线路变化。** 让同一设备同时被账号与局域网发现，先走中继再打通 GNB。设备行保持唯一且焦点不跳，切换前后能分别读出实际线路。
3. **输入与布局。** 在 320 宽手机、手机横屏和桌面 760 宽断点两侧检查大字体、长设备名、明暗主题。仅用键盘完成选设备、只读连接、取消。按住 Ctrl 或拖拽时切出窗口，返回后确认没有按键或鼠标残留。手机收起输入法后，键盘开关和可视画面同步恢复。
