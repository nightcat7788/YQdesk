//! The Slint present path end to end on a real desktop: a window fed by
//! [`SlintPresenter`] through the [`VideoBridge`] ([`VideoView`]) shows 60
//! synthetic NV12 frames and reports a (submit, render-done) pair for each.
//! Ignored by default; run with
//! `cargo test -p yq-platform-windows --test present -- --ignored`
//! on an unlocked, uncovered desktop with a GPU (a covered window is not
//! composited, so nothing confirms frames).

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
use yq_platform_windows::synth::make_nv12_pattern;
use yq_platform_windows::texture::WinTexture;

slint::slint! {
    #[edition = "1.19"]
    export component PresentTestWindow inherits Window {
        title: "YQdesk task-14 present test";
        background: black;
        in property <image> frame;
        in property <string> stats;

        Image {
            source: root.frame;
            width: 100%;
            height: 100%;
        }
    }
}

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
/// must be built on the device that renders) and the view it built on the
/// window. The same hand-off the app and the bench controller make.
struct Handoff {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: VideoView,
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
                request_redraw_now(&ui.window());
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
    // 第一帧的确认不代表稳态，只用来等窗口真正开始合成。
    feed_frame(&mut presenter, &gpu, &nv12, (w, h), 0);
    let _ = wait_confirmation(&mut presenter, 0, Duration::from_secs(10));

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

    ui_thread.shutdown();
    ui_thread.join().unwrap();
}
