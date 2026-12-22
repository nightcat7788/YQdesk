//! 主进程串流窗口的无头测试（计划 Task 10，裁决 R-2A-8）：Slint 软件平台
//! （同 `ui_stream_headless`）+ 回环上的真会话 + 注入的假上屏管线——不开
//! 桌面窗口、不渲染真 GPU、全程没有子进程：被控端在测试进程里跑
//! `accept_controller_auth`（自动接受，票据档放行）与假采集/编码的发送管
//! 线，主控端跑 `controller_flow`（串流窗口就建在本进程的软件平台上）。
//! 断言只看假上屏管线写进串流窗口的 `status` 与 `frame`。
//!
//! 跨线程的更新要走事件循环（`ui_handles_cross_thread` 的同一结论），所以
//! 平台线程上跑着 `run_event_loop_until_quit`，看门狗到点收线。

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};

use yq_app_desktop::auth_ui;
use yq_app_desktop::controller::{
    ConnectTarget, ControllerDeps, ControllerUi, PipelineFactory, UiHandoff, controller_flow,
};
use yq_app_desktop::ui::StreamWindowHandle;
use yq_app_desktop::{AppError, ControllerOpts};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::platform::{PlatformError as CorePlatformError, Presenter, VideoTexture};
use yq_core::protocol::{Codec, DisplayInfo, permission};
use yq_core::settings::SettingsFile;
use yq_core::testutil::{FakeCapture, FakeDecoder, FakeEncoder};
use yq_core::ticket::{TICKET_TTL, new_ticket};
use yq_core::transport::controlled::{TicketTokens, VideoOffer, accept_controller_auth};
use yq_core::transport::keys::NodeKey;
use yq_core::transport::{EndpointConfig, build_endpoint};

/// 全程外界：一条真会话（握手 + 首帧 + 统计 tick）只防挂起，不当速度断言。
const TEST_BOUND: Duration = Duration::from_secs(90);
/// 事件循环里单个界面任务的外界。
const UI_JOB_BOUND: Duration = Duration::from_secs(10);
/// 票据令牌（测试夹具，不是机密）。
const TOKEN: [u8; 32] = [0x2A; 32];

/// 假平台：MinimalSoftwareWindow + 一个最小的事件循环（代理队列 + 定时
/// 器）。跨线程的 `invoke_from_event_loop` 要平台提供代理才能进循环——
/// 默认实现会报 NoEventLoopProvider；这里自己实现一对，够测试用（无真
/// 事件源，轮询 1 ms 一次，定时器与动画走 slint 的标准钩子）。
struct Headless;

/// 事件循环的共享队列：代理投递闭包，循环线程排空执行；quit 旗让
/// `run_event_loop` 返回。
struct HeadlessLoop {
    queue: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    signal: std::sync::Condvar,
    quit: std::sync::atomic::AtomicBool,
}

static HEADLESS_LOOP: std::sync::OnceLock<HeadlessLoop> = std::sync::OnceLock::new();

fn headless_loop() -> &'static HeadlessLoop {
    HEADLESS_LOOP.get_or_init(|| HeadlessLoop {
        queue: Mutex::new(Vec::new()),
        signal: std::sync::Condvar::new(),
        quit: std::sync::atomic::AtomicBool::new(false),
    })
}

struct HeadlessProxy;

impl slint::platform::EventLoopProxy for HeadlessProxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        let shared = headless_loop();
        shared
            .quit
            .store(true, std::sync::atomic::Ordering::Relaxed);
        shared.signal.notify_one();
        Ok(())
    }

    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), slint::EventLoopError> {
        let shared = headless_loop();
        shared
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
        shared.signal.notify_one();
        Ok(())
    }
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(HeadlessProxy))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let shared = headless_loop();
        loop {
            // 1. 排空代理队列（跨线程投递的闭包，这里顺序执行）。
            let jobs: Vec<Box<dyn FnOnce() + Send>> = {
                let mut queue = shared
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *queue)
            };
            for job in jobs {
                job();
            }
            // 2. 定时器与动画（slint 的标准钩子；测试不渲染窗口）。
            slint::platform::update_timers_and_animations();
            // 3. 看门狗的退出旗。
            if shared.quit.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(());
            }
            // 4. 小睡一等（1 ms：没有真事件源，投递靠 Condvar 唤醒）。
            let guard = shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = shared.signal.wait_timeout(guard, Duration::from_millis(1));
        }
    }
}

/// 软件平台起在测试自己的线程上，事件循环立即跑起来（跨线程的 `dispatch`
/// 才送得到）；平台就绪有信号，第一个界面任务等信号再发。看门狗线程到点
/// 强制退出循环。整个测试另有 tokio 外界兜底。
fn start_headless_ui() {
    static START: Once = Once::new();
    static UI_READY: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    START.call_once(|| {
        std::thread::Builder::new()
            .name("ui-headless".into())
            .spawn(|| {
                slint::platform::set_platform(Box::new(Headless)).expect("测试：软件平台");
                let _ = UI_READY.set(());
                let _ = slint::run_event_loop_until_quit();
            })
            .expect("测试：界面线程");
        std::thread::Builder::new()
            .name("ui-watchdog".into())
            .spawn(|| {
                std::thread::sleep(TEST_BOUND);
                let _ = slint::quit_event_loop();
            })
            .expect("测试：看门狗线程");
    });
    // 等平台就绪（invoke_from_event_loop 在 set_platform 之前会报
    // NoEventLoopProvider）。轮询 6 s，到点按失败收口。
    for _ in 0..600 {
        if UI_READY.get().is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("测试：软件平台没有在 6 s 内就绪");
}

/// 在界面线程上跑一个任务并取回结果（窗口创建只在界面线程上做）。
fn on_ui<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    start_headless_ui();
    let (tx, rx) = std::sync::mpsc::channel();
    slint::invoke_from_event_loop(move || {
        let _ = tx.send(body());
    })
    .expect("测试：事件循环已在跑");
    rx.recv_timeout(UI_JOB_BOUND)
        .expect("界面任务没有在外界内完成")
}

/// 读串流窗口的状态行（界面线程上现读）。
fn read_status(window: &StreamWindowHandle) -> String {
    on_ui({
        let window = window.clone();
        move || {
            window
                .component()
                .upgrade()
                .map(|ui| ui.get_status().to_string())
                .unwrap_or_default()
        }
    })
}

/// 假上屏器：把“一帧画面”经界面线程写进串流窗口的 `frame` 属性
/// （`slint::Image` 不是 Send，画面字节在界面线程上现建——与被控端票据
/// 二维码的同一处理），并记录（提交, 上屏）时刻供接收管线确认首帧。
struct FrameToWindow {
    window: StreamWindowHandle,
    width: u32,
    height: u32,
    rendered: Mutex<VecDeque<(u64, u64)>>,
}

impl Presenter for FrameToWindow {
    fn present(&mut self, _texture: &VideoTexture) -> Result<u64, CorePlatformError> {
        let submitted = monotonic_ns();
        let (width, height) = (self.width, self.height);
        self.window.with_component(move |ui| {
            let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
            for pixel in buffer.make_mut_slice() {
                *pixel = slint::Rgba8Pixel {
                    r: 0x33,
                    g: 0x66,
                    b: 0x99,
                    a: 255,
                };
            }
            ui.set_frame(slint::Image::from_rgba8(buffer));
        });
        let done = monotonic_ns();
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back((submitted, done));
        Ok(submitted)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }
}

/// 被控端要串流的画面（尺寸任意：握手只对编解码器）。
fn ladder_offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 640,
            height: 480,
        },
        codec: Codec::H264,
        width: 640,
        height: 480,
    }
}

/// 主流程（裁决 R-2A-8）：串流窗口在本进程的软件平台上；被控端自动接受
/// （票据档）+ 假采集/编码发送；主控端 `controller_flow` 用假上屏管线按
/// 票据拨号。断言：status 从「连接中…」变「已连接…」、首帧把 `frame` 置
/// 上、全程没有子进程。
#[tokio::test(flavor = "multi_thread")]
async fn the_stream_window_rides_the_main_process() {
    // —— 被控端：回环端点 + 自动接受（Task 9 评审 F1/R1 后的装配）——
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
        accept: true,
        ..Default::default()
    })
    .await
    .expect("测试：绑定被控端");
    let tokens = TicketTokens::default();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("测试：时钟在 UNIX 纪元之后")
        .as_millis() as u64;
    tokens.insert(TOKEN, now_ms + TICKET_TTL.as_millis() as u64);
    let hooks = auth_ui::auto_accept_hooks(permission::CONTROL);
    let accept = tokio::spawn({
        let controlled = controlled.clone();
        async move { accept_controller_auth(&controlled, ladder_offer(), false, tokens, hooks, 0).await }
    });

    // 票据（主控端拨号用）：真实票据、有效令牌——自动接受只认票据。
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).expect("测试：造票据");
    let ticket_text = ticket.encode_to_string();

    // —— 串流窗口：建在本进程的软件平台上（裁决 R-2A-8：没有子进程）——
    let (window, handoff) = on_ui(|| {
        let window = StreamWindowHandle::new().expect("测试：创建串流窗口");
        // 与 open_stream_window 相同的初值（产品路径由它写；这里就地建窗口，
        // 同一句初值）。
        window.set_status("连接中…".into());
        let handoff = UiHandoff::headless(window.clone()).expect("测试：无头 handoff");
        (window, handoff)
    });
    // 连接前的状态是「连接中…」。
    assert_eq!(read_status(&window), "连接中…", "连接前必须是连接中");

    let gpu = yq_platform_windows::gpu::pick_render_gpu().expect("测试：枚举渲染 GPU");
    let ui = ControllerUi {
        host: yq_app_desktop::controlled::UiHost::detached(),
        window: window.clone(),
        handoff,
        gpu,
        decoder_build: yq_app_desktop::controller::idle_prebuild().expect("测试：占位预建线程"),
        answers: tokio::sync::mpsc::unbounded_channel().1,
    };
    let opts = ControllerOpts {
        target: ConnectTarget::Ticket(ticket_text),
        no_pin: true,
        exit_after_first_frame: true,
        permission: permission::CONTROL,
        in_process: true,
    };
    let deps = ControllerDeps {
        node_key: NodeKey {
            key: iroh::SecretKey::generate(),
            replaced_unreadable: false,
        },
        pins: None,
        directory: None,
        settings: SettingsFile::default(),
    };
    // 假上屏管线：假解码 + 把帧写进 `frame` 属性的假上屏器（同基准形态，
    // 不碰真 GPU 渲染）。会话以 Arc 进来（controller_flow 自己还留着一句
    // 柄）。
    let pipeline: PipelineFactory = {
        let window = window.clone();
        Box::new(move |session, _gpu, _handoff| {
            let welcome = session.welcome();
            let presenter = FrameToWindow {
                window: window.clone(),
                width: u32::from(welcome.width),
                height: u32::from(welcome.height),
                rendered: Mutex::new(VecDeque::new()),
            };
            let receiver = run_receiver(
                session,
                FakeDecoder {
                    delay: Duration::ZERO,
                },
                presenter,
                ReceiverConfig::default(),
            )
            .map_err(|error| AppError::Startup(format!("接收管线：{error}")))?;
            Ok::<ReceiverHandle, AppError>(receiver)
        })
    };

    let flow_task = tokio::spawn(controller_flow(ui, opts, deps, pipeline));

    // 被控端接受后立刻起发送管线（假采集 + 假编码），持续喂帧。
    let outcome = accept
        .await
        .expect("测试：接受任务 panic 了")
        .expect("测试：接受回合失败");
    let yq_core::transport::controlled::AcceptOutcome::Session(session) = outcome else {
        panic!("自动接受必须给出会话，实际 {outcome:?}")
    };
    let session = Arc::new(session);
    let (capture, capture_control) = FakeCapture::new(640, 480);
    let sender = run_sender(
        Arc::clone(&session),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 512,
        },
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: 2000,
            keyframe_interval: 30,
            max_fps: 0,
            adapt: false,
            rebuild_shrinks_frames: true,
        },
    )
    .expect("测试：发送管线");
    let feeding = tokio::spawn(async move {
        let bound = tokio::time::Instant::now() + Duration::from_secs(30);
        while tokio::time::Instant::now() < bound {
            capture_control.push_frame();
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });

    // 首帧确认后 controller_flow 干净收场（exit_after_first_frame 在进程内
    // 模式只当结束条件用，不打印协议行）。
    timeout_flow(flow_task).await;

    // 状态从「连接中…」变「已连接…」。
    let status = read_status(&window);
    assert!(
        status.starts_with("已连接"),
        "串流窗口的 status 必须变「已连接…」，实际是：{status}"
    );
    // 首帧把 frame 属性置上（界面线程上现读；Image::size 是 euclid 的
    // Size2D，宽高是字段）。
    let frame_set = on_ui({
        let window = window.clone();
        move || {
            window
                .component()
                .upgrade()
                .map(|ui| ui.get_frame().size().width > 0)
                .unwrap_or(false)
        }
    });
    assert!(frame_set, "首帧必须把 frame 属性置上");

    feeding.abort();
    sender.stop();
}

/// controller_flow 的有界等待（整个测试的外界）。
async fn timeout_flow(task: tokio::task::JoinHandle<Result<(), AppError>>) {
    tokio::time::timeout(TEST_BOUND, task)
        .await
        .expect("controller_flow 没有在外界内收场")
        .expect("controller_flow 任务 panic 了")
        .expect("controller_flow 以错误收场");
}
