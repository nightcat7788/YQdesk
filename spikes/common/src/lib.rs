//! Shared helpers for the Phase 0 measurement spikes: sample statistics,
//! JSON reports, clock conversion, and host environment snapshot.

pub mod report;
pub mod stats;

pub use report::{Report, collect_env, now_ms, system_time_ms, write_json};
pub use stats::{Samples, StageStat};
