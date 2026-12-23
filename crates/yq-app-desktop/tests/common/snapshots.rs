//! 主窗口截图与像素断言的共用脚手架（`ui_snapshots`、`ui_file_window` 经
//! `#[path]` 挂进各自的测试二进制，不进 `common/mod.rs`，免得进程类测试
//! 目标也编译渲染这一套）。
//!
//! 与 `ui_stream_headless.rs` 同一纪律：Slint 平台是进程全局且线程亲和的，
//! 一个测试二进制只起一个平台，全部断言在一个专用界面线程上排队跑。
//! 渲染用 `MinimalSoftwareWindow` + `SoftwareRenderer::render`（Slint 自己
//! 的测试同款）：渲染进预乘 RGBA 的行缓冲，再转成非预乘的
//! `SharedPixelBuffer<Rgba8Pixel>` 供断言与 PNG。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Once, OnceLock};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel as _,
};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// 快照的逻辑尺寸（参考主窗口的比例，1000×700）。
pub const WIDTH: u32 = 1000;
pub const HEIGHT: u32 = 700;

/// 每次建组件给一个新的最小软件窗口（`RepaintBufferType::NewBuffer`：每次
/// 渲染整幅画面，不依赖脏区累计）。窗口列表留在 `Rc` 里：平台本体被
/// `set_platform` 装走，测试要从同一份列表里取组件用的窗口来渲染。
struct Headless {
    windows: RefCell<Vec<Rc<MinimalSoftwareWindow>>>,
}

impl Headless {
    fn create_window_adapter_impl(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.create_window_adapter_impl()
    }
}

// 平台的线程本地句柄：与被 `set_platform` 装走的那份共享同一个窗口列表。
thread_local! {
    static HEADLESS: RefCell<Option<Rc<Headless>>> = const { RefCell::new(None) };
}

/// 首次调用时装好平台（幂等）。只能从界面线程调。
fn ensure_platform() {
    static START: Once = Once::new();
    START.call_once(|| {
        let headless = Rc::new(Headless {
            windows: RefCell::new(Vec::new()),
        });
        HEADLESS.with(|slot| *slot.borrow_mut() = Some(headless.clone()));
        struct Proxy(Rc<Headless>);
        impl Platform for Proxy {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                self.0.create_window_adapter_impl()
            }
        }
        slint::platform::set_platform(Box::new(Proxy(headless))).unwrap();
    });
}

/// 最近一次创建组件用的窗口（组件按顺序建，列表最后一个就是当前那个）。
pub fn last_window() -> Rc<MinimalSoftwareWindow> {
    HEADLESS.with(|slot| {
        slot.borrow()
            .as_ref()
            .expect("平台已随界面线程装好")
            .windows
            .borrow()
            .last()
            .cloned()
            .expect("先建组件再取窗口")
    })
}

/// Slint 的平台及其窗口都属于一个线程。每个测试把闭包交给那个线程执行并
/// 等结果：断言失败只挂自己那个测试，线程消失也不等出无限期。
pub fn on_ui_thread(body: impl FnOnce() + Send + 'static) {
    static JOBS: OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    static START: Once = Once::new();
    START.call_once(|| {
        let (sender, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        JOBS.set(sender).unwrap();
        std::thread::spawn(move || {
            ensure_platform();
            for job in jobs {
                job();
            }
        });
    });
    let (done, finished) = mpsc::channel::<Result<(), String>>();
    JOBS.get()
        .unwrap()
        .send(Box::new(move || {
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).map_err(|payload| {
                    if let Some(text) = payload.downcast_ref::<&str>() {
                        (*text).to_string()
                    } else if let Some(text) = payload.downcast_ref::<String>() {
                        text.clone()
                    } else {
                        "the UI thread panicked".to_string()
                    }
                });
            let _ = done.send(outcome);
        }))
        .unwrap();
    if let Err(message) = finished.recv().unwrap() {
        panic!("{message}");
    }
}

/// 预乘字节还原成非预乘（alpha 为 0 时全 0；255 时不损坏）。
fn unpremultiply(value: u8, alpha: u8) -> u8 {
    match alpha {
        0 => 0,
        255 => value,
        a => ((value as u32 * 255 + a as u32 / 2) / a as u32) as u8,
    }
}

/// 把当前组件渲染成非预乘的 RGBA 缓冲。窗口必须请求过重绘（show 或改属性
/// 之后就是），没请求说明状态没变，渲染出来的不是这轮状态。
pub fn render(window: &MinimalSoftwareWindow) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buffer = vec![PremultipliedRgbaColor::from_rgb(0, 0, 0); (WIDTH * HEIGHT) as usize];
    let drawn = window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, WIDTH as usize);
    });
    assert!(drawn, "窗口没有待渲染的重绘：截图不是这一轮状态");
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(WIDTH, HEIGHT);
    for (destination, source) in out.make_mut_slice().iter_mut().zip(buffer.iter()) {
        *destination = Rgba8Pixel {
            r: unpremultiply(source.red, source.alpha),
            g: unpremultiply(source.green, source.alpha),
            b: unpremultiply(source.blue, source.alpha),
            a: source.alpha,
        };
    }
    out
}

/// `YQ_UI_SNAPSHOT_DIR` 指向的目录；未设置时返回 None（测试照常断言，只是
/// 不写 PNG）。
pub fn snapshot_dir() -> Option<PathBuf> {
    std::env::var_os("YQ_UI_SNAPSHOT_DIR").map(PathBuf::from)
}

/// 把缓冲写成 PNG。失败即测试失败：截图是给控制器看的，写不出来不能假装
/// 写过。目录不存在就建（第一次运行时 `YQ_UI_SNAPSHOT_DIR` 可能还没有）。
pub fn save_png(dir: &Path, name: &str, buffer: &SharedPixelBuffer<Rgba8Pixel>) {
    std::fs::create_dir_all(dir).expect("创建截图目录失败");
    let file = std::fs::File::create(dir.join(name)).expect("创建截图文件失败");
    let mut encoder = png::Encoder::new(file, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("写 PNG 头失败");
    writer
        .write_image_data(buffer.as_bytes())
        .expect("写 PNG 像素失败");
}

/// 数值在 `tolerance` 内与 `(r, g, b)` 相符的像素个数（只数 x < `max_x` 的
/// 那部分；`None` 数整幅）。容差覆盖抗锯齿的边缘，内部像素都是准色。
pub fn count_color(
    buffer: &SharedPixelBuffer<Rgba8Pixel>,
    r: u8,
    g: u8,
    b: u8,
    tolerance: u8,
    max_x: Option<u32>,
) -> usize {
    let limit_x = max_x.unwrap_or(WIDTH);
    count_color_in(buffer, (0, limit_x, 0, HEIGHT), (r, g, b), tolerance)
}

/// 同 [`count_color`]，但数一个矩形区域（左闭右开，`(x0, x1, y0, y1)`）里
/// 颜色 `(r, g, b)` 容差内的像素。
pub fn count_color_in(
    buffer: &SharedPixelBuffer<Rgba8Pixel>,
    region: (u32, u32, u32, u32),
    color: (u8, u8, u8),
    tolerance: u8,
) -> usize {
    let (x0, x1, y0, y1) = region;
    let (r, g, b) = color;
    buffer
        .as_slice()
        .iter()
        .enumerate()
        .filter(|(index, pixel)| {
            let x = (index % WIDTH as usize) as u32;
            let y = (index / WIDTH as usize) as u32;
            x >= x0
                && x < x1
                && y >= y0
                && y < y1
                && pixel.r.abs_diff(r) <= tolerance
                && pixel.g.abs_diff(g) <= tolerance
                && pixel.b.abs_diff(b) <= tolerance
        })
        .count()
}

/// 两个缓冲是否逐字节相等（只比像素）。
pub fn buffers_equal(a: &SharedPixelBuffer<Rgba8Pixel>, b: &SharedPixelBuffer<Rgba8Pixel>) -> bool {
    a.as_bytes() == b.as_bytes()
}
