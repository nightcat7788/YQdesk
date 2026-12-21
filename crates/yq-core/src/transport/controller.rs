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
//! messages onto the wire, and a third sends one `Ping` per
//! [`PING_INTERVAL`]. Video frames arrive as one unidirectional stream per
//! frame, handed out via [`ControllerSession::next_frame_stream`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use iroh::endpoint::{Connection, ReadError, ReadExactError, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, warn};

use crate::clock::{ClockSync, estimate_offset, monotonic_ns};
use crate::pin::{PinCheck, PinError, PinStore};
use crate::protocol::{
    ALPN, Capabilities, Codec, ControlMessage, ControlReadError, DisplayInfo, FRAME_HEADER_LEN,
    FrameHeader, PROTOCOL_VERSION, RejectReason, StreamKind, read_control, write_control,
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
    let clock = Arc::new(Mutex::new(ClockSync::default()));
    tokio::spawn(read_task(recv, clock.clone(), broadcast_tx.clone()));
    tokio::spawn(write_task(control_rx, send));
    tokio::spawn(clock_task(control_tx.clone()));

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

    /// Waits for the next per-frame video stream and returns it together with
    /// its already-decoded frame header.
    ///
    /// Streams whose first byte is not the `Video` kind (known kinds
    /// included) are stopped and skipped. A connection error means the
    /// connection is finished, reported as `Ok(None)`.
    pub async fn next_frame_stream(&self) -> Result<Option<FrameStream>, SessionError> {
        loop {
            let mut recv = match self.conn.accept_uni().await {
                Ok(recv) => recv,
                // The connection is finished; no more streams will come.
                Err(_) => return Ok(None),
            };
            let mut kind = [0u8; 1];
            // A stream that ends before its kind byte carries nothing; skip.
            if recv.read_exact(&mut kind).await.is_err() {
                continue;
            }
            if kind[0] != StreamKind::Video as u8 {
                let _ = recv.stop(0u32.into());
                continue;
            }
            let mut bytes = [0u8; FRAME_HEADER_LEN];
            recv.read_exact(&mut bytes)
                .await
                .map_err(|_| SessionError::Closed)?;
            let header = FrameHeader::decode(&bytes)
                .map_err(|e| SessionError::Open(format!("frame header: {e}")))?;
            if header.payload_len > MAX_PAYLOAD_LEN {
                // Forged or broken header: allocating the declared size would
                // hand the peer control over our memory. Stop this stream and
                // keep waiting — each frame is its own stream, so skipping
                // cannot desynchronise anything.
                warn!(
                    seq = header.seq,
                    payload_len = header.payload_len,
                    "refusing a frame whose payload_len exceeds {MAX_PAYLOAD_LEN}"
                );
                let _ = recv.stop(0u32.into());
                continue;
            }
            return Ok(Some(FrameStream { header, recv }));
        }
    }

    /// The current clock view: latest filtered offset and best round trip.
    pub fn clock(&self) -> ClockView {
        let sync = self.clock.lock().unwrap_or_else(PoisonError::into_inner);
        ClockView {
            offset_ns: sync.offset_ns(),
            rtt_ns: sync.rtt_ns(),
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
