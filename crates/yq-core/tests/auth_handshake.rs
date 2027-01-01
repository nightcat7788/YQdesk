//! The controlled side's authorization ladder (plan 2A Task 4) and the
//! controller that drives it by address (plan 2A Task 5).
//!
//! A bare peer hand-speaks the handshake over a loopback pair — the style
//! of `controller.rs`'s `loopback_pair` and `tests/common`'s `raw_hello` —
//! while the controlled side runs the ladder entry
//! `accept_controller_auth_within`. The rungs, in order: the trusted list
//! (no prompt, no challenge), a ticket token this process issued (straight
//! to the prompt, never a code), the password challenge on this same
//! bidirectional stream (at most `MAX_PASSWORD_ATTEMPTS` rounds, each with
//! a fresh salt and nonce, so a recorded proof never replays), then the
//! interactive prompt. The old `accept_controller*` entries keep their
//! byte-for-byte behavior — `controlled_session.rs` pins that.
//!
//! Task 5's half runs the real controller entry `connect_controller_addr`
//! against the same ladder: a supplied code is proven round by round, a
//! missing code ends in `ConnectError::PasswordRequired`, a wrong code in
//! `Rejected(Unauthorized)`, and the address path inherits the ticket
//! path's pin protection untouched (TOFU on the first visit, refused with
//! `IdentityChanged` when the key changed — a directory pointing at the
//! wrong machine is stopped before anything is sent).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::EndpointAddr;
use iroh::EndpointId;
use iroh::SecretKey;
use iroh::endpoint::{Connection, RecvStream, SendStream};

use yq_core::auth::{PasswordRecord, compute_proof, proof_key, verify_proof};
use yq_core::pin::{PinCheck, PinStore};
use yq_core::protocol::{
    ALPN, Capabilities, Codec, ControlMessage, DisplayInfo, FEATURE_AUDIO, FEATURE_FILE_TRANSFER,
    PROTOCOL_VERSION, RejectReason, permission, read_control, write_control,
};
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, AccountAccess, AuthHooks, AuthorizerBoxed, ConnectRequest,
    Decision, MAX_PASSWORD_ATTEMPTS, PasswordAttemptError, PasswordVerifier, TicketTokens,
    VideoOffer, ZERO_TOKEN, accept_controller_auth, accept_controller_auth_codecs_with_account,
    accept_controller_auth_within,
};
use yq_core::transport::controller::{
    ConnectError, ControllerSession, PASSWORD_ATTEMPTS, PasswordInput,
    connect_controller_addr_within,
};
use yq_core::transport::{EndpointConfig, NodeEndpoint, build_endpoint};

/// The challenge/proof tests' record: the salt the verifier hands out and
/// the code the bare peer derives its key from.
const SALT: [u8; 16] = [7u8; 16];
const CODE: &str = "82531496";

/// Everything gets a hard bound: a handshake test that hangs dies here.
const TEST_BOUND: Duration = Duration::from_secs(5);

/// The password tests' wider bound. Two to four Argon2id derivations
/// (19 MiB, t = 2) ride in one of these tests — about a second each in a
/// debug build on a loaded machine — so the 5 s bound would trip without
/// any hang. The bound only has to catch a hang: the connect's own 4 s
/// bounds end every stuck exchange long before it fires.
const ARGON_BOUND: Duration = Duration::from_secs(30);

/// A verifier over one fixed record: `challenge_salt` always hands out the
/// record's salt and `verify` recomputes the expected proof with Task 2's
/// `verify_proof` — the same math the product assembly runs, minus its
/// limiter. `locked` answers the pre-challenge lockout gate (never locked
/// unless the test sets it).
struct TestVerifier {
    salt: [u8; 16],
    code: &'static str,
    /// The controlled side's id: the proof binds both ends.
    controlled: EndpointId,
    /// `Some(retry_after_ms)` while this source is locked out.
    locked: Option<u64>,
}

impl PasswordVerifier for TestVerifier {
    fn challenge_salt(&self) -> Option<[u8; 16]> {
        Some(self.salt)
    }

    fn locked(&self, _remote: &EndpointId) -> Option<u64> {
        self.locked
    }

    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError> {
        if let Some(retry_after_ms) = self.locked {
            return Err(PasswordAttemptError::Locked(retry_after_ms));
        }
        let key = proof_key(self.code, &self.salt)
            .map_err(|e| PasswordAttemptError::Internal(e.to_string()))?;
        if verify_proof(
            &key,
            &self.salt,
            server_nonce,
            client_nonce,
            remote,
            &self.controlled,
            proof,
        ) {
            Ok(())
        } else {
            Err(PasswordAttemptError::Wrong)
        }
    }
}

/// A prompt that records it was asked and answers `Allow(what)`.
fn prompt_flag(flag: &Arc<AtomicBool>, what: u8) -> AuthorizerBoxed {
    let flag = Arc::clone(flag);
    Box::new(move |_request: ConnectRequest| {
        let flag = Arc::clone(&flag);
        Box::pin(async move {
            flag.store(true, Ordering::SeqCst);
            Decision::Allow(what)
        }) as Pin<Box<dyn Future<Output = Decision> + Send>>
    })
}

/// The trusted-closure type [`AuthHooks::trusted`] carries.
type TrustedFn = Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync>;

/// Admits nobody: the trusted closure every non-trusted test uses.
fn never_trusted() -> TrustedFn {
    Arc::new(|_| None)
}

fn offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: Codec::H264,
        width: 1920,
        height: 1080,
    }
}

fn welcome(granted: u8) -> ControlMessage {
    ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: Codec::H264.as_u8(),
        width: 1920,
        height: 1080,
        granted,
    }
}

/// A controlled-side and a bare-peer endpoint on loopback, both bound
/// `127.0.0.1:0`. Both must live for the whole test — dropping the last
/// handle closes the endpoint and every connection on it.
async fn build_ends() -> (NodeEndpoint, NodeEndpoint) {
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        accept: true,
        ..Default::default()
    })
    .await
    .expect("test: binding the controlled endpoint");
    let peer = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .await
    .expect("test: binding the bare peer endpoint");
    (controlled, peer)
}

/// Spawns one `accept_controller_auth` round on the controlled end. iroh
/// only drives an inbound handshake while a task polls `accept()`, so this
/// runs before the dial.
fn spawn_accept(
    controlled: &NodeEndpoint,
    tokens: TicketTokens,
    hooks: AuthHooks,
    announce_features: u64,
) -> tokio::task::JoinHandle<Result<AcceptOutcome, AcceptError>> {
    let controlled = controlled.clone();
    tokio::spawn(async move {
        accept_controller_auth(
            &controlled,
            offer(),
            false,
            tokens,
            hooks,
            announce_features,
        )
        .await
    })
}

/// Spawns one `accept_controller_auth_within` round with explicit bounds —
/// the same ladder through the knobs entry.
fn spawn_accept_within(
    controlled: &NodeEndpoint,
    tokens: TicketTokens,
    hooks: AuthHooks,
    handshake_timeout: Duration,
    authorize_timeout: Duration,
    announce_features: u64,
) -> tokio::task::JoinHandle<Result<AcceptOutcome, AcceptError>> {
    let controlled = controlled.clone();
    tokio::spawn(async move {
        accept_controller_auth_within(
            &controlled,
            offer(),
            false,
            tokens,
            hooks,
            handshake_timeout,
            authorize_timeout,
            announce_features,
        )
        .await
    })
}

/// Dials the controlled endpoint from the bare peer and opens its control
/// stream, ready for the `Hello`.
async fn dial_and_open(
    controlled: &NodeEndpoint,
    peer: &NodeEndpoint,
) -> (Connection, SendStream, RecvStream) {
    let conn = peer
        .endpoint
        .connect(controlled.addr.clone(), ALPN)
        .await
        .expect("test: the loopback dial failed");
    let (send, recv) = conn
        .open_bi()
        .await
        .expect("test: opening the bare peer's control stream failed");
    (conn, send, recv)
}

/// The bare peer says hello asking `requested`, carrying `token`.
async fn say_hello(send: &mut SendStream, token: [u8; 32], requested: u8) {
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token,
        capabilities: Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        },
        permission: requested,
    };
    write_control(send, &hello)
        .await
        .expect("test: sending the Hello failed");
}

/// Reads one control message off the bare peer's stream.
async fn read_msg(recv: &mut RecvStream) -> ControlMessage {
    read_control(recv)
        .await
        .expect("test: reading a control message failed")
}

/// The bare peer answers one challenge correctly for [`CODE`]; returns the
/// answer it gave, for the replay test.
async fn answer_proof(
    send: &mut SendStream,
    salt: [u8; 16],
    nonce: [u8; 32],
    peer_id: &EndpointId,
    controlled_id: &EndpointId,
) -> ([u8; 16], [u8; 32]) {
    let key = proof_key(CODE, &salt).expect("test: deriving the proof key failed");
    let client_nonce = [9u8; 16];
    let proof = compute_proof(&key, &salt, &nonce, &client_nonce, peer_id, controlled_id);
    write_control(
        send,
        &ControlMessage::PasswordProof {
            client_nonce,
            proof,
        },
    )
    .await
    .expect("test: sending the proof failed");
    (client_nonce, proof)
}

#[tokio::test]
async fn a_trusted_peer_is_welcomed_without_prompt_or_challenge() {
    tokio::time::timeout(TEST_BOUND, async {
        let prompted = Arc::new(AtomicBool::new(false));
        let hooks = AuthHooks {
            trusted: Arc::new(|_: &EndpointId| Some(permission::CONTROL)) as TrustedFn,
            password: None,
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        let (controlled, peer) = build_ends().await;
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;

        // The first reply is the Welcome itself — no `Authorizing` before
        // it, no `PasswordChallenge`, nothing.
        let reply = read_msg(&mut recv).await;
        assert_eq!(
            reply,
            welcome(permission::CONTROL),
            "a trusted peer must be welcomed directly"
        );
        // The feature announcement follows on the same stream (0 here).
        assert_eq!(
            read_msg(&mut recv).await,
            ControlMessage::Features { flags: 0 }
        );

        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        let AcceptOutcome::Session(session) = outcome else {
            panic!("expected a session")
        };
        assert_eq!(session.granted(), permission::CONTROL);
        assert_eq!(session.permission(), permission::CONTROL);
        assert!(
            !prompted.load(Ordering::SeqCst),
            "the prompt must not be asked for a trusted peer"
        );
    })
    .await
    .expect("the trusted test did not finish within 5s");
}

#[tokio::test]
async fn a_correct_proof_is_welcomed() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let password: Arc<dyn PasswordVerifier> = Arc::new(TestVerifier {
            salt: SALT,
            code: CODE,
            controlled: controlled.addr.id,
            locked: None,
        });
        let prompted = Arc::new(AtomicBool::new(false));

        // A CONTROL request: the proof grants min(requested, CONTROL).
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::clone(&password)),
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;

        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv).await else {
            panic!("expected a PasswordChallenge")
        };
        assert_eq!(salt, SALT);
        answer_proof(&mut send, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(
            read_msg(&mut recv).await,
            welcome(permission::CONTROL),
            "a correct proof must welcome a CONTROL request with CONTROL"
        );
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(outcome, AcceptOutcome::Session(_)));
        assert!(
            !prompted.load(Ordering::SeqCst),
            "the prompt must not be asked when the proof passed"
        );

        // A VIEW request stays view-only: the clamp is today's — a proof
        // never raises a view request to control.
        let hooks2 = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::clone(&password)),
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        let accept2 = spawn_accept(&controlled, TicketTokens::default(), hooks2, 0);
        let (_conn2, mut send2, mut recv2) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send2, ZERO_TOKEN, permission::VIEW).await;
        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv2).await else {
            panic!("expected a PasswordChallenge on the second round")
        };
        answer_proof(&mut send2, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(
            read_msg(&mut recv2).await,
            welcome(permission::VIEW),
            "a correct proof must keep a VIEW request at VIEW"
        );
        assert!(matches!(
            accept2.await.expect("test: the accept task panicked"),
            Ok(AcceptOutcome::Session(_))
        ));
    })
    .await
    .expect("the correct-proof test did not finish within 30s");
}

#[tokio::test]
async fn a_wrong_proof_gets_three_challenges_then_reject() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: None,
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;

        // Answer every challenge with a wrong value; count the challenges.
        let mut challenges = 0u32;
        loop {
            match read_msg(&mut recv).await {
                ControlMessage::PasswordChallenge { .. } => {
                    challenges += 1;
                    write_control(
                        &mut send,
                        &ControlMessage::PasswordProof {
                            client_nonce: [0u8; 16],
                            proof: [0xffu8; 32],
                        },
                    )
                    .await
                    .expect("test: sending the wrong proof failed");
                }
                ControlMessage::Reject {
                    reason: RejectReason::Unauthorized,
                } => break,
                other => panic!("unexpected message during the challenge: {other:?}"),
            }
        }
        assert_eq!(
            challenges, 3,
            "the peer must see exactly MAX_PASSWORD_ATTEMPTS challenges"
        );
        assert_eq!(MAX_PASSWORD_ATTEMPTS, 3);
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(
            outcome,
            AcceptOutcome::Rejected(RejectReason::Unauthorized)
        ));
    })
    .await
    .expect("the wrong-proof test did not finish within 30s");
}

#[tokio::test]
async fn a_replayed_proof_is_wrong() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let password: Arc<dyn PasswordVerifier> = Arc::new(TestVerifier {
            salt: SALT,
            code: CODE,
            controlled: controlled.addr.id,
            locked: None,
        });

        // Round 1: a correct answer; record the proof and its nonce.
        let hooks1 = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::clone(&password)),
            prompt: None,
        };
        let accept1 = spawn_accept(&controlled, TicketTokens::default(), hooks1, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;
        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv).await else {
            panic!("expected a PasswordChallenge in round 1")
        };
        let (client_nonce, proof) =
            answer_proof(&mut send, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(read_msg(&mut recv).await, welcome(permission::CONTROL));
        assert!(matches!(
            accept1.await.expect("test: the accept task panicked"),
            Ok(AcceptOutcome::Session(_))
        ));

        // Round 2: a fresh connection challenges with a fresh nonce; the
        // recorded proof — bound to round 1's nonce — must never pass. It
        // is replayed at every challenge until the connection ends in a
        // Reject.
        let hooks2 = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::clone(&password)),
            prompt: None,
        };
        let accept2 = spawn_accept(&controlled, TicketTokens::default(), hooks2, 0);
        let (_conn2, mut send2, mut recv2) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send2, ZERO_TOKEN, permission::CONTROL).await;
        let mut replays = 0u32;
        loop {
            match read_msg(&mut recv2).await {
                ControlMessage::PasswordChallenge {
                    salt: new_salt,
                    nonce: new_nonce,
                } => {
                    assert_eq!(new_salt, SALT);
                    assert_ne!(new_nonce, nonce, "every challenge must carry a fresh nonce");
                    write_control(
                        &mut send2,
                        &ControlMessage::PasswordProof {
                            client_nonce,
                            proof,
                        },
                    )
                    .await
                    .expect("test: replaying the proof failed");
                    replays += 1;
                }
                ControlMessage::Reject {
                    reason: RejectReason::Unauthorized,
                } => break,
                other => panic!("unexpected message during the replay: {other:?}"),
            }
        }
        assert!(replays >= 2, "the replayed proof must fail every round");
        let outcome = accept2
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(
            outcome,
            AcceptOutcome::Rejected(RejectReason::Unauthorized)
        ));
    })
    .await
    .expect("the replay test did not finish within 30s");
}

#[tokio::test]
async fn a_locked_out_peer_is_rejected_without_a_challenge() {
    tokio::time::timeout(TEST_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: Some(30_000),
            })),
            prompt: None,
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;

        // The first reply is the Reject itself: no PasswordChallenge ever.
        let reply = read_msg(&mut recv).await;
        assert_eq!(
            reply,
            ControlMessage::Reject {
                reason: RejectReason::Unauthorized
            },
            "a locked-out peer must be rejected before any challenge"
        );
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(
            outcome,
            AcceptOutcome::Rejected(RejectReason::Unauthorized)
        ));
    })
    .await
    .expect("the locked-out test did not finish within 5s");
}

#[tokio::test]
async fn a_valid_ticket_token_skips_the_password() {
    tokio::time::timeout(TEST_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let prompted = Arc::new(AtomicBool::new(false));
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test: the clock is before the epoch")
            .as_millis() as u64;
        let tokens = TicketTokens::default();
        tokens.insert([42u8; 32], now_ms + 3_600_000);
        // A verifier is configured — the token rung must still short-circuit
        // past the challenge: a ticket proves the pairing, the human sets
        // the permission.
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        // The `_within` entry: explicit bounds, exercise the knobs form.
        let accept = spawn_accept_within(
            &controlled,
            tokens,
            hooks,
            Duration::from_secs(10),
            Duration::from_secs(5),
            0,
        );
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, [42u8; 32], permission::CONTROL).await;

        // The prompt path announces first — never a PasswordChallenge.
        let first = read_msg(&mut recv).await;
        assert_eq!(
            first,
            ControlMessage::Authorizing,
            "a valid ticket goes straight to the prompt, not a challenge"
        );
        assert_eq!(read_msg(&mut recv).await, welcome(permission::CONTROL));
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(outcome, AcceptOutcome::Session(_)));
        assert!(
            prompted.load(Ordering::SeqCst),
            "the prompt callback must have been asked"
        );
    })
    .await
    .expect("the ticket test did not finish within 5s");
}

#[tokio::test]
async fn an_expired_or_unknown_token_goes_to_the_ladder() {
    tokio::time::timeout(TEST_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test: the clock is before the epoch")
            .as_millis() as u64;
        let tokens = TicketTokens::default();
        // An already-expired token stays in the list but admits nobody.
        tokens.insert([42u8; 32], now_ms.saturating_sub(1_000));
        let hooks = || AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: None,
        };

        // The expired token is not refused with BadToken: the ladder's
        // challenge rung answers instead.
        let accept = spawn_accept(&controlled, tokens, hooks(), 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, [42u8; 32], permission::CONTROL).await;
        let ControlMessage::PasswordChallenge { salt, .. } = read_msg(&mut recv).await else {
            panic!("an expired token must reach the challenge rung")
        };
        assert_eq!(salt, SALT);
        drop(send);
        drop(recv);
        let _ = accept.await;

        // A stranger token behaves the same: into the ladder, no BadToken.
        let accept2 = spawn_accept(&controlled, TicketTokens::default(), hooks(), 0);
        let (conn2, mut send2, mut recv2) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send2, [9u8; 32], permission::CONTROL).await;
        let ControlMessage::PasswordChallenge { .. } = read_msg(&mut recv2).await else {
            panic!("an unknown token must reach the challenge rung")
        };
        // Hang up before reaping the accept: its ladder is still waiting
        // for a proof, and only the reset of the streams ends it.
        drop(send2);
        drop(recv2);
        drop(conn2);
        let _ = accept2.await;
    })
    .await
    .expect("the token test did not finish within 5s");
}

#[tokio::test]
async fn the_announced_features_reach_the_bare_peer() {
    tokio::time::timeout(TEST_BOUND, async {
        const FLAGS: u64 = 0x1234_5678_9abc_def0;
        let hooks = AuthHooks {
            trusted: Arc::new(|_: &EndpointId| Some(permission::VIEW)),
            password: None,
            prompt: None,
        };
        let (controlled, peer) = build_ends().await;
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, FLAGS);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::VIEW).await;
        assert_eq!(read_msg(&mut recv).await, welcome(permission::VIEW));
        // The announce_features parameter is what the peer reads right after
        // the Welcome — the parameter is wired through.
        assert_eq!(
            read_msg(&mut recv).await,
            ControlMessage::Features { flags: FLAGS },
            "the chosen announce_features must reach the peer"
        );
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(outcome, AcceptOutcome::Session(_)));
    })
    .await
    .expect("the features test did not finish within 5s");
}

#[tokio::test]
async fn an_unknown_permission_byte_with_a_proof_is_view_only() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: None,
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        // Byte 200 is no permission the protocol defines. A correct proof
        // must still only ever grant through the clamp: view-only, never
        // whatever the raw Hello byte min()s to.
        say_hello(&mut send, ZERO_TOKEN, 200).await;
        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv).await else {
            panic!("expected a PasswordChallenge")
        };
        answer_proof(&mut send, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(
            read_msg(&mut recv).await,
            welcome(permission::VIEW),
            "an unknown permission byte must stay view-only even with a correct proof"
        );
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        let AcceptOutcome::Session(session) = outcome else {
            panic!("expected a session")
        };
        // The request is kept as asked; only the grant is clamped.
        assert_eq!(session.permission(), 200);
        assert_eq!(session.granted(), permission::VIEW);
    })
    .await
    .expect("the byte-200 test did not finish within 30s");
}

#[tokio::test]
async fn an_empty_composition_is_refused_not_auto_granted() {
    tokio::time::timeout(TEST_BOUND, async {
        // The mistake S1 guards: the trusted list admits nobody, no
        // verifier, no prompt — the ladder must refuse the peer, never
        // grant it what it asks (the plain entry's auto-accept keeps its
        // ticket requirement; the ladder entry has none).
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: None,
            prompt: None,
        };
        let (controlled, peer) = build_ends().await;
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;
        let reply = read_msg(&mut recv).await;
        assert_eq!(
            reply,
            ControlMessage::Reject {
                reason: RejectReason::Unauthorized
            },
            "an empty ladder composition must refuse, not auto-grant"
        );
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(
            outcome,
            AcceptOutcome::Rejected(RejectReason::Unauthorized)
        ));
    })
    .await
    .expect("the empty-composition test did not finish within 5s");
}

// ---------------------------------------------------------------------------
// Task 5: the controller side, by address, through the same ladder.
// ---------------------------------------------------------------------------

/// A verifier over one stored record — the product assembly's shape: the
/// record's hash *is* the proof key (Argon2id of the code under the
/// record's salt), so `verify` derives nothing at attempt time.
struct RecordVerifier {
    record: PasswordRecord,
    /// The controlled side's id: the proof binds both ends.
    controlled: EndpointId,
}

impl PasswordVerifier for RecordVerifier {
    fn challenge_salt(&self) -> Option<[u8; 16]> {
        Some(self.record.salt)
    }

    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError> {
        if verify_proof(
            &self.record.hash,
            &self.record.salt,
            server_nonce,
            client_nonce,
            remote,
            &self.controlled,
            proof,
        ) {
            Ok(())
        } else {
            Err(PasswordAttemptError::Wrong)
        }
    }
}

/// A verifier configured from `PasswordRecord::new(code)` — the salt is the
/// record's fresh random one.
fn record_verifier(code: &str, controlled: &EndpointId) -> Arc<dyn PasswordVerifier> {
    let record = PasswordRecord::new(code).expect("test: building the password record failed");
    Arc::new(RecordVerifier {
        record,
        controlled: *controlled,
    })
}

/// The capabilities the controller entry sends in its `Hello`.
fn controller_caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    }
}

/// The flags the controller announces in its `Features` message.
const CONTROLLER_FLAGS: u64 = 0xa5a5_0000_0000_0042;
/// The flags the controlled side announces after its `Welcome`.
const CONTROLLED_FLAGS: u64 = 0x1234_5678_9abc_def0;

/// The real controller entry with the knobs the tests choose: both bounds
/// explicit, the requested permission always CONTROL. Every caller already
/// runs under the file's hard `TEST_BOUND`.
async fn connect_addr(
    peer: &NodeEndpoint,
    addr: &EndpointAddr,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send,
    announce_features: u64,
) -> Result<ControllerSession, ConnectError> {
    connect_controller_addr_within(
        peer,
        addr,
        controller_caps(),
        permission::CONTROL,
        pins,
        password,
        on_authorizing,
        Duration::from_secs(4),
        Duration::from_secs(4),
        announce_features,
    )
    .await
}

/// Run the real controller without a code against a host with a password configured.
async fn account_connect(
    access: Option<AccountAccess>,
    remembered: Option<u8>,
    decision: Option<Decision>,
    locked: bool,
) -> Result<u8, ConnectError> {
    tokio::time::timeout(TEST_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let expect_prompt = decision.is_some();
        let hooks = AuthHooks {
            trusted: Arc::new(move |_| remembered),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: locked.then_some(30_000),
            })),
            prompt: Some(Box::new(move |request| {
                assert_eq!(request.remote, peer_id);
                assert_eq!(request.requested, remembered.unwrap_or(permission::CONTROL));
                assert!(!request.ticket_ok);
                Box::pin(async move { decision.expect("unexpected local prompt") })
            })),
        };
        let accept = accept_controller_auth_codecs_with_account(
            &controlled,
            offer(),
            &[Codec::H264],
            false,
            TicketTokens::default(),
            || {
                (
                    hooks,
                    Some(Box::new(move |remote| {
                        assert!(!locked, "a locked peer must not trigger account lookup");
                        assert_eq!(remote, peer_id);
                        Box::pin(async move { access })
                    })),
                )
            },
            0,
        );
        let mut authorizing = false;
        let connect = connect_addr(
            &peer,
            &controlled.addr,
            None,
            None,
            || authorizing = true,
            0,
        );
        let (host, client) = tokio::join!(accept, connect);
        assert_eq!(authorizing, expect_prompt);
        match (&host, &client) {
            (Ok(AcceptOutcome::Session(session)), Ok(controller)) => {
                assert_eq!(session.granted(), controller.permission());
            }
            (Ok(AcceptOutcome::Rejected(reason)), Err(ConnectError::Rejected(received))) => {
                assert_eq!(reason, received);
            }
            (Err(_), Err(ConnectError::PasswordRequired)) => {}
            _ => panic!("inconsistent account handshake results: {host:?}, {client:?}"),
        }
        client.map(|session| session.permission())
    })
    .await
    .expect("account handshake timed out")
}

#[tokio::test]
async fn verified_account_connects_directly_or_after_local_confirmation() {
    for access in [AccountAccess::Direct, AccountAccess::Confirm] {
        for remembered in [None, Some(permission::VIEW)] {
            let answer =
                (access == AccountAccess::Confirm).then_some(Decision::Allow(permission::CONTROL));
            let granted = account_connect(Some(access), remembered, answer, false)
                .await
                .unwrap();
            assert_eq!(granted, remembered.unwrap_or(permission::CONTROL));
        }
    }
}

#[tokio::test]
async fn remembered_control_cannot_skip_account_confirmation() {
    let refused = account_connect(
        Some(AccountAccess::Confirm),
        Some(permission::CONTROL),
        Some(Decision::Reject(RejectReason::Unauthorized)),
        false,
    )
    .await;
    assert!(matches!(
        refused,
        Err(ConnectError::Rejected(RejectReason::Unauthorized))
    ));
}

#[tokio::test]
async fn unmatched_and_locked_peers_keep_the_original_password_policy() {
    assert!(matches!(
        account_connect(None, None, None, false).await,
        Err(ConnectError::PasswordRequired)
    ));
    assert!(matches!(
        account_connect(Some(AccountAccess::Direct), None, None, true).await,
        Err(ConnectError::Rejected(RejectReason::Unauthorized))
    ));
}

/// Hooks whose only admitting rung is the record verifier.
fn code_hooks(verifier: Arc<dyn PasswordVerifier>) -> AuthHooks {
    AuthHooks {
        trusted: never_trusted(),
        password: Some(verifier),
        prompt: None,
    }
}

/// Polls until the peer's announced flags arrive or fails the test: each
/// side stores the announcement in its reader task, which races the
/// session's return from the handshake.
async fn announced(bits: impl Fn() -> u64, want: u64) {
    for _ in 0..100 {
        if bits() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the peer's feature announcement never arrived (wanted {want:#x})");
}

#[tokio::test]
async fn a_pending_prompt_leaves_the_shared_password_slot_free_for_login() {
    tokio::time::timeout(TEST_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let password = PasswordInput::new(CODE.into()).with_proof_slots(Arc::clone(&slots));
        let resume = Arc::new(tokio::sync::Notify::new());
        let wait = Arc::clone(&resume);
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: None,
            prompt: Some(Box::new(move |_request| {
                let wait = Arc::clone(&wait);
                Box::pin(async move {
                    wait.notified().await;
                    Decision::Allow(permission::CONTROL)
                })
            })),
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let _session = connect_addr(
            &peer,
            &controlled.addr,
            None,
            Some(&password),
            || {
                let _login = slots.try_acquire().expect("approval must not block login");
                resume.notify_one();
            },
            0,
        )
        .await
        .expect("the remote prompt should grant control");
        assert!(matches!(accept.await, Ok(Ok(AcceptOutcome::Session(_)))));
    })
    .await
    .expect("prompt timed out");
}

#[tokio::test]
async fn a_password_connect_through_the_ladder_grants_control() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let prompted = Arc::new(AtomicBool::new(false));
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(record_verifier(CODE, &controlled.addr.id)),
            // Configured on purpose: the proof rung must decide before the
            // prompt is ever asked.
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        let accept = spawn_accept(
            &controlled,
            TicketTokens::default(),
            hooks,
            CONTROLLED_FLAGS,
        );
        let authorizing_called = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&authorizing_called);
        let session = connect_addr(
            &peer,
            &controlled.addr,
            None,
            Some(&PasswordInput::new(CODE.into())),
            move || flag.store(true, Ordering::SeqCst),
            CONTROLLER_FLAGS,
        )
        .await
        .expect("test: the address connect with the right code failed");

        // The grant is CONTROL (the request was CONTROL; a proof clamps to
        // it, never past it), and no prompt ran on either side.
        assert_eq!(session.permission(), permission::CONTROL);
        assert!(
            !authorizing_called.load(Ordering::SeqCst),
            "the challenge path must not announce Authorizing"
        );
        assert!(
            !prompted.load(Ordering::SeqCst),
            "the prompt must not be asked when the proof passed"
        );
        // The controller reads the controlled side's announcement through
        // its session — the announce_features parameter is wired through.
        announced(|| session.peer_features().bits(), CONTROLLED_FLAGS).await;
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        let AcceptOutcome::Session(accepted) = outcome else {
            panic!("expected a session")
        };
        assert_eq!(accepted.granted(), permission::CONTROL);
        // Ruling R-2A-16: the proof rung's read loop captures the
        // controller's in-flight `Features` instead of skipping it, and the
        // accepted session is seeded with it — so the controlled side's view
        // of the controller carries the announcement here (a stale comment
        // used to claim the opposite).
        announced(|| accepted.peer_features().bits(), CONTROLLER_FLAGS).await;
    })
    .await
    .expect("the password-connect test did not finish within its bound");
}

/// The closed gate (Task 9's review S1, whose fix runs one accept round with
/// `busy = true` while the app's allow-remote switch is off): with the busy
/// flag set the peer is answered `Busy` before the ladder runs — a hooks
/// bundle that would admit (a trusted entry, a prompt) is never consulted,
/// so nothing is granted and nobody is prompted behind a closed switch.
#[tokio::test]
async fn the_closed_gate_answers_busy_without_running_the_ladder() {
    tokio::time::timeout(TEST_BOUND, async {
        let prompted = Arc::new(AtomicBool::new(false));
        let trusted_asked = Arc::new(AtomicBool::new(false));
        let trusted_flag = Arc::clone(&trusted_asked);
        // Both hooks would grant CONTROL — the worst case for a closed gate:
        // if the ladder ran, the peer would be welcomed silently.
        let hooks = AuthHooks {
            trusted: Arc::new(move |_: &EndpointId| {
                trusted_flag.store(true, Ordering::SeqCst);
                Some(permission::CONTROL)
            }) as TrustedFn,
            password: None,
            prompt: Some(prompt_flag(&prompted, permission::CONTROL)),
        };
        let (controlled, peer) = build_ends().await;
        let addr = controlled.addr.clone();
        let session = tokio::spawn(async move {
            accept_controller_auth(
                &controlled,
                offer(),
                true,
                TicketTokens::default(),
                hooks,
                CONTROLLED_FLAGS,
            )
            .await
        });
        let conn = peer
            .endpoint
            .connect(addr, ALPN)
            .await
            .expect("test: the loopback dial failed");
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .expect("test: opening the bare peer's control stream failed");
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;
        let reply = read_msg(&mut recv).await;
        assert_eq!(reply, ControlMessage::Busy);
        // Busy is the last word: the ladder (and everything behind it) never
        // ran, so no Features announcement follows either.
        assert!(
            matches!(
                tokio::time::timeout(TEST_BOUND, read_control(&mut recv)).await,
                Ok(Err(_))
            ),
            "the stream must close right after the Busy"
        );
        conn.close(0u32.into(), b"");
        assert!(matches!(session.await.unwrap(), Ok(AcceptOutcome::Busy)));
        assert!(
            !trusted_asked.load(Ordering::SeqCst),
            "the trusted rung must not be consulted behind a closed gate"
        );
        assert!(
            !prompted.load(Ordering::SeqCst),
            "the prompt must not be asked behind a closed gate"
        );
    })
    .await
    .expect("the closed-gate test did not finish within its bound");
}

#[tokio::test]
async fn a_missing_password_ends_in_password_required() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let hooks = code_hooks(record_verifier(CODE, &controlled.addr.id));
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let err = connect_addr(&peer, &controlled.addr, None, None, || {}, 0)
            .await
            .expect_err("a connect without a code must end in PasswordRequired, not a session");
        assert!(
            matches!(err, ConnectError::PasswordRequired),
            "expected PasswordRequired, got {err:?}"
        );

        // The controller closed the connection actively: the controlled
        // side, still waiting for a proof, reads the stream end and its
        // accept finishes — nothing is left hanging.
        let outcome = tokio::time::timeout(Duration::from_secs(2), accept)
            .await
            .expect("the accept did not see the closed connection within 2s")
            .expect("test: the accept task panicked");
        assert!(outcome.is_err(), "the accept must end, not wait forever");
    })
    .await
    .expect("the missing-password test did not finish within its bound");
}

#[tokio::test]
async fn a_wrong_password_is_rejected_as_unauthorized() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let hooks = code_hooks(record_verifier(CODE, &controlled.addr.id));
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        // A supplied but wrong code: three challenge rounds come back with
        // proofs, then the ladder's Reject reaches the caller typed.
        let wrong = PasswordInput::new("00000000".into());
        let err = connect_addr(&peer, &controlled.addr, None, Some(&wrong), || {}, 0)
            .await
            .expect_err("a wrong code must be rejected, not admitted");
        assert!(
            matches!(err, ConnectError::Rejected(RejectReason::Unauthorized)),
            "expected Rejected(Unauthorized), got {err:?}"
        );
        // The controller's round bound mirrors the ladder's exactly.
        assert_eq!(PASSWORD_ATTEMPTS, MAX_PASSWORD_ATTEMPTS);
        assert_eq!(PASSWORD_ATTEMPTS, 3);
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        assert!(matches!(
            outcome,
            AcceptOutcome::Rejected(RejectReason::Unauthorized)
        ));
    })
    .await
    .expect("the wrong-password test did not finish within its bound");
}

#[tokio::test]
async fn a_changed_key_through_the_directory_still_trips_the_pin_alert() {
    tokio::time::timeout(ARGON_BOUND, async {
        let dir = tempfile::tempdir().expect("test: temp dir");
        let store = PinStore::open(dir.path()).expect("test: opening the pin store failed");
        let label = "directory-node";
        let peer = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        })
        .await
        .expect("test: binding the controller endpoint");

        // First visit: the machine behind the directory entry, the pin
        // records its key (TOFU).
        let first = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            secret_key: Some(SecretKey::from([1u8; 32])),
            ..Default::default()
        })
        .await
        .expect("test: binding the first controlled endpoint");
        let hooks = code_hooks(record_verifier(CODE, &first.addr.id));
        let accept = spawn_accept(&first, TicketTokens::default(), hooks, 0);
        let _session = connect_addr(
            &peer,
            &first.addr,
            Some((&store, label)),
            Some(&PasswordInput::new(CODE.into())),
            || {},
            0,
        )
        .await
        .expect("test: the first visit must connect");
        assert!(matches!(accept.await, Ok(Ok(AcceptOutcome::Session(_)))));
        assert_eq!(
            store.check(label, &first.addr.id).expect("test: pin check"),
            PinCheck::Known,
            "the first visit must have pinned the key"
        );

        // The directory now points at a different machine (a fresh key
        // rebuilt the endpoint). The pin must stop the connect before any
        // Hello — and so before any proof — is sent.
        let impostor = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            secret_key: Some(SecretKey::from([2u8; 32])),
            ..Default::default()
        })
        .await
        .expect("test: binding the impostor endpoint");
        // A raw acceptor: drives the QUIC handshake (iroh only advances an
        // inbound handshake while a task polls accept) and then watches that
        // no control stream — no Hello — is ever opened.
        let watcher = tokio::spawn({
            let impostor = impostor.clone();
            async move {
                let incoming = impostor.endpoint.accept().await.expect("test: incoming");
                let conn = incoming
                    .accept()
                    .expect("test: accepting")
                    .await
                    .expect("test: the QUIC handshake failed");
                let opened =
                    tokio::time::timeout(Duration::from_millis(700), conn.accept_bi()).await;
                matches!(opened, Ok(Ok(_)))
            }
        });
        let (pinned, presented) = match connect_addr(
            &peer,
            &impostor.addr,
            Some((&store, label)),
            Some(&PasswordInput::new(CODE.into())),
            || {},
            0,
        )
        .await
        .expect_err("a changed key must stop the connect")
        {
            ConnectError::IdentityChanged { pinned, presented } => (pinned, presented),
            other => panic!("expected IdentityChanged, got {other:?}"),
        };
        assert_eq!(
            pinned,
            serde_json::to_string(&first.addr.id).unwrap(),
            "the error must name the pinned key"
        );
        assert_eq!(
            presented,
            serde_json::to_string(&impostor.addr.id).unwrap(),
            "the error must name the key that was presented"
        );
        // No Hello was written on the impostor's connection.
        assert!(
            !watcher.await.expect("test: the watcher task panicked"),
            "the controller must not open its control stream to a changed key"
        );

        // The pin store was not rewritten: it still holds the first visit's
        // key and still reports the impostor as changed.
        assert_eq!(
            store.check(label, &first.addr.id).expect("test: pin check"),
            PinCheck::Known,
            "the pin store must not be rewritten by a refused visit"
        );
        assert_eq!(
            store
                .check(label, &impostor.addr.id)
                .expect("test: pin check"),
            PinCheck::Changed
        );
    })
    .await
    .expect("the changed-key test did not finish within its bound");
}

#[tokio::test]
async fn a_first_visit_is_pinned_tofu() {
    tokio::time::timeout(ARGON_BOUND, async {
        let dir = tempfile::tempdir().expect("test: temp dir");
        let store = PinStore::open(dir.path()).expect("test: opening the pin store failed");
        let label = "directory-node";
        let (controlled, peer) = build_ends().await;
        let hooks = code_hooks(record_verifier(CODE, &controlled.addr.id));
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let _session = connect_addr(
            &peer,
            &controlled.addr,
            Some((&store, label)),
            Some(&PasswordInput::new(CODE.into())),
            || {},
            0,
        )
        .await
        .expect("test: the first visit must connect");
        assert!(matches!(accept.await, Ok(Ok(AcceptOutcome::Session(_)))));
        assert_eq!(
            store
                .check(label, &controlled.addr.id)
                .expect("test: pin check"),
            PinCheck::Known,
            "a first visit must be remembered (TOFU)"
        );
    })
    .await
    .expect("the TOFU test did not finish within its bound");
}

#[test]
fn the_password_input_debug_redacts() {
    let input = PasswordInput::new(CODE.into());
    let text = format!("{input:?}");
    assert!(
        !text.contains(CODE),
        "the code leaked into Debug output: {text}"
    );
    assert!(text.contains("<redacted>"), "Debug must redact: {text}");
}

#[tokio::test]
async fn a_password_session_sees_the_peers_features() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: None,
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;
        // The controller announces right behind its `Hello` (the
        // foundation's placement); the proof rung consumes that message, so
        // the accepted session must still see the announcement (ruling
        // R-2A-16).
        write_control(
            &mut send,
            &ControlMessage::Features {
                flags: FEATURE_FILE_TRANSFER | FEATURE_AUDIO,
            },
        )
        .await
        .expect("test: sending the Features failed");
        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv).await else {
            panic!("expected a PasswordChallenge")
        };
        answer_proof(&mut send, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(read_msg(&mut recv).await, welcome(permission::CONTROL));
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        let AcceptOutcome::Session(session) = outcome else {
            panic!("expected a session")
        };
        let seen = session.peer_features();
        assert!(
            seen.has(FEATURE_FILE_TRANSFER) && seen.has(FEATURE_AUDIO),
            "a password-authenticated session must see the peer's announcement: {seen:?}"
        );
    })
    .await
    .expect("the features-through-the-ladder test did not finish within 30s");
}

#[tokio::test]
async fn the_first_features_announcement_wins_in_the_challenge_loop() {
    tokio::time::timeout(ARGON_BOUND, async {
        let (controlled, peer) = build_ends().await;
        let peer_id = peer.addr.id;
        let hooks = AuthHooks {
            trusted: never_trusted(),
            password: Some(Arc::new(TestVerifier {
                salt: SALT,
                code: CODE,
                controlled: controlled.addr.id,
                locked: None,
            })),
            prompt: None,
        };
        let accept = spawn_accept(&controlled, TicketTokens::default(), hooks, 0);
        let (_conn, mut send, mut recv) = dial_and_open(&controlled, &peer).await;
        say_hello(&mut send, ZERO_TOKEN, permission::CONTROL).await;
        // Two announcements before the proof: the loop records the first
        // and skips the second against the same bound — the first wins, as
        // on the foundation's path (ruling R-2A-16).
        for flags in [FEATURE_FILE_TRANSFER, FEATURE_AUDIO] {
            write_control(&mut send, &ControlMessage::Features { flags })
                .await
                .expect("test: sending the Features failed");
        }
        let ControlMessage::PasswordChallenge { salt, nonce } = read_msg(&mut recv).await else {
            panic!("expected a PasswordChallenge")
        };
        answer_proof(&mut send, salt, nonce, &peer_id, &controlled.addr.id).await;
        assert_eq!(read_msg(&mut recv).await, welcome(permission::CONTROL));
        let outcome = accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept failed");
        let AcceptOutcome::Session(session) = outcome else {
            panic!("expected a session")
        };
        let seen = session.peer_features();
        assert!(
            seen.has(FEATURE_FILE_TRANSFER),
            "the first announcement must win: {seen:?}"
        );
        assert!(
            !seen.has(FEATURE_AUDIO),
            "a second announcement must not overwrite the first: {seen:?}"
        );
    })
    .await
    .expect("the first-features-wins test did not finish within 30s");
}
