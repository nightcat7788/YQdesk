//! Integration tests for the iroh probe: address round trip, stream-stop
//! isolation, and the loopback default of `make_report`.

use std::time::Duration;

use futures_lite::future::or;
use tokio::sync::mpsc;

/// Host-side report for one echo stream: (stream index, stop code).
/// A stop code of `None` means the send side finished cleanly
/// (`stopped()` resolved with `Ok(None)`: all data acked, nothing stopped).
type StopReport = (usize, Option<u64>);

/// Resolves with the first item the channel yields, or with `None` once
/// `limit` elapses. `or` + timer per the plan's requirement for
/// "completes / does not complete within N seconds".
async fn report_or_timeout(
    rx: &mut mpsc::UnboundedReceiver<StopReport>,
    limit: Duration,
) -> Option<StopReport> {
    or(async { rx.recv().await }, async {
        tokio::time::sleep(limit).await;
        None
    })
    .await
}

#[tokio::test]
async fn addr_round_trips() {
    let ep = iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, true)
        .await
        .unwrap();
    let text = iroh_probe::addr::encode_addr(&ep.endpoint.addr()).unwrap();
    assert_eq!(
        iroh_probe::addr::decode_addr(&text).unwrap(),
        ep.endpoint.addr()
    );
    ep.endpoint.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_only_affects_the_stopped_stream() {
    // 两个端点都在本机，不用中继。控制端开 4 条单向流，各写 100 KB 后 finish。
    // 控制端这一侧扮演接收方：它先读完 4 条流的开头各 16 字节，然后对第 1、2 条调
    // RecvStream::stop(0)，把第 3、4 条读完整。被控端这一侧是发送方，它报告每条流的
    // SendStream::stopped() 是否完成。
    // 断言三条：第 1、2 条的 stopped() 在 2 秒内完成；第 3、4 条的 stopped() 在 2 秒内
    // 不完成；第 3、4 条读到的字节数各是 100 * 1024 - 16。
    //
    // 写和读必须并发：100 KB 的写入会先被探针默认的 64 KiB 单流接收窗口挡住，
    // 只有控制端读回显、被控端继续读入站流，窗口信用才流动。
    // 另外两点 iroh/noq 语义必须遵守：被控端任务要一直持有 Endpoint 和
    // Connection 句柄（最后一侧句柄被丢弃会不优雅地断开连接）。
    const STREAMS: usize = 4;
    const PAYLOAD: usize = 100 * 1024;
    const PREFIX: usize = 16;
    const STOP_CODE: u32 = 0;
    const TWO_SECONDS: Duration = Duration::from_secs(2);

    // Host (被控端) and controller (控制端) endpoints, both on this machine.
    // The probe default transport window (64 KiB per stream) keeps the host's
    // echo of streams 3/4 from completing while the controller refuses to
    // read: most of the 100 KiB echo stays blocked behind the receive window,
    // so the send side cannot finish and stopped() cannot resolve.
    let host = iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, true)
        .await
        .unwrap();
    let ctrl = iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, true)
        .await
        .unwrap();
    let addr = host.endpoint.addr();

    // Host side: accept the connection, then for every inbound uni stream echo
    // it verbatim onto a new outbound uni stream (the host is the sender, as
    // in the real product), and report when SendStream::stopped() resolves.
    // The task keeps the endpoint and connection handles alive until the
    // controller closes the connection.
    let (stopped_tx, mut stopped_rx) = mpsc::unbounded_channel::<StopReport>();
    let host_task = tokio::task::spawn({
        let host = host.clone();
        async move {
            let conn = host
                .endpoint
                .accept()
                .await
                .expect("host endpoint closed before any inbound connection")
                .await
                .map_err(|e| e.to_string())
                .unwrap();
            for _ in 0..STREAMS {
                let mut recv = conn.accept_uni().await.unwrap();
                let mut send = conn.open_uni().await.unwrap();
                let tx = stopped_tx.clone();
                tokio::task::spawn(async move {
                    // Reports are keyed by the 1-based stream number from the
                    // payload tag, not by accept order: the controller's
                    // writers may open their streams in any order.
                    let mut tag = [0u8; 4];
                    if recv.read_exact(&mut tag).await.is_err() {
                        return; // connection is dying; the test fails elsewhere
                    }
                    let number = u32::from_le_bytes(tag) as usize;
                    if send.write_all(&tag).await.is_err() {
                        return;
                    }
                    loop {
                        match recv.read_chunk(64 * 1024).await.unwrap() {
                            Some(chunk) => {
                                if let Err(e) = send.write_chunk(chunk).await {
                                    // Receiver rejected the echo: propagate the stop onto
                                    // the inbound stream (dropping a RecvStream with
                                    // unread data would stop it implicitly anyway).
                                    if let iroh::endpoint::WriteError::Stopped(code) = e {
                                        recv.stop(code).ok();
                                    }
                                    break;
                                }
                            }
                            None => {
                                // Inbound finished cleanly; close the echo the same way.
                                send.finish().ok();
                                break;
                            }
                        }
                    }
                    let code = match send.stopped().await {
                        Ok(Some(varint)) => Some(u64::from(varint)),
                        _ => None, // Ok(None): finished cleanly; Err: connection gone
                    };
                    tx.send((number, code)).ok();
                });
            }
            // Hold the connection until the controller closes it.
            let _ = conn.closed().await;
        }
    });

    // Controller: dial the host, open 4 uni streams concurrently (each tags
    // itself with a 4-byte LE header that the host echoes verbatim, so echoes
    // can be identified without relying on accept order), write 100 KB per
    // stream, finish. The writes run while the reads below happen: with the
    // 64 KiB default receive window, the echo drain is what lets them finish.
    let conn = ctrl
        .endpoint
        .connect(addr, iroh_probe::endpoint::ALPN)
        .await
        .map_err(|e| e.to_string())
        .unwrap();
    for index in 0..STREAMS {
        let conn = conn.clone();
        tokio::task::spawn(async move {
            let mut send = conn.open_uni().await.unwrap();
            let mut payload = vec![0u8; PAYLOAD];
            // 1-based stream number, matching the plan's "第 1、2 条 / 第 3、4 条".
            payload[..4].copy_from_slice(&((index as u32) + 1).to_le_bytes());
            // Streams 1 and 2 are expected to be stopped by the host once the
            // controller stops their echo streams (the stop propagates onto
            // the inbound stream), so tolerate write errors here.
            if send.write_all(&payload).await.is_err() {
                return;
            }
            send.finish().ok();
        });
    }

    // Controller acts as receiver: accept the 4 echo streams and read each
    // one's first 16 bytes. The first 4 bytes of the prefix carry the 1-based
    // stream number the host echoed verbatim, so echoes are identified
    // without relying on accept order and exactly PREFIX bytes are consumed.
    // Slot 0 stays unused so the vec indexes match the 1-based numbering.
    let mut recvs: Vec<Option<_>> = (0..=STREAMS).map(|_| None).collect();
    for _ in 0..STREAMS {
        let mut recv = conn.accept_uni().await.unwrap();
        let mut prefix = [0u8; PREFIX];
        recv.read_exact(&mut prefix).await.unwrap();
        let index = u32::from_le_bytes(prefix[..4].try_into().unwrap()) as usize;
        assert!(
            (1..=STREAMS).contains(&index),
            "echo stream tag {index} out of range"
        );
        recvs[index] = Some(recv);
    }
    // Drop the unused 0-slot; downstream indices are 0-based
    // (recvs[0]/recvs[1] are the plan's streams 1/2, recvs[2]/recvs[3] are 3/4).
    let mut recvs: Vec<_> = recvs.into_iter().skip(1).map(|r| r.unwrap()).collect();

    // Stop echo streams 1 and 2; leave 3 and 4 untouched.
    recvs[0].stop(STOP_CODE.into()).unwrap();
    recvs[1].stop(STOP_CODE.into()).unwrap();

    // Assertion 1: stopped() for streams 1 and 2 resolves within 2 seconds
    // (reports may arrive in either order and carry the 1-based stream number
    // from the payload tag). The stop code must be the one the controller
    // sent: STOP_CODE (0), so later tasks can rely on code semantics.
    let mut seen = Vec::new();
    for _ in [1usize, 2] {
        match report_or_timeout(&mut stopped_rx, TWO_SECONDS).await {
            Some(rep) => seen.push(rep),
            None => panic!("no stopped() report within 2 seconds; got {seen:?}"),
        }
    }
    seen.sort_unstable();
    assert_eq!(
        seen,
        vec![(1, Some(STOP_CODE as u64)), (2, Some(STOP_CODE as u64))],
        "expected stop reports for streams 1 and 2 with stop code {STOP_CODE}"
    );

    // Assertion 2: stopped() for streams 3 and 4 does NOT resolve within 2
    // seconds. `or` + timer: the timer branch must win (None).
    let leaked = report_or_timeout(&mut stopped_rx, TWO_SECONDS).await;
    assert!(
        leaked.is_none(),
        "streams 3 and 4 must not be stopped within 2 seconds, but got {leaked:?}"
    );

    // Assertion 3: streams 3 and 4 carry exactly PAYLOAD - PREFIX bytes after
    // the already-consumed 16-byte prefix, then EOF.
    for index in [2usize, 3] {
        let recv = &mut recvs[index];
        let mut rest = recv
            .read_chunk(PAYLOAD - PREFIX)
            .await
            .unwrap()
            .map(|c| c.len())
            .unwrap_or(0);
        while let Some(chunk) = recv.read_chunk(PAYLOAD).await.unwrap() {
            rest += chunk.len();
        }
        assert_eq!(rest, PAYLOAD - PREFIX, "stream {} byte count", index + 1);
    }

    // Drain: the host task exits once the connection close reaches it.
    conn.close(0u32.into(), b"done");
    let _ = host_task.await;
    ctrl.endpoint.close().await;
    host.endpoint.close().await;
}

#[test]
fn report_is_labelled_loopback() {
    // 没有传 --network-label 时，生成的 Report.network_label 必须是 "loopback"。
    assert_eq!(
        iroh_probe::make_report("connect", None).network_label,
        "loopback"
    );
    assert_eq!(
        iroh_probe::make_report("connect", Some("wsl2-nat")).network_label,
        "wsl2-nat"
    );
}

// ---------------------------------------------------------------------------
// Task 13 scenario integration tests: each drives the real host loop
// (`run_scenario_host`) against the real controller-side run function, with
// short rounds so the suite stays fast.
// ---------------------------------------------------------------------------

use iroh_probe::host::{HostScenario, run_scenario_host};

/// Starts a scenario host in the background. Returns the host's address, the
/// host endpoint (to close at the end), and the host task's join handle.
/// Closing both endpoints ends the accept loop, so joining the task reflects
/// a clean shutdown rather than a leaked task.
async fn start_scenario_host(
    scenario: HostScenario,
) -> (
    iroh::EndpointAddr,
    iroh_probe::ProbeEndpoint,
    tokio::task::JoinHandle<()>,
) {
    let host = iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, true)
        .await
        .unwrap();
    let addr = host.endpoint.addr();
    let host_task = tokio::task::spawn({
        let host = host.clone();
        async move {
            let _ = run_scenario_host(host, scenario).await;
        }
    });
    (addr, host, host_task)
}

#[tokio::test(flavor = "multi_thread")]
async fn priority_scenario_reports_both_rounds() {
    // 1 s rounds with a 10 ms cadence need the 1 ms system timer resolution:
    // at the ~15.6 ms Windows default the >=50-sample floors would sit on
    // only ~14 ticks of margin on a busy machine.
    let _timer = iroh_probe::timer_res::TimerGuard::acquire();
    let (addr, host, host_task) = start_scenario_host(HostScenario::Priority).await;
    let ctrl =
        iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, false)
            .await
            .unwrap();

    let data = iroh_probe::scenarios::priority::run_priority_report(&ctrl, &addr, 2, 1)
        .await
        .expect("priority rounds over loopback");

    // 1 second at 10 ms cadence: at least half the expected messages must
    // have been timed in each round (jitter-tolerant lower bound).
    assert!(
        data.default_samples.len() >= 50,
        "default round samples: {}",
        data.default_samples.len()
    );
    assert!(
        data.prioritized_samples.len() >= 50,
        "prioritized round samples: {}",
        data.prioritized_samples.len()
    );
    assert!(data.result.default_p50_ms >= 0.0);
    assert!(data.result.default_p95_ms >= data.result.default_p50_ms);
    assert!(data.result.prioritized_p95_ms >= data.result.prioritized_p50_ms);

    ctrl.endpoint.close().await;
    host.endpoint.close().await;
    let _ = host_task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_scenario_saves_bytes_and_last_frame_intact() {
    // 1 s rounds with a 5 ms frame cadence: same timer-resolution reasoning
    // as the priority test (see there).
    let _timer = iroh_probe::timer_res::TimerGuard::acquire();
    let (addr, host, host_task) = start_scenario_host(HostScenario::Stop).await;
    let ctrl =
        iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, false)
            .await
            .unwrap();

    // 128 KiB frames: comfortably larger than the probe's 64 KiB per-stream
    // receive window, so stopped streams really are cut off mid-frame.
    let frame_bytes = 128 * 1024;
    let data = iroh_probe::scenarios::stop::run_stop_report(&ctrl, &addr, frame_bytes, 1)
        .await
        .expect("stop rounds over loopback");

    // The stop round must have produced stopped() observations and saved
    // bytes (streams are header-only read, so every stale stop cuts off the
    // blocked remainder of the frame).
    assert!(
        !data.result.stopped_observed_ms.is_empty(),
        "no stopped() observations"
    );
    assert!(
        data.result.bytes_saved_percent > 0.0,
        "bytes saved: {}",
        data.result.bytes_saved_percent
    );
    assert!(
        data.result.other_streams_intact,
        "unstopped/control streams did not arrive intact"
    );
    // The control round shows what not stopping costs: ~full writes.
    assert!(
        data.control_round.written_percent > 90.0,
        "control round wrote only {}%",
        data.control_round.written_percent
    );

    ctrl.endpoint.close().await;
    host.endpoint.close().await;
    let _ = host_task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn datagram_scenario_pings_over_loopback() {
    // 1 s of 100 msg/s pings needs the 1 ms timer resolution (see the
    // priority test for the margin math).
    let _timer = iroh_probe::timer_res::TimerGuard::acquire();
    let (addr, host, host_task) = start_scenario_host(HostScenario::Datagram).await;
    let ctrl =
        iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, false)
            .await
            .unwrap();

    let data = iroh_probe::scenarios::datagram::run_datagram_report(&ctrl, &addr, 100, 1)
        .await
        .expect("datagram pings over loopback");

    // iroh 1.7 exposes datagrams on both default endpoints: the Supported
    // variant is expected, with most pings echoed back.
    assert!(
        data.max_datagram_size.is_some(),
        "max_datagram_size() returned None"
    );
    match &data.result {
        iroh_probe::scenarios::datagram::DatagramResult::Supported {
            rtt_p50_ms,
            rtt_p95_ms,
        } => {
            assert!(*rtt_p50_ms >= 0.0);
            assert!(*rtt_p95_ms >= *rtt_p50_ms);
        }
        other => panic!("expected Supported, got {other:?}"),
    }
    assert!(data.echoed >= 50, "echoed: {}", data.echoed);
    assert_eq!(data.rtt_samples.len() as u64, data.echoed);

    ctrl.endpoint.close().await;
    host.endpoint.close().await;
    let _ = host_task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn switch_scenario_survives_on_loopback() {
    // 2 s of 10 ms messages needs the 1 ms timer resolution (see the
    // priority test for the margin math).
    let _timer = iroh_probe::timer_res::TimerGuard::acquire();
    let (addr, host, host_task) = start_scenario_host(HostScenario::Switch).await;
    let ctrl =
        iroh_probe::endpoint::build_endpoint(iroh_probe::endpoint::RelayOpt::Disabled, false)
            .await
            .unwrap();

    let data = iroh_probe::scenarios::switch::run_switch_report(&ctrl, &addr, 2)
        .await
        .expect("switch round over loopback");

    // 2 s at 10 ms = ~200 messages; tolerate half for scheduling slop.
    assert!(data.received >= 100, "received: {}", data.received);
    assert!(data.result.survived, "loopback must not drop the session");
    assert_eq!(
        data.result.gaps_over_100ms, 0,
        "no gap over 100 ms is expected on loopback"
    );
    assert!(
        data.result.max_gap_ms < 100.0,
        "max gap {} ms on loopback",
        data.result.max_gap_ms
    );
    // One reliable ordered stream: the last seq equals the message count.
    assert_eq!(data.last_seq, u64::from(data.received));
    // Every message carried the host's system_time_ms stamp, and the shared
    // one-machine clock never went backwards.
    assert_eq!(data.host_stamps, data.received);
    assert_eq!(data.host_stamp_backward_jumps, 0);
    // One gap sample per received message after the first.
    assert_eq!(data.gap_samples.len() as u64, u64::from(data.received) - 1);
    // Path sampling: no relay configured, so both the dial-time snapshot and
    // the end-of-run re-sample must read "direct".
    assert!(!data.via_relay);
    assert_eq!(data.path_end, "direct");

    ctrl.endpoint.close().await;
    host.endpoint.close().await;
    let _ = host_task.await;
}
