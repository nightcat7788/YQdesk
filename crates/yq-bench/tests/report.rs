//! Report and threshold checks (Task 16a). These run the pass/fail logic
//! against synthesized `StageStat`s, with no media pipeline involved.

use yq_bench::report::*;
use yq_bench::weaknet::{Cc, ImpairedProfile, RateMode, WeakNetOpts, check_weaknet};
use yq_bench::{Detail, Source, proposed_gate_notes};
use yq_core::media::fec::{FecMode, FecRatio};
use yq_core::media::send::AdaptMode;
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
        extra: None,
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

/// A click report with the given stages and a `100 of 100 landed` note: the
/// click check needs the note to pass at all.
fn click_report_with(stages: &[(&str, f64)]) -> Report {
    let mut r = report_with(stages);
    r.notes
        .push("click: 100 of 100 landed on the pad".to_string());
    r
}

/// The input path's split must be physically possible (fix F5): a
/// `click_to_pad_ms` median below 0 — the first desktop run measured a
/// constant −744 ms, which was the two children's clock-origin gap, not a
/// latency — or above 200 ms, which nothing on the input path takes, means
/// the split subtracted clocks the session never joined. Such a run is a
/// miss however good the glass time looks.
#[test]
fn a_click_run_with_an_impossible_click_to_pad_median_is_a_miss() {
    let t = BenchThresholds::default();
    let ok = click_report_with(&[("click_to_glass_ms", 30.0), ("click_to_pad_ms", 6.0)]);
    assert_eq!(check_click(&ok, &t), Ok(()));

    // The band's edges pass: zero is a landed-and-answered-in-0ms click,
    // and 200 ms is the band's own limit.
    let edges = click_report_with(&[("click_to_glass_ms", 30.0), ("click_to_pad_ms", 0.0)]);
    assert_eq!(check_click(&edges, &t), Ok(()));
    let edge_hi = click_report_with(&[("click_to_glass_ms", 30.0), ("click_to_pad_ms", 200.0)]);
    assert_eq!(check_click(&edge_hi, &t), Ok(()));

    // Below 0 the pad answered before the click was sent.
    let before = click_report_with(&[("click_to_glass_ms", 30.0), ("click_to_pad_ms", -744.0)]);
    let misses = check_click(&before, &t).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("click_to_pad_ms"), "{misses:?}");
    assert!(misses[0].contains("impossible"), "{misses:?}");

    // Above 200 ms is just as impossible on the input path.
    let late = click_report_with(&[("click_to_glass_ms", 30.0), ("click_to_pad_ms", 200.1)]);
    let misses = check_click(&late, &t).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("click_to_pad_ms"), "{misses:?}");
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
         captured desktop presents without waiting for the vertical blank (on this bench, for \
         example, the controller's own window when it is not cloaked); the numbers do not count"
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

/// A run whose controller window the bench could not cloak is not a pass,
/// whatever its stages say: that window's presents reach the compositor and
/// can feed the loopback, and the compositor's count catches that only when
/// the loop runs faster than the display refreshes. A report whose window
/// was cloaked passes this check and stays subject to the display and
/// compositor checks and the thresholds. So is a run started with
/// `--no-window-exclusion` — that flag is for looking at the picture, and
/// its note makes `--check` fail on its own, whether or not the loop ran
/// fast enough to show in the compositor's count.
#[test]
fn a_run_whose_controller_window_is_not_cloaked_is_a_miss() {
    let mut bare = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    bare.notes.push(
        "controller window: NOT cloaked: excluded from capture, but DWMWA_CLOAKED reported 0x0 \
         after DwmSetWindowAttribute succeeded, without DWM_CLOAKED_APP; the window's own frames \
         can reach the compositor and feed the capture, so the numbers do not count"
            .to_string(),
    );
    let misses = check_stream(&bare, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("not cloaked"), "{misses:?}");

    let mut cloaked = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    cloaked
        .notes
        .push(yq_bench::capture_exclude::ISOLATED_NOTE.to_string());
    assert_eq!(check_stream(&cloaked, &BenchThresholds::default()), Ok(()));

    // Stages inside every band: only the note can make this a miss.
    let mut skipped = report_with(&[("glass_to_glass_ms", 12.0), ("frame_interval_ms", 16.7)]);
    skipped.notes.push(
        "controller window excluded from capture: skipped (--no-window-exclusion); not cloaked \
         either — the window's own frames reach the compositor and can feed the capture"
            .to_string(),
    );
    let misses = check_stream(&skipped, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("--no-window-exclusion"), "{misses:?}");

    let mut bare_first_frame = report_with(&[("first_frame_ms", 60.0)]);
    bare_first_frame.notes.push(
        "controller window: NOT cloaked: runs 3, 4 of 5 ran with the controller's window not \
         cloaked — its own frames could feed the capture in those runs; the numbers do not count"
            .to_string(),
    );
    let misses = check_first_frame(&bare_first_frame, &BenchThresholds::default()).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("not cloaked"), "{misses:?}");
}

/// The synthetic 4K gate carries the design's exit-condition numbers
/// (plan C Task 9): the 35 ms median from section 8's step 1, and the
/// p99/fps initial values documented in the plan. The check must pass a
/// report inside the bands, name a median miss, and name a p99 miss (a
/// spiky stream whose median is fine but whose worst percentile blows the
/// receiver's frame deadline).
#[test]
fn the_synth_4k_gate_uses_the_designs_numbers() {
    let t = BenchThresholds::synth_4k();
    assert_eq!(t.glass_to_glass_p50_ms, 35.0);
    assert_eq!(t.glass_to_glass_p99_ms, 60.0);
    assert_eq!(t.min_fps, 55.0);

    let pass = report_with(&[("glass_to_glass_ms", 34.9), ("frame_interval_ms", 18.1)]);
    assert_eq!(check_stream(&pass, &t), Ok(()));

    let slow = report_with(&[("glass_to_glass_ms", 35.1), ("frame_interval_ms", 18.1)]);
    let misses = check_stream(&slow, &t).unwrap_err();
    assert!(
        misses
            .iter()
            .any(|miss| miss.contains("exceeds the 35.0 ms threshold")),
        "{misses:?}"
    );

    // A spiky stage: 90 samples at 30 ms and 10 at 70 ms. The median is
    // fine, the 99th percentile is over the 60 ms the receiver's frame
    // deadline already invalidates - the p99 line must fire, and alone.
    let mut spiky = Samples::new();
    for _ in 0..90 {
        spiky.push(30.0);
    }
    for _ in 0..10 {
        spiky.push(70.0);
    }
    let mut stages = Vec::new();
    stages.push(StageStat::new("glass_to_glass_ms", "ms", &spiky));
    let mut interval = Samples::new();
    interval.push(18.1);
    stages.push(StageStat::new("frame_interval_ms", "ms", &interval));
    let spiky_report = Report {
        title: "t".into(),
        env: serde_json::Value::Null,
        network_label: NETWORK_LABEL.into(),
        stages,
        notes: vec![],
        // Plan B's field (its Task 16); every Report literal carries it.
        extra: None,
    };
    let misses = check_stream(&spiky_report, &t).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert!(misses[0].contains("p99"), "{misses:?}");
}

#[test]
fn the_new_mechanism_cells_are_record_only() {
    let mut r = report_with(&[]);
    r.extra = Some(serde_json::json!({
        "receiver": {
            "presented": 100,
            "settled_received": 100,
            "settled_presented": 10,
            "settled_max_backlog_frames": 99.0,
            "longest_gap_ms": 999999.0
        }
    }));
    assert_eq!(
        check_weaknet(&r, ImpairedProfile::M4, AdaptMode::V2, Cc::Cubic),
        Ok(())
    );
    assert_eq!(
        check_weaknet(&r, ImpairedProfile::Loss2, AdaptMode::Off, Cc::Delay),
        Ok(())
    );
    assert!(check_weaknet(&r, ImpairedProfile::Loss2, AdaptMode::Off, Cc::Cubic).is_err());
}

#[test]
fn the_proposed_gate_lines_are_recorded() {
    let base = WeakNetOpts {
        seconds: 30,
        width: 1920,
        height: 1080,
        bitrate_kbps: 8000,
        source: Source::Synth,
        detail: Detail::Rich,
        impaired: ImpairedProfile::Loss2,
        cc: Cc::Cubic,
        fps_cap: 0,
        adapt: AdaptMode::Off,
        fec: FecMode::Off,
        intra_refresh: false,
        rc: RateMode::Cbr,
        seed: 7,
        out: std::path::PathBuf::from("unused.json"),
    };

    let delay = proposed_gate_notes(&WeakNetOpts {
        cc: Cc::Delay,
        ..base.clone()
    });
    assert_eq!(delay.len(), 1);
    assert!(
        delay[0].contains("proposed gate (record-only)") && delay[0].contains("700"),
        "{delay:?}"
    );

    let fec = proposed_gate_notes(&WeakNetOpts {
        fec: FecMode::Fixed(FecRatio(2)),
        ..base.clone()
    });
    assert_eq!(fec.len(), 1);
    assert!(
        fec[0].contains("proposed gate (record-only)") && fec[0].contains("800"),
        "{fec:?}"
    );

    let v2 = proposed_gate_notes(&WeakNetOpts {
        impaired: ImpairedProfile::Cap4,
        adapt: AdaptMode::V2,
        ..base.clone()
    });
    assert_eq!(v2.len(), 1);
    assert!(
        v2[0].contains("proposed gate (record-only)") && v2[0].contains("90%"),
        "{v2:?}"
    );

    assert!(
        proposed_gate_notes(&WeakNetOpts {
            impaired: ImpairedProfile::M4,
            cc: Cc::Delay,
            fec: FecMode::Fixed(FecRatio(4)),
            adapt: AdaptMode::V2,
            ..base
        })
        .is_empty()
    );
}
