//! UI 线程句柄：组件只在界面线程上创建，工作线程只持有 `slint::Weak`；
//! 更新一律走界面线程——在界面线程上直接调，在别的线程上用
//! `slint::invoke_from_event_loop` 排队。

use std::thread::ThreadId;

// build.rs 分别编译两个 .slint 文件；`slint::include_modules!()` 只包含
// 最后一次 compile 的输出（`SLINT_INCLUDE_GENERATED` 只有一份），所以按
// 文件名逐个包含生成的代码。
include!(concat!(env!("OUT_DIR"), "/main_window.rs"));
include!(concat!(env!("OUT_DIR"), "/stream_window.rs"));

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
        Ok(Self {
            weak: component.as_weak(),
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

    /// 显示窗口。窗口已被丢弃时返回错误。
    pub fn show(&self) -> Result<(), slint::PlatformError> {
        let window = self.weak.upgrade().ok_or_else(closed_window)?;
        window.show()
    }

    fn dispatch(&self, apply: impl FnOnce(&MainWindow) + Send + 'static) {
        if std::thread::current().id() == self.ui_thread {
            if let Some(window) = self.weak.upgrade() {
                apply(&window);
            }
        } else {
            let weak = self.weak.clone();
            // 事件循环已退出时更新会被丢弃：窗口都没了，更新没有意义。
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply(&window);
                }
            });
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
        Ok(Self {
            weak: component.as_weak(),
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
            }
        } else {
            let weak = self.weak.clone();
            // 事件循环已退出时更新会被丢弃：窗口都没了，更新没有意义。
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply(&window);
                }
            });
        }
    }
}

fn closed_window() -> slint::PlatformError {
    slint::PlatformError::Other("窗口已被丢弃".into())
}
