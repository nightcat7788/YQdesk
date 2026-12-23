//! The two-process loopback stream run (Task 16b): the parent spawns the
//! `_controlled` and `_controller` child roles of the same executable and
//! reads the controller's report. Needs an unlocked desktop with a GPU and
//! capture access, so it is ignored by default.

#[test]
#[ignore = "需要桌面会话和显卡"]
fn short_stream_run_produces_a_report() {
    let dir = tempfile::tempdir().unwrap();
    let report = yq_bench::run_stream(yq_bench::StreamOpts {
        seconds: 4,
        width: 1280,
        height: 720,
        bitrate_kbps: 4000,
        source: yq_bench::Source::Scene,
        detail: yq_bench::Detail::Rich,
        impaired: yq_bench::ImpairedProfile::None,
        cc: yq_bench::Cc::Cubic,
        fps_cap: 0,
        adapt: yq_core::media::send::AdaptMode::Off,
        fec: yq_core::media::fec::FecMode::Off,
        intra_refresh: false,
        rc: yq_bench::RateMode::Cbr,
        seed: 7,
        no_window_exclusion: false, // 测量恒为假：只看画面走 CLI 的 --no-window-exclusion
        out: dir.path().join("r.json"),
        check: false,
        skip_quiet_window: true, // 在 cargo test 里跑，cargo.exe 自己就在任务列表里，等不到安静窗口
    })
    .unwrap();
    let g2g = report
        .stages
        .iter()
        .find(|s| s.name == "glass_to_glass_ms")
        .expect("glass_to_glass_ms");
    assert!(g2g.count > 0, "no frame was measured");
    assert!(report.notes.iter().any(|n| n.contains("present route")));
    assert!(std::path::Path::new(&dir.path().join("r.json")).exists());
}
