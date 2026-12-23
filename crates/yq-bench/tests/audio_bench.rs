//! The audio scenario's gate: the in-process M10 floor holds on the clean
//! and the loss-only profiles, and `check_audio` rejects a report whose
//! tripwire has been doctored. No real device, no window: the whole run is
//! the fake capture, real Opus, the seeded shim and the fake clock.

use yq_bench::audio::{AudioOpts, check_audio, run_audio};

/// Loss 0: the clean run meets the M10 floor — the median capture-to-sink
/// latency stays inside 60 ms and nothing plays before its picture (the
/// script includes the 150 ms segment, past D's ceiling, on purpose).
#[test]
fn the_clean_run_meets_the_m10_floor() {
    let report = run_audio(AudioOpts {
        loss_pct: 0.0,
        ..AudioOpts::default()
    })
    .expect("the clean run measures");
    assert!(
        report.latency_p50_ms <= 60.0,
        "the median end-to-end latency was {} ms, over the 60 ms bound ({report:?})",
        report.latency_p50_ms
    );
    assert_eq!(
        report.ahead_frames, 0,
        "no frame may play before its picture, on any g2g the script feeds"
    );
}

/// 2 % loss (no jitter — the profile Task 6's bounds were measured under):
/// the M10 floor still holds, and the seed really did lose frames for the
/// concealment to carry.
#[test]
fn two_percent_loss_stays_within_the_bounds() {
    let report = run_audio(AudioOpts {
        jitter_ms: 0,
        ..AudioOpts::default()
    })
    .expect("the loss run measures");
    assert!(
        report.latency_p50_ms <= 60.0,
        "the median end-to-end latency was {} ms, over the 60 ms bound ({report:?})",
        report.latency_p50_ms
    );
    assert_eq!(
        report.ahead_frames, 0,
        "no frame may play before its picture"
    );
    assert!(
        report.behind_ms_p50 <= 40.0,
        "the median behind-the-picture lag was {} ms, over the 40 ms bound ({report:?})",
        report.behind_ms_p50
    );
    assert!(
        report.concealed_dup + report.concealed_plc > 0,
        "the 2 % profile did not exercise loss; the concealment bounds are empty ({report:?})"
    );
}

/// The gate rejects a report whose ahead-tripwire has been doctored, and an
/// honest report passes its own gate.
#[test]
fn check_audio_rejects_a_doctored_report() {
    let report = run_audio(AudioOpts::default()).expect("the default run measures");
    assert!(
        check_audio(&report).is_ok(),
        "the honest report must pass its own gate ({report:?})"
    );
    let mut doctored = report;
    doctored.ahead_frames = 1;
    let miss = check_audio(&doctored).expect_err("a doctored ahead count must fail the gate");
    assert!(
        miss.contains("ahead"),
        "the miss must name the tripwire it caught, got: {miss}"
    );
}
