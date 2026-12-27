//! The file transfer engine: the state machine that joins the wire to the
//! local halves — one offer over the control stream, one answer, the file's
//! bytes over four `File` streams at the lowest priority, the SHA-256
//! verified when the last chunk lands, and the completion message back.
//!
//! The engine does not pick a session: [`FileTransport`] is implemented
//! once per session type, and the caller feeds every control message and
//! every inbound stream in through [`FileEngine::on_control`] and
//! [`FileEngine::on_stream`] (the application pumps). The feature gate
//! lives here: a peer that never announced [`FEATURE_FILE_TRANSFER`] is an
//! older build, so nothing file-shaped is sent to it or answered for it.
//! Peer-named paths follow ruling R-2B-9 in one place — any absolute path,
//! never a relative one, never a `..` component. Logging records the
//! user-visible name and the transfer state only, never a local path.
//!
//! Nothing here blocks the video path: every inbound stream gets its own
//! reader task (the uni dispatcher's spawned-reader shape), the outbound
//! streams run at [`priority::LOW`], and the events channel is written
//! with `try_send` only — a full channel drops the update, never the
//! caller.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use iroh::endpoint::{ReadExactError, RecvStream, SendStream};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tracing::debug;

use crate::clock::monotonic_ns;
use crate::protocol::{
    CONTROL_MAX_LEN, ControlMessage, FEATURE_FILE_TRANSFER, FEATURE_FOLDER_TRANSFER,
    FILE_CHUNK_HEADER_LEN, FILE_CHUNK_MAX_LEN, FILE_STREAMS, FileListing, FileReject, PeerFeatures,
    StreamKind, TransferId, decode_chunk_header, encode_chunk_header, encode_control,
};
use crate::transport::controlled::{ControlledSession, SessionError};
use crate::transport::controller::ControllerSession;
use crate::transport::priority;

use super::archive::{
    ArchiveError, TempBundleGuard, is_folder_bundle_name, is_symlink_or_reparse,
    stage_directory_bundle, unpack_bundle_to_dir,
};
use super::browse::{list_dir, make_dir};
use super::sink::{OfferMeta, Sink, SinkError};
use super::source::{plan_transfer, send_stream_into};

/// How long the sender waits for the receiver's `FileDone` after its own
/// streams have finished before the transfer is declared incomplete.
const DONE_WAIT: Duration = Duration::from_secs(30);
/// How long one outgoing browse/mkdir/pull request may stay unanswered
/// before its pending entry expires with [`PEER_UNANSWERED`].
const PENDING_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound on reading one chunk header or payload on an inbound file stream.
const INBOUND_CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// The pending request's timeout message, as the brief pins it.
const PEER_UNANSWERED: &str = "对端未应答";
/// The refusal for a peer-named path that is relative or carries a `..`
/// component (ruling R-2B-9); it reaches the peer as the answering
/// operation's error message.
const PATH_REFUSAL: &str = "仅接受绝对路径，且不允许 .. 成分";
/// The error string a cancelled transfer carries on both sides.
const CANCELLED_ERROR: &str = "Cancelled";
/// The error string for a queued offer whose release-time send failed: the
/// session died before the offer ever went out, and the row says so.
const OFFER_NOT_SENT: &str = "the connection closed before the offer was sent";

/// The two session abilities the engine needs: opening a raw
/// [`StreamKind::File`] unidirectional stream and queueing one control
/// message. Boxed futures keep the trait object-safe (E0038: an
/// `impl Future` return position cannot be made `dyn`).
///
/// Method syntax on an `Arc<ControllerSession>`/`Arc<ControlledSession>`
/// receiver resolves to THIS trait's method, not the session's inherent
/// one — the trait candidate sits one autoderef step earlier. See the
/// impl comment for what that means for the impl bodies.
pub trait FileTransport: Send + Sync + 'static {
    fn open_stream(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SendStream, SessionError>> + Send + '_>>;
    fn send_control(
        &self,
        msg: ControlMessage,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionError>> + Send + '_>>;
}

impl FileTransport for Arc<ControllerSession> {
    fn open_stream(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SendStream, SessionError>> + Send + '_>> {
        let session = Arc::clone(self);
        // The inherent methods are called by their explicit paths: the
        // trait's method names shadow the session's own for a receiver of
        // `Arc<_>` (method resolution finds the trait candidate one
        // autoderef step earlier), so `session.send_control(...)` inside
        // this impl would resolve back to this very method — unbounded
        // recursion the first time a caller under an imported
        // `FileTransport` sent any control message.
        Box::pin(
            async move { ControllerSession::open_raw_uni(&session, StreamKind::File as u8).await },
        )
    }

    fn send_control(
        &self,
        msg: ControlMessage,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionError>> + Send + '_>> {
        let session = Arc::clone(self);
        Box::pin(async move { ControllerSession::send_control(&session, msg).await })
    }
}

impl FileTransport for Arc<ControlledSession> {
    fn open_stream(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SendStream, SessionError>> + Send + '_>> {
        let session = Arc::clone(self);
        Box::pin(
            async move { ControlledSession::open_raw_uni(&session, StreamKind::File as u8).await },
        )
    }

    fn send_control(
        &self,
        msg: ControlMessage,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionError>> + Send + '_>> {
        let session = Arc::clone(self);
        Box::pin(async move { ControlledSession::send_control(&session, msg).await })
    }
}

/// Which way one transfer moves, from this side's point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Send,
    Recv,
}

/// A transfer's life, as the transfer list shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferState {
    Waiting,
    Transferring,
    Paused,
    Done,
    Failed,
}

/// One transfer-list row: what the UI shows. `queue_seq` is the engine's
/// enqueue order (ruling R-2B-14): the transfer list sorts waiting rows by
/// it, because the random transfer id orders nothing a person can read.
/// `Debug` is hand-written so the local path never lands in a log — the
/// path column is interface output, not log output.
#[derive(Clone)]
pub struct TransferView {
    pub id: TransferId,
    pub name: String,
    pub dir: Direction,
    pub size: u64,
    pub done: u64,
    pub state: TransferState,
    pub error: Option<String>,
    pub local_path: Option<String>,
    pub queue_seq: u64,
}

impl std::fmt::Debug for TransferView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferView")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("dir", &self.dir)
            .field("size", &self.size)
            .field("done", &self.done)
            .field("state", &self.state)
            .field("error", &self.error)
            .field("local_path", &self.local_path.as_ref().map(|_| "<local>"))
            .field("queue_seq", &self.queue_seq)
            .finish()
    }
}

/// Everything the engine reports back: transfer updates, browse listings,
/// the answers to mkdir/pull requests, and free-form notices.
#[derive(Debug)]
pub enum FileEvent {
    Update(TransferView),
    Listing(FileListing),
    OpResult { request_id: u32, error: String },
    Notice(String),
}

/// Where received files land and which directory a peer's empty browse
/// path names.
#[derive(Clone, Debug)]
pub struct FileEngineConfig {
    pub receive_dir: PathBuf,
    pub browse_root: PathBuf,
    /// The authorization gate made structural (ruling R-2B-4): whether this
    /// end's session carries the CONTROL grant. The engine refuses to start
    /// without it — `FileEngine::new` answers [`FileError::GrantDenied`] —
    /// so a lesser session cannot construct a working engine at all. (The
    /// peer's feature bit stays the per-path gate; the grant is the
    /// constructor's.)
    pub granted_control: bool,
}

/// Why an engine call failed locally: the feature is off on the peer, the
/// grant is missing, the connection is gone, the disk refused, or the peer
/// refused the transfer.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("the peer has not announced the file-transfer feature")]
    FeatureOff,
    #[error("this session was not granted CONTROL; the file engine refuses to start")]
    GrantDenied,
    #[error("the connection is closed")]
    Closed,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("transfer rejected: {0:?}")]
    Rejected(FileReject),
}

/// One outgoing transfer: a local `offer`, or a file served for the peer's
/// `FilePull`. The path never goes to the logs.
struct Outbound {
    meta: OfferMeta,
    /// The on-disk file streamed over `File` streams (for folders, the staged `.yqdir`).
    path: PathBuf,
    /// User-facing local path reported in [`TransferView::local_path`].
    display_path: PathBuf,
    /// Optional RAII cleanup guard for a staged `.yqdir` folder bundle.
    cleanup_temp: Option<Arc<TempBundleGuard>>,
    /// The engine's enqueue order at the moment this record joined the
    /// outbound side (ruling R-2B-14): pushed offers and pulled offers
    /// alike draw the next number from the one per-engine counter.
    queue_seq: u64,
    state: TransferState,
    error: Option<String>,
    /// Bytes handed to the wire so far, updated by the stream tasks.
    done: Arc<AtomicU64>,
    paused_tx: watch::Sender<bool>,
    cancelled_tx: watch::Sender<bool>,
    /// Keeps a receiver alive from record creation until the stream tasks
    /// subscribe their own, so a pause armed before the answer is not lost.
    #[allow(dead_code)]
    _paused_rx: watch::Receiver<bool>,
    #[allow(dead_code)]
    _cancelled_rx: watch::Receiver<bool>,
    /// Wakes the waiting supervisor when `FileDone` (or a cancel) arrives.
    done_notify: Arc<Notify>,
    /// The supervisor's handle; aborted on cancel to stop the streams.
    supervisor: Option<JoinHandle<()>>,
}

/// One inbound transfer: an accepted offer writing into its sink.
struct Inbound {
    meta: OfferMeta,
    /// The engine's enqueue order at the moment this record joined the
    /// inbound side (ruling R-2B-14), from the same per-engine counter the
    /// outbound side draws from.
    queue_seq: u64,
    /// `None` once taken for finalize, discard, or a failure that releases
    /// the handle (the part file and the sidecar stay on disk).
    sink: Option<Sink>,
    state: TransferState,
    error: Option<String>,
    /// The published path once finalize succeeded.
    local_path: Option<String>,
    /// Bytes covered so far, mirrored from the sink after each chunk.
    done: u64,
    streams_expected: u8,
    streams_attached: u8,
    streams_finished: u8,
    /// True while one reader task owns the sink for finalize; the others
    /// stop instead of mistaking the taken sink for an incomplete file.
    finalizing: bool,
    /// Actual part & sidecar paths on disk (preserved for cleanup if a
    /// resumed transfer is cancelled after disconnect).
    artifact_paths: (PathBuf, PathBuf),
}

/// Which kind of outgoing request a pending entry waits for.
#[derive(Clone, Copy, PartialEq)]
enum PendingKind {
    Browse,
    Mkdir,
    Pull,
}

/// The engine's outbound send slot and the offers waiting for it: at most
/// one offer is on the wire per direction, and the rest wait here in offer
/// order (the brief's one-`Transferring`-per-direction rule). The waiting
/// records sit in the map as `Waiting`; the slot decides who has actually
/// sent.
#[derive(Default)]
struct OutboundQueue {
    /// The transfer whose offer is out and has not ended yet.
    active: Option<TransferId>,
    /// Offers waiting for the active transfer to end, in offer order.
    waiting: VecDeque<TransferId>,
}

/// The engine: one per session side, built by the application once the
/// session is up. All bookkeeping sits behind plain `Mutex`es that are
/// never held across an await.
pub struct FileEngine {
    transport: Arc<dyn FileTransport>,
    peer: PeerFeatures,
    cfg: FileEngineConfig,
    events: mpsc::Sender<FileEvent>,
    out: Mutex<HashMap<TransferId, Outbound>>,
    inc: Mutex<HashMap<TransferId, Inbound>>,
    /// The outbound offer queue: one offer on the wire at a time, the rest
    /// in offer order. Lock order is `queue` then `out`, never the reverse.
    queue: Mutex<OutboundQueue>,
    pending: Arc<Mutex<HashMap<u32, PendingKind>>>,
    next_request_id: AtomicU32,
    seq: AtomicU64,
    /// The enqueue-order counter (ruling R-2B-14): one per engine,
    /// increasing, stamped on every record when it joins the transfer list
    /// — a pushed offer, a pulled offer joining the outbound queue, or an
    /// accepted inbound offer. The snapshot sorts by it, so the window's
    /// waiting rows line up in the order the user queued them.
    next_queue_seq: AtomicU64,
    /// This engine's own weak handle, filled once in [`FileEngine::new`];
    /// spawned tasks hold it so they never resurrect a dropped engine.
    self_weak: OnceLock<Weak<FileEngine>>,
}

impl FileEngine {
    /// Builds the engine. R-2B-4's grant gate lives here: a config without
    /// the CONTROL grant refuses construction, so no wiring — today's or a
    /// future one — can start an engine for a lesser session.
    pub fn new(
        transport: Arc<dyn FileTransport>,
        peer: PeerFeatures,
        cfg: FileEngineConfig,
        events: mpsc::Sender<FileEvent>,
    ) -> Result<Arc<Self>, FileError> {
        if !cfg.granted_control {
            debug!("no file engine: this session was not granted CONTROL");
            return Err(FileError::GrantDenied);
        }
        let engine = Arc::new(Self {
            transport,
            peer,
            cfg,
            events,
            out: Mutex::new(HashMap::new()),
            inc: Mutex::new(HashMap::new()),
            queue: Mutex::new(OutboundQueue::default()),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_request_id: AtomicU32::new(0),
            seq: AtomicU64::new(0),
            next_queue_seq: AtomicU64::new(0),
            self_weak: OnceLock::new(),
        });
        let _ = engine.self_weak.set(Arc::downgrade(&engine));
        Ok(engine)
    }

    /// Returns the peer's negotiated feature flags captured by this engine.
    pub fn peer_features(&self) -> PeerFeatures {
        self.peer
    }

    /// Offers one local file: hash it, register the transfer, send the
    /// `FileOffer`. The feature gate comes first — a peer that never
    /// announced the bit gets nothing, not even a read of the file. One
    /// outbound offer is on the wire at a time: when another transfer of
    /// this direction is still moving, the offer waits in the queue and
    /// goes out as the ones before it end (the waiting record shows as
    /// `Waiting` in the transfer list).
    pub async fn offer(&self, path: PathBuf) -> Result<TransferId, FileError> {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            debug!("offer refused: the peer has not announced the file-transfer feature");
            return Err(FileError::FeatureOff);
        }
        let id = self.new_transfer_id();
        let hash_path = path.clone();
        let meta = tokio::task::spawn_blocking(move || plan_transfer(&hash_path, id))
            .await
            .map_err(|e| FileError::Io(std::io::Error::other(e.to_string())))?
            .map_err(FileError::Io)?;
        debug!(name = %meta.name, "offering a file");
        self.enqueue_outbound_offer(id, meta, path.clone(), path, None)
            .await
    }

    /// Recursively packs `dir_path` into a staged `YQDIR01` `.yqdir` bundle
    /// (skipping symlinks/reparse points, enforcing `<= 10,000` entries and
    /// `<= 16 GiB`) and offers it over the file streams; the staged `.yqdir`
    /// is automatically deleted once the transfer finishes, fails, or cancels.
    pub async fn offer_directory(&self, dir_path: PathBuf) -> Result<TransferId, FileError> {
        if !self.peer.has(FEATURE_FILE_TRANSFER) || !self.peer.has(FEATURE_FOLDER_TRANSFER) {
            debug!("directory offer refused: peer lacks file or folder transfer feature");
            return Err(FileError::FeatureOff);
        }
        let id = self.new_transfer_id();
        let pack_dir = dir_path.clone();
        let (guard, meta) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let (guard, _stats) = stage_directory_bundle(&pack_dir).map_err(io::Error::from)?;
            let meta = plan_transfer(guard.bundle_path(), id)?;
            Ok((guard, meta))
        })
        .await
        .map_err(|e| FileError::Io(io::Error::other(e.to_string())))?
        .map_err(FileError::Io)?;
        let stream_path = guard.bundle_path().to_path_buf();
        debug!(name = %meta.name, "offering a packed directory bundle");
        self.enqueue_outbound_offer(id, meta, stream_path, dir_path, Some(Arc::new(guard)))
            .await
    }

    async fn enqueue_outbound_offer(
        &self,
        id: TransferId,
        meta: OfferMeta,
        stream_path: PathBuf,
        display_path: PathBuf,
        cleanup_temp: Option<Arc<TempBundleGuard>>,
    ) -> Result<TransferId, FileError> {
        let (paused_tx, paused_rx) = watch::channel(false);
        let (cancelled_tx, cancelled_rx) = watch::channel(false);
        let view = {
            let mut out = self.lock_out();
            let record = Outbound {
                meta: meta.clone(),
                path: stream_path,
                display_path,
                cleanup_temp,
                queue_seq: self.next_queue_seq(),
                state: TransferState::Waiting,
                error: None,
                done: Arc::new(AtomicU64::new(0)),
                paused_tx,
                cancelled_tx,
                _paused_rx: paused_rx,
                _cancelled_rx: cancelled_rx,
                done_notify: Arc::new(Notify::new()),
                supervisor: None,
            };
            let view = out_view(&record);
            out.insert(id, record);
            view
        };
        let msg = ControlMessage::FileOffer {
            transfer_id: id,
            name: meta.name.clone(),
            size: meta.size,
            sha256: meta.sha256,
            chunk_len: meta.chunk_len,
            streams: meta.streams,
        };
        // Take the send slot or queue behind whoever holds it.
        let goes_now = self.take_send_slot(id, &meta.name);
        if goes_now && self.transport.send_control(msg).await.is_err() {
            self.lock_out().remove(&id);
            self.release_send_slot(id);
            return Err(FileError::Closed);
        }
        self.emit(FileEvent::Update(view));
        Ok(id)
    }

    /// Asks the peer to send one of its files over; the peer answers with
    /// an offer (a transfer of its own making) or an `OpResult` failure.
    pub async fn pull(&self, remote_path: String) -> Result<(), FileError> {
        self.request(remote_path, PendingKind::Pull).await
    }

    /// Asks the peer for one directory listing; the reply arrives as
    /// [`FileEvent::Listing`]. An empty path means the peer's browse root.
    pub async fn browse(&self, path: String) -> Result<(), FileError> {
        self.request(path, PendingKind::Browse).await
    }

    /// Asks the peer to create one directory; the reply arrives as
    /// [`FileEvent::OpResult`].
    pub async fn mkdir(&self, path: String) -> Result<(), FileError> {
        self.request(path, PendingKind::Mkdir).await
    }

    /// The one outgoing request shape: feature gate, allocate a request id,
    /// send, arm the pending entry's expiry.
    async fn request(&self, path: String, kind: PendingKind) -> Result<(), FileError> {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            return Err(FileError::FeatureOff);
        }
        let request_id = self.next_request_id();
        let msg = match kind {
            PendingKind::Browse => ControlMessage::FileBrowse { request_id, path },
            PendingKind::Mkdir => ControlMessage::FileMkdir { request_id, path },
            PendingKind::Pull => ControlMessage::FilePull { request_id, path },
        };
        // Register pending BEFORE sending so a fast loopback/LAN reply can
        // never arrive and be dropped before the pending entry exists.
        self.register_pending(request_id, kind);
        if self.transport.send_control(msg).await.is_err() {
            self.lock_pending().remove(&request_id);
            return Err(FileError::Closed);
        }
        Ok(())
    }

    /// The application pump: every control message the subscription hands
    /// over goes through here.
    pub fn on_control(&self, msg: &ControlMessage) {
        match msg {
            ControlMessage::FileOffer {
                transfer_id,
                name,
                size,
                sha256,
                chunk_len,
                streams,
            } => self.on_offer(
                *transfer_id,
                name.clone(),
                *size,
                *sha256,
                *chunk_len,
                *streams,
            ),
            ControlMessage::FileAnswer {
                transfer_id,
                accepted,
                resume_offset,
                reason,
            } => {
                if *accepted {
                    self.start_outbound(*transfer_id, *resume_offset);
                } else {
                    let error = reason
                        .as_ref()
                        .map_or_else(|| "Rejected".to_string(), |r| format!("{r:?}"));
                    self.finish_out(*transfer_id, TransferState::Failed, Some(error));
                }
            }
            ControlMessage::FileCancel { transfer_id } => self.on_cancel(*transfer_id),
            ControlMessage::FileDone { transfer_id } => {
                let mut out = self.lock_out();
                let Some(record) = out.get_mut(transfer_id) else {
                    return;
                };
                if terminal(record.state) {
                    return;
                }
                debug!(
                    name = %record.meta.name,
                    state = ?TransferState::Done,
                    "outgoing transfer"
                );
                record.state = TransferState::Done;
                record.error = None;
                record.supervisor = None;
                record.cleanup_temp = None;
                let view = out_view(record);
                record.done_notify.notify_one();
                drop(out);
                self.emit(FileEvent::Update(view));
                self.release_send_slot(*transfer_id);
            }
            ControlMessage::FileError {
                transfer_id,
                reason,
            } => {
                let error = format!("{reason:?}");
                // The failure names one transfer; whichever side holds it
                // records the failure. The receiving side keeps the part
                // file and the sidecar: only a cancel or a hash mismatch
                // deletes them.
                self.finish_out(*transfer_id, TransferState::Failed, Some(error.clone()));
                self.finish_inc(*transfer_id, TransferState::Failed, Some(error));
            }
            ControlMessage::FileBrowse { request_id, path } => {
                self.answer_browse(*request_id, path);
            }
            ControlMessage::FileMkdir { request_id, path } => {
                self.answer_mkdir(*request_id, path);
            }
            ControlMessage::FilePull { request_id, path } => {
                self.answer_pull(*request_id, path);
            }
            ControlMessage::FileListing(listing) => {
                // A listing carries no request id; the oldest still-pending
                // browse entry is retired when it arrives.
                self.emit(FileEvent::Listing(listing.clone()));
                self.clear_one_pending(PendingKind::Browse);
            }
            ControlMessage::FileOpResult { request_id, error }
                if self.lock_pending().remove(request_id).is_some() =>
            {
                self.emit(FileEvent::OpResult {
                    request_id: *request_id,
                    error: error.clone(),
                });
            }
            _ => {}
        }
    }

    /// The application pump: every inbound `File` stream the hook hands
    /// over goes through here. One reader task per stream, in the uni
    /// dispatcher's spawned-reader shape — a slow disk write never blocks
    /// the dispatcher loop, so it never blocks the video path.
    pub fn on_stream(&self, recv: RecvStream) {
        // Defense in depth: the hooks already stop a silent peer's file
        // streams, but an engine fed by a hook that does not still
        // refuses to read one — dropping the RecvStream resets it.
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            debug!("dropping an inbound file stream: the peer has not announced the feature");
            return;
        }
        let engine = self.weak_engine();
        tokio::spawn(async move {
            run_incoming_stream(engine, recv).await;
        });
    }

    /// Cancels one transfer, whichever side holds it: the sender aborts its
    /// stream tasks, the receiver discards its part file and sidecar, and
    /// the peer hears a `FileCancel`.
    pub fn cancel(&self, id: TransferId) {
        let mut found = false;
        {
            let mut out = self.lock_out();
            if let Some(record) = out.get_mut(&id).filter(|r| !terminal(r.state)) {
                found = true;
                let _ = record.cancelled_tx.send(true);
                record.done_notify.notify_one();
                if let Some(supervisor) = record.supervisor.take() {
                    supervisor.abort();
                }
                debug!(
                    name = %record.meta.name,
                    state = ?TransferState::Failed,
                    "outgoing transfer cancelled"
                );
                record.state = TransferState::Failed;
                record.error = Some(CANCELLED_ERROR.into());
                record.cleanup_temp = None;
                self.emit(FileEvent::Update(out_view(record)));
            }
        }
        // The outbound arm may just have ended the active transfer; the
        // queue moves on (a no-op unless `id` held the send slot).
        self.release_send_slot(id);
        {
            let mut inc = self.lock_inc();
            if let Some(record) = inc.get_mut(&id) {
                if !terminal(record.state) {
                    found = true;
                    if let Some(sink) = record.sink.take() {
                        sink.discard();
                    }
                    debug!(
                        name = %record.meta.name,
                        state = ?TransferState::Failed,
                        "incoming transfer cancelled"
                    );
                    record.state = TransferState::Failed;
                    record.error = Some(CANCELLED_ERROR.into());
                    self.emit(FileEvent::Update(in_view(record)));
                } else if record.state == TransferState::Failed {
                    // A failed inbound transfer kept its `.part.yq` and sidecar
                    // for resume; an explicit cancel discards those remnants.
                    super::sink::remove_artifact_paths(
                        &record.artifact_paths.0,
                        &record.artifact_paths.1,
                    );
                }
            }
        }
        if found {
            self.send_now(ControlMessage::FileCancel { transfer_id: id });
        }
    }

    /// Pauses or resumes one outbound transfer (`None` = every one that is
    /// still moving). Inbound transfers cannot be paused: the protocol has
    /// no pause message, so a pause is a local decision about our own
    /// sending.
    pub fn set_paused(&self, id: Option<TransferId>, paused: bool) {
        let ids: Vec<TransferId> = match id {
            Some(id) => vec![id],
            None => self
                .lock_out()
                .values()
                .filter(|record| !terminal(record.state))
                .map(|record| record.meta.id)
                .collect(),
        };
        for id in ids {
            let mut out = self.lock_out();
            let Some(record) = out.get_mut(&id) else {
                continue;
            };
            if terminal(record.state) {
                continue;
            }
            let _ = record.paused_tx.send(paused);
            let flip = match (paused, record.state) {
                (true, TransferState::Transferring) => Some(TransferState::Paused),
                (false, TransferState::Paused) => Some(TransferState::Transferring),
                _ => None,
            };
            if let Some(state) = flip {
                debug!(name = %record.meta.name, state = ?state, "outgoing transfer");
                record.state = state;
                let view = out_view(record);
                drop(out);
                self.emit(FileEvent::Update(view));
            }
        }
    }

    /// Forgets the transfers that ended; a failed inbound transfer's part
    /// file and sidecar stay on disk for a later resume.
    pub fn clear_finished(&self) {
        self.lock_out().retain(|_, record| !terminal(record.state));
        self.lock_inc().retain(|_, record| !terminal(record.state));
    }

    /// The transfer list, outgoing and incoming, in enqueue order (ruling
    /// R-2B-14): the rows sort by `queue_seq`, not by the random transfer
    /// id, so queued transfers line up in the order the user queued them.
    pub fn snapshot(&self) -> Vec<TransferView> {
        let mut views: Vec<TransferView> = self.lock_out().values().map(out_view).collect();
        views.extend(self.lock_inc().values().map(in_view));
        views.sort_by_key(|view| view.queue_seq);
        views
    }

    fn lock_out(&self) -> MutexGuard<'_, HashMap<TransferId, Outbound>> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_inc(&self) -> MutexGuard<'_, HashMap<TransferId, Inbound>> {
        self.inc.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_queue(&self) -> MutexGuard<'_, OutboundQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the outbound send slot for `id`, or queues the transfer behind
    /// the active one. `true` = the offer goes on the wire now; `false` = the
    /// record shows `Waiting` and [`Self::release_send_slot`] sends the offer
    /// when the slot frees. Pulled offers take this same door (Task 6 review
    /// S-3): the per-direction single-`Transferring` rule holds for the
    /// engine's answers too, so a second pull served while the first is
    /// still moving waits instead of racing the peer's inbound Busy gate.
    fn take_send_slot(&self, id: TransferId, name: &str) -> bool {
        let mut queue = self.lock_queue();
        if queue.active.is_none() {
            queue.active = Some(id);
            true
        } else {
            queue.waiting.push_back(id);
            debug!(name = %name, "offer queued behind the active outbound transfer");
            false
        }
    }

    /// Releases the outbound send slot held by `id`, if it still holds it,
    /// and sends the next queued offer if one waits. Entries that ended or
    /// were cleared while they waited are skipped. Called after every
    /// outbound transfer reaches a terminal state; the queue never stalls
    /// behind a finished transfer.
    fn release_send_slot(&self, id: TransferId) {
        let mut queue = self.lock_queue();
        if queue.active.as_ref() != Some(&id) {
            // A queued (never-sent) or already-released transfer ending
            // frees nothing.
            return;
        }
        queue.active = None;
        let next = loop {
            let Some(candidate) = queue.waiting.pop_front() else {
                break None;
            };
            match self.lock_out().get(&candidate) {
                Some(record) if !terminal(record.state) => {
                    break Some((candidate, record.meta.clone()));
                }
                // Ended or cleared while it waited: skip to the next.
                _ => continue,
            }
        };
        if let Some((next_id, meta)) = next {
            queue.active = Some(next_id);
            drop(queue);
            debug!(name = %meta.name, "sending the next queued offer");
            self.send_queued_offer(next_id, &meta);
        }
    }

    fn lock_pending(&self) -> MutexGuard<'_, HashMap<u32, PendingKind>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// This engine's own weak handle for the tasks it spawns; a task that
    /// wakes after the application dropped the engine exits instead of
    /// resurrecting it.
    fn weak_engine(&self) -> Weak<FileEngine> {
        self.self_weak.get().cloned().unwrap_or_default()
    }

    fn next_request_id(&self) -> u32 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The next enqueue-order number (ruling R-2B-14): one counter per
    /// engine, drawn when a record joins the transfer list — pushed offers
    /// and pulled offers alike.
    fn next_queue_seq(&self) -> u64 {
        self.next_queue_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// A fresh transfer id: the operating system's random source, with a
    /// time-and-sequence fallback (ids only need to be unique inside one
    /// session, and both halves of a loopback pair sit in one process).
    fn new_transfer_id(&self) -> TransferId {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut id = [0u8; 16];
        if getrandom::getrandom(&mut id).is_err() {
            id[..8].copy_from_slice(&monotonic_ns().to_le_bytes());
            id[8..].copy_from_slice(&seq.to_le_bytes());
        }
        id
    }

    /// Pushes one event; the channel is the UI's pace, not the engine's,
    /// so a full channel drops the event and logs it — it never blocks,
    /// and the UI re-syncs from `snapshot`.
    fn emit(&self, event: FileEvent) {
        if let Err(e) = self.events.try_send(event) {
            debug!(error = %e, "the events channel is full; the event is dropped");
        }
    }

    /// Sends one control message from a sync context; a failure means the
    /// session is gone, which the transfer states already express.
    fn send_now(&self, msg: ControlMessage) {
        let transport = Arc::clone(&self.transport);
        tokio::spawn(async move {
            if let Err(e) = transport.send_control(msg).await {
                debug!(error = %e, "sending a file control message failed");
            }
        });
    }

    /// Sends one queued offer's `FileOffer` from a sync context. A failure
    /// here means the session died before the offer ever went out, and the
    /// row must tell the truth (Task 6 review Nit-1's follow-up): the
    /// record turns `Failed` instead of sitting `Waiting` forever, with
    /// nothing left to move it. `finish_out` releases the slot again, so
    /// the rest of the queue drains the same honest way.
    fn send_queued_offer(&self, id: TransferId, meta: &OfferMeta) {
        let transport = Arc::clone(&self.transport);
        let engine = self.weak_engine();
        let meta = meta.clone();
        tokio::spawn(async move {
            let msg = ControlMessage::FileOffer {
                transfer_id: id,
                name: meta.name.clone(),
                size: meta.size,
                sha256: meta.sha256,
                chunk_len: meta.chunk_len,
                streams: meta.streams,
            };
            if let Err(error) = transport.send_control(msg).await {
                debug!(name = %meta.name, error = %error, "sending a queued offer failed");
                if let Some(engine) = engine.upgrade() {
                    engine.finish_out(id, TransferState::Failed, Some(OFFER_NOT_SENT.into()));
                }
            }
        });
    }

    /// Arms one outgoing request's pending entry: after [`PENDING_TIMEOUT`]
    /// an entry still present expires with the brief's unanswered message.
    fn register_pending(&self, request_id: u32, kind: PendingKind) {
        self.lock_pending().insert(request_id, kind);
        let pending = Arc::clone(&self.pending);
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(PENDING_TIMEOUT).await;
            if pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&request_id)
                .is_some()
            {
                let _ = events.try_send(FileEvent::OpResult {
                    request_id,
                    error: PEER_UNANSWERED.into(),
                });
            }
        });
    }

    /// Retires the oldest still-pending entry of one kind (the listing
    /// reply carries no request id, so the correlation is by order).
    fn clear_one_pending(&self, kind: PendingKind) {
        let mut pending = self.lock_pending();
        let oldest = pending
            .iter()
            .filter(|(_, k)| **k == kind)
            .map(|(id, _)| *id)
            .min();
        if let Some(id) = oldest {
            pending.remove(&id);
        }
    }

    /// An accepted `FileAnswer`: mark the transfer moving and start the
    /// supervisor that walks the offer's streams.
    fn start_outbound(&self, id: TransferId, start_offset: u64) {
        let mut out = self.lock_out();
        let Some(record) = out.get_mut(&id) else {
            return;
        };
        if record.state != TransferState::Waiting {
            return;
        }
        // The row must tell the truth (Task 6 review Nit-3): a transfer
        // released from the queue into an armed pause moves no bytes —
        // `wait_while_paused` holds the first chunk — so it shows `Paused`,
        // not `Transferring`.
        let paused_now = *record.paused_tx.borrow();
        record.state = if paused_now {
            TransferState::Paused
        } else {
            TransferState::Transferring
        };
        debug!(
            name = %record.meta.name,
            state = ?record.state,
            "outgoing transfer"
        );
        let job = ReadyJob {
            engine: self.weak_engine(),
            transport: Arc::clone(&self.transport),
            id,
            path: record.path.clone(),
            _cleanup_temp: record.cleanup_temp.clone(),
            meta: record.meta.clone(),
            start_offset,
            paused: record.paused_tx.subscribe(),
            cancelled: record.cancelled_tx.subscribe(),
            done: Arc::clone(&record.done),
            finished: Arc::clone(&record.done_notify),
        };
        let view = out_view(record);
        drop(out);
        let supervisor = tokio::spawn(job.run());
        if let Some(record) = self.lock_out().get_mut(&id) {
            record.supervisor = Some(supervisor);
        }
        self.emit(FileEvent::Update(view));
    }

    /// An inbound `FileOffer`: the feature gate first, then the busy check,
    /// then the sink's own name/size screening (which creates nothing on a
    /// refusal). The answer carries the sink's resume offset so a later
    /// reconnect continues from where the part file stands.
    fn on_offer(
        &self,
        transfer_id: TransferId,
        name: String,
        size: u64,
        sha256: [u8; 32],
        chunk_len: u32,
        streams: u8,
    ) {
        // The peer announced no feature bit: an older build sent this, and
        // nothing file-shaped is answered for it.
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            debug!("ignoring a file offer from a peer without the feature");
            return;
        }
        // A peer answers `FilePull` with a `FileOffer` rather than an
        // `OpResult`; clear the matching pending entry so it does not fire
        // a false "peer unanswered" error 10 s later.
        self.clear_one_pending(PendingKind::Pull);
        if streams == 0 || streams > FILE_STREAMS {
            debug!(name = %name, streams, "refusing a file offer with invalid stream count");
            self.send_now(ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                resume_offset: 0,
                reason: Some(FileReject::Incomplete),
            });
            return;
        }
        if self
            .lock_inc()
            .values()
            .any(|record| !terminal(record.state))
        {
            debug!(name = %name, "refusing a file offer: busy");
            self.send_now(ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                resume_offset: 0,
                reason: Some(FileReject::Busy),
            });
            return;
        }
        let meta = OfferMeta {
            id: transfer_id,
            name: name.clone(),
            size,
            sha256,
            chunk_len,
            streams,
        };
        match Sink::open(&self.cfg.receive_dir, &meta) {
            Ok(sink) => {
                let resume_offset = sink.resume_offset();
                let bytes_done = sink.bytes_done();
                let artifact_paths = sink.artifact_paths();
                debug!(
                    name = %name,
                    state = ?TransferState::Transferring,
                    "incoming transfer"
                );
                let record = Inbound {
                    meta,
                    queue_seq: self.next_queue_seq(),
                    sink: Some(sink),
                    state: TransferState::Transferring,
                    error: None,
                    local_path: None,
                    done: bytes_done,
                    streams_expected: streams,
                    streams_attached: 0,
                    streams_finished: 0,
                    finalizing: false,
                    artifact_paths,
                };
                let view = in_view(&record);
                self.lock_inc().insert(transfer_id, record);
                self.emit(FileEvent::Update(view));
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: true,
                    resume_offset,
                    reason: None,
                });
            }
            Err(SinkError::Rejected(reason)) => {
                debug!(name = %name, "refusing a file offer");
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(reason),
                });
            }
            Err(SinkError::Io(e)) => {
                debug!(name = %name, error = %e, "the receive directory failed");
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(FileReject::IoFailed),
                });
            }
        }
    }

    /// The peer's cancel: the sender stops its tasks, the receiver drops
    /// the part file and the sidecar. No cancel goes back — that would
    /// ping-pong.
    fn on_cancel(&self, id: TransferId) {
        let mut out = self.lock_out();
        if let Some(record) = out.get_mut(&id).filter(|r| !terminal(r.state)) {
            let _ = record.cancelled_tx.send(true);
            record.done_notify.notify_one();
            if let Some(supervisor) = record.supervisor.take() {
                supervisor.abort();
            }
            debug!(
                name = %record.meta.name,
                state = ?TransferState::Failed,
                "outgoing transfer cancelled by the peer"
            );
            record.state = TransferState::Failed;
            record.error = Some(CANCELLED_ERROR.into());
            record.cleanup_temp = None;
            let view = out_view(record);
            drop(out);
            self.emit(FileEvent::Update(view));
            // The peer's cancel just ended the active transfer; the queue
            // moves on (a no-op unless `id` held the send slot).
            self.release_send_slot(id);
            return;
        }
        drop(out);
        let mut inc = self.lock_inc();
        if let Some(record) = inc.get_mut(&id) {
            if !terminal(record.state) {
                if let Some(sink) = record.sink.take() {
                    sink.discard();
                }
                debug!(
                    name = %record.meta.name,
                    state = ?TransferState::Failed,
                    "incoming transfer cancelled by the peer"
                );
                record.state = TransferState::Failed;
                record.error = Some(CANCELLED_ERROR.into());
                let view = in_view(record);
                drop(inc);
                self.emit(FileEvent::Update(view));
            } else if record.state == TransferState::Failed {
                // The disconnect path beat this letter to the mark (the
                // aborted streams' resets raced the cancel here): that
                // path kept the artifacts for a resume, but the peer's
                // explicit cancel is the stronger word — a cancelled
                // transfer leaves nothing behind (Done is published and
                // untouched).
                super::sink::remove_artifact_paths(
                    &record.artifact_paths.0,
                    &record.artifact_paths.1,
                );
            }
        }
    }

    /// Answers the peer's `FileBrowse` with one listing of any absolute
    /// path it named (ruling R-2B-9); an empty path means the browse root.
    fn answer_browse(&self, _request_id: u32, path: &str) {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            return;
        }
        let listing = match peer_path(path, self.cfg.browse_root.clone()) {
            Ok(dir) => list_dir(&dir),
            Err(error) => FileListing {
                path: path.to_string(),
                error,
                truncated: false,
                entries: Vec::new(),
            },
        };
        // The sender never emits a frame the peer would refuse as TooLarge:
        // measure first, trim the tail of `entries` if needed.
        let listing = fit_listing(listing);
        self.send_now(ControlMessage::FileListing(listing));
    }

    /// Answers the peer's `FileMkdir`; the empty error string means success.
    fn answer_mkdir(&self, request_id: u32, path: &str) {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            return;
        }
        let error = match peer_path(path, self.cfg.browse_root.clone()) {
            Err(msg) => msg,
            Ok(dir) => make_dir(&dir)
                .err()
                .map_or(String::new(), |e| e.to_string()),
        };
        self.send_now(ControlMessage::FileOpResult { request_id, error });
    }

    /// Serves the peer's `FilePull`: the named file becomes an ordinary
    /// outgoing transfer (its offer is the success answer), and every
    /// failure — the path rule included — travels back as an `OpResult`.
    /// The path rule is checked here, on the pump; the whole-file hash is
    /// not: `plan_transfer` reads every byte, and one large pull must
    /// never stall this side's other control messages (Task 5 review
    /// SF-3), so the plan runs in its own task and answers either way.
    fn answer_pull(&self, request_id: u32, path: &str) {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            return;
        }
        let file = match peer_path(path, self.cfg.browse_root.clone()) {
            Err(msg) => {
                self.send_now(ControlMessage::FileOpResult {
                    request_id,
                    error: msg,
                });
                return;
            }
            Ok(file) => file,
        };
        let engine = self.weak_engine();
        let peer_has_folder = self.peer.has(FEATURE_FOLDER_TRANSFER);
        // The transfer id is minted here, on the pump: the hash below runs
        // without a strong engine handle, so the engine stays droppable
        // while a large hash runs (Task 6 review Nit-2). The handle is
        // upgraded only once the result needs answering or registering —
        // an engine dropped mid-hash registers nothing, and the puller's
        // own pending timeout is the honest answer to a dead session.
        let id = self.new_transfer_id();
        tokio::spawn(async move {
            let hash_file = file.clone();
            let planned = match tokio::task::spawn_blocking(move || -> io::Result<_> {
                let md = std::fs::symlink_metadata(&hash_file)?;
                if is_symlink_or_reparse(&md) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "拒绝读取符号链接或重解析点",
                    ));
                }
                if md.is_dir() && peer_has_folder {
                    let (guard, _stats) =
                        stage_directory_bundle(&hash_file).map_err(io::Error::from)?;
                    let stream_path = guard.bundle_path().to_path_buf();
                    let meta = plan_transfer(&stream_path, id)?;
                    Ok((meta, stream_path, Some(Arc::new(guard))))
                } else {
                    let meta = plan_transfer(&hash_file, id)?;
                    Ok((meta, hash_file, None))
                }
            })
            .await
            {
                Ok(result) => result,
                Err(e) => Err(std::io::Error::other(e.to_string())),
            };
            let Some(engine) = engine.upgrade() else {
                return;
            };
            let (meta, stream_path, cleanup_temp) = match planned {
                Ok(triple) => triple,
                // Gone, unreadable, a directory (for older peers), symlink, above the cap:
                // the failure is the answer, exactly as the inline path gave it.
                Err(e) => {
                    engine.send_now(ControlMessage::FileOpResult {
                        request_id,
                        error: e.to_string(),
                    });
                    return;
                }
            };
            debug!(name = %meta.name, "serving a pulled file");
            let (paused_tx, paused_rx) = watch::channel(false);
            let (cancelled_tx, cancelled_rx) = watch::channel(false);
            let record = Outbound {
                meta: meta.clone(),
                path: stream_path,
                display_path: file,
                cleanup_temp,
                queue_seq: engine.next_queue_seq(),
                state: TransferState::Waiting,
                error: None,
                done: Arc::new(AtomicU64::new(0)),
                paused_tx,
                cancelled_tx,
                _paused_rx: paused_rx,
                _cancelled_rx: cancelled_rx,
                done_notify: Arc::new(Notify::new()),
                supervisor: None,
            };
            let view = out_view(&record);
            engine.lock_out().insert(id, record);
            engine.emit(FileEvent::Update(view));
            // The answer joins the same outbound queue as an ordinary offer
            // (Task 6 review S-3): while another outbound of this direction
            // is on the wire the pulled offer waits as `Waiting`, so the
            // peer's inbound Busy gate never refuses a pull that was merely
            // racing it.
            if engine.take_send_slot(id, &meta.name) {
                engine.send_queued_offer(id, &meta);
            }
        });
    }

    /// Records `state` on the outbound transfer unless it already ended;
    /// every later finisher (the supervisor's timeout, a racing cancel)
    /// loses to the first. A real transition also frees the outbound send
    /// slot, so the next queued offer goes out.
    fn finish_out(&self, id: TransferId, state: TransferState, error: Option<String>) {
        let mut out = self.lock_out();
        let Some(record) = out.get_mut(&id) else {
            return;
        };
        if terminal(record.state) {
            return;
        }
        debug!(name = %record.meta.name, state = ?state, "outgoing transfer");
        record.state = state;
        record.error = error;
        record.cleanup_temp = None;
        let _ = record.cancelled_tx.send(true);
        record.done_notify.notify_waiters();
        if let Some(supervisor) = record.supervisor.take() {
            supervisor.abort();
        }
        let view = out_view(record);
        drop(out);
        self.emit(FileEvent::Update(view));
        self.release_send_slot(id);
    }

    /// Records `state` on the inbound transfer unless it already ended. The
    /// sink is released either way: the handle closes, the part file and
    /// the sidecar stay on disk (only a cancel or a hash mismatch deletes
    /// them), so the next offer of the same content resumes.
    fn finish_inc(&self, id: TransferId, state: TransferState, error: Option<String>) {
        let mut inc = self.lock_inc();
        let Some(record) = inc.get_mut(&id) else {
            return;
        };
        if terminal(record.state) {
            return;
        }
        debug!(name = %record.meta.name, state = ?state, "incoming transfer");
        record.sink = None;
        record.state = state;
        record.error = error;
        let view = in_view(record);
        drop(inc);
        self.emit(FileEvent::Update(view));
    }
}

/// One accepted outbound transfer's supervisor: opens the offer's streams
/// at the lowest priority, walks each stream's stride with
/// [`send_stream_into`], then waits — bounded — for the receiver's
/// `FileDone`.
struct ReadyJob {
    engine: Weak<FileEngine>,
    transport: Arc<dyn FileTransport>,
    id: TransferId,
    path: PathBuf,
    _cleanup_temp: Option<Arc<TempBundleGuard>>,
    meta: OfferMeta,
    start_offset: u64,
    paused: watch::Receiver<bool>,
    cancelled: watch::Receiver<bool>,
    done: Arc<AtomicU64>,
    finished: Arc<Notify>,
}

impl ReadyJob {
    async fn run(self) {
        let ReadyJob {
            engine,
            transport,
            id,
            path,
            _cleanup_temp,
            meta,
            start_offset,
            paused,
            cancelled,
            done,
            finished,
        } = self;
        let mut tasks: JoinSet<io::Result<()>> = JoinSet::new();
        for index in 0..u64::from(meta.streams) {
            let transport = Arc::clone(&transport);
            let path = path.clone();
            let meta = meta.clone();
            let paused = paused.clone();
            let cancelled = cancelled.clone();
            let done = Arc::clone(&done);
            tasks.spawn(async move {
                let send = transport
                    .open_stream()
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                // Files yield to video: every stream goes out at LOW.
                priority::apply(&send, priority::LOW);
                // The stream sits behind a mutex so the chunk writer below
                // owns everything it touches: a spawned task's future must
                // be Send for every lifetime, and borrowing the task's own
                // locals from the async closure does not generalize.
                let send = Arc::new(AsyncMutex::new(send));
                send.lock().await.write_all(&id).await.map_err(wire_io)?;
                let wire = Arc::clone(&send);
                let counter = Arc::clone(&done);
                send_stream_into(
                    &path,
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
        let mut failure: Option<String> = None;
        while let Some(result) = tasks.join_next().await {
            let error = match result {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => e.to_string(),
                Err(e) => format!("stream task failed: {e}"),
            };
            // A cancelled transfer's failures are its own doing; the cancel
            // already recorded the outcome.
            if *cancelled.borrow() {
                return;
            }
            if failure.is_none() {
                failure = Some(error);
                tasks.abort_all();
            }
        }
        let Some(engine) = engine.upgrade() else {
            return;
        };
        if let Some(error) = failure {
            engine.finish_out(id, TransferState::Failed, Some(error));
            return;
        }
        // Every stream walked its stride: the receiver owes a `FileDone`,
        // bounded by DONE_WAIT — past it the transfer is incomplete.
        let deadline = Instant::now() + DONE_WAIT;
        loop {
            if *cancelled.borrow() {
                return;
            }
            match tokio::time::timeout_at(deadline, finished.notified()).await {
                Err(_) => {
                    engine.finish_out(id, TransferState::Failed, Some("Incomplete".into()));
                    return;
                }
                Ok(()) => {
                    let settled = engine
                        .lock_out()
                        .get(&id)
                        .is_none_or(|record| terminal(record.state));
                    if settled {
                        return;
                    }
                }
            }
        }
    }
}

/// One inbound stream's reader: the transfer id, then chunk frames until
/// the stream ends cleanly, breaks, or the transfer itself ends. Every
/// frame is bounded by `FILE_CHUNK_HEADER_LEN + FILE_CHUNK_MAX_LEN`; a
/// longer frame (or an offset past the offered size) stops the stream.
async fn run_incoming_stream(engine: Weak<FileEngine>, mut recv: RecvStream) {
    let Some(engine) = engine.upgrade() else {
        return;
    };
    let mut id_buf = [0u8; 16];
    if !matches!(
        tokio::time::timeout(INBOUND_CHUNK_READ_TIMEOUT, recv.read_exact(&mut id_buf)).await,
        Ok(Ok(()))
    ) {
        let _ = recv.stop(0u32.into());
        return; // the stream died or stalled before it could say whose it was
    }
    let id = id_buf;
    // An id the engine never accepted (late, unknown, stale) or extra streams
    // beyond the offer's declared `streams_expected` own nothing: stop immediately.
    let attached = {
        let mut inc = engine.lock_inc();
        match inc.get_mut(&id) {
            Some(record)
                if !terminal(record.state)
                    && record.sink.is_some()
                    && record.streams_attached < record.streams_expected =>
            {
                record.streams_attached = record.streams_attached.saturating_add(1);
                true
            }
            _ => false,
        }
    };
    if !attached {
        let _ = recv.stop(0u32.into());
        return;
    }
    let mut header = [0u8; FILE_CHUNK_HEADER_LEN];
    let mut data = vec![0u8; FILE_CHUNK_MAX_LEN as usize];
    loop {
        // Read one frame; no lock is held across the awaits.
        let clean_end =
            match tokio::time::timeout(INBOUND_CHUNK_READ_TIMEOUT, recv.read_exact(&mut header))
                .await
            {
                Ok(Ok(())) => false,
                Ok(Err(ReadExactError::FinishedEarly(_))) => true,
                Ok(Err(_)) | Err(_) => {
                    // A disconnect, timeout, or reset mid-stream: incomplete, sidecar
                    // kept — reconnecting is the resume path, not an error to
                    // clean up after.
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
                // Above the cap the peer's frame is hostile input: stop the
                // stream and fail the transfer.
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
            continue;
        }
        if !matches!(
            tokio::time::timeout(
                INBOUND_CHUNK_READ_TIMEOUT,
                recv.read_exact(&mut data[..len as usize]),
            )
            .await,
            Ok(Ok(()))
        ) {
            let _ = recv.stop(0u32.into());
            engine.send_now(ControlMessage::FileError {
                transfer_id: id,
                reason: FileReject::Incomplete,
            });
            engine.finish_inc(id, TransferState::Failed, Some("Incomplete".into()));
            return;
        }
        // Write under the map's lock: the sink is the one mutable thing,
        // and no await happens while it is held.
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
                    let complete = record.sink.as_ref().is_some_and(Sink::complete);
                    drop(inc);
                    engine.emit(FileEvent::Update(view));
                    complete
                }
                Err(SinkError::Rejected(reason)) => {
                    // The offset or the length is peer input beyond the
                    // offered size, checked before any seek: stop the
                    // stream, fail the transfer, keep the sidecar.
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
        if finalize_now {
            finalize_incoming(Arc::clone(&engine), id).await;
            return;
        }
    }
    // The stream ended cleanly: count it; when the offer's last stream is
    // in, the file is complete or it never will be.
    let counted = {
        let mut inc = engine.lock_inc();
        let Some(record) = inc.get_mut(&id) else {
            return;
        };
        if terminal(record.state) || record.sink.is_none() {
            return;
        }
        record.streams_finished = record.streams_finished.saturating_add(1);
        record.streams_finished >= record.streams_expected
    };
    if !counted {
        return;
    }
    let complete = engine
        .lock_inc()
        .get(&id)
        .and_then(|record| record.sink.as_ref())
        .is_some_and(|sink| sink.complete());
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

/// Takes the sink out of the record, verifies the whole part file against
/// the offer's hash and publishes it; `FileDone` goes out only on success.
/// The hash is verified before the publish, and the publish itself is the
/// sink's never-clobbering link — the engine re-implements neither. The
/// verify reads every byte, so it runs on the blocking pool: a 16 GiB
/// check must never sit on a runtime worker thread (Task 5 review N-3).
async fn finalize_incoming(engine: Arc<FileEngine>, id: TransferId) {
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
    let outcome = match tokio::task::spawn_blocking(move || {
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
        // The blocking task itself failed to run (runtime shutting down):
        // an honest io error, same shape as a disk failure.
        Err(e) => Err(SinkError::Io(std::io::Error::other(e.to_string()))),
    };
    match outcome {
        Ok(final_path) => {
            // Re-check terminal state: a cancel racing finalize must not be
            // revived back into `Done`, and the published file/folder is cleaned up.
            let mut inc = engine.lock_inc();
            if let Some(record) = inc.get_mut(&id) {
                if terminal(record.state) {
                    drop(inc);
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
                super::sink::remove_artifact_paths(&part, &sidecar);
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

/// Ruling R-2B-9 in one place: a peer holding the CONTROL grant may name
/// any absolute path on this machine, but never a relative one and never
/// one with a `..` component. An empty path means the configured browse
/// root (the peer's home). The check runs on the raw string before
/// anything touches the file system, and the refusal travels back to the
/// peer as the answering operation's error message.
fn peer_path(path: &str, browse_root: PathBuf) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Ok(browse_root);
    }
    let candidate = Path::new(path);
    if !candidate.is_absolute() {
        return Err(PATH_REFUSAL.to_string());
    }
    if candidate
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(PATH_REFUSAL.to_string());
    }
    Ok(candidate.to_path_buf())
}

/// Measures the encoded listing and trims the tail of `entries` until the
/// control frame fits `CONTROL_MAX_LEN`, marking `truncated` — the sender
/// never emits a frame the peer would refuse as TooLarge.
fn fit_listing(mut listing: FileListing) -> FileListing {
    loop {
        let fits = match encode_control(&ControlMessage::FileListing(listing.clone())) {
            // The 4-byte length prefix rides on top of the body the peer
            // checks against CONTROL_MAX_LEN.
            Ok(frame) => frame.len() - 4 <= CONTROL_MAX_LEN,
            Err(_) => false,
        };
        if fits {
            return listing;
        }
        let Some(popped) = listing.entries.pop() else {
            return listing;
        };
        listing.truncated = true;
        debug!(name = %popped.name, "listing trimmed to fit the control frame");
    }
}

fn out_view(record: &Outbound) -> TransferView {
    TransferView {
        id: record.meta.id,
        name: record.meta.name.clone(),
        dir: Direction::Send,
        size: record.meta.size,
        done: record.done.load(Ordering::Relaxed),
        state: record.state,
        error: record.error.clone(),
        local_path: Some(record.display_path.to_string_lossy().into_owned()),
        queue_seq: record.queue_seq,
    }
}

fn in_view(record: &Inbound) -> TransferView {
    TransferView {
        id: record.meta.id,
        name: record.meta.name.clone(),
        dir: Direction::Recv,
        size: record.meta.size,
        done: record.done,
        state: record.state,
        error: record.error.clone(),
        local_path: record.local_path.clone(),
        queue_seq: record.queue_seq,
    }
}

fn terminal(state: TransferState) -> bool {
    matches!(state, TransferState::Done | TransferState::Failed)
}

/// Maps a wire write failure onto the io error the stride walk returns.
fn wire_io(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
