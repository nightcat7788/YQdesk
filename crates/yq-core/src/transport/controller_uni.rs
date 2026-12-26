//! Incoming unidirectional stream dispatcher for [`ControllerSession`].
//!
//! Separated from `controller.rs` to keep every module under the 2,000-line
//! ceiling without changing routing behavior or read bounds.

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
    loop {
        let mut recv = match conn.accept_uni().await {
            Ok(recv) => recv,
            // The connection is finished; no more streams will come.
            Err(_) => return,
        };
        let mut kind = [0u8; 1];
        match tokio::time::timeout(header_timeout, recv.read_exact(&mut kind)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => continue,
            Err(_) => {
                warn!("a stream never delivered its kind byte; skipping it");
                let _ = recv.stop(0u32.into());
                continue;
            }
        }
        if kind[0] == StreamKind::Video as u8 {
            let mut bytes = [0u8; FRAME_HEADER_LEN];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!("a video stream ended before its frame header");
                    continue;
                }
                Err(_) => {
                    warn!("a video stream stalled before its frame header; skipping it");
                    let _ = recv.stop(0u32.into());
                    continue;
                }
            }
            let header = match FrameHeader::decode(&bytes) {
                Ok(header) => header,
                Err(e) => {
                    warn!(error = %e, "a video stream carried an undecodable frame header");
                    let _ = recv.stop(0u32.into());
                    continue;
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
                continue;
            }
            match tokio::time::timeout(header_timeout, frame_tx.send(FrameStream { header, recv }))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let mut stream = e.0;
                    let _ = stream.recv.stop(0u32.into());
                    return;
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
                    continue;
                }
                Err(_) => {
                    warn!("a video shard stream stalled before its frame header; skipping it");
                    let _ = recv.stop(0u32.into());
                    continue;
                }
            }
            let mut shard_bytes = [0u8; SHARD_HEADER_LEN];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut shard_bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    warn!("a video shard stream ended before its shard header");
                    continue;
                }
                Err(_) => {
                    warn!("a video shard stream stalled before its shard header; skipping it");
                    let _ = recv.stop(0u32.into());
                    continue;
                }
            }
            let frame = match FrameHeader::decode(&frame_bytes) {
                Ok(frame) => frame,
                Err(e) => {
                    warn!(error = %e, "a video shard stream carried an undecodable frame header");
                    let _ = recv.stop(0u32.into());
                    continue;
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
                continue;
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
                    return;
                }
                Err(_) => {
                    warn!("video shard queue stayed full past header timeout; dropping stream");
                }
            }
        } else if kind[0] == StreamKind::Clipboard as u8 {
            let Ok(permit) = Arc::clone(&clipboard_slots).try_acquire_owned() else {
                warn!("too many in-flight clipboard streams; stopping excess stream");
                let _ = recv.stop(0u32.into());
                continue;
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
    }
}
