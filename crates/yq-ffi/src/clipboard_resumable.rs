//! Smart dual-mode resumable clipboard pull (`FEATURE_ULTRA_FILE_TRANSFER`):
//! - Thresholds & message formatting for `ClipboardMessage::VirtualResumableHint`
//!   (`> 2 GiB` or `> 2,048` entries / wire-budget truncation).
//! - Controlled-side `ControlMessage::ClipboardPullResumable { batch_id }`
//!   handler: validates the whitelisted `batch_id` root paths against
//!   `ServiceAgentContext` (lock screen, user profile, NTFS reparse points),
//!   offers them over `FileEngine` (`offer` / zero-temp-disk `offer_directory`),
//!   and responds with `ControlMessage::ClipboardStageFiles { batch_id, transfer_ids }`
//!   so the controller auto-mounts landed files/folders into local `CF_HDROP`.

use std::path::PathBuf;
use std::sync::Arc;

use yq_core::file::{FileEngine, FileTransport, is_symlink_or_reparse};
use yq_core::protocol::{ControlMessage, FOLDER_ULTRA_MAX_ENTRIES, TransferId};

use crate::service_ipc::{ServiceAgentContext, ensure_not_reparse_point};

/// Default threshold (`2 GiB`) above which a virtual clipboard offer also
/// advertises `VirtualResumableHint` for one-click resumable `FileEngine` pull.
pub const CLIPBOARD_RESUMABLE_HINT_MIN_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Upper bound when continuing a lightweight count/size walk past the 2,048
/// virtual-clipboard wire cap so the UI shows accurate total counts up to
/// `FOLDER_ULTRA_MAX_ENTRIES` (`250,000`).
pub const MAX_RESUMABLE_SCAN_ENTRIES: u64 = FOLDER_ULTRA_MAX_ENTRIES as u64;

/// Returns `true` when the sender should emit `VirtualResumableHint` for a
/// scanned clipboard batch against `min_bytes`.
pub fn should_emit_resumable_hint_with_threshold(
    peer_ultra: bool,
    total_bytes: u64,
    truncated: bool,
    min_bytes: u64,
) -> bool {
    peer_ultra && (truncated || total_bytes > min_bytes)
}

/// Returns `true` when the sender should emit `VirtualResumableHint` using the
/// production `2 GiB` threshold.
#[cfg(test)]
pub fn should_emit_resumable_hint(peer_ultra: bool, total_bytes: u64, truncated: bool) -> bool {
    should_emit_resumable_hint_with_threshold(
        peer_ultra,
        total_bytes,
        truncated,
        CLIPBOARD_RESUMABLE_HINT_MIN_BYTES,
    )
}

/// Active resumable pull hint stored on the receiver side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumableClipboardHint {
    pub batch_id: u64,
    pub total_entries: u64,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// Actionable banner message when a copied directory exceeds the 2,048-entry
/// virtual-clipboard wire limit.
pub fn truncated_hint_message(total_entries: u64) -> String {
    format!("远端已复制超大目录（共 {total_entries} 项）· 点击断点续传拉取")
}

/// Banner message when a copied batch is `<= 2,048` entries (`!truncated`) but
/// exceeds `2 GiB`, keeping both direct `Ctrl+V` and resumable pull available.
pub fn large_virtual_hint_message(formatted_size: &str) -> String {
    format!("按 Ctrl+V 流式粘贴（{formatted_size}），或点击断点续传拉取")
}

/// Validates and serves an incoming `ControlMessage::ClipboardPullResumable`
/// request against the active whitelisted `source_roots` for `batch_id`.
///
/// Enforces:
/// 1. `ServiceAgentContext::ensure_unlocked_user_desktop()` when running as a
///    Windows `SYSTEM` service (blocks Winlogon / lock screen).
/// 2. Whitelisted `batch_id` lookup (never accepts arbitrary paths from wire).
/// 3. Non-reparse-point / symlink rejection (`symlink_metadata` + ancestor check)
///    and user-profile / private-dir boundary checks under `service_ctx`.
/// 4. Offers each root path over `FileEngine` (`offer` or `offer_directory`)
///    and sends `ControlMessage::ClipboardStageFiles { batch_id, transfer_ids }`
///    so the requester tracks progress and auto-mounts local `CF_HDROP`.
pub async fn handle_controlled_clipboard_pull_resumable(
    batch_id: u64,
    source_roots: Option<Vec<PathBuf>>,
    engine: Arc<FileEngine>,
    transport: Arc<dyn FileTransport>,
    service_ctx: Option<ServiceAgentContext>,
) {
    let profile_dir = if let Some(svc) = service_ctx.as_ref() {
        match svc.ensure_unlocked_user_desktop() {
            Ok(dir) => Some(dir),
            Err(reason) => {
                let _ = transport
                    .send_control(ControlMessage::ClipboardFilesMounted {
                        batch_id,
                        ok: false,
                        message: reason,
                    })
                    .await;
                return;
            }
        }
    } else {
        None
    };

    let Some(roots) = source_roots.filter(|r| !r.is_empty()) else {
        let _ = transport
            .send_control(ControlMessage::ClipboardFilesMounted {
                batch_id,
                ok: false,
                message: "远端剪贴板批次已过期或不存在，请重新复制".to_owned(),
            })
            .await;
        return;
    };

    let mut validated: Vec<(PathBuf, bool)> = Vec::with_capacity(roots.len());
    for root in roots {
        if let Err(reason) = ensure_not_reparse_point(&root) {
            let _ = transport
                .send_control(ControlMessage::ClipboardFilesMounted {
                    batch_id,
                    ok: false,
                    message: reason,
                })
                .await;
            return;
        }
        if let (Some(svc), Some(profile)) = (service_ctx.as_ref(), profile_dir.as_ref()) {
            let raw = root.to_string_lossy();
            if let Err(reason) = svc.check_user_profile_boundary(&raw, profile, true) {
                let _ = transport
                    .send_control(ControlMessage::ClipboardFilesMounted {
                        batch_id,
                        ok: false,
                        message: reason,
                    })
                    .await;
                return;
            }
            if let Err(reason) = svc.check_file_path_allowed(&raw, profile, true) {
                let _ = transport
                    .send_control(ControlMessage::ClipboardFilesMounted {
                        batch_id,
                        ok: false,
                        message: reason,
                    })
                    .await;
                return;
            }
        }
        let md = match std::fs::symlink_metadata(&root) {
            Ok(md) => md,
            Err(err) => {
                let _ = transport
                    .send_control(ControlMessage::ClipboardFilesMounted {
                        batch_id,
                        ok: false,
                        message: format!("无法读取远端剪贴板源文件：{err}"),
                    })
                    .await;
                return;
            }
        };
        if is_symlink_or_reparse(&md) {
            let _ = transport
                .send_control(ControlMessage::ClipboardFilesMounted {
                    batch_id,
                    ok: false,
                    message: "安全限制：拒绝通过剪贴板传输符号链接或重解析点".to_owned(),
                })
                .await;
            return;
        }
        if md.is_dir() {
            validated.push((root, true));
        } else if md.is_file() {
            validated.push((root, false));
        }
    }

    if validated.is_empty() {
        let _ = transport
            .send_control(ControlMessage::ClipboardFilesMounted {
                batch_id,
                ok: false,
                message: "远端剪贴板中没有可断点续传的常规文件或目录".to_owned(),
            })
            .await;
        return;
    }

    let mut transfer_ids: Vec<TransferId> = Vec::with_capacity(validated.len());
    for (path, is_dir) in validated {
        let res = if is_dir {
            engine.offer_directory(path).await
        } else {
            engine.offer(path).await
        };
        match res {
            Ok(tid) => transfer_ids.push(tid),
            Err(err) => {
                for prev in transfer_ids {
                    engine.cancel(prev);
                }
                let _ = transport
                    .send_control(ControlMessage::ClipboardFilesMounted {
                        batch_id,
                        ok: false,
                        message: format!("启动断点续传拉取失败：{err}"),
                    })
                    .await;
                return;
            }
        }
    }

    let _ = transport
        .send_control(ControlMessage::ClipboardStageFiles {
            batch_id,
            transfer_ids,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumable_hint_threshold_triggers_for_over_2gib_or_truncated() {
        assert!(!should_emit_resumable_hint(
            false,
            CLIPBOARD_RESUMABLE_HINT_MIN_BYTES + 1,
            true
        ));
        assert!(!should_emit_resumable_hint(
            true,
            CLIPBOARD_RESUMABLE_HINT_MIN_BYTES,
            false
        ));
        assert!(should_emit_resumable_hint(
            true,
            CLIPBOARD_RESUMABLE_HINT_MIN_BYTES + 1,
            false
        ));
        assert!(should_emit_resumable_hint(true, 1024, true));
        assert_eq!(
            truncated_hint_message(3500),
            "远端已复制超大目录（共 3500 项）· 点击断点续传拉取"
        );
    }
}
