//! Correlate follow requests and rebuild the stream before acknowledging them.
use super::*;

pub(super) fn display_reply(
    st: VirtualDisplayOutcomeState,
    request_id: Option<u64>,
    accepted: bool,
) -> ControlMessage {
    match request_id {
        Some(request_id) => ControlMessage::VirtualDisplayResized {
            request_id,
            accepted,
            mode: st.mode,
            driver_ready: st.driver_ready,
            active_display_id: st.active_display_id,
            width: st.width,
            height: st.height,
            message: st.message,
        },
        None => ControlMessage::VirtualDisplayState {
            mode: st.mode,
            driver_ready: st.driver_ready,
            active_display_id: st.active_display_id,
            width: st.width,
            height: st.height,
            message: st.message,
        },
    }
}

impl ControlledVddSession {
    /// Only the controller and Windows host that both opted in understand
    /// resize replies. Old peers always keep the existing one-shot path.
    pub(super) async fn handle_display_request(
        &mut self,
        session: &ControlledSession,
        request: ControlMessage,
        live: bool,
        current_display: u8,
        current_dims: (u16, u16),
    ) -> Option<Result<VirtualDisplayOutcome, ControlMessage>> {
        match request {
            ControlMessage::SetVirtualDisplay {
                mode,
                width,
                height,
                refresh_hz,
            } => Some(
                self.handle_set_request(
                    session,
                    mode,
                    width,
                    height,
                    refresh_hz,
                    current_display,
                    current_dims,
                )
                .await,
            ),
            ControlMessage::ResizeVirtualDisplay {
                request_id,
                display_id,
                width,
                height,
                refresh_hz,
            } => {
                if !session.peer_features().has(
                    FEATURE_VIRTUAL_DISPLAY | yq_core::protocol::FEATURE_VIRTUAL_DISPLAY_FOLLOW,
                ) {
                    return None;
                }
                let refusal = |message: &str| ControlMessage::VirtualDisplayResized {
                    request_id,
                    accepted: false,
                    mode: VirtualDisplayMode::Off,
                    driver_ready: false,
                    active_display_id: current_display,
                    width: current_dims.0,
                    height: current_dims.1,
                    message: message.to_owned(),
                };
                if request_id <= self.last_resize_id {
                    return Some(Err(refusal("跟随请求已过期，请手动匹配")));
                }
                self.last_resize_id = request_id;
                if session.granted() != permission::CONTROL
                    || !live
                    || display_id != current_display
                {
                    return Some(Err(refusal("当前屏幕或控制权限已变化，已停止跟随")));
                }
                let ctrl = Arc::clone(&self.ctrl);
                let result = tokio::task::spawn_blocking(move || {
                    ctrl.resize_active_virtual(
                        display_id,
                        current_dims,
                        (width, height),
                        refresh_hz,
                    )
                })
                .await;
                Some(match result {
                    Ok(Ok(outcome)) => Ok(outcome),
                    Ok(Err(failure)) => {
                        let reply = display_reply(failure.state, Some(request_id), false);
                        if failure.capture_lost {
                            let _ = session.send_control(reply).await;
                            session.close().await;
                            return None;
                        }
                        Err(reply)
                    }
                    Err(_) => Err(refusal("虚拟屏跟随任务异常，请手动匹配")),
                })
            }
            _ => None,
        }
    }

    /// Restore the last working mode once if capture or encoding cannot be
    /// rebuilt at the driver's new resolution. Recheck the same identity.
    pub(super) async fn rollback_resize(
        &self,
        display_id: u8,
        failed: (u16, u16),
        previous: (u16, u16),
        refresh_hz: u16,
    ) -> Option<VirtualDisplayOutcomeState> {
        let ctrl = Arc::clone(&self.ctrl);
        let (_, _, hz) = sanitize_vdisplay_params(previous.0, previous.1, refresh_hz);
        let mut restored = tokio::task::spawn_blocking(move || {
            ctrl.resize_active_virtual(display_id, failed, previous, hz)
        })
        .await
        .ok()?
        .ok()?
        .state;
        if (restored.width, restored.height) != previous {
            return None;
        }
        restored.message = "新分辨率无法采集，已恢复上次分辨率并停止跟随".into();
        Some(restored)
    }

    /// Executes a manual switch or a correlated resize on the controlled session:
    /// refreshes `DisplayList`, updates `DisplayMap`, rebuilds `run_sender`,
    /// and emits `DisplaySwitched` before `VirtualDisplayState` whenever the
    /// active display or resolution changed (`[media/sender-rebuild-seq-reset]`).
    #[allow(clippy::too_many_arguments)]
    pub async fn apply_and_sync_pipeline(
        &mut self,
        session: &Arc<ControlledSession>,
        gpu: &Gpu,
        entries: &mut Vec<DisplayEntry>,
        display_map: &DisplayMap,
        sender: &mut Option<SenderHandle>,
        snapshot: &mut Option<watch::Receiver<SenderSnapshot>>,
        current_display: &mut u8,
        current_dims: &mut (u16, u16),
        sender_params: ControlledSenderParams,
        refinement: StaticRefineConfig,
        request: ControlMessage,
    ) {
        let request_id = match request {
            ControlMessage::ResizeVirtualDisplay { request_id, .. } => Some(request_id),
            _ => None,
        };
        let outcome = match self
            .handle_display_request(
                session,
                request,
                sender.is_some(),
                *current_display,
                *current_dims,
            )
            .await
        {
            None => return,
            Some(Ok(out)) => out,
            Some(Err(refusal)) => {
                let _ = session.send_control(refusal).await;
                return;
            }
        };

        let mut st = outcome.state;
        if !outcome.should_switch_capture {
            let _ = session
                .send_control(display_reply(st, request_id, true))
                .await;
            return;
        }
        let mut accepted = false;
        let mut restoring = false;
        let previous_hz = entries
            .iter()
            .find(|d| d.info.display_id == *current_display)
            .map_or(60, |d| (d.refresh_mhz / 1000).min(144) as u16);
        let had_capture = sender.is_some();
        loop {
            *entries = enumerate_display_entries(gpu).await;
            let target_id = st.active_display_id;
            let detected = entries
                .iter()
                .find(|d| d.info.display_id == target_id)
                .map(|d| (d.info.width, d.info.height));
            if request_id.is_some() && detected != Some((st.width, st.height)) {
                // Never rebuild a guessed output after a monitor was unplugged.
                // The normal sender shutdown path restores the guarded layout.
                if let Some(old) = sender.take() {
                    old.stop();
                }
                st.message = "虚拟屏状态已变化，已停止跟随并退出采集".into();
                break;
            }
            let (w, h) = detected.unwrap_or((st.width, st.height));
            let _ = session
                .send_control(ControlMessage::DisplayList {
                    displays: entries.clone(),
                })
                .await;
            if had_capture {
                let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) = sender_params;
                let rebuilt = rebuild_sender_pipeline_with_retry(
                    session,
                    sender,
                    target_id,
                    codec,
                    w,
                    h,
                    bitrate_kbps,
                    adapt,
                    max_fps,
                    rebuild_shrinks,
                    refinement,
                )
                .await;
                let Some(new_sender) = rebuilt else {
                    if request_id.is_some()
                        && !restoring
                        && let Some(previous) = self
                            .rollback_resize(target_id, (w, h), *current_dims, previous_hz)
                            .await
                    {
                        st = previous;
                        restoring = true;
                        continue;
                    }
                    st.mode = VirtualDisplayMode::Off;
                    st.active_display_id = *current_display;
                    st.width = current_dims.0;
                    st.height = current_dims.1;
                    st.message = "虚拟显示器采集管线重建失败，请重试".to_owned();
                    break;
                };
                *snapshot = Some(new_sender.snapshot.clone());
                *sender = Some(new_sender);
            }
            if let (Some(rect), Some(desktop)) = (
                find_display_rect(target_id, entries),
                virtual_desktop_bounds().or_else(|| compute_desktop_bounds(entries)),
            ) {
                display_map.set(rect, desktop);
            }
            *current_display = target_id;
            *current_dims = (w, h);
            st.width = w;
            st.height = h;
            if had_capture {
                let switched = session
                    .send_control(ControlMessage::DisplaySwitched {
                        display_id: target_id,
                        width: w,
                        height: h,
                    })
                    .await;
                accepted = switched.is_ok() && !restoring;
            }
            break;
        }
        let _ = session
            .send_control(display_reply(st, request_id, accepted))
            .await;
    }
}
