//! Incoming unidirectional stream dispatcher for [`ControllerSession`].
//!
//! Separated from `controller.rs` to keep every module under the 2,000-line
//! ceiling while retaining the original per-stream read bounds.

use super::*;

/// Queue capacity for incoming FEC shard streams (plan 3B).
pub const SHARD_QUEUE: usize = 64;

/// One incoming stripe stream carrying one or more shards of a video frame.
#[derive(Debug)]
pub struct ShardStream {
    pub frame: FrameHeader,
    pub shard: ShardHeader,
    pub recv: RecvStream,
}

pub(super) async fn uni_dispatcher(
    conn: Connection,
    frame_tx: mpsc::Sender<FrameStream>,
    shard_tx: mpsc::Sender<ShardStream>,
    clipboard_tx: mpsc::Sender<ClipboardMessage>,
    file_tx: mpsc::Sender<RecvStream>,
    peer: Arc<AtomicU64>,
) {
    uni_dispatcher_within(
        conn,
        frame_tx,
        shard_tx,
        clipboard_tx,
        file_tx,
        peer,
        HEADER_READ_TIMEOUT,
        CLIPBOARD_READ_TIMEOUT,
    )
    .await
}

/// Max concurrent background clipboard body readers so slow or malicious
/// clipboard streams cannot accumulate unbounded tasks.
const MAX_INFLIGHT_CLIPBOARDS: usize = 64;

/// [`uni_dispatcher`] with both read bounds injectable (tests use short
/// ones), in the file's `_within` style.
#[allow(clippy::too_many_arguments)]
pub(super) async fn uni_dispatcher_within(
    conn: Connection,
    frame_tx: mpsc::Sender<FrameStream>,
    shard_tx: mpsc::Sender<ShardStream>,
    clipboard_tx: mpsc::Sender<ClipboardMessage>,
    file_tx: mpsc::Sender<RecvStream>,
    peer: Arc<AtomicU64>,
    header_timeout: Duration,
    clipboard_timeout: Duration,
) {
    let clipboard_slots = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_CLIPBOARDS));
    // Quinn exposes streams in ID order. The first packet of an earlier
    // stream can still be in retransmission while many later frames are
    // complete. Keep pending reads in this task so disconnect cancels them
    // together. Poll in accept order to avoid scrambling ready LAN frames.
    const MAX_PENDING_HEADERS: usize = 32;
    let route = async |mut recv: RecvStream| {
        let mut kind = [0u8; 1];
        match tokio::time::timeout(header_timeout, recv.read_exact(&mut kind)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return true,
            Err(_) => {
                warn!("a stream never delivered its kind byte; skipping it");
                let _ = recv.stop(0u32.into());
                return true;
            }
        }
        if kind[0] == StreamKind::Video as u8 {
            let mut bytes = [0u8; FRAME_HEADER_LEN];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!("a video stream ended before its frame header");
                    return true;
                }
                Err(_) => {
                    warn!("a video stream stalled before its frame header; skipping it");
                    let _ = recv.stop(0u32.into());
                    return true;
                }
            }
            let header = match FrameHeader::decode(&bytes) {
                Ok(header) => header,
                Err(e) => {
                    warn!(error = %e, "a video stream carried an undecodable frame header");
                    let _ = recv.stop(0u32.into());
                    return true;
                }
            };
            if let Err(reason) = header.validate_video_bounds() {
                warn!(
                    seq = header.seq,
                    width = header.width,
                    height = header.height,
                    payload_len = header.payload_len,
                    reason,
                    "refusing a video frame with invalid header bounds"
                );
                let _ = recv.stop(0u32.into());
                return true;
            }
            match tokio::time::timeout(header_timeout, frame_tx.send(FrameStream { header, recv }))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let mut stream = e.0;
                    let _ = stream.recv.stop(0u32.into());
                    return false;
                }
                Err(_) => {
                    warn!("video frame queue stayed full past header timeout; dropping stream");
                }
            }
        } else if kind[0] == StreamKind::VideoShard as u8 {
            let mut frame_bytes = [0u8; FRAME_HEADER_LEN];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut frame_bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!("a video shard stream ended before its frame header");
                    return true;
                }
                Err(_) => {
                    warn!("a video shard stream stalled before its frame header; skipping it");
                    let _ = recv.stop(0u32.into());
                    return true;
                }
            }
            let mut shard_bytes = [0u8; SHARD_HEADER_LEN];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut shard_bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!("a video shard stream ended before its shard header");
                    return true;
                }
                Err(_) => {
                    warn!("a video shard stream stalled before its shard header; skipping it");
                    let _ = recv.stop(0u32.into());
                    return true;
                }
            }
            let frame = match FrameHeader::decode(&frame_bytes) {
                Ok(frame) => frame,
                Err(e) => {
                    warn!(error = %e, "a video shard stream carried an undecodable frame header");
                    let _ = recv.stop(0u32.into());
                    return true;
                }
            };
            let shard = ShardHeader::decode(&shard_bytes);
            if frame.validate_video_bounds().is_err()
                || !shard.is_valid()
                || !shard.matches_frame(&frame)
            {
                warn!(
                    seq = frame.seq,
                    payload_len = frame.payload_len,
                    "refusing a video shard stream with invalid or inconsistent headers"
                );
                let _ = recv.stop(0u32.into());
                return true;
            }
            match tokio::time::timeout(
                header_timeout,
                shard_tx.send(ShardStream { frame, shard, recv }),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let mut stream = e.0;
                    let _ = stream.recv.stop(0u32.into());
                    return false;
                }
                Err(_) => {
                    warn!("video shard queue stayed full past header timeout; dropping stream");
                }
            }
        } else if kind[0] == StreamKind::Clipboard as u8 {
            let Ok(permit) = Arc::clone(&clipboard_slots).try_acquire_owned() else {
                warn!("too many in-flight clipboard streams; stopping excess stream");
                let _ = recv.stop(0u32.into());
                return true;
            };
            let clipboard_tx = clipboard_tx.clone();
            tokio::spawn(async move {
                let _permit = permit;
                match tokio::time::timeout(clipboard_timeout, read_clipboard(&mut recv)).await {
                    Ok(Ok(msg)) => match clipboard_tx.try_send(msg) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            warn!("the clipboard queue is full; dropping a message");
                        }
                    },
                    Ok(Err(e)) => {
                        warn!(error = %e, "reading a clipboard message failed");
                        let _ = recv.stop(0u32.into());
                    }
                    Err(_) => {
                        warn!(
                            "a clipboard message did not arrive whole within \
                             {clipboard_timeout:?}; stopping its stream"
                        );
                        let _ = recv.stop(0u32.into());
                    }
                }
            });
        } else if kind[0] == StreamKind::File as u8
            && peer.load(Ordering::Relaxed) & FEATURE_FILE_TRANSFER != 0
        {
            if let Err(e) = file_tx.try_send(recv) {
                let mut recv = e.into_inner();
                let _ = recv.stop(0u32.into());
            }
        } else {
            debug!(kind = kind[0], "stopping a stream of an unknown kind");
            let _ = recv.stop(0u32.into());
        }
        true
    };

    let mut pending = Vec::new();
    loop {
        tokio::select! {
            biased;
            (index, keep_routing) = next_routed(&mut pending), if !pending.is_empty() => {
                drop(pending.remove(index));
                if !keep_routing {
                    return;
                }
            }
            stream = conn.accept_uni(), if pending.len() < MAX_PENDING_HEADERS => {
                let Ok(stream) = stream else { return };
                pending.push(Box::pin(route(stream)));
            }
        }
    }
}

async fn next_routed<F: Future<Output = bool>>(
    pending: &mut [std::pin::Pin<Box<F>>],
) -> (usize, bool) {
    use std::task::Poll;
    std::future::poll_fn(|cx| {
        for (index, stream) in pending.iter_mut().enumerate() {
            if let Poll::Ready(keep_routing) = stream.as_mut().poll(cx) {
                return Poll::Ready((index, keep_routing));
            }
        }
        Poll::Pending
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn later_video_bypasses_unfinished_headers_before_their_original_deadline() {
        let (conn, _mine, _peer, remote) = super::super::tests::loopback_pair().await;
        let (frame_tx, mut frames) = mpsc::channel(4);
        let (shard_tx, _shards) = mpsc::channel(4);
        let (clipboard_tx, _clipboards) = mpsc::channel(4);
        let (file_tx, _files) = mpsc::channel(4);
        let dispatch = tokio::spawn(uni_dispatcher(
            conn,
            frame_tx,
            shard_tx,
            clipboard_tx,
            file_tx,
            Arc::new(AtomicU64::new(0)),
        ));
        let mut partial = remote.open_uni().await.unwrap();
        partial
            .write_all(&[StreamKind::Video as u8, 0])
            .await
            .unwrap();
        let mut shard = remote.open_uni().await.unwrap();
        shard
            .write_all(&[StreamKind::VideoShard as u8])
            .await
            .unwrap();
        super::super::tests::push_video(&remote, 42).await;
        let frame = tokio::time::timeout(Duration::from_millis(500), frames.recv())
            .await
            .expect("complete frame blocked by earlier stream")
            .unwrap();
        assert_eq!(frame.header.seq, 42);
        drop((partial, shard));
        dispatch.abort();
    }
}
