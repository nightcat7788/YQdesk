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

pub(crate) fn format_stats(snapshot: &ReceiverSnapshot) -> String {
    let mut text = match snapshot.glass_to_glass_p50_ns {
        Some(ns) => format!(
            "{:.0} fps  g2g {:.1} ms  seq {}",
            snapshot.fps,
            ns as f64 / 1e6,
            snapshot.last_seq
        ),
        None => format!(
            "{:.0} fps  g2g — ms  seq {}",
            snapshot.fps, snapshot.last_seq
        ),
    };
    if snapshot.awaiting_keyframe {
        text.push_str("  等待关键帧…");
    }
    text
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

pub(crate) fn open_stream_window(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
) -> Result<UiHandoff, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    window.set_physical_size(640, 360);
    window.set_status("连接中…".into());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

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
    let weak = window.component();
    window.on_close_window(move || {
        if let Some(ui) = weak.upgrade()
            && let Err(error) = ui.hide()
        {
            tracing::warn!(error = %error, "串流窗口藏不起来：关闭按钮没有生效");
        }
    });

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
    let weak = window.component();
    let set_stats = move |text: String| {
        if let Some(ui) = weak.upgrade() {
            ui.set_stats(text.into());
        }
    };
    let component = window
        .component()
        .upgrade()
        .ok_or_else(|| "串流窗口组件已被丢弃".to_string())?;
    let view = VideoView::new(component.window(), show_frame, set_stats);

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
) -> Result<Box<dyn UiHandle>, String> {
    let handoff = open_stream_window(&globals.device, &globals.queue, answer_tx)?;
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
