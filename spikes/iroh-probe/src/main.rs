//! Command line entry point: parse the role (host or controller) and
//! dispatch into the library scenarios. All logic lives in the lib.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use spike_common::{StageStat, write_json};

use iroh_probe::endpoint::{RelayOpt, TransportWindows, build_endpoint_on, build_endpoint_opts};
use iroh_probe::host::{HostConfig, HostScenario, run_host, run_scenario_host};
use iroh_probe::scenarios::{connect, datagram, priority, stop, switch, throughput};
use iroh_probe::{addr, make_report};

#[derive(Parser)]
#[command(
    name = "iroh-probe",
    about = "Measure iroh (QUIC) connection setup and stream throughput",
    long_about = "Two-process probe: run `host` first, then point `ctrl` at the address file it wrote."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the probe host (被控端): accept connections, echo or sink streams.
    Host {
        /// Relay mode: `default`, `disabled`, or a relay URL.
        #[arg(long, value_parser, default_value = "disabled")]
        relay: RelayOpt,
        /// File to write the host's EndpointAddr to (JSON, single line).
        #[arg(long)]
        addr_out: PathBuf,
        /// Stream behavior per inbound stream: echo (connect scenario) or
        /// sink (throughput scenario).
        #[arg(long, value_parser = ["echo", "sink"], default_value = "echo")]
        mode: String,
        /// Sink mode: expected number of inbound uni streams per connection
        /// (bookkeeping only, 0 = unbounded).
        #[arg(long, default_value_t = 0)]
        sink_streams: u32,
        /// Connection-level receive window in MB (maps to
        /// QuicTransportConfig::receive_window).
        #[arg(long)]
        recv_window_mb: Option<u32>,
        /// Per-stream receive window in MB (maps to
        /// QuicTransportConfig::stream_receive_window).
        #[arg(long)]
        stream_window_mb: Option<u32>,
        /// Concurrent uni stream limit (maps to
        /// QuicTransportConfig::max_concurrent_uni_streams).
        #[arg(long)]
        max_streams: Option<u32>,
        /// Socket address to bind, e.g. "127.0.0.1:0" for true loopback.
        /// Defaults to "0.0.0.0:0" (all IPv4 interfaces, random port).
        #[arg(long, default_value = "0.0.0.0:0")]
        bind_addr: String,
        /// Task 13 measurement scenario: `priority`, `stop`, `datagram`, or
        /// `switch` (Task 14). Replaces the echo/sink modes; every connection
        /// is then driven by the scenario's command bi stream from the
        /// controller.
        #[arg(long, value_parser = ["priority", "stop", "datagram", "switch"])]
        scenario: Option<String>,
    },
    /// Run the probe controller (控制端) against a host address file.
    Ctrl {
        /// Address file written by `host`.
        #[arg(long)]
        addr_file: PathBuf,
        /// Relay mode: `default`, `disabled`, or a relay URL.
        #[arg(long, value_parser, default_value = "disabled")]
        relay: RelayOpt,
        /// Strip every direct address from the dialled address so the
        /// connection is forced through a relay. Requires the host address
        /// to carry a relay URL (start the host with `--relay`).
        #[arg(long)]
        relay_only: bool,
        /// Label for the network in reports (defaults to "loopback").
        #[arg(long)]
        network_label: Option<String>,
        #[command(subcommand)]
        cmd: CtrlCmd,
    },
}

#[derive(Subcommand)]
enum CtrlCmd {
    /// Measure repeated connection setup.
    Connect {
        /// Number of fresh dials to measure.
        #[arg(long, default_value_t = 20)]
        n: u32,
        /// Also measure 0-RTT dials (needs the host to stay up between runs).
        #[arg(long)]
        zero_rtt: bool,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Measure stream throughput.
    Throughput {
        /// Number of uni streams to write concurrently.
        #[arg(long, default_value_t = 4)]
        streams: u32,
        /// Chunk size per write, in KB.
        #[arg(long, default_value_t = 256)]
        chunk_kb: u32,
        /// Duration of the run, in seconds.
        #[arg(long, default_value_t = 10)]
        seconds: u32,
        /// Connection-level receive window in MB.
        #[arg(long)]
        recv_window_mb: Option<u32>,
        /// Per-stream receive window in MB.
        #[arg(long)]
        stream_window_mb: Option<u32>,
        /// Concurrent uni stream limit.
        #[arg(long)]
        max_streams: Option<u32>,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Measure stream priority under a saturating bulk load: one-way latency
    /// of 64-byte messages every 10 ms, default priority vs set_priority(10).
    Priority {
        /// Number of bulk (saturating) uni streams.
        #[arg(long, default_value_t = 8)]
        bulk_streams: u32,
        /// Duration of each round, in seconds (two rounds total).
        #[arg(long, default_value_t = 10)]
        seconds: u32,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Measure stop-sending: frames every 5 ms (8-byte header + payload),
    /// stale streams stopped; stop->stopped() latency, bytes saved, and a
    /// no-stop control round.
    Stop {
        /// Total bytes per frame, including the 8-byte frame-number header.
        #[arg(long, default_value_t = 262144)]
        frame_bytes: u32,
        /// Duration of each round, in seconds (stop + control round).
        #[arg(long, default_value_t = 10)]
        seconds: u32,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Measure datagram ping-pong RTT (iroh 1.7 exposes
    /// send_datagram/read_datagram), with a one-uni-stream-per-message
    /// fallback when datagrams are unavailable.
    Datagram {
        /// Messages per second.
        #[arg(long, default_value_t = 500)]
        msgs_per_sec: u32,
        /// Duration of the run, in seconds.
        #[arg(long, default_value_t = 10)]
        seconds: u32,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Measure session survival across a network switch: the host sends a
    /// timestamped message every 10 ms; run `tools/switch-network.ps1`
    /// mid-run from another terminal to disable and re-enable the wired
    /// adapter. Gaps between consecutive arrivals are accounted per message.
    Switch {
        /// Duration of the run, in seconds.
        #[arg(long, default_value_t = 60)]
        seconds: u32,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
}

fn windows_from(
    recv_window_mb: Option<u32>,
    stream_window_mb: Option<u32>,
    max_streams: Option<u32>,
) -> TransportWindows {
    TransportWindows {
        recv_window_mb,
        stream_window_mb,
        max_streams,
    }
}

/// The exact command line of this run, for the report notes.
fn cli_args_note() -> String {
    format!(
        "cli args: {}",
        std::env::args().collect::<Vec<_>>().join(" ")
    )
}

/// Applies `--relay-only` to a decoded host address: strips every direct
/// address so the dial is forced through a relay. Errors when the address
/// has no relay URL at all (see `addr::force_relay_only`).
fn apply_relay_only(
    addr: iroh::EndpointAddr,
    relay_only: bool,
) -> Result<iroh::EndpointAddr, String> {
    if relay_only {
        addr::force_relay_only(addr)
    } else {
        Ok(addr)
    }
}

fn note_windows(notes: &mut Vec<String>, windows: &TransportWindows) {
    notes.push(format!(
        "recv_window_mb={:?} stream_window_mb={:?} max_streams={:?} (unset = probe default 64KiB per stream)",
        windows.recv_window_mb, windows.stream_window_mb, windows.max_streams
    ));
}

async fn run_host_cmd(
    relay: RelayOpt,
    addr_out: PathBuf,
    mode: String,
    sink_streams: u32,
    windows: TransportWindows,
    bind_addr: String,
    scenario: Option<String>,
) -> Result<(), String> {
    let ep = build_endpoint_on(relay.clone(), true, windows, Some(&bind_addr)).await?;
    // With relays enabled, wait until the endpoint has actually contacted
    // its relay: `addr()` is a snapshot, and taken straight after bind it
    // would carry only direct IPs, no relay URL — not dialable through the
    // relay path (Task 14: --relay-only needs that URL in the file).
    // Bounded so a host pointed at an unreachable relay fails fast instead
    // of parking forever without writing the address file.
    if !matches!(relay, RelayOpt::Disabled) {
        const RELAY_ONLINE_TIMEOUT: Duration = Duration::from_secs(10);
        if tokio::time::timeout(RELAY_ONLINE_TIMEOUT, ep.endpoint.online())
            .await
            .is_err()
        {
            return Err(format!(
                "host relay not online within {}s (relay={}); check the relay is reachable \
                 (--relay <url> or default). No address file was written.",
                RELAY_ONLINE_TIMEOUT.as_secs(),
                relay.as_label()
            ));
        }
    }
    let addr = ep.endpoint.addr();
    let text = addr::encode_addr(&addr)?;
    std::fs::write(&addr_out, text)
        .map_err(|e| format!("write addr file {}: {e}", addr_out.display()))?;
    eprintln!("iroh-probe host: addr written to {}", addr_out.display());
    if let Some(scenario) = scenario {
        let scenario: HostScenario = scenario.parse()?;
        return run_scenario_host(ep, scenario).await;
    }
    let cfg = HostConfig {
        echo_streams: mode == "echo",
        sink_streams,
    };
    run_host(ep, cfg).await
}

async fn run_connect_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    n: u32,
    zero_rtt: bool,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, TransportWindows::default()).await?;

    let start = std::time::Instant::now();
    let results = connect::run_connect(&ep, &addr, n).await?;

    let mut dial = spike_common::Samples::new();
    let mut first_byte = spike_common::Samples::new();
    for r in &results {
        dial.push(r.dial_ms);
        first_byte.push(r.first_byte_ms);
    }

    let mut report = make_report("connect", network_label.as_deref());
    report.notes.push(cli_args_note());
    report.stages.push(StageStat::new("dial_ms", "ms", &dial));
    report
        .stages
        .push(StageStat::new("first_byte_ms", "ms", &first_byte));
    report.notes.push(format!("n={n}"));
    report.notes.push(format!(
        "via_relay_count={}",
        results.iter().filter(|r| r.via_relay).count()
    ));
    report.notes.push(format!(
        "via_relay_end_count={} (paths() re-sampled after the echo round trip, before close; \
         the dial-time count is a snapshot and can differ once iroh upgrades the path)",
        results.iter().filter(|r| r.via_relay_end).count()
    ));
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!("relay_only={relay_only}"));
    if relay_only {
        report.notes.push(format!(
            "dial address held {} relay URL(s), direct addresses stripped before dialing",
            addr.addrs.len()
        ));
    }
    report.notes.push(format!(
        "first_byte_ms measured from dial start to the host's echo of a {}-byte probe payload",
        connect::PROBE_PAYLOAD_LEN
    ));

    if zero_rtt {
        match connect::run_connect_0rtt(&ep, &addr, n).await? {
            Some((zresults, attempted)) => {
                let mut z = spike_common::Samples::new();
                let accepted = zresults.iter().filter(|r| r.accepted).count();
                for r in &zresults {
                    z.push(r.dial_0rtt_ms);
                }
                report.stages.push(StageStat::new("dial_0rtt_ms", "ms", &z));
                report
                    .notes
                    .push(format!("0rtt_attempted_count={attempted}/{n}"));
                report
                    .notes
                    .push(format!("0rtt_accepted_count={accepted}/{}", zresults.len()));
            }
            None => {
                report
                    .notes
                    .push("0rtt=未做: into_0rtt could not be attempted on any dial".to_string());
            }
        }
    }

    report
        .notes
        .push(format!("elapsed_s={:.3}", start.elapsed().as_secs_f64()));
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    eprintln!(
        "iroh-probe ctrl connect: dial_ms p50={:?} p95={:?}; first_byte_ms p50={:?} p95={:?}; report at {}",
        dial.percentile(50.0),
        dial.percentile(95.0),
        first_byte.percentile(50.0),
        first_byte.percentile(95.0),
        out.display()
    );
    Ok(())
}

async fn run_throughput_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    streams: u32,
    chunk_kb: u32,
    seconds: u32,
    windows: TransportWindows,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, windows).await?;

    let (result, samples, writer_errors) =
        throughput::run_throughput_report(&ep, &addr, streams, chunk_kb, seconds).await?;

    let mut report = make_report("throughput", network_label.as_deref());
    report.notes.push(cli_args_note());
    report
        .stages
        .push(StageStat::new("throughput", "Mbps", &samples));
    report.notes.push(format!("streams={streams}"));
    report.notes.push(format!("chunk_kb={chunk_kb}"));
    report.notes.push(format!("writer_errors={writer_errors}"));
    report.notes.push(format!("seconds={seconds}"));
    report.notes.push(format!(
        "total_mb={:.2}",
        result.mbps * seconds as f64 / 8.0
    ));
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!("relay_only={relay_only}"));
    report.notes.push(format!(
        "path_dial={} path_end={} (paths() snapshots: right after the handshake, and \
         re-sampled after the run before close; --relay-only strips every direct dial \
         candidate, so the dial/handshake can only traverse the relay, but iroh is free \
         to upgrade to a direct path afterwards)",
        result.via_relay, result.via_relay_end
    ));
    if relay_only && !result.via_relay_end {
        report.notes.push(
            "PATH UPGRADED TO DIRECT: the selected path at end-of-run is not relay, so the \
             Mbps number is NOT pure relay-path throughput (the dial and handshake still \
             went through the relay)"
                .to_string(),
        );
    }
    note_windows(&mut report.notes, &windows);
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    eprintln!(
        "iroh-probe ctrl throughput: {} streams x {}KB chunk = {:.1} Mbps; report at {}",
        result.streams,
        result.chunk_kb,
        result.mbps,
        out.display()
    );
    Ok(())
}

async fn run_priority_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    bulk_streams: u32,
    seconds: u32,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, TransportWindows::default()).await?;

    let start = std::time::Instant::now();
    let data = priority::run_priority_report(&ep, &addr, bulk_streams, seconds).await?;

    let mut report = make_report("priority", network_label.as_deref());
    report.notes.push(cli_args_note());
    report.stages.push(StageStat::new(
        "default_owd_ms",
        "ms",
        &data.default_samples,
    ));
    report.stages.push(StageStat::new(
        "prioritized_owd_ms",
        "ms",
        &data.prioritized_samples,
    ));
    report.notes.push(format!("bulk_streams={bulk_streams}"));
    report.notes.push(format!("seconds_per_round={seconds}"));
    report.notes.push(format!(
        "latency_msg_bytes={} interval_ms={}",
        priority::LATENCY_MSG_BYTES,
        priority::LATENCY_INTERVAL_MS
    ));
    report.notes.push(format!(
        "prioritized with SendStream::set_priority({}) on the latency stream",
        priority::LATENCY_PRIORITY
    ));
    report.notes.push(
        "one_way latency = controller system_time_ms at read minus host system_time_ms stamped \
         before write_all; both processes on one machine share one clock"
            .to_string(),
    );
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!(
        "timer_resolution_1ms={} ({})",
        iroh_probe::timer_res::resolution_raised(),
        iroh_probe::timer_res::policy_note()
    ));
    let r = &data.result;
    let ratio = if r.default_p95_ms > 0.0 {
        r.prioritized_p95_ms / r.default_p95_ms
    } else {
        f64::NAN
    };
    report
        .notes
        .push(format!("prioritized_default_p95_ratio={ratio:.3}"));
    if ratio < 0.8 {
        report
            .notes
            .push("prioritized round clearly better (p95 ratio < 0.8)".to_string());
    } else {
        report.notes.push(
            "prioritized round NOT clearly better; per the plan this would change the media \
             layer design: priority would have to be queued in the application layer"
                .to_string(),
        );
    }
    report
        .notes
        .push(format!("elapsed_s={:.3}", start.elapsed().as_secs_f64()));
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    eprintln!(
        "iroh-probe ctrl priority: default p50={:.3} p95={:.3} ms; prioritized p50={:.3} \
         p95={:.3} ms; report at {}",
        r.default_p50_ms,
        r.default_p95_ms,
        r.prioritized_p50_ms,
        r.prioritized_p95_ms,
        out.display()
    );
    Ok(())
}

async fn run_stop_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    frame_bytes: u32,
    seconds: u32,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, TransportWindows::default()).await?;

    let start = std::time::Instant::now();
    let data = stop::run_stop_report(&ep, &addr, frame_bytes, seconds).await?;
    let r = &data.result;
    let s = &data.stop_round;
    let c = &data.control_round;

    let mut report = make_report("stop", network_label.as_deref());
    report.notes.push(cli_args_note());
    report.stages.push(StageStat::new(
        "stopped_observed_ms",
        "ms",
        &r.stopped_observed_ms,
    ));
    report.notes.push(format!(
        "frame_bytes={frame_bytes} (8-byte frame-number header + payload)"
    ));
    report.notes.push(format!(
        "seconds_per_round={seconds} interval_ms={} stop_code={}",
        stop::FRAME_INTERVAL_MS,
        stop::STOP_CODE
    ));
    report.notes.push(
        "stop round: controller reads 8-byte headers only and calls stop(0) on every stream \
         older than the newest; frame bodies are not read during the round"
            .to_string(),
    );
    report.notes.push(format!(
        "stop->stopped() latency = host's stopped() resolution timestamp minus controller's \
         stop-issue timestamp, both system_time_ms (one machine, shared clock)"
    ));
    report.notes.push(format!(
        "stop_round: frames_opened={} stopped_events={} finished_events={} \
         written_percent={:.1} (host bytes actually written / frames x frame_bytes)",
        s.frames_opened, s.stopped_events, s.finished_events, s.written_percent
    ));
    report.notes.push(format!(
        "control_round (no stop, controller fully drains every frame): frames_opened={} \
         finished_events={} written_percent={:.1}",
        c.frames_opened, c.finished_events, c.written_percent
    ));
    report.notes.push(format!(
        "bytes accounting granularity: {}-byte chunks; stop-round totals snapshot before the \
         last (never-stopped) frame is drained, so saved percent is a lower bound",
        stop::CHUNK_BYTES
    ));
    report.notes.push(format!(
        "other_streams_intact={} (stop round: the never-stopped last frame arrived complete \
         and pattern-correct; control round: {}/{} frames complete)",
        r.other_streams_intact, c.verified_intact, c.verified_total
    ));
    report.notes.push(format!(
        "bytes_saved_percent={:.1} = 100 - stop_round_written_percent",
        r.bytes_saved_percent
    ));
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!(
        "timer_resolution_1ms={} ({})",
        iroh_probe::timer_res::resolution_raised(),
        iroh_probe::timer_res::policy_note()
    ));
    report
        .notes
        .push(format!("elapsed_s={:.3}", start.elapsed().as_secs_f64()));
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    eprintln!(
        "iroh-probe ctrl stop: stopped() p50={:.3} p95={:.3} ms; bytes saved {:.1}%; other \
         streams intact: {}; report at {}",
        r.stopped_observed_ms.percentile(50.0).unwrap_or(f64::NAN),
        r.stopped_observed_ms.percentile(95.0).unwrap_or(f64::NAN),
        r.bytes_saved_percent,
        r.other_streams_intact,
        out.display()
    );
    Ok(())
}

async fn run_datagram_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    msgs_per_sec: u32,
    seconds: u32,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, TransportWindows::default()).await?;

    let start = std::time::Instant::now();
    let data = datagram::run_datagram_report(&ep, &addr, msgs_per_sec, seconds).await?;

    let mut report = make_report("datagram", network_label.as_deref());
    report.notes.push(cli_args_note());
    let mode_label = match data.result {
        datagram::DatagramResult::Supported { .. } => "datagrams",
        datagram::DatagramResult::StreamPerMessage { .. } => "streams",
    };
    let stage_name = match data.result {
        datagram::DatagramResult::Supported { .. } => "rtt_ms",
        datagram::DatagramResult::StreamPerMessage { .. } => "stream_rtt_ms",
    };
    report
        .stages
        .push(StageStat::new(stage_name, "ms", &data.rtt_samples));
    report.notes.push(format!("msgs_per_sec={msgs_per_sec}"));
    report.notes.push(format!("seconds={seconds}"));
    report.notes.push(format!(
        "iroh 1.7 Connection exposes send_datagram/read_datagram; \
         max_datagram_size()={:?} (None = disabled/unpeer-supported) is a \
         path-MTU-derived value for THIS path and varies between runs \
         (previous loopback runs measured 1414 and 1162); on real paths it \
         is typically ~1200, which shrinks the payload budget for \
         mouse-trail datagrams accordingly",
        data.max_datagram_size
    ));
    report.notes.push(format!("mode={mode_label}"));
    report.notes.push(format!(
        "sent={} echoed={} send_errors={} (loss={:.2}%)",
        data.sent,
        data.echoed,
        data.send_errors,
        if data.sent > 0 {
            (data.sent - data.echoed) as f64 / data.sent as f64 * 100.0
        } else {
            f64::NAN
        }
    ));
    if let Some(overhead) = data.overhead_bytes_per_message {
        report.notes.push(format!(
            "overhead_bytes_per_message={overhead} (connection sent_bytes delta minus \
             payload, per message; includes QUIC framing, excludes ACK-only packets)"
        ));
        report.notes.push(
            "数据报不可用，鼠标轨迹要走流 (datagrams unavailable; mouse trails must use streams)"
                .to_string(),
        );
    } else {
        report.notes.push(
            "rtt measured with Instant in the controller process (send to echo received)"
                .to_string(),
        );
    }
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!(
        "timer_resolution_1ms={} ({})",
        iroh_probe::timer_res::resolution_raised(),
        iroh_probe::timer_res::policy_note()
    ));
    report
        .notes
        .push(format!("elapsed_s={:.3}", start.elapsed().as_secs_f64()));
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    let (p50, p95) = match &data.result {
        datagram::DatagramResult::Supported {
            rtt_p50_ms,
            rtt_p95_ms,
        } => (*rtt_p50_ms, *rtt_p95_ms),
        datagram::DatagramResult::StreamPerMessage { p50_ms, p95_ms, .. } => (*p50_ms, *p95_ms),
    };
    eprintln!(
        "iroh-probe ctrl datagram: mode={mode_label} rtt p50={p50:.3} p95={p95:.3} ms; \
         report at {}",
        out.display()
    );
    Ok(())
}

async fn run_switch_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    relay_only: bool,
    network_label: Option<String>,
    seconds: u32,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = apply_relay_only(addr::decode_addr(&text)?, relay_only)?;
    let ep = build_endpoint_opts(relay.clone(), false, TransportWindows::default()).await?;

    let start = std::time::Instant::now();
    let data = switch::run_switch_report(&ep, &addr, seconds).await?;
    let r = &data.result;

    let mut report = make_report("switch", network_label.as_deref());
    report.notes.push(cli_args_note());
    report
        .stages
        .push(StageStat::new("arrival_gap_ms", "ms", &data.gap_samples));
    report.notes.push(format!(
        "survived={} max_gap_ms={:.3} gaps_over_100ms={}",
        r.survived, r.max_gap_ms, r.gaps_over_100ms
    ));
    report.notes.push(format!("seconds={seconds}"));
    report.notes.push(format!(
        "host cadence: one {}-byte timestamped message every {} ms on one uni stream",
        switch::SWITCH_MSG_BYTES,
        switch::SWITCH_INTERVAL_MS
    ));
    report.notes.push(format!(
        "received={} last_seq={} (a jump in seq means lost data)",
        data.received, data.last_seq
    ));
    report.notes.push(format!(
        "survived = messages kept arriving until within {:.0} ms of the run's end and the \
         connection did not close early",
        switch::END_GRACE_MS
    ));
    report.notes.push(format!("relay={}", relay.as_label()));
    report.notes.push(format!("relay_only={relay_only}"));
    report.notes.push(format!("via_relay={}", data.via_relay));
    report.notes.push(format!(
        "path_end={} (paths() re-sampled at the end of the run, before close; after a \
         network switch this is where the session actually ended up — the dial-time \
         via_relay above is only a snapshot)",
        data.path_end
    ));
    report.notes.push(format!(
        "host system_time_ms stamps received={} backward_jumps={} (stamp = \
         spike_common::system_time_ms, Unix epoch ms written by the host right before \
         each send; both processes on one machine share one clock, so backward jumps \
         should be 0)",
        data.host_stamps, data.host_stamp_backward_jumps
    ));
    report.notes.push(format!(
        "timer_resolution_1ms={} ({})",
        iroh_probe::timer_res::resolution_raised(),
        iroh_probe::timer_res::policy_note()
    ));
    report
        .notes
        .push(format!("elapsed_s={:.3}", start.elapsed().as_secs_f64()));
    write_json(&out, &report).map_err(|e| format!("write report {}: {e}", out.display()))?;
    eprintln!(
        "iroh-probe ctrl switch: survived={} max_gap_ms={:.3} gaps_over_100ms={} received={}; \
         report at {}",
        r.survived,
        r.max_gap_ms,
        r.gaps_over_100ms,
        data.received,
        out.display()
    );
    Ok(())
}

#[tokio::main]
async fn main() {
    // Hold 1 ms system timer resolution for the whole run: tokio tickers
    // are otherwise quantized to the ~15.6 ms Windows default, which would
    // stretch the scenario cadences (10 ms messages, 5 ms frames, 2 ms
    // pings) to ~64 Hz. Non-fatal when it fails (noted in reports).
    let _timer_guard = iroh_probe::timer_res::TimerGuard::acquire();
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Host {
            relay,
            addr_out,
            mode,
            sink_streams,
            recv_window_mb,
            stream_window_mb,
            max_streams,
            bind_addr,
            scenario,
        } => {
            run_host_cmd(
                relay,
                addr_out,
                mode,
                sink_streams,
                windows_from(recv_window_mb, stream_window_mb, max_streams),
                bind_addr,
                scenario,
            )
            .await
        }
        Cmd::Ctrl {
            addr_file,
            relay,
            relay_only,
            network_label,
            cmd,
        } => match cmd {
            CtrlCmd::Connect { n, zero_rtt, out } => {
                run_connect_cmd(
                    addr_file,
                    relay,
                    relay_only,
                    network_label,
                    n,
                    zero_rtt,
                    out,
                )
                .await
            }
            CtrlCmd::Throughput {
                streams,
                chunk_kb,
                seconds,
                recv_window_mb,
                stream_window_mb,
                max_streams,
                out,
            } => {
                run_throughput_cmd(
                    addr_file,
                    relay,
                    relay_only,
                    network_label,
                    streams,
                    chunk_kb,
                    seconds,
                    windows_from(recv_window_mb, stream_window_mb, max_streams),
                    out,
                )
                .await
            }
            CtrlCmd::Priority {
                bulk_streams,
                seconds,
                out,
            } => {
                run_priority_cmd(
                    addr_file,
                    relay,
                    relay_only,
                    network_label,
                    bulk_streams,
                    seconds,
                    out,
                )
                .await
            }
            CtrlCmd::Stop {
                frame_bytes,
                seconds,
                out,
            } => {
                run_stop_cmd(
                    addr_file,
                    relay,
                    relay_only,
                    network_label,
                    frame_bytes,
                    seconds,
                    out,
                )
                .await
            }
            CtrlCmd::Datagram {
                msgs_per_sec,
                seconds,
                out,
            } => {
                run_datagram_cmd(
                    addr_file,
                    relay,
                    relay_only,
                    network_label,
                    msgs_per_sec,
                    seconds,
                    out,
                )
                .await
            }
            CtrlCmd::Switch { seconds, out } => {
                run_switch_cmd(addr_file, relay, relay_only, network_label, seconds, out).await
            }
        },
    };
    if let Err(e) = result {
        eprintln!("iroh-probe: error: {e}");
        std::process::exit(1);
    }
}
