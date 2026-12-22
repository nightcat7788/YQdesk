//! The controlled side's authorization ladder (plan 2A Task 4).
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

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};

use yq_core::auth::{compute_proof, proof_key, verify_proof};
use yq_core::protocol::{
    ALPN, Capabilities, Codec, ControlMessage, DisplayInfo, PROTOCOL_VERSION, RejectReason,
    permission, read_control, write_control,
};
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, AuthHooks, AuthorizerBoxed, ConnectRequest, Decision,
    MAX_PASSWORD_ATTEMPTS, PasswordAttemptError, PasswordVerifier, TicketTokens, VideoOffer,
    ZERO_TOKEN, accept_controller_auth, accept_controller_auth_within,
};
use yq_core::transport::{EndpointConfig, NodeEndpoint, build_endpoint};

/// The challenge/proof tests' record: the salt the verifier hands out and
/// the code the bare peer derives its key from.
const SALT: [u8; 16] = [7u8; 16];
const CODE: &str = "82531496";

/// Everything gets a hard bound: a handshake test that hangs dies here.
const TEST_BOUND: Duration = Duration::from_secs(5);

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
    tokio::time::timeout(TEST_BOUND, async {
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
    .expect("the correct-proof test did not finish within 5s");
}

#[tokio::test]
async fn a_wrong_proof_gets_three_challenges_then_reject() {
    tokio::time::timeout(TEST_BOUND, async {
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
    .expect("the wrong-proof test did not finish within 5s");
}

#[tokio::test]
async fn a_replayed_proof_is_wrong() {
    tokio::time::timeout(TEST_BOUND, async {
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
    .expect("the replay test did not finish within 5s");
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
    tokio::time::timeout(TEST_BOUND, async {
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
    .expect("the byte-200 test did not finish within 5s");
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
