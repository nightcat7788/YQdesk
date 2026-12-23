//! Deterministic model-link simulation tests for adaptation controller v2 (plan 3A Task 4).

use yq_core::media::adapt::{AdaptConfig, AdaptController, Decision, Report};
use yq_core::platform::ScaleTier;

const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;

#[allow(clippy::too_many_arguments)]
fn run_step(
    ctrl: &mut AdaptController,
    t_ns: u64,
    written: u64,
    written_bytes: u64,
    received: u64,
    completed_bytes: u64,
    late_starved: u64,
    parity_bytes: u64,
) -> Decision {
    ctrl.step(&Report {
        now_ns: t_ns,
        written,
        written_bytes,
        received,
        completed_bytes,
        late_starved,
        parity_bytes,
        keyframe_requests: 0,
        rtt_ns: 20 * MS,
        source_fps: 60,
    })
}

fn feed_steady(
    ctrl: &mut AdaptController,
    start_ms: u64,
    steps: u64,
    cap_kbps: u64,
    parity_kbps: u64,
    backlog_frames: u64,
    starved_per_step: u64,
) -> Vec<(u64, Decision)> {
    let mut out = Vec::new();
    let bytes_per_step = cap_kbps * 1000 / 8 / 10; // 100 ms step
    let parity_per_step = parity_kbps * 1000 / 8 / 10;
    let mut written = backlog_frames;
    let mut received = 0u64;
    let mut completed = 0u64;
    let mut parity = 0u64;
    let mut starved = 0u64;
    for i in 0..steps {
        let t = (start_ms + i * 100) * MS;
        written += 6;
        received += 6;
        completed += bytes_per_step;
        parity += parity_per_step;
        starved += starved_per_step;
        let d = run_step(
            ctrl,
            t,
            written,
            written * 15_000,
            received,
            completed,
            starved,
            parity,
        );
        if d.rebuild {
            ctrl.on_encoder_answer(t, true);
        }
        out.push((t, d));
    }
    out
}

#[test]
fn the_start_tier_holds_then_climbs_when_clean() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 32_000,
        scaled_rebuild: true,
    });
    assert_eq!(ctrl.decision_now().bitrate_kbps, 8000);
    assert_eq!(ctrl.decision_now().fps_cap, 30);

    let trace = feed_steady(&mut ctrl, 0, 100, 40_000, 0, 0, 0);
    assert!(
        trace
            .iter()
            .any(|(_, d)| d.bitrate_kbps == 16_000 && d.fps_cap == 60 && d.rebuild),
        "must climb to (16000, 60) with a rebuild"
    );
    assert!(trace.iter().all(|(_, d)| d.bitrate_kbps <= 32_000));
    assert_eq!(ctrl.decision_now().bitrate_kbps, 32_000);
    assert_eq!(ctrl.decision_now().fps_cap, 0);
}

#[test]
fn a_clean_link_at_the_default_ceiling_climbs_exactly_once() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let trace = feed_steady(&mut ctrl, 0, 100, 20_000, 0, 0, 0);
    assert_eq!(ctrl.view().rebuilds, 0, "pure fps climb must not rebuild");
    assert_eq!(ctrl.decision_now().fps_cap, 0);
    let cap_flips = trace
        .windows(2)
        .filter(|w| w[0].1.fps_cap != w[1].1.fps_cap)
        .count();
    assert_eq!(cap_flips, 1, "fps cap should flip 30 -> 0 exactly once");
}

#[test]
fn a_half_rate_link_is_followed_down_in_bitrate_not_frames() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let trace = feed_steady(&mut ctrl, 0, 80, 4000, 0, 8, 0);
    let last = trace.last().unwrap().1;
    assert!(
        (1500..=4500).contains(&last.bitrate_kbps),
        "target should track ~0.9*4000, got {}",
        last.bitrate_kbps
    );
    assert_eq!(last.fps_cap, 0);
    assert!(ctrl.view().rebuilds >= 1 && ctrl.view().rebuilds <= 4);
}

#[test]
fn starvation_growth_cuts_without_a_backlog() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    feed_steady(&mut ctrl, 0, 20, 3000, 0, 0, 3);
    assert!(
        ctrl.view().cuts >= 1,
        "starvation growth must cut even with zero backlog"
    );
    assert!(ctrl.decision_now().bitrate_kbps < 8000);
}

#[test]
fn the_first_cut_halves_at_most_and_the_floor_is_500() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    // Establish published capacity near 200 kbps, then trigger first cut.
    feed_steady(&mut ctrl, 0, 5, 200, 0, 0, 0);
    let d1 = run_step(&mut ctrl, 600 * MS, 60, 900_000, 60, 12_500, 5, 0);
    assert!(
        d1.bitrate_kbps >= 4000,
        "first cut must keep at least half, got {}",
        d1.bitrate_kbps
    );
    // Repeated overload drives down to the floor but never below 500 kbps.
    let trace = feed_steady(&mut ctrl, 700, 40, 200, 0, 10, 4);
    assert!(trace.iter().all(|(_, d)| d.bitrate_kbps >= 500));
    assert_eq!(trace.last().unwrap().1.bitrate_kbps, 500);
}

#[test]
fn below_1200_the_scale_tiers_engage_in_order() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let mut t = 0u64;
    let mut seen = Vec::new();
    for cap in [1500, 1100, 700, 400] {
        let trace = feed_steady(&mut ctrl, t, 40, cap, 0, 0, 0);
        t += 4000;
        let scale = trace.last().unwrap().1.scale;
        seen.push(scale);
    }
    assert_eq!(
        seen,
        vec![
            ScaleTier::Full,
            ScaleTier::S85,
            ScaleTier::S66,
            ScaleTier::S50
        ]
    );
}

#[test]
fn a_very_slow_link_tiers_to_half_and_30fps() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    feed_steady(&mut ctrl, 0, 40, 400, 0, 0, 0);
    assert_eq!(ctrl.decision_now().scale, ScaleTier::S50);
    assert_eq!(ctrl.decision_now().fps_cap, 30);
    assert_eq!(ctrl.decision_now().bitrate_kbps, 500);
}

#[test]
fn an_encoder_without_scaled_rebuild_never_tiers() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: false,
    });
    feed_steady(&mut ctrl, 0, 50, 400, 0, 8, 3);
    assert_eq!(ctrl.decision_now().scale, ScaleTier::Full);
    assert_eq!(ctrl.decision_now().bitrate_kbps, 500);
    assert_eq!(ctrl.decision_now().fps_cap, 30);
}

#[test]
fn a_refused_rebuild_stops_asking_for_five_seconds() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    feed_steady(&mut ctrl, 0, 5, 1000, 0, 8, 3);
    ctrl.on_encoder_answer(500 * MS, false);
    let mut asked = false;
    for i in 1..49 {
        let t = (500 + i * 100) * MS;
        let d = run_step(
            &mut ctrl,
            t,
            50 + i * 6,
            (50 + i * 6) * 15_000,
            42,
            (5 + i) * 12_500,
            0,
            0,
        );
        if d.rebuild {
            asked = true;
        }
    }
    assert!(!asked, "must not ask for rebuild within 5 s of refusal");
}

#[test]
fn four_rebuilds_in_ten_seconds_are_the_budget() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let mut rebuild_times = Vec::new();
    let mut completed = 0u64;
    let mut starved = 0u64;
    for i in 0..120u64 {
        let t = i * 100 * MS;
        let cap_kbps = if (i / 10) % 2 == 0 { 400 } else { 3000 };
        completed += cap_kbps * 1000 / 8 / 10;
        starved += 2;
        let d = run_step(
            &mut ctrl,
            t,
            i * 6,
            i * 6 * 15_000,
            i * 6,
            completed,
            starved,
            0,
        );
        if d.rebuild {
            rebuild_times.push(t);
        }
    }
    for (idx, &start) in rebuild_times.iter().enumerate() {
        let in_window = rebuild_times[idx..]
            .iter()
            .take_while(|&&x| x - start < 10 * SEC)
            .count();
        assert!(
            in_window <= 4,
            "more than 4 rebuilds inside a 10 s window: {in_window}"
        );
    }
}

#[test]
fn no_oscillation_at_a_scale_boundary() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let mut completed = 0u64;
    let mut last_scale = ctrl.decision_now().scale;
    let mut flips = 0u32;
    for i in 0..600u64 {
        let t = i * 100 * MS;
        let cap_kbps = if (i / 5) % 2 == 0 { 1320 } else { 1345 };
        completed += cap_kbps * 1000 / 8 / 10;
        let d = run_step(&mut ctrl, t, i * 6, i * 6 * 15_000, i * 6, completed, 0, 0);
        if d.rebuild {
            ctrl.on_encoder_answer(t, true);
        }
        if d.scale != last_scale {
            flips += 1;
            last_scale = d.scale;
        }
    }
    assert!(
        flips <= 2,
        "scale flipped {flips} times at 1200 kbps boundary"
    );
}

#[test]
fn a_failed_climb_backs_off_and_doubles_the_wait() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 16_000,
        scaled_rebuild: true,
    });
    // Hold clean for 2.1 s -> climb (8000,30) -> (16000,60).
    let mut climbed_at = None;
    let mut completed = 0u64;
    let mut written = 0u64;
    for i in 0..30u64 {
        let t = i * 100 * MS;
        written += 6;
        completed += 8000 * 1000 / 8 / 10;
        let d = run_step(
            &mut ctrl,
            t,
            written,
            written * 15_000,
            written,
            completed,
            0,
            0,
        );
        if d.rebuild {
            ctrl.on_encoder_answer(t, true);
        }
        if d.bitrate_kbps == 16_000 && climbed_at.is_none() {
            climbed_at = Some(t);
        }
    }
    let first_climb = climbed_at.expect("must attempt climb to 16000");
    // Overload immediately after climb -> retreat to tier 0 and wait doubles to 4 s.
    let mut t = 3000 * MS;
    for _ in 0..4 {
        written += 6;
        completed += 8000 * 1000 / 8 / 10;
        let d = run_step(
            &mut ctrl,
            t,
            written + 10,
            (written + 10) * 15_000,
            written,
            completed,
            0,
            0,
        );
        if d.rebuild {
            ctrl.on_encoder_answer(t, true);
        }
        t += 100 * MS;
    }
    assert_eq!(ctrl.view().tier, 0, "failed climb must retreat to tier 0");
    // Recover cleanly: next climb must wait >= 4 s from retreat.
    let retreat_t = t - 100 * MS;
    let mut second_climb = None;
    for _ in 0..55 {
        written += 6;
        completed += 8000 * 1000 / 8 / 10;
        let d = run_step(
            &mut ctrl,
            t,
            written,
            written * 15_000,
            written,
            completed,
            0,
            0,
        );
        if d.bitrate_kbps == 16_000 {
            second_climb = Some(t);
            break;
        }
        t += 100 * MS;
    }
    let second = second_climb.expect("must retry climb after doubled wait");
    assert!(
        second >= retreat_t + 4 * SEC && second > first_climb,
        "second climb at {second}ms must be >= 4s after retreat {retreat_t}ms"
    );
}

#[test]
fn an_old_receiver_without_stream_reports_falls_back_to_halving() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    for i in 0..10u64 {
        let t = i * 100 * MS;
        run_step(
            &mut ctrl,
            t,
            i * 6 + 10,
            (i * 6 + 10) * 15_000,
            i * 6,
            0,
            0,
            0,
        );
    }
    assert!(ctrl.view().cuts >= 1);
    assert_eq!(ctrl.decision_now().bitrate_kbps, 4000);
}

#[test]
fn parity_bytes_are_subtracted_from_the_capacity() {
    let mut no_parity = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    let mut with_parity = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    feed_steady(&mut no_parity, 0, 40, 4000, 0, 8, 0);
    feed_steady(&mut with_parity, 0, 40, 4000, 1500, 8, 0);
    assert!(
        with_parity.decision_now().bitrate_kbps < no_parity.decision_now().bitrate_kbps,
        "parity overhead must lower the net target: {} vs {}",
        with_parity.decision_now().bitrate_kbps,
        no_parity.decision_now().bitrate_kbps
    );
}

#[test]
fn a_bunched_report_reads_as_one_step() {
    let mut ctrl = AdaptController::new(AdaptConfig {
        bitrate_kbps: 8000,
        scaled_rebuild: true,
    });
    run_step(&mut ctrl, 0, 10, 150_000, 0, 0, 0, 0);
    // 20 ms later (< MIN_STEP_NS = 50 ms): ignored as the same step.
    run_step(&mut ctrl, 20 * MS, 20, 300_000, 0, 0, 0, 0);
    assert_eq!(ctrl.view().cuts, 0);
}
