//! Report and threshold checks (Task 16a). These run the pass/fail logic
//! against synthesized `StageStat`s, with no media pipeline involved.

use yq_bench::report::*;
use yq_core::stats::{Samples, StageStat};

fn report_with(stages: &[(&str, f64)]) -> Report {
    Report {
        title: "t".into(),
        env: serde_json::Value::Null,
        network_label: NETWORK_LABEL.into(),
        stages: stages
            .iter()
            .map(|(name, p50)| {
                let mut s = Samples::new();
                s.push(*p50);
                StageStat::new(name, "ms", &s)
            })
            .collect(),
        notes: vec![],
    }
}

#[test]
fn stream_check_passes_at_the_thresholds() {
    let r = report_with(&[("glass_to_glass_ms", 20.0), ("frame_interval_ms", 17.2)]);
    assert_eq!(check_stream(&r, &BenchThresholds::default()), Ok(()));
}

#[test]
fn stream_check_names_each_missed_threshold() {
    let r = report_with(&[("glass_to_glass_ms", 20.1), ("frame_interval_ms", 18.0)]);
    let misses = check_stream(&r, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 2);
    assert!(misses[0].contains("glass_to_glass_ms") && misses[1].contains("fps"));
}

#[test]
fn first_frame_check_passes_and_fails_at_its_threshold() {
    let ok = report_with(&[("first_frame_ms", 150.0)]);
    assert_eq!(check_first_frame(&ok, &BenchThresholds::default()), Ok(()));

    let bad = report_with(&[("first_frame_ms", 150.1)]);
    let misses = check_first_frame(&bad, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1);
    assert!(misses[0].contains("first_frame_ms"));
}

#[test]
fn missing_stage_counts_as_a_miss() {
    let r = report_with(&[("glass_to_glass_ms", 20.0)]);
    let misses = check_stream(&r, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1);
    assert!(misses[0].contains("fps"));
}
