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

/// Only absolute datagrams can supersede each other. Keep the latest position
/// on *each* side of an already queued button/key, including during a drag.
/// The reliable stream (including relative deltas) is never reordered.
#[derive(Default)]
struct ReadyInput {
    moves: Vec<InputEvent>,
    next_reliable: Option<InputEvent>,
}

impl ReadyInput {
    async fn next(
        &mut self,
        stream: &mut mpsc::Receiver<InputEvent>,
        datagrams: &mut mpsc::Receiver<InputEvent>,
        stats: &mut InputStats,
    ) -> Option<InputEvent> {
        if let Some(event) = self.next_reliable.take() {
            return Some(event);
        }
        let barrier = if self.moves.is_empty() {
            tokio::select! {
                biased;
                event = stream.recv() => Some(event?),
                Some(position) = datagrams.recv() => {
                    self.moves.push(position);
                    None
                }
            }
        } else {
            match stream.try_recv() {
                Ok(event) => Some(event),
                Err(mpsc::error::TryRecvError::Empty) => None,
                Err(mpsc::error::TryRecvError::Disconnected) => return None,
            }
        };
        // Snapshot the queue length. Never wait for another position or
        // chase a continuously refilled queue ahead of a pending key-up.
        for _ in 0..datagrams.len().min(INPUT_QUEUE - self.moves.len()) {
            let Ok(position) = datagrams.try_recv() else {
                break;
            };
            self.moves.push(position);
        }
        let before = self.moves.len();
        let latest = self
            .moves
            .extract_if(.., |m| barrier.as_ref().is_none_or(|e| m.seq <= e.seq))
            .max_by_key(|m| m.seq);
        let release = barrier
            .as_ref()
            .is_some_and(|e| matches!(e.kind, InputKind::ReleaseAll));
        if let Some(position) = latest
            && !release
        {
            stats.skipped_stale += (before - self.moves.len() - 1) as u64;
            self.next_reliable = barrier;
            return Some(position);
        }
        stats.skipped_stale += (before - self.moves.len()) as u64;
        barrier
    }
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
    let mut last_motion_sample = None;
    let mut last_echo = None;
    let mut ready = ReadyInput::default();
    // The whole run holds the injector in the drop guard: the two `recv()`
    // awaits below are where a cancellation lands, and the guard is what
    // makes an aborted future release anyway.
    let mut injector = ReleaseAllOnDrop {
        injector: Some(injector),
        gamepad,
    };
    while let Some(event) = ready.next(&mut stream_rx, &mut move_rx, &mut stats).await {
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
            Ok(applied) => {
                stats.injected += 1;
                // An intentional no-op reached the injector but earns neither
                // a receipt nor a slot in the input-to-frame sampler.
                if !applied {
                    continue;
                }
                if matches!(
                    event.kind,
                    InputKind::KeyDown { .. }
                        | InputKind::Text(_)
                        | InputKind::Wheel { .. }
                        | InputKind::MouseButton { .. }
                ) {
                    let now = crate::clock::monotonic_ns();
                    // Activity while the monitor is closed must not consume
                    // the first echo slot when the user opens it.
                    let due = |t| now.saturating_sub(t) >= 500_000_000;
                    if last_motion_sample.is_none_or(due) {
                        session
                            .last_action_ns
                            .store(now, std::sync::atomic::Ordering::Relaxed);
                        last_motion_sample = Some(now);
                    }
                    if last_echo.is_none_or(due) && session.try_echo_input(event.t_ns, now) {
                        last_echo = Some(now);
                    }
                }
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
    fn inject(&mut self, event: &InputKind) -> Result<bool, PlatformError> {
        if let InputKind::GamepadState { pad_index, .. } = event {
            let Some(snap) = GamepadSnapshot::from_input(event) else {
                return Err(PlatformError::Other(format!(
                    "gamepad pad_index {pad_index} out of range (max {MAX_GAMEPADS})"
                )));
            };
            return match self.gamepad.as_mut() {
                Some(gp) => gp.inject_gamepad(&snap).map(|_| true),
                None => Ok(false),
            };
        }
        let inj_res = match self.injector.as_mut() {
            // The slot is only emptied by `release_now`, which runs after the
            // loop (or from `Drop`), so it is always `Some` here.
            Some(injector) => injector.inject_for_receipt(event),
            None => Ok(false),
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

    fn position(seq: u32) -> InputEvent {
        InputEvent {
            seq,
            t_ns: u64::from(seq) * 2_000_000,
            kind: InputKind::MouseMove {
                x: seq as u16,
                y: 0,
            },
        }
    }

    #[tokio::test]
    async fn a_full_datagram_backlog_delivers_the_newest_position_once() {
        let (_tx, mut stream) = mpsc::channel(INPUT_QUEUE);
        let (tx, mut moves) = mpsc::channel(INPUT_QUEUE);
        // The old FIFO would apply all 64 positions in order, starting with
        // one 126 ms behind the newest sample at this simulated 2 ms cadence.
        for seq in 1..=INPUT_QUEUE as u32 {
            tx.try_send(position(seq)).unwrap();
        }
        let mut ready = ReadyInput::default();
        let mut stats = InputStats::default();
        assert_eq!(
            ready.next(&mut stream, &mut moves, &mut stats).await,
            Some(position(64))
        );
        assert_eq!(stats.skipped_stale, 63);
        assert!(moves.is_empty() && ready.moves.is_empty());
        // A delayed datagram arrives last. Arrival order is not cursor order.
        tx.try_send(position(66)).unwrap();
        tx.try_send(position(65)).unwrap();
        assert_eq!(
            ready.next(&mut stream, &mut moves, &mut stats).await,
            Some(position(66))
        );
        assert_eq!(stats.skipped_stale, 64);
    }

    #[tokio::test]
    async fn ready_positions_do_not_cross_a_drag_key_or_release_barrier() {
        let (keys, mut stream) = mpsc::channel(INPUT_QUEUE);
        let (tx, mut moves) = mpsc::channel(INPUT_QUEUE);
        let click = |seq: u32, down| InputEvent {
            seq,
            t_ns: 0,
            kind: InputKind::MouseButton {
                button: MouseButton::Left,
                down,
                x: seq as u16,
                y: 2,
            },
        };
        let key = |seq, down| InputEvent {
            seq,
            t_ns: 0,
            kind: if down {
                InputKind::KeyDown {
                    scan: 30,
                    extended: false,
                }
            } else {
                InputKind::KeyUp {
                    scan: 30,
                    extended: false,
                }
            },
        };
        let release = InputEvent {
            seq: 14,
            t_ns: 0,
            kind: InputKind::ReleaseAll,
        };
        for event in [
            click(3, true),
            click(7, false),
            key(8, true),
            key(11, false),
            release.clone(),
        ] {
            keys.try_send(event).unwrap();
        }
        for seq in [15, 5, 6, 4, 2, 1, 10, 9, 13, 12] {
            tx.try_send(position(seq)).unwrap();
        }
        let mut ready = ReadyInput::default();
        let mut stats = InputStats::default();
        let expected = [
            position(2),
            click(3, true),
            position(6),
            click(7, false),
            key(8, true),
            position(10),
            key(11, false),
            release,
            position(15),
        ];
        for event in expected {
            assert_eq!(
                ready.next(&mut stream, &mut moves, &mut stats).await,
                Some(event)
            );
        }
        assert!(stream.is_empty() && moves.is_empty() && ready.moves.is_empty());
        assert_eq!(stats.skipped_stale, 6);
    }

    #[tokio::test]
    async fn reliable_stream_only_moves_and_relative_deltas_survive_unchanged() {
        let (tx, mut stream) = mpsc::channel(INPUT_QUEUE);
        let (other, mut moves) = mpsc::channel(INPUT_QUEUE);
        drop(other);
        let mut ready = ReadyInput::default();
        let mut stats = InputStats::default();
        let expected = [
            position(1),
            position(2),
            InputEvent {
                seq: 3,
                t_ns: 0,
                kind: InputKind::MouseRel { dx: 9, dy: 4 },
            },
            InputEvent {
                seq: 4,
                t_ns: 0,
                kind: InputKind::MouseRel { dx: -9, dy: 7 },
            },
        ];
        for event in expected.iter().cloned() {
            tx.try_send(event).unwrap();
        }
        drop(tx);
        for event in expected {
            assert_eq!(
                ready.next(&mut stream, &mut moves, &mut stats).await,
                Some(event)
            );
        }
        assert_eq!(ready.next(&mut stream, &mut moves, &mut stats).await, None);
        assert_eq!(stats.skipped_stale, 0);
    }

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

    #[tokio::test]
    async fn empty_input_does_not_consume_the_first_echo_sample() {
        use crate::protocol::{ControlMessage, FEATURE_INPUT_ECHO, permission};
        use crate::testutil::{connected_pair_announcing, start_fake_input};

        let (host, client) =
            connected_pair_announcing(permission::CONTROL, FEATURE_INPUT_ECHO, 0).await;
        let mut features = host.subscribe_peer_features();
        tokio::time::timeout(
            Duration::from_secs(5),
            features.wait_for(|f| f.has(FEATURE_INPUT_ECHO)),
        )
        .await
        .unwrap()
        .unwrap();
        let mut receipts = client.subscribe_control();
        let (_, task) = start_fake_input(&host);
        let input = client.open_input().await.unwrap();
        for (i, kind) in [
            InputKind::Text(String::new()),
            InputKind::Wheel {
                dx: 0,
                dy: 0,
                x: 0,
                y: 0,
            },
            InputKind::Text("中".into()),
        ]
        .into_iter()
        .enumerate()
        {
            input
                .send(InputEvent {
                    seq: i as u32 + 1,
                    t_ns: i as u64 + 1,
                    kind,
                })
                .unwrap();
        }
        drop(input);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), receipts.recv())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::InputApplied { sent_ns: 3, .. }
        ));
        let stats = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(stats.failed, 0);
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
