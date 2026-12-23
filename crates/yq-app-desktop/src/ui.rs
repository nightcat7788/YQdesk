//! UI 线程句柄：组件只在界面线程上创建，工作线程只持有 `slint::Weak`；
//! 更新一律走界面线程——在界面线程上直接调，在别的线程上用
//! `slint::invoke_from_event_loop` 排队。

use std::cell::RefCell;
use std::thread::ThreadId;

use yq_core::settings::CodeRefresh;

// build.rs 分别编译三个 .slint 文件；`slint::include_modules!()` 只包含
// 最后一次 compile 的输出（`SLINT_INCLUDE_GENERATED` 只有一份），所以按
// 文件名逐个包含生成的代码。
include!(concat!(env!("OUT_DIR"), "/main_window.rs"));
include!(concat!(env!("OUT_DIR"), "/stream_window.rs"));
include!(concat!(env!("OUT_DIR"), "/file_window.rs"));

// Slint 在最后一个强引用释放时销毁组件，而句柄按约定只持有 `slint::Weak`
// （组件句柄不是 `Send`，不能放进可跨线程 move 的句柄里）。把强引用留在
// 创建组件的界面线程的线程本地存储里：组件与界面线程同寿，工作线程里的
// `Weak::upgrade` 才有东西可升级。
thread_local! {
    static MAIN_WINDOW_KEEP_ALIVE: RefCell<Vec<MainWindow>> = const { RefCell::new(Vec::new()) };
    static STREAM_WINDOW_KEEP_ALIVE: RefCell<Vec<StreamWindow>> = const { RefCell::new(Vec::new()) };
    // 文件窗口是每会话一个（Task 10 的 attach/close 生命周期），不是单例：
    // 只攥着最近的一个（评审 S3），新会话建窗时顶掉旧的，关闭的会话不再
    // 攒着看不见的活组件。
    static FILE_WINDOW_KEEP_ALIVE: RefCell<Option<FileWindow>> = const { RefCell::new(None) };
}

/// 被控端主窗口的句柄。`Send`：只持有 `slint::Weak` 和界面线程 id，
/// 可以 move 到工作线程；`set_*` 可以从任意线程调用。
#[derive(Clone)]
pub struct MainWindowHandle {
    weak: slint::Weak<MainWindow>,
    ui_thread: ThreadId,
}

impl MainWindowHandle {
    /// 在界面线程上创建组件并返回句柄。
    pub fn new() -> Result<Self, slint::PlatformError> {
        let component = MainWindow::new()?;
        let weak = component.as_weak();
        MAIN_WINDOW_KEEP_ALIVE.with(|keep_alive| keep_alive.borrow_mut().push(component));
        Ok(Self {
            weak,
            ui_thread: std::thread::current().id(),
        })
    }

    /// 返回组件的弱引用（与 [`StreamWindowHandle::component`] 同一用途：
    /// 回调里要读属性时从这里 upgrade）。
    pub fn component(&self) -> slint::Weak<MainWindow> {
        self.weak.clone()
    }

    /// 设置当前页面："devices" | "assist" | "settings"。
    pub fn set_page(&self, value: String) {
        self.dispatch(move |window| window.set_page(value.into()));
    }

    /// 设置侧边栏「我的设备」的设备列表。收 `Vec` 而不是 `ModelRc`：
    /// `ModelRc` 装着 `Rc`，不能过跨线程的 dispatch（与 `slint::Image`
    /// 同一限制）；模型在界面线程上现建。
    pub fn set_devices(&self, value: Vec<DeviceItem>) {
        self.dispatch(move |window| {
            window.set_devices(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(value),
            )));
        });
    }

    /// 设置选中的设备 id（空串 = 全部设备的空状态）。
    pub fn set_selected_device(&self, value: String) {
        self.dispatch(move |window| window.set_selected_device(value.into()));
    }

    /// 设置窗口级的「本机正在被远程控制」（本机自己的被控会话在进行）。
    /// 与某台设备的 `controlled`（那台设备正被本机控制）是两个事实。
    pub fn set_being_controlled(&self, value: bool) {
        self.dispatch(move |window| window.set_being_controlled(value));
    }

    /// 设置本机名称（侧边栏设备行、设备页与本机信息）。
    pub fn set_device_name(&self, value: String) {
        self.dispatch(move |window| window.set_device_name(value.into()));
    }

    /// 设置本设备的 9 位短 ID。界面按参考每三位隔一个细空格显示；Slint
    /// 表达式切不了字符串，分组在这里做——恰好 9 位数字才加，别的原样。
    pub fn set_device_id(&self, value: String) {
        self.dispatch(move |window| window.set_device_id(group_thin_id(&value).into()));
    }

    /// 设置本设备验证码（遮盖由界面的 code-visible 决定）。
    pub fn set_device_code(&self, value: String) {
        self.dispatch(move |window| window.set_device_code(value.into()));
    }

    /// 显示/遮盖本设备验证码。
    pub fn set_code_visible(&self, value: bool) {
        self.dispatch(move |window| window.set_code_visible(value));
    }

    /// 设置「允许他人远程协助」开关。
    pub fn set_allow_remote(&self, value: bool) {
        self.dispatch(move |window| window.set_allow_remote(value));
    }

    /// 设置票据文本。
    pub fn set_ticket(&self, value: String) {
        self.dispatch(move |window| window.set_ticket(value.into()));
    }

    /// 设置票据行的二维码图。`slint::Image` 不是 `Send`（文件头注释里的
    /// 同款限制），排不进跨线程的 dispatch：只能在界面线程上调用，别的
    /// 线程上调用丢弃并记一条日志。
    pub fn set_ticket_qr(&self, value: slint::Image) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                window.set_ticket_qr(value);
            } else {
                tracing::debug!("UI update skipped: the window is already closed");
            }
        } else {
            tracing::warn!("set_ticket_qr 只能在界面线程上调用，更新被丢弃");
        }
    }

    /// 设置伙伴的设备 ID（输入框，双向）。
    pub fn set_partner_id(&self, value: String) {
        self.dispatch(move |window| window.set_partner_id(value.into()));
    }

    /// 设置伙伴的设备验证码（输入框，双向）。
    pub fn set_partner_code(&self, value: String) {
        self.dispatch(move |window| window.set_partner_code(value.into()));
    }

    /// 设置远程协助页的提示条；空串不显示。
    pub fn set_assist_hint(&self, value: String) {
        self.dispatch(move |window| window.set_assist_hint(value.into()));
    }

    /// 设置状态行。
    pub fn set_status(&self, value: String) {
        self.dispatch(move |window| window.set_status(value.into()));
    }

    /// 设置明细行。
    pub fn set_detail(&self, value: String) {
        self.dispatch(move |window| window.set_detail(value.into()));
    }

    /// 设置产品版本（设置 › 关于）。
    pub fn set_product_version(&self, value: String) {
        self.dispatch(move |window| window.set_product_version(value.into()));
    }

    /// 设置本机别名（设置 › 本机信息 的可编辑行，双向；空 = 用主机名）。
    pub fn set_machine_alias(&self, value: String) {
        self.dispatch(move |window| window.set_machine_alias(value.into()));
    }

    /// 设置自托管服务器的地址（设置 › 网络；空 = 未配置）。
    pub fn set_server_url(&self, value: String) {
        self.dispatch(move |window| window.set_server_url(value.into()));
    }

    /// 设置自托管服务器的注册码（设置 › 网络；低值机密，裁决 R-2A-4——
    /// 只进这行输入框与 settings.json，不进日志）。
    pub fn set_registration_code(&self, value: String) {
        self.dispatch(move |window| window.set_registration_code(value.into()));
    }

    /// 设置局域网发现开关（设置 › 网络，双向；Task 12）。
    pub fn set_lan_discovery(&self, value: bool) {
        self.dispatch(move |window| window.set_lan_discovery(value));
    }

    /// 设置局域网发现的宣告状态行（设置 › 网络；空串不显示）。宣告任务
    /// 每次状态变化时喂（Task 12）。
    pub fn set_discovery_status(&self, value: String) {
        self.dispatch(move |window| window.set_discovery_status(value.into()));
    }

    /// 设置安全页的三档验证方式（验证码连接 / 免密连接 / 双重验证）。
    pub fn set_security_mode(&self, code: bool, prompt: bool, dual: bool) {
        self.dispatch(move |window| {
            window.set_security_auth_code(code);
            window.set_security_auth_prompt(prompt);
            window.set_security_auth_dual(dual);
        });
    }

    /// 设置安全页的验证码换新三选（永不 / 每日 / 每次被控后，互斥）。
    pub fn set_security_refresh(&self, value: CodeRefresh) {
        self.dispatch(move |window| {
            let (never, daily, after) = match value {
                CodeRefresh::Never => (true, false, false),
                CodeRefresh::Daily => (false, true, false),
                CodeRefresh::AfterSession => (false, false, true),
            };
            window.set_security_refresh_never(never);
            window.set_security_refresh_daily(daily);
            window.set_security_refresh_after(after);
        });
    }

    /// 设置访问密码卡片的状态行（修改结果 / 拒绝原因的说明）；空串不显示。
    pub fn set_password_status(&self, value: String) {
        self.dispatch(move |window| window.set_password_status(value.into()));
    }

    /// 设置可信设备名单（设置 › 安全 的列表）。收 `Vec` 而不是 `ModelRc`：
    /// 模型在界面线程上现建（`set_devices` 的同一处理）。
    pub fn set_trusted_devices(&self, value: Vec<TrustedDeviceItem>) {
        self.dispatch(move |window| {
            window.set_trusted_devices(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(value),
            )));
        });
    }

    /// 设置设置的分区："machine" | "general" | "security" | "network" | "about"。
    pub fn set_settings_section(&self, value: String) {
        self.dispatch(move |window| window.set_settings_section(value.into()));
    }

    /// 显示/收起授权提示（模态盖在当前页面上）。
    pub fn set_prompting(&self, value: bool) {
        self.dispatch(move |window| window.set_prompting(value));
    }

    /// 设置授权提示的正文（谁在连、要什么权限）。
    pub fn set_prompt_text(&self, value: String) {
        self.dispatch(move |window| window.set_prompt_text(value.into()));
    }

    /// 是否显示「信任此设备，以后不再询问」（2A 才会提供）。
    pub fn set_trust_offered(&self, value: bool) {
        self.dispatch(move |window| window.set_trust_offered(value));
    }

    /// 设置「信任此设备」复选框的当前值（双向）。
    pub fn set_trust_checked(&self, value: bool) {
        self.dispatch(move |window| window.set_trust_checked(value));
    }

    /// 注册侧边栏页面项（远程协助 / 设置）的回调。在界面线程上调用。
    pub fn on_select_page(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_select_page(callback));
    }

    /// 注册设备行（含全部设备）的回调。在界面线程上调用。
    pub fn on_select_device(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_select_device(callback));
    }

    /// 注册「允许他人远程协助」开关的回调。在界面线程上调用。
    pub fn on_toggle_allow_remote(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_toggle_allow_remote(callback));
    }

    /// 注册眼睛图标（显示验证码）的回调。在界面线程上调用。
    pub fn on_reveal_code(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_reveal_code(callback));
    }

    /// 注册铅笔图标（设置固定验证码，2A）的回调。在界面线程上调用。
    pub fn on_edit_code(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_edit_code(callback));
    }

    /// 注册「复制并分享」（2A）的回调。在界面线程上调用。
    pub fn on_copy_and_share(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_copy_and_share(callback));
    }

    /// 注册票据行「复制」按钮的回调。在界面线程上调用。
    pub fn on_copy_ticket(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_copy_ticket(callback));
    }

    /// 注册票据行「重新生成」按钮的回调。在界面线程上调用。
    pub fn on_new_ticket(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_new_ticket(callback));
    }

    /// 注册「连接」按钮的回调。在界面线程上调用。
    pub fn on_connect(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_connect(callback));
    }

    /// 注册提示条「关闭自动识别」链接的回调。在界面线程上调用。
    pub fn on_dismiss_hint(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_dismiss_hint(callback));
    }

    /// 注册设备页「进入桌面」的回调（参数是设备 id）。在界面线程上调用。
    pub fn on_enter_desktop(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_enter_desktop(callback));
    }

    /// 注册设备页「文件传输」（2B）的回调。在界面线程上调用。
    pub fn on_file_transfer(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_file_transfer(callback));
    }

    /// 注册设备页「更多」的回调。在界面线程上调用。
    pub fn on_device_more(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_device_more(callback));
    }

    /// 注册「断开所有远控」按钮的回调。在界面线程上调用。
    pub fn on_disconnect_all(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_disconnect_all(callback));
    }

    /// 注册设置第二级导航的回调。在界面线程上调用。
    pub fn on_select_settings(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_select_settings(callback));
    }

    /// 注册「允许控制」按钮回调。在界面线程上调用。
    pub fn on_allow_control(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_allow_control(callback));
    }

    /// 注册「仅允许观看」按钮回调。在界面线程上调用。
    pub fn on_allow_view(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_allow_view(callback));
    }

    /// 注册「拒绝」按钮回调。在界面线程上调用。
    pub fn on_reject(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_reject(callback));
    }

    /// 注册「信任此设备」复选框变化的回调（2A）。在界面线程上调用。
    pub fn on_trust_changed(&self, callback: impl Fn(bool) + 'static) {
        self.register(move |window| window.on_trust_changed(callback));
    }

    /// 注册本机别名「保存」按钮的回调（Task 11）。在界面线程上调用。
    pub fn on_save_alias(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_save_alias(callback));
    }

    /// 注册网络分区「保存」按钮的回调（Task 11）。在界面线程上调用。
    pub fn on_save_network(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_save_network(callback));
    }

    /// 注册局域网发现开关变化的回调（Task 12）。在界面线程上调用。
    pub fn on_lan_discovery_changed(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_lan_discovery_changed(callback));
    }

    /// 注册安全页三档开关变化的回调（Task 11）。在界面线程上调用。
    pub fn on_security_mode_changed(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_security_mode_changed(callback));
    }

    /// 注册安全页换新三选的回调（参数是被选的格：0 永不 / 1 每日 /
    /// 2 每次被控后；Task 11）。在界面线程上调用。
    pub fn on_security_refresh_selected(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_security_refresh_selected(callback));
    }

    /// 注册访问密码「修改」按钮的回调（Task 11）。在界面线程上调用。
    pub fn on_change_password(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_change_password(callback));
    }

    /// 注册访问密码「生成」按钮的回调（Task 11）。在界面线程上调用。
    pub fn on_generate_password(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_generate_password(callback));
    }

    /// 注册可信设备「移除」按钮的回调（参数是名单的键：节点 id 的 JSON 串；
    /// Task 11）。在界面线程上调用。
    pub fn on_untrust_device(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_untrust_device(callback));
    }

    /// 注册标题栏「最小化」按钮的回调。在界面线程上调用。
    pub fn on_minimize(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_minimize(callback));
    }

    /// 注册标题栏「关闭」按钮的回调。在界面线程上调用。
    pub fn on_close_window(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_close_window(callback));
    }

    /// 最小化窗口。窗口已被丢弃时无事可做。
    pub fn minimize(&self) {
        self.dispatch(|window| window.window().set_minimized(true));
    }

    /// 隐藏窗口（与原生关闭按钮同一效果：最后一个窗口隐藏后事件循环结束）。
    /// 窗口已被丢弃时返回错误。
    pub fn hide(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.hide()
    }

    /// 显示窗口。窗口已被丢弃时返回错误。
    pub fn show(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.show()
    }

    /// 把闭包排到界面线程上执行（crate 内部用：controlled.rs 的连接看护
    /// 线程经它清理提示；同线程直接调，跨线程走事件循环）。
    pub(crate) fn dispatch(&self, apply: impl FnOnce(&MainWindow) + Send + 'static) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                apply(&window);
            } else {
                tracing::debug!("UI update skipped: the window is already closed");
            }
        } else {
            let weak = self.weak.clone();
            // 事件循环未运行或已退出时更新会被丢弃；必须留下日志，否则丢更新无法排查。
            if let Err(error) = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply(&window);
                }
            }) {
                tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
            }
        }
    }

    fn register(&self, apply: impl FnOnce(&MainWindow)) {
        if let Some(window) = self.weak.upgrade() {
            apply(&window);
        }
    }
}

/// 主控端串流窗口的句柄。`Send`：只持有 `slint::Weak` 和界面线程 id。
#[derive(Clone)]
pub struct StreamWindowHandle {
    weak: slint::Weak<StreamWindow>,
    ui_thread: ThreadId,
}

/// 串流窗口标题条的逻辑高度（`Theme.stream-strip-height` 的 40px；.slint
/// 那边同值，两处要保持一致——stream_window.slint 把 Theme 导出进了生成
/// API，`tests/ui_stream_headless.rs` 读回编译后的 token 钉住这一条）。
/// `set_physical_size` 用它在窗口化模式下把窗口加高一条，画面才保得住
/// 自己的尺寸。
pub const STREAM_STRIP_HEIGHT_LOGICAL: f32 = 40.0;

impl StreamWindowHandle {
    /// 在界面线程上创建组件并返回句柄。
    pub fn new() -> Result<Self, slint::PlatformError> {
        let component = StreamWindow::new()?;
        let weak = component.as_weak();
        STREAM_WINDOW_KEEP_ALIVE.with(|keep_alive| keep_alive.borrow_mut().push(component));
        Ok(Self {
            weak,
            ui_thread: std::thread::current().id(),
        })
    }

    /// 设置统计浮层文本。
    pub fn set_stats(&self, value: String) {
        self.dispatch(move |window| window.set_stats(value.into()));
    }

    /// 设置标题条的连接质量档位："good" | "fair" | "poor"（"" 不画格）。
    pub fn set_signal(&self, value: String) {
        self.dispatch(move |window| window.set_signal(value.into()));
    }

    /// 设置标题条的会话计时（"00:02:01"）。
    pub fn set_session_time(&self, value: String) {
        self.dispatch(move |window| window.set_session_time(value.into()));
    }

    /// 设置全屏状态（窗口属性；操作系统那一半在 stream_panel 的全屏接线里）。
    pub fn set_fullscreen(&self, value: bool) {
        self.dispatch(move |window| window.set_fullscreen(value));
    }

    /// 设置控制中心的列表。`ModelRc` 过不了跨线程的 dispatch（文件头注释里
    /// 的同款限制），而列表只在界面线程上重排（stream_panel.rs 的状态出口）：
    /// 本方法只能在界面线程上调用，别的线程上调用丢弃并记一条日志。
    pub fn set_center_items(&self, value: Vec<CenterItem>) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                window.set_center_items(slint::ModelRc::from(std::rc::Rc::new(
                    slint::VecModel::from(value),
                )));
            } else {
                tracing::debug!("UI update skipped: the window is already closed");
            }
        } else {
            tracing::warn!("set_center_items 只能在界面线程上调用，更新被丢弃");
        }
    }

    /// 显示/收起控制中心菜单（双向）。
    pub fn set_center_shown(&self, value: bool) {
        self.dispatch(move |window| window.set_center_shown(value));
    }

    /// 设置展开子列的一级行 id（"" 全收起，双向）。
    pub fn set_center_open_id(&self, value: String) {
        self.dispatch(move |window| window.set_center_open_id(value.into()));
    }

    /// 注册控制中心的动作回调（行 id, 叶 id 或 ""）。在界面线程上调用。
    pub fn on_center_action(
        &self,
        callback: impl Fn(slint::SharedString, slint::SharedString) + 'static,
    ) {
        self.register(move |window| window.on_center_action(callback));
    }

    /// 注册标题条「最小化」按钮的回调。在界面线程上调用。
    pub fn on_minimize(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_minimize(callback));
    }

    /// 注册标题条「最大化/还原」按钮的回调。在界面线程上调用。
    pub fn on_toggle_maximize(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_toggle_maximize(callback));
    }

    /// 注册标题条「关闭」按钮的回调。在界面线程上调用。
    pub fn on_close_window(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_close_window(callback));
    }

    /// 设置状态文本（画面出来之前居中显示）。
    pub fn set_status(&self, value: String) {
        self.dispatch(move |window| window.set_status(value.into()));
    }

    /// 提示条（画面中断、等待恢复）；空串不显示。
    pub fn set_notice(&self, value: String) {
        self.dispatch(move |window| window.set_notice(value.into()));
    }

    /// 统计面板的文字。
    pub fn set_panel_text(&self, value: String) {
        self.dispatch(move |window| window.set_panel_text(value.into()));
    }

    /// 只读标记。
    pub fn set_read_only(&self, value: bool) {
        self.dispatch(move |window| window.set_read_only(value));
    }

    /// 采集面是否把指针事件交给采集（只读会话关掉）。
    pub fn set_input_enabled(&self, value: bool) {
        self.dispatch(move |window| window.set_input_enabled(value));
    }

    /// 公钥告警的文字；空串不显示。
    pub fn set_pin_alert_text(&self, value: String) {
        self.dispatch(move |window| window.set_pin_alert_text(value.into()));
    }

    /// 把闭包排到界面线程上对组件执行一次（连接之后给窗口接线用）。
    /// 窗口已关、或事件循环没在跑时闭包被丢弃，后者会记一条日志。
    pub fn with_component(&self, apply: impl FnOnce(&StreamWindow) + Send + 'static) {
        self.dispatch(apply);
    }

    /// 注册公钥告警的"信任并连接"。在界面线程上调用。
    pub fn on_trust_key(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_trust_key(callback));
    }

    /// 注册公钥告警的"取消"。在界面线程上调用。
    pub fn on_cancel_key(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_cancel_key(callback));
    }

    fn register(&self, apply: impl FnOnce(&StreamWindow)) {
        if let Some(window) = self.weak.upgrade() {
            apply(&window);
        }
    }

    /// 用物理像素设置窗口尺寸（画面帧的尺寸）。窗口化时标题条要占掉顶部
    /// 一条：窗口加上条高（按当前缩放系数从逻辑像素折算），画面才保得住
    /// 自己的尺寸；全屏时窗口尺寸归操作系统管，这里原样设置。
    pub fn set_physical_size(&self, width: u32, height: u32) {
        self.dispatch(move |window| {
            let strip = if window.get_fullscreen() {
                0.0
            } else {
                STREAM_STRIP_HEIGHT_LOGICAL
            };
            let scale = window.window().scale_factor();
            let window_height = height as f32 + strip * scale;
            window
                .window()
                .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
                    width,
                    height: window_height.round() as u32,
                }));
        });
    }

    /// 返回组件的弱引用（Task 17b 的 `VideoView` 要在界面线程上拿到组件）。
    pub fn component(&self) -> slint::Weak<StreamWindow> {
        self.weak.clone()
    }

    /// 显示窗口。窗口已被丢弃时返回错误。
    pub fn show(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.show()
    }

    fn dispatch(&self, apply: impl FnOnce(&StreamWindow) + Send + 'static) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                apply(&window);
            } else {
                tracing::debug!("UI update skipped: the window is already closed");
            }
        } else {
            let weak = self.weak.clone();
            // 事件循环未运行或已退出时更新会被丢弃；必须留下日志，否则丢更新无法排查。
            if let Err(error) = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply(&window);
                }
            }) {
                tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
            }
        }
    }
}

/// 文件传输窗口的句柄（Task 9）。`Send`：只持有 `slint::Weak` 和界面线程 id，
/// 与 [`StreamWindowHandle`] 同一套 dispatch/register 模式——`set_*` 可以从
/// 任意线程调用，`on_*` 在界面线程上注册。
#[derive(Clone)]
pub struct FileWindowHandle {
    weak: slint::Weak<FileWindow>,
    ui_thread: ThreadId,
}

impl FileWindowHandle {
    /// 在界面线程上创建组件并返回句柄。keep-alive 只攥最近一个
    /// （评审 S3）：文件窗口随会话生灭，新窗顶掉旧窗。
    pub fn new() -> Result<Self, slint::PlatformError> {
        let component = FileWindow::new()?;
        let weak = component.as_weak();
        FILE_WINDOW_KEEP_ALIVE.with(|keep_alive| *keep_alive.borrow_mut() = Some(component));
        Ok(Self {
            weak,
            ui_thread: std::thread::current().id(),
        })
    }

    /// 返回组件的弱引用（测试与回调里要读属性时从这里 upgrade）。
    pub fn component(&self) -> slint::Weak<FileWindow> {
        self.weak.clone()
    }

    // ---- in 属性：每个一个 setter（模型集合收 Vec，模型在界面线程上现建）----

    /// 设置窗口标题行的文字。
    pub fn set_title_text(&self, value: String) {
        self.dispatch(move |window| window.set_title_text(value.into()));
    }

    /// 设置本机浏览器的条目列表。
    pub fn set_local_entries(&self, value: Vec<BrowserEntry>) {
        self.dispatch(move |window| {
            window.set_local_entries(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(value),
            )));
        });
    }

    /// 设置本机当前路径（输入框的显示值）。
    pub fn set_local_path(&self, value: String) {
        self.dispatch(move |window| window.set_local_path(value.into()));
    }

    /// 设置本机列表的加载中标记。
    pub fn set_local_loading(&self, value: bool) {
        self.dispatch(move |window| window.set_local_loading(value));
    }

    /// 设置远程浏览器的条目列表。
    pub fn set_remote_entries(&self, value: Vec<BrowserEntry>) {
        self.dispatch(move |window| {
            window.set_remote_entries(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(value),
            )));
        });
    }

    /// 设置远程当前路径（输入框的显示值）。
    pub fn set_remote_path(&self, value: String) {
        self.dispatch(move |window| window.set_remote_path(value.into()));
    }

    /// 设置远程列表的加载中标记。
    pub fn set_remote_loading(&self, value: bool) {
        self.dispatch(move |window| window.set_remote_loading(value));
    }

    /// 设置传输列表的行。
    pub fn set_transfers(&self, value: Vec<TransferRow>) {
        self.dispatch(move |window| {
            window.set_transfers(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(value),
            )));
        });
    }

    /// 设置传输列表的汇总句（"已发送 N 个文件"）。
    pub fn set_transfer_summary(&self, value: String) {
        self.dispatch(move |window| window.set_transfer_summary(value.into()));
    }

    /// 设置「本机有勾选」（发送 → 按钮的可用位）。
    pub fn set_sending_possible(&self, value: bool) {
        self.dispatch(move |window| window.set_sending_possible(value));
    }

    /// 设置「远程有勾选」（← 发送 按钮的可用位）。
    pub fn set_pulling_possible(&self, value: bool) {
        self.dispatch(move |window| window.set_pulling_possible(value));
    }

    /// 设置本机「返回」按钮的可用位（历史非空才算可用，裁决 R-2B-13）。
    pub fn set_local_can_back(&self, value: bool) {
        self.dispatch(move |window| window.set_local_can_back(value));
    }

    /// 设置远程「返回」按钮的可用位（历史非空才算可用，裁决 R-2B-13）。
    pub fn set_remote_can_back(&self, value: bool) {
        self.dispatch(move |window| window.set_remote_can_back(value));
    }

    // ---- 回调：每个一个 on_*，在界面线程上注册 ----

    /// 注册本机「⟳ 刷新」的回调。在界面线程上调用。
    pub fn on_local_refresh(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_local_refresh(callback));
    }

    /// 注册本机「返回」（沿历史后退）的回调。在界面线程上调用。
    pub fn on_local_back(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_local_back(callback));
    }

    /// 注册本机「上级」的回调。在界面线程上调用。
    pub fn on_local_up(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_local_up(callback));
    }

    /// 注册本机进入目录的回调（参数是行索引）。在界面线程上调用。
    pub fn on_local_enter(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_local_enter(callback));
    }

    /// 注册本机路径输入框编辑的回调。在界面线程上调用。
    pub fn on_local_path_edited(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_local_path_edited(callback));
    }

    /// 注册本机「新建文件夹」的回调。在界面线程上调用。
    pub fn on_local_new_folder(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_local_new_folder(callback));
    }

    /// 注册本机勾选切换的回调（参数是行索引）。在界面线程上调用。
    pub fn on_local_toggle(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_local_toggle(callback));
    }

    /// 注册远程「⟳ 刷新」的回调。在界面线程上调用。
    pub fn on_remote_refresh(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_remote_refresh(callback));
    }

    /// 注册远程「返回」（沿历史后退）的回调。在界面线程上调用。
    pub fn on_remote_back(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_remote_back(callback));
    }

    /// 注册远程「上级」的回调。在界面线程上调用。
    pub fn on_remote_up(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_remote_up(callback));
    }

    /// 注册远程进入目录的回调（参数是行索引）。在界面线程上调用。
    pub fn on_remote_enter(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_remote_enter(callback));
    }

    /// 注册远程路径输入框编辑的回调。在界面线程上调用。
    pub fn on_remote_path_edited(&self, callback: impl Fn(slint::SharedString) + 'static) {
        self.register(move |window| window.on_remote_path_edited(callback));
    }

    /// 注册远程「新建文件夹」的回调。在界面线程上调用。
    pub fn on_remote_new_folder(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_remote_new_folder(callback));
    }

    /// 注册远程勾选切换的回调（参数是行索引）。在界面线程上调用。
    pub fn on_remote_toggle(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_remote_toggle(callback));
    }

    /// 注册「发送 →」的回调。在界面线程上调用。
    pub fn on_send_to_remote(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_send_to_remote(callback));
    }

    /// 注册「← 发送」的回调。在界面线程上调用。
    pub fn on_send_to_local(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_send_to_local(callback));
    }

    /// 注册行内「暂停/继续」的回调（参数是行索引）。在界面线程上调用。
    pub fn on_transfer_pause(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_transfer_pause(callback));
    }

    /// 注册行内「取消」的回调（参数是行索引）。在界面线程上调用。
    pub fn on_transfer_cancel(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_transfer_cancel(callback));
    }

    /// 注册行内「打开位置」的回调（参数是行索引）。在界面线程上调用。
    pub fn on_transfer_open_location(&self, callback: impl Fn(i32) + 'static) {
        self.register(move |window| window.on_transfer_open_location(callback));
    }

    /// 注册「清除完任务」的回调。在界面线程上调用。
    pub fn on_transfer_clear_done(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_transfer_clear_done(callback));
    }

    /// 注册「全部开始」的回调。在界面线程上调用。
    pub fn on_resume_all(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_resume_all(callback));
    }

    /// 注册「全部暂停」的回调。在界面线程上调用。
    pub fn on_pause_all(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_pause_all(callback));
    }

    /// 注册「全部取消」的回调。在界面线程上调用。
    pub fn on_cancel_all(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_cancel_all(callback));
    }

    /// 注册标题行「关闭」的回调。在界面线程上调用。
    pub fn on_close_requested(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_close_requested(callback));
    }

    /// 显示窗口。窗口已被丢弃时返回错误。
    pub fn show(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.show()
    }

    /// 隐藏窗口。窗口已被丢弃时返回错误。
    pub fn hide(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.hide()
    }

    fn register(&self, apply: impl FnOnce(&FileWindow)) {
        if let Some(window) = self.weak.upgrade() {
            apply(&window);
        }
    }

    /// 把闭包排到界面线程上执行：同线程直接调，跨线程走事件循环；窗口已
    /// 关或事件循环没在跑时更新被丢弃并记一条日志。
    fn dispatch(&self, apply: impl FnOnce(&FileWindow) + Send + 'static) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                apply(&window);
            } else {
                tracing::debug!("UI update skipped: the window is already closed");
            }
        } else {
            let weak = self.weak.clone();
            // 事件循环未运行或已退出时更新会被丢弃；必须留下日志，否则丢更新无法排查。
            if let Err(error) = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply(&window);
                }
            }) {
                tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
            }
        }
    }
}

fn closed_window() -> slint::PlatformError {
    slint::PlatformError::Other("窗口已被丢弃".into())
}

/// 9 位短 ID 的显示分组：每三位隔一个细空格（U+2009，参考 §2「293 874 622」）。
/// 只对恰好 9 位数字的串生效（其余原样返回）——本设备 ID 是 2A 提供的，
/// 在那之前输入什么都原样显示。Slint 表达式切不了字符串，分组只能在
/// Rust 这边做（setter 里调）。
fn group_thin_id(raw: &str) -> String {
    let digits = raw.len() == 9 && raw.bytes().all(|b| b.is_ascii_digit());
    if !digits {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut grouped = String::with_capacity(raw.len() + 2 * ' '.len_utf8());
    for (index, chunk) in bytes.as_chunks::<3>().0.iter().enumerate() {
        if index > 0 {
            grouped.push(' ');
        }
        // 每个 3 字节块都是整段 ASCII 数字的一部分，按 ASCII 直取安全。
        grouped.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    grouped
}

#[cfg(test)]
mod ui_tests {
    use super::group_thin_id;

    #[test]
    fn nine_digits_are_grouped_in_threes_with_thin_spaces() {
        assert_eq!(group_thin_id("293874622"), "293 874 622");
    }

    #[test]
    fn anything_else_is_left_alone() {
        assert_eq!(group_thin_id(""), "");
        assert_eq!(group_thin_id("12345678"), "12345678");
        assert_eq!(group_thin_id("1234567890"), "1234567890");
        assert_eq!(group_thin_id("12345678a"), "12345678a");
    }
}
