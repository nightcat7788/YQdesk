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
//! stuck down.

use std::sync::Arc;

use iroh::endpoint::{Connection, RecvStream};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::platform::InputInjector;
use crate::protocol::{FrameError, InputEvent, InputKind, decode_move_datagram, read_input};
use crate::transport::controlled::ControlledSession;

/// Queue capacity for both event paths feeding the consumer loop.
const INPUT_QUEUE: usize = 64;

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
/// survives into `injector`. Returns the stats; `injector.release_all()` has
/// run on every exit path before they are returned.
pub async fn run_input(
    session: Arc<ControlledSession>,
    mut recv: RecvStream,
    mut injector: Box<dyn InputInjector>,
) -> Result<InputStats, InputError> {
    let (stream_tx, mut stream_rx) = mpsc::channel(INPUT_QUEUE);
    let (move_tx, mut move_rx) = mpsc::channel(INPUT_QUEUE);

    // Stream reader: owns the input stream and forwards decoded events. An
    // undecodable body is a newer/unknown event and is skipped; an oversized
    // frame is refused (the sender is told to stop) and ends the run; a
    // closed stream is just the controller letting go.
    tokio::spawn(async move {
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
    // datagrams (unknown marker, wrong length) are dropped. The connection
    // ending (the loop's `while let` failing) is this task's only other exit.
    let conn: Connection = session.connection().clone();
    tokio::spawn(async move {
        while let Ok(bytes) = conn.read_datagram().await {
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
    // The datagram branch is switched off once its task is gone, so the
    // select does not spin on a closed channel.
    let mut moves_open = true;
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
        last_seq = last_seq.max(event.seq);
        match injector.inject(&event.kind) {
            Ok(()) => stats.injected += 1,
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
    // Every exit path releases what the stream left held down.
    if let Err(e) = injector.release_all() {
        warn!(error = %e, "releasing the held keys and buttons failed");
    }
    Ok(stats)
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
}
