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
pub mod timer_res;

pub use endpoint::{ALPN, ProbeEndpoint, RelayOpt, build_endpoint};

/// Report skeleton for a probe run. Without an explicit `--network-label`
/// the run is two processes on the same machine, so the label defaults to
/// `"loopback"`; such numbers must never be presented as network performance.
///
/// Every report records its build profile in the notes: performance numbers
/// are only comparable between reports with the same profile.
pub fn make_report(title: &str, network_label: Option<&str>) -> spike_common::Report {
    spike_common::Report {
        title: title.to_string(),
        env: spike_common::collect_env(),
        network_label: network_label.unwrap_or("loopback").to_string(),
        stages: Vec::new(),
        notes: vec![
            format!(
                "build profile: {}",
                if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                }
            ),
            format!("measured_at_system_ms={}", spike_common::system_time_ms()),
        ],
    }
}
