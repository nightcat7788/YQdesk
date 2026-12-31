//! File-transfer pause/resume/retry metadata tracking and automatic reconnect
//! resume registry for `ControllerFileHost`.
//!
//! Tracks user-initiated local send paths (`offer` / `offer_directory`) and
//! remote pull paths (`pull`) so that:
//! - Failed transfers expose `canRetry = true` and re-queue with their exact
//!   original source path (preserving `.part.yq` and `tree_sync` resume state).
//! - Transient `SessionEvent::Down -> Up` reconnects automatically re-submit
//!   incomplete non-cancelled transfers without user clicks.
//! - User-cancelled transfers (`file_cancel`) are explicitly excluded from
//!   auto-resume on reconnect.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use yq_core::file::engine::{PullRequest, PullResponse};
use yq_core::file::{Direction, TransferState, TransferView};
use yq_core::protocol::TransferId;

const MAX_REMEMBERED_SOURCES: usize = 512;

/// Original user-initiated source for a file or folder transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferSource {
    LocalSend {
        path: PathBuf,
        is_dir: bool,
        mount_clipboard: bool,
    },
    RemotePull {
        remote_path: String,
    },
}

/// Local state only. A paused source must not be re-offered on the wire
/// until the user explicitly resumes it, even across another transport loss.
#[derive(Default)]
pub struct ReconnectTransfers {
    pub automatic: Vec<TransferSource>,
    pub paused: Vec<(TransferView, TransferSource)>,
}

impl ReconnectTransfers {
    pub fn merge(&mut self, other: Self) {
        for (view, source) in other.paused {
            if !self.paused.iter().any(|(v, _)| v.id == view.id) {
                self.paused.push((view, source));
            }
        }
        for source in other.automatic {
            if !self.automatic.contains(&source) {
                self.automatic.push(source);
            }
        }
        self.automatic
            .retain(|source| !self.paused.iter().any(|(_, stored)| source == stored));
    }
}

/// Computes `(can_pause, can_resume, can_retry)` UI action flags for one
/// [`TransferView`].
pub fn transfer_action_flags(
    view: &TransferView,
    peer_ultra: bool,
    has_retry_source: bool,
) -> (bool, bool, bool) {
    let supports_pause = view.dir == Direction::Send || peer_ultra;
    let can_pause = supports_pause && view.state == TransferState::Transferring;
    let can_resume = supports_pause && view.state == TransferState::Paused;
    let can_retry = view.state == TransferState::Failed && has_retry_source;
    (can_pause, can_resume, can_retry)
}

/// Returns `true` when an error string on a `Failed` transfer indicates a
/// transient transport/session interruption (eligible for reconnect auto-resume)
/// rather than a permanent permission/validation/cancellation failure.
pub fn is_transient_disconnect_error(err: Option<&str>) -> bool {
    let Some(raw) = err else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("cancel") || raw.contains("取消") {
        return false;
    }
    lower.contains("closed")
        || lower.contains("reset")
        || lower.contains("eof")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connection")
        || lower.contains("stream")
        || lower.contains("transport")
        || lower.contains("incomplete")
        || lower.contains("stopped")
        || lower.contains("lost")
        || raw.contains("断开")
        || raw.contains("超时")
        || raw.contains("连接")
        || raw.contains("中断")
}

/// Tracks transfer origins, user cancellations, and reconnect auto-resume items.
#[derive(Default)]
pub struct TransferResumeRegistry {
    order: VecDeque<TransferId>,
    sources: HashMap<TransferId, TransferSource>,
    pending_pulls: VecDeque<Arc<PullRequest>>,
    user_cancelled: HashSet<TransferId>,
    paused: HashSet<TransferId>,
}

impl TransferResumeRegistry {
    pub fn record_send(
        &mut self,
        id: TransferId,
        path: PathBuf,
        is_dir: bool,
        mount_clipboard: bool,
    ) {
        self.user_cancelled.remove(&id);
        self.insert_source(
            id,
            TransferSource::LocalSend {
                path,
                is_dir,
                mount_clipboard,
            },
        );
    }

    pub fn record_pending_pull(&mut self, pull: Arc<PullRequest>) {
        self.pending_pulls.push_back(pull);
        while self.pending_pulls.len() > MAX_REMEMBERED_SOURCES {
            self.pending_pulls.pop_front();
        }
    }

    /// Read the engine's decision for this exact request. Offers do not
    /// carry a path, so historical rows must never be matched by name.
    pub fn bind_views(&mut self, views: &[TransferView]) {
        for _ in 0..self.pending_pulls.len() {
            let Some(pull) = self.pending_pulls.pop_front() else {
                break;
            };
            match pull.response() {
                PullResponse::Failed => {}
                PullResponse::Offered(id)
                    if views.iter().any(|v| v.id == id && v.dir == Direction::Recv) =>
                {
                    self.insert_source(
                        id,
                        TransferSource::RemotePull {
                            remote_path: pull.remote_path().to_owned(),
                        },
                    );
                }
                // The current snapshot may have been taken before the offer.
                _ => self.pending_pulls.push_back(pull),
            }
        }
        for v in views {
            if !self.sources.contains_key(&v.id) || self.user_cancelled.contains(&v.id) {
                continue;
            }
            match v.state {
                TransferState::Paused => {
                    self.paused.insert(v.id);
                }
                TransferState::Failed => {} // A stream error can mask the last pause.
                _ => {
                    self.paused.remove(&v.id);
                }
            }
        }
    }

    pub fn mark_cancelled(&mut self, id: TransferId) {
        self.paused.remove(&id);
        self.user_cancelled.insert(id);
    }

    pub fn has_source(&self, id: &TransferId) -> bool {
        self.sources.contains_key(id)
    }

    /// Returns the remembered source for an explicit user `file_retry` request
    /// and clears any prior `user_cancelled` mark on `id`.
    pub fn take_retry_source(&mut self, id: TransferId) -> Option<TransferSource> {
        self.paused.remove(&id);
        self.user_cancelled.remove(&id);
        self.sources.get(&id).cloned()
    }

    /// Separates automatic recovery from transfers held for explicit resume
    /// after a transient session reconnect (`SessionEvent::Down -> Up`).
    pub fn collect_incomplete_for_reconnect(
        &mut self,
        views: &[TransferView],
    ) -> ReconnectTransfers {
        self.bind_views(views);
        let mut sorted: Vec<&TransferView> = views.iter().collect();
        sorted.sort_by_key(|v| v.queue_seq);

        let mut out = ReconnectTransfers::default();
        for view in sorted {
            if self.user_cancelled.contains(&view.id) {
                continue;
            }
            let should_resume = match view.state {
                TransferState::Waiting | TransferState::Transferring | TransferState::Paused => {
                    true
                }
                TransferState::Failed => is_transient_disconnect_error(view.error.as_deref()),
                TransferState::Done => false,
            };
            if !should_resume {
                continue;
            }
            if let Some(src) = self.sources.get(&view.id) {
                if self.paused.contains(&view.id) {
                    let mut held = view.clone();
                    held.state = TransferState::Paused;
                    held.error = None;
                    out.paused.push((held, src.clone()));
                } else if !out.automatic.contains(src) {
                    out.automatic.push(src.clone());
                }
            }
        }
        for pending in self.pending_pulls.drain(..) {
            if pending.response() == PullResponse::Failed {
                continue;
            }
            let src = TransferSource::RemotePull {
                remote_path: pending.remote_path().to_owned(),
            };
            if !out.automatic.contains(&src) {
                out.automatic.push(src);
            }
        }
        out
    }

    fn insert_source(&mut self, id: TransferId, source: TransferSource) {
        if !self.sources.contains_key(&id) {
            if self.order.len() >= MAX_REMEMBERED_SOURCES
                && let Some(old) = self.order.pop_front()
            {
                self.sources.remove(&old);
                self.paused.remove(&old);
                self.user_cancelled.remove(&old);
            }
            self.order.push_back(id);
        }
        self.sources.insert(id, source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_view(
        id: u8,
        dir: Direction,
        name: &str,
        state: TransferState,
        error: Option<&str>,
        seq: u64,
    ) -> TransferView {
        TransferView {
            id: [id; 16],
            name: name.to_owned(),
            dir,
            size: 1024,
            done: 256,
            state,
            error: error.map(str::to_owned),
            local_path: None,
            queue_seq: seq,
            is_folder: false,
        }
    }

    #[test]
    fn a_pause_survives_a_stream_error_and_cancellation_still_wins() {
        let mut reg = TransferResumeRegistry::default();
        reg.record_send([1; 16], "a.iso".into(), false, false);
        reg.insert_source(
            [2; 16],
            TransferSource::RemotePull {
                remote_path: "D:/folder".into(),
            },
        );
        let mut views = [
            mk_view(1, Direction::Send, "a.iso", TransferState::Paused, None, 1),
            mk_view(2, Direction::Recv, "folder", TransferState::Paused, None, 2),
        ];
        reg.bind_views(&views);
        views[0].state = TransferState::Failed;
        views[0].error = Some("connection lost".into());
        let plan = reg.collect_incomplete_for_reconnect(&views);
        assert!(plan.automatic.is_empty());
        assert_eq!(plan.paused.len(), 2);
        assert!(
            plan.paused
                .iter()
                .all(|(v, _)| v.state == TransferState::Paused && v.error.is_none())
        );
        reg.mark_cancelled([1; 16]);
        views[1].state = TransferState::Transferring;
        let plan = reg.collect_incomplete_for_reconnect(&views);
        assert!(plan.paused.is_empty());
        assert_eq!(
            plan.automatic,
            vec![TransferSource::RemotePull {
                remote_path: "D:/folder".into()
            }]
        );
    }

    #[test]
    fn action_flags_reflect_state_direction_and_ultra_capability() {
        let send_tx = mk_view(
            1,
            Direction::Send,
            "a.bin",
            TransferState::Transferring,
            None,
            1,
        );
        assert_eq!(
            transfer_action_flags(&send_tx, false, true),
            (true, false, false)
        );

        let recv_tx = mk_view(
            2,
            Direction::Recv,
            "b.bin",
            TransferState::Transferring,
            None,
            2,
        );
        assert_eq!(
            transfer_action_flags(&recv_tx, false, true),
            (false, false, false)
        );
        assert_eq!(
            transfer_action_flags(&recv_tx, true, true),
            (true, false, false)
        );

        let recv_paused = mk_view(3, Direction::Recv, "c.bin", TransferState::Paused, None, 3);
        assert_eq!(
            transfer_action_flags(&recv_paused, true, true),
            (false, true, false)
        );

        let failed = mk_view(
            4,
            Direction::Send,
            "d.bin",
            TransferState::Failed,
            Some("io"),
            4,
        );
        assert_eq!(
            transfer_action_flags(&failed, true, true),
            (false, false, true)
        );
        assert_eq!(
            transfer_action_flags(&failed, true, false),
            (false, false, false)
        );
    }

    #[test]
    fn registry_collects_incomplete_and_excludes_user_cancelled_and_permanent_errors_on_reconnect()
    {
        let mut reg = TransferResumeRegistry::default();
        reg.record_send([1; 16], PathBuf::from("C:/a.iso"), false, false);
        reg.record_send([2; 16], PathBuf::from("C:/b.iso"), false, false);
        reg.record_send([3; 16], PathBuf::from("C:/done.iso"), false, false);
        reg.record_send([5; 16], PathBuf::from("C:/corrupt.iso"), false, false);
        reg.record_send(
            [6; 16],
            PathBuf::from("C:/peer_cancelled.iso"),
            false,
            false,
        );
        reg.insert_source(
            [4; 16],
            TransferSource::RemotePull {
                remote_path: r"C:\Remote\BigFolder".to_owned(),
            },
        );
        reg.mark_cancelled([2; 16]);

        let views = vec![
            mk_view(
                1,
                Direction::Send,
                "a.iso",
                TransferState::Transferring,
                None,
                1,
            ),
            mk_view(
                2,
                Direction::Send,
                "b.iso",
                TransferState::Failed,
                Some("Cancelled"),
                2,
            ),
            mk_view(3, Direction::Send, "done.iso", TransferState::Done, None, 3),
            // Real `yq-core` worker/tree_sync error on transient stream drop: `Some("Incomplete")`.
            mk_view(
                4,
                Direction::Recv,
                "BigFolder",
                TransferState::Failed,
                Some("Incomplete"),
                4,
            ),
            // Permanent errors must NEVER auto-resume on reconnect.
            mk_view(
                5,
                Direction::Send,
                "corrupt.iso",
                TransferState::Failed,
                Some("HashMismatch"),
                5,
            ),
            mk_view(
                6,
                Direction::Send,
                "peer_cancelled.iso",
                TransferState::Failed,
                Some("Cancelled"),
                6,
            ),
        ];

        assert!(is_transient_disconnect_error(Some("Incomplete")));
        assert!(is_transient_disconnect_error(Some("stream stopped")));
        assert!(is_transient_disconnect_error(Some("connection lost")));
        for perm in [
            "HashMismatch",
            "Cancelled",
            "Busy",
            "TooLarge",
            "NameRejected",
            "IoFailed",
        ] {
            assert!(
                !is_transient_disconnect_error(Some(perm)),
                "permanent error {perm:?} must not auto-resume"
            );
        }

        let resume = reg.collect_incomplete_for_reconnect(&views);
        assert_eq!(
            resume.automatic,
            vec![
                TransferSource::LocalSend {
                    path: PathBuf::from("C:/a.iso"),
                    is_dir: false,
                    mount_clipboard: false,
                },
                TransferSource::RemotePull {
                    remote_path: r"C:\Remote\BigFolder".to_owned(),
                },
            ]
        );
    }
}
