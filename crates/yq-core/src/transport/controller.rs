//! The controller side of a session: dial a controlled machine from a ticket,
//! verify its reply, pin its identity, keep the clock estimate alive.
//!
//! [`connect_controller`] refuses an expired ticket before touching the
//! network, then within [`CONNECT_TIMEOUT`] dials the ticket's address,
//! checks the pinned public key, and performs the `Hello` exchange: only a
//! `Welcome` with the current protocol version starts a session; `Busy`,
//! `Reject` and everything else close the connection and come back as errors.
//! The controlled side asks its user before answering, so the first reply
//! may be `Authorizing` instead: the controller reports that through
//! [`connect_controller_report`]'s callback and keeps waiting — the final
//! answer (`Welcome` with the granted permission, or the user's `Reject`)
//! arrives under [`AUTHORIZE_WAIT`]; silence there ends as
//! [`ConnectError::AuthorizeTimeout`]. `Busy` and the handshake-phase
//! `Reject`s (token, version, codec) never come behind `Authorizing`: the
//! controlled side answers them before asking its user. On success it
//! returns a [`ControllerSession`] that owns the control streams: a
//! background task turns every `Pong` into a [`ClockSync`] sample and fans
//! other incoming messages out to subscribers, another drains outgoing
//! messages onto the wire, a third sends one `Ping` per
//! [`PING_INTERVAL`], and a fourth — the uni dispatcher — accepts every
//! unidirectional stream the controlled machine opens and routes it by its
//! kind byte: video frames are queued for
//! [`ControllerSession::next_frame_stream`], clipboard messages for
//! [`ControllerSession::next_clipboard`], and unknown kinds are stopped. On
//! the controller's own sending side,
//! [`ControllerSession::open_input`] hands out an [`InputSender`] whose
//! events go to a [`priority::HIGH`] input stream — absolute mouse moves as
//! datagrams when the peer supports them — and
//! [`ControllerSession::send_clipboard`] pushes one clipboard message per
//! [`priority::LOW`] stream.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use iroh::endpoint::{Connection, ReadError, ReadExactError, RecvStream, SendStream, WriteError};
use iroh::{Endpoint, EndpointId};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, warn};

use crate::clock::{ClockSync, estimate_offset, monotonic_ns};
use crate::pin::{PinCheck, PinError, PinStore};
use crate::protocol::{
    ALPN, Capabilities, ClipboardMessage, Codec, ControlMessage, ControlReadError, DisplayInfo,
    FRAME_HEADER_LEN, FrameHeader, InputEvent, InputKind, MOVE_DATAGRAM_LEN, PROTOCOL_VERSION,
    RejectReason, StreamKind, encode_move_datagram, permission, read_clipboard, read_control,
    write_clipboard, write_control, write_input,
};
use crate::ticket::{Ticket, TicketError};
use crate::transport::NodeEndpoint;
use crate::transport::controlled::SessionError;
use crate::transport::priority;

/// How long [`connect_controller`] may spend on the dial and the handshake.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the controller waits for the remote to finish asking its user —
/// the second reply after `Authorizing` — before closing the connection
/// with [`ConnectError::AuthorizeTimeout`]. The controlled side's own bound
/// ([`crate::transport::controlled::AUTHORIZE_TIMEOUT`]) is shorter, so in
/// practice it answers with a `Reject` first; this bound only stops a
/// silent or stuck peer from parking the connect forever.
pub const AUTHORIZE_WAIT: Duration = Duration::from_secs(40);

/// How often the background clock task sends a `Ping`.
pub const PING_INTERVAL: Duration = Duration::from_secs(1);

/// Largest frame payload the controller will handle: 64 MiB, far above any
/// real frame (a 4K intra frame at high bitrate is a few hundred KiB to a few
/// MiB) and far below what a forged header could otherwise force the process
/// to allocate. `payload_len` comes from the peer, and flow control limits
/// what it can *send*, not what we would *allocate*.
pub const MAX_PAYLOAD_LEN: u32 = 64 * 1024 * 1024;

/// Unknown control messages skipped while waiting for the handshake reply.
const MAX_UNKNOWN_REPLIES: u32 = 3;

/// Queue capacity for both control directions (mirrors the controlled side).
const CONTROL_QUEUE: usize = 64;

/// Queue capacity for per-frame video streams between the uni dispatcher
/// and [`ControllerSession::next_frame_stream`]. While the receiver pipeline
/// is not taking frames, the dispatcher blocks on this queue — backpressure
/// ends up at the peer's sender, as before.
const FRAME_QUEUE: usize = 64;

/// Queue capacity for clipboard messages between the uni dispatcher and
/// [`ControllerSession::next_clipboard`]. A message that arrives into a full
/// queue is dropped: the clipboard must never hold up video.
const CLIPBOARD_QUEUE: usize = 16;

/// Two mouse moves less than this far apart are coalesced into the latest
/// one; a coalesced move goes out at `last_move_sent + MOVE_COALESCE` at the
/// earliest, so a stream of moves paces itself to one per window.
pub const MOVE_COALESCE: Duration = Duration::from_millis(2);

/// Everything that can go wrong before a session exists.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("ticket: {0}")]
    Ticket(#[from] TicketError),
    #[error("ticket expired")]
    Expired,
    #[error("the remote is busy")]
    Busy,
    #[error("rejected: {0:?}")]
    Rejected(RejectReason),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("the remote's identity changed: it was pinned as {pinned} but presented {presented}")]
    IdentityChanged { pinned: String, presented: String },
    #[error("no answer within {CONNECT_TIMEOUT:?}")]
    Timeout,
    #[error("the remote did not finish asking its user within {AUTHORIZE_WAIT:?}")]
    AuthorizeTimeout,
    #[error("pin store: {0}")]
    Pin(#[from] PinError),
    #[error("transport: {0}")]
    Transport(String),
}

/// What the controlled machine announced about itself in the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub version: u16,
    pub display: DisplayInfo,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    /// The permission the controlled side granted after asking its user —
    /// never more than what was requested, possibly less.
    pub granted: u8,
}

/// The clock sync numbers as of the last received `Pong`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockView {
    pub offset_ns: Option<i64>,
    pub rtt_ns: Option<u64>,
}

/// Which kind of network path a session rides on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    /// A direct IP path between the two endpoints.
    Direct,
    /// A path through a relay server.
    Relay,
    /// No path is open, or the selected path is neither direct nor relay.
    Unknown,
}

/// The connection's own numbers for the statistics panel: which kind of path
/// carries the session, the selected path's round-trip time, and the
/// transport's lost fraction. Read with
/// [`ControllerSession::connection_info`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConnectionInfo {
    pub path: PathKind,
    /// The selected path's latest round-trip time, in milliseconds.
    pub rtt_ms: Option<f64>,
    /// Lost packets ÷ sent packets as the transport reports them; `None`
    /// before any packet was sent.
    pub lost_fraction: Option<f32>,
}

/// Dials the ticket's address and, on success, returns an established
/// session. See the module docs for the flow.
pub async fn connect_controller(
    node: &NodeEndpoint,
    ticket: &Ticket,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
) -> Result<ControllerSession, ConnectError> {
    connect_controller_within(
        node,
        ticket,
        caps,
        permission,
        pins,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        || {},
    )
    .await
}

/// [`connect_controller`] that gets told when the remote starts asking its
/// user: `on_authorizing` runs once, the moment the `Authorizing` reply
/// arrives — the app shows "waiting for the other side to accept" from it.
pub async fn connect_controller_report(
    node: &NodeEndpoint,
    ticket: &Ticket,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    on_authorizing: impl FnOnce() + Send,
) -> Result<ControllerSession, ConnectError> {
    connect_controller_within(
        node,
        ticket,
        caps,
        permission,
        pins,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        on_authorizing,
    )
    .await
}

/// [`connect_controller`] with both bounds injectable (tests use short
/// ones). `connect_timeout` covers the dial, opening the control stream,
/// sending the `Hello` and reading the **first** reply — dial plus handshake
/// together, as before. If that first reply is `Authorizing`,
/// `on_authorizing` runs once and `authorize_wait` bounds the wait for the
/// second reply; its expiry closes the connection and comes back as
/// [`ConnectError::AuthorizeTimeout`].
// The signature is the plan's: node, ticket, caps, permission, pins and the
// two bounds plus the callback — one over clippy's default count.
#[allow(clippy::too_many_arguments)]
pub async fn connect_controller_within(
    node: &NodeEndpoint,
    ticket: &Ticket,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    connect_timeout: Duration,
    authorize_wait: Duration,
    on_authorizing: impl FnOnce() + Send,
) -> Result<ControllerSession, ConnectError> {
    // Expiry is checked before any network activity: an expired ticket never
    // dials.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TicketError::Clock)?
        .as_millis() as u64;
    if ticket.is_expired(now_ms) {
        return Err(ConnectError::Expired);
    }
    dial_and_handshake(
        node,
        ticket,
        caps,
        permission,
        pins,
        connect_timeout,
        authorize_wait,
        on_authorizing,
    )
    .await
}

/// The dial, identity check and `Hello` exchange. The dial through the first
/// reply share one deadline, taken before dialing; waiting out the remote's
/// user prompt is bounded by `authorize_wait` on its own.
#[allow(clippy::too_many_arguments)]
async fn dial_and_handshake(
    node: &NodeEndpoint,
    ticket: &Ticket,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    connect_timeout: Duration,
    authorize_wait: Duration,
    on_authorizing: impl FnOnce() + Send,
) -> Result<ControllerSession, ConnectError> {
    let deadline = tokio::time::Instant::now() + connect_timeout;
    let first = tokio::time::timeout_at(deadline, async {
        let conn = node
            .endpoint
            .connect(ticket.addr.clone(), ALPN)
            .await
            .map_err(|e| ConnectError::Transport(e.to_string()))?;

        // Identity pinning before anything is said on the wire: a machine whose
        // public key changed since the last visit is not talked to at all.
        if let Some((store, label)) = pins
            && store.check(label, &conn.remote_id())? == PinCheck::Changed
        {
            let pinned = store.stored_key(label)?.unwrap_or_default();
            conn.close(0u32.into(), b"");
            return Err(ConnectError::IdentityChanged {
                pinned,
                presented: key_string(&conn.remote_id()),
            });
        }

        let (mut send, mut recv) = match conn.open_bi().await {
            Ok(streams) => streams,
            Err(e) => {
                conn.close(0u32.into(), b"");
                return Err(ConnectError::Transport(e.to_string()));
            }
        };

        let hello = ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            token: ticket.token,
            capabilities: caps,
            permission,
        };
        if let Err(e) = write_control(&mut send, &hello).await {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Transport(e.to_string()));
        }

        match read_reply(&mut recv).await {
            Ok(reply) => Ok((conn, send, recv, reply)),
            Err(e) => {
                conn.close(0u32.into(), b"");
                Err(e)
            }
        }
    })
    .await;
    let (conn, send, mut recv, reply) = match first {
        Ok(Ok(parts)) => parts,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(ConnectError::Timeout),
    };

    // `Authorizing` means the controlled side is asking its user. Tell the
    // caller, then wait for the real answer under its own bound: `Busy` and
    // the handshake-phase rejects (token, version, codec) never come behind
    // `Authorizing`, so whatever lands here ends the handshake either way.
    let reply = if reply == ControlMessage::Authorizing {
        on_authorizing();
        match tokio::time::timeout(authorize_wait, read_reply(&mut recv)).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(e)) => {
                conn.close(0u32.into(), b"");
                return Err(e);
            }
            Err(_) => {
                conn.close(0u32.into(), b"");
                return Err(ConnectError::AuthorizeTimeout);
            }
        }
    } else {
        reply
    };

    let (version, display, codec_byte, width, height, granted) = match reply {
        ControlMessage::Welcome {
            version,
            display,
            codec,
            width,
            height,
            granted,
        } => (version, display, codec, width, height, granted),
        ControlMessage::Busy => {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Busy);
        }
        ControlMessage::Reject { reason } => {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Rejected(reason));
        }
        other => {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Handshake(format!(
                "unexpected handshake reply: {other:?}"
            )));
        }
    };
    if version != PROTOCOL_VERSION {
        conn.close(0u32.into(), b"");
        return Err(ConnectError::Handshake(format!(
            "the remote speaks protocol version {version}, this build speaks {PROTOCOL_VERSION}"
        )));
    }
    let Some(codec) = Codec::from_u8(codec_byte) else {
        conn.close(0u32.into(), b"");
        return Err(ConnectError::Handshake(format!(
            "the remote announced unknown codec {codec_byte}"
        )));
    };

    // First successful visit under this label: remember the key so later
    // visits can detect a change.
    if let Some((store, label)) = pins
        && store.check(label, &conn.remote_id())? == PinCheck::New
    {
        store.remember(label, &conn.remote_id())?;
    }

    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (broadcast_tx, _) = broadcast::channel(CONTROL_QUEUE);
    let (frame_tx, frame_rx) = mpsc::channel(FRAME_QUEUE);
    let (clipboard_tx, clipboard_rx) = mpsc::channel(CLIPBOARD_QUEUE);
    let clock = Arc::new(Mutex::new(ClockSync::default()));
    tokio::spawn(read_task(recv, clock.clone(), broadcast_tx.clone()));
    tokio::spawn(write_task(control_rx, send));
    tokio::spawn(clock_task(control_tx.clone()));
    tokio::spawn(uni_dispatcher(conn.clone(), frame_tx, clipboard_tx));

    Ok(ControllerSession {
        // Keep an endpoint handle for as long as the session lives: dropping
        // the last one closes the endpoint and every connection on it.
        endpoint: node.endpoint.clone(),
        conn,
        welcome: Welcome {
            version,
            display,
            codec,
            width,
            height,
            granted,
        },
        control_tx,
        broadcast_tx,
        clock,
        frame_rx: tokio::sync::Mutex::new(frame_rx),
        clipboard_rx: tokio::sync::Mutex::new(clipboard_rx),
        input_open: AtomicBool::new(false),
    })
}

/// Reads the first decodable control message, skipping up to
/// [`MAX_UNKNOWN_REPLIES`] unknown ones.
async fn read_reply(recv: &mut RecvStream) -> Result<ControlMessage, ConnectError> {
    let mut unknown = 0u32;
    loop {
        match read_control(recv).await {
            Ok(msg) => return Ok(msg),
            Err(ControlReadError::Unknown) => {
                unknown += 1;
                if unknown > MAX_UNKNOWN_REPLIES {
                    return Err(ConnectError::Handshake(format!(
                        "no handshake reply after skipping {MAX_UNKNOWN_REPLIES} unknown messages"
                    )));
                }
            }
            Err(e) => return Err(ConnectError::Transport(e.to_string())),
        }
    }
}

/// A public key in the exact JSON string form the pin file keeps.
fn key_string(id: &EndpointId) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

/// Control receive loop: measures every `Pong` into the clock filter and fans
/// everything else out to subscribers. Ends with a log line on any stream
/// error.
async fn read_task(
    mut recv: RecvStream,
    clock: Arc<Mutex<ClockSync>>,
    broadcast_tx: broadcast::Sender<ControlMessage>,
) {
    loop {
        match read_control(&mut recv).await {
            Ok(ControlMessage::Pong { t1, t2, t3 }) => {
                if let Ok(sample) = estimate_offset(t1, t2, t3, monotonic_ns()) {
                    let mut sync = clock.lock().unwrap_or_else(PoisonError::into_inner);
                    sync.update(sample);
                }
            }
            // Send errors only mean nobody subscribed; keep reading.
            Ok(msg) => {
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
/// Control outranks the ordinary video frames, on this side too: a `Ping`
/// must not queue behind them.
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

/// Clock task: sends one `Ping` per tick — the first tick fires immediately —
/// until the writer is gone.
async fn clock_task(control_tx: mpsc::Sender<ControlMessage>) {
    let mut ticker = tokio::time::interval(PING_INTERVAL);
    loop {
        ticker.tick().await;
        if control_tx
            .send(ControlMessage::Ping { t1: monotonic_ns() })
            .await
            .is_err()
        {
            break;
        }
    }
}

/// The uni-stream dispatcher: accepts every unidirectional stream the
/// controlled machine opens and routes it by its kind byte — video frames to
/// [`next_frame_stream`](ControllerSession::next_frame_stream)'s queue,
/// clipboard messages to
/// [`next_clipboard`](ControllerSession::next_clipboard)'s queue, and every
/// other kind stopped and skipped. `accept_uni` failing means the connection
/// is finished: the task ends, its senders drop with it, and both queues
/// report `None` from then on.
async fn uni_dispatcher(
    conn: Connection,
    frame_tx: mpsc::Sender<FrameStream>,
    clipboard_tx: mpsc::Sender<ClipboardMessage>,
) {
    loop {
        let mut recv = match conn.accept_uni().await {
            Ok(recv) => recv,
            // The connection is finished; no more streams will come.
            Err(_) => return,
        };
        let mut kind = [0u8; 1];
        // A stream that ends before its kind byte carries nothing; skip.
        if recv.read_exact(&mut kind).await.is_err() {
            continue;
        }
        if kind[0] == StreamKind::Video as u8 {
            let mut bytes = [0u8; FRAME_HEADER_LEN];
            if recv.read_exact(&mut bytes).await.is_err() {
                warn!("a video stream ended before its frame header");
                continue;
            }
            let header = match FrameHeader::decode(&bytes) {
                Ok(header) => header,
                Err(e) => {
                    warn!(error = %e, "a video stream carried an undecodable frame header");
                    let _ = recv.stop(0u32.into());
                    continue;
                }
            };
            if header.payload_len > MAX_PAYLOAD_LEN {
                // Forged or broken header: allocating the declared size would
                // hand the peer control over our memory. Stop this stream and
                // keep going — each frame is its own stream, so skipping
                // cannot desynchronise anything.
                warn!(
                    seq = header.seq,
                    payload_len = header.payload_len,
                    "refusing a frame whose payload_len exceeds {MAX_PAYLOAD_LEN}"
                );
                let _ = recv.stop(0u32.into());
                continue;
            }
            // Waiting here when the receiver pipeline is not taking frames
            // keeps the backpressure where it was before the dispatcher.
            if frame_tx.send(FrameStream { header, recv }).await.is_err() {
                return;
            }
        } else if kind[0] == StreamKind::Clipboard as u8 {
            match read_clipboard(&mut recv).await {
                Ok(msg) => match clipboard_tx.try_send(msg) {
                    Ok(()) => {}
                    // The session (and with it the queue) is gone.
                    Err(mpsc::error::TrySendError::Closed(_)) => return,
                    // Queue full: drop the message instead of waiting —
                    // the clipboard must never hold up video.
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        warn!("the clipboard queue is full; dropping a message");
                    }
                },
                Err(e) => {
                    warn!(error = %e, "reading a clipboard message failed");
                    let _ = recv.stop(0u32.into());
                }
            }
        } else {
            debug!(kind = kind[0], "stopping a stream of an unknown kind");
            let _ = recv.stop(0u32.into());
        }
    }
}

/// The controller's input writer: owns the input stream and drains the
/// [`InputSender`]'s queue onto it. Absolute mouse moves go as datagrams
/// when `moves_on_datagrams` is set and as stream frames otherwise; moves
/// less than [`MOVE_COALESCE`] apart are coalesced into the latest one. Any
/// other event first flushes a pending move (so the stream keeps event
/// order), then goes out itself; `ReleaseAll` throws the pending move away
/// instead of flushing it and goes out at once.
///
/// Exit paths: the connection ends (`conn.closed()` — dropping the queue
/// makes every [`InputSender::send`] report [`SessionError::Closed`]), a
/// stream write fails, or the last sender is dropped (finish the stream).
/// Datagram send failures never end the task: datagrams are allowed to
/// drop, the first one is warned about.
async fn input_writer(
    mut rx: mpsc::UnboundedReceiver<InputEvent>,
    mut send: SendStream,
    conn: Connection,
    moves_on_datagrams: bool,
) {
    // When the last move of this session actually went out; the coalescing
    // window is measured against it, not against a pending move's arrival.
    let mut last_move_sent: Option<tokio::time::Instant> = None;
    // A move inside the coalescing window, waiting for its deadline.
    let mut pending: Option<InputEvent> = None;
    // Mouse-move datagrams the connection refused, for the warn-once log.
    let mut datagram_drops: u64 = 0;
    loop {
        // The coalesce deadline, counted from the last sent move — enabled
        // (only) while a move is pending.
        let deadline = match (&pending, last_move_sent) {
            (Some(_), Some(sent)) => Some(sent + MOVE_COALESCE),
            _ => None,
        };
        tokio::select! {
            event = rx.recv() => match event {
                Some(event) => {
                    if let InputKind::MouseMove { .. } = event.kind {
                        let now = tokio::time::Instant::now();
                        let due = match last_move_sent {
                            // This session's first move goes out at once.
                            None => true,
                            Some(sent) => now.duration_since(sent) >= MOVE_COALESCE,
                        };
                        if due {
                            if send_move(
                                &event,
                                &mut send,
                                &conn,
                                moves_on_datagrams,
                                &mut datagram_drops,
                            )
                            .await
                            .is_err()
                            {
                                return;
                            }
                            last_move_sent = Some(now);
                        } else {
                            // Too close to the last one: hold it back,
                            // superseding any earlier pending move.
                            pending = Some(event);
                        }
                    } else if matches!(event.kind, InputKind::ReleaseAll) {
                        // Release everything now. A pending move would
                        // re-apply a position the user is leaving, so drop it.
                        pending = None;
                        if write_input(&mut send, &event).await.is_err() {
                            warn!("writing an input frame failed; ending the input writer");
                            return;
                        }
                    } else {
                        // Keep the stream in event order: the held move goes
                        // out before the event that follows it.
                        if let Some(moved) = pending.take() {
                            if send_move(
                                &moved,
                                &mut send,
                                &conn,
                                moves_on_datagrams,
                                &mut datagram_drops,
                            )
                            .await
                            .is_err()
                            {
                                return;
                            }
                            last_move_sent = Some(tokio::time::Instant::now());
                        }
                        if write_input(&mut send, &event).await.is_err() {
                            warn!("writing an input frame failed; ending the input writer");
                            return;
                        }
                    }
                }
                // Every sender is gone: finish the stream and end.
                None => {
                    if let Err(e) = send.finish() {
                        debug!(error = %e, "finishing the input stream failed");
                    }
                    return;
                }
            },
            _ = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                // The coalesce window is over: send the latest held move.
                if let Some(moved) = pending.take() {
                    if send_move(
                        &moved,
                        &mut send,
                        &conn,
                        moves_on_datagrams,
                        &mut datagram_drops,
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                    last_move_sent = Some(tokio::time::Instant::now());
                }
            },
            // The connection ended: drop the queue so `InputSender::send`
            // reports `Closed`, then end.
            _ = conn.closed() => return,
        }
    }
}

/// Sends one mouse move on its chosen path: as a datagram when that is what
/// the session picked — one the connection refuses is logged and dropped,
/// datagrams are lossy by design — or as one input frame on the stream,
/// where a write error is fatal to the writer. `datagram_drops` counts the
/// refused datagrams: the first one (and then every hundredth, like the
/// input run's other repeated-failure logs) is worth a `warn!` — e.g. the
/// connection's `max_datagram_size` shrank below one mouse-move datagram
/// mid-session — while the rest stay `debug`.
async fn send_move(
    event: &InputEvent,
    send: &mut SendStream,
    conn: &Connection,
    moves_on_datagrams: bool,
    datagram_drops: &mut u64,
) -> Result<(), WriteError> {
    if moves_on_datagrams && let InputKind::MouseMove { x, y } = event.kind {
        let bytes = encode_move_datagram(event.seq, event.t_ns, x, y);
        if let Err(e) = conn.send_datagram(Bytes::copy_from_slice(&bytes)) {
            *datagram_drops += 1;
            if *datagram_drops == 1 || (*datagram_drops).is_multiple_of(100) {
                warn!(
                    error = %e,
                    dropped = *datagram_drops,
                    seq = event.seq,
                    "the connection refused a mouse-move datagram"
                );
            } else {
                debug!(error = %e, seq = event.seq, "dropping a mouse-move datagram");
            }
        }
        return Ok(());
    }
    write_input(send, event).await
}

/// Options for [`ControllerSession::open_input_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputOptions {
    /// Absolute mouse moves travel as datagrams when the connection's
    /// `max_datagram_size` can carry one (datagrams are lossy by design);
    /// `false` puts every event, moves included, on the input stream in
    /// order — tests use this to assert exact sequences.
    pub moves_on_datagrams: bool,
}

impl Default for InputOptions {
    fn default() -> Self {
        Self {
            moves_on_datagrams: true,
        }
    }
}

/// The controller's end of the input channel, handed out by
/// [`ControllerSession::open_input`]. Clone it for every producer; `send`
/// never blocks (the UI thread calls it) and never panics — a session that
/// is gone, or whose input writer has ended, comes back as
/// [`SessionError::Closed`].
#[derive(Clone, Debug)]
pub struct InputSender {
    tx: mpsc::UnboundedSender<InputEvent>,
}

impl InputSender {
    /// Queues one input event for the input writer task.
    pub fn send(&self, event: InputEvent) -> Result<(), SessionError> {
        self.tx.send(event).map_err(|_| SessionError::Closed)
    }
}

/// An established connection to a controlled machine.
#[derive(Debug)]
pub struct ControllerSession {
    /// Keeps the endpoint (and with it the connection) alive; never read,
    /// dropped together with the session.
    #[allow(dead_code)]
    endpoint: Endpoint,
    conn: Connection,
    welcome: Welcome,
    /// Outgoing control messages, drained by the writer task.
    control_tx: mpsc::Sender<ControlMessage>,
    /// Fan-out of incoming control messages, filled by the reader task.
    broadcast_tx: broadcast::Sender<ControlMessage>,
    clock: Arc<Mutex<ClockSync>>,
    /// Video streams queued by the uni dispatcher, taken one at a time by
    /// [`next_frame_stream`](Self::next_frame_stream).
    frame_rx: tokio::sync::Mutex<mpsc::Receiver<FrameStream>>,
    /// Clipboard messages queued by the uni dispatcher, taken one at a time
    /// by [`next_clipboard`](Self::next_clipboard).
    clipboard_rx: tokio::sync::Mutex<mpsc::Receiver<ClipboardMessage>>,
    /// Guards the session's one input stream
    /// ([`open_input_with`](Self::open_input_with)).
    input_open: AtomicBool,
}

impl ControllerSession {
    /// The controlled machine's node id, as presented in the TLS handshake
    /// (`conn.remote_id()`): who is connected on the far end of this session.
    pub fn remote_id(&self) -> EndpointId {
        self.conn.remote_id()
    }

    /// What the controlled machine announced in its `Welcome`.
    pub fn welcome(&self) -> Welcome {
        self.welcome.clone()
    }

    /// The permission the controlled side granted — the controller goes by
    /// this, not by what it asked for: its user may have downgraded the
    /// prompt (a control request can come back view-only).
    pub fn permission(&self) -> u8 {
        self.welcome.granted
    }

    /// Queues a control message for the controlled machine.
    pub async fn send_control(&self, msg: ControlMessage) -> Result<(), SessionError> {
        self.control_tx
            .send(msg)
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// Subscribes to the control messages the controlled machine sends
    /// (everything except `Pong`, which feeds the clock).
    pub fn subscribe_control(&self) -> broadcast::Receiver<ControlMessage> {
        self.broadcast_tx.subscribe()
    }

    /// Opens a raw unidirectional stream whose first byte is `kind`. The
    /// bare test-and-diagnostic path, mirroring the controlled side's
    /// `open_raw_uni`; the product input stream (Task 4's `open_input`) goes
    /// through its own typed helper instead.
    pub async fn open_raw_uni(&self, kind: u8) -> Result<SendStream, SessionError> {
        let mut send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        send.write_all(&[kind])
            .await
            .map_err(|e| SessionError::Write(e.to_string()))?;
        Ok(send)
    }

    /// Sends one unreliable datagram. Mouse moves go this way (they are
    /// lossy by design); anything larger than the connection currently
    /// accommodates comes back as [`SessionError::Write`].
    pub fn send_raw_datagram(&self, data: Bytes) -> Result<(), SessionError> {
        self.conn
            .send_datagram(data)
            .map_err(|e| SessionError::Write(e.to_string()))
    }

    /// Opens the input stream with the default options and hands out its
    /// [`InputSender`].
    pub async fn open_input(&self) -> Result<InputSender, SessionError> {
        self.open_input_with(InputOptions::default()).await
    }

    /// Opens the session's one input stream at [`priority::HIGH`] and hands
    /// out an [`InputSender`] writing to it. A session whose granted
    /// permission is not [`permission::CONTROL`] is refused here, inside the
    /// core, before any stream is opened — the controlled side stops
    /// view-only input streams on its own, but the sending side does not get
    /// to open them in the first place. A second attempt on the same session
    /// is refused with [`SessionError::Open`]; a failed open (the connection
    /// broke mid-call) does not count as "already open" and can be retried.
    /// With `opts.moves_on_datagrams` (the default) absolute mouse moves
    /// travel as datagrams whenever the connection's `max_datagram_size` can
    /// carry one, and on the stream otherwise; a writer task drains the
    /// queue onto the wire, coalescing moves that arrive less than
    /// [`MOVE_COALESCE`] apart.
    pub async fn open_input_with(&self, opts: InputOptions) -> Result<InputSender, SessionError> {
        if self.permission() != permission::CONTROL {
            return Err(SessionError::Open(
                "a view-only session does not send input".into(),
            ));
        }
        if self
            .input_open
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return Err(SessionError::Open(
                "the input stream is already open".into(),
            ));
        }
        let mut send = match self.conn.open_uni().await {
            Ok(send) => send,
            // A failed open is not "already open": release the one-shot flag
            // so a retry takes the same path again.
            Err(e) => {
                self.input_open.store(false, Ordering::Relaxed);
                return Err(SessionError::Open(e.to_string()));
            }
        };
        priority::apply(&send, priority::HIGH);
        if let Err(e) = send.write_all(&[StreamKind::Input as u8]).await {
            // Same as above: without the kind byte the stream never opened,
            // so the flag is released.
            self.input_open.store(false, Ordering::Relaxed);
            return Err(SessionError::Write(e.to_string()));
        }
        let moves_on_datagrams = opts.moves_on_datagrams
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|max| max >= MOVE_DATAGRAM_LEN);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(input_writer(
            rx,
            send,
            self.conn.clone(),
            moves_on_datagrams,
        ));
        Ok(InputSender { tx })
    }

    /// Sends one clipboard message to the controlled machine on its own
    /// [`priority::LOW`] stream — the kind byte, one frame, finished, the
    /// same one-message-per-stream shape the controlled side uses. A session
    /// whose granted permission is not [`permission::CONTROL`] is refused
    /// before any stream is opened, mirroring the controlled side's refusal.
    /// Clipboard never outranks video, so a slow message cannot delay a
    /// frame.
    pub async fn send_clipboard(&self, msg: &ClipboardMessage) -> Result<(), SessionError> {
        if self.permission() != permission::CONTROL {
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
            .map_err(|e| SessionError::Write(e.to_string()))?;
        write_clipboard(&mut send, msg)
            .await
            .map_err(|e| SessionError::Write(e.to_string()))?;
        if let Err(e) = send.finish() {
            debug!(error = %e, "finishing the clipboard stream failed");
        }
        Ok(())
    }

    /// Waits for the next clipboard message from the controlled machine;
    /// `None` once the session is over.
    pub async fn next_clipboard(&self) -> Option<ClipboardMessage> {
        self.clipboard_rx.lock().await.recv().await
    }

    /// Tells the controlled machine whether this controller syncs the
    /// clipboard. A view-only session is refused before the message is
    /// queued — it has no clipboard stream to sync.
    pub async fn set_clipboard_sync(&self, enabled: bool) -> Result<(), SessionError> {
        if self.permission() != permission::CONTROL {
            return Err(SessionError::Open(
                "a view-only session does not sync the clipboard".into(),
            ));
        }
        self.send_control(ControlMessage::SetClipboardSync { enabled })
            .await
    }

    /// Waits for the next per-frame video stream and returns it together with
    /// its already-decoded frame header.
    ///
    /// The queue is filled by the uni dispatcher, which accepts every
    /// unidirectional stream the controlled machine opens and routes it by
    /// its kind byte: video streams are queued here, clipboard messages go
    /// to [`next_clipboard`](Self::next_clipboard), and every other kind
    /// (known kinds included) is stopped and skipped there. When the
    /// connection is finished the dispatcher ends and this returns
    /// `Ok(None)`.
    pub async fn next_frame_stream(&self) -> Result<Option<FrameStream>, SessionError> {
        Ok(self.frame_rx.lock().await.recv().await)
    }

    /// The current clock view: latest filtered offset and best round trip.
    pub fn clock(&self) -> ClockView {
        let sync = self.clock.lock().unwrap_or_else(PoisonError::into_inner);
        ClockView {
            offset_ns: sync.offset_ns(),
            rtt_ns: sync.rtt_ns(),
        }
    }

    /// The connection's own numbers: which kind of path is selected, its
    /// round-trip time, and the transport's lost fraction. The path is the
    /// one [`Connection::paths`] reports as selected, else the first; with
    /// no open path at all the kind is [`PathKind::Unknown`]. Reading
    /// statistics changes no state, so this may be called from any thread at
    /// any rate.
    pub fn connection_info(&self) -> ConnectionInfo {
        let paths = self.conn.paths();
        let selected = paths
            .iter()
            .find(|path| path.is_selected())
            .or_else(|| paths.iter().next());
        let (path, rtt_ms) = match selected {
            None => (PathKind::Unknown, None),
            Some(path) => {
                let kind = if path.is_relay() {
                    PathKind::Relay
                } else if path.is_ip() {
                    PathKind::Direct
                } else {
                    PathKind::Unknown
                };
                (kind, Some(path.rtt().as_secs_f64() * 1000.0))
            }
        };
        let stats = self.conn.stats();
        let lost_fraction = if stats.sent_packets == 0 {
            None
        } else {
            Some(stats.lost_packets as f32 / stats.sent_packets as f32)
        };
        ConnectionInfo {
            path,
            rtt_ms,
            lost_fraction,
        }
    }

    /// Completes when the controlled machine closes the connection (or the
    /// connection is lost).
    pub async fn wait_closed(&self) {
        self.conn.closed().await;
    }
}

/// One received video frame: the decoded header plus the stream carrying the
/// payload.
#[derive(Debug)]
pub struct FrameStream {
    pub header: FrameHeader,
    pub recv: RecvStream,
}

impl FrameStream {
    /// Reads the whole payload, giving up at `deadline`.
    ///
    /// A late frame stops its stream, so the writer learns it can skip ahead
    /// to the next frame.
    pub async fn read_payload(self, deadline: Instant) -> Result<Vec<u8>, FrameReadError> {
        // Second line of defence behind `next_frame_stream`'s cap: refuse
        // before allocating, never trust the header alone.
        if self.header.payload_len > MAX_PAYLOAD_LEN {
            return Err(FrameReadError::Read(format!(
                "payload_len {} exceeds MAX_PAYLOAD_LEN ({MAX_PAYLOAD_LEN})",
                self.header.payload_len
            )));
        }
        let mut recv = self.recv;
        let mut payload = vec![0u8; self.header.payload_len as usize];
        match tokio::time::timeout_at(deadline.into(), recv.read_exact(&mut payload)).await {
            Ok(Ok(())) => Ok(payload),
            Ok(Err(ReadExactError::ReadError(ReadError::Reset(_)))) => Err(FrameReadError::Stopped),
            Ok(Err(ReadExactError::FinishedEarly(_)))
            | Ok(Err(ReadExactError::ReadError(ReadError::ConnectionLost(_)))) => {
                Err(FrameReadError::Closed)
            }
            Ok(Err(ReadExactError::ReadError(e))) => Err(FrameReadError::Read(e.to_string())),
            Err(_) => {
                let _ = recv.stop(0u32.into());
                Err(FrameReadError::Late)
            }
        }
    }

    /// Gives up on this frame immediately, telling the writer to stop.
    pub fn abandon(self) {
        let mut recv = self.recv;
        let _ = recv.stop(0u32.into());
    }
}

/// Everything that can go wrong while reading one frame payload.
#[derive(Debug, thiserror::Error)]
pub enum FrameReadError {
    #[error("the frame did not arrive before its deadline")]
    Late,
    #[error("stopped by the writer")]
    Stopped,
    #[error("the connection is closed")]
    Closed,
    #[error("read failed: {0}")]
    Read(String),
}
