//! Command line entry point: parse the role (host or controller) and
//! dispatch into the library scenarios. All logic lives in the lib.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use spike_common::{StageStat, write_json};

use iroh_probe::endpoint::{RelayOpt, TransportWindows, build_endpoint_on, build_endpoint_opts};
use iroh_probe::host::{HostConfig, run_host};
use iroh_probe::scenarios::{connect, throughput};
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
    },
    /// Run the probe controller (控制端) against a host address file.
    Ctrl {
        /// Address file written by `host`.
        #[arg(long)]
        addr_file: PathBuf,
        /// Relay mode: `default`, `disabled`, or a relay URL.
        #[arg(long, value_parser, default_value = "disabled")]
        relay: RelayOpt,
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
) -> Result<(), String> {
    let ep = build_endpoint_on(relay, true, windows, Some(&bind_addr)).await?;
    let addr = ep.endpoint.addr();
    let text = addr::encode_addr(&addr)?;
    std::fs::write(&addr_out, text)
        .map_err(|e| format!("write addr file {}: {e}", addr_out.display()))?;
    eprintln!("iroh-probe host: addr written to {}", addr_out.display());
    let cfg = HostConfig {
        echo_streams: mode == "echo",
        sink_streams,
    };
    run_host(ep, cfg).await
}

async fn run_connect_cmd(
    addr_file: PathBuf,
    relay: RelayOpt,
    network_label: Option<String>,
    n: u32,
    zero_rtt: bool,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = addr::decode_addr(&text)?;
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
    report.notes.push(format!("relay={}", relay.as_label()));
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
    network_label: Option<String>,
    streams: u32,
    chunk_kb: u32,
    seconds: u32,
    windows: TransportWindows,
    out: PathBuf,
) -> Result<(), String> {
    let text = std::fs::read_to_string(&addr_file)
        .map_err(|e| format!("read addr file {}: {e}", addr_file.display()))?;
    let addr = addr::decode_addr(&text)?;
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

#[tokio::main]
async fn main() {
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
        } => {
            run_host_cmd(
                relay,
                addr_out,
                mode,
                sink_streams,
                windows_from(recv_window_mb, stream_window_mb, max_streams),
                bind_addr,
            )
            .await
        }
        Cmd::Ctrl {
            addr_file,
            relay,
            network_label,
            cmd,
        } => match cmd {
            CtrlCmd::Connect { n, zero_rtt, out } => {
                run_connect_cmd(addr_file, relay, network_label, n, zero_rtt, out).await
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
                    network_label,
                    streams,
                    chunk_kb,
                    seconds,
                    windows_from(recv_window_mb, stream_window_mb, max_streams),
                    out,
                )
                .await
            }
        },
    };
    if let Err(e) = result {
        eprintln!("iroh-probe: error: {e}");
        std::process::exit(1);
    }
}
