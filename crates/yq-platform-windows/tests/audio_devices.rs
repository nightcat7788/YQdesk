//! Real-device audio tests: they open the machine's default render
//! endpoint, play sound out of it and change its mute state, so they are
//! `#[ignore]`d and only ever run deliberately (and alone) on a machine
//! nobody is listening to. The headless audio coverage lives in
//! `src/audio_capture.rs`'s pure conversion tests and in `yq-core`'s
//! fake-capture pipeline suites.

use std::time::{Duration, Instant};

use yq_core::platform::{AudioCapture, AudioSink, SpeakerMute};
use yq_core::protocol::{AUDIO_CODEC_OPUS, AudioFormat};
use yq_platform_windows::audio_capture::LoopbackCapture;
use yq_platform_windows::audio_mute::EndpointMute;
use yq_platform_windows::audio_playback::WasapiSink;

const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
    frame_ms: 20,
    codec: AUDIO_CODEC_OPUS,
};

/// One 20 ms stereo sine frame at `hz`, full-ish amplitude without clipping.
fn sine_frame(hz: f32, phase_frames: usize) -> Vec<i16> {
    let samples = FORMAT.samples_per_frame();
    let mut out = Vec::with_capacity(samples * 2);
    for i in 0..samples {
        let t = (phase_frames * samples + i) as f32 / FORMAT.sample_rate as f32;
        let v = (2.0 * std::f32::consts::PI * hz * t).sin() * 20_000.0;
        out.push(v as i16);
        out.push(v as i16);
    }
    out
}

/// Mean square of the interleaved samples (any channel count).
fn mean_square(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples
        .iter()
        .map(|s| (*s as f64) * (*s as f64))
        .sum::<f64>()
        / samples.len() as f64
}

#[test]
#[ignore = "需要真实的默认音频设备与桌面会话；证明回环采集、设备节拍播放与端点静音真的工作"]
fn loopback_delivers_what_the_machine_plays() {
    let mut capture = LoopbackCapture::new().expect("loopback capture on the default endpoint");
    let mut sink = WasapiSink::new().expect("sink on the default endpoint");

    // Play a sine on the device beat while capturing the loopback for at
    // most 5 s; the loopback must eventually carry a non-silent chunk with
    // real energy in it (the machine is audibly playing this sine).
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut played_frames = 0;
    let mut energetic_chunks = 0;
    while Instant::now() < deadline {
        let frame = sine_frame(440.0, played_frames);
        sink.write(&frame, FORMAT)
            .expect("sink write on the device beat");
        played_frames += 1;
        if let Some(chunk) = capture
            .next_chunk(Duration::from_millis(100))
            .expect("loopback capture keeps working")
            && !chunk.silent
            && mean_square(&chunk.samples) > 100.0
        {
            energetic_chunks += 1;
        }
    }
    assert!(
        energetic_chunks > 0,
        "playing a 440 Hz sine for 5 s must show up as energetic loopback chunks"
    );
}

#[test]
#[ignore = "需要真实的默认音频设备与桌面会话；证明回环采集、设备节拍播放与端点静音真的工作"]
fn sink_plays_a_sine_to_the_default_device() {
    let mut sink = WasapiSink::new().expect("sink on the default endpoint");

    // One second of 440 Hz sine, written frame by frame on the device
    // beat: every write is a bounded blocking write, never a multi-second
    // stall.
    for frame_index in 0..50u32 {
        let frame = sine_frame(440.0, frame_index as usize);
        let started = Instant::now();
        sink.write(&frame, FORMAT)
            .expect("sink write on the device beat");
        let took = started.elapsed();
        assert!(
            took < Duration::from_millis(500),
            "one 20 ms frame write must never block 500 ms, took {took:?}"
        );
    }
    // The sink reports its real buffer depth, above zero while playing.
    // Sanity bound only: the design carries one to two 20 ms cycles of
    // depth (the write condition pins at most one cycle of queue-ahead),
    // so 100 ms means the device has not gone haywire — the 20 ms budget
    // is `latency_ns`'s consumers' business, not this test's.
    assert!(
        sink.latency_ns() <= 100_000_000,
        "the sink's reported depth must stay under the 100 ms sanity bound, got {}",
        sink.latency_ns()
    );
}

#[test]
#[ignore = "需要真实的默认音频设备与桌面会话；证明回环采集、设备节拍播放与端点静音真的工作"]
fn mute_round_trips_and_restores() {
    let mut mute = EndpointMute::new().expect("endpoint volume on the default endpoint");
    let original = mute.get_muted().expect("read the original mute state");

    mute.set_muted(true).expect("mute the endpoint");
    assert!(
        mute.get_muted().expect("read back muted"),
        "SetMute(true) must be visible"
    );
    mute.set_muted(false).expect("unmute the endpoint");
    assert!(
        !mute.get_muted().expect("read back unmuted"),
        "SetMute(false) must be visible"
    );

    // Leave the machine exactly as it was found.
    mute.set_muted(original)
        .expect("restore the original mute state");
    assert_eq!(
        mute.get_muted().expect("read back restored"),
        original,
        "the endpoint's mute state must end where it started"
    );
}
