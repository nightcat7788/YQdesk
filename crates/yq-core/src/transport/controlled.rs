//! The controlled side of a session: accept one controller and own the
//! connection afterwards.
//!
//! [`accept_controller`] waits for a controller, reads its `Hello`, checks
//! version, token, codec support and the busy flag, and then announces
//! `Authorizing` before asking the local user about the connection through
//! [`accept_controller_with`]'s callback. Both accept paths announce
//! `Authorizing` before the final answer, so the controller always sees the
//! same wire order: `Authorizing`, then `Welcome`, or a `Reject` carrying
//! the user's reason, or nothing at all. `Busy` and the handshake-phase
//! `Reject`s (token, version, codec) are *not* behind `Authorizing` — they
//! are answered before the user is ever asked. Nobody answering within
//! [`AUTHORIZE_TIMEOUT`] counts as a refusal. What was granted is written
//! into `Welcome`'s `granted` and never exceeds what the controller asked
//! for ([`Decision::Allow`] is clamped to the request). Right after the
//! `Welcome` — never after a `Busy` or a `Reject`, which end the handshake —
//! the controlled side announces the optional features it speaks
//! ([`ControlMessage::Features`]), and records the controller's announcement
//! when it arrives, read through [`ControlledSession::peer_features`]. The
//! handshake — the peer's QUIC connect (`Incoming::accept`) through the
//! `hello_verdict` result — runs under one [`HANDSHAKE_TIMEOUT`] bound, so a
//! peer that connects and then sends nothing (or a partial frame) cannot
//! park the accept loop forever; the bound is injectable through
//! [`accept_controller_within`]. On success it returns a
//! [`ControlledSession`] that owns the control streams: a background task
//! answers `Ping` with `Pong` for clock sync, records the peer's
//! `Features` announcement and fans every other incoming message out to
//! subscribers, another drains outgoing messages onto the wire. Video frames
//! go out as one unidirectional stream per frame, handed out via
//! [`ControlledSession::open_video`].

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream, StoppedError, VarInt, WriteError};
use iroh::{Endpoint, EndpointId};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::protocol::{
    Capabilities, ClipboardMessage, Codec, ControlMessage, ControlReadError, DisplayInfo,
    FEATURE_FILE_TRANSFER, FrameHeader, PROTOCOL_VERSION, PeerFeatures, RejectReason, StreamKind,
    our_features, permission, read_control, write_clipboard, write_control,
};
use crate::transport::NodeEndpoint;
use crate::transport::priority;

/// How long [`accept_controller`] waits for a controller to connect at all.
pub const ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the whole handshake may take, from the peer's QUIC connect
/// (`Incoming::accept`) through the `hello_verdict` result: the inner
/// `ACCEPT_TIMEOUT` and `HELLO_STREAM_TIMEOUT` bounds do not cover a peer
/// that connects, then sends nothing or a partial control frame — without
/// this bound anyone who knows the controlled node id (it is in every
/// ticket) could hold the accept loop until the app restarts.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long [`accept_controller_with`] waits for its user to answer the
/// prompt. No answer in time counts as a
/// [`Decision::Reject`](Decision::Reject) with
/// [`RejectReason::Unauthorized`] — the controller always gets a result.
pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the handshake waits for the controller's first bidirectional
/// stream after the QUIC connection is up.
const HELLO_STREAM_TIMEOUT: Duration = Duration::from_secs(10);

/// After answering `Reject`/`Busy`, how long to wait for the peer to close
/// first. Dropping the last connection handle closes ungracefully and
/// discards accepted-but-unpacketised data, so the reply needs this chance to
/// reach the wire before we force the close.
const REPLY_DRAIN: Duration = Duration::from_secs(2);

/// Unknown control frames skipped while waiting for the `Hello`.
const MAX_UNKNOWN_HELLOS: u32 = 3;

/// Queue capacity for both control directions (see [`ControlledSession`]).
const CONTROL_QUEUE: usize = 64;

/// How long [`ControlledSession::next_incoming`] waits for a stream's kind
/// byte — the same few-seconds bound the controller's uni dispatcher puts on
/// its header reads (see `controller::HEADER_READ_TIMEOUT`). iroh only
/// surfaces a stream once data has arrived, so a peer that opens a stream
/// and sends nothing never even gets here; the bound is symmetry, so a
/// future transport that surfaces streams earlier cannot park the incoming
/// loop on one silent stream.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// What the controlled side is offering to stream.
///
/// The brief lists `Copy` among the derives, but `DisplayInfo` (Task 2's
/// protocol type) does not implement `Copy`, so `Clone` is the strongest
/// derive `VideoOffer` can carry without touching the frozen protocol file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoOffer {
    pub display: DisplayInfo,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
}

/// How the accept attempt ended.
#[derive(Debug)]
pub enum AcceptOutcome {
    /// A controller passed the handshake and is connected.
    Session(ControlledSession),
    /// The controller was refused because a session is already running.
    Busy,
    /// The controller was refused for the given reason.
    Rejected(RejectReason),
}

#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    #[error("no controller connected within {ACCEPT_TIMEOUT:?}")]
    Timeout,
    #[error("the controller's hello was invalid: {0}")]
    Handshake(String),
    #[error("transport: {0}")]
    Transport(String),
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum SessionError {
    #[error("the connection is closed")]
    Closed,
    /// The receiver stopped this stream. In this codebase that is always its
    /// own deliberate drop — the 60 ms frame deadline, an abandoned stream,
    /// a skip while awaiting a keyframe — always with code 0, so the frame
    /// is a drop by policy, not a transport failure.
    /// [`VideoWriter::write_payload`] carries it typed so the writer can
    /// treat it like any other undeliverable frame without matching strings.
    #[error("the receiver stopped this stream (code {0})")]
    Stopped(VarInt),
    #[error("write failed: {0}")]
    Write(String),
    #[error("opening a stream failed: {0}")]
    Open(String),
}

/// A stream the controller opened that this session is allowed to hand out:
/// everything else is stopped inside [`ControlledSession::next_incoming`]
/// and never reaches the caller.
#[derive(Debug)]
pub enum Incoming {
    /// The controller's input stream; feed it to [`crate::input::run_input`].
    Input(RecvStream),
    /// One clipboard message from the controller.
    Clipboard(RecvStream),
    /// The controller's file stream; handed out only while the controller has
    /// announced [`FEATURE_FILE_TRANSFER`] and this session's grant is
    /// [`permission::CONTROL`] — the same gate input and clipboard sit
    /// behind.
    File(RecvStream),
}

/// What the controlled side shows its user when a controller knocks:
/// who is connecting and which permission they asked for.
pub struct ConnectRequest {
    pub remote: EndpointId,
    pub requested: u8,
}

/// The local user's answer to a [`ConnectRequest`].
///
/// The brief lists `Copy` among the derives, but `RejectReason` (a protocol
/// type from the frozen file) does not implement `Copy`, so `Clone` is the
/// strongest derive `Decision` can carry without touching the frozen
/// protocol file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Grant the carried permission. It is clamped to the request: granting
    /// control to a session that only asked to watch does nothing — the
    /// granted permission never exceeds the requested one, and permission
    /// bytes nobody knows count as view-only.
    Allow(u8),
    /// Refuse the connection with the given reason.
    Reject(RejectReason),
}

/// Waits for one controller, performs the handshake and takes over the
/// connection. See the module docs for the flow.
pub async fn accept_controller(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    busy: bool,
) -> Result<AcceptOutcome, AcceptError> {
    accept_controller_within(node, token, offer, busy, HANDSHAKE_TIMEOUT, our_features()).await
}

/// [`accept_controller`] with the knobs tests inject: the handshake bound
/// (tests use a short one) and `announce_features`, the flags this side
/// sends in its `ControlMessage::Features` — the product entry points pass
/// [`our_features`], tests pass chosen flags to see what each end makes of
/// the other's announcement. One timeout covers everything from the peer's
/// QUIC connect (`Incoming::accept`) through the `hello_verdict` result; the
/// existing inner bounds and their more specific messages stay as they are.
/// On expiry the connection — once it exists — is closed the same way the
/// other handshake paths close it, and [`AcceptError::Transport`] names the
/// bound. Like [`accept_controller`], it announces `Authorizing` before the
/// `Welcome` and grants exactly the requested permission immediately.
pub async fn accept_controller_within(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    busy: bool,
    handshake_timeout: Duration,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    accept_inner(
        node,
        token,
        offer,
        busy,
        handshake_timeout,
        AUTHORIZE_TIMEOUT,
        None,
        announce_features,
    )
    .await
}

/// [`accept_controller`], but the local user answers a prompt: after the
/// handshake the controlled side announces `Authorizing`, hands the
/// [`ConnectRequest`] to `authorizer` and grants what the user decided
/// (clamped to the requested permission — see [`Decision::Allow`]). No
/// answer within [`AUTHORIZE_TIMEOUT`] counts as
/// [`Decision::Reject`]ing with [`RejectReason::Unauthorized`], so the
/// controller always gets a result either way.
///
/// `F` and `Fut` are `'static` because the answer travels through
/// `accept_inner`'s boxed callback.
pub async fn accept_controller_with<F, Fut>(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    busy: bool,
    authorizer: F,
) -> Result<AcceptOutcome, AcceptError>
where
    F: FnOnce(ConnectRequest) -> Fut + Send + 'static,
    Fut: Future<Output = Decision> + Send + 'static,
{
    accept_controller_with_within(
        node,
        token,
        offer,
        busy,
        HANDSHAKE_TIMEOUT,
        AUTHORIZE_TIMEOUT,
        authorizer,
        our_features(),
    )
    .await
}

/// [`accept_controller_with`] with the knobs tests inject:
/// `handshake_timeout` covers the peer's QUIC connect through the
/// `hello_verdict` result, `authorize_timeout` covers the user's answer
/// after `Authorizing` has gone out (tests use short ones), and
/// `announce_features` is the flags this side sends in its
/// `ControlMessage::Features` — the product entry points pass
/// [`our_features`]. `F` and `Fut` are `'static` because the answer travels
/// through `accept_inner`'s boxed callback.
#[allow(clippy::too_many_arguments)]
pub async fn accept_controller_with_within<F, Fut>(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    busy: bool,
    handshake_timeout: Duration,
    authorize_timeout: Duration,
    authorizer: F,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError>
where
    F: FnOnce(ConnectRequest) -> Fut + Send + 'static,
    Fut: Future<Output = Decision> + Send + 'static,
{
    accept_inner(
        node,
        token,
        offer,
        busy,
        handshake_timeout,
        authorize_timeout,
        Some(Box::new(move |request| Box::pin(authorizer(request)))),
        announce_features,
    )
    .await
}

/// The user-answer half of the `_with` variants, boxed for `accept_inner`.
type Authorizer =
    Box<dyn FnOnce(ConnectRequest) -> Pin<Box<dyn Future<Output = Decision> + Send>> + Send>;

/// The one accept path behind every public `accept_controller*`: the
/// without-authorizer entry points pass `None` and grant exactly the
/// requested permission, the `_with` entry points pass the user's callback.
#[allow(clippy::too_many_arguments)]
async fn accept_inner(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    busy: bool,
    handshake_timeout: Duration,
    authorize_timeout: Duration,
    authorizer: Option<Authorizer>,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    let incoming = match tokio::time::timeout(ACCEPT_TIMEOUT, node.endpoint.accept()).await {
        Ok(Some(incoming)) => incoming,
        Ok(None) => return Err(AcceptError::Transport("the endpoint is closed".into())),
        Err(_) => return Err(AcceptError::Timeout),
    };
    let accepting = incoming
        .accept()
        .map_err(|e| AcceptError::Transport(e.to_string()))?;

    // The connection handle lands here as soon as the QUIC handshake
    // completes, so the expiry path below can still close it explicitly
    // (dropping the last handle would close ungracefully instead).
    let conn_slot = Arc::new(OnceLock::new());
    let handshake = async {
        let conn = accepting
            .await
            .map_err(|e| AcceptError::Transport(e.to_string()))?;
        let _ = conn_slot.set(conn.clone());

        let (mut send, mut recv) =
            match tokio::time::timeout(HELLO_STREAM_TIMEOUT, conn.accept_bi()).await {
                Ok(Ok(streams)) => streams,
                Ok(Err(e)) => return Err(AcceptError::Transport(e.to_string())),
                Err(_) => {
                    conn.close(0u32.into(), b"bye");
                    return Err(AcceptError::Transport(format!(
                        "no control stream within {HELLO_STREAM_TIMEOUT:?}"
                    )));
                }
            };

        let verdict = hello_verdict(&conn, &mut send, &mut recv, token, &offer, busy).await;
        Ok((verdict, conn, send, recv))
    };
    let (verdict, conn, mut send, recv) =
        match tokio::time::timeout(handshake_timeout, handshake).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                if let Some(conn) = conn_slot.get() {
                    conn.close(0u32.into(), b"bye");
                }
                return Err(AcceptError::Transport(format!(
                    "the handshake (QUIC connect through the Hello exchange) did not \
                     complete within {handshake_timeout:?}"
                )));
            }
        };

    let (capabilities, requested) = match verdict {
        Verdict::Accept(capabilities, permission) => (capabilities, permission),
        Verdict::Reject(reason) => return Ok(AcceptOutcome::Rejected(reason)),
        Verdict::Busy => return Ok(AcceptOutcome::Busy),
        Verdict::Broken(e) => return Err(e),
    };

    // `Authorizing` goes out before every `Welcome`, so both accept paths
    // (auto accept and user prompt) show the controller the same wire order.
    // `Busy` and the handshake-phase rejects (token, version, codec) are not
    // behind it: `hello_verdict` answered those before the user was asked.
    write_control(&mut send, &ControlMessage::Authorizing)
        .await
        .map_err(|e| {
            conn.close(0u32.into(), b"bye");
            AcceptError::Transport(e.to_string())
        })?;

    let granted = match authorizer {
        // Auto accept: grant exactly what was requested.
        None => requested,
        Some(authorizer) => {
            let request = ConnectRequest {
                remote: conn.remote_id(),
                requested,
            };
            let decision = match tokio::time::timeout(authorize_timeout, authorizer(request)).await
            {
                Ok(decision) => decision,
                // Nobody answered the prompt in time: count it as a refusal.
                Err(_) => Decision::Reject(RejectReason::Unauthorized),
            };
            match decision {
                Decision::Allow(p) => {
                    if requested == permission::CONTROL && p == permission::CONTROL {
                        permission::CONTROL
                    } else {
                        // A view-only request can never become controllable;
                        // unknown permission bytes count as view-only.
                        permission::VIEW
                    }
                }
                Decision::Reject(reason) => {
                    reply_and_close(&conn, &mut send, &rejected(reason.clone())).await;
                    return Ok(AcceptOutcome::Rejected(reason));
                }
            }
        }
    };

    let welcome = ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: offer.display,
        codec: offer.codec.as_u8(),
        width: offer.width,
        height: offer.height,
        granted,
    };
    write_control(&mut send, &welcome).await.map_err(|e| {
        conn.close(0u32.into(), b"bye");
        AcceptError::Transport(e.to_string())
    })?;

    // Feature negotiation goes out right after the Welcome — never after a
    // `Busy` or a `Reject`, which end the handshake above: an older
    // controller skips the unknown message through its unknown-variant path
    // and loses nothing, and by the time the session exists this end's view
    // of the peer is already on the wire.
    let features = ControlMessage::Features {
        flags: announce_features,
    };
    write_control(&mut send, &features).await.map_err(|e| {
        conn.close(0u32.into(), b"bye");
        AcceptError::Transport(e.to_string())
    })?;

    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (broadcast_tx, _) = broadcast::channel(CONTROL_QUEUE);
    let refused = Arc::new(AtomicU64::new(0));
    let peer_features = Arc::new(AtomicU64::new(0));
    tokio::spawn(read_task(
        recv,
        control_tx.clone(),
        broadcast_tx.clone(),
        granted,
        Arc::clone(&refused),
        Arc::clone(&peer_features),
    ));
    tokio::spawn(write_task(control_rx, send));

    Ok(AcceptOutcome::Session(ControlledSession {
        // Keep an endpoint handle for as long as the session lives: dropping
        // the last one closes the endpoint and every connection on it.
        endpoint: node.endpoint.clone(),
        conn,
        capabilities,
        permission: requested,
        granted,
        control_tx,
        broadcast_tx,
        refused,
        peer_features,
    }))
}

/// What the `Hello` exchange decided. `Reject` and `Busy` have already been
/// answered and the connection closed by the time they are returned.
enum Verdict {
    Accept(Capabilities, u8),
    Reject(RejectReason),
    Busy,
    Broken(AcceptError),
}

/// The Hello exchange: version, token, busy flag and codec support, each
/// checked in order and each failure answered and closed.
async fn hello_verdict(
    conn: &Connection,
    send: &mut SendStream,
    recv: &mut RecvStream,
    token: [u8; 32],
    offer: &VideoOffer,
    busy: bool,
) -> Verdict {
    let mut unknown = 0u32;
    let (capabilities, permission) = loop {
        match read_control(recv).await {
            Ok(ControlMessage::Hello {
                version,
                token: got,
                capabilities,
                permission,
            }) => {
                if version != PROTOCOL_VERSION {
                    reply_and_close(conn, send, &rejected(RejectReason::Version)).await;
                    return Verdict::Reject(RejectReason::Version);
                }
                if !tokens_equal(&got, &token) {
                    reply_and_close(conn, send, &rejected(RejectReason::BadToken)).await;
                    return Verdict::Reject(RejectReason::BadToken);
                }
                break (capabilities, permission);
            }
            // Decodable but not a Hello: the opener speaks another protocol.
            Ok(_) => {
                reply_and_close(conn, send, &rejected(RejectReason::Version)).await;
                return Verdict::Reject(RejectReason::Version);
            }
            Err(ControlReadError::Unknown) => {
                unknown += 1;
                if unknown > MAX_UNKNOWN_HELLOS {
                    conn.close(0u32.into(), b"bye");
                    return Verdict::Broken(AcceptError::Handshake(format!(
                        "no hello after skipping {MAX_UNKNOWN_HELLOS} unknown messages"
                    )));
                }
            }
            Err(e) => return Verdict::Broken(AcceptError::Transport(e.to_string())),
        }
    };

    if busy {
        reply_and_close(conn, send, &ControlMessage::Busy).await;
        return Verdict::Busy;
    }
    if !capabilities.codecs.contains(&offer.codec.as_u8()) {
        reply_and_close(conn, send, &rejected(RejectReason::NoCommonCodec)).await;
        return Verdict::Reject(RejectReason::NoCommonCodec);
    }
    Verdict::Accept(capabilities, permission)
}

/// Sends `msg` as the final word on the control stream, then closes the
/// connection only after the peer closed first (or after [`REPLY_DRAIN`]):
/// an immediate close could discard the reply before it is packetised.
async fn reply_and_close(conn: &Connection, send: &mut SendStream, msg: &ControlMessage) {
    if let Err(e) = write_control(send, msg).await {
        warn!(error = %e, "sending the handshake reply failed");
    }
    if let Err(e) = send.finish() {
        debug!(error = %e, "finishing the handshake reply stream failed");
    }
    if tokio::time::timeout(REPLY_DRAIN, conn.closed())
        .await
        .is_err()
    {
        conn.close(0u32.into(), b"bye");
    }
}

fn rejected(reason: RejectReason) -> ControlMessage {
    ControlMessage::Reject { reason }
}

/// Constant-time token comparison: XOR-accumulates all 32 bytes before
/// deciding, so the timing does not depend on how many bytes matched.
fn tokens_equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Control receive loop: answers `Ping` immediately, records the peer's
/// `Features` announcement for [`ControlledSession::peer_features`], and
/// fans everything else out to subscribers. A session whose grant is not
/// [`permission::CONTROL`] does not broadcast `SetClipboardSync` or
/// `SetSpeakerMute` — the generic control path must not become the way
/// around the core's view-only refusals (Task 8's review SF-C: the mute
/// joins the clipboard's rule) — and counts the message with the refused
/// streams. Ends with a log line on any stream error.
async fn read_task(
    mut recv: RecvStream,
    control_tx: mpsc::Sender<ControlMessage>,
    broadcast_tx: broadcast::Sender<ControlMessage>,
    granted: u8,
    refused: Arc<AtomicU64>,
    peer_features: Arc<AtomicU64>,
) {
    loop {
        match read_control(&mut recv).await {
            Ok(ControlMessage::Ping { t1 }) => {
                let t2 = monotonic_ns();
                let pong = ControlMessage::Pong {
                    t1,
                    t2,
                    t3: monotonic_ns(),
                };
                if control_tx.send(pong).await.is_err() {
                    debug!("control writer is gone; ending the read task");
                    break;
                }
            }
            // The peer's feature announcement: negotiation is the core's
            // business, so record it instead of fanning it out — consumers
            // read it through `peer_features`.
            Ok(ControlMessage::Features { flags }) => {
                peer_features.store(flags, Ordering::Relaxed);
            }
            // Send errors only mean nobody subscribed; keep reading.
            Ok(msg) => {
                if granted != permission::CONTROL
                    && matches!(
                        msg,
                        ControlMessage::SetClipboardSync { .. }
                            | ControlMessage::SetSpeakerMute { .. }
                    )
                {
                    warn!(
                        "a view-only controller sent SetClipboardSync or SetSpeakerMute; \
                         refusing it"
                    );
                    refused.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let _ = broadcast_tx.send(msg);
            }
            // Undecodable bodies are newer/unknown messages; skip them.
            Err(ControlReadError::Unknown) => {}
            Err(e) => {
                debug!(error = %e, "control read task ending");
                break;
            }
        }
    }
}

/// Control send loop: drains queued messages onto the stream. Ends with a log
/// line on a write error; finishes the stream once every sender is gone.
/// Control outranks the ordinary video frames: a `Pong` or a clipboard
/// notice must not queue behind them.
async fn write_task(mut rx: mpsc::Receiver<ControlMessage>, mut send: SendStream) {
    priority::apply(&send, priority::HIGH);
    while let Some(msg) = rx.recv().await {
        if let Err(e) = write_control(&mut send, &msg).await {
            debug!(error = %e, "control write task ending");
            return;
        }
    }
    if let Err(e) = send.finish() {
        debug!(error = %e, "finishing the control stream failed");
    }
}

/// An accepted controller connection.
#[derive(Debug)]
pub struct ControlledSession {
    /// Keeps the endpoint (and with it the connection) alive; never read,
    /// dropped together with the session.
    #[allow(dead_code)]
    endpoint: Endpoint,
    conn: Connection,
    capabilities: Capabilities,
    permission: u8,
    /// What was actually granted; `permission` stays what was requested.
    granted: u8,
    /// Outgoing control messages, drained by the writer task.
    control_tx: mpsc::Sender<ControlMessage>,
    /// Fan-out of incoming control messages, filled by the reader task.
    broadcast_tx: broadcast::Sender<ControlMessage>,
    /// Streams [`next_incoming`](Self::next_incoming) stopped instead of
    /// handing out — view-only input/clipboard streams and unknown kinds —
    /// plus the `SetClipboardSync` and `SetSpeakerMute` messages the read
    /// task refuses for a view-only session. Shared with the read task
    /// behind an `Arc`.
    refused: Arc<AtomicU64>,
    /// The bits the controller announced in its `Features` message; zero
    /// until one arrives (an older build announces none). Shared with the
    /// read task behind an `Arc`.
    peer_features: Arc<AtomicU64>,
}

impl ControlledSession {
    /// The controller's node id, as presented in the TLS handshake
    /// (`conn.remote_id()`): who is connected on the far end of this session.
    pub fn remote_id(&self) -> EndpointId {
        self.conn.remote_id()
    }

    /// The capability table the controller advertised in its `Hello`.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// The permission bits the controller requested in its `Hello`.
    pub fn permission(&self) -> u8 {
        self.permission
    }

    /// The round trip time the transport measures on the selected path;
    /// `None` while there is none (the handshake is still running, or the
    /// connection has ended). Plan C's adaptation (its Task 7) reads this as
    /// one of its inputs.
    pub fn rtt(&self) -> Option<Duration> {
        self.conn
            .paths()
            .iter()
            .find(|path| path.is_selected())
            .map(|path| path.rtt())
    }

    /// The permission bits actually granted — the requested ones unless the
    /// user downgraded the prompt.
    pub fn granted(&self) -> u8 {
        self.granted
    }

    /// The optional features the controller announced it speaks
    /// ([`ControlMessage::Features`]). A peer that never announced one — an
    /// older build — reads as empty, and every optional feature stays off.
    pub fn peer_features(&self) -> PeerFeatures {
        PeerFeatures::from_bits(self.peer_features.load(Ordering::Relaxed))
    }

    /// Queues a control message for the controller.
    pub async fn send_control(&self, msg: ControlMessage) -> Result<(), SessionError> {
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// Subscribes to the control messages the controller sends (everything
    /// except `Ping`, which is answered internally).
    pub fn subscribe_control(&self) -> broadcast::Receiver<ControlMessage> {
        self.broadcast_tx.subscribe()
    }

    /// Waits for the next stream the controller opens and hands it out.
    ///
    /// A session whose granted permission is not
    /// [`permission::CONTROL`](crate::protocol::permission::CONTROL) never
    /// hands out input or clipboard streams: they are stopped, counted in
    /// [`refused_streams`](Self::refused_streams) and skipped here, so the
    /// caller — and behind it the injector and the clipboard — never sees
    /// them. Streams of an unknown kind are stopped and skipped the same
    /// way. File streams are handed out as
    /// [`Incoming::File`](Incoming::File) only while the controller has
    /// announced [`FEATURE_FILE_TRANSFER`] and the grant is `CONTROL` —
    /// otherwise they are stopped and counted too. A connection error means
    /// the connection is finished, reported as `Ok(None)`.
    pub async fn next_incoming(&self) -> Result<Option<Incoming>, SessionError> {
        self.next_incoming_within(HEADER_READ_TIMEOUT).await
    }

    /// [`next_incoming`](Self::next_incoming) with the kind byte's read bound
    /// injectable (tests use a short one), in the file's `_within` style.
    async fn next_incoming_within(
        &self,
        header_timeout: Duration,
    ) -> Result<Option<Incoming>, SessionError> {
        loop {
            let mut recv = match self.conn.accept_uni().await {
                Ok(recv) => recv,
                // The connection is finished; no more streams will come.
                Err(_) => return Ok(None),
            };
            let mut kind = [0u8; 1];
            match tokio::time::timeout(header_timeout, recv.read_exact(&mut kind)).await {
                Ok(Ok(())) => {}
                // A stream that ends before its kind byte carries nothing; skip.
                // (iroh's accept_uni only returns once data has arrived, so the
                // kind byte is normally always there.)
                Ok(Err(_)) => continue,
                // The kind byte stalled: stop the stream and skip it, so one
                // silent stream cannot park the incoming loop.
                Err(_) => {
                    warn!("a stream never delivered its kind byte; skipping it");
                    let _ = recv.stop(0u32.into());
                    continue;
                }
            }
            let is_input = kind[0] == StreamKind::Input as u8;
            let is_clipboard = kind[0] == StreamKind::Clipboard as u8;
            let is_file = kind[0] == StreamKind::File as u8;
            if !is_input && !is_clipboard && !is_file {
                debug!(kind = kind[0], "stopping a stream of an unknown kind");
                let _ = recv.stop(0u32.into());
                self.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if is_file {
                // The feature bit is checked here, at the hook: the
                // announcement arrives after the session exists, so the
                // current value must be read when the stream shows up.
                // A file stream additionally needs the CONTROL grant — the
                // same gate input and clipboard sit behind, so a view-only
                // session never gets one no matter what the app does.
                if self.granted != permission::CONTROL
                    || !self.peer_features().has(FEATURE_FILE_TRANSFER)
                {
                    warn!(
                        "a controller opened a file stream without the announced \
                         feature or the CONTROL grant; refusing it"
                    );
                    let _ = recv.stop(0u32.into());
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                return Ok(Some(Incoming::File(recv)));
            }
            if self.granted != permission::CONTROL {
                // A view-only controller does not get to inject input or
                // push clipboard content; the stream dies here, inside the
                // core, before anything reads a byte of its payload.
                warn!("a view-only controller opened an input or clipboard stream; refusing it");
                let _ = recv.stop(0u32.into());
                self.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            return Ok(Some(if is_input {
                Incoming::Input(recv)
            } else {
                Incoming::Clipboard(recv)
            }));
        }
    }

    /// How many streams [`next_incoming`](Self::next_incoming) stopped
    /// instead of handing out — input and clipboard streams of a view-only
    /// session, file streams without the announced
    /// [`FEATURE_FILE_TRANSFER`] or the `CONTROL` grant, plus unknown stream
    /// kinds — and how many `SetClipboardSync` and `SetSpeakerMute` messages
    /// the read task refused for a view-only session. Each count is one time
    /// the controller did not stick to what was granted; for logging and
    /// stats.
    pub fn refused_streams(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Sends one clipboard message to the controller on its own
    /// [`priority::LOW`] stream: the kind byte, one frame, finished. A
    /// view-only session does not sync the clipboard at all — the call is
    /// refused without a stream being opened.
    pub async fn send_clipboard(&self, msg: &ClipboardMessage) -> Result<(), SessionError> {
        if self.granted != permission::CONTROL {
            return Err(SessionError::Open(
                "a view-only session does not sync the clipboard".into(),
            ));
        }
        let mut send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        priority::apply(&send, priority::LOW);
        send.write_all(&[StreamKind::Clipboard as u8])
            .await
            .map_err(write_error)?;
        write_clipboard(&mut send, msg).await.map_err(write_error)?;
        if let Err(e) = send.finish() {
            debug!(error = %e, "finishing the clipboard stream failed");
        }
        Ok(())
    }

    /// The underlying connection — for callers that read its datagrams (the
    /// input channel's mouse moves). `pub(crate)`: an implementation detail
    /// of this crate, not part of the session's API.
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Opens a fresh unidirectional stream for one video frame and writes the
    /// kind tag plus the frame header; payload follows via the [`VideoWriter`].
    /// A keyframe goes out at [`priority::HIGH`], ahead of the small P-frames
    /// opened just before or after it, so picture recovery starts with a
    /// frame that decodes on its own.
    pub async fn open_video(&self, header: &FrameHeader) -> Result<VideoWriter, SessionError> {
        let mut send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        priority::apply(&send, priority::for_frame(header.is_keyframe()));
        send.write_all(&[StreamKind::Video as u8])
            .await
            .map_err(write_error)?;
        send.write_all(&header.encode())
            .await
            .map_err(write_error)?;
        Ok(VideoWriter { send })
    }

    /// Closes the connection with the controller gracefully.
    pub async fn close(&self) {
        self.conn.close(0u32.into(), b"bye");
    }

    /// Opens a raw unidirectional stream whose first byte is `kind` — the
    /// controller stops and skips every stream it does not know.
    pub async fn open_raw_uni(&self, kind: u8) -> Result<SendStream, SessionError> {
        let mut send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        send.write_all(&[kind]).await.map_err(write_error)?;
        Ok(send)
    }

    /// Reads one datagram off the connection — the bare test-and-diagnostic
    /// path mirroring the controller's `send_raw_datagram` (the product
    /// input channel reads datagrams inside `run_input`). `None` once the
    /// connection ended.
    ///
    /// Hidden from the docs and not part of the session's real API: a caller
    /// that uses it races `run_input`'s datagram reader for the same
    /// datagrams. Nothing outside `yq-core` uses it.
    #[doc(hidden)]
    pub async fn read_raw_datagram(&self) -> Option<Bytes> {
        self.conn.read_datagram().await.ok()
    }

    /// Completes when the controller closes the connection (or the connection
    /// is lost).
    pub async fn wait_closed(&self) {
        self.conn.closed().await;
    }
}

/// A per-frame video stream: the kind tag and frame header are already on the
/// wire (see [`ControlledSession::open_video`]); payload follows here.
#[derive(Debug)]
pub struct VideoWriter {
    send: SendStream,
}

impl VideoWriter {
    /// Writes one chunk of frame payload.
    pub async fn write_payload(&mut self, data: &[u8]) -> Result<(), SessionError> {
        match self.send.write_all(data).await {
            Ok(()) => Ok(()),
            // The receiver's STOP is its own deliberate drop (see
            // [`SessionError::Stopped`]); carry it typed instead of letting
            // it dissolve into the string of a generic write error.
            Err(WriteError::Stopped(code)) => Err(SessionError::Stopped(code)),
            Err(err) => Err(write_error(err)),
        }
    }

    /// Ends the frame: no more payload follows. `finish`'s only error type is
    /// `ClosedStream` (its field is private, so it cannot be matched by
    /// name), and it fires when the receiver has read the payload and dropped
    /// its `RecvStream` — `STOP(0)` beat our FIN. The frame was either
    /// delivered or deliberately dropped, so every error here is success.
    pub fn finish(mut self) -> Result<(), SessionError> {
        let _ = self.send.finish();
        Ok(())
    }

    /// Completes when the peer stops this stream (`Some(code)`), or after it
    /// acknowledged a finished stream (`None`).
    pub async fn stopped(&mut self) -> Result<Option<VarInt>, SessionError> {
        self.send.stopped().await.map_err(stopped_error)
    }
}

fn write_error(e: WriteError) -> SessionError {
    SessionError::Write(e.to_string())
}

fn stopped_error(e: StoppedError) -> SessionError {
    match e {
        StoppedError::ConnectionLost(_) => SessionError::Closed,
        e => SessionError::Write(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ALPN, Capabilities, Codec, InputEvent, InputKind, write_input};
    use crate::transport::{EndpointConfig, build_endpoint};

    /// 一条授予 CONTROL 的最小会话：字段都在本模块可见，直接构造，省去整
    /// 套握手——这里只测 `next_incoming` 的取流循环。
    fn test_session(endpoint: Endpoint, conn: Connection) -> ControlledSession {
        let (control_tx, _control_rx) = mpsc::channel(CONTROL_QUEUE);
        let (broadcast_tx, _) = broadcast::channel(CONTROL_QUEUE);
        ControlledSession {
            endpoint,
            conn,
            capabilities: Capabilities {
                codecs: vec![Codec::H264.as_u8()],
                max_width: 3840,
                max_height: 2160,
            },
            permission: permission::CONTROL,
            granted: permission::CONTROL,
            control_tx,
            broadcast_tx,
            refused: Arc::new(AtomicU64::new(0)),
            peer_features: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 一条没交出 kind 字节的流：iroh 只在数据到了之后才让 accept_uni 浮出
    /// 流，所以"发了一半停住"对一字节的 kind 读根本到不了——零字节收尾是
    /// iroh 让一条流不交 kind 字节就浮出的唯一办法。真正的停走上限分支在
    /// iroh 1.7 上没有任何对端能触发（探测过：静默开流根本不浮出；浮出即
    /// 有数据，一字节读立即满足），这个上限是对称的防御，为的是传输层将来
    /// 改了行为也不至于让一条流卡住取流循环。
    #[tokio::test]
    async fn a_stream_that_never_delivers_its_kind_byte_does_not_block_the_next() {
        let peer = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let mine = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        })
        .await
        .unwrap();
        let addr = peer.addr.clone();
        // 先挂 accept 任务再连：iroh 只在有任务轮询 accept() 时推进入站握手。
        let acceptor = tokio::spawn({
            let peer = peer.clone();
            async move {
                let incoming = peer.endpoint.accept().await.unwrap();
                let accepting = incoming.accept().unwrap();
                accepting.await.unwrap()
            }
        });
        let conn = mine.endpoint.connect(addr, ALPN).await.unwrap();
        let peer_conn = acceptor.await.unwrap();
        // 第一条流：零字节收尾，不交 kind 字节。
        let mut empty = peer_conn.open_uni().await.unwrap();
        empty.finish().unwrap();
        // 第二条流：一条完整的输入流。
        let mut stream = peer_conn.open_uni().await.unwrap();
        stream.write_all(&[StreamKind::Input as u8]).await.unwrap();
        write_input(
            &mut stream,
            &InputEvent {
                seq: 1,
                t_ns: 1,
                kind: InputKind::KeyDown {
                    scan: 0x1E,
                    extended: false,
                },
            },
        )
        .await
        .unwrap();
        let session = Arc::new(test_session(mine.endpoint.clone(), conn));
        let incoming = tokio::time::timeout(
            Duration::from_secs(2),
            session.next_incoming_within(Duration::from_millis(200)),
        )
        .await
        .expect("next_incoming did not return within 2s")
        .expect("next_incoming failed");
        assert!(
            matches!(incoming, Some(Incoming::Input(_))),
            "the empty stream blocked the real one: {incoming:?}"
        );
        assert_eq!(session.refused_streams(), 0);
    }
}
