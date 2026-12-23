//! The controller side of a session: dial a controlled machine from a ticket,
//! verify its reply, pin its identity, keep the clock estimate alive.
//!
//! [`connect_controller`] refuses an expired ticket before touching the
//! network, then within [`CONNECT_TIMEOUT`] dials the ticket's address,
//! checks the pinned public key, and performs the `Hello` exchange: only a
//! `Welcome` with the current protocol version starts a session; `Busy`,
//! `Reject` and everything else close the connection and come back as errors.
//! Right after its `Hello` the controller announces the optional features it
//! speaks ([`ControlMessage::Features`]), and records the controlled side's
//! announcement — read through [`ControllerSession::peer_features`] — when
//! it arrives.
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
//! [`ControllerSession::next_clipboard`], file streams (while the peer has
//! announced `FEATURE_FILE_TRANSFER`) for
//! [`ControllerSession::next_file_stream`], and unknown kinds are stopped. On
//! the controller's own sending side,
//! [`ControllerSession::open_input`] hands out an [`InputSender`] whose
//! events go to a [`priority::HIGH`] input stream — absolute mouse moves as
//! datagrams when the peer supports them — and
//! [`ControllerSession::send_clipboard`] pushes one clipboard message per
//! [`priority::LOW`] stream.
//!
//! [`connect_controller_addr`] is the same exchange without a ticket — the
//! directory / LAN / short-id flow: the `Hello` carries the all-zero
//! "no ticket" token and there is no expiry check. When the controlled
//! side's ladder answers a `PasswordChallenge`, a supplied
//! [`PasswordInput`] (a verification code or the fixed password) is proven
//! round by round with a proof from [`crate::auth`] — at most
//! [`PASSWORD_ATTEMPTS`] rounds, the mirror of the controlled side's bound;
//! without one, the connect ends with [`ConnectError::PasswordRequired`] so
//! the caller can ask its user and try again. The pin protection is the
//! ticket path's, word for word: the remote's node id is checked against
//! the pin store right after the (already authenticated) QUIC handshake and
//! before anything is sent, so a directory that points at the wrong machine
//! is refused with [`ConnectError::IdentityChanged`] and no proof is ever
//! computed.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use iroh::endpoint::{Connection, ReadError, ReadExactError, RecvStream, SendStream, WriteError};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, warn};

use crate::auth::{compute_proof, proof_key};
use crate::clock::{ClockSync, estimate_offset, monotonic_ns};
use crate::pin::{PinCheck, PinError, PinStore};
use crate::protocol::{
    ALPN, Capabilities, ClipboardMessage, Codec, ControlMessage, ControlReadError, DisplayEntry,
    DisplayInfo, FEATURE_FILE_TRANSFER, FRAME_HEADER_LEN, FrameHeader, InputEvent, InputKind,
    MOVE_DATAGRAM_LEN, PROTOCOL_VERSION, PeerFeatures, RejectReason, SHARD_HEADER_LEN, ShardHeader,
    StreamKind, encode_move_datagram, our_features, permission, read_clipboard, read_control,
    write_clipboard, write_control, write_input,
};
use crate::ticket::{Ticket, TicketError};
use crate::transport::NodeEndpoint;
use crate::transport::controlled::{SessionError, ZERO_TOKEN};
use crate::transport::priority;

/// How long [`connect_controller`] may spend on the dial and the handshake.
/// The address path's challenge rounds spend Argon2id inside this bound
/// (three rounds, about a second per derivation in a debug build under
/// load), so there a wrong-code exchange can hit this 10 s before the
/// controlled side's 15 s handshake bound and surface as
/// [`ConnectError::Timeout`] where a release build returns
/// `Rejected(Unauthorized)` — typed and hang-free either way (Task 5's
/// review, S1).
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

/// How many challenge rounds the controller answers on one connect — the
/// mirror of the controlled side's
/// [`MAX_PASSWORD_ATTEMPTS`](crate::transport::controlled::MAX_PASSWORD_ATTEMPTS):
/// three chances cover the temporary code's salt, the fixed password's salt
/// and one typo. A peer that keeps challenging past this bound is broken or
/// hostile; the connect ends instead of computing forever.
pub const PASSWORD_ATTEMPTS: u32 = 3;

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

/// Queue capacity for file streams between the uni dispatcher and
/// [`ControllerSession::next_file_stream`]. A stream that arrives into a full
/// queue is stopped instead of parking the dispatcher — the receiver is not
/// taking files right now, and files must never hold up video.
const FILE_STREAM_QUEUE: usize = 16;

/// How long the uni dispatcher waits for one stream's header bytes — the
/// kind byte, or a video frame's header. Headers are tiny, so a few seconds
/// is far more than any live sender needs, and short enough that one silent
/// stream cannot park stream routing for more than that.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the spawned clipboard reader may spend on one whole clipboard
/// message. A legitimate message can be a megabyte ([`CLIPBOARD_MAX_LEN`])
/// on a slow link, so this must be generous — about a minute — or a real
/// message would be cut in half; a total bound is wrong for the tiny headers
/// above precisely because they are tiny, and right here only because it is
/// generous.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(60);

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
    #[error("the remote requires a verification code")]
    PasswordRequired,
}

impl ConnectError {
    /// Whether time can heal this failure, so the session supervisor may
    /// retry it (ruling R-2A-22): only silence ([`ConnectError::Timeout`])
    /// and a broken path ([`ConnectError::Transport`]) are transient. Every
    /// other variant is an answer — from the peer (a refusal, a busy remote,
    /// an expired ticket), from the user (a cancelled pin alert, an
    /// unanswered prompt), or from a store (the pin file) — and an answer
    /// does not change by being asked again every few seconds, so the
    /// supervisor ends supervision with [`SessionEvent::GivenUp`] instead.
    pub fn is_transient(&self) -> bool {
        matches!(self, ConnectError::Timeout | ConnectError::Transport(_))
    }
}

/// The verification code the caller answers a `PasswordChallenge` with — a
/// temporary code or the fixed access password. The code is a local secret
/// (ruling R-2A-3: it reaches this function as an argument from the app,
/// never from a file, a command line or the environment), so `Debug` is
/// hand-written and prints `<redacted>`; `Display` is deliberately not
/// implemented, and nothing here ever logs the value.
pub struct PasswordInput(String);

impl PasswordInput {
    /// Wraps the code the caller collected from its user.
    pub fn new(code: String) -> Self {
        Self(code)
    }

    /// The code itself — for computing a proof and nothing else. Never log
    /// it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Hand-written `Debug`: a derived one would print the code — a live
/// secret — into any log line or error dump that ever carries it.
impl std::fmt::Debug for PasswordInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PasswordInput").field(&"<redacted>").finish()
    }
}

/// What the dial aims at: a ticket's address — the pairing flow, whose
/// `Hello` carries the ticket's token and whose expiry the caller checked
/// before dialing — or a directory / LAN / short-id address, which has no
/// ticket: the all-zero `Hello` token and no expiry check.
enum DialTarget<'a> {
    Ticket(&'a Ticket),
    Addr(&'a EndpointAddr),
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
        our_features(),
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
        our_features(),
    )
    .await
}

/// [`connect_controller`] with the knobs tests inject: both bounds (tests
/// use short ones) and `announce_features`, the flags this side sends in its
/// `ControlMessage::Features` — the product entry points pass
/// [`our_features`], tests pass chosen flags to see what each end makes of
/// the other's announcement. `connect_timeout` covers the dial, opening the
/// control stream, sending the `Hello` and reading the **first** reply —
/// dial plus handshake together, as before. If that first reply is
/// `Authorizing`, `on_authorizing` runs once and `authorize_wait` bounds the
/// wait for the second reply; its expiry closes the connection and comes
/// back as [`ConnectError::AuthorizeTimeout`].
// The signature is the plan's: node, ticket, caps, permission, pins and the
// two bounds plus the callback and the announced features — over clippy's
// default count.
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
    announce_features: u64,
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
        DialTarget::Ticket(ticket),
        caps,
        permission,
        pins,
        None,
        connect_timeout,
        authorize_wait,
        on_authorizing,
        announce_features,
    )
    .await
}

/// Connects to a controlled machine by its address — the directory / LAN /
/// short-id flow. There is no ticket here: no expiry check, and the
/// `Hello`'s token is the all-zero "no ticket" token
/// ([`ZERO_TOKEN`](crate::transport::controlled::ZERO_TOKEN)). When the
/// controlled side's ladder answers a
/// [`PasswordChallenge`](ControlMessage::PasswordChallenge), a supplied
/// `password` is proven with a proof computed fresh for that challenge
/// (at most [`PASSWORD_ATTEMPTS`] rounds); without one, the connect ends
/// with [`ConnectError::PasswordRequired`] — the caller asks its user for
/// the code and connects again, and nothing was computed or sent. An
/// `Authorizing` reply (the controlled side's interactive prompt) reports
/// through `on_authorizing` and waits as on the ticket path. The pin
/// semantics are the ticket path's unchanged: with `pins`, the first visit
/// records the remote's key (TOFU) and a changed key is refused with
/// [`ConnectError::IdentityChanged`] before anything is sent — a directory
/// that points at the wrong machine is stopped there. See
/// [`connect_controller_addr_within`] for the bounds.
#[allow(clippy::too_many_arguments)]
pub async fn connect_controller_addr(
    node: &NodeEndpoint,
    addr: &EndpointAddr,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send,
    announce_features: u64,
) -> Result<ControllerSession, ConnectError> {
    connect_controller_addr_within(
        node,
        addr,
        caps,
        permission,
        pins,
        password,
        on_authorizing,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        announce_features,
    )
    .await
}

/// [`connect_controller_addr`] with the knobs tests inject, in the file's
/// `_within` style: both bounds and `announce_features`, the flags this
/// side sends in its `ControlMessage::Features` — the product entry points
/// pass [`our_features`], tests pass chosen flags to see what each end
/// makes of the other's announcement. `connect_timeout` covers the dial,
/// opening the control stream, sending the `Hello`, the whole
/// challenge/proof exchange (every [`PASSWORD_ATTEMPTS`] round included)
/// and the first non-challenge reply — the handshake timeout bounds the
/// whole exchange, exactly as on the ticket path. If that reply is
/// `Authorizing`, `authorize_timeout` bounds the wait for the answer.
#[allow(clippy::too_many_arguments)]
pub async fn connect_controller_addr_within(
    node: &NodeEndpoint,
    addr: &EndpointAddr,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send,
    connect_timeout: Duration,
    authorize_timeout: Duration,
    announce_features: u64,
) -> Result<ControllerSession, ConnectError> {
    dial_and_handshake(
        node,
        DialTarget::Addr(addr),
        caps,
        permission,
        pins,
        password,
        connect_timeout,
        authorize_timeout,
        on_authorizing,
        announce_features,
    )
    .await
}

/// The dial, identity check, `Hello` exchange, the challenge rounds the
/// ladder may run, and the feature announcement that follows the `Hello`.
/// The dial through the first non-challenge reply share one deadline, taken
/// before dialing; waiting out the remote's user prompt is bounded by
/// `authorize_wait` on its own. The dial target decides the `Hello`'s token
/// (the ticket's, or [`ZERO_TOKEN`] on the address path — which has no
/// expiry check; the ticket caller checked it before dialing).
#[allow(clippy::too_many_arguments)]
async fn dial_and_handshake(
    node: &NodeEndpoint,
    target: DialTarget<'_>,
    caps: Capabilities,
    permission: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    connect_timeout: Duration,
    authorize_wait: Duration,
    on_authorizing: impl FnOnce() + Send,
    announce_features: u64,
) -> Result<ControllerSession, ConnectError> {
    let (dial_addr, token) = match target {
        DialTarget::Ticket(ticket) => (ticket.addr.clone(), ticket.token),
        DialTarget::Addr(addr) => (addr.clone(), ZERO_TOKEN),
    };
    let deadline = tokio::time::Instant::now() + connect_timeout;
    let first = tokio::time::timeout_at(deadline, async {
        let conn = node
            .endpoint
            .connect(dial_addr, ALPN)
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
            token,
            capabilities: caps,
            permission,
        };
        if let Err(e) = write_control(&mut send, &hello).await {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Transport(e.to_string()));
        }

        // Feature negotiation goes out right after the Hello: an older peer
        // skips the unknown message through its unknown-variant path and
        // loses nothing, and by the time the session exists the peer's view
        // of this end is already on the wire.
        let features = ControlMessage::Features {
            flags: announce_features,
        };
        if let Err(e) = write_control(&mut send, &features).await {
            conn.close(0u32.into(), b"");
            return Err(ConnectError::Transport(e.to_string()));
        }

        // The ladder's first answer, with the challenge rounds in between: a
        // `PasswordChallenge` is answered with a proof computed fresh for it
        // (at most [`PASSWORD_ATTEMPTS`] rounds, the mirror of the controlled
        // side's bound); anything else ends the handshake phase. All of it
        // rides the dial deadline, so a peer that challenges forever cannot
        // hold the connect.
        let mut challenges = 0u32;
        let reply = loop {
            let msg = match read_reply(&mut recv).await {
                Ok(reply) => reply,
                Err(e) => {
                    conn.close(0u32.into(), b"");
                    return Err(e);
                }
            };
            match msg {
                ControlMessage::PasswordChallenge { salt, nonce } => {
                    challenges += 1;
                    if challenges > PASSWORD_ATTEMPTS {
                        conn.close(0u32.into(), b"");
                        return Err(ConnectError::Handshake(format!(
                            "the remote sent more than {PASSWORD_ATTEMPTS} password challenges"
                        )));
                    }
                    let Some(password) = password else {
                        // No code was supplied: the caller must ask its user
                        // for one and connect again. Close at once — nothing
                        // was computed and no secret was ever sent.
                        conn.close(0u32.into(), b"");
                        return Err(ConnectError::PasswordRequired);
                    };
                    if let Err(e) =
                        answer_challenge(password, &salt, &nonce, node, &conn, &mut send).await
                    {
                        conn.close(0u32.into(), b"");
                        return Err(e);
                    }
                }
                other => break other,
            }
        };
        Ok((conn, send, recv, reply))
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
    let (shard_tx, shard_rx) = mpsc::channel(SHARD_QUEUE);
    let (clipboard_tx, clipboard_rx) = mpsc::channel(CLIPBOARD_QUEUE);
    let (file_tx, file_rx) = mpsc::channel(FILE_STREAM_QUEUE);
    let clock = Arc::new(Mutex::new(ClockSync::default()));
    let peer_features = Arc::new(AtomicU64::new(0));
    let last_display_list: Arc<Mutex<Option<Vec<DisplayEntry>>>> = Arc::new(Mutex::new(None));
    tokio::spawn(read_task(
        recv,
        clock.clone(),
        broadcast_tx.clone(),
        Arc::clone(&peer_features),
        Arc::clone(&last_display_list),
    ));
    tokio::spawn(write_task(control_rx, send));
    tokio::spawn(clock_task(control_tx.clone()));
    tokio::spawn(uni_dispatcher(
        conn.clone(),
        frame_tx,
        shard_tx,
        clipboard_tx,
        file_tx,
        Arc::clone(&peer_features),
    ));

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
        peer_features,
        last_display_list,
        frame_rx: tokio::sync::Mutex::new(frame_rx),
        shard_rx: tokio::sync::Mutex::new(shard_rx),
        clipboard_rx: tokio::sync::Mutex::new(clipboard_rx),
        file_rx: tokio::sync::Mutex::new(file_rx),
        input_open: AtomicBool::new(false),
    })
}

/// Computes the answer to one `PasswordChallenge` and writes it: a fresh
/// 16-byte client nonce from the crate's random source, the Argon2id key of
/// the supplied code under the challenge's salt
/// ([`proof_key`](crate::auth::proof_key)), and the HMAC proof over both
/// nonces and both ends' node ids
/// ([`compute_proof`](crate::auth::compute_proof) — this side adds no
/// cryptography of its own, ruling R-2A-1). The proof is only ever computed
/// against the outstanding challenge's nonce, so no answer of this session
/// replays anywhere else.
async fn answer_challenge(
    password: &PasswordInput,
    salt: &[u8; 16],
    nonce: &[u8; 32],
    node: &NodeEndpoint,
    conn: &Connection,
    send: &mut SendStream,
) -> Result<(), ConnectError> {
    let mut client_nonce = [0u8; 16];
    getrandom::getrandom(&mut client_nonce).map_err(|e| {
        ConnectError::Transport(format!("the proof nonce's random source failed: {e}"))
    })?;
    let key =
        proof_key(password.expose(), salt).map_err(|e| ConnectError::Transport(e.to_string()))?;
    let proof = compute_proof(
        &key,
        salt,
        nonce,
        &client_nonce,
        &node.endpoint.id(),
        &conn.remote_id(),
    );
    let answer = ControlMessage::PasswordProof {
        client_nonce,
        proof,
    };
    write_control(send, &answer)
        .await
        .map_err(|e| ConnectError::Transport(e.to_string()))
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

/// Control receive loop: measures every `Pong` into the clock filter,
/// records the peer's `Features` announcement for
/// [`ControllerSession::peer_features`] and the peer's last `DisplayList`
/// for [`ControllerSession::last_display_list`], and fans everything else
/// out to subscribers (the recorded `DisplayList` is broadcast too). Ends
/// with a log line on any stream error.
async fn read_task(
    mut recv: RecvStream,
    clock: Arc<Mutex<ClockSync>>,
    broadcast_tx: broadcast::Sender<ControlMessage>,
    peer_features: Arc<AtomicU64>,
    last_display_list: Arc<Mutex<Option<Vec<DisplayEntry>>>>,
) {
    loop {
        match read_control(&mut recv).await {
            Ok(ControlMessage::Pong { t1, t2, t3 }) => {
                if let Ok(sample) = estimate_offset(t1, t2, t3, monotonic_ns()) {
                    let mut sync = clock.lock().unwrap_or_else(PoisonError::into_inner);
                    sync.update(sample);
                }
            }
            // The peer's feature announcement: negotiation is the core's
            // business, so record it instead of fanning it out — consumers
            // read it through `peer_features`.
            Ok(ControlMessage::Features { flags }) => {
                peer_features.store(flags, Ordering::Relaxed);
            }
            // The display inventory is session state like `Welcome` and
            // `Features`: recorded here, so a consumer that polls
            // `last_display_list` never depends on a broadcast having been
            // delivered — and still broadcast to the subscribers that are
            // listening (Task 9's review).
            Ok(ControlMessage::DisplayList { displays }) => {
                *last_display_list
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(displays.clone());
                let _ = broadcast_tx.send(ControlMessage::DisplayList { displays });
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
/// [`next_clipboard`](ControllerSession::next_clipboard)'s queue, file
/// streams to
/// [`next_file_stream`](ControllerSession::next_file_stream)'s queue (only
/// while the peer has announced [`FEATURE_FILE_TRANSFER`]), and every
/// other kind stopped and skipped. Header reads are bounded by
/// [`HEADER_READ_TIMEOUT`] and a clipboard message is read by its own spawned
/// task under [`CLIPBOARD_READ_TIMEOUT`], so one silent stream cannot park
/// stream routing (see [`uni_dispatcher_within`]). `accept_uni` failing means
/// the connection is finished: the task ends, its senders drop with it, and
/// all queues report `None` from then on.
/// Queue capacity for incoming FEC shard streams (plan 3B).
pub const SHARD_QUEUE: usize = 64;

/// One incoming stripe stream carrying one or more shards of a video frame.
#[derive(Debug)]
pub struct ShardStream {
    pub frame: FrameHeader,
    pub shard: ShardHeader,
    pub recv: RecvStream,
}

async fn uni_dispatcher(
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

/// [`uni_dispatcher`] with both read bounds injectable (tests use short
/// ones), in the file's `_within` style.
///
/// Every read is bounded so a peer that opens a stream and falls silent
/// cannot park stream routing: the kind byte and a video frame's header get
/// the short header bound (they are tiny — a few seconds is generous for
/// them), while a clipboard message is handed to a spawned reader with a
/// generous total bound (a megabyte on a slow link must complete). On expiry
/// the stream is stopped, a `warn!` names it, and the dispatcher goes on to
/// the next stream. Skipping cannot desynchronise anything: each frame and
/// each clipboard message is its own stream, so the next stream always
/// starts at its own kind byte. A spawned reader parked on a stalled peer
/// ends at its bound, and earlier still when the session ends and the
/// connection closes under the read — it cannot outlive either.
#[allow(clippy::too_many_arguments)]
async fn uni_dispatcher_within(
    conn: Connection,
    frame_tx: mpsc::Sender<FrameStream>,
    shard_tx: mpsc::Sender<ShardStream>,
    clipboard_tx: mpsc::Sender<ClipboardMessage>,
    file_tx: mpsc::Sender<RecvStream>,
    peer: Arc<AtomicU64>,
    header_timeout: Duration,
    clipboard_timeout: Duration,
) {
    loop {
        let mut recv = match conn.accept_uni().await {
            Ok(recv) => recv,
            // The connection is finished; no more streams will come.
            Err(_) => return,
        };
        let mut kind = [0u8; 1];
        // A stream that ends before its kind byte carries nothing; skip. (A
        // stream that never sends anything never surfaces in `accept_uni`,
        // so this read is bounded for symmetry with the header read below.)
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
            if frame.payload_len > MAX_PAYLOAD_LEN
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
            if shard_tx
                .send(ShardStream { frame, shard, recv })
                .await
                .is_err()
            {
                return;
            }
        } else if kind[0] == StreamKind::Clipboard as u8 {
            // One spawned reader per clipboard message: while it reads, the
            // dispatcher goes on accepting streams, so a slow message cannot
            // park stream routing. It ends at `clipboard_timeout` — a whole
            // message may be a megabyte on a slow link, so that bound is
            // generous — or earlier, when the session ends and the stream
            // errors under the read; it cannot outlive either.
            let clipboard_tx = clipboard_tx.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(clipboard_timeout, read_clipboard(&mut recv)).await {
                    Ok(Ok(msg)) => match clipboard_tx.try_send(msg) {
                        Ok(()) => {}
                        // The session (and with it the queue) is gone; the
                        // task's last expression ends it.
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                        // Queue full: drop the message instead of waiting —
                        // the clipboard must never hold up video.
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
            // The feature bit is checked here, at the hook: the announcement
            // arrives after the session — and this dispatcher — exist, so the
            // current value must be read when the stream shows up.
            // A full queue means the receiving end is not taking files: stop
            // the stream rather than park the dispatcher (the clipboard's
            // trade-off); a closed queue is the session ending, where the
            // stop is equally right. (`try_send` hands the stream back
            // inside the error, so it can still be stopped there.)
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

/// The controller's input writer: owns the input stream and drains the
/// [`InputSender`]'s queue onto it. Absolute mouse moves go as datagrams
/// when `moves_on_datagrams` is set and as stream frames otherwise; moves
/// less than [`MOVE_COALESCE`] apart are coalesced into the latest one. Any
/// other event first flushes a pending move, then goes out itself — that
/// keeps the stream in event order only while moves travel on the stream
/// too; with moves on datagrams the two paths race, and the controlled
/// side's stale rule drops whichever older move lands late. `ReleaseAll`
/// throws the pending move away instead of flushing it and goes out at once.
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
                            // The newer move supersedes the older one: a move
                            // sent here must not be followed by the stale
                            // pending move going out later — out of order.
                            pending = None;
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
                        // out before the event that follows it. (True while
                        // moves travel on this stream; with moves on
                        // datagrams the paths race, and the controlled side's
                        // stale rule drops the older move.)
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
    /// The bits the controlled machine announced in its `Features` message;
    /// zero until one arrives (an older build announces none). Shared with
    /// the reader task behind an `Arc`.
    peer_features: Arc<AtomicU64>,
    /// The displays of the last `DisplayList` the controlled machine sent,
    /// recorded beside `Welcome` and `Features` (Task 9's review): a
    /// consumer that polls never depends on a broadcast having been
    /// delivered. `None` until one arrives; shared with the reader task
    /// behind an `Arc`.
    last_display_list: Arc<Mutex<Option<Vec<DisplayEntry>>>>,
    /// Video streams queued by the uni dispatcher, taken one at a time by
    /// [`next_frame_stream`](Self::next_frame_stream).
    frame_rx: tokio::sync::Mutex<mpsc::Receiver<FrameStream>>,
    /// FEC shard streams queued by the uni dispatcher, taken by
    /// [`next_shard_stream`](Self::next_shard_stream).
    shard_rx: tokio::sync::Mutex<mpsc::Receiver<ShardStream>>,
    /// Clipboard messages queued by the uni dispatcher, taken one at a time
    /// by [`next_clipboard`](Self::next_clipboard).
    clipboard_rx: tokio::sync::Mutex<mpsc::Receiver<ClipboardMessage>>,
    /// File streams queued by the uni dispatcher, taken one at a time by
    /// [`next_file_stream`](Self::next_file_stream).
    file_rx: tokio::sync::Mutex<mpsc::Receiver<RecvStream>>,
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

    /// The optional features the controlled machine announced it speaks
    /// ([`ControlMessage::Features`]). A peer that never announced one — an
    /// older build — reads as empty, and every optional feature stays off.
    pub fn peer_features(&self) -> PeerFeatures {
        PeerFeatures::from_bits(self.peer_features.load(Ordering::Relaxed))
    }

    /// The display inventory of the last `DisplayList` the controlled
    /// machine sent — session state, readable without racing a broadcast:
    /// a consumer that polls this never depends on having subscribed before
    /// the list went out. `None` until one arrives.
    pub fn last_display_list(&self) -> Option<Vec<DisplayEntry>> {
        self.last_display_list
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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

    /// The underlying connection — for callers that read its datagrams (the
    /// audio receiver). `pub(crate)`: an implementation detail of this
    /// crate, not part of the session's API.
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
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

    /// Waits for the next file stream the controlled machine opened, queued
    /// by the uni dispatcher; `None` = the session is over. Streams are only
    /// routed here while the peer has announced
    /// [`FEATURE_FILE_TRANSFER`] — the dispatcher checks the announcement at
    /// the moment the stream arrives — and a stream that arrives into a full
    /// queue ([`FILE_STREAM_QUEUE`]) is stopped instead of parked there.
    pub async fn next_file_stream(&self) -> Option<RecvStream> {
        self.file_rx.lock().await.recv().await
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
    /// to [`next_clipboard`](Self::next_clipboard), file streams (while the
    /// peer has announced [`FEATURE_FILE_TRANSFER`]) go to
    /// [`next_file_stream`](Self::next_file_stream), and every other kind
    /// (known kinds included) is stopped and skipped there. When the
    /// connection is finished the dispatcher ends and this returns
    /// `Ok(None)`.
    pub async fn next_frame_stream(&self) -> Result<Option<FrameStream>, SessionError> {
        Ok(self.frame_rx.lock().await.recv().await)
    }

    /// Waits for the next incoming FEC stripe stream. Returns `Ok(None)` when
    /// the connection finishes.
    pub async fn next_shard_stream(&self) -> Result<Option<ShardStream>, SessionError> {
        Ok(self.shard_rx.lock().await.recv().await)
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

/// How long, after a session's connection dropped, the controlled side
/// remembers the peer for a prompt-free reconnect (plan Task 13; design
/// 7.2's resume window). The supervisor retries well inside this window, so
/// a reconnect walks the authorization ladder's trusted arm instead of
/// prompting. The controlled side counts it from the disconnect — not from
/// the accept — so a long session that drops still reconnects silently.
pub const RESUME_GRACE: Duration = Duration::from_secs(120);

/// The supervisor's first retry delay.
const BACKOFF_START: Duration = Duration::from_millis(500);
/// The supervisor's retry delay ceiling.
const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// A session that lived longer than this resets the retry delay to
/// [`BACKOFF_START`]: a stable session's death is a fresh incident, not a
/// continuation of whatever kept failing before it.
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(30);

/// What the session supervisor reports to its owner.
pub enum SessionEvent {
    /// A session is established — the first connect and every reconnect. The
    /// session is boxed: with the file, sound and display state of plans 2B
    /// and 2C on it, [`ControllerSession`] is several times the size of the
    /// other variants, and the event only ever hands it over.
    Connected(Box<ControllerSession>),
    /// The connection dropped; the supervisor is retrying with backoff.
    Down { reason: String },
    /// Supervision ended terminally for a reason other than the owner's
    /// shutdown: a first connect that never established a session, or —
    /// after a session lived — a reconnect whose error is final
    /// ([`ConnectError::is_transient`] is false). There is nothing to keep
    /// retrying for; the owner surfaces the error and tears down.
    GivenUp(ConnectError),
}

/// Keeps one controller session alive across connection losses: dials, hands
/// the session out, waits for it to close, reports [`SessionEvent::Down`],
/// waits a backoff (500 ms, doubling, capped at 5 s; a session that lived
/// over 30 s resets it), dials again — until `shutdown` turns true, the
/// event consumer goes away, or a connect fails finally
/// ([`SessionEvent::GivenUp`]). Whatever a reconnect must do first
/// (re-resolve the directory's address, say) belongs in the `connect`
/// closure; the supervisor does not care.
///
/// After a session existed, only the errors time can heal are retried
/// ([`ConnectError::is_transient`]: silence and a broken path) — while the
/// network is down the retries simply fail, and once it is back the ladder
/// decides (inside [`RESUME_GRACE`] the controlled side admits silently).
/// Every other reconnect error is final and ends supervision with
/// [`SessionEvent::GivenUp`]: a refusal, a busy remote, an unanswered
/// consent prompt or a cancelled pin alert does not change by being asked
/// again every few seconds, and re-asking a consent prompt teaches the
/// controlled side to click it away (ruling R-2A-22, Task 13's review
/// R-13-1).
pub fn supervise_sessions<C, F>(
    connect: C,
    events: mpsc::Sender<SessionEvent>,
    shutdown: watch::Receiver<bool>,
) where
    C: FnMut() -> F + Send + 'static,
    F: Future<Output = Result<ControllerSession, ConnectError>> + Send + 'static,
{
    tokio::spawn(async move {
        let mut connect = connect;
        let mut shutdown = shutdown;
        let mut backoff = BACKOFF_START;
        // Whether any session was ever established: a failed connect before
        // the first one is terminal, a failed one after is retried while it
        // is transient (ruling R-2A-22) and terminal otherwise.
        let mut ever_connected = false;
        if *shutdown.borrow_and_update() {
            return;
        }
        loop {
            match connect().await {
                Ok(session) => {
                    ever_connected = true;
                    let started = std::time::Instant::now();
                    // The supervisor keeps its own handle on the connection
                    // (`Connection` is a clone of an Arc-backed handle) so it
                    // can learn about the drop after the session itself moved
                    // to the event consumer.
                    let conn = session.conn.clone();
                    if events
                        .send(SessionEvent::Connected(Box::new(session)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    tokio::select! {
                        _ = conn.closed() => {
                            if started.elapsed() > BACKOFF_RESET_AFTER {
                                backoff = BACKOFF_START;
                            } else {
                                backoff = (backoff * 2).min(BACKOFF_MAX);
                            }
                            if events
                                .send(SessionEvent::Down {
                                    reason: "the connection closed".to_owned(),
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        _ = shutdown.changed() => {
                            if *shutdown.borrow_and_update() {
                                return;
                            }
                        }
                    }
                }
                Err(error) => {
                    if !ever_connected || !error.is_transient() {
                        // Terminal. Before the first session: nothing keeps
                        // a stream window alive, so the owner surfaces the
                        // connect error as before. After one: the error is
                        // final (ruling R-2A-22) — an answer from the peer,
                        // the user or a store does not change by being
                        // asked again, and re-dialing it would re-pop
                        // whatever modal produced it (the cancelled pin
                        // alert, say) at the backoff rhythm. The owner
                        // surfaces the error and tears down.
                        let _ = events.send(SessionEvent::GivenUp(error)).await;
                        return;
                    }
                    // A failed transient reconnect is silent: the owner
                    // already saw `Down` and shows its switching state. The
                    // backoff grows and the dial is tried again.
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
            }
            // Retry delay; a shutdown ends the wait at once.
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow_and_update() {
                        return;
                    }
                }
            }
        }
    });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Codec, FLAG_KEYFRAME, encode_clipboard};
    use crate::transport::{EndpointConfig, build_endpoint};

    /// 一对回环连接：`peer` 是发流的远端（测试手里握着它的发送端），
    /// `conn` 上挂被测的分派任务。两个端点都必须活在测试作用域里——掉了
    /// 最后一个句柄，端点就关了，连接也跟着断。
    async fn loopback_pair() -> (Connection, NodeEndpoint, NodeEndpoint, Connection) {
        let peer = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            ..Default::default()
        })
        .await
        .expect("test: binding the peer endpoint");
        let mine = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        })
        .await
        .expect("test: binding the dispatcher endpoint");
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
        let conn = mine
            .endpoint
            .connect(addr, ALPN)
            .await
            .expect("test: the loopback connect failed");
        let peer_conn = acceptor.await.unwrap();
        (conn, mine, peer, peer_conn)
    }

    fn frame_header(seq: u64, payload_len: u32) -> FrameHeader {
        FrameHeader {
            seq,
            capture_ns: seq,
            codec: Codec::H264.as_u8(),
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len,
        }
    }

    /// 在 peer 连接上开一条完整的视频流：kind 字节、帧头、一字节负载。
    async fn push_video(peer: &Connection, seq: u64) {
        let mut send = peer.open_uni().await.unwrap();
        send.write_all(&[StreamKind::Video as u8]).await.unwrap();
        send.write_all(&frame_header(seq, 1).encode())
            .await
            .unwrap();
        send.write_all(&[seq as u8]).await.unwrap();
        send.finish().unwrap();
    }

    #[tokio::test]
    async fn a_stalled_clipboard_stream_is_stopped_at_the_bound_and_video_flows() {
        let (conn, _mine, _peer, peer_conn) = loopback_pair().await;
        let (frame_tx, mut frame_rx) = mpsc::channel(4);
        let (shard_tx, _shard_rx) = mpsc::channel(4);
        let (clipboard_tx, mut clipboard_rx) = mpsc::channel(4);
        let (file_tx, _file_rx) = mpsc::channel(4);
        // 特性位全零：这些用例里 File 分支不该被走到。
        let peer = Arc::new(AtomicU64::new(0));
        tokio::spawn(uni_dispatcher_within(
            conn,
            frame_tx,
            shard_tx,
            clipboard_tx,
            file_tx,
            peer,
            Duration::from_millis(200),
            Duration::from_millis(400),
        ));
        // 坏流：剪贴板 kind 字节之后一个字节也不来。
        let mut stalled = peer_conn.open_uni().await.unwrap();
        stalled
            .write_all(&[StreamKind::Clipboard as u8])
            .await
            .unwrap();
        // 好流：一帧完整的视频，坏流停着也必须照常到位。
        push_video(&peer_conn, 7).await;
        let frame = tokio::time::timeout(Duration::from_secs(2), frame_rx.recv())
            .await
            .expect("video stalled behind a stalled clipboard stream")
            .expect("the frame queue closed");
        assert_eq!(frame.header.seq, 7);
        // 剪贴板上限（测试里 400 ms）到点：坏流被停掉，通道里什么都没有。
        let stopped = tokio::time::timeout(Duration::from_secs(2), stalled.stopped())
            .await
            .expect("waiting for the stalled stream's stop failed")
            .expect("the connection ended");
        assert!(
            stopped.is_some(),
            "the stalled stream was not stopped at the bound"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), clipboard_rx.recv())
                .await
                .is_err(),
            "the stalled clipboard stream produced a message"
        );
    }

    #[tokio::test]
    async fn a_video_stream_whose_header_stalls_is_skipped_and_the_next_is_routed() {
        let (conn, _mine, _peer, peer_conn) = loopback_pair().await;
        let (frame_tx, mut frame_rx) = mpsc::channel(4);
        let (shard_tx, _shard_rx) = mpsc::channel(4);
        // 队列的接收端要活着：掉接收端会让 try_send 报 Closed。
        let (clipboard_tx, _clipboard_rx) = mpsc::channel(4);
        let (file_tx, _file_rx) = mpsc::channel(4);
        // 特性位全零：这些用例里 File 分支不该被走到。
        let peer = Arc::new(AtomicU64::new(0));
        tokio::spawn(uni_dispatcher_within(
            conn,
            frame_tx,
            shard_tx,
            clipboard_tx,
            file_tx,
            peer,
            Duration::from_millis(200),
            Duration::from_secs(60),
        ));
        // 坏流：video kind 字节之后帧头永远不来。
        let mut stalled = peer_conn.open_uni().await.unwrap();
        stalled.write_all(&[StreamKind::Video as u8]).await.unwrap();
        // 好流：又一帧完整的视频。
        push_video(&peer_conn, 8).await;
        let frame = tokio::time::timeout(Duration::from_secs(2), frame_rx.recv())
            .await
            .expect("a stalled frame header parked the dispatcher")
            .expect("the frame queue closed");
        assert_eq!(frame.header.seq, 8);
        // 帧头上限（测试里 200 ms）到点：坏流被停掉。
        let stopped = tokio::time::timeout(Duration::from_secs(2), stalled.stopped())
            .await
            .expect("waiting for the stalled stream's stop failed")
            .expect("the connection ended");
        assert!(
            stopped.is_some(),
            "the stalled stream was not stopped at the bound"
        );
    }

    #[tokio::test]
    async fn a_large_clipboard_message_still_arrives_whole() {
        let (conn, _mine, _peer, peer_conn) = loopback_pair().await;
        let (frame_tx, mut frame_rx) = mpsc::channel(4);
        let (shard_tx, _shard_rx) = mpsc::channel(4);
        let (clipboard_tx, mut clipboard_rx) = mpsc::channel(4);
        let (file_tx, _file_rx) = mpsc::channel(4);
        // 特性位全零：这些用例里 File 分支不该被走到。
        let peer = Arc::new(AtomicU64::new(0));
        tokio::spawn(uni_dispatcher_within(
            conn,
            frame_tx,
            shard_tx,
            clipboard_tx,
            file_tx,
            peer,
            Duration::from_millis(200),
            Duration::from_secs(10),
        ));
        // 300 KB 的正经消息：上限内、远超头部大小，必须一字不少地到达。
        let text = "x".repeat(300_000);
        let msg = ClipboardMessage::Text(text.clone());
        let frame = encode_clipboard(&msg).unwrap();
        let mut send = peer_conn.open_uni().await.unwrap();
        send.write_all(&[StreamKind::Clipboard as u8])
            .await
            .unwrap();
        send.write_all(&frame).await.unwrap();
        send.finish().unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), clipboard_rx.recv())
            .await
            .expect("a large clipboard message never arrived")
            .expect("the clipboard queue closed");
        assert_eq!(got, msg);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), frame_rx.recv())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_slowly_delivered_clipboard_message_still_arrives() {
        let (conn, _mine, _peer, peer_conn) = loopback_pair().await;
        // 队列的接收端要活着：掉接收端会让 try_send 报 Closed。
        let (frame_tx, _frame_rx) = mpsc::channel(4);
        let (shard_tx, _shard_rx) = mpsc::channel(4);
        let (clipboard_tx, mut clipboard_rx) = mpsc::channel(4);
        let (file_tx, _file_rx) = mpsc::channel(4);
        // 特性位全零：这些用例里 File 分支不该被走到。
        let peer = Arc::new(AtomicU64::new(0));
        // 头部上限 150 ms、剪贴板上限 3 s：慢投递（约 0.5 s）卡在两者之间，
        // 证明两条上限没有被弄混——剪贴板的正文不受头部上限约束。
        tokio::spawn(uni_dispatcher_within(
            conn,
            frame_tx,
            shard_tx,
            clipboard_tx,
            file_tx,
            peer,
            Duration::from_millis(150),
            Duration::from_secs(3),
        ));
        let msg = ClipboardMessage::Text("slow but whole".into());
        let frame = encode_clipboard(&msg).unwrap();
        let mut send = peer_conn.open_uni().await.unwrap();
        send.write_all(&[StreamKind::Clipboard as u8])
            .await
            .unwrap();
        let (head, tail) = frame.split_at(frame.len() / 2);
        send.write_all(head).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        send.write_all(tail).await.unwrap();
        send.finish().unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), clipboard_rx.recv())
            .await
            .expect("the slowly delivered clipboard message never arrived")
            .expect("the clipboard queue closed");
        assert_eq!(got, msg);
    }

    /// Ruling R-2A-22: the supervisor retries only what time can heal. The
    /// classification of every `ConnectError` variant is pinned here — a new
    /// variant must decide its own class in `is_transient` and extend this
    /// test.
    #[test]
    fn the_connect_error_classification_pins_every_variant() {
        // Transient: silence and a broken path — time can heal both.
        assert!(ConnectError::Timeout.is_transient());
        assert!(ConnectError::Transport("cable pulled".into()).is_transient());
        // Final: an answer from the peer, a user or a store.
        assert!(!ConnectError::Ticket(TicketError::Prefix).is_transient());
        assert!(!ConnectError::Expired.is_transient());
        assert!(!ConnectError::Busy.is_transient());
        for reason in [
            RejectReason::BadToken,
            RejectReason::Version,
            RejectReason::Unauthorized,
            RejectReason::Internal,
            RejectReason::NoCommonCodec,
        ] {
            let error = ConnectError::Rejected(reason);
            assert!(!error.is_transient(), "{error:?} must be final");
        }
        assert!(!ConnectError::Handshake("bad hello".into()).is_transient());
        assert!(
            !ConnectError::IdentityChanged {
                pinned: "the-pinned-key".into(),
                presented: "the-presented-key".into(),
            }
            .is_transient()
        );
        assert!(!ConnectError::AuthorizeTimeout.is_transient());
        assert!(!ConnectError::Pin(PinError::Corrupt("bad pin file".into())).is_transient());
        assert!(!ConnectError::PasswordRequired.is_transient());
    }
}
