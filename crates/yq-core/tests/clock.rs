use yq_core::clock::*;

#[test]
fn zero_delay_gives_the_clock_difference() {
    // 被控端时钟比主控端快 5000ns
    let s = estimate_offset(1000, 6000, 6000, 1000).unwrap();
    assert_eq!(
        s,
        ClockSample {
            offset_ns: 5000,
            rtt_ns: 0
        }
    );
}

#[test]
fn delay_asymmetry_biases_only_half_the_difference() {
    // 上行 300ns、下行 200ns、被控端处理 100ns，真实偏差 5000ns
    let s = estimate_offset(1000, 6300, 6400, 1600).unwrap();
    assert_eq!(s.offset_ns, 5050);
    assert_eq!(s.rtt_ns, 500);
}

#[test]
fn negative_offset_is_supported() {
    // 被控端时钟比主控端慢 7000ns
    let s = estimate_offset(10_000, 3000, 3000, 10_000).unwrap();
    assert_eq!(s.offset_ns, -7000);
    assert_eq!(s.rtt_ns, 0);
}

#[test]
fn impossible_exchanges_are_rejected() {
    assert!(estimate_offset(1000, 6000, 6000, 999).is_err()); // 回包早于发包
    assert!(estimate_offset(1000, 6000, 6000, 1000 + 2_000_000_000).is_err()); // 往返 2 秒
}

#[test]
fn median_ignores_one_outlier() {
    let mut sync = ClockSync::default();
    assert_eq!(sync.offset_ns(), None);
    for offset in [1000, 1000, 1000, 1000, 9000] {
        sync.update(ClockSample {
            offset_ns: offset,
            rtt_ns: 300,
        });
    }
    sync.update(ClockSample {
        offset_ns: 1000,
        rtt_ns: 120,
    });
    assert_eq!(sync.offset_ns(), Some(1000));
    assert_eq!(sync.rtt_ns(), Some(120));
}

#[test]
fn glass_to_glass_uses_the_offset() {
    // 被控端的 15000 对应主控端的 10000；主控端在 12000 渲染完
    let mut sync = ClockSync::default();
    sync.update(ClockSample {
        offset_ns: 5000,
        rtt_ns: 0,
    });
    assert_eq!(sync.controlled_to_controller_ns(15000), Some(10000));
    assert_eq!(sync.glass_to_glass_ns(15000, 12000), Some(2000));
}

#[test]
fn monotonic_ns_never_goes_backwards() {
    let mut last = monotonic_ns();
    for _ in 0..1000 {
        let now = monotonic_ns();
        assert!(now >= last);
        last = now;
    }
}
