//! The `audio` scenario: the audio pipeline's M10 floor, measured entirely
//! in process. The capture, the sink and the clock are fakes; the codec is
//! real Opus; the link is a seeded loss/jitter shim over bare bytes. No
//! session, no transport, no window, no audio device: the datagram-level
//! behavior is pinned by `yq-core`'s connection-pair tests, and what is
//! measured here is the playout policy's floor.
//!
//! The chain mirrors the product's receive path (ruling R-2C-7 as
//! implemented in Task 6, plus the fix wave's SF-2): the codec sits between
//! the wire and the playout buffer, so each datagram's previous payload is
//! decoded before its main one, a sequence gap is walked with empty-payload
//! decodes before the next real decode (the codec's view stays sequential),
//! the decoded frames are offered into [`AudioPlayout`] — a gap's PLC
//! reconstructions through the backfill path, like the receiver offers them
//! — and `due()` writes the sink on the fake clock's 5 ms cadence.
//!
//! The whole run advances on a fake clock stepped 5 ms per tick, so the
//! numbers are reproducible: the same seed makes the same link decisions and
//! the same report, whatever the machine's load is. Real time does not
//! participate anywhere in the measurement.

use std::time::Duration;

use yq_core::audio::AudioFrame;
use yq_core::audio::fakes::{FakeAudioCapture, FakeAudioSink};
use yq_core::audio::playout::{AudioPlayout, PlayoutConfig, PlayoutItem};
use yq_core::audio::sender::FrameAssembler;
use yq_core::audio::{AudioCodec, opus::OpusCodec};
use yq_core::platform::{AudioCapture, AudioSink};
use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioDatagram, AudioFormat, decode_audio_datagram, encode_audio_datagram,
};
use yq_core::transport::impair::Rng;

/// The gate's latency bound: the M10 median capture-to-sink latency.
pub const LATENCY_P50_MAX_MS: f64 = 60.0;

/// The gate's lag bound: the M10 median behind-the-picture lag. Under
/// arrival holes the buffer's underflow boost is designed to hug this cap,
/// so the loss-with-jitter profile's number is reported, never tuned
/// against; its verdict belongs to the real-network formal measurement.
pub const BEHIND_P50_MAX_MS: f64 = 40.0;

/// The scenario's fixed link seed — the same seed makes the same decisions
/// (the stream scenario's default seed).
const SEED: u64 = 7;

/// Frames per second of audio: one 20 ms frame.
const FRAMES_PER_S: u64 = 50;

/// The fake clock's tick, the playout cadence the buffer's bounds assume.
const TICK_NS: u64 = 5_000_000;

/// One frame of wire time.
const FRAME_NS: u64 = 20_000_000;

/// The drain past the audio window: one full Missing window (target + late
/// grace at the final 20 ms glass-to-glass is 80 ms) plus the 150 ms
/// segment's frozen targets (165 ms play points) and slop. Its past-end
/// slots are the stream's end: the buffer Missing-fills them, which is part
/// of what `concealed_plc` counts (the bounded tail, never an unbounded
/// run — the loop stops here).
const DRAIN_NS: u64 = 300_000_000;

/// The most empty-payload (PLC) state decodes one gap may ask for — the
/// receiver's own cap, mirrored so the bench's codec sees what the
/// product's codec would see.
const GAP_PLC_CAP: u32 = 250;

const NS_PER_MS: u64 = 1_000_000;

/// The scenario's operating format: the plan's audio format.
const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
    frame_ms: 20,
    codec: AUDIO_CODEC_OPUS,
};

/// The report's label: what kind of number this is.
pub const LABEL: &str = "in-process (fake capture/sink/clock) — M10 floor";

/// The audio scenario's knobs. The defaults are the brief's: ten seconds of
/// audio over the canonical weak link (2 % loss, ±30 ms one-way jitter) at
/// the session's starting bitrate.
#[derive(Debug, Clone, Copy)]
pub struct AudioOpts {
    /// Seconds of audio to run (50 frames per second).
    pub seconds: u64,
    /// The shim's per-datagram loss fraction, in percent.
    pub loss_pct: f64,
    /// The shim's one-way jitter span, in milliseconds (uniform in
    /// `-jitter..=jitter` on a zero base delay, never below zero — the
    /// impaired link's rule).
    pub jitter_ms: u64,
    /// The encoder's constant bitrate.
    pub bitrate_bps: u32,
    /// Run [`check_audio`] after the run (the CLI prints each miss and
    /// exits 1).
    pub check: bool,
}

impl Default for AudioOpts {
    fn default() -> Self {
        Self {
            seconds: 10,
            loss_pct: 2.0,
            jitter_ms: 30,
            bitrate_bps: 64_000,
            check: false,
        }
    }
}

/// One audio scenario run's numbers.
#[derive(Debug)]
pub struct AudioReport {
    pub label: &'static str,
    /// Capture stamp → fake sink write, medians of the run. In-process
    /// floor numbers: a real chain adds the machine's own capture, encode
    /// and device latencies on top.
    pub latency_p50_ms: f64,
    pub latency_p99_ms: f64,
    pub played: u64,
    /// Frames the buffer filled from an out-of-order offer: the prev-copy
    /// reconstruction, and — indistinguishable from it — a frame that
    /// arrived after its successor on a reordering link. Reads high on a
    /// reordering link, never low: it is not a count of lost audio.
    pub concealed_dup: u64,
    /// Slots nothing filled: the buffer's `Missing` emissions. A frame whose
    /// datagram and its duplicate are both lost plays as wire-side PLC audio
    /// since the fix wave's SF-2 (its frames are inside `played`, counted in
    /// the core's `AudioStats.concealed_wire_plc`, which this report does
    /// not carry); what is left here is the truly-unfilled slot — a codec
    /// refusal, a gap past the receiver's PLC cap, sender-silence gaps — and
    /// the bounded past-end tail the drain adds after the stream's true end.
    pub concealed_plc: u64,
    pub dropped_late: u64,
    pub underflows: u64,
    /// Play point − picture presentation point (estimate), median.
    pub behind_ms_p50: f64,
    /// The structural tripwire: a frame emitted before its presentation
    /// point. Zero is the guarantee, on any glass-to-glass the script feeds.
    pub ahead_frames: u64,
}

/// Runs the audio scenario: the fake capture's sine through real Opus, the
/// seeded loss/jitter shim, and the playout buffer on a fake clock, then
/// reports the M10 floor's numbers.
pub fn run_audio(opts: AudioOpts) -> Result<AudioReport, String> {
    let frames = opts
        .seconds
        .checked_mul(FRAMES_PER_S)
        .and_then(|f| u32::try_from(f).ok())
        .filter(|f| *f > 0)
        .ok_or_else(|| "--seconds must be between 1 and 85899345".to_string())?;
    let window_ns = u64::from(frames) * FRAME_NS;

    // The wire: capture -> assembler -> Opus -> datagrams -> the shim. The
    // capture delivers its frames in one burst (the fake never sleeps); the
    // shim schedules each datagram's arrival, and the playout side advances
    // the fake clock to meet them — the burst is the capture artifact, not a
    // link behavior.
    let mut capture = FakeAudioCapture::new(FORMAT, frames, 1000);
    let mut assembler = FrameAssembler::new(FORMAT);
    let mut codec = OpusCodec::new(FORMAT, opts.bitrate_bps).map_err(|e| e.to_string())?;
    let mut rng = Rng::new(SEED);
    let mut scheduled: Vec<(u64, Vec<u8>)> = Vec::with_capacity(frames as usize);
    let mut seq = 0u32;
    let mut prev_payload: Option<Vec<u8>> = None;
    // The anchor is the first assembled frame's capture stamp. A bool, never
    // a zero sentinel: `monotonic_ns()` can read exactly 0 on its first call
    // in a fresh process (the clock origin's granularity), and a zero
    // sentinel would silently re-anchor to the next frame, shifting the
    // whole run by one frame period.
    let mut anchored = false;
    let mut t0 = 0u64;
    for _ in 0..frames {
        let chunk = capture
            .next_chunk(Duration::ZERO)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the fake capture ran short".to_string())?;
        for (t_ns, pcm) in assembler.push(&chunk) {
            if !anchored {
                anchored = true;
                t0 = t_ns;
            }
            let payload = codec.encode(&pcm).map_err(|e| e.to_string())?;
            // The shim draws loss first, then jitter — the impaired link's
            // draw order, so the same seed makes the same decisions.
            if opts.loss_pct > 0.0 && rng.next_f64() < opts.loss_pct / 100.0 {
                seq += 1;
                prev_payload = Some(payload);
                continue;
            }
            let arrival = t_ns + jitter_shift_ns(&mut rng, opts.jitter_ms);
            let bytes = encode_audio_datagram(seq, t_ns, &payload, prev_payload.as_deref())
                .map_err(|e| e.to_string())?;
            scheduled.push((arrival, bytes));
            seq += 1;
            prev_payload = Some(payload);
        }
    }
    // Delivery in release order; ties keep the send order, like the
    // impaired link's heap.
    scheduled.sort_by_key(|(arrival, _)| *arrival);

    // The playout side: the buffer, the sink, and the fake clock. The
    // capture stamps real `monotonic_ns` values, so the fake clock starts at
    // the first stamp and both sides of the buffer share one timeline (the
    // clock offset stays zero).
    let mut playout = AudioPlayout::new(PlayoutConfig::default(), FORMAT);
    let mut sink = FakeAudioSink::new(0);
    let mut ingest = Ingest::default();
    let silent_frame = vec![0i16; FORMAT.samples_per_frame() * usize::from(FORMAT.channels)];
    let mut now = t0;
    let end = t0 + window_ns + DRAIN_NS;
    let mut next = 0usize;
    let mut offers: Vec<(AudioFrame, bool)> = Vec::new();
    let mut fed_g2g = script_g2g_ns(0, window_ns);
    playout.set_video_latency_ns(fed_g2g);
    let mut last_write: Option<u64> = None;
    let mut latencies: Vec<u64> = Vec::new();

    while now < end {
        now += TICK_NS;
        while next < scheduled.len() && scheduled[next].0 <= now {
            if let Some(dg) = decode_audio_datagram(&scheduled[next].1) {
                ingest.ingest(&mut codec, &FORMAT, dg, &mut offers);
            }
            next += 1;
        }
        for (frame, plc) in offers.drain(..) {
            if plc {
                playout.offer_plc(frame, now);
            } else {
                playout.offer(frame, now);
            }
        }
        let want = script_g2g_ns(now.saturating_sub(t0), window_ns);
        if want != fed_g2g {
            playout.set_video_latency_ns(want);
            fed_g2g = want;
        }
        let mut wrote = false;
        for item in playout.due(now) {
            match item {
                PlayoutItem::Frame(frame) => {
                    // The fake sink records the write; the latency metric is
                    // the fake clock's own ledger (the sink's stamps read
                    // real time, which a fake-clock run must not measure
                    // with).
                    sink.write(&frame.pcm, FORMAT)
                        .expect("the fake sink never fails");
                    latencies.push(now.saturating_sub(frame.t_ns));
                    wrote = true;
                }
                PlayoutItem::Missing { .. } => {
                    // A slot nothing filled: one silent frame, like the
                    // receiver's playout task writes.
                    sink.write(&silent_frame, FORMAT)
                        .expect("the fake sink never fails");
                    wrote = true;
                }
            }
        }
        // The receiver's underflow rule: the sink was fed and its next frame
        // is due, and this round had nothing for it.
        if !wrote && last_write.is_some_and(|at| now >= at.saturating_add(FRAME_NS)) {
            let (samples, _) = playout.on_underflow(now);
            sink.write(&vec![0i16; samples], FORMAT)
                .expect("the fake sink never fails");
            last_write = Some(now);
        }
        if wrote {
            last_write = Some(now);
        }
    }

    if latencies.is_empty() {
        return Err("no frame reached the sink; the report would be empty".to_string());
    }
    latencies.sort_unstable();
    let p50 = latencies[latencies.len() / 2];
    let p99 = latencies[(latencies.len().saturating_sub(1)).min(latencies.len() * 99 / 100)];
    let stats = playout.stats();
    Ok(AudioReport {
        label: LABEL,
        latency_p50_ms: ms(p50),
        latency_p99_ms: ms(p99),
        played: stats.played,
        concealed_dup: stats.concealed_dup,
        concealed_plc: stats.concealed_plc,
        dropped_late: stats.dropped_late,
        underflows: stats.underflows,
        behind_ms_p50: stats.behind_ms_p50.unwrap_or(0) as f64,
        ahead_frames: stats.ahead_frames,
    })
}

/// The M10 floor's gate: the brief's three lines. The lag bound is the
/// design's cap the underflow boost hugs on arrival holes — under loss
/// alone the assertions hold (Task 6's measurement), and under loss with
/// jitter the report carries the number while the verdict stays with the
/// real-network formal measurement.
pub fn check_audio(report: &AudioReport) -> Result<(), String> {
    if report.ahead_frames != 0 {
        return Err(format!(
            "ahead_frames {} is not 0: a frame played before its picture, on {}",
            report.ahead_frames, report.label
        ));
    }
    if report.latency_p50_ms > LATENCY_P50_MAX_MS {
        return Err(format!(
            "latency_p50_ms {} is over the {} ms M10 bound ({})",
            report.latency_p50_ms, LATENCY_P50_MAX_MS, report.label
        ));
    }
    if report.behind_ms_p50 > BEHIND_P50_MAX_MS {
        return Err(format!(
            "behind_ms_p50 {} is over the {} ms M10 bound ({})",
            report.behind_ms_p50, BEHIND_P50_MAX_MS, report.label
        ));
    }
    Ok(())
}

/// Prints the report the way the CLI shows it: the numbers, and next to the
/// concealment counters what each one counts — so nobody reads
/// `concealed_dup` as lost audio — plus the floor caveat.
pub fn print_report(report: &AudioReport) {
    println!("audio — {}", report.label);
    println!(
        "  latency p50/p99: {:.1} / {:.1} ms  (capture stamp -> fake sink write)",
        report.latency_p50_ms, report.latency_p99_ms
    );
    println!(
        "  played {}  dropped_late {}  underflows {}  behind_ms_p50 {:.0}  ahead_frames {}",
        report.played,
        report.dropped_late,
        report.underflows,
        report.behind_ms_p50,
        report.ahead_frames
    );
    println!(
        "  concealed_dup {}  <- frames the buffer filled from an out-of-order offer \
         (the prev-copy reconstruction; pure datagram reordering reads here too, never low)",
        report.concealed_dup
    );
    println!(
        "  concealed_plc {}  <- slots nothing filled (the buffer's Missing emissions): a frame \
         whose datagram and its duplicate are both lost plays as wire-side PLC audio since SF-2 \
         (inside `played`, counted in the core's AudioStats.concealed_wire_plc, not reported \
         here); what is left is the truly-unfilled slot and the bounded past-end tail the drain \
         adds",
        report.concealed_plc
    );
    println!(
        "  in-process numbers are the M10 floor; end-to-end numbers are on the plan's formal \
         measurement list (docs/superpowers/plans/2026-12-22-phase2c-av.md)"
    );
}

/// The scripted glass-to-glass the run feeds `set_video_latency_ns`:
/// 20 ms, up to 60 ms, up to a short 150 ms segment past D's ceiling (no
/// frame may lead its picture there), then back to 20 ms.
///
/// The two rises are short linear ramps rather than single-step jumps: the
/// buffer freezes every frame's schedule at its offer, so an estimate that
/// jumps while frames frozen under the old value are still airborne makes
/// the estimate-fed `ahead_frames` tripwire count those frames against the
/// new value — the one direction the brief's unconditional gate cannot
/// survive. A rise spread over half a second (a rate far under one
/// glass-to-glass millisecond per wall millisecond) keeps the tripwire's
/// 15 ms margin whole, matches what the product actually feeds (the
/// receiver's glass-to-glass p50 moves continuously, never in a step), and
/// leaves every brief value a held segment. The falls are true steps: the
/// frozen targets keep buffered frames on their old, safe schedule through
/// them.
fn script_g2g_ns(elapsed_ns: u64, window_ns: u64) -> u64 {
    const MS20: u64 = 20 * NS_PER_MS;
    const MS60: u64 = 60 * NS_PER_MS;
    const MS150: u64 = 150 * NS_PER_MS;
    const RISE1_NS: u64 = 500 * NS_PER_MS;
    const RISE2_NS: u64 = 800 * NS_PER_MS;
    // Segment boundaries, as fractions of the audio window.
    let (w, at) = (window_ns, elapsed_ns);
    let b1 = w * 55 / 100;
    let b2 = w * 75 / 100;
    let plateau2_end = b2 + RISE2_NS;
    let plateau3_end = plateau2_end + 600 * NS_PER_MS;
    if at < b1 {
        MS20
    } else if at < b1 + RISE1_NS {
        // 20 -> 60 over RISE1.
        let k = (at - b1) * (MS60 - MS20) / RISE1_NS;
        MS20 + k
    } else if at < b2 {
        MS60
    } else if at < plateau2_end {
        // 60 -> 150 over RISE2.
        let k = (at - b2) * (MS150 - MS60) / RISE2_NS;
        MS60 + k
    } else if at < plateau3_end {
        // The short segment past D's ceiling: 150 > target_max_ms (120).
        MS150
    } else {
        // Step back down; the buffer drains on the frozen 165 ms targets.
        MS20
    }
}

/// The shim's one-way jitter: uniform in `-jitter..=jitter` nanoseconds on
/// a zero base delay, never below zero — the impaired link's jitter rule
/// with an empty delay term.
fn jitter_shift_ns(rng: &mut Rng, jitter_ms: u64) -> u64 {
    let span = jitter_ms.saturating_mul(NS_PER_MS);
    let shift = ((rng.next_f64() * 2.0 - 1.0) * span as f64).round() as i64;
    u64::try_from(shift.max(0)).unwrap_or(0)
}

fn ms(ns: u64) -> f64 {
    ns as f64 / NS_PER_MS as f64
}

/// The wire-to-buffer decode discipline, the receiver's own (R-2C-7, R-2C-8,
/// plus SF-2): a datagram whose sequence is not after the last processed one
/// is a stale duplicate — dropped without touching the decoder; a gap is
/// walked with empty-payload decodes (PLC) before the next real decode so
/// the codec's view stays sequential, and their frames are offered to the
/// buffer as wire-side PLC reconstructions (the receiver's SF-2 discipline,
/// mirrored so this scenario measures the policy the product runs); the
/// previous payload is decoded before the main one; the offers go out
/// main-first, then the prev reconstruction, then the PLC reconstructions
/// in descending sequence order.
#[derive(Default)]
struct Ingest {
    last_seq: Option<u32>,
}

impl Ingest {
    fn ingest(
        &mut self,
        codec: &mut OpusCodec,
        format: &AudioFormat,
        dg: AudioDatagram,
        offers: &mut Vec<(AudioFrame, bool)>,
    ) {
        let frame_ns = u64::from(format.frame_ms) * NS_PER_MS;
        if let Some(last) = self.last_seq
            && !seq_after(dg.seq, last)
        {
            return;
        }
        let expected = self.last_seq.map_or(dg.seq, |l| l.wrapping_add(1));
        let gap = if self.last_seq.is_none() {
            0
        } else {
            dg.seq.wrapping_sub(expected)
        };
        // The gap's slots the prev copy cannot cover: PLC decodes before the
        // next real decode, their output offered to the buffer as wire-side
        // PLC reconstructions (the receiver's SF-2 discipline), descending
        // after the main and prev frames so each lands below the ring's
        // newest sequence and is counted where it is filled.
        let plc = gap.saturating_sub(u32::from(dg.prev.is_some()));
        let mut plc_frames = Vec::new();
        let prev_covered = dg.seq.wrapping_sub(1);
        for slots in 1..=plc.min(GAP_PLC_CAP) {
            let seq = prev_covered.wrapping_sub(slots);
            match codec.decode(&[]) {
                Ok(pcm) => plc_frames.push(Some(AudioFrame {
                    seq,
                    t_ns: dg
                        .t_ns
                        .saturating_sub(frame_ns.saturating_mul(u64::from(slots + 1))),
                    pcm,
                })),
                Err(e) => {
                    tracing::debug!(seq, error = %e, "the codec refused a loss-concealment decode");
                    plc_frames.push(None);
                }
            }
        }
        let prev_frame = dg.prev.as_ref().and_then(|payload| {
            match codec.decode(payload) {
                Ok(pcm) => Some(AudioFrame {
                    seq: dg.seq.wrapping_sub(1),
                    t_ns: dg.t_ns.saturating_sub(frame_ns),
                    pcm,
                }),
                Err(e) => {
                    tracing::debug!(seq = dg.seq, error = %e, "the codec refused the previous frame's payload");
                    None
                }
            }
        });
        let main_frame = match codec.decode(&dg.payload) {
            Ok(pcm) => AudioFrame {
                seq: dg.seq,
                t_ns: dg.t_ns,
                pcm,
            },
            Err(e) => {
                tracing::debug!(seq = dg.seq, error = %e, "the codec refused an audio frame; dropping it");
                self.last_seq = Some(dg.seq);
                return;
            }
        };
        offers.push((main_frame, false));
        if gap >= 1
            && let Some(frame) = prev_frame
        {
            offers.push((frame, false));
        }
        for frame in plc_frames.into_iter().flatten() {
            offers.push((frame, true));
        }
        self.last_seq = Some(dg.seq);
    }
}

/// Sequence order over a wrapping u32: is `a` strictly after `b`?
fn seq_after(a: u32, b: u32) -> bool {
    a != b && (a.wrapping_sub(b) as i32) > 0
}
