//! Real control streams to a deterministic virtual monitor. The test replaces
//! the Windows driver and the GPU sender, never enumerates local monitors.
use super::*;
use crate::controller_media::{DisplayWait, FollowRecovery};
use yq_core::clock::monotonic_ns;
use yq_core::protocol::{FEATURE_VIRTUAL_DISPLAY_FOLLOW, our_features};
use yq_core::testutil::connected_pair_announcing_with_endpoints;
use yq_platform_windows::virtual_display::{
    BackendDisplayOutput, DisplayRecoveryRecord, FakeVddBackend, SavedDisplayMode,
    VirtualDisplayBackend, display_recovery_path, read_display_recovery_file,
};

/// Emulate a driver that accepts a request but selects a nearby mode. Its
/// reported output must be read back even if it stayed at the previous size.
struct LimitedModes(FakeVddBackend);

impl VirtualDisplayBackend for LimitedModes {
    fn detect_driver(&self) -> VddDriverInfo {
        self.0.detect_driver()
    }

    fn list_active_outputs(&mut self) -> Result<Vec<BackendDisplayOutput>, PlatformError> {
        self.0.list_active_outputs()
    }

    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError> {
        self.0.capture_original_modes()
    }

    fn ensure_virtual_output(
        &mut self,
        width: u16,
        height: u16,
        hz: u16,
        pos: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError> {
        self.0.ensure_virtual_output(width, height, hz, pos)
    }

    fn resize_existing(
        &mut self,
        expected: &SavedDisplayMode,
        target: (u16, u16),
        hz: u16,
    ) -> Result<(), PlatformError> {
        let supported = match target {
            (1410, 922) => (1440, 900),
            (1922, 1082) => (1920, 1080),
            other => other,
        };
        self.0.resize_existing(expected, supported, hz)
    }

    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        self.0.restore_display_modes(record)
    }
}

#[tokio::test]
async fn loopback_follow_reports_actual_modes_and_restores_after_driver_loss() {
    let flags = our_features() | FEATURE_VIRTUAL_DISPLAY_FOLLOW;
    let (host, client, endpoints) =
        connected_pair_announcing_with_endpoints(permission::CONTROL, flags, flags).await;
    let dir = tempfile::tempdir().unwrap();
    let path = display_recovery_path(dir.path());
    let (fake, monitors) = FakeVddBackend::with_single_physical(true, Some(path.clone()));
    let original = monitors.lock().unwrap().outputs.clone();
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_owned(),
        Box::new(LimitedModes(fake)),
        0,
        (1920, 1080),
    );
    let (mut vdd, guard) = ControlledVddSession::with_controller(Arc::new(ctrl));
    let state = AppState::default();
    let mut wait = DisplayWait::default();

    tokio::time::timeout(Duration::from_secs(10), async {
        while !can_follow_display(&client)
            || !host
                .peer_features()
                .has(FEATURE_VIRTUAL_DISPLAY | FEATURE_VIRTUAL_DISPLAY_FOLLOW)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut requests = host.subscribe_control();
        let mut replies = client.subscribe_control();
        let mut current = (0, 1920, 1080);
        // Zero IDs below denote the existing manual start and restore commands.
        for (id, target, actual) in [
            (0, (1280, 752), (1280, 752)),
            (1, (760, 480), (760, 480)),
            (2, (1410, 922), (1440, 900)),
            (3, (1920, 1080), (1920, 1080)),
            (4, (1922, 1082), (1920, 1080)),
            (5, (3840, 2160), (3840, 2160)),
            (6, (1600, 900), (3840, 2160)), // driver not ready
            (0, (0, 0), (1920, 1080)),
            (7, (1280, 720), (1920, 1080)), // queued resize after restore
        ] {
            let driver_lost = id == 6;
            let stale_after_restore = id == 7;
            let allowed = !driver_lost && !stale_after_restore;
            monitors.lock().unwrap().driver_installed = !driver_lost;
            let restored = target == (0, 0) || stale_after_restore;
            let mode = if restored {
                VirtualDisplayMode::Off
            } else {
                VirtualDisplayMode::MatchClient
            };
            let request = if id == 0 {
                ControlMessage::SetVirtualDisplay {
                    mode,
                    width: target.0,
                    height: target.1,
                    refresh_hz: 60,
                }
            } else {
                assert!(wait.follow(id, 1, monotonic_ns()));
                ControlMessage::ResizeVirtualDisplay {
                    request_id: id,
                    display_id: 1,
                    width: target.0,
                    height: target.1,
                    refresh_hz: 60,
                }
            };
            client.send_control(request.clone()).await.unwrap();
            let incoming = requests.recv().await.unwrap();
            assert_eq!(incoming, request);
            let result = vdd
                .handle_display_request(&host, incoming, true, current.0, (current.1, current.2))
                .await
                .unwrap();
            let expected = (u8::from(!restored), actual.0, actual.1);
            let switched = expected != current;
            let response = match result {
                Ok(outcome) => {
                    assert!(allowed);
                    assert_eq!(outcome.should_switch_capture, switched);
                    let s = outcome.state;
                    if outcome.should_switch_capture {
                        // Substitute the capture switch only. Use production
                        // dispatch, resize, report serialization and ACK checks.
                        host.send_control(ControlMessage::DisplaySwitched {
                            display_id: s.active_display_id,
                            width: s.width,
                            height: s.height,
                        })
                        .await
                        .unwrap();
                    }
                    display_reply(s, (id != 0).then_some(id), true)
                }
                Err(refusal) => {
                    assert!(!allowed);
                    refusal
                }
            };
            host.send_control(response).await.unwrap();
            if switched {
                let ControlMessage::DisplaySwitched {
                    display_id,
                    width,
                    height,
                } = replies.recv().await.unwrap()
                else {
                    panic!("missing screen switch before response {id}");
                };
                current = (display_id, width, height);
                wait.switched(display_id);
                assert_eq!(wait.waiting(), id != 0);
            }
            assert_eq!(current, expected);
            match replies.recv().await.unwrap() {
                ControlMessage::VirtualDisplayState {
                    mode: returned,
                    active_display_id,
                    width,
                    height,
                    ..
                } => {
                    assert_eq!(id, 0);
                    assert_eq!(returned, mode);
                    assert_eq!((active_display_id, width, height), expected);
                }
                ControlMessage::VirtualDisplayResized {
                    request_id,
                    accepted,
                    mode: returned,
                    driver_ready,
                    active_display_id,
                    width,
                    height,
                    message,
                } => {
                    assert_eq!(request_id, id);
                    assert_eq!(accepted, allowed);
                    assert_eq!(returned, mode);
                    // A stale screen ID is rejected before probing the driver.
                    assert_eq!(driver_ready, allowed);
                    assert_eq!((active_display_id, width, height), expected);
                    let recovery =
                        wait.confirm_follow(request_id, active_display_id, monotonic_ns());
                    if stale_after_restore {
                        assert_eq!(recovery, None);
                        continue;
                    }
                    assert_eq!(
                        recovery,
                        Some(if switched {
                            FollowRecovery::KeepQueuedIdr
                        } else {
                            FollowRecovery::RestartSender
                        })
                    );
                    apply_display_report(
                        &state,
                        RemoteDisplayState {
                            mode: returned,
                            driver_ready,
                            active_display_id,
                            width,
                            height,
                        },
                        message,
                        request_id,
                        accepted,
                    );
                    let report = state.snapshot().session.display_report;
                    assert_eq!(
                        (
                            report.request_id,
                            report.accepted,
                            report.width,
                            report.height
                        ),
                        (id, allowed, actual.0, actual.1)
                    );
                }
                other => panic!("unexpected response {other:?}"),
            }
            let observed = monitors.lock().unwrap();
            assert_eq!(observed.outputs[0], original[0]);
            if restored {
                assert_eq!(observed.outputs, original);
                assert!(!path.exists());
            } else {
                let output = &observed.outputs[1];
                assert!(output.is_virtual);
                assert_eq!((output.width, output.height), actual);
                let saved = read_display_recovery_file(dir.path())
                    .unwrap()
                    .session_output
                    .unwrap();
                assert_eq!(
                    (saved.width, saved.height),
                    (u32::from(actual.0), u32::from(actual.1))
                );
            }
        }
    })
    .await
    .expect("follow sequence did not complete");
    drop(guard);
    {
        let observed = monitors.lock().unwrap();
        assert_eq!(observed.ensure_calls.len(), 1);
        assert_eq!(observed.restore_calls, 1);
        assert_eq!(observed.outputs, original);
        assert!(!observed.physical_mutated);
        assert!(!path.exists());
    }
    host.close().await;
    for ep in endpoints {
        ep.close().await;
    }
}
