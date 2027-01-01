//! The file transfer engine: the state machine that joins the wire to the
//! local halves —one offer over the control stream, one answer, the file's
//! bytes over four `File` streams at the lowest priority, the SHA-256
//! verified when the last chunk lands, and the completion message back.
//!
//! The engine does not pick a session: [`FileTransport`] is implemented
//! once per session type, and the caller feeds every control message and
//! every inbound stream in through [`FileEngine::on_control`] and
//! [`FileEngine::on_stream`] (the application pumps). The feature gate
//! lives here: a peer that never announced [`FEATURE_FILE_TRANSFER`] is an
//! older build, so nothing file-shaped is sent to it or answered for it.
//! Peer-named paths follow ruling R-2B-9 in one place —any absolute path,
//! never a relative one, never a `..` component. Logging records the
//! user-visible name and the transfer state only, never a local path.
//!
//! Nothing here blocks the video path: every inbound stream gets its own
//! reader task (the uni dispatcher's spawned-reader shape), the outbound
//! streams run at [`priority::LOW`], and the events channel is written
//! with `try_send` only —a full channel drops the update, never the
//! caller.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use iroh::endpoint::{RecvStream, SendStream};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::clock::monotonic_ns;
use crate::protocol::{
    CONTROL_MAX_LEN, ControlMessage, FEATURE_FILE_TRANSFER, FEATURE_FOLDER_TRANSFER,
    FEATURE_ULTRA_FILE_TRANSFER, FILE_CHUNK_LEN, FILE_STREAMS, FileListing, FileReject,
    PeerFeatures, StreamKind, TransferId, encode_control,
};
use crate::transport::controlled::{ControlledSession, SessionError};
use crate::transport::controller::ControllerSession;

use super::archive::{
    TempBundleGuard, bundle_file_name_for_name, is_folder_bundle_name, is_symlink_or_reparse,
    stage_directory_bundle,
};
use super::browse::{list_dir, make_dir};
use super::fast_hash::{
    MAX_PENDING_SEGMENT_HASHES, plan_ultra_transfer, ultra_fast_threshold, ultra_segment_bytes,
};
use super::sink::{OfferMeta, Sink, SinkError};
use super::source::plan_transfer;
use super::tree_sync::{TreeInboundState, TreeOutboundState, scan_tree_manifest};
use super::worker::{ReadyJob, run_incoming_stream, schedule_ready_segment_verifications};

/// How long the sender waits for the receiver's `FileDone` after its own
/// streams have finished before the transfer is declared incomplete.
pub(crate) const DONE_WAIT: Duration = Duration::from_secs(30);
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
pub(crate) const CANCELLED_ERROR: &str = "Cancelled";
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
/// one —the trait candidate sits one autoderef step earlier. See the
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
        // this impl would resolve back to this very method —unbounded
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
/// `Debug` is hand-written so the local path never lands in a log —the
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
    pub is_folder: bool,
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
            .field("is_folder", &self.is_folder)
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
    /// without it —`FileEngine::new` answers [`FileError::GrantDenied`] —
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
pub(crate) struct Outbound {
    pub meta: OfferMeta,
    pull_request_id: Option<u32>,
    pub is_folder: bool,
    pub ultra_fast: bool,
    pub segment_bytes: u64,
    pub tree: Option<Arc<TreeOutboundState>>,
    pub path: PathBuf,
    pub display_path: PathBuf,
    pub cleanup_temp: Option<Arc<TempBundleGuard>>,
    pub queue_seq: u64,
    pub state: TransferState,
    pub error: Option<String>,
    pub done: Arc<AtomicU64>,
    pub paused_tx: watch::Sender<bool>,
    pub cancelled_tx: watch::Sender<bool>,
    #[allow(dead_code)]
    pub _paused_rx: watch::Receiver<bool>,
    #[allow(dead_code)]
    pub _cancelled_rx: watch::Receiver<bool>,
    pub done_notify: Arc<Notify>,
    pub supervisor: Option<JoinHandle<()>>,
}

/// One inbound transfer: an accepted offer writing into its sink or tree sync.
pub(crate) struct Inbound {
    pub meta: OfferMeta,
    pub is_folder: bool,
    pub queue_seq: u64,
    pub sink: Option<Sink>,
    pub tree: Option<Arc<TreeInboundState>>,
    pub state: TransferState,
    pub error: Option<String>,
    pub local_path: Option<String>,
    pub done: u64,
    pub streams_expected: u8,
    pub streams_attached: u8,
    pub streams_finished: u8,
    pub finalizing: bool,
    pub artifact_paths: (PathBuf, PathBuf),
    pub paused_tx: watch::Sender<bool>,
    #[allow(dead_code)]
    pub _paused_rx: watch::Receiver<bool>,
    pub pending_segments: HashMap<u32, [u8; 32]>,
    pub verifying_segments: HashSet<u32>,
    pub verify_notify: Arc<Notify>,
}

/// The result is held separately from FileEvent: the bounded UI channel
/// can drop updates and snapshots may still include older, same-name rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullResponse {
    Pending,
    Queued,
    Offered(TransferId),
    Failed,
}

/// Session-local handle to a pull. The original path never goes in a log.
pub struct PullRequest {
    id: u32,
    path: String,
    names: [String; 2],
    response: watch::Sender<PullResponse>,
}

impl PullRequest {
    pub fn remote_path(&self) -> &str {
        &self.path
    }

    pub fn response(&self) -> PullResponse {
        *self.response.borrow()
    }

    fn matches(&self, name: &str) -> bool {
        self.names.iter().any(|n| n.eq_ignore_ascii_case(name))
    }
}

enum PendingKind {
    Browse,
    Mkdir,
    Pull(Arc<PullRequest>),
}

impl PendingKind {
    fn fail(self) {
        if let Self::Pull(pull) = self {
            pull.response.send_replace(PullResponse::Failed);
        }
    }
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

/// Optional factory entering a thread-scoped I/O impersonation guard (e.g.
/// Windows `ConsoleUserImpersonationGuard` in `SYSTEM` service mode) around
/// every filesystem browse, mkdir, pull, offer, and receive operation.
pub type FileIoGuardFactory = Arc<dyn Fn() -> Result<Box<dyn std::any::Any>, String> + Send + Sync>;

/// Only the factory can cross a thread boundary. Acquire the non-Send guard
/// on the thread that resolves the path and return only the opened handle.
#[derive(Clone, Default)]
pub(crate) struct FileIo(Option<FileIoGuardFactory>);

impl std::fmt::Debug for FileIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileIo")
            .field("guarded", &self.0.is_some())
            .finish()
    }
}

impl FileIo {
    pub(super) fn enter(&self) -> io::Result<Option<Box<dyn std::any::Any>>> {
        self.0
            .as_ref()
            .map(|factory| factory())
            .transpose()
            .map_err(io::Error::other)
    }

    pub(super) async fn open_read(&self, path: &Path) -> io::Result<tokio::fs::File> {
        let path = path.to_owned();
        let io = self.clone();
        let file = tokio::task::spawn_blocking(move || {
            let _guard = io.enter()?;
            std::fs::File::open(path)
        })
        .await
        .map_err(io::Error::other)??;
        Ok(tokio::fs::File::from_std(file))
    }
}

/// The engine: one per session side, built by the application once the
/// session is up. All bookkeeping sits behind plain `Mutex`es that are
/// never held across an await.
pub struct FileEngine {
    pub(crate) transport: Arc<dyn FileTransport>,
    pub(crate) peer: PeerFeatures,
    pub(crate) cfg: FileEngineConfig,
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
    /// —a pushed offer, a pulled offer joining the outbound queue, or an
    /// accepted inbound offer. The snapshot sorts by it, so the window's
    /// waiting rows line up in the order the user queued them.
    next_queue_seq: AtomicU64,
    ultra_threshold_override: AtomicU64,
    ultra_segment_override: AtomicU64,
    inbound_timeout_ms: AtomicU64,
    self_weak: OnceLock<Weak<FileEngine>>,
    io_guard: OnceLock<FileIoGuardFactory>,
}

impl FileEngine {
    /// Builds the engine. R-2B-4's grant gate lives here: a config without
    /// the CONTROL grant refuses construction, so no wiring —today's or a
    /// future one —can start an engine for a lesser session.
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
            ultra_threshold_override: AtomicU64::new(u64::MAX),
            ultra_segment_override: AtomicU64::new(0),
            inbound_timeout_ms: AtomicU64::new(INBOUND_CHUNK_READ_TIMEOUT.as_millis() as u64),
            self_weak: OnceLock::new(),
            io_guard: OnceLock::new(),
        });
        let _ = engine.self_weak.set(Arc::downgrade(&engine));
        Ok(engine)
    }

    /// Attaches an optional thread-scoped I/O guard factory (used by Windows
    /// `SYSTEM` service mode so every browse/mkdir/pull/open runs under the
    /// logged-in console user's NTFS impersonation token).
    pub fn set_io_guard(&self, guard: FileIoGuardFactory) {
        let _ = self.io_guard.set(guard);
    }

    pub(super) fn enter_io_guard(&self) -> Result<Option<Box<dyn std::any::Any>>, String> {
        match self.io_guard.get() {
            Some(factory) => factory().map(Some),
            None => Ok(None),
        }
    }

    pub(super) fn file_io(&self) -> FileIo {
        FileIo(self.io_guard.get().cloned())
    }

    /// Returns the peer's negotiated feature flags captured by this engine.
    pub fn peer_features(&self) -> PeerFeatures {
        self.peer
    }

    /// Overrides the single-file `FileUltraOffer` byte threshold on this engine
    /// instance (parallel-test safe helper).
    pub fn set_ultra_fast_threshold_for_test(&self, bytes: u64) {
        self.ultra_threshold_override
            .store(bytes, Ordering::Relaxed);
    }

    /// Overrides the segment verification stride on this engine instance
    /// (parallel-test safe helper).
    pub fn set_ultra_segment_bytes_for_test(&self, bytes: u64) {
        self.ultra_segment_override
            .store(bytes.max(1), Ordering::Relaxed);
    }

    /// Overrides the inbound chunk read timeout on this engine instance
    /// (parallel-test safe helper for testing pause-aware timeout suspension).
    pub fn set_inbound_read_timeout_for_test(&self, timeout: Duration) {
        self.inbound_timeout_ms
            .store(timeout.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    fn effective_ultra_threshold(&self) -> u64 {
        let ov = self.ultra_threshold_override.load(Ordering::Relaxed);
        if ov == u64::MAX {
            ultra_fast_threshold()
        } else {
            ov
        }
    }

    fn effective_segment_bytes(&self) -> u64 {
        let ov = self.ultra_segment_override.load(Ordering::Relaxed);
        if ov == 0 { ultra_segment_bytes() } else { ov }
    }

    pub(crate) fn inbound_timeout(&self) -> Duration {
        Duration::from_millis(self.inbound_timeout_ms.load(Ordering::Relaxed).max(1))
    }

    /// Offers one local file: hash it, register the transfer, send the
    /// `FileOffer`. The feature gate comes first —a peer that never
    /// announced the bit gets nothing, not even a read of the file. One
    /// outbound offer is on the wire at a time: when another transfer of
    /// this direction is still moving, the offer waits in the queue and
    /// goes out as the ones before it end (the waiting record shows as
    /// `Waiting` in the transfer list).
    pub async fn offer(&self, path: PathBuf) -> Result<TransferId, FileError> {
        self.offer_file_as(self.new_transfer_id(), path).await
    }

    /// Allocate the real transfer id before starting any blocking filesystem
    /// work. A host can now register a cancellable preparation row first.
    pub fn prepare_send(
        self: &Arc<Self>,
        path: PathBuf,
        is_dir: bool,
    ) -> (
        TransferId,
        impl Future<Output = Result<TransferId, FileError>> + Send + use<>,
    ) {
        let id = self.new_transfer_id();
        let engine = Arc::clone(self);
        (id, async move {
            if is_dir {
                engine.offer_directory_as(id, path).await
            } else {
                engine.offer_file_as(id, path).await
            }
        })
    }

    async fn offer_file_as(&self, id: TransferId, path: PathBuf) -> Result<TransferId, FileError> {
        if !self.peer.has(FEATURE_FILE_TRANSFER) {
            debug!("offer refused: the peer has not announced the file-transfer feature");
            return Err(FileError::FeatureOff);
        }
        let peer_ultra = self.peer.has(FEATURE_ULTRA_FILE_TRANSFER);
        let threshold = self.effective_ultra_threshold();
        let seg_bytes = self.effective_segment_bytes();
        let hash_path = path.clone();
        let file_io = self.file_io();
        let (meta, ultra_fast) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let _guard = file_io.enter()?;
            let md = std::fs::metadata(&hash_path)?;
            if !md.is_dir() && peer_ultra && md.len() >= threshold {
                Ok((plan_ultra_transfer(&hash_path, id)?, true))
            } else {
                Ok((plan_transfer(&hash_path, id)?, false))
            }
        })
        .await
        .map_err(|e| FileError::Io(std::io::Error::other(e.to_string())))?
        .map_err(FileError::Io)?;
        debug!(name = %meta.name, ultra_fast, "offering a file");
        self.enqueue_outbound_offer(
            id,
            meta,
            path.clone(),
            path,
            None,
            false,
            ultra_fast,
            seg_bytes,
            None,
        )
        .await
    }

    /// Recursively packs `dir_path` into a staged `YQDIR01` `.yqdir` bundle
    /// (skipping symlinks/reparse points, enforcing `<= 10,000` entries and
    /// `<= 16 GiB`) and offers it over the file streams; the staged `.yqdir`
    /// is automatically deleted once the transfer finishes, fails, or cancels.
    pub async fn offer_directory(&self, dir_path: PathBuf) -> Result<TransferId, FileError> {
        self.offer_directory_as(self.new_transfer_id(), dir_path)
            .await
    }

    async fn offer_directory_as(
        &self,
        id: TransferId,
        dir_path: PathBuf,
    ) -> Result<TransferId, FileError> {
        if !self.peer.has(FEATURE_FILE_TRANSFER)
            || (!self.peer.has(FEATURE_FOLDER_TRANSFER)
                && !self.peer.has(FEATURE_ULTRA_FILE_TRANSFER))
        {
            debug!("directory offer refused: peer lacks file or folder transfer feature");
            return Err(FileError::FeatureOff);
        }
        let seg_bytes = self.effective_segment_bytes();
        if self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            let scan_dir = dir_path.clone();
            let file_io = self.file_io();
            let scan = tokio::task::spawn_blocking(move || {
                let _guard = file_io.enter()?;
                scan_tree_manifest(&scan_dir).map_err(io::Error::from)
            })
            .await
            .map_err(|e| FileError::Io(io::Error::other(e.to_string())))?
            .map_err(FileError::Io)?;
            let meta = OfferMeta {
                id,
                name: scan.root_name.clone(),
                size: scan.total_bytes,
                sha256: [0u8; 32],
                chunk_len: FILE_CHUNK_LEN,
                streams: FILE_STREAMS,
            };
            let tree = Arc::new(TreeOutboundState::new(dir_path.clone(), scan, seg_bytes));
            return self
                .enqueue_outbound_offer(
                    id,
                    meta,
                    dir_path.clone(),
                    dir_path,
                    None,
                    true,
                    false,
                    seg_bytes,
                    Some(tree),
                )
                .await;
        }
        let pack_dir = dir_path.clone();
        let file_io = self.file_io();
        let (guard, meta) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let _io_guard = file_io.enter()?;
            let (guard, _stats) = stage_directory_bundle(&pack_dir).map_err(io::Error::from)?;
            let meta = plan_transfer(guard.bundle_path(), id)?;
            Ok((guard.with_cleanup_io(file_io), meta))
        })
        .await
        .map_err(|e| FileError::Io(io::Error::other(e.to_string())))?
        .map_err(FileError::Io)?;
        let stream_path = guard.bundle_path().to_path_buf();
        self.enqueue_outbound_offer(
            id,
            meta,
            stream_path,
            dir_path,
            Some(Arc::new(guard)),
            true,
            false,
            seg_bytes,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue_outbound_offer(
        &self,
        id: TransferId,
        meta: OfferMeta,
        stream_path: PathBuf,
        display_path: PathBuf,
        cleanup_temp: Option<Arc<TempBundleGuard>>,
        is_folder: bool,
        ultra_fast: bool,
        segment_bytes: u64,
        tree: Option<Arc<TreeOutboundState>>,
    ) -> Result<TransferId, FileError> {
        let (paused_tx, paused_rx) = watch::channel(false);
        let (cancelled_tx, cancelled_rx) = watch::channel(false);
        let msg = build_offer_message(&meta, ultra_fast, tree.as_deref());
        let view = {
            let mut out = self.lock_out();
            let record = Outbound {
                meta: meta.clone(),
                pull_request_id: None,
                is_folder,
                ultra_fast,
                segment_bytes,
                tree,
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
        self.send_pull(self.prepare_pull(remote_path)).await
    }

    /// Reserve the handle before dispatch so even an immediate answer or
    /// disconnect can be reconciled by the caller.
    pub fn prepare_pull(&self, path: String) -> Arc<PullRequest> {
        let base = path
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let names = [base.to_owned(), bundle_file_name_for_name(base)];
        Arc::new(PullRequest {
            id: self.next_request_id(),
            path,
            names,
            response: watch::channel(PullResponse::Pending).0,
        })
    }

    pub async fn send_pull(&self, pull: Arc<PullRequest>) -> Result<(), FileError> {
        self.request(pull.path.clone(), PendingKind::Pull(pull))
            .await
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
            kind.fail();
            return Err(FileError::FeatureOff);
        }
        let request_id = match &kind {
            PendingKind::Pull(pull) => pull.id,
            _ => self.next_request_id(),
        };
        let msg = match &kind {
            PendingKind::Browse => ControlMessage::FileBrowse { request_id, path },
            PendingKind::Mkdir => ControlMessage::FileMkdir { request_id, path },
            PendingKind::Pull(_) => ControlMessage::FilePull { request_id, path },
        };
        // Register pending BEFORE sending so a fast loopback/LAN reply can
        // never arrive and be dropped before the pending entry exists.
        self.register_pending(request_id, kind).await;
        if self.transport.send_control(msg).await.is_err() {
            if let Some(kind) = self.lock_pending().remove(&request_id) {
                kind.fail();
            }
            return Err(FileError::Closed);
        }
        Ok(())
    }

    /// The application pump: every control message the subscription hands
    /// over goes through here.
    pub fn on_control(&self, msg: &ControlMessage) {
        // Offers have no request id on the wire. Match only a currently
        // outstanding request, never an older row from the transfer list.
        let reply = match msg {
            ControlMessage::FileOffer {
                transfer_id, name, ..
            }
            | ControlMessage::FileUltraOffer {
                transfer_id, name, ..
            }
            | ControlMessage::FileTreeOffer {
                transfer_id,
                root_name: name,
                ..
            } => self.take_pull(name).map(|pull| (pull, *transfer_id)),
            _ => None,
        };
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
                self.clear_one_browse();
            }
            ControlMessage::FileOpResult { request_id, error } => {
                let mut pending = self.lock_pending();
                if error.is_empty()
                    && let Some(PendingKind::Pull(pull)) = pending.get(request_id)
                {
                    // Queue acknowledgement, not the final offer. Do not
                    // consume an unrelated mkdir/clipboard completion.
                    pull.response.send_replace(PullResponse::Queued);
                    return;
                }
                let Some(kind) = pending.remove(request_id) else {
                    return;
                };
                drop(pending);
                kind.fail();
                self.emit(FileEvent::OpResult {
                    request_id: *request_id,
                    error: error.clone(),
                });
            }
            ControlMessage::FileSetPaused {
                transfer_id,
                paused,
            } => self.on_peer_set_paused(*transfer_id, *paused),
            ControlMessage::FileUltraOffer {
                transfer_id,
                name,
                size,
                fast_id,
                chunk_len,
                streams,
            } => self.on_ultra_offer(
                *transfer_id,
                name.clone(),
                *size,
                *fast_id,
                *chunk_len,
                *streams,
            ),
            ControlMessage::FileSegmentVerify {
                transfer_id,
                segment_index,
                sha256,
            } => self.on_segment_verify(*transfer_id, *segment_index, *sha256),
            ControlMessage::FileTreeOffer {
                transfer_id,
                root_name,
                total_entries,
                total_bytes,
            } => self.on_tree_offer(
                *transfer_id,
                root_name.clone(),
                *total_entries,
                *total_bytes,
            ),
            ControlMessage::FileTreeNeedBatch {
                transfer_id,
                items,
                eof,
            } => self.on_tree_need_batch(*transfer_id, items, *eof),
            _ => {}
        }
        if let Some((pull, id)) = reply {
            let response = if self.lock_inc().contains_key(&id) {
                PullResponse::Offered(id)
            } else {
                PullResponse::Failed
            };
            pull.response.send_replace(response);
        }
    }

    /// The application pump: every inbound `File` stream the hook hands
    /// over goes through here. One reader task per stream, in the uni
    /// dispatcher's spawned-reader shape —a slow disk write never blocks
    /// the dispatcher loop, so it never blocks the video path.
    pub fn on_stream(&self, recv: RecvStream) {
        // Defense in depth: the hooks already stop a silent peer's file
        // streams, but an engine fed by a hook that does not still
        // refuses to read one —dropping the RecvStream resets it.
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
                if let Some(request_id) = record.pull_request_id {
                    // The peer cannot match FileCancel before the offer.
                    // Already-offered requests ignore this extra result.
                    self.send_now(ControlMessage::FileOpResult {
                        request_id,
                        error: CANCELLED_ERROR.into(),
                    });
                }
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
                    self.discard_incoming(record);
                    record.verify_notify.notify_waiters();
                    record.state = TransferState::Failed;
                    record.error = Some(CANCELLED_ERROR.into());
                    self.emit(FileEvent::Update(in_view(record)));
                } else if record.state == TransferState::Failed {
                    self.discard_incoming(record);
                }
            }
        }
        if found {
            self.send_now(ControlMessage::FileCancel { transfer_id: id });
        }
    }

    fn discard_incoming(&self, record: &mut Inbound) {
        let sink = record.sink.take();
        // A locked desktop can prevent cleanup. Close the handles and leave
        // the artifacts for a future retry rather than delete as the service.
        let Ok(_guard) = self.enter_io_guard() else {
            return;
        };
        if let Some(sink) = sink {
            sink.discard();
        } else if let Some(tree) = record.tree.take() {
            tree.cleanup_on_cancel();
        } else if record.state == TransferState::Failed {
            super::sink::remove_artifact_paths(&record.artifact_paths.0, &record.artifact_paths.1);
        }
    }

    /// Pauses or resumes one transfer (`None` = every active transfer). When
    /// `peer.has(FEATURE_ULTRA_FILE_TRANSFER)`, supports both outbound and
    /// inbound transfers and sends `FileSetPaused` to the peer.
    pub fn set_paused(&self, id: Option<TransferId>, paused: bool) {
        let peer_ultra = self.peer.has(FEATURE_ULTRA_FILE_TRANSFER);
        let notify_peer = self.apply_pause_local(id, paused, peer_ultra);
        if peer_ultra {
            for tid in notify_peer {
                self.send_now(ControlMessage::FileSetPaused {
                    transfer_id: tid,
                    paused,
                });
            }
        }
    }

    fn on_peer_set_paused(&self, id: TransferId, paused: bool) {
        if self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            let _ = self.apply_pause_local(Some(id), paused, true);
        }
    }

    fn apply_pause_local(
        &self,
        id: Option<TransferId>,
        paused: bool,
        include_inbound: bool,
    ) -> Vec<TransferId> {
        let mut flipped = Vec::new();
        let out_ids: Vec<TransferId> = match id {
            Some(tid) => vec![tid],
            None => self
                .lock_out()
                .values()
                .filter(|r| !terminal(r.state))
                .map(|r| r.meta.id)
                .collect(),
        };
        for tid in out_ids {
            let mut out = self.lock_out();
            let Some(record) = out.get_mut(&tid).filter(|r| !terminal(r.state)) else {
                continue;
            };
            let _ = record.paused_tx.send(paused);
            if let Some(state) = next_pause_state(paused, record.state) {
                record.state = state;
                let view = out_view(record);
                drop(out);
                self.emit(FileEvent::Update(view));
                flipped.push(tid);
            }
        }
        if include_inbound {
            let inc_ids: Vec<TransferId> = match id {
                Some(tid) => vec![tid],
                None => self
                    .lock_inc()
                    .values()
                    .filter(|r| !terminal(r.state))
                    .map(|r| r.meta.id)
                    .collect(),
            };
            for tid in inc_ids {
                let mut inc = self.lock_inc();
                let Some(record) = inc.get_mut(&tid).filter(|r| !terminal(r.state)) else {
                    continue;
                };
                let _ = record.paused_tx.send(paused);
                if let Some(state) = next_pause_state(paused, record.state) {
                    record.state = state;
                    let view = in_view(record);
                    drop(inc);
                    self.emit(FileEvent::Update(view));
                    flipped.push(tid);
                }
            }
        }
        flipped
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

    pub(crate) fn lock_out(&self) -> MutexGuard<'_, HashMap<TransferId, Outbound>> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn lock_inc(&self) -> MutexGuard<'_, HashMap<TransferId, Inbound>> {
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
                    let msg = build_offer_message(
                        &record.meta,
                        record.ultra_fast,
                        record.tree.as_deref(),
                    );
                    break Some((candidate, record.meta.name.clone(), msg));
                }
                _ => continue,
            }
        };
        if let Some((next_id, name, msg)) = next {
            queue.active = Some(next_id);
            drop(queue);
            debug!(name = %name, "sending the next queued offer");
            self.send_queued_offer(next_id, name, msg);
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
    /// engine, drawn when a record joins the transfer list —pushed offers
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
    /// so a full channel drops the event and logs it —it never blocks,
    /// and the UI re-syncs from `snapshot`.
    pub(crate) fn emit(&self, event: FileEvent) {
        if let Err(e) = self.events.try_send(event) {
            debug!(error = %e, "the events channel is full; the event is dropped");
        }
    }

    /// Sends one control message from a sync context; a failure means the
    /// session is gone, which the transfer states already express.
    pub(crate) fn send_now(&self, msg: ControlMessage) {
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
    fn send_queued_offer(&self, id: TransferId, name: String, msg: ControlMessage) {
        let transport = Arc::clone(&self.transport);
        let engine = self.weak_engine();
        tokio::spawn(async move {
            if let Err(error) = transport.send_control(msg).await {
                debug!(name = %name, error = %error, "sending a queued offer failed");
                if let Some(engine) = engine.upgrade() {
                    engine.finish_out(id, TransferState::Failed, Some(OFFER_NOT_SENT.into()));
                }
            }
        });
    }

    /// Arms one outgoing request's pending entry: after [`PENDING_TIMEOUT`]
    /// an entry still present expires with the brief's unanswered message.
    async fn register_pending(&self, request_id: u32, kind: PendingKind) {
        // A FileOpResult has the exact request id. FileOffer and its folder
        // variants carry only a name. Serialize just the overlapping names,
        // including the legacy folder bundle alias, until the first reply.
        loop {
            let mut wait = {
                let mut pending = self.lock_pending();
                let conflict = match &kind {
                    PendingKind::Pull(new) => pending.values().find_map(|other| match other {
                        PendingKind::Pull(old)
                            if new.names.iter().any(|name| old.matches(name)) =>
                        {
                            Some(old.response.subscribe())
                        }
                        _ => None,
                    }),
                    _ => None,
                };
                let Some(wait) = conflict else {
                    pending.insert(request_id, kind);
                    break;
                };
                wait
            };
            let _ = wait.changed().await;
        }
        let engine = self.weak_engine();
        tokio::spawn(async move {
            let mut queue_grace = true;
            loop {
                tokio::time::sleep(PENDING_TIMEOUT).await;
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                let mut pending = engine.lock_pending();
                if let Some(PendingKind::Pull(pull)) = pending.get(&request_id) {
                    // New peers acknowledge admission. Older peers only send
                    // an offer after the active transfer releases the slot.
                    // Neither queue wait counts as an unanswered request.
                    if engine.lock_inc().values().any(|r| !terminal(r.state)) {
                        queue_grace = true;
                        continue;
                    }
                    if queue_grace && pull.response() == PullResponse::Queued {
                        // Bound a lost offer even after a positive ack.
                        queue_grace = false;
                        continue;
                    }
                }
                if let Some(kind) = pending.remove(&request_id) {
                    kind.fail();
                    engine.emit(FileEvent::OpResult {
                        request_id,
                        error: PEER_UNANSWERED.into(),
                    });
                }
                return;
            }
        });
    }

    fn take_pull(&self, name: &str) -> Option<Arc<PullRequest>> {
        let mut pending = self.lock_pending();
        let request_id = pending.iter().find_map(|(id, kind)| match kind {
            PendingKind::Pull(pull) if pull.matches(name) => Some(*id),
            _ => None,
        })?;
        match pending.remove(&request_id) {
            Some(PendingKind::Pull(pull)) => Some(pull),
            _ => None,
        }
    }

    /// The listing reply carries no request id, so correlate by order.
    fn clear_one_browse(&self) {
        let mut pending = self.lock_pending();
        let oldest = pending
            .iter()
            .filter(|(_, k)| matches!(k, PendingKind::Browse))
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
        // `wait_while_paused` holds the first chunk —so it shows `Paused`,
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
            file_io: self.file_io(),
            transport: Arc::clone(&self.transport),
            id,
            path: record.path.clone(),
            _cleanup_temp: record.cleanup_temp.clone(),
            meta: record.meta.clone(),
            ultra_fast: record.ultra_fast,
            segment_bytes: record.segment_bytes,
            tree: record.tree.clone(),
            start_offset,
            paused: record.paused_tx.subscribe(),
            cancelled: record.cancelled_tx.subscribe(),
            done: Arc::clone(&record.done),
            finished: Arc::clone(&record.done_notify),
        };
        let view = out_view(record);
        drop(out);
        if paused_now && self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            self.send_now(ControlMessage::FileSetPaused {
                transfer_id: id,
                paused: true,
            });
        }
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
        let _io_guard = match self.enter_io_guard() {
            Ok(g) => g,
            Err(_) => {
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(FileReject::IoFailed),
                });
                return;
            }
        };
        match Sink::open(&self.cfg.receive_dir, &meta) {
            Ok(sink) => {
                let resume_offset = sink.resume_offset();
                let bytes_done = sink.bytes_done();
                let artifact_paths = sink.artifact_paths();
                let (paused_tx, paused_rx) = watch::channel(false);
                let is_folder =
                    self.peer.has(FEATURE_FOLDER_TRANSFER) && is_folder_bundle_name(&name);
                let record = Inbound {
                    meta,
                    is_folder,
                    queue_seq: self.next_queue_seq(),
                    sink: Some(sink),
                    tree: None,
                    state: TransferState::Transferring,
                    error: None,
                    local_path: None,
                    done: bytes_done,
                    streams_expected: streams,
                    streams_attached: 0,
                    streams_finished: 0,
                    finalizing: false,
                    artifact_paths,
                    paused_tx,
                    _paused_rx: paused_rx,
                    pending_segments: HashMap::new(),
                    verifying_segments: HashSet::new(),
                    verify_notify: Arc::new(Notify::new()),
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

    fn on_ultra_offer(
        &self,
        transfer_id: TransferId,
        name: String,
        size: u64,
        fast_id: [u8; 32],
        chunk_len: u32,
        streams: u8,
    ) {
        if !self.peer.has(FEATURE_FILE_TRANSFER) || !self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            return;
        }
        if streams == 0 || streams > FILE_STREAMS {
            self.send_now(ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                resume_offset: 0,
                reason: Some(FileReject::Incomplete),
            });
            return;
        }
        if self.lock_inc().values().any(|r| !terminal(r.state)) {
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
            sha256: fast_id,
            chunk_len,
            streams,
        };
        let seg_bytes = self.effective_segment_bytes();
        let _io_guard = match self.enter_io_guard() {
            Ok(g) => g,
            Err(_) => {
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(FileReject::IoFailed),
                });
                return;
            }
        };
        match Sink::open_ultra(&self.cfg.receive_dir, &meta, seg_bytes) {
            Ok(sink) => {
                let resume_offset = sink.resume_offset();
                let bytes_done = sink.bytes_done();
                let artifact_paths = sink.artifact_paths();
                let (paused_tx, paused_rx) = watch::channel(false);
                let record = Inbound {
                    meta,
                    is_folder: false,
                    queue_seq: self.next_queue_seq(),
                    sink: Some(sink),
                    tree: None,
                    state: TransferState::Transferring,
                    error: None,
                    local_path: None,
                    done: bytes_done,
                    streams_expected: streams,
                    streams_attached: 0,
                    streams_finished: 0,
                    finalizing: false,
                    artifact_paths,
                    paused_tx,
                    _paused_rx: paused_rx,
                    pending_segments: HashMap::new(),
                    verifying_segments: HashSet::new(),
                    verify_notify: Arc::new(Notify::new()),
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
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(reason),
                });
            }
            Err(SinkError::Io(e)) => {
                debug!(name = %name, error = %e, "ultra receive directory failed");
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(FileReject::IoFailed),
                });
            }
        }
    }

    fn on_segment_verify(&self, transfer_id: TransferId, segment_index: u32, sha256: [u8; 32]) {
        if !self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            return;
        }
        let overflow = {
            let mut inc = self.lock_inc();
            let Some(record) = inc.get_mut(&transfer_id) else {
                return;
            };
            if terminal(record.state) || record.finalizing {
                return;
            }
            let Some(sink) = record.sink.as_ref().filter(|s| s.is_ultra_fast()) else {
                return;
            };
            if segment_index >= sink.total_segments() || sink.is_segment_verified(segment_index) {
                return;
            }
            if !record.pending_segments.contains_key(&segment_index)
                && record.pending_segments.len() >= MAX_PENDING_SEGMENT_HASHES
            {
                true
            } else {
                record.pending_segments.insert(segment_index, sha256);
                false
            }
        };
        if overflow {
            self.send_now(ControlMessage::FileError {
                transfer_id,
                reason: FileReject::Incomplete,
            });
            self.finish_inc(
                transfer_id,
                TransferState::Failed,
                Some("Incomplete".into()),
            );
            return;
        }
        schedule_ready_segment_verifications(self.weak_engine(), transfer_id);
    }

    fn on_tree_offer(
        &self,
        transfer_id: TransferId,
        root_name: String,
        total_entries: u32,
        total_bytes: u64,
    ) {
        if !self.peer.has(FEATURE_FILE_TRANSFER) || !self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            return;
        }
        if self.lock_inc().values().any(|r| !terminal(r.state)) {
            self.send_now(ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                resume_offset: 0,
                reason: Some(FileReject::Busy),
            });
            return;
        }
        let seg_bytes = self.effective_segment_bytes();
        let _io_guard = match self.enter_io_guard() {
            Ok(g) => g,
            Err(_) => {
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(FileReject::IoFailed),
                });
                return;
            }
        };
        match TreeInboundState::open(
            self.file_io(),
            &self.cfg.receive_dir,
            transfer_id,
            &root_name,
            total_entries,
            total_bytes,
            seg_bytes,
        ) {
            Ok(tree) => {
                let (paused_tx, paused_rx) = watch::channel(false);
                let meta = OfferMeta {
                    id: transfer_id,
                    name: root_name,
                    size: total_bytes,
                    sha256: [0u8; 32],
                    chunk_len: FILE_CHUNK_LEN,
                    streams: FILE_STREAMS,
                };
                let record = Inbound {
                    meta,
                    is_folder: true,
                    queue_seq: self.next_queue_seq(),
                    sink: None,
                    tree: Some(tree),
                    state: TransferState::Transferring,
                    error: None,
                    local_path: None,
                    done: 0,
                    streams_expected: FILE_STREAMS,
                    streams_attached: 0,
                    streams_finished: 0,
                    finalizing: false,
                    artifact_paths: (PathBuf::new(), PathBuf::new()),
                    paused_tx,
                    _paused_rx: paused_rx,
                    pending_segments: HashMap::new(),
                    verifying_segments: HashSet::new(),
                    verify_notify: Arc::new(Notify::new()),
                };
                let view = in_view(&record);
                self.lock_inc().insert(transfer_id, record);
                self.emit(FileEvent::Update(view));
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: true,
                    resume_offset: 0,
                    reason: None,
                });
            }
            Err(reason) => {
                self.send_now(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(reason),
                });
            }
        }
    }

    fn on_tree_need_batch(&self, transfer_id: TransferId, items: &[(u32, u64)], eof: bool) {
        if !self.peer.has(FEATURE_ULTRA_FILE_TRANSFER) {
            return;
        }
        let tree = self
            .lock_out()
            .get(&transfer_id)
            .filter(|r| !terminal(r.state))
            .and_then(|r| r.tree.clone());
        if let Some(tree) = tree {
            let _ = tree.push_need_batch(items, eof);
        }
    }

    /// The peer's cancel: the sender stops its tasks, the receiver drops
    /// the part file and the sidecar. No cancel goes back —that would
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
                self.discard_incoming(record);
                record.verify_notify.notify_waiters();
                record.state = TransferState::Failed;
                record.error = Some(CANCELLED_ERROR.into());
                let view = in_view(record);
                drop(inc);
                self.emit(FileEvent::Update(view));
            } else if record.state == TransferState::Failed {
                self.discard_incoming(record);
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
            Ok(dir) => match self.enter_io_guard() {
                Ok(_g) => list_dir(&dir),
                Err(error) => FileListing {
                    path: path.to_string(),
                    error,
                    truncated: false,
                    entries: Vec::new(),
                },
            },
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
            Ok(dir) => match self.enter_io_guard() {
                Ok(_g) => make_dir(&dir)
                    .err()
                    .map_or(String::new(), |e| e.to_string()),
                Err(msg) => msg,
            },
        };
        self.send_now(ControlMessage::FileOpResult { request_id, error });
    }

    /// Serves the peer's `FilePull`: the named file becomes an ordinary
    /// outgoing transfer (its offer is the success answer), and every
    /// failure —the path rule included —travels back as an `OpResult`.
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
        let peer_has_ultra = self.peer.has(FEATURE_ULTRA_FILE_TRANSFER);
        let ultra_threshold = self.effective_ultra_threshold();
        let seg_bytes = self.effective_segment_bytes();
        let id = self.new_transfer_id();
        let file_io = self.file_io();
        tokio::spawn(async move {
            let hash_file = file.clone();
            let planned = match tokio::task::spawn_blocking(move || -> io::Result<_> {
                let _guard = file_io.enter()?;
                let md = std::fs::symlink_metadata(&hash_file)?;
                if is_symlink_or_reparse(&md) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "拒绝读取符号链接或重解析点",
                    ));
                }
                if md.is_dir() && peer_has_ultra {
                    let scan = scan_tree_manifest(&hash_file).map_err(io::Error::from)?;
                    let meta = OfferMeta {
                        id,
                        name: scan.root_name.clone(),
                        size: scan.total_bytes,
                        sha256: [0u8; 32],
                        chunk_len: FILE_CHUNK_LEN,
                        streams: FILE_STREAMS,
                    };
                    let tree = Arc::new(TreeOutboundState::new(hash_file.clone(), scan, seg_bytes));
                    Ok((meta, hash_file, None, true, false, Some(tree)))
                } else if md.is_dir() && peer_has_folder {
                    let (guard, _stats) =
                        stage_directory_bundle(&hash_file).map_err(io::Error::from)?;
                    let stream_path = guard.bundle_path().to_path_buf();
                    let meta = plan_transfer(&stream_path, id)?;
                    let guard = guard.with_cleanup_io(file_io);
                    Ok((meta, stream_path, Some(Arc::new(guard)), true, false, None))
                } else if !md.is_dir() && peer_has_ultra && md.len() >= ultra_threshold {
                    let meta = plan_ultra_transfer(&hash_file, id)?;
                    Ok((meta, hash_file, None, false, true, None))
                } else {
                    let meta = plan_transfer(&hash_file, id)?;
                    Ok((meta, hash_file, None, false, false, None))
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
            let (meta, stream_path, cleanup_temp, is_folder, ultra_fast, tree) = match planned {
                Ok(tuple) => tuple,
                Err(e) => {
                    engine.send_now(ControlMessage::FileOpResult {
                        request_id,
                        error: e.to_string(),
                    });
                    return;
                }
            };
            let msg = build_offer_message(&meta, ultra_fast, tree.as_deref());
            let (paused_tx, paused_rx) = watch::channel(false);
            let (cancelled_tx, cancelled_rx) = watch::channel(false);
            let record = Outbound {
                meta: meta.clone(),
                pull_request_id: Some(request_id),
                is_folder,
                ultra_fast,
                segment_bytes: seg_bytes,
                tree,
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
            if engine.take_send_slot(id, &meta.name) {
                engine.send_queued_offer(id, meta.name, msg);
            } else {
                // A queued offer cannot be sent until the active sender
                // finishes. Acknowledge just this pull using the existing
                // success response understood by older peers.
                engine.send_now(ControlMessage::FileOpResult {
                    request_id,
                    error: String::new(),
                });
            }
        });
    }

    /// Records `state` on the outbound transfer unless it already ended;
    /// every later finisher (the supervisor's timeout, a racing cancel)
    /// loses to the first. A real transition also frees the outbound send
    /// slot, so the next queued offer goes out.
    pub(crate) fn finish_out(&self, id: TransferId, state: TransferState, error: Option<String>) {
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

    pub(crate) fn finish_inc(&self, id: TransferId, state: TransferState, error: Option<String>) {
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
        record.verify_notify.notify_waiters();
        let view = in_view(record);
        drop(inc);
        self.emit(FileEvent::Update(view));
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
/// control frame fits `CONTROL_MAX_LEN`, marking `truncated` —the sender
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

pub(crate) fn out_view(record: &Outbound) -> TransferView {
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
        is_folder: record.is_folder,
    }
}

pub(crate) fn in_view(record: &Inbound) -> TransferView {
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
        is_folder: record.is_folder,
    }
}

pub(crate) fn terminal(state: TransferState) -> bool {
    matches!(state, TransferState::Done | TransferState::Failed)
}

fn next_pause_state(paused: bool, current: TransferState) -> Option<TransferState> {
    match (paused, current) {
        (true, TransferState::Transferring) => Some(TransferState::Paused),
        (false, TransferState::Paused) => Some(TransferState::Transferring),
        _ => None,
    }
}

fn build_offer_message(
    meta: &OfferMeta,
    ultra_fast: bool,
    tree: Option<&TreeOutboundState>,
) -> ControlMessage {
    if let Some(tree) = tree {
        ControlMessage::FileTreeOffer {
            transfer_id: meta.id,
            root_name: tree.scan.root_name.clone(),
            total_entries: tree.scan.entries.len() as u32,
            total_bytes: tree.scan.total_bytes,
        }
    } else if ultra_fast {
        ControlMessage::FileUltraOffer {
            transfer_id: meta.id,
            name: meta.name.clone(),
            size: meta.size,
            fast_id: meta.sha256,
            chunk_len: meta.chunk_len,
            streams: meta.streams,
        }
    } else {
        ControlMessage::FileOffer {
            transfer_id: meta.id,
            name: meta.name.clone(),
            size: meta.size,
            sha256: meta.sha256,
            chunk_len: meta.chunk_len,
            streams: meta.streams,
        }
    }
}
