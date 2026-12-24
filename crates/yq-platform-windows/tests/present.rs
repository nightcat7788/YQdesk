//! The Slint present path end to end on a real desktop: a window fed by
//! [`SlintPresenter`] through the [`VideoBridge`] ([`VideoView`]) shows 60
//! synthetic NV12 frames and reports a (submit, render-done) pair for each,
//! then 40 more, one every 50 ms, each submitted 2 ms after the status text
//! changed. Ignored by default; run with
//! `cargo test -p yq-platform-windows --test present -- --ignored`
//! on an unlocked, uncovered desktop with a GPU (a covered window is not
//! composited, so nothing confirms frames). The second part's latency
//! bound is a release number (about 5 ms measured): run it with
//! `--release` behind a quiet window; a debug build only prints it.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use slint::wgpu_30::wgpu;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use yq_core::platform::Presenter;
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::gpu::{Gpu, create_nv12_texture, pick_render_gpu, upload_bytes};
use yq_platform_windows::present::{ImportRoute, SlintPresenter};
use yq_platform_windows::slint_ui::{UiHandle, VideoView, request_redraw_now};
mod support;

use support::synth::make_nv12_pattern;
use yq_platform_windows::texture::WinTexture;

slint::slint! {
    #[edition = "1.19"]
    export component PresentTestWindow inherits Window {
        title: "YQdesk task-14 present test";
        background: black;
        in property <image> frame;
        // 状态文字一开始就有内容：第一次画文字要 1–2 s，必须落在预热那一帧里
        // （预热的确认最长等 20 s），不能落在后面计时的帧上。
        in property <string> stats: "present test";

        Image {
            source: root.frame;
            width: 100%;
            height: 100%;
        }
        // 状态文字要真的画出来：只有渲染时读到的属性变了才会请求重绘
        Text {
            text: root.stats;
            color: white;
        }
    }
}

/// The paced part's bound on the median submit-to-rendered time (a
/// release number on the reference machine: about 5 ms when the frame is
/// drawn at once, about 18 ms when its redraw waits for Slint's throttle).
const PACED_MEDIAN_LIMIT_NS: u64 = 10_000_000;

/// How many frames the paced part feeds.
const PACED_FRAMES: u32 = 40;

/// The paced part's slot period. Longer than the throttle's 16 ms timer on
/// purpose: by the next slot the timer has stopped at a tick that found
/// nothing pending, so the text's request is granted at once and the timer
/// provably runs when the frame arrives - on the throttled path the frame
/// then waits about 14 ms every time. At one display interval the 16.7 ms
/// slots and the 16 ms ticks drift through each other and the wait averages
/// out to about half an interval, too close to the bound to be a net.
const PACED_PERIOD: Duration = Duration::from_millis(50);

/// How long after the status text changed the paced part submits its
/// frame. The text's redraw goes through Slint's throttle and starts its
/// 16 ms timer; a frame this close behind arrives while the timer runs.
const PACED_TEXT_LEAD: Duration = Duration::from_millis(2);

/// The UI thread's handle: a `slint::Weak` because Slint components are not
/// `Send` and [`UiHandle`] is. While the window is visible Slint holds the
/// strong reference that keeps the component alive; `shutdown` runs on the
/// event loop thread, where the upgrade works, and hides the window.
struct TestWindow {
    weak: slint::Weak<PresentTestWindow>,
}

impl UiHandle for TestWindow {
    fn shutdown(&self) {
        if let Some(ui) = self.weak.upgrade() {
            let _ = ui.hide();
        }
    }
}

/// What the UI thread hands back: Slint's device and queue (the presenter
/// must be built on the device that renders), the view it built on the
/// window, and a weak handle for changing the status text from the
/// feeding thread. The same hand-off the app and the bench controller
/// make (the bench's measurement loop sets the text on the event loop).
struct Handoff {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: VideoView,
    weak: slint::Weak<PresentTestWindow>,
}

/// Uploads pattern `frame_no` into `nv12` and presents it through
/// `presenter`.
fn feed_frame(
    presenter: &mut SlintPresenter,
    gpu: &Gpu,
    nv12: &ID3D11Texture2D,
    (w, h): (u32, u32),
    frame_no: u32,
) {
    let pattern = make_nv12_pattern(w, h, frame_no);
    upload_bytes(&gpu.context, nv12, &pattern, w as usize)
        .unwrap_or_else(|e| panic!("frame {frame_no} upload: {e}"));
    let tex = WinTexture::new(nv12.clone()).as_video_texture();
    Presenter::present(presenter, &tex).unwrap_or_else(|e| panic!("frame {frame_no} present: {e}"));
}

/// Waits up to `within` for frame `frame_no`'s (submitted, render-done)
/// pair. Panics with the likely cause when none arrives: a window that is
/// covered or a locked desktop stops rendering, so nothing is confirmed.
fn wait_confirmation(
    presenter: &mut SlintPresenter,
    frame_no: u32,
    within: Duration,
) -> (u64, u64) {
    let deadline = Instant::now() + within;
    loop {
        if let Some(pair) = presenter.take_rendered() {
            return pair;
        }
        if Instant::now() >= deadline {
            panic!(
                "frame {frame_no} was not confirmed rendered within {within:?} \
                 (window covered, or the desktop locked?)"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn presenter_shows_frames_through_the_shared_handle() {
    // DPI 感知是进程级的，且必须发生在任何窗口创建之前；物理像素的窗口
    // 尺寸才等于 .slint 窗口的真实尺寸。
    enable_per_monitor_v2().unwrap();
    let (w, h) = (1280u32, 720u32);
    let frames = 60u32;
    let gpu = pick_render_gpu().unwrap();

    // 界面线程只建窗口和 VideoView，把设备/队列克隆和视图交回本线程。
    // presenter 归喂帧的线程所有——产品里是解码线程，这里就是测试线程：
    // Slint 组件不是 Send，但 presenter 从不碰 UI 对象，只经 VideoBridge
    // 递交。喂帧不能用 `build` 里的 `slint::Timer`：`build` 一返回它就被
    // 丢弃，而 Timer 随值丢弃即停止。
    let (handoff_tx, handoff_rx) = channel::<Result<Handoff, String>>();
    let ui_thread = yq_platform_windows::slint_ui::spawn_ui_thread(&gpu, move |globals| {
        let ui = PresentTestWindow::new().map_err(|e| format!("component: {e}"))?;
        // 窗口尺寸用物理像素：开了每显示器 DPI 感知后，.slint 的
        // width/height 逻辑像素和物理像素不相等。
        ui.window()
            .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
                width: w,
                height: h,
            }));
        let weak = ui.as_weak();
        let show_frame = move |img: slint::Image| {
            if let Some(ui) = weak.upgrade() {
                ui.set_frame(img);
                request_redraw_now(ui.window());
            }
        };
        let weak = ui.as_weak();
        let set_stats = move |text: String| {
            if let Some(ui) = weak.upgrade() {
                ui.set_stats(text.into());
            }
        };
        ui.show().map_err(|e| format!("show: {e}"))?;
        let view = VideoView::new(ui.window(), show_frame, set_stats);
        let _ = handoff_tx.send(Ok(Handoff {
            device: globals.device.clone(),
            queue: globals.queue.clone(),
            view,
            weak: ui.as_weak(),
        }));

        // The strong `ui` handle is dropped when `build` returns; the shown
        // window keeps the component alive until `shutdown` hides it.
        Ok(Box::new(TestWindow { weak: ui.as_weak() }) as Box<dyn UiHandle>)
    })
    .unwrap();
    ui_thread.wait_started(Duration::from_secs(15)).unwrap();
    let handoff = match handoff_rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(handoff)) => handoff,
        Ok(Err(e)) => panic!("UI thread setup failed: {e}"),
        Err(e) => panic!("UI hand-off channel: {e}"),
    };

    let mut presenter = SlintPresenter::new(
        &gpu,
        handoff.device,
        handoff.queue,
        w,
        h,
        Box::new(handoff.view),
    )
    .unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let nv12 = create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();

    // 预热：窗口的首个渲染通道（着色器编译、管线创建）可能要几百毫秒，
    // 第一次画文字要 1–2 s，第一帧的确认不代表稳态，只用来等窗口真正开始
    // 合成。
    feed_frame(&mut presenter, &gpu, &nv12, (w, h), 0);
    let _ = wait_confirmation(&mut presenter, 0, Duration::from_secs(20));

    // 一次只让一帧在手：每一帧递交后等到它的渲染确认再递交下一帧，
    // 这样每帧的“递交→渲染完成”就是这条上屏路径本身的延迟，不受排在其
    // 前面的帧影响；60 帧必须全部拿到确认。
    let mut confirmed = Vec::with_capacity(frames as usize);
    for frame_no in 1..=frames {
        feed_frame(&mut presenter, &gpu, &nv12, (w, h), frame_no);
        confirmed.push(wait_confirmation(
            &mut presenter,
            frame_no,
            Duration::from_secs(3),
        ));
        std::thread::sleep(Duration::from_millis(16));
    }

    assert_eq!(
        presenter.route(),
        ImportRoute::HalDx12Shared,
        "本机走共享 NT 句柄路线（第 0 步已证实）；换机器这条断言可能要改"
    );
    assert_eq!(confirmed.len(), frames as usize, "frames confirmed");
    let worst = confirmed
        .iter()
        .map(|(submitted, done)| done.saturating_sub(*submitted))
        .max()
        .unwrap_or_default();
    eprintln!(
        "present: {}/{} frames confirmed, worst submit-to-rendered {:.2} ms",
        confirmed.len(),
        frames,
        worst as f64 / 1e6
    );
    for (submitted, done) in &confirmed {
        assert!(
            done.saturating_sub(*submitted) < 100_000_000,
            "render confirmed {done} - submitted {submitted} ns later"
        );
    }

    // 第二段：视频帧的重绘不等 Slint 的节流。每 50 ms 一帧（为什么不是一个显示
    // 间隔，见 `PACED_PERIOD`）；每帧递交之前 2 ms 先改一次状态文字——它的重绘
    // 走 Slint 自己的节流路径，把那个 16 ms 的定时器启动起来，而定时器运行期间
    // 到达的重绘请求会被扣到下一个刻度。帧必须照常立即上屏
    // （`request_redraw_now`）：被节流时每帧都等到 S+16 ms 的刻度，递交→渲染
    // 完成约 18 ms，远在中位数上限 10 ms 之外。递交之间不等确认，确认事后按序
    // 收取。
    let start = Instant::now();
    for frame_no in frames + 1..=frames + PACED_FRAMES {
        let slot = start + PACED_PERIOD * (frame_no - frames - 1);
        let now = Instant::now();
        if slot > now {
            std::thread::sleep(slot - now);
        }
        let weak = handoff.weak.clone();
        slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_stats(format!("frame {frame_no}").into());
            }
        })
        .unwrap_or_else(|e| panic!("posting the status text for frame {frame_no}: {e}"));
        // 提前量用自旋等：`thread::sleep` 在系统定时器精度是默认值时会把 2 ms
        // 睡成十几毫秒，帧就不再紧跟着文字到达。
        let submit_at = Instant::now() + PACED_TEXT_LEAD;
        while Instant::now() < submit_at {
            std::hint::spin_loop();
        }
        feed_frame(&mut presenter, &gpu, &nv12, (w, h), frame_no);
    }
    let mut paced = Vec::with_capacity(PACED_FRAMES as usize);
    for frame_no in frames + 1..=frames + PACED_FRAMES {
        paced.push(wait_confirmation(
            &mut presenter,
            frame_no,
            Duration::from_secs(3),
        ));
    }
    let mut latencies: Vec<u64> = paced
        .iter()
        .map(|(submitted, done)| done.saturating_sub(*submitted))
        .collect();
    latencies.sort_unstable();
    let median = latencies[latencies.len() / 2];
    eprintln!(
        "present: {} frames paced at {:?}, status text {:?} before each; \
         submit-to-rendered median {:.2} ms, worst {:.2} ms",
        paced.len(),
        PACED_PERIOD,
        PACED_TEXT_LEAD,
        median as f64 / 1e6,
        latencies.last().copied().unwrap_or_default() as f64 / 1e6
    );
    for (submitted, done) in &paced {
        assert!(
            done.saturating_sub(*submitted) < 100_000_000,
            "paced frame: render confirmed {done} - submitted {submitted} ns later"
        );
    }
    if cfg!(debug_assertions) {
        eprintln!("present: the median bound is a release number; not asserted in a debug build");
    } else {
        assert!(
            median <= PACED_MEDIAN_LIMIT_NS,
            "a frame submitted while the redraw throttle's timer runs waited for its tick: \
             submit-to-rendered median {:.2} ms > {} ms \
             (a draw requested through `request_redraw` instead of `request_redraw_now`?)",
            median as f64 / 1e6,
            PACED_MEDIAN_LIMIT_NS as f64 / 1e6
        );
    }

    ui_thread.shutdown();
    ui_thread.join().unwrap();
}
