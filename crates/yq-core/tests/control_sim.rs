//! The adaptation controller against a model link: a source of so many
//! frames a second, frames of so many bytes with a keyframe every so many,
//! a link that carries so many bytes a second in the order they were
//! written, and a receiver report every 100 ms that is as old as the link's
//! one-way delay. Fractional frames accumulate between two clocks, as they
//! do for real; the controller only ever sees the integer totals.
//!
//! Every bound below was read off the trace and then widened to keep the
//! test meaningful without being brittle.

use std::collections::VecDeque;

use yq_core::media::control::{
    CREEP_FRAMES, ControlConfig, ControlView, Controller, Decision, Report,
};

const REPORT_NS: u64 = 100_000_000;
const ONE_WAY_NS: u64 = 15_000_000;
const FRAME_BYTES: f32 = 16_700.0;
const KEYFRAME_BYTES: f32 = 96_000.0;
const KEYFRAME_EVERY: u64 = 120;

/// One frame on the link: what is left of it, and whether its first bytes
/// have gone out — that is the moment the receiver counts it as received.
struct OnTheWire {
    left: f32,
    started: bool,
}

struct Link {
    source_fps: f32,
    capacity_bytes_s: f32,
    /// Bytes in a plain frame, and in a keyframe; an encoder that pads to
    /// one size whatever it is asked sets both to that size.
    plain_bytes: f32,
    key_bytes: f32,
    /// Frames written, waiting for the link, in order.
    queue: VecDeque<OnTheWire>,
    /// The fraction of a frame produced but not yet written.
    produced: f32,
    seq: u64,
    written_frames: u64,
    written_bytes: u64,
    received: u64,
    keyframe_requests: u64,
    now_ns: u64,
}

impl Link {
    /// A link of `capacity_mbps`.
    fn new(source_fps: f32, capacity_mbps: f32) -> Self {
        Self {
            source_fps,
            capacity_bytes_s: capacity_mbps * 1e6 / 8.0,
            plain_bytes: FRAME_BYTES,
            key_bytes: KEYFRAME_BYTES,
            queue: VecDeque::new(),
            produced: 0.0,
            seq: 0,
            written_frames: 0,
            written_bytes: 0,
            received: 0,
            keyframe_requests: 0,
            now_ns: 0,
        }
    }

    fn bytes_s(capacity_mbps: f32) -> f32 {
        capacity_mbps * 1e6 / 8.0
    }

    /// Writes what the source produces under `fps_cap` (zero: none) in
    /// `dt_ns`; every 120th frame is a keyframe.
    fn produce(&mut self, fps_cap: u32, dt_ns: u64) {
        let fps = if fps_cap == 0 {
            self.source_fps
        } else {
            self.source_fps.min(fps_cap as f32)
        };
        self.produced += fps * dt_ns as f32 / 1e9;
        while self.produced >= 1.0 {
            self.produced -= 1.0;
            let keyframe = self.seq.is_multiple_of(KEYFRAME_EVERY);
            let size = if keyframe {
                self.key_bytes
            } else {
                self.plain_bytes
            };
            self.queue.push_back(OnTheWire {
                left: size,
                started: false,
            });
            self.seq += 1;
            self.written_frames += 1;
            self.written_bytes += size as u64;
        }
    }

    /// Carries what the link can in `dt_ns`, in the order written.
    fn deliver(&mut self, dt_ns: u64) {
        let mut budget = self.capacity_bytes_s * dt_ns as f32 / 1e9;
        while budget > 0.0 {
            let Some(front) = self.queue.front_mut() else {
                break;
            };
            if !front.started {
                front.started = true;
                self.received += 1;
            }
            let carried = budget.min(front.left);
            front.left -= carried;
            budget -= carried;
            if front.left > 0.0 {
                break;
            }
            self.queue.pop_front();
        }
    }

    fn queued_bytes(&self) -> f32 {
        self.queue.iter().map(|frame| frame.left).sum()
    }
}

struct Sim {
    link: Link,
    controller: Controller,
    /// What the receiver had counted when the last interval ended — what
    /// the next report says.
    reported: u64,
    decisions: Vec<(u64, Decision)>,
    views: Vec<ControlView>,
    queued: Vec<(u64, f32)>,
    received: Vec<(u64, u64)>,
}

impl Sim {
    fn new(cfg: ControlConfig, source_fps: f32, capacity_mbps: f32) -> Self {
        Self {
            link: Link::new(source_fps, capacity_mbps),
            controller: Controller::new(cfg),
            reported: 0,
            decisions: Vec::new(),
            views: Vec::new(),
            queued: Vec::new(),
            received: Vec::new(),
        }
    }

    /// One report interval. The source runs for the one-way delay under the
    /// cap in force; the controller steps on the report that was made at
    /// the end of the last interval; the source runs for the rest under the
    /// new cap; the link carries what it can for the whole interval.
    fn step(&mut self) {
        let start = self.link.now_ns;
        let cap = self.controller.decision_now().fps_cap;
        self.link.produce(cap, ONE_WAY_NS);
        let report = Report {
            now_ns: start + ONE_WAY_NS,
            written: self.link.written_frames,
            written_bytes: self.link.written_bytes,
            received: self.reported,
            keyframe_requests: self.link.keyframe_requests,
            rtt_ns: 2 * ONE_WAY_NS,
            source_fps: self.link.source_fps as u32,
        };
        let decision = self.controller.step(&report);
        self.decisions.push((report.now_ns / 1_000_000, decision));
        self.views.push(self.controller.view());
        self.link.produce(decision.fps_cap, REPORT_NS - ONE_WAY_NS);
        self.link.deliver(REPORT_NS);
        self.reported = self.link.received;
        self.link.now_ns = start + REPORT_NS;
        self.queued
            .push((self.link.now_ns / 1_000_000, self.link.queued_bytes()));
        self.received
            .push((self.link.now_ns / 1_000_000, self.link.received));
    }

    /// The cap in force at every report from `from_ms` on.
    fn caps(&self, from_ms: u64) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.decisions
            .iter()
            .filter(move |(ms, _)| *ms >= from_ms)
            .map(|(ms, decision)| (*ms, decision.fps_cap))
    }

    /// Frames a second the receiver took delivery of in the second
    /// starting at `second`.
    fn delivered_fps(&self, second: u64) -> f32 {
        let at = |ms: u64| {
            self.received
                .iter()
                .find(|(when, _)| *when == ms)
                .map_or(0, |(_, received)| *received)
        };
        (at((second + 1) * 1_000) - at(second * 1_000)) as f32
    }

    /// Prints every step; only when `YQ_SIM_TRACE` is set, for tuning.
    fn trace(&self) {
        if std::env::var("YQ_SIM_TRACE").is_err() {
            return;
        }
        for ((_, view), (_, queued)) in self.decisions.iter().zip(&self.views).zip(&self.queued) {
            eprintln!(
                "cap {:>2}  {:-04} kbps  queue {:5.1}  capacity {:5.1}  probe {:>5} ms  climb {}  probing {}  queued {:7.0} B",
                view.fps_cap,
                view.bitrate_kbps,
                view.queue_frames,
                view.capacity_fps,
                view.probe_interval_ms,
                view.climb,
                view.probing,
                queued
            );
        }
    }

    /// Bytes queued at the worst moment from `from_ms` on.
    fn worst_queue(&self, from_ms: u64) -> f32 {
        self.queued
            .iter()
            .filter(|(ms, _)| *ms >= from_ms)
            .map(|(_, bytes)| *bytes)
            .fold(0.0, f32::max)
    }
}

fn config(honoured: bool, shrinks: bool) -> ControlConfig {
    ControlConfig {
        bitrate_kbps: 8000,
        bitrate_honoured: honoured,
        rebuild_shrinks_frames: shrinks,
    }
}

/// Runs `seconds`, giving `change` the link at the start of every interval.
fn run(sim: &mut Sim, seconds: u64, change: impl Fn(u64, &mut Link)) {
    for _ in 0..seconds * 10 {
        change(sim.link.now_ns / 1_000_000, &mut sim.link);
        sim.step();
    }
    sim.trace();
}

/// 20 Mbit/s until 5 s, 3 Mbit/s for ten seconds, 20 Mbit/s after.
fn collapse(ms: u64, link: &mut Link) {
    link.capacity_bytes_s = if (5_000..15_000).contains(&ms) {
        Link::bytes_s(3.0)
    } else {
        Link::bytes_s(20.0)
    };
}

#[test]
fn a_fast_link_is_never_capped() {
    let mut sim = Sim::new(config(false, false), 60.0, 80.0);
    run(&mut sim, 60, |_, _| {});
    assert!(
        sim.decisions
            .iter()
            .all(|(_, d)| d.fps_cap == 0 && d.bitrate_kbps == 8000 && !d.rebuild),
        "a link with ten times the headroom must not be touched"
    );
    assert_eq!(sim.controller.view().cuts, 0);
}

#[test]
fn a_slow_link_is_capped_to_what_it_delivers() {
    // 4 Mbit/s carries about 29 frames of 17 KB a second.
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let first_cut = sim
        .decisions
        .iter()
        .position(|(_, d)| d.fps_cap != 0)
        .expect("a cut");
    assert!(first_cut <= 5, "the first cut came at step {first_cut}");
    for (ms, cap) in sim.caps(5_000) {
        assert!(cap <= 37, "{ms} ms: the cap climbed to {cap}");
    }
    for (ms, cap) in sim.caps(10_000) {
        assert!(cap >= 8, "{ms} ms: the cap fell to {cap}");
    }
    assert!(
        sim.worst_queue(5_000) <= 150_000.0,
        "{} bytes queued at worst",
        sim.worst_queue(5_000)
    );
    for second in 5..30 {
        let fps = sim.delivered_fps(second);
        assert!(fps >= 18.0, "second {second}: {fps} frames delivered");
    }
    let last = sim.decisions.last().unwrap().1;
    assert!(
        (2_000..=4_300).contains(&last.bitrate_kbps),
        "the target settled at {}",
        last.bitrate_kbps
    );
}

#[test]
fn a_link_that_collapses_is_handled_without_a_long_backlog() {
    let mut sim = Sim::new(config(false, false), 60.0, 20.0);
    run(&mut sim, 30, collapse);
    let worst = sim.worst_queue(0);
    assert!(worst <= 300_000.0, "{worst} bytes queued at worst");
    assert!(
        sim.worst_queue(6_000) <= 130_000.0,
        "{} bytes queued while the link stayed slow",
        sim.worst_queue(6_000)
    );
    for (ms, cap) in sim.caps(10_000).take_while(|(ms, _)| *ms < 15_000) {
        assert!((1..=24).contains(&cap), "{ms} ms: the cap is {cap}");
    }
    let last = sim.decisions.last().unwrap();
    assert_eq!(last.1.fps_cap, 0, "still capped at {} ms", last.0);
    assert_eq!(last.1.bitrate_kbps, 8000);
}

#[test]
fn a_keyframe_going_out_is_not_overuse() {
    // Half as much headroom again: the keyframe's extra 80 KB drains within
    // a step or two, below the threshold.
    let mut sim = Sim::new(config(false, false), 60.0, 12.0);
    run(&mut sim, 60, |_, _| {});
    assert_eq!(
        sim.controller.view().cuts,
        0,
        "a periodic keyframe on a link with headroom must not cause a cut"
    );
}

#[test]
fn loss_without_a_backlog_changes_nothing() {
    // Frames lost on the way break the receiver's chain; nothing piles up
    // at the sender, and the controller does not guess.
    let mut sim = Sim::new(config(false, false), 60.0, 80.0);
    run(&mut sim, 30, |ms, link| {
        if ms.is_multiple_of(500) {
            link.keyframe_requests += 1;
        }
    });
    assert_eq!(sim.controller.view().cuts, 0);
    assert!(sim.decisions.iter().all(|(_, d)| d.fps_cap == 0));
}

#[test]
fn a_static_screen_costs_no_cuts() {
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 6, |_, _| {});
    let cuts = sim.controller.view().cuts;
    let capped = |cap: u32| if cap == 0 { 1_000 } else { cap };
    let before = capped(sim.decisions.last().unwrap().1.fps_cap);
    sim.link.source_fps = 0.0;
    run(&mut sim, 6, |_, _| {});
    assert_eq!(sim.controller.view().cuts, cuts);
    let after = capped(sim.decisions.last().unwrap().1.fps_cap);
    assert!(after >= before, "the cap went from {before} to {after}");
    assert!(sim.controller.view().queue_frames.is_finite());
}

#[test]
fn probes_are_spaced_and_do_not_overshoot_far() {
    let mut sim = Sim::new(config(false, false), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let mut previous = 0;
    let mut last_raise_ms = 0;
    let mut raises = 0;
    for (ms, cap) in &sim.decisions {
        let cap = if cap.fps_cap == 0 { 1_000 } else { cap.fps_cap };
        if *ms >= 1_000 && cap > previous {
            if raises > 0 {
                assert!(
                    ms - last_raise_ms >= 400,
                    "probes {} ms apart",
                    ms - last_raise_ms
                );
            }
            raises += 1;
            last_raise_ms = *ms;
        }
        previous = cap;
    }
    assert!(raises >= 3, "the cap never climbed back: {raises} probes");
}

#[test]
fn a_padding_encoder_is_rebuilt_once_on_a_slow_link() {
    let mut sim = Sim::new(config(false, true), 60.0, 4.0);
    run(&mut sim, 30, |_, _| {});
    let rebuilds: Vec<u64> = sim
        .decisions
        .iter()
        .filter(|(_, d)| d.rebuild)
        .map(|(ms, _)| *ms)
        .collect();
    assert_eq!(rebuilds.len(), 1, "rebuilds asked at {rebuilds:?} ms");
    assert!(
        (5_000..10_000).contains(&rebuilds[0]),
        "the rebuild was asked at {} ms",
        rebuilds[0]
    );
}

#[test]
fn an_encoder_that_follows_the_bitrate_is_never_rebuilt() {
    let mut sim = Sim::new(config(true, true), 60.0, 20.0);
    run(&mut sim, 30, collapse);
    assert_eq!(sim.controller.view().rebuilds, 0);
    let last = sim.decisions.last().unwrap().1;
    assert_eq!((last.fps_cap, last.bitrate_kbps), (0, 8000));
}

#[test]
fn a_link_that_slows_gradually_is_followed_down() {
    // 40 Mbit/s falling by 2 Mbit/s a second down to 8 Mbit/s — just under
    // the stream — and staying there. The cap follows the capacity down
    // without ever letting much queue, and ends below the source rate.
    let mut sim = Sim::new(config(false, false), 60.0, 40.0);
    run(&mut sim, 30, |ms, link| {
        link.capacity_bytes_s = Link::bytes_s((40.0 - 2.0 * ms as f32 / 1_000.0).max(8.0));
    });
    assert!(
        sim.worst_queue(2_000) <= 120_000.0,
        "{} bytes queued at worst",
        sim.worst_queue(2_000)
    );
    // No cap at all is tried again and again; while it lasts the backlog
    // only creeps.
    for (ms, cap) in sim.caps(20_000) {
        assert!(cap == 0 || cap <= 54, "{ms} ms: the cap is {cap}");
    }
    // While no cap is tried on a link 4% short, a keyframe can ride on a
    // two-frame creep before the cut: under 150 KB, a fifth of a second.
    assert!(
        sim.worst_queue(15_000) <= 150_000.0,
        "{} bytes queued while 4% over the link",
        sim.worst_queue(15_000)
    );
    // One second in ten may hold a cut and its drain; over the last ten
    // the link still carries nearly the whole stream.
    let carried: f32 = (20..30).map(|second| sim.delivered_fps(second)).sum();
    assert!(
        carried >= 480.0,
        "{carried} frames carried over the last ten seconds"
    );
}

/// Task 7's release-3 observation, modelled: a 1 Mbit link carries about
/// 7.6 frames of 16 KiB a second; a 62-frame source floods it; the encoder
/// pads every frame to 16 KiB whatever target it is asked, and the rebuild
/// the controller asks for does not shrink them inside the window (as in
/// the run that failed). Once the first cuts settle, the controller's own
/// cap holds the sender under what the link carries, a queue lingers, and
/// the spell must not read the sender's rate as the link's capacity.
///
/// The law asserted here: a capacity read may never fall while the queue
/// the controller itself holds is below its own backlog line
/// (`CREEP_FRAMES`) — a lone leftover frame is the writer's plumbing, not
/// a measurement of the link. What this does not fix, on purpose: with a
/// correct read the cap still dips to the bottom rung on a link this slow,
/// because the cut's drain aim is unachievable at any rung once a few
/// frames stand — an open design question, not changed in this phase.
#[test]
fn a_cap_under_the_link_must_not_become_the_capacity_read() {
    let mut sim = Sim::new(config(false, true), 62.5, 1.0);
    sim.link.plain_bytes = 16.0 * 1024.0;
    sim.link.key_bytes = sim.link.plain_bytes;
    run(&mut sim, 30, |_, _| {});
    let mut previous = 0.0;
    for (k, view) in sim.views.iter().enumerate() {
        let lowered = view.capacity_fps < previous && view.capacity_fps > 0.0;
        previous = view.capacity_fps;
        if lowered {
            assert!(
                view.queue_frames >= CREEP_FRAMES,
                "step {} ms: the capacity read fell to {} on a queue of {} frames",
                sim.decisions[k].0,
                view.capacity_fps,
                view.queue_frames
            );
        }
    }
}

/// A cut that moves nothing must not spend the episode's first-cut guard.
///
/// The model link cannot produce this shape — its receiver never counts
/// ahead of the writer's own rate while a queue stands, so no spell inside
/// one episode can over-read the capacity — so the reports are fed by hand
/// (the controller's public API; the numbers are the same arithmetic the
/// model link walks step by step):
///
/// - steps 2–4 build a queue on a stalled receiver; the first cut lands
///   the cap at 27. Step 5 drains the queue below [`CREEP_FRAMES`]: the
///   episode is over, the cap stays.
/// - steps 6–9 build a queue again while the receiver bursts ahead of the
///   writer: the spell reads ~50 frames/s, over what the link carries.
///   That read is the point: the episode's first cut computes rung 30,
///   which is not below the cap of 27, so it lowers nothing — and it must
///   leave the first-cut guard unspent.
/// - step 10 stalls the receiver; the read falls to 40 and the second
///   cut's computed rung is 12. Held to the first-cut halving it lands at
///   13 (half of 27, rung-floored); with the guard wrongly spent it lands
///   at 12.
#[test]
fn a_cut_that_moves_nothing_does_not_spend_the_first_cut_guard() {
    let mut controller = Controller::new(config(false, false));
    // 100 ms report intervals, a 60 frame/s source, a 40 ms round trip
    // (so one frame sits on the wire for every 17 ms of rate), frames of
    // 16.7 KB.  Per step: cumulative written, received, written bytes.
    let steps = [
        (100, 6, 6, 6 * 16_700),      // baseline
        (200, 12, 7, 12 * 16_700),    // queue 3.8: the spell begins
        (300, 18, 8, 18 * 16_700),    // queue 8.8
        (400, 24, 9, 24 * 16_700),    // cut 1: the cap lands at 27
        (500, 30, 27, 30 * 16_700),   // queue 1.8: the episode is over
        (600, 36, 32, 36 * 16_700),   // queue 2.8: the receiver runs ahead
        (700, 42, 37, 42 * 16_700),   // queue 3.8: the spell reads 50/s
        (800, 48, 42, 48 * 16_700),   // queue 4.8
        (900, 54, 47, 54 * 16_700),   // cut 2: rung 30, moves nothing
        (1_000, 60, 47, 60 * 16_700), // cut 3: rung 12 against a cap of 27
    ];
    let mut decisions = Vec::new();
    let mut views = Vec::new();
    for (now_ms, written, received, bytes) in steps {
        let decision = controller.step(&Report {
            now_ns: now_ms * 1_000_000,
            written,
            written_bytes: bytes,
            received,
            keyframe_requests: 0,
            rtt_ns: 40_000_000,
            source_fps: 60,
        });
        decisions.push(decision);
        views.push(controller.view());
    }
    // The first episode: one cut, the cap at 27, then the queue drains and
    // the episode is over while the cap stays.
    assert_eq!(decisions[3].fps_cap, 27, "the first cut missed the ladder");
    assert_eq!(decisions[4].fps_cap, 27);
    assert!(
        views[4].queue_frames < CREEP_FRAMES,
        "step 5 must end the episode: the queue stands at {}",
        views[4].queue_frames
    );
    // The second episode's first cut: an over-read capacity computes rung
    // 30, not below the cap of 27 — it must lower nothing.
    assert_eq!(
        decisions[8].fps_cap, 27,
        "the first cut of the episode moved the cap"
    );
    assert_eq!(views[8].capacity_fps, 50.0, "the spell over-read");
    // The second cut: computed rung 12, held to the first-cut halving of
    // the cap the episode started from.
    let cap = decisions[9].fps_cap;
    let floor = (27.0 * 0.5) as u32;
    assert!(
        cap >= floor,
        "the second cut landed at {cap}, under the first-cut halving of 27"
    );
}
