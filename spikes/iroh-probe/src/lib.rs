//! iroh probe: a two-process tool (host 被控端 and controller 控制端) that
//! measures QUIC connection setup and stream throughput over iroh.
//!
//! All measurement logic lives in this library; `main.rs` only parses the
//! command line and dispatches, so integration tests can drive every
//! scenario directly.

pub mod addr;
pub mod endpoint;
pub mod host;
pub mod scenarios;

pub use endpoint::{build_endpoint, ProbeEndpoint, RelayOpt, ALPN};

/// Report skeleton for a probe run. Without an explicit `--network-label`
/// the run is two processes on the same machine, so the label defaults to
/// `"loopback"`; such numbers must never be presented as network performance.
pub fn make_report(title: &str, network_label: Option<&str>) -> spike_common::Report {
    spike_common::Report {
        title: title.to_string(),
        env: spike_common::collect_env(),
        network_label: network_label.unwrap_or("loopback").to_string(),
        stages: Vec::new(),
        notes: Vec::new(),
    }
}
