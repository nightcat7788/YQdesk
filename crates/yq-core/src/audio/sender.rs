//! The controlled side's audio send path: capture chunks in, 20 ms linear
//! frames assembled, codec-encoded, and out as one audio datagram per frame,
//! each carrying the previous frame's payload repeated (ruling R-2C-4) so a
//! single lost datagram is reconstructed by the next.
//!
//! The app starts the path when the peer asks for audio
//! (`ControlMessage::AudioRequest`, the app task's wiring) and stops it
//! through the handle, the `enabled` watch, or the session's end — every
//! spawned task observes one of those and no task outlives the session.
//! Nothing here can end the video session: audio failure degrades to "no
//! audio". A capture that goes quiet is not an error (a loopback source
//! reports silence while nothing plays): it waits up to one [`CAPTURE_POLL`]
//! inside `next_chunk` — the trait contract — and the loop polls again at
//! once, so quiet stretches never spin and the silence→sound edge never
//! pays a doubled wait. A capture that *fails* backs off the same interval
//! and, after [`CAPTURE_FAILURE_LIMIT`] consecutive failures, gives the
//! whole sender up — the handle's `join` reports why. Silent chunks are
//! neither gathered, encoded nor sent (review focus 3: the quiet stretches
//! must not send, or the receiver's jitter buffer turns into a delay pump).
//!
//! Audio rides the session's datagram channel — unordered, never queued
//! behind a video stream — through [`ControlledSession::connection`]'s
//! `send_datagram`, exactly like the mouse-move datagram beside it. There is
//! no `StreamKind::Audio` on this branch and no path here matches on one.
//!
//! The feature gate sits at the start: a peer that did not announce
//! [`FEATURE_AUDIO`] gets no audio at all — [`run_audio_sender`] refuses
//! before any task exists (review focus 8: an older build would not know
//! what to do with the datagrams). The plan's signature carries a single
//! error type, `NoRuntime`, so the refusal returns that; the real reason is
//! on the log.
//!
//! [`CAPTURE_POLL`]: self::CAPTURE_POLL
//! [`CAPTURE_FAILURE_LIMIT`]: self::CAPTURE_FAILURE_LIMIT

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::SendDatagramError;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::audio::codec::AudioCodec;
use crate::media::send::NoRuntime;
use crate::platform::{AudioCapture, AudioChunk};
use crate::protocol::{AudioFormat, FEATURE_AUDIO, FEATURE_AUDIO_RED, encode_audio_datagram};
use crate::transport::controlled::ControlledSession;

/// The poll timeout handed to the capture: a quiet capture waits up to this
/// long inside [`AudioCapture::next_chunk`] before answering `Ok(None)`
/// (the trait contract), so quiet stretches poll at this cadence without a
/// hot loop and without a second wait stacked on the silence→sound edge; a
/// failed capture backs off this long.
const CAPTURE_POLL: Duration = Duration::from_millis(20);

/// Consecutive capture failures before the sender gives up (the video
/// sender's "30 straight failures" precedent): audio failure degrades to
/// "no audio", the handle's `join` reports the reason, the session carries
/// on without sound.
const CAPTURE_FAILURE_LIMIT: u32 = 30;

/// Chunks waiting between the capture thread and the encode/send task. The
/// capture side never blocks on it (a full channel drops the chunk — audio
/// catches up by dropping), and the receiver sees the end when the capture
/// side is gone.
const CHUNK_CHANNEL_CAP: usize = 64;

const NS_PER_MS: u64 = 1_000_000;
const NS_PER_S: u64 = 1_000_000_000;

/// The sender's counters, snapshot on the handle's `stats` watch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioSenderStats {
    /// Datagrams handed to the connection (the degraded no-copy retry that
    /// succeeded counts as one sent frame).
    pub frames_sent: u64,
    /// Datagrams sent carrying a redundant copy of the previous Opus frame
    /// (`FEATURE_AUDIO_RED` negotiated on both ends).
    pub redundant_frames_sent: u64,
    /// Chunks the source flagged silent: neither gathered, encoded nor sent.
    pub silent_chunks: u64,
    /// Datagrams the wire format or the connection refused (a payload above
    /// the wire bound, a connection too small for both payloads, a session
    /// going away).
    pub datagram_refusals: u64,
    /// Frames the codec refused to encode; the frame is dropped, the sender
    /// carries on.
    pub encode_failures: u64,
}

/// The handle [`run_audio_sender`] returns: stop the path, read its
/// counters, await its tasks.
pub struct AudioSenderHandle {
    /// Snapshot of [`AudioSenderStats`]; `borrow()` for the current numbers.
    pub stats: watch::Receiver<AudioSenderStats>,
    stop_tx: watch::Sender<bool>,
    /// The spawned units; `None` once [`AudioSenderHandle::join`] has taken
    /// them — a `Drop` impl cannot move fields out (E0509). Dropping the
    /// handle un-joined only re-signals stop, which is idempotent.
    tasks: Option<Tasks>,
}

struct Tasks {
    capture: tokio::task::JoinHandle<Result<(), String>>,
    sender: tokio::task::JoinHandle<()>,
}

impl Drop for AudioSenderHandle {
    fn drop(&mut self) {
        // Signal only: a dropped handle (a cancelled future, a panic) must
        // leave every unit stopping, but drop never blocks. `join` is what
        // awaits the tasks.
        let _ = self.stop_tx.send(true);
    }
}

impl AudioSenderHandle {
    /// Asks the sender to stop. Returns at once; the tasks wind down at
    /// their next turn and [`AudioSenderHandle::join`] awaits them.
    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// Waits for the capture thread and the send task to end and returns the
    /// final stats. `Err` names why the capture gave up (or which task
    /// panicked). Call [`AudioSenderHandle::stop`] first — or let the
    /// session end — otherwise this waits until one of those happens.
    pub async fn join(mut self) -> Result<AudioSenderStats, String> {
        let Some(tasks) = self.tasks.take() else {
            return Ok(*self.stats.borrow());
        };
        let _ = self.stop_tx.send(true);
        let capture = tasks
            .capture
            .await
            .map_err(|e| format!("the audio capture task panicked: {e}"))?;
        tasks
            .sender
            .await
            .map_err(|e| format!("the audio sender task panicked: {e}"))?;
        let stats = *self.stats.borrow();
        capture?;
        Ok(stats)
    }
}

/// Capture chunks to 20 ms linear-format frames: the pure conversion —
/// downmix above two channels, linear resample to the wire rate — plus the
/// 20 ms framing. [`run_audio_sender`] drives it; Task 11's benchmark uses
/// it directly (no session, no transport).
///
/// Chunks may arrive at any rate and channel count (a device change switches
/// both): the carry of a previous chunk is discarded when the rate changes,
/// and a chunk whose sample count is not a whole number of source frames has
/// its remainder dropped (a real capture delivers whole frames).
pub struct FrameAssembler {
    wire: AudioFormat,
    /// Interleaved frames at the chunk's own rate, downmixed to the wire's
    /// channel count; the last frame stays until the next chunk completes
    /// its interpolation neighborhood.
    carry: Vec<i16>,
    /// The next output sample's position in input frames, relative to
    /// `carry[0]`.
    pos: f64,
    /// Input frames per output sample for the carry's current rate.
    step: f64,
    /// The rate `carry` is at; a chunk at another rate discards it.
    carry_rate: u32,
    /// Wire-rate samples waiting for a full frame, with the capture time of
    /// `pending[0]` and whether that time is anchored to a chunk stamp.
    pending: Vec<i16>,
    pending_t_ns: u64,
    pending_anchored: bool,
}

impl FrameAssembler {
    pub fn new(wire_format: AudioFormat) -> Self {
        Self {
            wire: wire_format,
            carry: Vec::new(),
            pos: 0.0,
            step: 1.0,
            carry_rate: 0,
            pending: Vec::new(),
            pending_t_ns: 0,
            pending_anchored: false,
        }
    }

    /// Frame length in interleaved wire samples; a degenerate format
    /// (0 ms frames) never gathers.
    fn frame_len(&self) -> usize {
        let channels = usize::from(self.wire.channels.max(1));
        self.wire.samples_per_frame().saturating_mul(channels)
    }

    /// Pushes one chunk, returning the complete frames it completed:
    /// `(t_ns, interleaved samples)`, `t_ns` the capture time of the frame's
    /// first sample (the first contributing chunk's stamp, adjusted for what
    /// the resampler carried over).
    pub fn push(&mut self, chunk: &AudioChunk) -> Vec<(u64, Vec<i16>)> {
        let mut out = Vec::new();
        let frame_len = self.frame_len();
        // A degenerate format or chunk (0 ms frames, a 0 Hz rate) produces
        // nothing — it must not wedge the sender.
        if frame_len == 0 || chunk.sample_rate == 0 {
            return out;
        }
        // Downmix (or duplicate) to the wire's channel count first, at the
        // chunk's own rate, then resample. The carry belongs to one rate: a
        // device that switched rates discards it — the continuity it held is
        // from a device that no longer exists.
        let wire_channels = usize::from(self.wire.channels.max(1));
        if chunk.sample_rate != self.carry_rate {
            self.carry.clear();
            self.pos = 0.0;
            self.carry_rate = chunk.sample_rate;
            self.step = if self.wire.sample_rate == 0 {
                1.0
            } else {
                f64::from(chunk.sample_rate) / f64::from(self.wire.sample_rate)
            };
        }
        let carry_frames_before = self.carry.len() / wire_channels;
        let pos_start = self.pos;
        downmix_to_wire(chunk, wire_channels, &mut self.carry);
        // Resample while the next output's time is inside the arrived data's
        // span (`pos < avail`): the interpolation's right neighbor is the
        // next input frame, held (not fabricated) at the span's edge.
        let avail = self.carry.len() / wire_channels;
        let mut converted = Vec::new();
        while self.pos < avail as f64 {
            let i = self.pos as usize;
            let frac = self.pos - i as f64;
            let base = i * wire_channels;
            for c in 0..wire_channels {
                let a = i32::from(self.carry[base + c]);
                let right = if i + 1 < avail {
                    base + wire_channels + c
                } else {
                    base + c
                };
                let b = i32::from(self.carry[right]);
                let blended = a as f64 + (b - a) as f64 * frac;
                converted.push(blended.round() as i16);
            }
            self.pos += self.step;
        }
        // Consume the frames the outputs passed; keep the last one — it is
        // the next output's left neighbor once more input arrives.
        let consumed = (self.pos as usize).min(avail.saturating_sub(1));
        self.carry.drain(..consumed * wire_channels);
        self.pos -= consumed as f64;
        // Frame assembly: gather wire-rate samples, cut at frame_len, each
        // frame stamped with its first sample's capture time and advancing
        // by one frame of wire time per cut.
        if !converted.is_empty() && !self.pending_anchored {
            let rate = f64::from(chunk.sample_rate).max(1.0);
            let carried_back =
                carry_frames_before as u64 * NS_PER_S / u64::from(chunk.sample_rate).max(1);
            let pos_forward = (pos_start * NS_PER_S as f64 / rate) as u64;
            self.pending_t_ns = chunk
                .t_ns
                .saturating_sub(carried_back)
                .saturating_add(pos_forward);
            self.pending_anchored = true;
        }
        self.pending.extend_from_slice(&converted);
        let frame_ns = u64::from(self.wire.frame_ms) * NS_PER_MS;
        while self.pending.len() >= frame_len {
            let rest = self.pending.split_off(frame_len);
            let frame = std::mem::replace(&mut self.pending, rest);
            out.push((self.pending_t_ns, frame));
            self.pending_t_ns = self.pending_t_ns.saturating_add(frame_ns);
        }
        if self.pending.is_empty() {
            self.pending_anchored = false;
        }
        out
    }

    /// Drops any partial pre-silence frame so post-silence audio is never
    /// spliced onto stale PCM with an old capture timestamp.
    fn clear_pending(&mut self) {
        self.carry.clear();
        self.pos = 0.0;
        self.pending.clear();
        self.pending_anchored = false;
    }
}

/// Sequence number and R-2C-4 bookkeeping for the send loop: which `seq` the
/// next frame carries and which payload the next datagram repeats. `prev`
/// advances only on frames that actually left — the duplicate must name the
/// frame before the current one, so it is always the payload of `seq − 1`.
#[derive(Default)]
struct SendSequencer {
    next_seq: u32,
    prev: Option<Vec<u8>>,
}

impl SendSequencer {
    /// The seq and the duplicate for the next datagram.
    fn take(&mut self) -> (u32, Option<&[u8]>) {
        (self.next_seq, self.prev.as_deref())
    }

    /// Records that the frame with `payload` left as `next_seq`: seq
    /// advances, the payload becomes the next datagram's duplicate.
    fn sent(&mut self, payload: &[u8]) {
        self.prev = Some(payload.to_vec());
        self.next_seq = self.next_seq.wrapping_add(1);
    }

    /// A (re)start: the first datagram after a start carries no previous
    /// payload (R-2C-4). The sequence keeps running — the receiver orders by
    /// seq, and a restart must not send it backwards.
    fn reset(&mut self) {
        self.prev = None;
    }
}

/// Folds one chunk's samples down to the wire's channel count (at the
/// chunk's own rate) and appends the interleaved frames to `carry`:
/// fewer channels duplicate the first one up, more channels average the
/// sources assigned to each wire channel (`L = avg(c0, c2, …)` — the same
/// averaging rule the Windows capture applies to its mix formats). A
/// trailing partial source frame (a real capture never sends one) is
/// dropped.
fn downmix_to_wire(chunk: &AudioChunk, wire_channels: usize, carry: &mut Vec<i16>) {
    let samples = &chunk.samples[..];
    let src_channels = usize::from(chunk.channels.max(1));
    let whole_frames = samples.len() / src_channels;
    carry.reserve(whole_frames * wire_channels);
    for frame in 0..whole_frames {
        let base = frame * src_channels;
        for c in 0..wire_channels {
            if src_channels == 1 {
                // Mono duplicated to every wire channel.
                carry.push(samples[base]);
            } else if wire_channels >= src_channels {
                carry.push(samples[base + c.min(src_channels - 1)]);
            } else {
                // Average the source channels this wire channel folds:
                // c, c + wire_channels, c + 2·wire_channels, … within the
                // frame (i32 so a sum of loud channels cannot overflow).
                let assigned = src_channels / wire_channels;
                let mut sum: i32 = 0;
                for k in 0..assigned {
                    sum += i32::from(samples[base + c + k * wire_channels]);
                }
                carry.push((sum / assigned as i32) as i16);
            }
        }
    }
}

/// The first-time flags for the two degradations that would otherwise warn
/// on every frame (a payload above the wire bound, a connection too small
/// for both payloads). Neither can happen inside the codec's 96 kbps cap;
/// they are defences.
#[derive(Default)]
struct Warned {
    packaging: bool,
    too_large: bool,
}

/// Starts the audio send path: a capture thread polling [`AudioCapture`],
/// an encode/send task on the session's datagram channel. Must be called
/// inside a Tokio runtime; refuses a peer that did not announce
/// [`FEATURE_AUDIO`] (an older build) before any task exists. Stop with
/// [`AudioSenderHandle::stop`], await with
/// [`AudioSenderHandle::join`]; the session's end stops it on its own.
pub fn run_audio_sender<C: AudioCapture + 'static, K: AudioCodec + 'static>(
    session: Arc<ControlledSession>,
    capture: C,
    codec: K,
    enabled: watch::Receiver<bool>,
) -> Result<AudioSenderHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    if !session.peer_features().has(FEATURE_AUDIO) {
        // The plan's signature carries a single error type; the reason is on
        // the log either way, and the app answers AudioRefused for both.
        warn!("the peer did not announce FEATURE_AUDIO; not starting the audio sender");
        return Err(NoRuntime);
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let capture_stop = stop_rx.clone();
    let (stats_tx, stats_rx) = watch::channel(AudioSenderStats::default());
    let (chunk_tx, chunk_rx) = mpsc::channel(CHUNK_CHANNEL_CAP);
    let capture_task =
        tokio::task::spawn_blocking(move || capture_loop(capture, chunk_tx, capture_stop));
    let sender_task = tokio::spawn(sender_loop(
        session,
        codec,
        chunk_rx,
        enabled,
        stop_rx,
        stop_tx.clone(),
        stats_tx,
    ));
    Ok(AudioSenderHandle {
        stats: stats_rx,
        stop_tx,
        tasks: Some(Tasks {
            capture: capture_task,
            sender: sender_task,
        }),
    })
}

/// The capture thread: polls the source, hands chunks to the encode/send
/// task, never spins. A quiet answer (`Ok(None)`) already cost the capture
/// its own wait — the loop turns around at once; an `Err` backs off one
/// poll interval (an instantly-failing capture must not spin), and
/// [`CAPTURE_FAILURE_LIMIT`] consecutive failures give the audio up (`Err`
/// — the handle's `join` reports it) without touching the session.
fn capture_loop<C: AudioCapture>(
    mut capture: C,
    chunks: mpsc::Sender<AudioChunk>,
    stop: watch::Receiver<bool>,
) -> Result<(), String> {
    // Keep the blocking capture poll responsive under CPU load. Restore
    // the pool worker before it can accept unrelated work, even on error.
    #[cfg(windows)]
    let _priority = crate::thread_priority::PriorityGuard::audio();
    let mut failures = 0u32;
    while !*stop.borrow() {
        match capture.next_chunk(CAPTURE_POLL) {
            Ok(Some(chunk)) => {
                failures = 0;
                match chunks.try_send(chunk) {
                    Ok(()) => {}
                    // The encode side is behind: drop the chunk — audio
                    // catches up by dropping, it never blocks the session.
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        debug!("the audio send channel is full; dropping a chunk");
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
                }
            }
            // Nothing played (or nothing arrived within the poll): the
            // capture already waited up to the poll interval inside
            // `next_chunk` (the trait contract), so turn around at once —
            // a sleep here would double the wait on the silence→sound edge
            // (review SF-1).
            Ok(None) => {}
            Err(e) => {
                failures += 1;
                warn!(failures, error = %e, "the audio capture failed");
                if failures >= CAPTURE_FAILURE_LIMIT {
                    return Err(format!(
                        "the audio capture failed {CAPTURE_FAILURE_LIMIT} times in a row: {e}"
                    ));
                }
                std::thread::sleep(CAPTURE_POLL);
            }
        }
    }
    Ok(())
}

/// The encode/send task: turns chunks into datagrams until it is stopped,
/// the `enabled` watch goes low and stays low (the app's audio toggle), the
/// capture side is gone, or the session ends. Every exit signals the stop
/// watch so the capture thread wakes from its poll sleep.
async fn sender_loop<K: AudioCodec>(
    session: Arc<ControlledSession>,
    mut codec: K,
    mut chunks: mpsc::Receiver<AudioChunk>,
    mut enabled: watch::Receiver<bool>,
    mut stop: watch::Receiver<bool>,
    stop_tx: watch::Sender<bool>,
    stats_tx: watch::Sender<AudioSenderStats>,
) {
    let mut stats = AudioSenderStats::default();
    let mut warned = Warned::default();
    let format = codec.format();
    let mut assembler = FrameAssembler::new(format);
    let mut sequencer = SendSequencer::default();
    let mut on = *enabled.borrow();
    // The toggle's sender lives with the app's wiring; if it is ever
    // dropped, no change will ever come again and the arm retires (a
    // resolved-Err select arm would otherwise spin).
    let mut listen_enabled = true;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => {
                if *stop.borrow() {
                    break;
                }
            }
            _ = session.wait_closed() => break,
            res = enabled.changed(), if listen_enabled => {
                match res {
                    Ok(()) => {
                        on = *enabled.borrow();
                        // Any toggle is a fresh start for the wire: the
                        // first datagram after a (re)start carries no
                        // previous payload, and samples gathered across the
                        // gap belong to no honest frame.
                        assembler = FrameAssembler::new(format);
                        sequencer.reset();
                    }
                    Err(_) => listen_enabled = false,
                }
            }
            chunk = chunks.recv() => match chunk {
                Some(chunk) => {
                    if on {
                        process_chunk(&session, &mut codec, &mut assembler, &mut sequencer, chunk, &mut stats, &mut warned);
                    }
                    stats_tx.send_replace(stats);
                }
                // The capture side is gone: the path is over.
                None => break,
            },
        }
        if *stop.borrow() {
            break;
        }
    }
    stats_tx.send_replace(stats);
    // Wake the capture thread from its poll sleep, whatever ended this loop.
    let _ = stop_tx.send(true);
}

/// One chunk: silent chunks count and stop there (never gathered, encoded
/// or sent); anything else is assembled into 20 ms frames, encoded, and
/// each frame leaves as one datagram.
fn process_chunk<K: AudioCodec>(
    session: &ControlledSession,
    codec: &mut K,
    assembler: &mut FrameAssembler,
    sequencer: &mut SendSequencer,
    chunk: AudioChunk,
    stats: &mut AudioSenderStats,
    warned: &mut Warned,
) {
    if chunk.silent {
        assembler.clear_pending();
        sequencer.reset();
        stats.silent_chunks += 1;
        return;
    }
    for (t_ns, pcm) in assembler.push(&chunk) {
        let payload = match codec.encode(&pcm) {
            Ok(payload) => payload,
            Err(e) => {
                stats.encode_failures += 1;
                debug!(error = %e, "the audio codec refused a frame");
                continue;
            }
        };
        send_frame(session, sequencer, t_ns, payload, stats, warned);
    }
}

/// Builds one datagram (main payload + the previous frame's copy when the peer
/// announced [`FEATURE_AUDIO_RED`], R-2C-4) and hands it to the connection. An
/// older peer without [`FEATURE_AUDIO_RED`] receives single-frame datagrams
/// (`dup_len = 0`), keeping 100% wire compatibility. A payload the wire format
/// refuses sheds its copy and tries again; a datagram the connection refuses
/// as too large does the same. `prev` and the sequence advance only on frames
/// that actually left — the duplicate must always name `seq − 1`.
fn send_frame(
    session: &ControlledSession,
    sequencer: &mut SendSequencer,
    t_ns: u64,
    payload: Vec<u8>,
    stats: &mut AudioSenderStats,
    warned: &mut Warned,
) {
    let peer_supports_red = session.peer_features().has(FEATURE_AUDIO_RED);
    let (seq, raw_dup) = sequencer.take();
    let dup = if peer_supports_red { raw_dup } else { None };
    let mut carried_red = dup.is_some();
    let datagram = match encode_audio_datagram(seq, t_ns, &payload, dup) {
        Ok(datagram) => datagram,
        Err(e) => {
            stats.datagram_refusals += 1;
            carried_red = false;
            if !warned.packaging {
                warned.packaging = true;
                warn!(
                    error = %e,
                    "an audio payload is above the datagram bound; sending it without the previous frame's copy"
                );
            }
            match encode_audio_datagram(seq, t_ns, &payload, None) {
                Ok(datagram) => datagram,
                Err(e) => {
                    debug!(error = %e, seq, "an audio frame is undeliverable; dropping it");
                    return;
                }
            }
        }
    };
    match session.connection().send_datagram(Bytes::from(datagram)) {
        Ok(()) => {
            sequencer.sent(&payload);
            stats.frames_sent += 1;
            if carried_red {
                stats.redundant_frames_sent += 1;
            }
        }
        Err(SendDatagramError::TooLarge) => {
            // Both payloads do not fit the connection right now: shed the
            // duplicate, keep the frame (it is inside the bitrate cap).
            if !warned.too_large {
                warned.too_large = true;
                warn!(
                    seq,
                    "the connection refused a full audio datagram; sending frames without the copy"
                );
            }
            match encode_audio_datagram(seq, t_ns, &payload, None) {
                Ok(datagram) => match session.connection().send_datagram(Bytes::from(datagram)) {
                    Ok(()) => {
                        sequencer.sent(&payload);
                        stats.frames_sent += 1;
                    }
                    Err(e) => {
                        stats.datagram_refusals += 1;
                        debug!(error = %e, seq, "the connection refused the audio datagram");
                    }
                },
                Err(_) => stats.datagram_refusals += 1,
            }
        }
        Err(e) => {
            stats.datagram_refusals += 1;
            debug!(error = %e, seq, "the connection refused the audio datagram");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::watch;

    use super::*;
    use crate::audio::fakes::{FakeAudioCapture, FakeCodec};
    use crate::platform::PlatformError;
    use crate::protocol::{AUDIO_CODEC_OPUS, permission};
    use crate::testutil::connected_pair_with_permission_with_features;
    use crate::transport::controller::ControllerSession;

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };

    /// Waits until both ends have processed each other's `Features`
    /// announcement. The handshake returns before the read task has recorded
    /// the peer's flags, and a test that starts the sender right away would
    /// race it; `Features` is recorded, never broadcast, so the views are
    /// read through `peer_features` — both of them, so a zero on the
    /// controlled side is the *announced* zero (the exchange demonstrably
    /// completed elsewhere), not the not-yet-arrived one.
    async fn features_exchanged(
        controlled: &ControlledSession,
        controller: &ControllerSession,
        controlled_sees: u64,
        controller_sees: u64,
    ) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while controlled.peer_features().bits() != controlled_sees
                || controller.peer_features().bits() != controller_sees
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the feature announcements never settled");
    }

    /// Waits until the stats watch satisfies `done`, bounded so a stuck
    /// sender fails the test instead of hanging it.
    async fn wait_stats(
        stats: &watch::Receiver<AudioSenderStats>,
        done: impl Fn(&AudioSenderStats) -> bool,
    ) -> AudioSenderStats {
        let mut rx = stats.clone();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = *rx.borrow();
                if done(&snapshot) {
                    return snapshot;
                }
                rx.changed()
                    .await
                    .expect("the sender's stats channel closed");
            }
        })
        .await
        .expect("the sender never reached the expected stats within 5s")
    }

    #[tokio::test]
    async fn silent_frames_are_not_sent() {
        let (controlled, controller) = connected_pair_with_permission_with_features(
            permission::VIEW,
            FEATURE_AUDIO,
            FEATURE_AUDIO,
        )
        .await;
        features_exchanged(&controlled, &controller, FEATURE_AUDIO, FEATURE_AUDIO).await;
        let (enabled_tx, enabled_rx) = watch::channel(true);
        let _enabled = enabled_tx;
        let handle = run_audio_sender(
            Arc::clone(&controlled),
            FakeAudioCapture::new(FORMAT, 5, 0),
            FakeCodec,
            enabled_rx,
        )
        .expect("a peer that announced the flag gets a sender");
        let stats = wait_stats(&handle.stats, |s| s.silent_chunks >= 5).await;
        assert_eq!(stats.silent_chunks, 5, "every silent chunk is counted");
        assert_eq!(stats.frames_sent, 0, "a silent chunk is never sent");
        assert_eq!(stats.encode_failures, 0);
        handle.stop();
        handle.join().await.expect("a clean stop");
    }

    #[tokio::test]
    async fn the_sender_refuses_a_peer_without_the_audio_flag() {
        let (controlled, controller) =
            connected_pair_with_permission_with_features(permission::VIEW, 0, FEATURE_AUDIO).await;
        // The refusal fires on "the peer announced zero", not on "the
        // announcement has not been read yet": wait until the exchange has
        // settled — the controlled end holds the announced zero while the
        // controller holds this end's FEATURE_AUDIO (proof the exchange ran
        // to completion in both directions).
        features_exchanged(&controlled, &controller, 0, FEATURE_AUDIO).await;
        let (enabled_tx, enabled_rx) = watch::channel(true);
        let _enabled = enabled_tx;
        let outcome = run_audio_sender(
            controlled,
            FakeAudioCapture::new(FORMAT, 1, 1000),
            FakeCodec,
            enabled_rx,
        );
        assert!(
            outcome.is_err(),
            "a peer that announced no audio flag must be refused"
        );
    }

    #[tokio::test]
    async fn voiced_frames_are_encoded_and_sent_as_datagrams() {
        let (controlled, controller) = connected_pair_with_permission_with_features(
            permission::VIEW,
            FEATURE_AUDIO,
            FEATURE_AUDIO,
        )
        .await;
        features_exchanged(&controlled, &controller, FEATURE_AUDIO, FEATURE_AUDIO).await;
        let (enabled_tx, enabled_rx) = watch::channel(true);
        let _enabled = enabled_tx;
        let handle = run_audio_sender(
            Arc::clone(&controlled),
            FakeAudioCapture::new(FORMAT, 5, 1000),
            FakeCodec,
            enabled_rx,
        )
        .expect("a peer that announced the flag gets a sender");
        let stats = wait_stats(&handle.stats, |s| s.frames_sent >= 5).await;
        assert_eq!(stats.frames_sent, 5, "one datagram per 20 ms chunk");
        assert_eq!(stats.silent_chunks, 0);
        assert_eq!(stats.encode_failures, 0);
        assert_eq!(
            stats.datagram_refusals, 0,
            "loopback accepts every datagram"
        );
        handle.stop();
        let stats = handle.join().await.expect("a clean stop");
        assert_eq!(stats.frames_sent, 5, "the final stats survive the stop");
    }

    #[test]
    fn frame_assembler_resamples_and_gathers_20ms_frames() {
        let mut assembler = FrameAssembler::new(FORMAT);
        let t0 = 7_000_000_000;
        let first = AudioChunk {
            samples: Arc::new(vec![1234i16; 882]),
            sample_rate: 44_100,
            channels: 2,
            t_ns: t0,
            silent: false,
        };
        let frames = assembler.push(&first);
        assert!(
            frames.is_empty(),
            "one 10 ms chunk is not yet a 20 ms frame"
        );
        let second = AudioChunk {
            samples: Arc::new(vec![1234i16; 882]),
            sample_rate: 44_100,
            channels: 2,
            t_ns: t0 + 10_000_000,
            silent: false,
        };
        let frames = assembler.push(&second);
        assert_eq!(
            frames.len(),
            1,
            "two 10 ms chunks gather into one 20 ms frame"
        );
        assert_eq!(
            frames[0].0, t0,
            "the frame's t_ns is its first sample's capture time"
        );
        assert_eq!(
            frames[0].1.len(),
            1920,
            "a 48 kHz stereo frame is 960 samples per channel"
        );
        assert!(
            frames[0].1.iter().all(|&s| s == 1234),
            "a constant resamples to the same constant"
        );
    }

    #[test]
    fn channels_above_two_downmix_by_averaging() {
        let mut assembler = FrameAssembler::new(FORMAT);
        // Six channels: the wire's left output averages channels 0/2/4, the
        // right one channels 1/3/5 (the same averaging-pairs rule the
        // Windows capture follows).
        let mut samples = Vec::with_capacity(960 * 6);
        for _ in 0..960 {
            samples.extend_from_slice(&[100, 200, 300, 400, 500, 600]);
        }
        let chunk = AudioChunk {
            samples: Arc::new(samples),
            sample_rate: 48_000,
            channels: 6,
            t_ns: 1_000_000_000,
            silent: false,
        };
        let frames = assembler.push(&chunk);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1.len(), 1920);
        assert!(
            frames[0]
                .1
                .chunks(2)
                .all(|pair| pair[0] == 300 && pair[1] == 400),
            "L = avg(100, 300, 500), R = avg(200, 400, 600)"
        );
    }

    /// A capture for the turnaround test: two quiet polls that honor their
    /// wait inside `next_chunk` (the trait contract), then one chunk.
    struct SilenceThenSound {
        polls: std::sync::atomic::AtomicU32,
    }

    impl AudioCapture for SilenceThenSound {
        fn next_chunk(&mut self, _timeout: Duration) -> Result<Option<AudioChunk>, PlatformError> {
            let n = self
                .polls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Go quiet again after the one chunk. Filling the channel in a
            // tight loop would compete with the thread timing its delivery.
            if n != 2 {
                std::thread::sleep(Duration::from_millis(5));
                return Ok(None);
            }
            Ok(Some(AudioChunk {
                samples: Arc::new(vec![7i16; 1920]),
                sample_rate: 48_000,
                channels: 2,
                t_ns: crate::clock::monotonic_ns(),
                silent: false,
            }))
        }
    }

    /// The silence→sound edge must not pay a doubled wait: the capture
    /// itself already waits up to the poll timeout inside `next_chunk` (the
    /// trait contract), so a quiet answer turns the capture loop around at
    /// once. Two quiet polls (5 ms each) plus the post-silence chunk must
    /// land well under the ≥ 50 ms the old extra sleep stacked on them
    /// (Task 5's review, SF-1 — the plan's capture-stamping-gap budget has
    /// no second poll interval on top of it).
    #[tokio::test]
    async fn a_quiet_poll_turns_around_without_an_extra_sleep() {
        let (tx, mut rx) = mpsc::channel(4);
        let (stop_tx, stop_rx) = watch::channel(false);
        let capture = SilenceThenSound {
            polls: std::sync::atomic::AtomicU32::new(0),
        };
        let thread = std::thread::spawn(move || capture_loop(capture, tx, stop_rx));
        let started = std::time::Instant::now();
        let chunk = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("the capture thread never delivered the post-silence chunk")
            .expect("the capture thread stopped before sending a chunk");
        assert_eq!(chunk.samples.len(), 1920);
        let elapsed = started.elapsed();
        println!("audio turnaround us {}", elapsed.as_micros());
        assert!(
            elapsed < Duration::from_millis(30),
            "a quiet poll must turn around without an extra sleep; the post-silence chunk took \
             {elapsed:?} (the doubled wait costs ≥ 50 ms)"
        );
        let _ = stop_tx.send(true);
        let outcome = thread.join().expect("the capture thread panicked");
        assert!(
            outcome.is_ok(),
            "the capture loop ended with an error: {outcome:?}"
        );
    }

    #[test]
    fn the_first_datagram_after_a_start_carries_no_copy_and_the_next_repeats_it() {
        let mut sequencer = SendSequencer::default();
        let (seq0, dup0) = sequencer.take();
        assert!(
            dup0.is_none(),
            "the first datagram after a start has no previous payload"
        );
        let d0 =
            encode_audio_datagram(seq0, 1, b"aaaa", dup0).expect("the payloads fit the wire bound");
        assert_eq!(d0[0], crate::protocol::AUDIO_MARKER, "an audio datagram");
        assert_eq!(d0[14], 0, "dup_len is 0 on the first datagram");
        sequencer.sent(b"aaaa");
        let (seq1, dup1) = sequencer.take();
        assert_eq!(
            seq1,
            seq0.wrapping_add(1),
            "the seq follows the sent frames"
        );
        assert_eq!(
            dup1,
            Some(&b"aaaa"[..]),
            "the next datagram repeats the previous payload"
        );
        let d1 =
            encode_audio_datagram(seq1, 2, b"bbbb", dup1).expect("the payloads fit the wire bound");
        assert_eq!(d1[14], 4, "dup_len counts the previous payload");
        assert_eq!(
            &d1[15 + 4..15 + 8],
            b"aaaa",
            "the copy follows the main payload"
        );
        // A restart (the enabled watch toggled off and on) sheds the stale
        // copy: the first datagram after a start carries none again.
        sequencer.reset();
        let (_, dup2) = sequencer.take();
        assert!(dup2.is_none(), "a restarted sender starts without a copy");
    }

    #[tokio::test]
    async fn silent_chunk_resets_sequencer_prev_so_post_silence_frame_has_no_stale_dup() {
        let flags = FEATURE_AUDIO | FEATURE_AUDIO_RED;
        let (controlled, controller) =
            connected_pair_with_permission_with_features(permission::VIEW, flags, flags).await;
        features_exchanged(&controlled, &controller, flags, flags).await;
        let mut codec = FakeCodec;
        let mut assembler = FrameAssembler::new(FORMAT);
        let mut sequencer = SendSequencer::default();
        let mut stats = AudioSenderStats::default();
        let mut warned = Warned::default();

        // Voiced frame 0.
        process_chunk(
            &controlled,
            &mut codec,
            &mut assembler,
            &mut sequencer,
            AudioChunk {
                samples: Arc::new(vec![100i16; 1920]),
                sample_rate: 48_000,
                channels: 2,
                t_ns: 1_000_000_000,
                silent: false,
            },
            &mut stats,
            &mut warned,
        );
        // Silent chunk clears pending PCM and resets sequencer.prev.
        process_chunk(
            &controlled,
            &mut codec,
            &mut assembler,
            &mut sequencer,
            AudioChunk {
                samples: Arc::new(vec![0i16; 1920]),
                sample_rate: 48_000,
                channels: 2,
                t_ns: 1_500_000_000,
                silent: true,
            },
            &mut stats,
            &mut warned,
        );
        // Post-silence voiced frame 1.
        process_chunk(
            &controlled,
            &mut codec,
            &mut assembler,
            &mut sequencer,
            AudioChunk {
                samples: Arc::new(vec![200i16; 1920]),
                sample_rate: 48_000,
                channels: 2,
                t_ns: 2_000_000_000,
                silent: false,
            },
            &mut stats,
            &mut warned,
        );
        assert_eq!(stats.frames_sent, 2);
        assert_eq!(stats.silent_chunks, 1);

        let mut frames = Vec::new();
        for _ in 0..2 {
            let dgram = tokio::time::timeout(
                Duration::from_secs(2),
                controller.connection().read_datagram(),
            )
            .await
            .expect("timed out waiting for audio datagram")
            .expect("read_datagram failed");
            let decoded =
                crate::protocol::decode_audio_datagram(&dgram).expect("valid audio datagram");
            frames.push((decoded.seq, decoded.prev.map(|b| b.to_vec())));
        }
        frames.sort_by_key(|(seq, _)| *seq);
        assert_eq!(frames[0].0, 0);
        assert!(frames[0].1.is_none());
        assert_eq!(frames[1].0, 1);
        assert!(
            frames[1].1.is_none(),
            "first voiced datagram after silence must not repeat pre-silence payload"
        );
    }

    #[tokio::test]
    async fn sender_attaches_redundant_prev_only_when_peer_announces_audio_red() {
        // 1. Peer with FEATURE_AUDIO_RED receives redundant `prev` on frame 1.
        let red_flags = FEATURE_AUDIO | FEATURE_AUDIO_RED;
        let (controlled_red, controller_red) =
            connected_pair_with_permission_with_features(permission::VIEW, red_flags, red_flags)
                .await;
        features_exchanged(&controlled_red, &controller_red, red_flags, red_flags).await;
        let mut codec = FakeCodec;
        let mut assembler = FrameAssembler::new(FORMAT);
        let mut sequencer = SendSequencer::default();
        let mut stats = AudioSenderStats::default();
        let mut warned = Warned::default();

        for idx in 0..2u64 {
            process_chunk(
                &controlled_red,
                &mut codec,
                &mut assembler,
                &mut sequencer,
                AudioChunk {
                    samples: Arc::new(vec![(idx as i16 + 1) * 300; 1920]),
                    sample_rate: 48_000,
                    channels: 2,
                    t_ns: (idx + 1) * 20_000_000,
                    silent: false,
                },
                &mut stats,
                &mut warned,
            );
        }
        assert_eq!(stats.frames_sent, 2);
        assert_eq!(stats.redundant_frames_sent, 1);

        let mut red_dgs = Vec::new();
        for _ in 0..2 {
            let raw = tokio::time::timeout(
                Duration::from_secs(2),
                controller_red.connection().read_datagram(),
            )
            .await
            .unwrap()
            .unwrap();
            red_dgs.push(crate::protocol::decode_audio_datagram(&raw).unwrap());
        }
        red_dgs.sort_by_key(|d| d.seq);
        assert!(red_dgs[0].prev.is_none());
        assert_eq!(
            red_dgs[1].prev.as_deref(),
            Some(red_dgs[0].payload.as_slice()),
            "FEATURE_AUDIO_RED peer receives previous Opus payload attached"
        );

        // 2. Legacy peer announcing only FEATURE_AUDIO receives `dup_len = 0` (`prev == None`).
        let (controlled_old, controller_old) = connected_pair_with_permission_with_features(
            permission::VIEW,
            FEATURE_AUDIO,
            red_flags,
        )
        .await;
        features_exchanged(&controlled_old, &controller_old, FEATURE_AUDIO, red_flags).await;
        let mut assembler_old = FrameAssembler::new(FORMAT);
        let mut sequencer_old = SendSequencer::default();
        let mut stats_old = AudioSenderStats::default();
        let mut warned_old = Warned::default();
        for idx in 0..2u64 {
            process_chunk(
                &controlled_old,
                &mut codec,
                &mut assembler_old,
                &mut sequencer_old,
                AudioChunk {
                    samples: Arc::new(vec![(idx as i16 + 1) * 300; 1920]),
                    sample_rate: 48_000,
                    channels: 2,
                    t_ns: (idx + 1) * 20_000_000,
                    silent: false,
                },
                &mut stats_old,
                &mut warned_old,
            );
        }
        assert_eq!(stats_old.frames_sent, 2);
        assert_eq!(stats_old.redundant_frames_sent, 0);
        for _ in 0..2 {
            let raw = tokio::time::timeout(
                Duration::from_secs(2),
                controller_old.connection().read_datagram(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(raw[14], 0, "legacy datagram keeps dup_len == 0");
            let dg = crate::protocol::decode_audio_datagram(&raw).unwrap();
            assert!(dg.prev.is_none());
        }
    }
}
