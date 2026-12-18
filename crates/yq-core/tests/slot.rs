use std::time::{Duration, Instant};
use yq_core::media::slot::LatestSlot;

#[test]
fn take_returns_the_newest_and_drops_older_items() {
    let slot = LatestSlot::new(2);
    assert_eq!(slot.put(1), None);
    assert_eq!(slot.put(2), None);
    assert_eq!(slot.put(3), Some(1)); // 满了，挤掉最旧的
    assert_eq!(slot.take(Duration::from_millis(10)), Some(3)); // 2 被丢掉
    assert_eq!(slot.len(), 0);
    assert_eq!(slot.evicted(), 2);
}

#[test]
fn take_waits_for_an_item_or_times_out() {
    let slot = LatestSlot::new(1);
    let started = Instant::now();
    assert_eq!(slot.take(Duration::from_millis(50)), None);
    assert!(started.elapsed() >= Duration::from_millis(45));
    slot.put(7);
    let started = Instant::now();
    assert_eq!(slot.take(Duration::from_secs(5)), Some(7));
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn capacity_zero_means_one() {
    let slot = LatestSlot::new(0);
    slot.put(1);
    assert_eq!(slot.put(2), Some(1));
}
