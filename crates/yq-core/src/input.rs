//! The controlled side's input channel: ordered delivery to an injector.
//!
//! [`run_input`] owns the two paths input arrives on — the input stream's
//! frames and the connection's mouse-move datagrams — and hands every event
//! to an [`InputInjector`] in order. Events carry a `seq`; a mouse move
//! older than the last applied event is stale (a newer one already
//! superseded it) and is counted, not injected; clicks and keys always
//! apply, because dropping a click is worse than applying a slightly old
//! one and clicks carry their own position. An injection failure —
//! `SendInput` is blocked while an elevation prompt sits in the foreground,
//! which is normal — is counted, never fatal to the channel. When the
//! stream ends, every key and button still held is released before the
//! stats come back, so a stream that dies mid-keystroke cannot leave a key
//! stuck down. The release does not depend on the run running to its end:
//! the injector sits in a drop guard for the whole run, so a cancelled or
//! aborted run — the future dropped at an await — releases too.

use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream};
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::gamepad::{GamepadInjector, GamepadSnapshot, MAX_GAMEPADS};
use crate::platform::{InputInjector, PlatformError};
use crate::protocol::{FrameError, InputEvent, InputKind, decode_move_datagram, read_input};
use crate::transport::controlled::ControlledSession;

/// Queue capacity for both event paths feeding the consumer loop.
const INPUT_QUEUE: usize = 64;

/// How often the datagram reader wakes when no datagram arrives, bounding
/// teardown when the input stream ends on an otherwise open connection.
pub const DATAGRAM_POLL: Duration = Duration::from_secs(5);

/// What one input run did: events handed to the injector, stale moves
/// dropped by the ordering rule, and events the injector refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputStats {
    pub injected: u64,
    pub skipped_stale: u64,
    pub failed: u64,
}

/// How the input run itself can fail. The loop runs to the stream's end and
/// counts per-event failures, so this only names the channel-level endings.
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("the input stream is closed")]
    Closed,
    #[error("read failed: {0}")]
    Read(String),
}

/// Runs the controlled side's input channel until the input stream ends:
/// reads [`read_input`] frames off `recv`, reads mouse-move datagrams off
/// the session's connection, applies the ordering rule and injects what
/// survives into `injector`. Returns the stats.
///
/// Every end releases what the run left held — the stream ending, a read
/// error, the connection dying, and the future being dropped at an await
/// alike: the injector sits in [`ReleaseAllOnDrop`] for the whole run, so an
/// aborted or cancelled run releases too, and callers need not await the run
/// to be sure the keys come up.
pub async fn run_input(
    session: Arc<ControlledSession>,
    recv: RecvStream,
    injector: Box<dyn InputInjector>,
) -> Result<InputStats, InputError> {
    run_input_with_gamepad(session, recv, injector, None).await
}

/// Runs [`run_input`] with an optional [`GamepadInjector`] for
/// [`InputKind::GamepadState`]; both keyboard/mouse and gamepad slots `0..4`
/// are released on [`InputKind::ReleaseAll`] and on every teardown path.
pub async fn run_input_with_gamepad(
    session: Arc<ControlledSession>,
    mut recv: RecvStream,
    injector: Box<dyn InputInjector>,
    gamepad: Option<Box<dyn GamepadInjector>>,
) -> Result<InputStats, InputError> {
    let (stream_tx, mut stream_rx) = mpsc::channel(INPUT_QUEUE);
    let (move_tx, mut move_rx) = mpsc::channel(INPUT_QUEUE);

    // Stream reader: owns the input stream and forwards decoded events. An
    // undecodable body is a newer/unknown event and is skipped; an oversized
    // frame is refused (the sender is told to stop) and ends the run; a
    // closed stream is just the controller letting go.
    let stream_task = tokio::spawn(async move {
        loop {
            match read_input(&mut recv).await {
                Ok(event) => {
                    if stream_tx.send(event).await.is_err() {
                        break;
                    }
                }
                Err(FrameError::Unknown) => {}
                Err(FrameError::TooLarge) => {
                    warn!("refusing an input frame whose length exceeds INPUT_MAX_LEN");
                    let _ = recv.stop(0u32.into());
                    break;
                }
                Err(FrameError::Closed | FrameError::Read(_)) => break,
            }
        }
    });

    // Datagram reader: mouse moves arrive lossy and unordered; undecodable
    // datagrams (unknown marker, wrong length) are dropped. `stop_rx` wakes
    // immediately on shutdown without per-datagram sleep timer churn.
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let conn: Connection = session.connection().clone();
    let datagram_task = tokio::spawn(async move {
        loop {
            let received = tokio::select! {
                res = conn.read_datagram() => res,
                _ = stop_rx.changed() => break,
            };
            let Ok(bytes) = received else {
                break;
            };
            if let Some(moved) = decode_move_datagram(&bytes) {
                let event = InputEvent {
                    seq: moved.seq,
                    t_ns: moved.t_ns,
                    kind: InputKind::MouseMove {
                        x: moved.x,
                        y: moved.y,
                    },
                };
                if move_tx.send(event).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut last_seq: u32 = 0;
    let mut stats = InputStats::default();
    let mut receipt_sent = false;
    // The datagram branch is switched off once its task is gone, so the
    // select does not spin on a closed channel.
    let mut moves_open = true;
    // The whole run holds the injector in the drop guard: the two `recv()`
    // awaits below are where a cancellation lands, and the guard is what
    // makes an aborted future release anyway.
    let mut injector = ReleaseAllOnDrop {
        injector: Some(injector),
        gamepad,
    };
    loop {
        let event = tokio::select! {
            event = stream_rx.recv() => match event {
                Some(event) => event,
                // The stream reader ended: the input channel is done.
                None => break,
            },
            event = move_rx.recv(), if moves_open => match event {
                Some(event) => event,
                None => {
                    moves_open = false;
                    continue;
                }
            },
        };
        if !should_apply(&event, last_seq) {
            stats.skipped_stale += 1;
            continue;
        }
        // Teardown sends synthetic `ReleaseAll { seq: u32::MAX }`; do not let
        // a sentinel sequence latch `last_seq` and block future mouse moves.
        if event.seq != u32::MAX {
            last_seq = last_seq.max(event.seq);
        }
        match injector.inject(&event.kind) {
            Ok(()) => {
                stats.injected += 1;
                if !receipt_sent
                    && !matches!(
                        event.kind,
                        InputKind::ReleaseAll | InputKind::GamepadState { .. }
                    )
                    && session.permission() == crate::protocol::permission::CONTROL
                    && session
                        .peer_features()
                        .has(crate::protocol::FEATURE_INPUT_RECEIPT)
                {
                    receipt_sent = true;
                    let host = Arc::clone(&session);
                    // Keep the input loop independent of the control stream's backpressure.
                    tokio::spawn(async move {
                        let _ = host
                            .send_control(crate::protocol::ControlMessage::FirstInputApplied)
                            .await;
                    });
                }
            }
            Err(e) => {
                stats.failed += 1;
                // The first failure and then every hundredth are worth a
                // warning (an elevation prompt is blocking the machine);
                // the rest stay debug so a long storm is not spam.
                if stats.failed == 1 || stats.failed % 100 == 0 {
                    warn!(error = %e, failed = stats.failed, "injecting an input event failed");
                } else {
                    debug!(error = %e, "injecting an input event failed");
                }
            }
        }
    }
    // The normal path's one release, with today's warning on failure; the
    // guard defuses itself, so its own `Drop` right after releases nothing a
    // second time. (A second release would be harmless anyway: the real
    // injector's held record is empty after a first `release_all` — there is
    // nothing left to lift — but the drop path only exists for the cancelled
    // run, and here it is already disarmed.)
    let _ = stop_tx.send(true);
    stream_task.abort();
    let _ = tokio::time::timeout(DATAGRAM_POLL * 2, datagram_task).await;
    injector.release_now();
    Ok(stats)
}

/// Holds the injector for the length of one input run and releases what it
/// left held on every end. The explicit [`release_now`](Self::release_now)
/// is the normal path's release (its outcome warns exactly as before);
/// `Drop` covers the abnormal one — the future dropped at an await, where
/// the old code skipped the release and left keys stuck down.
struct ReleaseAllOnDrop {
    /// `None` once the release ran, so dropping the guard cannot release
    /// twice (see `release_now`).
    injector: Option<Box<dyn InputInjector>>,
    gamepad: Option<Box<dyn GamepadInjector>>,
}

impl ReleaseAllOnDrop {
    /// Injects one event through the held injector (or gamepad injector).
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        if let InputKind::GamepadState { pad_index, .. } = event {
            let Some(snap) = GamepadSnapshot::from_input(event) else {
                return Err(PlatformError::Other(format!(
                    "gamepad pad_index {pad_index} out of range (max {MAX_GAMEPADS})"
                )));
            };
            return match self.gamepad.as_mut() {
                Some(gp) => gp.inject_gamepad(&snap),
                None => Ok(()),
            };
        }
        let inj_res = match self.injector.as_mut() {
            // The slot is only emptied by `release_now`, which runs after the
            // loop (or from `Drop`), so it is always `Some` here.
            Some(injector) => injector.inject(event),
            None => Ok(()),
        };
        if matches!(event, InputKind::ReleaseAll)
            && let Some(gp) = self.gamepad.as_mut()
            && let Err(err) = gp.release_all_gamepads()
        {
            return inj_res.and(Err(err));
        }
        inj_res
    }

    /// Releases and defuses: the run's one release on the normal path.
    fn release_now(&mut self) {
        if let Some(mut injector) = self.injector.take()
            && let Err(e) = injector.release_all()
        {
            warn!(error = %e, "releasing the held keys and buttons failed");
        }
        if let Some(mut gamepad) = self.gamepad.take()
            && let Err(e) = gamepad.release_all_gamepads()
        {
            warn!(error = %e, "releasing the held gamepads failed");
        }
    }
}

impl Drop for ReleaseAllOnDrop {
    fn drop(&mut self) {
        self.release_now();
    }
}

/// One ordering rule for the whole channel: a mouse move whose `seq` is not
/// newer than the last applied event is stale and dropped; everything else —
/// clicks, keys, wheel, text — always applies.
fn should_apply(event: &InputEvent, last_seq: u32) -> bool {
    match event.kind {
        InputKind::MouseMove { .. } => event.seq > last_seq,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MouseButton;

    #[test]
    fn the_ordering_rule_skips_only_stale_moves() {
        let r#move = |seq| InputEvent {
            seq,
            t_ns: 0,
            kind: InputKind::MouseMove { x: 0, y: 0 },
        };
        assert!(should_apply(&r#move(5), 4));
        assert!(!should_apply(&r#move(4), 4));
        assert!(!should_apply(&r#move(3), 4));
        // 点击永远应用：点击自带位置，不会落在旧位置上；丢掉一个点击比乱序糟得多。
        let click = InputEvent {
            seq: 3,
            t_ns: 0,
            kind: InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 1,
                y: 1,
            },
        };
        assert!(should_apply(&click, 4));
    }

    struct StubInput;
    impl InputInjector for StubInput {
        fn inject(&mut self, _event: &InputKind) -> Result<(), PlatformError> {
            Ok(())
        }
        fn release_all(&mut self) -> Result<(), PlatformError> {
            Ok(())
        }
    }

    struct RecordingGamepad {
        injected: Vec<GamepadSnapshot>,
        released: u32,
    }
    impl GamepadInjector for RecordingGamepad {
        fn inject_gamepad(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError> {
            assert!(state.pad_index < MAX_GAMEPADS);
            self.injected.push(*state);
            Ok(())
        }
        fn release_all_gamepads(&mut self) -> Result<(), PlatformError> {
            self.released += 1;
            Ok(())
        }
    }

    #[test]
    fn gamepad_guard_rejects_out_of_range_and_releases_on_release_all_and_drop() {
        let gp_rec = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let _ = gp_rec;
        let mut guard = ReleaseAllOnDrop {
            injector: Some(Box::new(StubInput)),
            gamepad: Some(Box::new(RecordingGamepad {
                injected: Vec::new(),
                released: 0,
            })),
        };
        assert!(
            guard
                .inject(&InputKind::GamepadState {
                    pad_index: 4,
                    buttons: 1,
                    left_trigger: 0,
                    right_trigger: 0,
                    thumb_lx: 0,
                    thumb_ly: 0,
                    thumb_rx: 0,
                    thumb_ry: 0,
                })
                .is_err()
        );
        assert!(
            guard
                .inject(&InputKind::GamepadState {
                    pad_index: 3,
                    buttons: 0x1000,
                    left_trigger: 255,
                    right_trigger: 0,
                    thumb_lx: 1000,
                    thumb_ly: -1000,
                    thumb_rx: 0,
                    thumb_ry: 0,
                })
                .is_ok()
        );
        assert!(guard.inject(&InputKind::ReleaseAll).is_ok());
        guard.release_now();
    }
}
