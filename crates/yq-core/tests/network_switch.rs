//! The network switch (plan Task 13): the three layers of design 7.2 over
//! the in-process impaired link — an 8 s blackout keeps the session (QUIC
//! keep-alive 5 s / idle 30 s, no reconnect happens), a dead connection is
//! reconnected by the supervisor (`supervise_sessions`) inside the grace
//! window without a prompt, and outside the grace window the prompt comes
//! back. Nothing here touches a real adapter: the switch is the link's own
//! blackout, restored with `blackout(Duration::ZERO)`.
//!
//! Every await is bounded; the 35 s case gets the wider bound (60 s) the
//! task brief prescribes, and its reconnect bound (45 s) is asserted, not
//! assumed.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use iroh::EndpointId;
use iroh::SecretKey;
use tokio::sync::{mpsc, watch};

use yq_core::auth::GraceTrust;
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{Capabilities, Codec, DisplayInfo, our_features, permission};
use yq_core::testutil::{FakeCapture, FakeEncoder, connected_pair_on_with, endpoint_on};
use yq_core::transport::controlled::{
    AcceptOutcome, AuthHooks, AuthorizerBoxed, ConnectRequest, Decision, TicketTokens, VideoOffer,
    accept_controller_auth,
};
use yq_core::transport::controller::{
    ConnectError, ControllerSession, RESUME_GRACE, SessionEvent, connect_controller_addr_within,
    supervise_sessions,
};
use yq_core::transport::endpoint::{CongestionControl, NodeEndpoint};
use yq_core::transport::impair::{ImpairNetwork, Profile};

/// The dial bounds the supervisor's connect closure uses: short, like the
/// other address-path tests — a bound only has to catch a hang.
const DIAL_BOUND: Duration = Duration::from_secs(4);
/// The accept round's outer wait in the reconnect tests (one handshake only).
const ROUND_BOUND: Duration = Duration::from_secs(15);
/// The whole-test bounds. The 35 s blackout case gets the brief's 60 s; the
/// other two are short.
const BLACKOUT_TEST_BOUND: Duration = Duration::from_secs(60);
const SHORT_TEST_BOUND: Duration = Duration::from_secs(30);
/// The reconnect bound the brief pins: the second `Connected` must arrive
/// within 45 s of the blackout (30 s idle timeout + backoff + one dial).
const RECONNECT_BOUND: Duration = Duration::from_secs(45);
/// The give-up bound: the final error travels one dial after the `Down`
/// (a 1 s backoff sleep, then the immediate `GivenUp`), so 10 s is generous.
const GIVEUP_BOUND: Duration = Duration::from_secs(10);

/// The controlled side's offer (size is arbitrary: the handshake only
/// negotiates the codec).
fn offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 640,
            height: 480,
        },
        codec: Codec::H264,
        width: 640,
        height: 480,
    }
}

fn caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    }
}

/// An endpoint pair on one impaired link: the controlled side accepts, the
/// controller side dials. Both handles must live for the whole test.
async fn pair_on_link() -> (NodeEndpoint, NodeEndpoint, Arc<ImpairNetwork>) {
    let network = ImpairNetwork::new(Profile::CLEAN);
    network.start();
    let controlled = endpoint_on(&network, SecretKey::from([1u8; 32]), true).await;
    let controller = endpoint_on(&network, SecretKey::from([2u8; 32]), false).await;
    (controlled, controller, network)
}

/// The trusted closure the reconnect tests' hooks use: the grace trust is
/// the whole trusted list, exactly what the app's `trusted_closure` composes
/// when no device is in the persisted list.
#[allow(clippy::type_complexity)]
fn grace_trusted(grace: Arc<GraceTrust>) -> Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync> {
    Arc::new(move |id| grace.granted(id))
}

/// A prompt that counts how often it was asked and always allows `what` —
/// the "user answers the dialog" of these tests, with the count as the
/// assertion surface.
fn counting_prompt(count: Arc<AtomicU64>, what: u8) -> AuthorizerBoxed {
    Box::new(move |_request: ConnectRequest| {
        let count = Arc::clone(&count);
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            Decision::Allow(what)
        }) as Pin<Box<dyn Future<Output = Decision> + Send>>
    })
}

/// The hooks every round of the reconnect tests runs: the ladder's trusted
/// arm consults the grace trust (the brief: the controlled side's hooks'
/// trusted closure consults the grace), the challenge rung is off, and the
/// prompt allows while counting.
fn hooks_for(grace: &Arc<GraceTrust>, prompts: &Arc<AtomicU64>) -> AuthHooks {
    AuthHooks {
        trusted: grace_trusted(Arc::clone(grace)),
        password: None,
        prompt: Some(counting_prompt(Arc::clone(prompts), permission::CONTROL)),
    }
}

/// The supervisor's connect closure over one link pair: the same dial every
/// attempt, no pins, no password — the ladder decides.
fn supervisor_dial(
    controller: &NodeEndpoint,
    controlled: &NodeEndpoint,
) -> impl FnMut() -> Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send>>
+ Send
+ 'static {
    let (controller, addr) = (controller.clone(), controlled.addr.clone());
    move || {
        let (controller, addr) = (controller.clone(), addr.clone());
        Box::pin(async move {
            connect_controller_addr_within(
                &controller,
                &addr,
                caps(),
                permission::CONTROL,
                None,
                None,
                || {},
                DIAL_BOUND,
                DIAL_BOUND,
                our_features(),
            )
            .await
        })
    }
}

/// Review Focus 5's main pin: an 8 s blackout (under the 30 s idle timeout)
/// must leave the session alive — frames flow again on the **same**
/// `ControllerSession`, `wait_closed` does not complete, and nothing tears
/// the session down.
#[tokio::test]
async fn an_eight_second_blackout_keeps_the_session_and_shows_no_disconnect() {
    tokio::time::timeout(BLACKOUT_TEST_BOUND, async {
        let (remote, session, network) =
            connected_pair_on_with(Profile::CLEAN, CongestionControl::default()).await;
        // The fake source streams over the session so there is something to
        // receive across the blackout.
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender(
            remote,
            capture,
            FakeEncoder {
                delay: Duration::ZERO,
                frame_bytes: 4 * 1024,
            },
            SenderConfig::default(),
        )
        .expect("test: the sender pipeline");

        // One frame before the blackout, so the pipeline is proven.
        control.push_frame();
        let first = tokio::time::timeout(Duration::from_secs(5), session.next_frame_stream())
            .await
            .expect("test: the first frame did not arrive")
            .expect("test: the frame queue failed")
            .expect("test: the frame queue ended");
        let first_seq = first.header.seq;
        let payload_deadline = std::time::Instant::now() + Duration::from_secs(5);
        tokio::time::timeout(Duration::from_secs(5), first.read_payload(payload_deadline))
            .await
            .expect("test: the first frame payload did not arrive")
            .expect("test: the first frame payload failed");

        // The switch: 8 s of blackout, restored with blackout(ZERO).
        network.blackout(Duration::from_secs(8));
        // During the blackout the session object is the same one and still
        // answers; the path's rtt may read as None while no packet moves.
        let _info = session.connection_info();
        tokio::time::sleep(Duration::from_millis(8_500)).await;
        network.blackout(Duration::ZERO);

        // Frames flow again on the SAME session, and the sequence advanced.
        control.push_frame();
        let mut advanced = false;
        for _ in 0..10 {
            let frame = tokio::time::timeout(Duration::from_secs(5), session.next_frame_stream())
                .await
                .expect("test: frames stopped arriving after the blackout")
                .expect("test: the frame queue failed");
            let Some(frame) = frame else { break };
            let seq = frame.header.seq;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let payload =
                tokio::time::timeout(Duration::from_secs(5), frame.read_payload(deadline)).await;
            match payload {
                Ok(Ok(_)) if seq > first_seq => {
                    advanced = true;
                    break;
                }
                // A frame stranded by the blackout reads as late or closed;
                // the next push carries a fresh stream.
                _ => continue,
            }
        }
        assert!(
            advanced,
            "no frame with a sequence past {first_seq} arrived after the blackout"
        );

        // The session is still open: wait_closed does not complete.
        let closed = tokio::time::timeout(Duration::from_secs(1), session.wait_closed()).await;
        assert!(
            closed.is_err(),
            "the session must survive an 8 s blackout; wait_closed completed"
        );
        sender.stop();
    })
    .await
    .expect("the blackout test did not finish within its bound");
}

/// The supervisor's half: 35 s of blackout (> the 30 s idle timeout) kills
/// the connection, the controlled side remembers the peer into the grace
/// trust from the disconnect (what the app does at session end), and the
/// supervisor's second `Connected` arrives within 45 s with **no** prompt —
/// the reconnect walked the ladder's trusted arm.
#[tokio::test]
async fn a_lost_connection_reconnects_within_the_grace_window_without_a_prompt() {
    tokio::time::timeout(BLACKOUT_TEST_BOUND, async {
        let (controlled, controller, network) = pair_on_link().await;
        let grace = Arc::new(GraceTrust::new());
        let prompts = Arc::new(AtomicU64::new(0));
        let controller_id = controller.addr.id;
        // The grace seed that stands in for "this peer held a session
        // recently" (the app remembers at accept too): the first connection
        // is admitted by the trusted arm, so the prompt count starts at 0.
        grace.remember(&controller_id, permission::CONTROL, RESUME_GRACE);

        // Round 1: one accept round on the controlled side, the supervisor
        // on the controller side.
        let accept = tokio::spawn({
            let controlled = controlled.clone();
            let hooks = hooks_for(&grace, &prompts);
            async move {
                accept_controller_auth(
                    &controlled,
                    offer(),
                    false,
                    TicketTokens::default(),
                    hooks,
                    our_features(),
                )
                .await
            }
        });
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        supervise_sessions(
            supervisor_dial(&controller, &controlled),
            events_tx,
            shutdown_rx,
        );

        let SessionEvent::Connected(_first) = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no Connected event within its bound")
            .expect("test: the supervisor ended before the first connect")
        else {
            panic!("the first event must be Connected");
        };
        let remote = match accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept round failed")
        {
            AcceptOutcome::Session(session) => session,
            other => panic!("expected a session, got {other:?}"),
        };
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            0,
            "the first visit is admitted by the trusted arm and must not prompt"
        );

        // The switch: 35 s of blackout, past the 30 s idle timeout.
        let switch_at = tokio::time::Instant::now();
        network.blackout(Duration::from_secs(35));
        // The connection dies: the supervisor reports Down (retrying).
        let SessionEvent::Down { .. } = tokio::time::timeout(RECONNECT_BOUND, events_rx.recv())
            .await
            .expect("test: no Down event within its bound")
            .expect("test: the supervisor ended instead of reporting Down")
        else {
            panic!("the second event must be Down");
        };
        // The controlled side saw the same death (its session's connection
        // ended), and remembers the peer from the disconnect — S3: the grace
        // counts from the disconnect, not from the accept.
        tokio::time::timeout(Duration::from_secs(10), remote.wait_closed())
            .await
            .expect("test: the controlled side did not see the connection die");
        grace.remember(&controller_id, permission::CONTROL, RESUME_GRACE);

        // Round 2: a fresh accept round; the supervisor's retry walks the
        // ladder's trusted arm.
        let accept = tokio::spawn({
            let controlled = controlled.clone();
            let hooks = hooks_for(&grace, &prompts);
            async move {
                accept_controller_auth(
                    &controlled,
                    offer(),
                    false,
                    TicketTokens::default(),
                    hooks,
                    our_features(),
                )
                .await
            }
        });
        let SessionEvent::Connected(_second) =
            tokio::time::timeout(RECONNECT_BOUND, events_rx.recv())
                .await
                .expect("test: no reconnect within its bound")
                .expect("test: the supervisor gave up instead of reconnecting")
        else {
            panic!("the reconnect must arrive as Connected");
        };
        let elapsed = switch_at.elapsed();
        assert!(
            elapsed < RECONNECT_BOUND,
            "the reconnect took {elapsed:?}, past the {RECONNECT_BOUND:?} bound"
        );
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            0,
            "the in-grace reconnect must not prompt"
        );
        match accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the reconnect round failed")
        {
            AcceptOutcome::Session(_) => {}
            other => panic!("expected a session on the reconnect, got {other:?}"),
        }

        // Wind the supervisor down; the endpoints drop with the scope.
        let _ = shutdown_tx.send(true);
    })
    .await
    .expect("the grace reconnect test did not finish within its bound");
}

/// Ruling R-2A-22 (Task 13's review R-13-1): after a session lived, a final
/// answer from a peer or a store ends supervision — a changed identity (the
/// cancelled pin alert's `ConnectError::IdentityChanged`) is not retried. The
/// events run `Connected`, `Down`, `GivenUp`, and the connect closure is not
/// dialed a third time: the wait below spans more than two backoff steps.
#[tokio::test]
async fn a_changed_identity_after_a_session_lived_gives_up_instead_of_retrying() {
    tokio::time::timeout(SHORT_TEST_BOUND, async {
        let (controlled, controller, _network) = pair_on_link().await;
        let grace = Arc::new(GraceTrust::new());
        let prompts = Arc::new(AtomicU64::new(0));
        // The first visit goes through the trusted arm, like the reconnect
        // tests: only the closure's second answer is what this test rules on.
        grace.remember(&controller.addr.id, permission::CONTROL, RESUME_GRACE);

        let accept = tokio::spawn({
            let controlled = controlled.clone();
            let hooks = hooks_for(&grace, &prompts);
            async move {
                accept_controller_auth(
                    &controlled,
                    offer(),
                    false,
                    TicketTokens::default(),
                    hooks,
                    our_features(),
                )
                .await
            }
        });

        // The supervisor's dial: the first call really connects, every later
        // call answers `IdentityChanged` — the cancelled pin alert's error.
        let dials = Arc::new(AtomicU64::new(0));
        let dials_seen = Arc::clone(&dials);
        let (controller_ep, addr) = (controller.clone(), controlled.addr.clone());
        let connect = move || {
            let n = dials_seen.fetch_add(1, Ordering::SeqCst) + 1;
            let (controller_ep, addr) = (controller_ep.clone(), addr.clone());
            Box::pin(async move {
                if n > 1 {
                    return Err(ConnectError::IdentityChanged {
                        pinned: "\"the-pinned-key\"".into(),
                        presented: "\"the-presented-key\"".into(),
                    });
                }
                connect_controller_addr_within(
                    &controller_ep,
                    &addr,
                    caps(),
                    permission::CONTROL,
                    None,
                    None,
                    || {},
                    DIAL_BOUND,
                    DIAL_BOUND,
                    our_features(),
                )
                .await
            })
                as Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send>>
        };
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        supervise_sessions(connect, events_tx, shutdown_rx);

        let SessionEvent::Connected(_first) = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no Connected event within its bound")
            .expect("test: the supervisor ended before the first connect")
        else {
            panic!("the first event must be Connected");
        };
        let remote = match accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept round failed")
        {
            AcceptOutcome::Session(session) => session,
            other => panic!("expected a session, got {other:?}"),
        };

        // The connection dies: Down, then the supervisor's first retry. That
        // dial answers `IdentityChanged` — final, so supervision ends.
        remote.close().await;
        let SessionEvent::Down { .. } = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no Down event within its bound")
            .expect("test: the supervisor ended instead of reporting Down")
        else {
            panic!("the second event must be Down");
        };
        let SessionEvent::GivenUp(error) = tokio::time::timeout(GIVEUP_BOUND, events_rx.recv())
            .await
            .expect("test: no GivenUp event within its bound")
            .expect("test: the event channel closed before GivenUp")
        else {
            panic!("the third event must be GivenUp");
        };
        assert!(
            matches!(error, ConnectError::IdentityChanged { .. }),
            "GivenUp must carry the final error, got {error:?}"
        );

        // Longer than two backoff steps (1 s, then 2 s): the loop must be
        // over, not asleep between retries. Exactly two dials happened.
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(
            dials.load(Ordering::SeqCst),
            2,
            "the closure must not be dialed again after the final IdentityChanged"
        );

        let _ = shutdown_tx.send(true);
    })
    .await
    .expect("the give-up test did not finish within its bound");
}

/// The real network switch (design section 8's M1, the real judgment the
/// in-process blackout above can only stand in for). Written for the formal
/// measurement, never run by the gates or CI — the gates never pass
/// `--ignored` — and only ever run by a person on the measurement machine:
/// it really moves the machine between two networks mid-session.
///
/// Conditions, all from the environment so nothing machine-specific is
/// committed:
/// - `YQ_PEER_ADDR`: the waiting peer's `EndpointAddr` as JSON — a real
///   controlled machine reachable from BOTH networks that admits this
///   machine's key (its trusted list), so no prompt is part of the run;
/// - `YQ_ADAPTER_A`, `YQ_ADAPTER_B`: the two physical adapters' interface
///   names, each connected to its own network (the design's wired + Wi-Fi 7
///   dual-NIC machine).
///
/// Procedure: connect over adapter A's network and stream frames; disable A
/// (`netsh interface set interface ... disable`) so the machine's traffic
/// follows B, and prove frames resume within 5 s on the SAME session;
/// re-enable A, disable B to go back, and prove it again. `wait_closed`
/// never completes — no reconnect, no prompt. That is M1's real criterion:
/// the session holds, no reconnect dialog appears, the picture recovers.
/// The in-process blackout tests above pin the mechanism; this run pins the
/// number on real hardware.
///
/// Command (measurement machine only):
/// `cargo test -p yq-core --features testutil --test network_switch -- --ignored`
#[test]
#[ignore = "需要两块网卡各连一个网络（YQ_ADAPTER_A/YQ_ADAPTER_B）与一台双网可达、已信任本机的对端（YQ_PEER_ADDR）"]
fn a_real_network_switch_keeps_the_session() {
    let env = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| {
            panic!(
                "{name} is not set: this is the real-network-switch \
                 measurement — it needs YQ_PEER_ADDR (the waiting peer's \
                 EndpointAddr JSON), and the two adapters' interface names \
                 YQ_ADAPTER_A and YQ_ADAPTER_B, each on its own network"
            )
        })
    };
    let peer_addr_json = env("YQ_PEER_ADDR");
    let adapter_a = env("YQ_ADAPTER_A");
    let adapter_b = env("YQ_ADAPTER_B");

    let peer_addr: iroh::EndpointAddr = serde_json::from_str(&peer_addr_json)
        .expect("YQ_PEER_ADDR must be an EndpointAddr in JSON form");

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the test runtime")
        .block_on(async {
            tokio::time::timeout(BLACKOUT_TEST_BOUND, async {
                // A real endpoint on the machine's own interfaces — this is
                // the only test in the suite that leaves loopback, and it
                // runs only when a person passes --ignored on the
                // measurement machine.
                let node =
                    yq_core::transport::build_endpoint(&yq_core::transport::EndpointConfig {
                        bind: Some("0.0.0.0:0".parse().expect("0.0.0.0:0 parses")),
                        ..Default::default()
                    })
                    .await
                    .expect("binding the real endpoint");

                let session = yq_core::transport::controller::connect_controller_addr(
                    &node,
                    &peer_addr,
                    caps(),
                    permission::CONTROL,
                    None,
                    None,
                    || {},
                    our_features(),
                )
                .await
                .expect("the real connect over adapter A failed");
                let session = std::sync::Arc::new(session);

                // This machine is the controller: the peer — a real
                // controlled machine — streams once the session grants
                // control. One frame before the switch proves the stream.
                let first =
                    tokio::time::timeout(Duration::from_secs(10), session.next_frame_stream())
                        .await
                        .expect("test: no frame arrived from the peer")
                        .expect("test: the frame queue failed")
                        .expect("test: the frame queue ended");
                let last_seq = first.header.seq;
                let payload_deadline = std::time::Instant::now() + Duration::from_secs(10);
                tokio::time::timeout(
                    Duration::from_secs(10),
                    first.read_payload(payload_deadline),
                )
                .await
                .expect("test: the first frame's payload did not arrive")
                .expect("test: the first frame's payload failed");

                // Leg 1: A down, the traffic follows B.
                switch_adapter(&adapter_a, false);
                let resumed = resume_past(&session, last_seq, Duration::from_secs(5)).await;
                switch_adapter(&adapter_a, true);
                let last_seq = resumed.unwrap_or_else(|| {
                    panic!("frames did not resume within 5 s of disabling {adapter_a}")
                });

                // Leg 2: back — B down, the traffic follows A again.
                switch_adapter(&adapter_b, false);
                let resumed = resume_past(&session, last_seq, Duration::from_secs(5)).await;
                switch_adapter(&adapter_b, true);
                resumed.unwrap_or_else(|| {
                    panic!("frames did not resume within 5 s of disabling {adapter_b}")
                });

                // The session held through both switches: wait_closed does
                // not complete.
                let closed =
                    tokio::time::timeout(Duration::from_secs(1), session.wait_closed()).await;
                assert!(
                    closed.is_err(),
                    "the session must survive real network switches; \
                     wait_closed completed"
                );
            })
            .await
            .expect("the real-switch measurement did not finish within its bound");
        });
}

/// Enables or disables one adapter by interface name — the real switch the
/// measurement needs. Only ever called from the ignored test above.
fn switch_adapter(name: &str, up: bool) {
    let state = if up { "enable" } else { "disable" };
    let output = std::process::Command::new("netsh")
        .args([
            "interface",
            "set",
            "interface",
            &format!("name={name}"),
            &format!("admin={state}"),
        ])
        .output()
        .expect("running netsh to switch the adapter");
    assert!(
        output.status.success(),
        "netsh {state} {name} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The resume criterion on the controller side: a frame with a sequence
/// past `last_seq` whose payload reads, within `bound` of the switch. A
/// frame stranded by the switch reads as late or closed and the loop goes
/// on to the peer's next one. Returns the highest sequence seen, so the
/// next leg's comparison starts above it.
async fn resume_past(
    session: &yq_core::transport::controller::ControllerSession,
    last_seq: u64,
    bound: Duration,
) -> Option<u64> {
    let deadline = tokio::time::Instant::now() + bound;
    let mut max_seen = last_seq;
    while tokio::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = match tokio::time::timeout(left, session.next_frame_stream()).await {
            Ok(Ok(Some(frame))) => frame,
            // The session ended, the queue failed, or the bound ran out.
            _ => return None,
        };
        let seq = frame.header.seq;
        if seq > max_seen {
            max_seen = seq;
            let read_left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let payload_deadline = std::time::Instant::now() + Duration::from_secs(5);
            if matches!(
                tokio::time::timeout(read_left, frame.read_payload(payload_deadline)).await,
                Ok(Ok(_))
            ) {
                return Some(max_seen);
            }
            // Stranded by the switch; the peer's next frame carries the proof.
        }
    }
    None
}

/// Outside the grace window the prompt returns: the test injects a 1 s ttl
/// into the grace remember, the reconnect arrives after it expired, and the
/// ladder falls through to the prompt — called exactly once.
#[tokio::test]
async fn a_reconnect_outside_the_grace_window_prompts_again() {
    tokio::time::timeout(SHORT_TEST_BOUND, async {
        let (controlled, controller, _network) = pair_on_link().await;
        let grace = Arc::new(GraceTrust::new());
        let prompts = Arc::new(AtomicU64::new(0));
        let controller_id = controller.addr.id;
        // The injected ttl (the brief: the test injects a 1 s ttl): the
        // first visit is admitted by the trusted arm, and it expires a
        // second after the remember.
        grace.remember(&controller_id, permission::CONTROL, Duration::from_secs(1));

        let accept = tokio::spawn({
            let controlled = controlled.clone();
            let hooks = hooks_for(&grace, &prompts);
            async move {
                accept_controller_auth(
                    &controlled,
                    offer(),
                    false,
                    TicketTokens::default(),
                    hooks,
                    our_features(),
                )
                .await
            }
        });
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        supervise_sessions(
            supervisor_dial(&controller, &controlled),
            events_tx,
            shutdown_rx,
        );

        let SessionEvent::Connected(_first) = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no Connected event within its bound")
            .expect("test: the supervisor ended before the first connect")
        else {
            panic!("the first event must be Connected");
        };
        let remote = match accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the accept round failed")
        {
            AcceptOutcome::Session(session) => session,
            other => panic!("expected a session, got {other:?}"),
        };
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            0,
            "the first visit must not prompt"
        );

        // The connection drops (the controlled side closes it); the
        // supervisor reports Down and starts retrying. The grace is
        // re-armed from the disconnect with the same injected 1 s ttl.
        remote.close().await;
        let SessionEvent::Down { .. } = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no Down event within its bound")
            .expect("test: the supervisor ended instead of reporting Down")
        else {
            panic!("the second event must be Down");
        };
        grace.remember(&controller_id, permission::CONTROL, Duration::from_secs(1));

        // Let the ttl run out before the next accept round runs its ladder:
        // the supervisor's retry (500 ms backoff) may already be queued at
        // the endpoint, but the ladder decides when the accept round picks
        // the connection up — after the expiry.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(
            grace.granted(&controller_id),
            None,
            "the grace must have expired past its 1 s ttl"
        );

        let accept = tokio::spawn({
            let controlled = controlled.clone();
            let hooks = hooks_for(&grace, &prompts);
            async move {
                accept_controller_auth(
                    &controlled,
                    offer(),
                    false,
                    TicketTokens::default(),
                    hooks,
                    our_features(),
                )
                .await
            }
        });
        let SessionEvent::Connected(_second) = tokio::time::timeout(ROUND_BOUND, events_rx.recv())
            .await
            .expect("test: no reconnect within its bound")
            .expect("test: the supervisor gave up instead of reconnecting")
        else {
            panic!("the reconnect must arrive as Connected");
        };
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            1,
            "the out-of-grace reconnect must prompt exactly once"
        );
        match accept
            .await
            .expect("test: the accept task panicked")
            .expect("test: the reconnect round failed")
        {
            AcceptOutcome::Session(_) => {}
            other => panic!("expected a session on the reconnect, got {other:?}"),
        }

        let _ = shutdown_tx.send(true);
    })
    .await
    .expect("the out-of-grace test did not finish within its bound");
}
