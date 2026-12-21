//! UI 线程句柄：组件只在界面线程上创建，工作线程只持有 `slint::Weak`；
//! 更新一律走界面线程——在界面线程上直接调，在别的线程上用
//! `slint::invoke_from_event_loop` 排队。

use std::cell::RefCell;
use std::thread::ThreadId;

// build.rs 分别编译两个 .slint 文件；`slint::include_modules!()` 只包含
// 最后一次 compile 的输出（`SLINT_INCLUDE_GENERATED` 只有一份），所以按
// 文件名逐个包含生成的代码。
include!(concat!(env!("OUT_DIR"), "/main_window.rs"));
include!(concat!(env!("OUT_DIR"), "/stream_window.rs"));

// Slint 在最后一个强引用释放时销毁组件，而句柄按约定只持有 `slint::Weak`
// （组件句柄不是 `Send`，不能放进可跨线程 move 的句柄里）。把强引用留在
// 创建组件的界面线程的线程本地存储里：组件与界面线程同寿，工作线程里的
// `Weak::upgrade` 才有东西可升级。
thread_local! {
    static MAIN_WINDOW_KEEP_ALIVE: RefCell<Vec<MainWindow>> = const { RefCell::new(Vec::new()) };
    static STREAM_WINDOW_KEEP_ALIVE: RefCell<Vec<StreamWindow>> = const { RefCell::new(Vec::new()) };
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

    /// 设置票据文本。
    pub fn set_ticket(&self, value: String) {
        self.dispatch(move |window| window.set_ticket(value.into()));
    }

    /// 设置状态行。
    pub fn set_status(&self, value: String) {
        self.dispatch(move |window| window.set_status(value.into()));
    }

    /// 设置明细行。
    pub fn set_detail(&self, value: String) {
        self.dispatch(move |window| window.set_detail(value.into()));
    }

    /// 显示/收起授权提示面板（为真时窗口换成提示，票据组隐藏）。
    pub fn set_prompting(&self, value: bool) {
        self.dispatch(move |window| window.set_prompting(value));
    }

    /// 设置授权提示的正文（谁在连、要什么权限）。
    pub fn set_prompt_text(&self, value: String) {
        self.dispatch(move |window| window.set_prompt_text(value.into()));
    }

    /// 注册“复制”按钮回调。在界面线程上调用。
    pub fn on_copy_ticket(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_copy_ticket(callback));
    }

    /// 注册“重新生成”按钮回调。在界面线程上调用。
    pub fn on_new_ticket(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_new_ticket(callback));
    }

    /// 注册“断开”按钮回调。在界面线程上调用。
    pub fn on_disconnect(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_disconnect(callback));
    }

    /// 注册“允许控制”按钮回调。在界面线程上调用。
    pub fn on_allow_control(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_allow_control(callback));
    }

    /// 注册“仅允许观看”按钮回调。在界面线程上调用。
    pub fn on_allow_view(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_allow_view(callback));
    }

    /// 注册“拒绝”按钮回调。在界面线程上调用。
    pub fn on_reject(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_reject(callback));
    }

    /// 显示窗口。窗口已被丢弃时返回错误。
    pub fn show(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.show()
    }

    fn dispatch(&self, apply: impl FnOnce(&MainWindow) + Send + 'static) {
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

    /// 用物理像素设置窗口尺寸。
    pub fn set_physical_size(&self, width: u32, height: u32) {
        self.dispatch(move |window| {
            window
                .window()
                .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
                    width,
                    height,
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

fn closed_window() -> slint::PlatformError {
    slint::PlatformError::Other("窗口已被丢弃".into())
}
