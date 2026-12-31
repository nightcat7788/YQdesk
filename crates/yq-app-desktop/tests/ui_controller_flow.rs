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

use slint::ComponentHandle as _;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};

use std::sync::Arc as StdArc;

use yq_app_desktop::auth_ui;
use yq_app_desktop::controller::{
    BuiltPipeline, ConnectTarget, ControllerDeps, ControllerUi, PipelineFactory, UiHandoff,
    controller_flow,
};
use yq_app_desktop::settings_ui::DirectoryHandle;
use yq_app_desktop::ui::StreamWindowHandle;
use yq_app_desktop::{AppError, ControllerOpts};
use yq_core::clock::monotonic_ns;
use yq_core::directory::{Directory, FakeDirectory};
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::platform::{PlatformError as CorePlatformError, Presenter, VideoTexture};
use yq_core::protocol::RejectReason;
use yq_core::protocol::{Codec, DisplayInfo, permission};
use yq_core::settings::SettingsFile;
use yq_core::testutil::{FakeCapture, FakeDecoder, FakeEncoder};
use yq_core::ticket::{TICKET_TTL, new_ticket};
use yq_core::transport::controlled::{
    AuthHooks, Decision, TicketTokens, VideoOffer, accept_controller_auth,
};
use yq_core::transport::keys::NodeKey;
use yq_core::transport::{EndpointConfig, build_endpoint};
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};

/// 全程外界：一条真会话（握手 + 首帧 + 统计 tick）只防挂起，不当速度断言。
const TEST_BOUND: Duration = Duration::from_secs(90);
/// 关窗收场测试的外界（评审 R-T10-1 的红：修正前流程永远收不了场，这条
/// 外界到点按失败收口，不拖满全程外界）。
const CLOSE_BOUND_POLL: Duration = Duration::from_secs(15);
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

/// 注入的管线不做硬件解码，ControllerUi 仍需要有效的 D3D11 设备。
/// 仅在生产选卡逻辑已穷尽硬件适配器时允许无头测试使用 WARP。
fn fixture_gpu(selected: Result<Gpu, CorePlatformError>) -> Result<Gpu, CorePlatformError> {
    match selected {
        Err(CorePlatformError::Unsupported(reason))
            if reason == "no adapter drives the primary display" =>
        {
            warp_gpu().map_err(|e| CorePlatformError::Other(format!("测试：创建 WARP 设备：{e}")))
        }
        other => other,
    }
}

fn warp_gpu() -> windows::core::Result<Gpu> {
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{D3D11_SDK_VERSION, D3D11CreateDevice};
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIAdapter1, IDXGIDevice};
    use windows::core::Interface;

    let mut device = None;
    let mut context = None;
    // SAFETY: WARP 必须传空适配器。输出槽在调用期间有效，描述取自同一设备。
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_WARP,
            Default::default(),
            Default::default(),
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.expect("WARP 未返回 D3D11 设备");
        let dxgi: IDXGIDevice = device.cast()?;
        let adapter: IDXGIAdapter1 = dxgi.GetAdapter()?.cast()?;
        Ok(Gpu {
            device,
            context: context.expect("WARP 未返回立即上下文"),
            adapter: adapter.GetDesc1()?,
        })
    }
}

#[test]
fn missing_render_adapter_uses_a_working_warp_device() {
    use windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE;
    use yq_platform_windows::gpu::{create_bgra_texture, readback_bytes, upload_bytes};

    let gpu = fixture_gpu(Err(CorePlatformError::Unsupported(
        "no adapter drives the primary display".into(),
    )))
    .expect("无硬件适配器时应能创建 WARP 设备");
    assert_ne!(gpu.adapter.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
    let texture = create_bgra_texture(&gpu.device, 2, 2, Default::default(), Default::default())
        .expect("WARP 应能创建纹理");
    let pixels = [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255];
    upload_bytes(&gpu.context, &texture, &pixels, 8).unwrap();
    assert_eq!(
        readback_bytes(&gpu.context, &texture, 8, 2).unwrap(),
        pixels
    );
}

#[test]
fn fixture_does_not_mask_other_gpu_errors() {
    assert!(matches!(
        fixture_gpu(Err(CorePlatformError::Unsupported("feature level".into()))),
        Err(CorePlatformError::Unsupported(reason)) if reason == "feature level"
    ));
    assert!(matches!(
        fixture_gpu(Err(CorePlatformError::DeviceLost("reset".into()))),
        Err(CorePlatformError::DeviceLost(reason)) if reason == "reset"
    ));
}

fn make_controller_ui(window: StreamWindowHandle, handoff: UiHandoff) -> ControllerUi {
    let gpu = fixture_gpu(pick_render_gpu()).expect("测试：枚举渲染 GPU");
    let (disconnect_tx, disconnect_rx) = tokio::sync::mpsc::unbounded_channel();
    ControllerUi {
        host: yq_app_desktop::controlled::UiHost::detached(),
        window,
        handoff,
        gpu,
        answers: tokio::sync::mpsc::unbounded_channel().1,
        disconnect_tx,
        disconnect_rx,
        disconnecting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

/// 主流程（裁决 R-2A-8）：串流窗口在本进程的软件平台上；被控端的阶梯第
/// 一档只认测试主控端的密钥（评审 S-T10-2：目录拨号走 trusted 档，不是
/// 自动接受——提示档恒拒，谁都不该走到它）+ 假采集/编码发送；主控端
/// `controller_flow` 用假上屏管线按目录短 ID 拨号（brief 的 Directory 目
/// 标整条链：lookup → Dial::Addr → 进程内窗口里的会话）。断言：status 从
/// 「连接中…」变「已连接…」、首帧把 `frame` 置上、全程没有子进程。
#[tokio::test(flavor = "multi_thread")]
async fn the_stream_window_rides_the_main_process() {
    // —— 被控端：回环端点 + 只认测试主控端密钥的 trusted 闭合 ——
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
        accept: true,
        ..Default::default()
    })
    .await
    .expect("测试：绑定被控端");
    let tokens = TicketTokens::default();
    let controller_secret = iroh::SecretKey::generate();
    // 被控端的阶梯钩子（评审 S-T10-2）：第一档只认本测试主控端的密钥——
    // 目录拨号走 trusted 档，不是自动接受；提示档恒拒，谁都不该走到它。
    let allowed = controller_secret.public();
    // 与 crate 内 trusted_closure / 核心 AuthHooks::trusted 同型（计划把这
    // 一型写在签名里，allow 保它逐字；PublicKey 是 Copy，直接 move）。
    #[allow(clippy::type_complexity)]
    let trusted: StdArc<dyn Fn(&iroh::EndpointId) -> Option<u8> + Send + Sync> = {
        StdArc::new(move |id: &iroh::EndpointId| (id == &allowed).then_some(permission::CONTROL))
    };
    let hooks = AuthHooks {
        trusted,
        password: None,
        prompt: Some(Box::new(|_| {
            Box::pin(async { Decision::Reject(RejectReason::Unauthorized) })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
        })),
    };
    let accept = tokio::spawn({
        let controlled = controlled.clone();
        async move { accept_controller_auth(&controlled, ladder_offer(), false, tokens, hooks, 0).await }
    });

    // 目录（假件）：被控测试机注册并发布地址；主控端按短 ID 拨号。
    let controlled_secret = iroh::SecretKey::generate();
    let fake = StdArc::new(FakeDirectory::new());
    fake.register(&controlled_secret, "被控测试机", "windows", "")
        .await
        .expect("测试：注册进假目录");
    fake.publish(&controlled_secret, &controlled.addr)
        .await
        .expect("测试：发布地址");
    let short_id = fake
        .short_id_of(&controlled_secret)
        .expect("测试：被控端短 ID");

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

    let ui = make_controller_ui(window.clone(), handoff);
    let opts = ControllerOpts {
        target: ConnectTarget::Directory {
            short_id,
            code: None,
        },
        no_pin: true,
        exit_after_first_frame: true,
        permission: permission::CONTROL,
        in_process: true,
        files: false,
    };
    let deps = ControllerDeps {
        node_key: NodeKey {
            key: controller_secret,
            replaced_unreadable: false,
        },
        pins: None,
        directory: Some(DirectoryHandle {
            dir: fake,
            secret: iroh::SecretKey::generate(),
        }),
        settings: SettingsFile::default(),
    };
    // 假上屏管线：假解码 + 把帧写进 `frame` 属性的假上屏器（两处测试共用）。
    let pipeline: PipelineFactory = fake_pipeline(&window);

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
            adapt: yq_core::media::send::AdaptMode::Off,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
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

/// 评审 R-T10-1：进程内的 `controller_flow` 在串流窗口的关闭回调被调用时
/// 收场（✕ = 藏起 + 断开；产品接线在 `controller_flow` 里覆盖注册）。本
/// 测试的窗口由测试就地建——没有 `open_stream_window` 的第一次注册，关闭
/// 回调只在 controller_flow 的接线存在时才有：修正前 `invoke_close_window`
/// 是空操作，流程收不了场，这条外界按失败收口（这就是红）。
#[tokio::test(flavor = "multi_thread")]
async fn the_in_process_flow_ends_when_the_stream_window_closes() {
    // —— 被控端：回环端点 + 自动接受（票据档；本测试只要一场会话挂着）——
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
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).expect("测试：造票据");

    let (window, handoff) = on_ui(|| {
        let window = StreamWindowHandle::new().expect("测试：创建串流窗口");
        window.set_status("连接中…".into());
        let handoff = UiHandoff::headless(window.clone()).expect("测试：无头 handoff");
        (window, handoff)
    });
    let ui = make_controller_ui(window.clone(), handoff);
    let opts = ControllerOpts {
        target: ConnectTarget::Ticket(ticket.encode_to_string()),
        no_pin: true,
        // 修正前流程只靠首帧或对端收场：关掉首帧退出，关闭回调是唯一出口。
        exit_after_first_frame: false,
        permission: permission::CONTROL,
        in_process: true,
        files: false,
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
    let flow_task = tokio::spawn(controller_flow(ui, opts, deps, fake_pipeline(&window)));

    // 会话建立（自动接受给出会话），被控端持续喂帧——接收管线活着
    // （running 不掉、连接有流量），「关闭回调」才是流程唯一的出口。
    let outcome = accept
        .await
        .expect("测试：接受任务 panic 了")
        .expect("测试：接受回合失败");
    let yq_core::transport::controlled::AcceptOutcome::Session(session) = outcome else {
        panic!("自动接受必须给出会话")
    };
    let session = Arc::new(session);
    let (capture, capture_control) = yq_core::testutil::FakeCapture::new(640, 480);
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
            adapt: yq_core::media::send::AdaptMode::Off,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
        },
    )
    .expect("测试：发送管线");
    let feeding = tokio::spawn(async move {
        let bound = tokio::time::Instant::now() + CLOSE_BOUND_POLL;
        while tokio::time::Instant::now() < bound {
            capture_control.push_frame();
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });

    // 状态推进到「已连接…」（接线在状态之后一步注册）。
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if read_status(&window).starts_with("已连接") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("状态没有在界内变成「已连接…」");

    // 反复调关闭回调（接线注册完成的时刻不确定，重复调用无害），流程必须
    // 在外界内收场——修正前它收不了场，到点按失败收口（红）。
    let deadline = tokio::time::Instant::now() + CLOSE_BOUND_POLL;
    let mut ended = false;
    while tokio::time::Instant::now() < deadline {
        on_ui({
            let window = window.clone();
            move || {
                if let Some(ui) = window.component().upgrade() {
                    ui.invoke_close_window();
                }
            }
        });
        if flow_task.is_finished() {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        ended,
        "关闭串流窗口没有让进程内流程收场（评审 R-T10-1：✕ 必须藏起并断开）"
    );
    // 收场本身是干净收尾（流程返回 → start_controller_flow 的收尾任务放行
    // single-flight；收尾函数对旗与提示的三件事由 ui_snapshots 的既有测试
    // 钉住）。
    feeding.abort();
    sender.stop();
    timeout_flow(flow_task).await;
}

/// 评审 S-13-1：`Connected` 之后的会话级装配失败（注入的接收管线建不出
/// 来）必须走共享的收尾——串流窗口要被藏起来，流程把注入的错误照旧交回
/// （start_controller_flow 的收尾任务把它摆上主窗口的提示条）。修正前
/// 这条路径从 select 臂里直接 return，收尾全体缺席：show 过的窗口留在
/// 「可见」上（`is_visible` 永远不变假，轮询到点按失败收口——这就是红）。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_session_assembly_still_hides_the_stream_window() {
    // —— 被控端：回环端点 + 自动接受（票据档；本测试只要一场会话挂上）——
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
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).expect("测试：造票据");

    // —— 串流窗口：建好并 show（评审 S-13-1 的可见物：装配失败后必须藏起）——
    let (window, handoff) = on_ui(|| {
        let window = StreamWindowHandle::new().expect("测试：创建串流窗口");
        window.set_status("连接中…".into());
        window.show().expect("测试：显示串流窗口");
        let handoff = UiHandoff::headless(window.clone()).expect("测试：无头 handoff");
        (window, handoff)
    });
    let visible = |window: &StreamWindowHandle| {
        on_ui({
            let window = window.clone();
            move || {
                window
                    .component()
                    .upgrade()
                    .map(|ui| ui.window().is_visible())
                    .unwrap_or(false)
            }
        })
    };
    assert!(visible(&window), "前置：show 过的串流窗口必须可见");

    let ui = make_controller_ui(window.clone(), handoff);
    let opts = ControllerOpts {
        target: ConnectTarget::Ticket(ticket.encode_to_string()),
        no_pin: true,
        exit_after_first_frame: false,
        permission: permission::CONTROL,
        in_process: true,
        files: false,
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
    // 注入的管线：握手照常完成，会话一到手装配就失败（评审 S-13-1 的触点）。
    let failing_pipeline: PipelineFactory = Box::new(|_session, _gpu, _handoff| {
        Err(AppError::Startup("注入：接收管线建不出来".into()))
    });
    let flow_task = tokio::spawn(controller_flow(ui, opts, deps, failing_pipeline));

    // 流程以注入的错误收场（错误照旧交回，不走别的档）。
    let outcome = tokio::time::timeout(TEST_BOUND, flow_task)
        .await
        .expect("controller_flow 没有在外界内收场")
        .expect("controller_flow 任务 panic 了");
    let error = outcome.expect_err("注入失败的管线必须让流程以错误收场");
    assert!(
        error.to_string().contains("注入"),
        "错误要带着注入的原因交回，实际：{error}"
    );

    // 收尾跑过：窗口被藏起（修正前收尾缺席，可见永远真——红）。
    let deadline = tokio::time::Instant::now() + CLOSE_BOUND_POLL;
    let mut hidden = false;
    while tokio::time::Instant::now() < deadline {
        if !visible(&window) {
            hidden = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        hidden,
        "装配失败也必须走共享收尾：串流窗口要被藏起来（评审 S-13-1）"
    );
    // 被控端的接受回合随本端端点收线。
    let _ = accept.await;
}

/// 回归（#4）：在会话尚未 `Connected`（仍在等待被控端确认授权）时点击 ✕，
/// 必须立即取消拨号、干净退出进程内流程、隐藏窗口并放行 single-flight。
#[tokio::test(flavor = "multi_thread")]
async fn closing_stream_window_before_connected_exits_and_releases_flight() {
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
    // 授权提示一直挂着不回答，确保会话停在 Connected 之前。
    let (release_prompt_tx, release_prompt_rx) = tokio::sync::oneshot::channel::<()>();
    let hooks = AuthHooks {
        trusted: StdArc::new(|_| None),
        password: None,
        prompt: Some(Box::new(move |_| {
            Box::pin(async move {
                let _ = release_prompt_rx.await;
                Decision::Reject(RejectReason::Unauthorized)
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
        })),
    };
    let accept = tokio::spawn({
        let controlled = controlled.clone();
        async move { accept_controller_auth(&controlled, ladder_offer(), false, tokens, hooks, 0).await }
    });
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).expect("测试：造票据");

    let (window, handoff) = on_ui(|| {
        let window = StreamWindowHandle::new().expect("测试：创建串流窗口");
        window.set_status("连接中…".into());
        window.show().expect("测试：显示串流窗口");
        let handoff = UiHandoff::headless(window.clone()).expect("测试：无头 handoff");
        (window, handoff)
    });
    let ui = make_controller_ui(window.clone(), handoff);
    let opts = ControllerOpts {
        target: ConnectTarget::Ticket(ticket.encode_to_string()),
        no_pin: true,
        exit_after_first_frame: false,
        permission: permission::CONTROL,
        in_process: true,
        files: false,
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
    let flight = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flight_task = Arc::clone(&flight);
    let pipeline = fake_pipeline(&window);
    let flow_task = tokio::spawn(async move {
        let res = controller_flow(ui, opts, deps, pipeline).await;
        flight_task.store(false, std::sync::atomic::Ordering::Release);
        res
    });

    // 等主控端进入「对方正在确认授权…」（尚未 Connected）。
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if read_status(&window).contains("确认授权") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("主控端没有进入授权等待阶段");

    // 尚未 Connected 时触发关闭回调：必须立即取消拨号并干净退出。
    on_ui({
        let window = window.clone();
        move || {
            if let Some(ui) = window.component().upgrade() {
                assert!(!ui.get_connected(), "关闭时必须仍未 Connected");
                ui.invoke_close_window();
            }
        }
    });

    tokio::time::timeout(CLOSE_BOUND_POLL, flow_task)
        .await
        .expect("连上之前点关闭没有取消拨号并收场")
        .expect("controller_flow 任务 panic")
        .expect("连上之前点关闭必须干净返回 Ok(())");
    assert!(
        !flight.load(std::sync::atomic::Ordering::Acquire),
        "连上之前关闭后 single-flight 必须释放"
    );
    let _ = release_prompt_tx.send(());
    let _ = accept.await;
}

/// 假上屏管线（两处测试共用）：假解码 + 把帧写进 `frame` 属性的假上屏器
/// （同基准形态，不碰真 GPU 渲染）。会话以 Arc 进来（controller_flow 自己
/// 还留着一句柄）。
fn fake_pipeline(window: &StreamWindowHandle) -> PipelineFactory {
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
        // 假管线没有设备：换显示器的重建材料给 None（计划 2C 的
        // drive_receiver 对没有材料的管线不重建）。
        Ok::<BuiltPipeline, AppError>(BuiltPipeline {
            receiver,
            kit: None,
        })
    })
}
