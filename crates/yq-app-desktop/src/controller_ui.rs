//! Controller stream window setup, stats formatting, and panel snapshot mapping.

use super::*;

pub(crate) fn refresh_center_rows(window: &StreamWindowHandle) {
    if let Err(error) = window
        .component()
        .upgrade_in_event_loop(|ui| crate::stream_panel::refresh_center(&ui))
    {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

pub(crate) fn first_frame_ms(
    first: &mut tokio::sync::watch::Receiver<Option<u64>>,
    t0: u64,
) -> Option<f64> {
    let render_done_ns = (*first.borrow_and_update())?;
    Some((render_done_ns.saturating_sub(t0) as f64) / 1e6)
}

pub(crate) fn panel_numbers(snapshot: &ReceiverSnapshot, info: &ConnectionInfo) -> PanelNumbers {
    PanelNumbers {
        path: match info.path {
            PathKind::Direct => "直连",
            PathKind::Relay => "中继",
            PathKind::Unknown => "未知",
        },
        rtt_ms: info.rtt_ms,
        lost_fraction: info.lost_fraction,
        decoded_bytes_per_sec: snapshot.decoded_bytes_per_sec,
        fps: snapshot.fps,
        glass_to_glass_p50_ns: snapshot.glass_to_glass_p50_ns,
        capture_to_recv_p50_ns: snapshot.capture_to_recv_p50_ns,
        decode_p50_ns: snapshot.decode_p50_ns,
        render_p50_ns: snapshot.render_p50_ns,
        late: snapshot.report.late,
        dropped_stale: snapshot.report.dropped_stale,
        last_seq: snapshot.last_seq,
    }
}

/// 从建窗起就绑定窗口关闭、HUD 断开与原生 WM_CLOSE / Alt+F4：
/// - 未连上（`!connected`）时：点击 ✕、HUD「断开」或 Alt+F4 立即发送 `disconnect_tx`
///   取消拨号并放行 single-flight；
/// - 已连上（`connected`）时：✕ 与 Alt+F4 打开 `close-confirm-shown` 确认框，
///   确认后触发 `on_close_window` 发送 `disconnect_tx` 并隐藏窗口。
pub(crate) fn bind_stream_window_close(
    window: &StreamWindowHandle,
    disconnect_tx: tokio::sync::mpsc::UnboundedSender<()>,
    disconnecting: Arc<AtomicBool>,
) {
    let close_tx = disconnect_tx.clone();
    let close_disconnecting = Arc::clone(&disconnecting);
    let disc_tx = disconnect_tx.clone();
    let disc_disconnecting = Arc::clone(&disconnecting);
    let req_tx = disconnect_tx;
    let req_disconnecting = disconnecting;
    window.with_component(move |ui| {
        let weak = ui.as_weak();
        ui.on_close_window(move || {
            close_disconnecting.store(true, Ordering::Relaxed);
            let _ = close_tx.send(());
            if let Some(ui) = weak.upgrade()
                && let Err(error) = ui.hide()
            {
                tracing::warn!(error = %error, "串流窗口藏不起来：关闭按钮没有生效");
            }
        });
        let weak = ui.as_weak();
        ui.on_disconnect(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice("正在断开…".into());
            }
            disc_disconnecting.store(true, Ordering::Relaxed);
            let _ = disc_tx.send(());
        });
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_connected()
                && !req_disconnecting.load(Ordering::Relaxed)
            {
                ui.set_active_popover(Default::default());
                ui.set_center_shown(false);
                ui.set_close_confirm_shown(true);
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            req_disconnecting.store(true, Ordering::Relaxed);
            let _ = req_tx.send(());
            slint::CloseRequestResponse::HideWindow
        });
    });
}

pub(crate) fn open_stream_window(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
    disconnect_tx: tokio::sync::mpsc::UnboundedSender<()>,
    disconnecting: Arc<AtomicBool>,
) -> Result<UiHandoff, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    window.set_physical_size(960, 600);
    window.set_status("连接中…".into());
    window.set_shortcut_items(shortcut_items());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

    let weak = window.component();
    window.on_start_drag(move || {
        if let Some(ui) = weak.upgrade() {
            use slint::winit_030::WinitWindowAccessor as _;
            let _ = ui
                .window()
                .with_winit_window(|winit_window| winit_window.drag_window());
        }
    });
    let weak = window.component();
    window.on_minimize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let weak = window.component();
    window.on_toggle_maximize(move || {
        if let Some(ui) = weak.upgrade() {
            let maximize = !ui.window().is_maximized();
            ui.window().set_maximized(maximize);
        }
    });
    bind_stream_window_close(&window, disconnect_tx, disconnecting);

    let weak = window.component();
    let trust = answer_tx.clone();
    window.on_trust_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = trust.send(PinAnswer::Trust);
    });
    let weak = window.component();
    window.on_cancel_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = answer_tx.send(PinAnswer::Cancel);
    });

    let weak = window.component();
    let show_frame = move |img: slint::Image| {
        if let Some(ui) = weak.upgrade() {
            ui.set_frame(img);
            request_redraw_now(ui.window());
        }
    };
    let component = window
        .component()
        .upgrade()
        .ok_or_else(|| "串流窗口组件已被丢弃".to_string())?;
    let view = VideoView::new(component.window(), show_frame, |_| {});

    Ok(UiHandoff {
        window,
        device: device.clone(),
        queue: queue.clone(),
        view: Box::new(view),
    })
}

pub(super) fn build_ui(
    globals: &UiGlobals,
    ui_tx: std::sync::mpsc::Sender<UiHandoff>,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
    disconnect_tx: tokio::sync::mpsc::UnboundedSender<()>,
    disconnecting: Arc<AtomicBool>,
) -> Result<Box<dyn UiHandle>, String> {
    let handoff = open_stream_window(
        &globals.device,
        &globals.queue,
        answer_tx,
        disconnect_tx,
        disconnecting,
    )?;
    let window = handoff.window.clone();
    let weak = window.component();
    let hide = std::sync::Arc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let _ = ui_tx.send(handoff);
    Ok(Box::new(HideStreamWindowOnShutdown { hide }))
}
