//! Outbound supervisors, inbound stream readers, ultra segment verifiers, and
//! finalizers for [`super::engine::FileEngine`].

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use iroh::endpoint::{ReadExactError, RecvStream};
use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tokio::task::JoinSet;
use tracing::debug;

use super::archive::{ArchiveError, TempBundleGuard, is_folder_bundle_name, unpack_bundle_to_dir};
use super::engine::{
    CANCELLED_ERROR, DONE_WAIT, FileEngine, FileEvent, FileIo, FileTransport, TransferState,
    in_view, out_view, terminal,
};
use super::fast_hash::{
    hash_path_range, read_exact_pause_aware, run_ultra_outbound, segment_range,
    wait_notified_pause_aware,
};
use super::sink::{OfferMeta, Sink, SinkError};
use super::source::send_stream_from;
use super::tree_sync::{
    TreeOutboundState, TreeStreamOutcome, run_tree_incoming_stream, run_tree_outbound,
};
use crate::protocol::{
    ControlMessage, FEATURE_FOLDER_TRANSFER, FILE_CHUNK_HEADER_LEN, FILE_CHUNK_MAX_LEN, FileReject,
    TransferId, decode_chunk_header, encode_chunk_header,
};
use crate::transport::priority;

/// One accepted outbound transfer's supervisor: dispatches standard single-file,
/// ultra single-file (`FileUltraOffer`), or zero-temp-disk `tree_sync`, then
/// waits (pause-aware, bounded by `DONE_WAIT`) for the receiver's `FileDone`.
pub(crate) struct ReadyJob {
    pub engine: Weak<FileEngine>,
    pub file_io: FileIo,
    pub transport: Arc<dyn FileTransport>,
    pub id: TransferId,
    pub path: PathBuf,
    pub _cleanup_temp: Option<Arc<TempBundleGuard>>,
    pub meta: OfferMeta,
    pub ultra_fast: bool,
    pub segment_bytes: u64,
    pub tree: Option<Arc<TreeOutboundState>>,
    pub start_offset: u64,
    pub paused: watch::Receiver<bool>,
    pub cancelled: watch::Receiver<bool>,
    pub done: Arc<AtomicU64>,
    pub finished: Arc<Notify>,
}

impl ReadyJob {
    pub(crate) async fn run(mut self) {
        let send_result: io::Result<()> = if let Some(tree) = self.tree.take() {
            let engine_weak = self.engine.clone();
            let id = self.id;
            let need_timeout = self
                .engine
                .upgrade()
                .map_or(DONE_WAIT, |e| e.inbound_timeout().max(DONE_WAIT));
            run_tree_outbound(
                Arc::clone(&self.transport),
                self.file_io.clone(),
                self.id,
                tree,
                self.paused.clone(),
                self.cancelled.clone(),
                Arc::clone(&self.done),
                need_timeout,
                move || {
                    if let Some(eng) = engine_weak.upgrade() {
                        let view = eng.lock_out().get(&id).map(out_view);
                        if let Some(v) = view {
                            eng.emit(FileEvent::Update(v));
                        }
                    }
                },
            )
            .await
        } else if self.ultra_fast {
            run_ultra_outbound(
                Arc::clone(&self.transport),
                &self.file_io,
                self.id,
                &self.path,
                &self.meta,
                self.segment_bytes,
                self.start_offset,
                self.paused.clone(),
                self.cancelled.clone(),
                Arc::clone(&self.done),
            )
            .await
        } else {
            run_standard_outbound(&self).await
        };

        if *self.cancelled.borrow() {
            return;
        }
        let Some(engine) = self.engine.upgrade() else {
            return;
        };
        if let Err(err) = send_result {
            // A local reopen can fail after the peer has accepted the offer.
            // Release its receive slot even if no data stream was opened.
            engine.send_now(ControlMessage::FileError {
                transfer_id: self.id,
                reason: FileReject::IoFailed,
            });
            engine.finish_out(self.id, TransferState::Failed, Some(err.to_string()));
            return;
        }
        // Every stream finished: wait pause-aware up to `DONE_WAIT` for `FileDone`.
        loop {
            let settled = engine
                .lock_out()
                .get(&self.id)
                .is_none_or(|record| terminal(record.state));
            if settled || *self.cancelled.borrow() {
                return;
            }
            match wait_notified_pause_aware(
                &self.finished,
                DONE_WAIT,
                &mut self.paused,
                &mut self.cancelled,
            )
            .await
            {
                Ok(true) => continue,
                Ok(false) => {
                    engine.finish_out(self.id, TransferState::Failed, Some("Incomplete".into()));
                    return;
                }
                Err(()) => return,
            }
        }
    }
}

async fn run_standard_outbound(job: &ReadyJob) -> io::Result<()> {
    let mut tasks: JoinSet<io::Result<()>> = JoinSet::new();
    for index in 0..u64::from(job.meta.streams) {
        let transport = Arc::clone(&job.transport);
        let id = job.id;
        let path = job.path.clone();
        let file_io = job.file_io.clone();
        let meta = job.meta.clone();
        let start_offset = job.start_offset;
        let paused = job.paused.clone();
        let cancelled = job.cancelled.clone();
        let done = Arc::clone(&job.done);
        tasks.spawn(async move {
            let send = transport
                .open_stream()
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            priority::apply(&send, priority::LOW);
            let send = Arc::new(AsyncMutex::new(send));
            send.lock().await.write_all(&id).await.map_err(wire_io)?;
            let wire = Arc::clone(&send);
            let counter = Arc::clone(&done);
            send_stream_from(
                file_io.open_read(&path),
                &meta,
                index as u8,
                start_offset,
                paused,
                cancelled,
                async move |offset: u64, data: &[u8]| {
                    let header = encode_chunk_header(offset, data.len() as u32);
                    let mut send = wire.lock().await;
                    send.write_all(&header).await.map_err(wire_io)?;
                    send.write_all(data).await.map_err(wire_io)?;
                    drop(send);
                    counter.fetch_add(data.len() as u64, Ordering::Relaxed);
                    Ok(())
                },
            )
            .await?;
            if let Err(e) = send.lock().await.finish() {
                debug!(error = %e, "finishing a file stream failed");
            }
            Ok(())
        });
    }
    let mut failure: Option<io::Error> = None;
    while let Some(result) = tasks.join_next().await {
        let error = match result {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => e,
            Err(e) => io::Error::other(format!("stream task failed: {e}")),
        };
        if *job.cancelled.borrow() {
            return Ok(());
        }
        if failure.is_none() {
            failure = Some(error);
            tasks.abort_all();
        }
    }
    if let Some(err) = failure {
        return Err(err);
    }
    Ok(())
}

/// One inbound stream's reader: routes `tree_sync` streams to `tree_sync.rs`
/// and single-file streams through pause-aware chunk decoding + ultra segment
/// verification.
pub(crate) async fn run_incoming_stream(engine_weak: Weak<FileEngine>, mut recv: RecvStream) {
    let Some(engine) = engine_weak.upgrade() else {
        return;
    };
    let mut id_buf = [0u8; 16];
    if !matches!(
        tokio::time::timeout(engine.inbound_timeout(), recv.read_exact(&mut id_buf)).await,
        Ok(Ok(()))
    ) {
        let _ = recv.stop(0u32.into());
        return;
    }
    let id = id_buf;

    enum AttachedKind {
        Rejected,
        Tree {
            tree: Arc<super::tree_sync::TreeInboundState>,
            paused: watch::Receiver<bool>,
        },
        SingleFile {
            paused: watch::Receiver<bool>,
            ultra_fast: bool,
        },
    }

    let attached = {
        let mut inc = engine.lock_inc();
        match inc.get_mut(&id) {
            Some(record) if !terminal(record.state) => {
                if let Some(tree) = record.tree.clone() {
                    AttachedKind::Tree {
                        tree,
                        paused: record.paused_tx.subscribe(),
                    }
                } else if record.sink.is_some() && record.streams_attached < record.streams_expected
                {
                    record.streams_attached = record.streams_attached.saturating_add(1);
                    let ultra_fast = record.sink.as_ref().is_some_and(Sink::is_ultra_fast);
                    AttachedKind::SingleFile {
                        paused: record.paused_tx.subscribe(),
                        ultra_fast,
                    }
                } else {
                    AttachedKind::Rejected
                }
            }
            _ => AttachedKind::Rejected,
        }
    };

    match attached {
        AttachedKind::Rejected => {
            let _ = recv.stop(0u32.into());
        }
        AttachedKind::Tree { tree, paused } => {
            let eng_prog = Arc::downgrade(&engine);
            let eng_timeout = Arc::clone(&engine);
            let outcome = run_tree_incoming_stream(
                Arc::clone(&engine.transport),
                id,
                tree,
                recv,
                move || eng_timeout.inbound_timeout(),
                paused,
                move |new_done| {
                    if let Some(eng) = eng_prog.upgrade() {
                        let view = {
                            let mut inc = eng.lock_inc();
                            inc.get_mut(&id).and_then(|r| {
                                if terminal(r.state) {
                                    None
                                } else {
                                    // Independent streams can deliver their
                                    // progress callbacks out of order.
                                    r.done = r.done.max(new_done);
                                    Some(in_view(r))
                                }
                            })
                        };
                        if let Some(v) = view {
                            eng.emit(FileEvent::Update(v));
                        }
                    }
                },
            )
            .await;
            match outcome {
                TreeStreamOutcome::Continue => {}
                TreeStreamOutcome::Completed(root_dir) => {
                    let mut inc = engine.lock_inc();
                    if let Some(record) = inc.get_mut(&id)
                        && !terminal(record.state)
                    {
                        record.done = record.meta.size;
                        record.state = TransferState::Done;
                        record.error = None;
                        record.local_path = Some(root_dir.to_string_lossy().into_owned());
                        let view = in_view(record);
                        drop(inc);
                        engine.emit(FileEvent::Update(view));
                        engine.send_now(ControlMessage::FileDone { transfer_id: id });
                    }
                }
                TreeStreamOutcome::Failed(reason, msg) => {
                    let should_fail = engine
                        .lock_inc()
                        .get(&id)
                        .is_some_and(|r| !terminal(r.state));
                    if should_fail {
                        engine.send_now(ControlMessage::FileError {
                            transfer_id: id,
                            reason,
                        });
                        engine.finish_inc(id, TransferState::Failed, Some(msg));
                    }
                }
            }
        }
        AttachedKind::SingleFile {
            mut paused,
            ultra_fast,
        } => {
            run_single_file_stream(engine, id, recv, &mut paused, ultra_fast).await;
        }
    }
}

async fn run_single_file_stream(
    engine: Arc<FileEngine>,
    id: TransferId,
    mut recv: RecvStream,
    paused: &mut watch::Receiver<bool>,
    ultra_fast: bool,
) {
    let mut header = [0u8; FILE_CHUNK_HEADER_LEN];
    let mut data = vec![0u8; FILE_CHUNK_MAX_LEN as usize];
    loop {
        let clean_end = match read_exact_pause_aware(
            &mut recv,
            &mut header,
            || engine.inbound_timeout(),
            paused,
        )
        .await
        {
            Ok(()) => false,
            Err(ReadExactError::FinishedEarly(_)) => true,
            Err(_) => {
                let _ = recv.stop(0u32.into());
                engine.send_now(ControlMessage::FileError {
                    transfer_id: id,
                    reason: FileReject::Incomplete,
                });
                engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
                return;
            }
        };
        if clean_end {
            break;
        }
        let (offset, len) = match decode_chunk_header(&header) {
            Ok(pair) => pair,
            Err(_) => {
                let _ = recv.stop(0u32.into());
                engine.send_now(ControlMessage::FileError {
                    transfer_id: id,
                    reason: FileReject::TooLarge,
                });
                engine.finish_inc(id, TransferState::Failed, Some("TooLarge".into()));
                return;
            }
        };
        if len == 0 {
            let _ = recv.stop(0u32.into());
            engine.send_now(ControlMessage::FileError {
                transfer_id: id,
                reason: FileReject::Incomplete,
            });
            engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
            return;
        }
        if read_exact_pause_aware(
            &mut recv,
            &mut data[..len as usize],
            || engine.inbound_timeout(),
            paused,
        )
        .await
        .is_err()
        {
            let _ = recv.stop(0u32.into());
            engine.send_now(ControlMessage::FileError {
                transfer_id: id,
                reason: FileReject::Incomplete,
            });
            engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
            return;
        }
        let finalize_now = {
            let mut inc = engine.lock_inc();
            let Some(record) = inc.get_mut(&id) else {
                return;
            };
            if terminal(record.state) || record.sink.is_none() {
                return;
            }
            let outcome = match record.sink.as_mut() {
                Some(sink) => sink.write_chunk(offset, &data[..len as usize]),
                None => return,
            };
            match outcome {
                Ok(()) => {
                    record.done = record.sink.as_ref().map_or(record.done, Sink::bytes_done);
                    let view = in_view(record);
                    let ready = record.sink.as_ref().is_some_and(|s| {
                        s.complete() && (!s.is_ultra_fast() || s.all_segments_verified())
                    });
                    drop(inc);
                    engine.emit(FileEvent::Update(view));
                    ready
                }
                Err(SinkError::Rejected(reason)) => {
                    drop(inc);
                    engine.send_now(ControlMessage::FileError {
                        transfer_id: id,
                        reason: reason.clone(),
                    });
                    engine.finish_inc(id, TransferState::Failed, Some(format!("{reason:?}")));
                    return;
                }
                Err(SinkError::Io(e)) => {
                    drop(inc);
                    engine.send_now(ControlMessage::FileError {
                        transfer_id: id,
                        reason: FileReject::IoFailed,
                    });
                    engine.finish_inc(id, TransferState::Failed, Some(e.to_string()));
                    return;
                }
            }
        };
        if ultra_fast {
            schedule_ready_segment_verifications(Arc::downgrade(&engine), id);
        }
        if finalize_now {
            finalize_incoming(Arc::clone(&engine), id).await;
            return;
        }
    }

    let (counted, verify_notify) = {
        let mut inc = engine.lock_inc();
        let Some(record) = inc.get_mut(&id) else {
            return;
        };
        if terminal(record.state) || record.sink.is_none() {
            return;
        }
        record.streams_finished = record.streams_finished.saturating_add(1);
        (
            record.streams_finished >= record.streams_expected,
            Arc::clone(&record.verify_notify),
        )
    };
    if !counted {
        return;
    }
    if ultra_fast {
        schedule_ready_segment_verifications(Arc::downgrade(&engine), id);
        let (_cancel_tx, mut dummy_cancel) = watch::channel(false);
        loop {
            let state = {
                let inc = engine.lock_inc();
                match inc.get(&id) {
                    None => return,
                    Some(r) if terminal(r.state) || r.finalizing => return,
                    Some(r) => match r.sink.as_ref() {
                        None => return,
                        Some(s) if !s.complete() => Err(()),
                        Some(s) if s.all_segments_verified() => Ok(true),
                        Some(_) => Ok(false),
                    },
                }
            };
            match state {
                Err(()) => {
                    engine.send_now(ControlMessage::FileError {
                        transfer_id: id,
                        reason: FileReject::Incomplete,
                    });
                    engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
                    return;
                }
                Ok(true) => {
                    finalize_incoming(engine, id).await;
                    return;
                }
                Ok(false) => {
                    match wait_notified_pause_aware(
                        &verify_notify,
                        DONE_WAIT,
                        paused,
                        &mut dummy_cancel,
                    )
                    .await
                    {
                        Ok(true) => continue,
                        Ok(false) | Err(()) => {
                            let still_open = engine
                                .lock_inc()
                                .get(&id)
                                .is_some_and(|r| !terminal(r.state) && !r.finalizing);
                            if still_open {
                                engine.send_now(ControlMessage::FileError {
                                    transfer_id: id,
                                    reason: FileReject::Incomplete,
                                });
                                engine.finish_inc(
                                    id,
                                    TransferState::Failed,
                                    Some("Incomplete".into()),
                                );
                            }
                            return;
                        }
                    }
                }
            }
        }
    }
    let complete = engine
        .lock_inc()
        .get(&id)
        .and_then(|record| record.sink.as_ref())
        .is_some_and(Sink::complete);
    if complete {
        finalize_incoming(engine, id).await;
    } else {
        engine.send_now(ControlMessage::FileError {
            transfer_id: id,
            reason: FileReject::Incomplete,
        });
        engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
    }
}

/// Schedules `spawn_blocking` SHA-256 verification for every ultra segment
/// whose bytes are fully covered on `.part.yq` and whose `FileSegmentVerify`
/// digest has arrived.
pub(crate) fn schedule_ready_segment_verifications(engine_weak: Weak<FileEngine>, id: TransferId) {
    let Some(engine) = engine_weak.upgrade() else {
        return;
    };
    let jobs: Vec<(u32, PathBuf, u64, u64, [u8; 32])> = {
        let mut inc = engine.lock_inc();
        let Some(record) = inc.get_mut(&id) else {
            return;
        };
        if terminal(record.state) || record.finalizing {
            return;
        }
        let Some(sink) = record.sink.as_ref().filter(|s| s.is_ultra_fast()) else {
            return;
        };
        let mut ready = Vec::new();
        for (&seg_idx, &expected) in &record.pending_segments {
            if record.verifying_segments.contains(&seg_idx) || sink.is_segment_verified(seg_idx) {
                continue;
            }
            if sink.is_segment_covered(seg_idx)
                && let Some((start, end)) =
                    segment_range(seg_idx, record.meta.size, sink.segment_bytes())
            {
                ready.push((
                    seg_idx,
                    sink.part_path().to_path_buf(),
                    start,
                    end,
                    expected,
                ));
            }
        }
        for &(seg_idx, _, _, _, _) in &ready {
            record.verifying_segments.insert(seg_idx);
        }
        ready
    };

    for (seg_idx, part_path, start, end, expected) in jobs {
        let eng_weak = Arc::downgrade(&engine);
        let file_io = engine.file_io();
        tokio::spawn(async move {
            let actual = tokio::task::spawn_blocking(move || {
                let _guard = file_io.enter()?;
                hash_path_range(&part_path, start, end - start)
            })
            .await;
            let Some(eng) = eng_weak.upgrade() else {
                return;
            };
            match actual {
                Ok(Ok(digest)) if digest == expected => {
                    let finalize_now = {
                        let mut inc = eng.lock_inc();
                        let Some(record) = inc.get_mut(&id) else {
                            return;
                        };
                        record.verifying_segments.remove(&seg_idx);
                        record.pending_segments.remove(&seg_idx);
                        if terminal(record.state) || record.finalizing {
                            return;
                        }
                        let Some(sink) = record.sink.as_mut() else {
                            return;
                        };
                        if let Err(e) = sink.mark_segment_verified(seg_idx) {
                            drop(inc);
                            eng.send_now(ControlMessage::FileError {
                                transfer_id: id,
                                reason: FileReject::IoFailed,
                            });
                            eng.finish_inc(id, TransferState::Failed, Some(e.to_string()));
                            return;
                        }
                        record.verify_notify.notify_waiters();
                        sink.complete() && sink.all_segments_verified()
                    };
                    if finalize_now {
                        finalize_incoming(eng, id).await;
                    }
                }
                Ok(Ok(_mismatch)) => {
                    let mut inc = eng.lock_inc();
                    if let Some(record) = inc.get_mut(&id)
                        && !terminal(record.state)
                    {
                        record.verifying_segments.remove(&seg_idx);
                        if let Some(sink) = record.sink.take()
                            && let Ok(_guard) = eng.enter_io_guard()
                        {
                            sink.discard();
                        }
                        record.state = TransferState::Failed;
                        record.error = Some("HashMismatch".into());
                        record.verify_notify.notify_waiters();
                        let view = in_view(record);
                        drop(inc);
                        eng.emit(FileEvent::Update(view));
                        eng.send_now(ControlMessage::FileError {
                            transfer_id: id,
                            reason: FileReject::HashMismatch,
                        });
                    }
                }
                Ok(Err(e)) => {
                    eng.send_now(ControlMessage::FileError {
                        transfer_id: id,
                        reason: FileReject::IoFailed,
                    });
                    eng.finish_inc(id, TransferState::Failed, Some(e.to_string()));
                }
                Err(e) => {
                    eng.send_now(ControlMessage::FileError {
                        transfer_id: id,
                        reason: FileReject::IoFailed,
                    });
                    eng.finish_inc(id, TransferState::Failed, Some(e.to_string()));
                }
            }
        });
    }
}

/// Takes the sink out of the record, verifies (standard) or skips re-read
/// (ultra already segment-verified), publishes via `publish_noclobber`, and
/// sends `FileDone`.
pub(crate) async fn finalize_incoming(engine: Arc<FileEngine>, id: TransferId) {
    let (sink, should_unpack, receive_dir) = {
        let mut inc = engine.lock_inc();
        let Some(record) = inc.get_mut(&id) else {
            return;
        };
        if terminal(record.state) || record.finalizing {
            return;
        }
        record.finalizing = true;
        let should_unpack =
            engine.peer.has(FEATURE_FOLDER_TRANSFER) && is_folder_bundle_name(&record.meta.name);
        (
            record.sink.take(),
            should_unpack,
            engine.cfg.receive_dir.clone(),
        )
    };
    let Some(sink) = sink else {
        return;
    };
    let file_io = engine.file_io();
    let outcome = match tokio::task::spawn_blocking(move || {
        let _guard = file_io.enter()?;
        let published = sink.finalize()?;
        if should_unpack {
            match unpack_bundle_to_dir(&published, &receive_dir) {
                Ok(unpacked_dir) => Ok(unpacked_dir),
                Err(err) => {
                    let _ = std::fs::remove_file(&published);
                    let mapped = match err {
                        ArchiveError::UnsafePath(_) | ArchiveError::SymlinkRefused => {
                            SinkError::Rejected(FileReject::NameRejected)
                        }
                        ArchiveError::TooLarge(_) | ArchiveError::TooManyEntries(_) => {
                            SinkError::Rejected(FileReject::TooLarge)
                        }
                        other => SinkError::Io(io::Error::from(other)),
                    };
                    Err(mapped)
                }
            }
        } else {
            Ok(published)
        }
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(e) => Err(SinkError::Io(std::io::Error::other(e.to_string()))),
    };
    match outcome {
        Ok(final_path) => {
            let mut inc = engine.lock_inc();
            if let Some(record) = inc.get_mut(&id) {
                if terminal(record.state) {
                    drop(inc);
                    let Ok(_guard) = engine.enter_io_guard() else {
                        return;
                    };
                    if final_path.is_dir() {
                        let _ = std::fs::remove_dir_all(&final_path);
                    } else {
                        let _ = std::fs::remove_file(&final_path);
                    }
                    return;
                }
                debug!(
                    name = %record.meta.name,
                    state = ?TransferState::Done,
                    "incoming transfer"
                );
                record.state = TransferState::Done;
                record.error = None;
                record.local_path = Some(final_path.to_string_lossy().into_owned());
                record.verify_notify.notify_waiters();
                let view = in_view(record);
                drop(inc);
                engine.emit(FileEvent::Update(view));
            }
            engine.send_now(ControlMessage::FileDone { transfer_id: id });
        }
        Err(SinkError::Rejected(reason)) => {
            engine.send_now(ControlMessage::FileError {
                transfer_id: id,
                reason: reason.clone(),
            });
            engine.finish_inc(id, TransferState::Failed, Some(format!("{reason:?}")));
        }
        Err(SinkError::Io(e)) => {
            let cancelled_artifacts = {
                let inc = engine.lock_inc();
                inc.get(&id).and_then(|record| {
                    (record.state == TransferState::Failed
                        && record.error.as_deref() == Some(CANCELLED_ERROR))
                    .then(|| record.artifact_paths.clone())
                })
            };
            if let Some((part, sidecar)) = cancelled_artifacts {
                if let Ok(_guard) = engine.enter_io_guard() {
                    super::sink::remove_artifact_paths(&part, &sidecar);
                }
                return;
            }
            engine.send_now(ControlMessage::FileError {
                transfer_id: id,
                reason: FileReject::IoFailed,
            });
            engine.finish_inc(id, TransferState::Failed, Some(e.to_string()));
        }
    }
}

fn wire_io(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
