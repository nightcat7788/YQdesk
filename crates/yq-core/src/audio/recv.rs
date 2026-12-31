//! The controller side's audio receive path: datagrams in, decoded frames
//! into the playout buffer, the buffer's schedule out to the sink.
//!
//! Two tasks cooperate. The datagram task owns the connection and the codec:
//! it reads audio datagrams off the session's connection (a datagram whose
//! bytes are not an audio datagram is dropped, the same discipline as the
//! input side), keeps the sequence bookkeeping, and turns payloads into
//! decoded [`AudioFrame`]s. The codec sits between the wire and the playout
//! buffer (the buffer holds decoded frames, so a lost frame is reconstructed
//! by decoding *before* its due time): each datagram's previous payload is
//! decoded before its main payload, and a gap in the sequence numbers is
//! walked with empty-payload decodes (PLC) before the next real decode, so
//! the codec's view of the stream stays sequential whatever the wire did.
//! Those PLC decodes keep the codec's state moving; their frames now play
//! (review SF-2): each reconstruction is offered to the buffer through the
//! backfill path — after the main and prev frames, in descending sequence
//! order, so every one lands below the ring's newest sequence and counts in
//! [`AudioStats::concealed_wire_plc`] where it is filled — instead of the
//! slot playing as the buffer's silent `Missing` fill. A slot whose
//! reconstruction could not be decoded (a codec refusal) still goes to
//! `Missing`, and so does anything the wire never covered. Offers go out
//! main-frame-first, then the previous frame, then the PLC reconstructions
//! descending; the previous frame is offered only when it is a
//! reconstruction (its own datagram was lost): an offer below the ring's
//! newest sequence is exactly what a reconstruction looks like, which is
//! the order under which the buffer's concealment counts are right — a
//! normal duplicate deduplicates silently before that check, so it must not
//! be offered as if it were one.
//!
//! Loss is decided by sequence number alone (R-2C-8): a datagram without a
//! previous payload is not a loss, a time gap is not a loss, and a sender
//! restart is invisible — its first datagram carries no duplicate and `seq`
//! keeps running. Only `seq > last + 1` conceals. A datagram whose sequence
//! is not after the last processed one is a stale duplicate (its frame
//! already arrived as a main or came back as a prev copy): dropped without
//! touching the decoder. The decoder is never reset.
//!
//! The playout task owns the [`AudioPlayout`] buffer and the sink. It offers
//! what the datagram task decoded (a capacity-256 channel; a full channel
//! drops the frame — audio catches up by dropping, the read loop never waits
//! on the buffer), and on a 2 ms cadence it feeds the session clock into the
//! buffer (`set_offset_ns` every round), feeds the video latency watch into
//! it on every change — the watch's *current* value is fed once at the start
//! of the path, before the first offer, per the buffer's discipline, since
//! the "on change" notification alone does not cover the latency the link
//! already has — then drains `due()` to the sink: a `Frame` is written as
//! decoded, a `Missing` slot gets one silent frame (the codec is not on this
//! side of the buffer), and when a full frame of silence fits in a real gap,
//! `on_underflow` supplies the silent frame and the buffer's
//! underflow bookkeeping. While the `enabled` watch is low the cadence keeps
//! running so the buffer stays bounded, but nothing is written.
//!
//! The feature gate sits at the start, mirroring the sender: a peer that did
//! not announce [`FEATURE_AUDIO`] gets no audio path at all —
//! [`run_audio_receiver`] refuses before any task exists (an older build
//! would not know what to do with the datagrams). The plan's signature
//! carries a single error type, `NoRuntime`, so the refusal returns that;
//! the real reason is on the log.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::audio::AudioFrame;
use crate::audio::codec::AudioCodec;
use crate::audio::playout::{AudioPlayout, AudioStats, PlayoutConfig, PlayoutItem};
use crate::media::recv::NoRuntime;
use crate::platform::AudioSink;
use crate::protocol::{
    AudioDatagram, AudioFormat, FEATURE_AUDIO, FEATURE_AUDIO_RED, decode_audio_datagram,
};
use crate::transport::controller::ControllerSession;

/// Decoded frames waiting between the datagram task and the playout task.
/// The datagram side never blocks on it (a full channel drops the frame —
/// audio catches up by dropping), and the playout side sees the end when the
/// read side is gone.
const OFFER_CHANNEL_CAP: usize = 256;

/// The playout task's cadence, the plan's 2 ms: `due()` runs this often, so
/// a frame plays within a couple of milliseconds of its play point and the
/// buffer's bounds (which assume the cadence) hold.
const PLAY_TICK: Duration = Duration::from_millis(2);

/// The most empty-payload (PLC) state decodes one datagram may ask for.
/// Mirrors the playout buffer's own resync cap: a sequence jump past this is
/// a broken or hostile peer, not a loss to conceal — the remaining gap is
/// left to the buffer, which re-anchors instead of filling thousands of
/// slots.
const GAP_PLC_CAP: u32 = 250;

const NS_PER_MS: u64 = 1_000_000;

/// The handle [`run_audio_receiver`] returns: stop the path, read its
/// counters, await its tasks.
pub struct AudioReceiverHandle {
    /// Snapshot of [`AudioStats`]; `borrow()` for the current numbers.
    pub stats: watch::Receiver<AudioStats>,
    stop_tx: watch::Sender<bool>,
    /// The spawned units; `None` once [`AudioReceiverHandle::join`] has
    /// taken them — a `Drop` impl cannot move fields out (E0509). Dropping
    /// the handle un-joined only re-signals stop, which is idempotent.
    tasks: Option<Tasks>,
}

struct Tasks {
    reader: tokio::task::JoinHandle<()>,
    player: tokio::task::JoinHandle<()>,
}

impl Drop for AudioReceiverHandle {
    fn drop(&mut self) {
        // Signal only: a dropped handle (a cancelled future, a panic) must
        // leave every unit stopping, but drop never blocks. `join` is what
        // awaits the tasks.
        let _ = self.stop_tx.send(true);
    }
}

impl AudioReceiverHandle {
    /// Asks the receiver to stop. Returns at once; the tasks wind down at
    /// their next turn and [`AudioReceiverHandle::join`] awaits them.
    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// Waits for the datagram task and the playout task to end and returns
    /// the final stats. `Err` names a task that panicked. Call
    /// [`AudioReceiverHandle::stop`] first — or let the session end —
    /// otherwise this waits until one of those happens.
    pub async fn join(mut self) -> Result<AudioStats, String> {
        let Some(tasks) = self.tasks.take() else {
            return Ok(*self.stats.borrow());
        };
        let _ = self.stop_tx.send(true);
        tasks
            .player
            .await
            .map_err(|e| format!("the audio playout task panicked: {e}"))?;
        tasks
            .reader
            .await
            .map_err(|e| format!("the audio datagram task panicked: {e}"))?;
        Ok(*self.stats.borrow())
    }
}

/// Starts the audio receive path: a datagram task on the session's
/// connection and a playout task on the sink. Must be called inside a Tokio
/// runtime; refuses a peer that did not announce [`FEATURE_AUDIO`] (an older
/// build) before any task exists. Stop with [`AudioReceiverHandle::stop`],
/// await with [`AudioReceiverHandle::join`]; the session's end stops it on
/// its own.
///
/// `video_latency` carries the video glass-to-glass p50 in ns; while it is
/// `None` the buffer holds its startup target (60 ms), so the start of the
/// path feeds the watch's current value as soon as it holds one.
pub fn run_audio_receiver<K: AudioCodec + 'static>(
    session: Arc<ControllerSession>,
    codec: K,
    sink: Box<dyn AudioSink>,
    enabled: watch::Receiver<bool>,
    video_latency: watch::Receiver<Option<u64>>,
    now_ns: impl Fn() -> u64 + Send + Sync + 'static,
) -> Result<AudioReceiverHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    if !session.peer_features().has(FEATURE_AUDIO) {
        // The plan's signature carries a single error type; the reason is on
        // the log either way, and the app answers AudioRefused for both.
        warn!("the peer did not announce FEATURE_AUDIO; not starting the audio receiver");
        return Err(NoRuntime);
    }
    let format = codec.format();
    let mut playout = AudioPlayout::new(PlayoutConfig::default(), format);
    // The buffer's discipline: the watch's current value once before the
    // first offer, then every change (done in the playout task's loop).
    if let Some(g2g) = *video_latency.borrow() {
        playout.set_video_latency_ns(g2g);
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let (stats_tx, stats_rx) = watch::channel(AudioStats::default());
    let (offer_tx, offer_rx) = mpsc::channel(OFFER_CHANNEL_CAP);
    let channel_drops = Arc::new(AtomicU64::new(0));
    let conn = session.connection().clone();
    let allow_red = session.peer_features().has(FEATURE_AUDIO_RED);
    let reader = tokio::spawn(read_loop(
        conn,
        codec,
        format,
        allow_red,
        offer_tx,
        Arc::clone(&channel_drops),
        stop_rx.clone(),
    ));
    // A device write may block for a full audio period. Keep it off the
    // network executor and keep the sink on the same thread for its lifetime.
    let player_stop_tx = stop_tx.clone();
    let player = tokio::task::spawn_blocking(move || {
        playout_loop(
            session,
            sink,
            playout,
            format,
            offer_rx,
            enabled,
            video_latency,
            stop_rx,
            player_stop_tx,
            stats_tx,
            channel_drops,
            now_ns,
        )
    });
    Ok(AudioReceiverHandle {
        stats: stats_rx,
        stop_tx,
        tasks: Some(Tasks { reader, player }),
    })
}

/// One decoded frame on its way to the playout buffer, with the wire side's
/// knowledge of where it came from: a real decode, or a wire-side PLC
/// reconstruction of a gap slot the redundancy could not cover (SF-2 — the
/// buffer backfills it as real audio and counts it in
/// [`AudioStats::concealed_wire_plc`], instead of the slot playing as
/// silent `Missing`).
struct WireOffer {
    frame: AudioFrame,
    plc: bool,
}

/// Wire-to-buffer sequence bookkeeping and decode discipline for audio
/// datagrams: drops stale duplicates, walks gaps in chronological order with
/// empty-payload PLC decodes, decodes redundant `prev` when `gap >= 1` and
/// [`FEATURE_AUDIO_RED`] is enabled, and emits decoded frames in playout-offer
/// order (main, then `prev`, then descending PLC backfills).
pub struct AudioIngest {
    last_seq: Option<u32>,
    red_enabled: bool,
    red_recovered: u64,
}

impl Default for AudioIngest {
    fn default() -> Self {
        Self::with_redundancy(true)
    }
}

impl AudioIngest {
    /// Creates an audio datagram ingester with `FEATURE_AUDIO_RED` recovery
    /// enabled or disabled according to peer feature negotiation.
    pub fn with_redundancy(red_enabled: bool) -> Self {
        Self {
            last_seq: None,
            red_enabled,
            red_recovered: 0,
        }
    }

    /// Count of lost frames reconstructed seamlessly from redundant `prev`
    /// payloads (`FEATURE_AUDIO_RED`).
    pub fn recovered_redundant(&self) -> u64 {
        self.red_recovered
    }

    pub fn ingest_into<K: AudioCodec>(
        &mut self,
        codec: &mut K,
        format: &AudioFormat,
        dg: AudioDatagram,
        mut emit: impl FnMut(AudioFrame, bool),
    ) {
        let frame_ns = u64::from(format.frame_ms) * NS_PER_MS;
        if let Some(last) = self.last_seq
            && !seq_after(dg.seq, last)
        {
            // The stream already covered this frame (its own datagram came
            // earlier, or the frame came back as a prev copy). Decoding it
            // would push the codec's state past the frames around it: drop
            // it untouched.
            debug!(seq = dg.seq, last, "a stale audio datagram; dropping it");
            return;
        }
        let expected = self.last_seq.map_or(dg.seq, |l| l.wrapping_add(1));
        let gap = if self.last_seq.is_none() {
            0
        } else {
            dg.seq.wrapping_sub(expected)
        };
        let use_prev =
            self.red_enabled && gap >= 1 && dg.prev.as_ref().is_some_and(|p| !p.is_empty());
        let plc = gap.saturating_sub(u32::from(use_prev));
        let plc_count = plc.min(GAP_PLC_CAP);
        let first_plc_offset: u32 = if use_prev { 2 } else { 1 };
        let mut plc_frames = Vec::with_capacity(plc_count as usize);
        // Decode PLC slots in ascending chronological order so the stateful
        // codec walks forward in time across the gap.
        for offset in (first_plc_offset..first_plc_offset + plc_count).rev() {
            let seq = dg.seq.wrapping_sub(offset);
            match codec.decode(&[]) {
                Ok(pcm) => plc_frames.push(Some(AudioFrame {
                    seq,
                    t_ns: dg
                        .t_ns
                        .saturating_sub(frame_ns.saturating_mul(u64::from(offset))),
                    pcm,
                })),
                Err(e) => {
                    debug!(seq, error = %e, "the codec refused a loss-concealment decode");
                    plc_frames.push(None);
                }
            }
        }
        // Only decode `prev` when `seq - 1` was actually lost (`gap >= 1`);
        // decoding it on 0% loss feeds every frame twice into stateful Opus.
        let prev_frame = if use_prev {
            dg.prev
                .as_ref()
                .and_then(|payload| match codec.decode_redundant(payload) {
                    Ok(pcm) => {
                        self.red_recovered += 1;
                        Some(AudioFrame {
                            seq: dg.seq.wrapping_sub(1),
                            t_ns: dg.t_ns.saturating_sub(frame_ns),
                            pcm,
                        })
                    }
                    Err(e) => {
                        debug!(seq = dg.seq, error = %e, "the codec refused the previous frame's payload");
                        None
                    }
                })
        } else {
            None
        };
        let main_frame = match codec.decode(&dg.payload) {
            Ok(pcm) => AudioFrame {
                seq: dg.seq,
                t_ns: dg.t_ns,
                pcm,
            },
            Err(e) => {
                debug!(seq = dg.seq, error = %e, "the codec refused an audio frame; dropping it");
                self.last_seq = Some(dg.seq);
                return;
            }
        };
        // Offers: main first, then reconstructed prev, then PLC frames in
        // descending seq so each gap frame lands via the backfill path.
        emit(main_frame, false);
        if let Some(frame) = prev_frame {
            emit(frame, false);
        }
        for frame in plc_frames.into_iter().rev().flatten() {
            emit(frame, true);
        }
        self.last_seq = Some(dg.seq);
    }
}

/// Sequence bookkeeping and the wire-to-buffer decode for one datagram:
/// wraps [`AudioIngest`] and forwards emitted frames onto the offer channel.
struct Ingest {
    offers: mpsc::Sender<WireOffer>,
    inner: AudioIngest,
    /// Full-channel drops, folded into [`AudioStats::channel_full_drops`]
    /// by the playout task (N-1). Shared with it behind an `Arc`.
    drops: Arc<AtomicU64>,
}

impl Ingest {
    fn ingest<K: AudioCodec>(&mut self, codec: &mut K, format: &AudioFormat, dg: AudioDatagram) {
        let offers = &self.offers;
        let drops = &self.drops;
        self.inner.ingest_into(codec, format, dg, |frame, plc| {
            offer(offers, WireOffer { frame, plc }, drops);
        });
    }
}

/// Sequence order over a wrapping u32: is `a` strictly after `b`?
fn seq_after(a: u32, b: u32) -> bool {
    a != b && (a.wrapping_sub(b) as i32) > 0
}

/// Hands one decoded frame to the playout task. A full channel drops the
/// frame and counts the drop (N-1): the buffer's own deadlines catch up by
/// dropping, and the read loop never waits on the buffer side.
fn offer(offers: &mpsc::Sender<WireOffer>, offer: WireOffer, drops: &AtomicU64) {
    if offers.try_send(offer).is_err() {
        drops.fetch_add(1, Ordering::Relaxed);
        debug!("the audio offer channel is full; dropping a frame");
    }
}

/// The datagram task: reads audio datagrams off the connection until it is
/// stopped or the connection ends. Anything that is not an audio datagram
/// (the wrong marker, a lying length) is dropped — never a connection error,
/// the same discipline as the input side's datagram reader.
async fn read_loop<K: AudioCodec>(
    conn: Connection,
    mut codec: K,
    format: AudioFormat,
    allow_red: bool,
    offers: mpsc::Sender<WireOffer>,
    drops: Arc<AtomicU64>,
    mut stop: watch::Receiver<bool>,
) {
    let mut ingest = Ingest {
        offers,
        inner: AudioIngest::with_redundancy(allow_red),
        drops,
    };
    loop {
        if *stop.borrow() {
            return;
        }
        tokio::select! {
            bytes = conn.read_datagram() => match bytes {
                Ok(bytes) => {
                    if let Some(dg) = decode_audio_datagram(&bytes) {
                        ingest.ingest(&mut codec, &format, dg);
                    }
                }
                // The connection is finished: no more datagrams will come.
                Err(_) => return,
            },
            _ = stop.changed() => return,
        }
    }
}

/// The controller clock runs at 1x, but a sampled clock can publish the
/// same value across several device polls. Keep its epoch and use only
/// elapsed monotonic time between samples. A stopped clock can coast for
/// at most one PCM period. Never rewind on a delayed update.
struct PlayoutClock {
    anchor: u64,
    since: std::time::Instant,
    last: u64,
    period: Duration,
}

impl PlayoutClock {
    fn new(sample: u64, at: std::time::Instant, period: Duration) -> Self {
        Self {
            anchor: sample,
            since: at,
            last: sample,
            period,
        }
    }

    fn sample(&mut self, sample: u64, at: std::time::Instant) -> u64 {
        if sample > self.anchor {
            self.anchor = sample;
            self.since = at;
        }
        let elapsed = at.saturating_duration_since(self.since).min(self.period);
        self.last = self
            .last
            .max(self.anchor.saturating_add(elapsed.as_nanos() as u64));
        self.last
    }
}

/// The playout task: offers what the datagram task decoded, and on the 2 ms
/// cadence feeds the buffer its two inputs (the session clock, the video
/// latency watch), drains `due()` to the sink, and runs the underflow
/// bookkeeping when the sink is due for a frame and `due()` had nothing.
#[allow(clippy::too_many_arguments)]
fn playout_loop(
    session: Arc<ControllerSession>,
    mut sink: Box<dyn AudioSink>,
    mut playout: AudioPlayout,
    format: AudioFormat,
    mut offers: mpsc::Receiver<WireOffer>,
    enabled: watch::Receiver<bool>,
    video_latency: watch::Receiver<Option<u64>>,
    stop: watch::Receiver<bool>,
    stop_tx: watch::Sender<bool>,
    stats_tx: watch::Sender<AudioStats>,
    channel_drops: Arc<AtomicU64>,
    now_ns: impl Fn() -> u64,
) {
    #[cfg(windows)]
    let _priority = crate::thread_priority::PriorityGuard::audio();
    let silent_frame = vec![0i16; format.samples_per_frame() * usize::from(format.channels)];
    let mut warned_sink = false;
    let mut next_tick = std::time::Instant::now();
    let mut media_time = PlayoutClock::new(
        now_ns(),
        std::time::Instant::now(),
        Duration::from_millis(u64::from(format.frame_ms)),
    );
    let mut read_clock = || media_time.sample(now_ns(), std::time::Instant::now());
    // Closing the session ends read_loop and drops the only offer sender.
    // A blocking task must also exit on runtime shutdown, when its reader
    // is cancelled without getting a chance to send a stop signal.
    while !*stop.borrow() && !offers.is_closed() {
        let now = read_clock();
        let clock = session.clock();
        playout.set_offset_ns(clock.offset_ns, clock.rtt_ns);
        if let Some(g2g) = *video_latency.borrow() {
            playout.set_video_latency_ns(g2g);
        }
        // Drain only the queue snapshot. Continuous input cannot starve a
        // deadline, and already queued RED/PLC frames precede the gap check.
        let queued = offers.len();
        for _ in 0..queued {
            let Ok(WireOffer { frame, plc }) = offers.try_recv() else {
                break;
            };
            if plc {
                playout.offer_plc(frame, now);
            } else {
                playout.offer(frame, now);
            }
        }
        let items = playout.due(now);
        let mut changed = queued > 0 || !items.is_empty();
        let can_write = || *enabled.borrow() && !*stop.borrow() && !offers.is_closed();
        // A failed write is a device error, never a reason to send the
        // device another full silent period on this tick.
        if items.is_empty() && can_write() && playout.needs_silence(now) {
            let (samples, _) = playout.on_underflow(now);
            debug_assert_eq!(samples, silent_frame.len());
            if write(&mut sink, &silent_frame, format, &mut warned_sink) {
                playout.note_silence_write(read_clock());
            }
            changed = true;
        }
        for item in items {
            if !can_write() {
                break;
            }
            let pcm = match &item {
                PlayoutItem::Frame(frame) => frame.pcm.as_slice(),
                PlayoutItem::Missing { seq, .. } if !playout.prepare_missing(*seq, now) => continue,
                PlayoutItem::Missing { .. } => &silent_frame,
            };
            if !write(&mut sink, pcm, format, &mut warned_sink) {
                break;
            }
            playout.note_sink_write(read_clock());
        }
        if changed {
            let mut stats = playout.stats();
            stats.channel_full_drops = channel_drops.load(Ordering::Relaxed);
            stats_tx.send_replace(stats);
        }
        // Use a monotonic deadline even with a stepped media clock. If a
        // blocking write overran the tick, resume without a burst of polls.
        next_tick += PLAY_TICK;
        let after = std::time::Instant::now();
        if next_tick > after {
            std::thread::sleep(next_tick - after);
        } else {
            next_tick = after;
        }
    }
    let mut stats = playout.stats();
    stats.channel_full_drops = channel_drops.load(Ordering::Relaxed);
    stats_tx.send_replace(stats);
    let _ = stop_tx.send(true);
}

/// One sink write; a failure is logged loudly once and quietly after that —
/// audio degrades to no audio, the path carries on.
fn write(
    sink: &mut Box<dyn AudioSink>,
    samples: &[i16],
    format: AudioFormat,
    warned: &mut bool,
) -> bool {
    match sink.write(samples, format) {
        Ok(()) => true,
        Err(e) => {
            if *warned {
                debug!(error = %e, "the audio sink refused a frame");
            } else {
                *warned = true;
                warn!(error = %e, "the audio sink failed; playing silence instead");
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stepped_playout_clock_tracks_elapsed_time_only_for_one_period() {
        let start = std::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut clock = PlayoutClock::new(10 * NS_PER_MS, start, Duration::from_millis(20));
        assert_eq!(clock.sample(10 * NS_PER_MS, at(2)), 12 * NS_PER_MS);
        assert_eq!(clock.sample(10 * NS_PER_MS, at(42)), 30 * NS_PER_MS);
        assert_eq!(clock.sample(19 * NS_PER_MS, at(43)), 30 * NS_PER_MS);
        assert_eq!(clock.sample(54 * NS_PER_MS, at(44)), 54 * NS_PER_MS);
        assert_eq!(clock.sample(55 * NS_PER_MS, at(45)), 55 * NS_PER_MS);
    }
    use crate::audio::codec::AudioError;
    use crate::protocol::AUDIO_CODEC_OPUS;
    use std::sync::atomic::{AtomicU64, Ordering};

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };

    /// A codec that records every decode call in order, so the test can pin
    /// the decoder's view of the stream: the PLC walk, prev before main, and
    /// nothing on a stale datagram.
    #[derive(Default)]
    struct RecordingCodec {
        calls: Vec<Vec<u8>>,
    }

    impl AudioCodec for RecordingCodec {
        fn encode(&mut self, _pcm: &[i16]) -> Result<Vec<u8>, AudioError> {
            Ok(Vec::new())
        }

        fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, AudioError> {
            self.calls.push(payload.to_vec());
            Ok(vec![0i16; 1920])
        }

        fn format(&self) -> AudioFormat {
            FORMAT
        }
    }

    fn datagram(seq: u32, payload: &[u8], prev: Option<&[u8]>) -> AudioDatagram {
        use crate::protocol::AudioDatagram;
        AudioDatagram {
            seq,
            t_ns: u64::from(seq) * 20_000_000,
            payload: payload.to_vec(),
            prev: prev.map(|p| p.to_vec()),
        }
    }

    /// The heart of R-2C-7 and R-2C-8: datagrams 1 and 2 are lost, datagram
    /// 3 arrives carrying payload 2 as its prev. The gap's uncovered slot
    /// (seq 1) is walked with an empty-payload decode BEFORE the real
    /// decodes, the prev payload is decoded before the main one, and the
    /// offers go out main-first, then the prev reconstruction, then the
    /// wire-side PLC reconstruction of the uncovered slot in descending
    /// sequence order (SF-2: the PLC output fills the gap through the
    /// backfill path, counted where it is filled — descending, so the first
    /// PLC frame never lands on the frontier and vanishes from the count).
    /// A stale datagram afterwards touches neither the decoder nor the
    /// channel.
    #[test]
    fn a_gap_conceals_in_seq_order_and_the_decoder_stays_sequential() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut codec = RecordingCodec::default();
        let mut ingest = Ingest {
            offers: tx,
            inner: AudioIngest::default(),
            drops: Arc::new(AtomicU64::new(0)),
        };
        // The first datagram: no gap, nothing before it on this wire.
        ingest.ingest(&mut codec, &FORMAT, datagram(0, b"p0", None));
        assert_eq!(codec.calls, vec![b"p0".to_vec()], "just the main decode");
        // Two datagrams lost; this one carries the prev of seq 2.
        ingest.ingest(&mut codec, &FORMAT, datagram(3, b"p3", Some(b"p2")));
        assert_eq!(
            codec.calls,
            vec![
                b"p0".to_vec(),
                vec![],         // the gap's uncovered slot (seq 1): PLC first
                b"p2".to_vec(), // then the prev payload
                b"p3".to_vec(), // then the main payload
            ],
            "the decoder's frames stay sequential across the gap"
        );
        let offered_seq = |rx: &mut mpsc::Receiver<WireOffer>| {
            let mut seqs = Vec::new();
            while let Ok(offer) = rx.try_recv() {
                seqs.push(offer.frame.seq);
            }
            seqs
        };
        assert_eq!(
            offered_seq(&mut rx),
            vec![0u32, 3, 2, 1],
            "main, then the prev reconstruction, then the wire-side PLC reconstruction \
             of the uncovered slot, in descending sequence order"
        );
        // A stale duplicate (datagram 2 arriving late, or a transport-level
        // copy): dropped without a decode and without an offer.
        ingest.ingest(&mut codec, &FORMAT, datagram(2, b"p2", Some(b"p1")));
        assert_eq!(
            codec.calls.len(),
            4,
            "a stale datagram never reaches the decoder"
        );
        assert_eq!(offered_seq(&mut rx), Vec::<u32>::new(), "and never offers");
        // A datagram without a prev is not a loss by itself: seq 4 follows
        // 3, so there is no gap, no PLC, and only the main decode.
        ingest.ingest(&mut codec, &FORMAT, datagram(4, b"p4", None));
        assert_eq!(
            codec.calls,
            vec![
                b"p0".to_vec(),
                vec![],
                b"p2".to_vec(),
                b"p3".to_vec(),
                b"p4".to_vec(),
            ],
            "a missing duplicate is not a loss"
        );
        assert_eq!(offered_seq(&mut rx), vec![4]);
    }

    #[test]
    fn zero_loss_skips_prev_decode_and_missing_prev_conceals_in_order() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut codec = RecordingCodec::default();
        let mut ingest = Ingest {
            offers: tx,
            inner: AudioIngest::default(),
            drops: Arc::new(AtomicU64::new(0)),
        };
        ingest.ingest(&mut codec, &FORMAT, datagram(0, b"p0", None));
        ingest.ingest(&mut codec, &FORMAT, datagram(1, b"p1", Some(b"p0")));
        assert_eq!(codec.calls, vec![b"p0".to_vec(), b"p1".to_vec()]);
        ingest.ingest(&mut codec, &FORMAT, datagram(4, b"p4", None));
        assert_eq!(
            codec.calls,
            vec![
                b"p0".to_vec(),
                b"p1".to_vec(),
                vec![],
                vec![],
                b"p4".to_vec(),
            ]
        );
        let mut offered = Vec::new();
        while let Ok(o) = rx.try_recv() {
            offered.push((o.frame.seq, o.frame.t_ns));
        }
        assert_eq!(
            offered,
            vec![
                (0, 0),
                (1, 20_000_000),
                (4, 80_000_000),
                (3, 60_000_000),
                (2, 40_000_000),
            ]
        );
    }

    /// A full offer channel drops the frame and counts the drop (Task 6's
    /// review N-1): a reader comparing `frames_sent` against the played and
    /// late-dropped counts sees where the rest went, instead of an
    /// unexplained hole at a `debug!` line.
    #[test]
    fn a_full_offer_channel_counts_its_drop() {
        let (tx, mut rx) = mpsc::channel(1);
        let drops = Arc::new(AtomicU64::new(0));
        let mk = || WireOffer {
            frame: AudioFrame {
                seq: 0,
                t_ns: 0,
                pcm: vec![0; 1920],
            },
            plc: false,
        };
        offer(&tx, mk(), &drops);
        assert_eq!(drops.load(Ordering::Relaxed), 0, "the first offer fits");
        offer(&tx, mk(), &drops);
        assert_eq!(
            drops.load(Ordering::Relaxed),
            1,
            "the channel-full drop is counted"
        );
        let _ = rx.try_recv();
    }

    #[test]
    fn single_packet_drop_recovers_seamlessly_with_red_and_falls_back_to_plc_for_legacy_peer() {
        // 1. FEATURE_AUDIO_RED enabled: seq 1 is lost, seq 2 (`expected + 1`)
        // arrives with `prev = p1`. `p1` is decoded BEFORE `p2` with zero PLC!
        let mut red_codec = RecordingCodec::default();
        let mut red_ingest = AudioIngest::with_redundancy(true);
        let mut red_emitted = Vec::new();
        red_ingest.ingest_into(
            &mut red_codec,
            &FORMAT,
            datagram(0, b"p0", None),
            |f, plc| {
                red_emitted.push((f.seq, plc));
            },
        );
        // Drop seq 1; deliver seq 2 (`seq == expected + 1`) carrying `prev = p1`.
        red_ingest.ingest_into(
            &mut red_codec,
            &FORMAT,
            datagram(2, b"p2", Some(b"p1")),
            |f, plc| {
                red_emitted.push((f.seq, plc));
            },
        );
        assert_eq!(
            red_codec.calls,
            vec![b"p0".to_vec(), b"p1".to_vec(), b"p2".to_vec()],
            "redundant frame p1 decoded seamlessly ahead of p2 with zero PLC"
        );
        assert_eq!(red_ingest.recovered_redundant(), 1);
        assert_eq!(red_emitted, vec![(0, false), (2, false), (1, false)]);

        // 2. Legacy peer without FEATURE_AUDIO_RED (`red_enabled = false`):
        // single-packet drop conceals via PLC (`decode(&[])`) cleanly.
        let mut old_codec = RecordingCodec::default();
        let mut old_ingest = AudioIngest::with_redundancy(false);
        let mut old_emitted = Vec::new();
        old_ingest.ingest_into(
            &mut old_codec,
            &FORMAT,
            datagram(0, b"p0", None),
            |f, plc| {
                old_emitted.push((f.seq, plc));
            },
        );
        old_ingest.ingest_into(
            &mut old_codec,
            &FORMAT,
            datagram(2, b"p2", None),
            |f, plc| {
                old_emitted.push((f.seq, plc));
            },
        );
        assert_eq!(
            old_codec.calls,
            vec![b"p0".to_vec(), Vec::new(), b"p2".to_vec()]
        );
        assert_eq!(old_ingest.recovered_redundant(), 0);
        assert_eq!(old_emitted, vec![(0, false), (2, false), (1, true)]);
    }
}
