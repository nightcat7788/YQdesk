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

/// A run whose display the bench could not keep on is not a pass, whatever
/// its stages say: with the display off the desktop does not follow its
/// refresh, so the numbers describe a screen that may have been dark. A run
/// that says the display was held passes on its stages alone.
#[test]
fn a_run_without_the_display_held_is_a_miss() {
    let mut dark = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    dark.notes.push(
        "display: NOT held: the display-on request was refused, so the display may have slept \
         during this run"
            .to_string(),
    );
    let misses = check_stream(&dark, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("display"), "{misses:?}");

    let mut held = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    held.notes
        .push("display: held on by the bench for this run (…)".to_string());
    assert_eq!(check_stream(&held, &BenchThresholds::default()), Ok(()));

    let mut dark_first_frame = report_with(&[("first_frame_ms", 60.0)]);
    dark_first_frame.notes.push(
        "display: NOT held and the turn-on call failed: the numbers may come from a dark display"
            .to_string(),
    );
    let misses = check_first_frame(&dark_first_frame, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("display"), "{misses:?}");
}

/// A run in which the compositor produced more compositions than the
/// display refreshes had nothing pacing the desktop — a dark display, or
/// the controller's own window presenting without the vertical blank and
/// feeding the loopback. It is not a pass, whatever its stages say; a
/// report whose count stays inside the refresh is judged on its stages.
#[test]
fn a_run_with_an_unpaced_compositor_is_a_miss() {
    let mut looped = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 10.0)]);
    looped.notes.push(
        "compositor: UNPACED: 90 compositions in one second on a display reported as 60 Hz — \
         nothing paced the compositor: the display was not scanning out, or a window on the \
         captured desktop presents without waiting for the vertical blank (on this bench the \
         controller's own window, feeding the capture); the numbers do not count"
            .to_string(),
    );
    let misses = check_stream(&looped, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("compositor"), "{misses:?}");

    let mut inside = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    inside.notes.push(
        "compositor: 58 compositions in the busiest second on a display reported as 60 Hz \
         (not more than it refreshes)"
            .to_string(),
    );
    assert_eq!(check_stream(&inside, &BenchThresholds::default()), Ok(()));

    let mut looped_first_frame = report_with(&[("first_frame_ms", 60.0)]);
    looped_first_frame.notes.push(
        "compositor: UNPACED: run 2 of 5 showed more compositions in one second than the \
         display's refresh allows — nothing paced the compositor in it; the numbers do not count"
            .to_string(),
    );
    let misses = check_first_frame(&looped_first_frame, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("compositor"), "{misses:?}");
}
