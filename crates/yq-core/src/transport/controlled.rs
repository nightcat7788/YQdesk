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
//! when it arrives, read through [`ControlledSession::peer_features`].
//!
//! The ladder entry [`accept_controller_auth`] replaces the exact-token
//! check with an authorization ladder ([`auth_ladder`]), still inside the
//! same handshake bound. The rungs, in order: the trusted list admits
//! without a prompt or a challenge; a ticket token this process issued
//! proves the pairing and goes straight to the prompt (a token is never
//! quizzed with a code); the password challenge runs on the handshake's own
//! bidirectional stream, at most [`MAX_PASSWORD_ATTEMPTS`] rounds with a
//! fresh salt and nonce each, and a proof grants at most
//! [`permission::CONTROL`]; whatever is still unanswered goes to the
//! prompt. A locked-out source is refused before any challenge is written.
//! Plan 2A's dual mode rides the verifier: a verifier whose
//! [`PasswordVerifier::prompt_after_proof`] is true sends a correct proof to
//! the prompt as well — the code answered, and only the human's consent
//! yields the `Welcome`. The handshake — the peer's QUIC connect
//! (`Incoming::accept`) through the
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
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream, StoppedError, VarInt, WriteError};
use iroh::{Endpoint, EndpointId};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::protocol::{
    Capabilities, ClipboardMessage, Codec, ControlMessage, ControlReadError, DisplayInfo,
    FEATURE_FILE_TRANSFER, FRAME_HEADER_LEN, FrameHeader, PROTOCOL_VERSION, PeerFeatures,
    RejectReason, StreamKind, our_features, permission, read_control, write_clipboard,
    write_control,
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

/// How many challenges the password rung may write for one connection
/// (three chances cover the temporary code's salt, the fixed password's
/// salt, and one typo — the app's verifier alternates the two salts).
pub const MAX_PASSWORD_ATTEMPTS: u32 = 3;

/// The `Hello` token of the directory / LAN / short-id streams: all zeros
/// means "no ticket". It never validates against [`TicketTokens`].
pub const ZERO_TOKEN: [u8; 32] = [0u8; 32];

/// The ticket tokens this process issued — one entry per
/// [`crate::ticket::Ticket`] the app hands out, refreshed on every ticket
/// rotation, each with its expiry instant. The ladder's ticket rung checks
/// the `Hello`'s token against them.
#[derive(Clone, Default)]
pub struct TicketTokens {
    // The plan writes this field's type inline; the allow keeps it verbatim.
    #[allow(clippy::type_complexity)]
    inner: Arc<Mutex<Vec<([u8; 32], u64)>>>,
}

impl TicketTokens {
    /// Records one issued token with its expiry (unix ms). Expired entries
    /// are pruned on every insert — the R-2A-12 shape — so a process that
    /// rotates tickets without ever accepting a ladder connection cannot
    /// grow the table without bound.
    pub fn insert(&self, token: [u8; 32], expires_unix_ms: u64) {
        let now_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis() as u64)
            // A clock before the epoch cannot vouch for any token.
            .unwrap_or(u64::MAX);
        let mut entries = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.push((token, expires_unix_ms));
        // Expired = the clock is strictly past the expiry instant, the
        // mirror of `Ticket::is_expired` — the same predicate `valid`
        // prunes with; a token inserted already expired drops at once.
        entries.retain(|&(_, expires)| now_unix_ms <= expires);
    }

    /// Whether `token` is one of this process's unexpired tokens. Expired
    /// entries are pruned along the way, and the all-zero token is always
    /// false — it means "no ticket" and must never admit anyone.
    pub fn valid(&self, token: &[u8; 32], now_unix_ms: u64) -> bool {
        if tokens_equal(token, &ZERO_TOKEN) {
            return false;
        }
        let mut entries = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Expired = the clock is strictly past the expiry instant, the
        // mirror of `Ticket::is_expired`.
        entries.retain(|&(_, expires)| now_unix_ms <= expires);
        entries
            .iter()
            .any(|&(issued, _)| tokens_equal(&issued, token))
    }
}

/// Why a password attempt failed. `Locked` carries the remaining lockout in
/// milliseconds; `Internal` carries the verifier's own error text (never
/// password material) and spends an attempt like a wrong answer.
#[derive(Debug, thiserror::Error)]
pub enum PasswordAttemptError {
    #[error("the password did not match")]
    Wrong,
    #[error("the source is locked out for another {0} ms")]
    Locked(u64),
    #[error("the verifier failed: {0}")]
    Internal(String),
}

/// One password verifier: the salt of the next challenge and the check of
/// one attempt. The rate limiting and its persistence live in the
/// implementation (the app's assembly wires the persisted limiter in).
pub trait PasswordVerifier: Send + Sync {
    /// The next challenge's salt; `None` = no verification code is
    /// configured (skip the challenge, go to the prompt).
    fn challenge_salt(&self) -> Option<[u8; 16]>;

    /// Whether `remote` is locked out right now: `Some(retry_after_ms)`
    /// while the lockout is in force, `None` when an attempt may be made.
    /// The ladder consults this before every `PasswordChallenge` it
    /// writes, so a locked source is refused without ever seeing a
    /// challenge. The default never locks; the product assembly overrides
    /// it with its persisted rate limiter's check.
    fn locked(&self, _remote: &EndpointId) -> Option<u64> {
        None
    }

    /// One attempt. A proof is only ever checked against the nonce of the
    /// challenge that is outstanding, so a recorded proof cannot replay.
    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError>;

    /// Whether the composition wants the human's consent *after* a correct
    /// proof too (plan 2A's dual mode: the code answered, and the prompt
    /// still runs — only its consent yields the `Welcome`). The default is
    /// false: a proof grants directly, as it always has. The flag rides the
    /// verifier — a flag beside the verifier — so the ladder itself stays
    /// policy-free and every existing verifier keeps today's behaviour.
    fn prompt_after_proof(&self) -> bool {
        false
    }
}

/// The three authorization hooks the ladder consults, in its rung order.
/// The app assembly (plan Task 9) must configure at least one admitting
/// rung: with both `password` and `prompt` `None`, a peer the trusted list
/// does not stop finds nothing ahead of it — the ladder then refuses it
/// with `Unauthorized` and logs a warning rather than granting what it
/// asked (review round 1, S1).
pub struct AuthHooks {
    /// The trusted list with the session grace the caller composed into
    /// it: `Some(permission)` admits the peer without a prompt. The wish
    /// is clamped to what the peer requested. The plan writes this field's
    /// type inline; the allow keeps it verbatim.
    #[allow(clippy::type_complexity)]
    pub trusted: Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync>,
    /// The verification-code / fixed-password verifier; `None`, or a
    /// `None` salt, skips the challenge rung.
    pub password: Option<Arc<dyn PasswordVerifier>>,
    /// The interactive prompt, boxed like the existing authorizer —
    /// reached last, and also right after a valid ticket token (a token
    /// proves the pairing; the human still sets the permission).
    pub prompt: Option<AuthorizerBoxed>,
}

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
/// who is connecting and which permission they asked for. `ticket_ok`
/// says whether the `Hello` carried one of this process's issued ticket
/// tokens (the ladder's ticket rung, or the plain entry's exact-token
/// check) — an in-process fact for the prompt's policy, not wire data.
pub struct ConnectRequest {
    pub remote: EndpointId,
    pub requested: u8,
    pub ticket_ok: bool,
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
/// Selects the highest-priority codec in `host_codecs` that the controller
/// also advertised in `peer_codecs`.
pub fn select_best_codec(host_codecs: &[Codec], peer_codecs: &[u8]) -> Option<Codec> {
    host_codecs
        .iter()
        .copied()
        .find(|codec| peer_codecs.contains(&codec.as_u8()))
}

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
    let single = [offer.codec];
    accept_inner(
        node,
        token,
        offer,
        &single,
        busy,
        handshake_timeout,
        AUTHORIZE_TIMEOUT,
        None,
        announce_features,
        None,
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
    let single = [offer.codec];
    accept_inner(
        node,
        token,
        offer,
        &single,
        busy,
        handshake_timeout,
        authorize_timeout,
        Some(Box::new(move |request| Box::pin(authorizer(request)))),
        announce_features,
        None,
    )
    .await
}

/// The ladder entry: the exact-token check gives way to the authorization
/// ladder — the trusted list, a ticket token this process issued, the
/// verification-code challenge, then the prompt — and a peer none of them
/// admits is rejected. The trusted rung welcomes without a prompt or a
/// challenge; a valid ticket goes to the prompt without a code; the
/// challenge and the prompt behave as in [`accept_controller_with`]. The
/// whole challenge exchange lives inside the handshake's
/// [`HANDSHAKE_TIMEOUT`] bound; the prompt's answer is bounded by
/// [`AUTHORIZE_TIMEOUT`] as before. `announce_features` is the flags this
/// side sends right after its `Welcome` (the product assembly passes
/// [`our_features`], which plan 2A leaves at zero).
pub async fn accept_controller_auth(
    node: &NodeEndpoint,
    offer: VideoOffer,
    busy: bool,
    tokens: TicketTokens,
    hooks: AuthHooks,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    let single = [offer.codec];
    accept_controller_auth_codecs(node, offer, &single, busy, tokens, hooks, announce_features)
        .await
}

/// [`accept_controller_auth`] negotiating the best mutually supported codec
/// from `host_codecs` (ordered by host preference, e.g. `[Hevc, Av1, H264]`)
/// against the controller's `Hello.capabilities.codecs`, falling back cleanly
/// to `H.264` for older `v0.2.0` controllers.
pub async fn accept_controller_auth_codecs(
    node: &NodeEndpoint,
    offer: VideoOffer,
    host_codecs: &[Codec],
    busy: bool,
    tokens: TicketTokens,
    hooks: AuthHooks,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    accept_controller_auth_codecs_with_account(
        node,
        offer,
        host_codecs,
        busy,
        tokens,
        || (hooks, None),
        announce_features,
    )
    .await
}

/// The host has verified the authenticated endpoint against its account directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAccess {
    Direct,
    Confirm,
}

pub type AccountCheck = Box<
    dyn FnOnce(EndpointId) -> Pin<Box<dyn Future<Output = Option<AccountAccess>> + Send>> + Send,
>;

#[allow(clippy::too_many_arguments)]
pub async fn accept_controller_auth_codecs_with_account(
    node: &NodeEndpoint,
    offer: VideoOffer,
    host_codecs: &[Codec],
    busy: bool,
    tokens: TicketTokens,
    build_hooks: impl FnOnce() -> (AuthHooks, Option<AccountCheck>) + Send,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    let fallback = [offer.codec];
    let effective = if host_codecs.is_empty() {
        &fallback[..]
    } else {
        host_codecs
    };
    let auth = move || {
        let (hooks, account_check) = build_hooks();
        AuthCtx {
            tokens,
            hooks,
            account_check,
        }
    };
    accept_inner(
        node,
        ZERO_TOKEN,
        offer,
        effective,
        busy,
        HANDSHAKE_TIMEOUT,
        AUTHORIZE_TIMEOUT,
        None,
        announce_features,
        Some(Box::new(auth)),
    )
    .await
}

/// [`accept_controller_auth`] with the knobs tests inject: both bounds and
/// the announced features. `handshake_timeout` covers the whole ladder —
/// every challenge/proof round included; `authorize_timeout` bounds the
/// prompt's answer on the arms that reach it.
#[allow(clippy::too_many_arguments)]
pub async fn accept_controller_auth_within(
    node: &NodeEndpoint,
    offer: VideoOffer,
    busy: bool,
    tokens: TicketTokens,
    hooks: AuthHooks,
    handshake_timeout: Duration,
    authorize_timeout: Duration,
    announce_features: u64,
) -> Result<AcceptOutcome, AcceptError> {
    let single = [offer.codec];
    let auth = move || AuthCtx {
        tokens,
        hooks,
        account_check: None,
    };
    accept_inner(
        node,
        // The exact-token check is skipped for the ladder; the `Hello`'s
        // own token travels to the rungs.
        ZERO_TOKEN,
        offer,
        &single,
        busy,
        handshake_timeout,
        authorize_timeout,
        None,
        announce_features,
        Some(Box::new(auth)),
    )
    .await
}

/// Per-connection authorization policy.
struct AuthCtx {
    tokens: TicketTokens,
    hooks: AuthHooks,
    account_check: Option<AccountCheck>,
}

/// The user-answer half of the prompt paths — the `_with` entry points'
/// callback shape, boxed for `accept_inner`; [`AuthHooks::prompt`] carries
/// the same type.
pub type AuthorizerBoxed =
    Box<dyn FnOnce(ConnectRequest) -> Pin<Box<dyn Future<Output = Decision> + Send>> + Send>;

/// The one accept path behind every public `accept_controller*`: the
/// without-authorizer entry points pass `None` and grant exactly the
/// requested permission, the `_with` entry points pass the user's callback,
/// and the ladder entry points pass `auth` — the token check then gives way
/// to [`auth_ladder`] inside `hello_verdict`. `auth` is owned: the bundle
/// rides along every await of the accept path, and a `Box<dyn FnOnce>` is
/// `Send` but not `Sync`, so a shared borrow of it would not be.
#[allow(clippy::too_many_arguments)]
async fn accept_inner(
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    host_codecs: &[Codec],
    busy: bool,
    handshake_timeout: Duration,
    authorize_timeout: Duration,
    authorizer: Option<AuthorizerBoxed>,
    announce_features: u64,
    auth: Option<Box<dyn FnOnce() -> AuthCtx + Send + '_>>,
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
    // Read the host policy after waiting for a peer so the next connection
    // reflects a settings change made during the accept timeout.
    let mut auth = auth.map(|build| build());
    let authorizer = match auth.as_mut() {
        Some(ctx) => ctx.hooks.prompt.take(),
        None => authorizer,
    };
    // Whether a ladder ran at all — the bundle itself is consumed by the
    // handshake below (review round 1, S1's empty-composition check reads
    // this).
    let has_auth = auth.is_some();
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

        let verdict =
            hello_verdict(&conn, &mut send, &mut recv, token, host_codecs, busy, auth).await;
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

    let (capabilities, requested, ticket_ok, ladder_grant, ladder_features) = match verdict {
        Verdict::Accept(capabilities, permission, ticket_ok, consumed_features) => {
            (capabilities, permission, ticket_ok, None, consumed_features)
        }
        Verdict::Granted(capabilities, permission, granted, features) => {
            (capabilities, permission, false, Some(granted), features)
        }
        Verdict::Reject(reason) => return Ok(AcceptOutcome::Rejected(reason)),
        Verdict::Busy => return Ok(AcceptOutcome::Busy),
        Verdict::Broken(e) => return Err(e),
    };

    let granted = if let Some(granted) = ladder_grant {
        // The ladder's own grant (the trusted list or a correct proof): the
        // decision is final, so no `Authorizing` goes out and the prompt is
        // never asked.
        granted
    } else if has_auth && authorizer.is_none() {
        // The ladder reached the prompt rung with no prompt configured: no
        // hook admits this peer beyond its trusted list, and auto-granting
        // (the plain entry's behaviour for `authorizer: None`) would open
        // the machine to whoever the trusted list missed. Fail closed with
        // a warning naming the missing hooks — a release build must catch
        // the composition mistake too, so this is not a debug_assert
        // (review round 1, S1).
        warn!(
            "the authorization ladder has no admitting hook: nothing granted the peer \
             and AuthHooks.prompt is None; refusing the peer"
        );
        reply_and_close(&conn, &mut send, &rejected(RejectReason::Unauthorized)).await;
        return Ok(AcceptOutcome::Rejected(RejectReason::Unauthorized));
    } else {
        // `Authorizing` goes out before every prompted `Welcome`, so both
        // accept paths (auto accept and user prompt) show the controller
        // the same wire order. `Busy` and the handshake-phase rejects
        // (token, version, codec) are not behind it: `hello_verdict`
        // answered those before the user was asked.
        write_control(&mut send, &ControlMessage::Authorizing)
            .await
            .map_err(|e| {
                conn.close(0u32.into(), b"bye");
                AcceptError::Transport(e.to_string())
            })?;

        match authorizer {
            // Auto accept: grant exactly what was requested.
            None => requested,
            Some(authorizer) => {
                let request = ConnectRequest {
                    remote: conn.remote_id(),
                    requested,
                    ticket_ok,
                };
                let decision =
                    match tokio::time::timeout(authorize_timeout, authorizer(request)).await {
                        Ok(decision) => decision,
                        // Nobody answered the prompt in time: count it as a refusal.
                        Err(_) => Decision::Reject(RejectReason::Unauthorized),
                    };
                match decision {
                    Decision::Allow(p) => clamp_grant(p, requested),
                    Decision::Reject(reason) => {
                        reply_and_close(&conn, &mut send, &rejected(reason.clone())).await;
                        return Ok(AcceptOutcome::Rejected(reason));
                    }
                }
            }
        }
    };

    let negotiated_codec =
        select_best_codec(host_codecs, &capabilities.codecs).unwrap_or(offer.codec);
    let welcome = ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: offer.display,
        codec: negotiated_codec.as_u8(),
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
        flags: if granted == permission::CONTROL {
            announce_features
        } else {
            announce_features & !crate::protocol::FEATURE_REMOTE_POWER
        },
    };
    write_control(&mut send, &features).await.map_err(|e| {
        conn.close(0u32.into(), b"bye");
        AcceptError::Transport(e.to_string())
    })?;

    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (broadcast_tx, _) = broadcast::channel(CONTROL_QUEUE);
    let refused = Arc::new(AtomicU64::new(0));
    // Seeded with the announcement the proof loop consumed from the wire
    // (ruling R-2A-16): a `Features` the challenge loop already read never
    // reaches `read_task`, so the session's view starts from it. On every
    // other rung nothing was consumed, the seed stays 0 and `read_task`
    // records the in-flight announcement as before.
    let peer_features = watch::Sender::new(PeerFeatures::from_bits(ladder_features.unwrap_or(0)));
    tokio::spawn(read_task(
        recv,
        control_tx.clone(),
        broadcast_tx.clone(),
        granted,
        Arc::clone(&refused),
        peer_features.clone(),
    ));
    tokio::spawn(write_task(control_rx, send));

    Ok(AcceptOutcome::Session(ControlledSession {
        // Keep an endpoint handle for as long as the session lives: dropping
        // the last one closes the endpoint and every connection on it.
        endpoint: node.endpoint.clone(),
        conn,
        capabilities,
        negotiated_codec,
        permission: requested,
        granted,
        control_tx,
        last_action_ns: Arc::default(),
        broadcast_tx,
        refused,
        peer_features,
    }))
}

/// What the `Hello` exchange decided. `Reject` and `Busy` have already been
/// answered and the connection closed by the time they are returned.
enum Verdict {
    /// Accept; what happens next is the `Authorizing` + prompt machinery of
    /// `accept_inner` (or, without an authorizer, the requested permission
    /// as-is). The bool — `ticket_ok` — says whether the `Hello`'s token was
    /// one of this process's issued tickets: `true` from the ticket rung
    /// (and from the plain entry, whose exact-token check already passed),
    /// `false` from the rung-4 fall-through and from the dual-mode path (a
    /// correct proof under plan 2A's dual setting also goes to the prompt —
    /// no ticket vouched there, the code did). It rides into
    /// [`ConnectRequest`] so a prompt can hold the line "a ticket token is
    /// required" (plan 2A's auto-accept, review R1) without the ladder
    /// itself having to know any policy. The optional flags are the peer's
    /// `Features` announcement the proof loop consumed on the way here
    /// (`None` on every other construction site) — the same thread-out
    /// ruling R-2A-16 gives `Granted`, so the accepted session still sees
    /// what the peer speaks when dual mode routes through the prompt.
    Accept(Capabilities, u8, bool, Option<u64>),
    /// The ladder itself granted (the trusted list or a correct proof):
    /// `Welcome` goes out directly, with this grant and no `Authorizing`
    /// before it. Carries (capabilities, requested, granted, and the peer's
    /// `Features` flags the proof loop consumed from the wire, if any —
    /// `read_task` will never see those, so `accept_inner` seeds the
    /// session's view with them; ruling R-2A-16).
    Granted(Capabilities, u8, u8, Option<u64>),
    Reject(RejectReason),
    Busy,
    Broken(AcceptError),
}

/// The Hello exchange: version, token, busy flag and codec support, each
/// checked in order and each failure answered and closed. Without `auth`
/// the exact-token check stands as it always did; with it the `Hello`'s
/// token travels to the ladder, which decides after the codec check.
/// Owned `auth` for the same `Send`-across-await reason as `accept_inner`.
async fn hello_verdict(
    conn: &Connection,
    send: &mut SendStream,
    recv: &mut RecvStream,
    token: [u8; 32],
    host_codecs: &[Codec],
    busy: bool,
    auth: Option<AuthCtx>,
) -> Verdict {
    let mut unknown = 0u32;
    let (capabilities, permission, hello_token) = loop {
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
                // The ladder entry does not reject on the token here: an
                // unknown token still has the trusted list, the challenge
                // and the prompt ahead of it. Only the plain entry keeps
                // the exact-token check.
                if auth.is_none() && !tokens_equal(&got, &token) {
                    reply_and_close(conn, send, &rejected(RejectReason::BadToken)).await;
                    return Verdict::Reject(RejectReason::BadToken);
                }
                break (capabilities, permission, got);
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
    if select_best_codec(host_codecs, &capabilities.codecs).is_none() {
        reply_and_close(conn, send, &rejected(RejectReason::NoCommonCodec)).await;
        return Verdict::Reject(RejectReason::NoCommonCodec);
    }
    match auth {
        // The plain entry: the exact-token check above already passed, so
        // the pairing is proven — `ticket_ok` is true.
        None => Verdict::Accept(capabilities, permission, true, None),
        Some(auth) => {
            auth_ladder(
                conn,
                send,
                recv,
                auth,
                &hello_token,
                capabilities,
                permission,
            )
            .await
        }
    }
}

/// The authorization ladder, entered after the codec check with the
/// `Hello`'s token in hand. Rungs in order: the trusted list admits without
/// a prompt; a ticket token this process issued proves the pairing and goes
/// straight to the prompt (a token is never quizzed with a code); the
/// password challenge runs on this same bidirectional stream, at most
/// [`MAX_PASSWORD_ATTEMPTS`] rounds, each with a fresh salt and nonce; a
/// peer still unanswered goes to the prompt. Every challenge/proof round
/// lives inside the caller's handshake bound; the trusted and prompt arms
/// return along the existing code, where `authorize_timeout` bounds the
/// user's answer. Owned `auth` — a `Box<dyn FnOnce>` is `Send` but not
/// `Sync`, so a borrow of the bundle could not cross an await.
async fn auth_ladder(
    conn: &Connection,
    send: &mut SendStream,
    recv: &mut RecvStream,
    auth: AuthCtx,
    hello_token: &[u8; 32],
    capabilities: Capabilities,
    requested: u8,
) -> Verdict {
    let AuthCtx {
        tokens,
        hooks,
        account_check,
    } = auth;
    let remote = conn.remote_id();

    let trusted = (hooks.trusted)(&remote);
    if let Some(check) = account_check
        && !hooks
            .password
            .as_ref()
            .is_some_and(|p| p.locked(&remote).is_some())
        && let Some(access) = check(remote).await
    {
        // A remembered view-only grant stays a ceiling, never a way around confirmation.
        let limit = clamp_grant(trusted.unwrap_or(permission::CONTROL), requested);
        return match access {
            AccountAccess::Confirm => Verdict::Accept(capabilities, limit, false, None),
            AccountAccess::Direct => Verdict::Granted(capabilities, requested, limit, None),
        };
    }

    // Rung 1: the trusted list (the caller composes the session grace in).
    if let Some(wish) = trusted {
        // No announcement is consumed here — whatever the peer sent after
        // its `Hello` still flies to `read_task`, which records it.
        return Verdict::Granted(capabilities, requested, clamp_grant(wish, requested), None);
    }

    // Rung 2: a ticket token proves the pairing was once confirmed on this
    // machine — the human still decides the permission, so straight to the
    // prompt and never a code challenge.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        // A clock before the epoch cannot vouch for any token.
        .unwrap_or(u64::MAX);
    if tokens.valid(hello_token, now_ms) {
        return Verdict::Accept(capabilities, requested, true, None);
    }

    // Rung 3: the password challenge, this same stream, bounded rounds.
    if let Some(password) = hooks.password.as_ref() {
        let mut attempts = 0u32;
        // The peer's `Features` announcement travels right behind its
        // `Hello`; the proof loop consumes it (ruling R-2A-16), so it is
        // threaded out with the grant — the first one wins.
        let mut announced: Option<u64> = None;
        loop {
            // A locked source is refused before any challenge is written —
            // and re-checked every round, so a lockout a previous answer
            // triggered cuts the exchange short.
            if password.locked(&remote).is_some() {
                reply_and_close(conn, send, &rejected(RejectReason::Unauthorized)).await;
                return Verdict::Reject(RejectReason::Unauthorized);
            }
            let Some(salt) = password.challenge_salt() else {
                // No code is configured: the prompt decides.
                break;
            };
            let mut nonce = [0u8; 32];
            if let Err(e) = getrandom::getrandom(&mut nonce) {
                return Verdict::Broken(AcceptError::Transport(format!(
                    "the challenge nonce's random source failed: {e}"
                )));
            }
            let challenge = ControlMessage::PasswordChallenge { salt, nonce };
            if let Err(e) = write_control(send, &challenge).await {
                return Verdict::Broken(AcceptError::Transport(e.to_string()));
            }
            let (client_nonce, proof, seen_features) = match read_password_proof(recv).await {
                Ok(answer) => answer,
                Err(e) => return Verdict::Broken(e),
            };
            announced = announced.or(seen_features);
            attempts += 1;
            match password.verify(&remote, &nonce, &client_nonce, &proof) {
                Ok(()) => {
                    // Plan 2A's dual mode: the composition asked for the
                    // prompt after the proof — fall to the prompt rung, so
                    // `Authorizing` goes out and only the human's consent
                    // yields the `Welcome`. `ticket_ok` stays false (no
                    // ticket vouched here; the code did), and the
                    // announcement this loop consumed is threaded out so
                    // the accepted session still sees it (ruling R-2A-16).
                    if password.prompt_after_proof() {
                        return Verdict::Accept(capabilities, requested, false, announced);
                    }
                    // A proof grants at most control, through the same clamp
                    // every granting path shares: a view request stays a
                    // view grant, and an unknown permission byte counts as
                    // view-only (review round 1, Required 1 — the plan's
                    // `min(requested, CONTROL)` shorthand meant this clamp).
                    let granted = clamp_grant(permission::CONTROL, requested);
                    return Verdict::Granted(capabilities, requested, granted, announced);
                }
                Err(PasswordAttemptError::Locked(_)) => {
                    reply_and_close(conn, send, &rejected(RejectReason::Unauthorized)).await;
                    return Verdict::Reject(RejectReason::Unauthorized);
                }
                Err(_) if attempts >= MAX_PASSWORD_ATTEMPTS => {
                    // Wrong and Internal both spend an attempt.
                    reply_and_close(conn, send, &rejected(RejectReason::Unauthorized)).await;
                    return Verdict::Reject(RejectReason::Unauthorized);
                }
                // Attempts remain: another round, a fresh salt and nonce.
                Err(_) => {}
            }
        }
    }

    // Rung 4: the prompt (the existing path after the verdict; plan 2A's
    // dual mode reaches the same machinery from the proof rung above, which
    // returns its own `Accept` carrying the announcement it consumed). With
    // no prompt configured the composition is empty — accept_inner refuses
    // such a peer instead of auto-granting (review round 1, S1). Nothing
    // above admitted this peer, so `ticket_ok` is false: the prompt is
    // told no ticket vouched for it (review R1).
    Verdict::Accept(capabilities, requested, false, None)
}

/// Reads messages until a `PasswordProof` arrives. Non-proof messages are
/// skipped — `Unknown` bodies (a newer peer's messages) and decodable ones
/// this rung does not consume — up to [`MAX_UNKNOWN_HELLOS`] in total, the
/// same bound the Hello loop uses. The one exception is the peer's
/// `Features` announcement: the controller writes it right behind its
/// `Hello`, so on this rung it is already in flight and would otherwise
/// never reach `read_task` — the first one is recorded and returned, so the
/// accepted session still sees what the peer speaks (ruling R-2A-16); any
/// further `Features` counts against the bound like the rest, and the
/// first wins.
async fn read_password_proof(
    recv: &mut RecvStream,
) -> Result<([u8; 16], [u8; 32], Option<u64>), AcceptError> {
    let mut skipped = 0u32;
    let mut features = None;
    loop {
        match read_control(recv).await {
            Ok(ControlMessage::PasswordProof {
                client_nonce,
                proof,
            }) => return Ok((client_nonce, proof, features)),
            Ok(ControlMessage::Features { flags }) if features.is_none() => {
                features = Some(flags);
            }
            Ok(_) | Err(ControlReadError::Unknown) => {
                skipped += 1;
                if skipped > MAX_UNKNOWN_HELLOS {
                    return Err(AcceptError::Handshake(format!(
                        "no password proof after skipping {MAX_UNKNOWN_HELLOS} messages"
                    )));
                }
            }
            Err(ControlReadError::TooLarge | ControlReadError::Closed) => {
                return Err(AcceptError::Transport(
                    "the control stream ended mid-challenge".into(),
                ));
            }
            Err(ControlReadError::Read(e)) => return Err(AcceptError::Transport(e.to_string())),
        }
    }
}

/// The grant clamp every granting path shares: control only to a session
/// that asked for control; a view-only request can never become
/// controllable, and unknown permission bytes count as view-only. Public so
/// the app's prompt (plan Task 11's trust write) stores the same clamped
/// permission the ladder will grant — one clamp, one source of truth.
pub fn clamp_grant(wish: u8, requested: u8) -> u8 {
    if requested == permission::CONTROL && wish == permission::CONTROL {
        permission::CONTROL
    } else {
        permission::VIEW
    }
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

fn view_control_allowed(message: &ControlMessage, mac_host: bool) -> bool {
    matches!(
        message,
        ControlMessage::KeyframeRequest { .. }
            | ControlMessage::ReceiverReport(_)
            | ControlMessage::StreamReport(_)
    ) || (mac_host && matches!(message, ControlMessage::SetVideoPaused { .. }))
}

/// Control receive loop: answers `Ping` immediately, records the peer's
/// `Features` announcement for [`ControlledSession::peer_features`], and
/// fans everything else out to subscribers. A session whose grant is not
/// [`permission::CONTROL`] enforces an explicit read-only allowlist — only
/// `KeyframeRequest`, `ReceiverReport`, and `StreamReport` (in addition to
/// `Ping` and `Features` handled above) are accepted. On macOS a viewer also
/// explicitly starts/stops screen capture via `SetVideoPaused`. All other inbound
/// control messages are refused and counted with the refused streams. Ends
/// with a log line on any stream error.
async fn read_task(
    mut recv: RecvStream,
    control_tx: mpsc::Sender<ControlMessage>,
    broadcast_tx: broadcast::Sender<ControlMessage>,
    granted: u8,
    refused: Arc<AtomicU64>,
    peer_features: watch::Sender<PeerFeatures>,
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
                peer_features.send_replace(PeerFeatures::from_bits(flags));
            }
            // Send errors only mean nobody subscribed; keep reading.
            Ok(msg) => {
                if granted != permission::CONTROL
                    && !view_control_allowed(&msg, cfg!(target_os = "macos"))
                {
                    warn!(
                        ?msg,
                        "a view-only controller sent a non-allowlisted control message; refusing it"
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
    negotiated_codec: Codec,
    permission: u8,
    /// What was actually granted; `permission` stays what was requested.
    granted: u8,
    /// Outgoing control messages, drained by the writer task.
    control_tx: mpsc::Sender<ControlMessage>,
    /// Fan-out of incoming control messages, filled by the reader task.
    broadcast_tx: broadcast::Sender<ControlMessage>,
    /// Shared with this session's capture thread, including after a rebuild.
    pub(crate) last_action_ns: Arc<AtomicU64>,
    /// Streams [`next_incoming`](Self::next_incoming) stopped instead of
    /// handing out — view-only input/clipboard streams and unknown kinds —
    /// plus the `SetClipboardSync` and `SetSpeakerMute` messages the read
    /// task refuses for a view-only session. Shared with the read task
    /// behind an `Arc`.
    refused: Arc<AtomicU64>,
    /// The bits the controller announced in its `Features` message; zero
    /// until one arrives (an older build announces none).
    peer_features: watch::Sender<PeerFeatures>,
}

impl ControlledSession {
    pub(crate) fn try_echo_input(&self, sent_ns: u64, applied_ns: u64) -> bool {
        // A busy control stream must never block input or consume a sample.
        self.permission() == crate::protocol::permission::CONTROL
            && self
                .peer_features()
                .has(crate::protocol::FEATURE_INPUT_ECHO)
            && self
                .control_tx
                .try_send(ControlMessage::InputApplied {
                    sent_ns,
                    applied_ns,
                })
                .is_ok()
    }

    /// The controller's node id, as presented in the TLS handshake
    /// (`conn.remote_id()`): who is connected on the far end of this session.
    pub fn remote_id(&self) -> EndpointId {
        self.conn.remote_id()
    }

    /// The capability table the controller advertised in its `Hello`.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// The video codec negotiated during the `Hello`/`Welcome` handshake.
    pub fn negotiated_codec(&self) -> Codec {
        self.negotiated_codec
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

    /// The selected IP path only. A relay or a candidate still being probed
    /// must never qualify for a physical LAN bitrate.
    pub fn selected_peer_addr(&self) -> Option<std::net::SocketAddr> {
        let paths = self.conn.paths();
        let selected = paths.iter().find(|path| path.is_selected())?;
        match selected.remote_addr() {
            iroh::TransportAddr::Ip(addr) => Some(*addr),
            _ => None,
        }
    }

    /// Which kind of network path the session rides on: the same
    /// discrimination
    /// [`ControllerSession::connection_info`](super::controller::ControllerSession::connection_info)
    /// makes from `conn.paths()`'s selected path (relay, direct IP, or
    /// unknown) — [`super::controller::PathKind`]. The app clamps a relay
    /// session's starting bitrate with it (plan Task 13), once per session.
    pub fn path_kind(&self) -> super::controller::PathKind {
        let paths = self.conn.paths();
        let selected = paths
            .iter()
            .find(|path| path.is_selected())
            .or_else(|| paths.iter().next());
        match selected {
            None => super::controller::PathKind::Unknown,
            Some(path) if path.is_relay() => super::controller::PathKind::Relay,
            Some(path) if path.is_ip() => super::controller::PathKind::Direct,
            Some(_) => super::controller::PathKind::Unknown,
        }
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
        *self.peer_features.borrow()
    }

    /// Subscribe before checking the initial capabilities. The read task
    /// consumes later announcements without forwarding them to control subscribers.
    pub fn subscribe_peer_features(&self) -> watch::Receiver<PeerFeatures> {
        self.peer_features.subscribe()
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

    /// Accepts the next incoming bidirectional stream opened by the
    /// controller (used by optional subsystems such as port forwarding).
    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream), SessionError> {
        self.conn
            .accept_bi()
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// Records a refused optional subsystem request (e.g. unauthorized port forward).
    pub(crate) fn record_refused(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    /// Opens a fresh unidirectional stream for one video frame and writes the
    /// kind tag plus the frame header; payload follows via the [`VideoWriter`].
    /// A keyframe goes out at [`priority::HIGH`], ahead of the small P-frames
    /// opened just before or after it, so picture recovery starts with a
    /// frame that decodes on its own.
    pub async fn open_video(&self, header: &FrameHeader) -> Result<VideoWriter, SessionError> {
        let mut writer = self.reserve_video(header).await?;
        writer
            .send
            .write_all(&video_prefix(StreamKind::Video, header))
            .await
            .map_err(write_error)?;
        Ok(writer)
    }

    /// A stream slot alone does not guarantee any connection send credit.
    /// Buffer the header under the opening deadline, returning only the
    /// remainder of the encoder allocation for the payload deadline.
    pub(crate) async fn open_owned_video(
        &self,
        header: &FrameHeader,
        data: Bytes,
    ) -> Result<(VideoWriter, Bytes), SessionError> {
        let mut writer = self.reserve_video(header).await?;
        let prefix = video_prefix(StreamKind::Video, header);
        let rest = enqueue_prefix(&mut writer.send, &prefix, data).await?;
        Ok((writer, rest))
    }

    async fn reserve_video(&self, header: &FrameHeader) -> Result<VideoWriter, SessionError> {
        let send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        priority::apply(&send, priority::for_frame(header.is_keyframe()));
        // A large IDR can leave several dependent frames ready at once.
        // Finish the oldest P-frame first. Round-robin delivery starts all
        // their read deadlines together and bursts completions at the decoder.
        // Keyframes still share HIGH fairly with control, and FEC stripes
        // keep their own interleaved scheduling.
        if !header.is_keyframe() {
            send.set_incremental(false)
                .map_err(|e| SessionError::Open(e.to_string()))?;
        }
        Ok(VideoWriter { send })
    }

    /// Keep the stream empty until we know the number of available stripes.
    /// A separate prefix packet can otherwise start a frame's read deadline
    /// before even the first data shard has had a chance to leave the sender.
    pub(crate) async fn reserve_stripe(
        &self,
        frame: &FrameHeader,
    ) -> Result<SendStream, SessionError> {
        let send = self
            .conn
            .open_uni()
            .await
            .map_err(|e| SessionError::Open(e.to_string()))?;
        priority::apply(&send, priority::for_frame(frame.is_keyframe()));
        Ok(send)
    }

    pub(crate) async fn write_first_shard(
        send: &mut SendStream,
        frame: &FrameHeader,
        shard: &crate::protocol::ShardHeader,
        data: Bytes,
    ) -> Result<Bytes, SessionError> {
        enqueue_prefix(send, &stripe_prefix(frame, shard), data).await
    }

    /// Closes the connection with the controller gracefully.
    pub async fn close(&self) {
        // A second local close would replace the peer's reason with
        // LocallyClosed before the session owner can inspect it.
        if self.conn.close_reason().is_none() {
            self.conn.close(0u32.into(), b"bye");
        }
    }

    /// Queued work may survive a closed connection while the session drains.
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    /// Only the controller's explicit end-of-session signal cancels resume.
    pub fn controller_disconnected(&self) -> bool {
        matches!(
            self.conn.close_reason(),
            Some(iroh::endpoint::ConnectionError::ApplicationClosed(close))
                if close.error_code == VarInt::from(super::controller::CONTROLLER_DISCONNECT)
        )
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

// Queue the kind and header in one transport write for both ordinary
// frames and FEC stripes. The receiver still reads the same wire prefix.
fn video_prefix(kind: StreamKind, header: &FrameHeader) -> [u8; 1 + FRAME_HEADER_LEN] {
    let mut prefix = [0; 1 + FRAME_HEADER_LEN];
    prefix[0] = kind as u8;
    prefix[1..].copy_from_slice(&header.encode());
    prefix
}

fn stripe_prefix(
    frame: &FrameHeader,
    shard: &crate::protocol::ShardHeader,
) -> [u8; 1 + FRAME_HEADER_LEN + crate::protocol::SHARD_HEADER_LEN] {
    let mut bytes = [0; 1 + FRAME_HEADER_LEN + crate::protocol::SHARD_HEADER_LEN];
    let (first, last) = bytes.split_at_mut(1 + FRAME_HEADER_LEN);
    first.copy_from_slice(&video_prefix(StreamKind::VideoShard, frame));
    last.copy_from_slice(&shard.encode());
    bytes
}

// Keep the wire prefix and payload together in the common one-write case.
// Under byte-level flow control, noq advances the slice past complete
// chunks and trims a partial one. Never replay the accepted payload bytes.
async fn enqueue_prefix(
    send: &mut SendStream,
    prefix: &[u8],
    data: Bytes,
) -> Result<Bytes, SessionError> {
    let mut chunks = [Bytes::copy_from_slice(prefix), data];
    let mut pending = chunks.as_mut_slice();
    while pending.len() == 2 {
        send.write_many_chunks(&mut pending)
            .await
            .map_err(VideoWriter::payload_error)?;
    }
    Ok(pending.first_mut().map(std::mem::take).unwrap_or_default())
}

/// A per-frame stream. The public [`ControlledSession::open_video`] method
/// submits the prefix before returning to incremental payload writers.
#[derive(Debug)]
pub struct VideoWriter {
    send: SendStream,
}

impl VideoWriter {
    /// Writes one chunk of frame payload.
    pub async fn write_payload(&mut self, data: &[u8]) -> Result<(), SessionError> {
        self.send.write_all(data).await.map_err(Self::payload_error)
    }

    /// Transfer the encoder's allocation to QUIC without copying the payload.
    pub(crate) async fn write_remainder(&mut self, data: Bytes) -> Result<(), SessionError> {
        if data.is_empty() {
            return Ok(());
        }
        self.send
            .write_chunk(data)
            .await
            .map_err(Self::payload_error)
    }

    pub(crate) fn payload_error(err: WriteError) -> SessionError {
        // Receiver STOP is a deliberate discard, not a transport failure.
        match err {
            WriteError::Stopped(code) => SessionError::Stopped(code),
            other => write_error(other),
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

    #[test]
    fn mac_viewers_can_request_only_video_without_control_privileges() {
        for paused in [true, false] {
            let msg = ControlMessage::SetVideoPaused { paused };
            assert!(view_control_allowed(&msg, true));
            assert!(!view_control_allowed(&msg, false));
        }
        for msg in [
            ControlMessage::SetGamepadEnabled { enabled: true },
            ControlMessage::SetTargetFps { fps: 60 },
            ControlMessage::PowerRequest {
                action: crate::protocol::PowerAction::Shutdown,
            },
        ] {
            assert!(!view_control_allowed(&msg, true));
            assert!(!view_control_allowed(&msg, false));
        }
    }

    #[tokio::test]
    async fn plain_delta_frames_finish_in_order_without_serializing_control_or_fec() {
        let (remote, _controller) = crate::testutil::connected_pair().await;
        let mut header = FrameHeader {
            seq: 0,
            capture_ns: 0,
            codec: Codec::H264.as_u8(),
            flags: crate::protocol::FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 4096,
        };
        let idr = remote.open_video(&header).await.unwrap();
        assert_eq!(idr.send.priority().unwrap(), priority::HIGH);
        assert!(idr.send.incremental().unwrap());
        header.seq = 1;
        header.flags = 0;
        let delta = remote.open_video(&header).await.unwrap();
        assert_eq!(delta.send.priority().unwrap(), priority::VIDEO);
        assert!(!delta.send.incremental().unwrap());
        header.seq = 2;
        let stripe = remote.reserve_stripe(&header).await.unwrap();
        assert_eq!(stripe.priority().unwrap(), priority::VIDEO);
        assert!(stripe.incremental().unwrap());
        remote.close().await;
    }

    #[test]
    fn batched_stripe_prefix_preserves_the_wire_layout_even_with_partial_credit() {
        let frame = FrameHeader {
            seq: 71,
            capture_ns: 42,
            codec: Codec::H264.as_u8(),
            flags: crate::protocol::FLAG_KEYFRAME,
            display_id: 1,
            width: 1920,
            height: 1080,
            payload_len: 4093,
        };
        let plan = crate::protocol::FramePlan::for_payload(frame.payload_len, 8, 8).unwrap();
        for count in 1..=plan.stripe_count() {
            for stripe in 0..count {
                let shard = plan.header(stripe, count, frame.payload_len);
                let bytes = stripe_prefix(&frame, &shard);
                assert_eq!(bytes[0], StreamKind::VideoShard as u8);
                assert_eq!(&bytes[1..1 + FRAME_HEADER_LEN], frame.encode().as_slice());
                assert_eq!(&bytes[1 + FRAME_HEADER_LEN..], shard.encode().as_slice());
            }
        }
    }

    /// 一条授予 CONTROL 的最小会话：字段都在本模块可见，直接构造，省去整
    /// 套握手——这里只测 `next_incoming` 的取流循环。
    #[test]
    fn select_best_codec_prefers_host_order_and_falls_back_to_h264() {
        let host = [Codec::Hevc, Codec::Av1, Codec::H264];
        assert_eq!(
            select_best_codec(&host, &[Codec::H264.as_u8(), Codec::Hevc.as_u8()]),
            Some(Codec::Hevc)
        );
        assert_eq!(
            select_best_codec(&host, &[Codec::Av1.as_u8(), Codec::H264.as_u8()]),
            Some(Codec::Av1)
        );
        // Legacy v0.2.0 controller advertising only H.264.
        assert_eq!(
            select_best_codec(&host, &[Codec::H264.as_u8()]),
            Some(Codec::H264)
        );
        assert_eq!(select_best_codec(&host, &[99]), None);
    }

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
            negotiated_codec: Codec::H264,
            permission: permission::CONTROL,
            granted: permission::CONTROL,
            control_tx,
            last_action_ns: Arc::default(),
            broadcast_tx,
            refused: Arc::new(AtomicU64::new(0)),
            peer_features: watch::Sender::new(PeerFeatures::from_bits(0)),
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
        assert!(
            session
                .selected_peer_addr()
                .is_some_and(|addr| { addr.ip().to_canonical().is_loopback() && addr.port() != 0 })
        );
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

    /// 评审第一轮 S2：insert 也要剪过期项——一个只轮换票据、从不走阶梯
    /// 接受连接的进程，它的令牌表不得无界增长（R-2A-12 的形状）。
    #[test]
    fn expired_tickets_are_pruned_on_insert() {
        let tokens = TicketTokens::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test: the clock is before the epoch")
            .as_millis() as u64;
        // 插入即过期的令牌当次就被剪掉，不再等到下一次 valid。
        tokens.insert([1u8; 32], now.saturating_sub(1_000));
        tokens.insert([2u8; 32], now.saturating_sub(1));
        tokens.insert([3u8; 32], now + 60_000);
        tokens.insert([4u8; 32], now + 60_000);
        let entries = tokens
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(entries.len(), 2, "expired tickets must not accumulate");
        assert!(entries.iter().any(|&(token, _)| token == [3u8; 32]));
        assert!(entries.iter().any(|&(token, _)| token == [4u8; 32]));
        drop(entries);
        // 未过期的令牌照常有效，过期的查不到。
        assert!(tokens.valid(&[3u8; 32], now));
        assert!(!tokens.valid(&[1u8; 32], now));
    }
}
