//! Pure-Rust fake platform used by the sender and receiver pipeline tests.
//!
//! Compiled only under `cfg(any(test, feature = "testutil"))`; integration
//! tests reach it through the crate's own `testutil` dev-dependency.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::clock::monotonic_ns;
use crate::platform::{
    Capture, CapturedFrame, CodedFrame, Decoder, EncodedBytes, Encoder, PlatformError, Presenter,
    VideoTexture,
};
use crate::protocol::{Codec, DisplayInfo};

/// The payload carried through the whole fake pipeline; its `marker` makes it
/// possible to follow one frame from capture to presentation.
#[derive(Debug)]
pub struct FakeFrame {
    pub marker: u64,
}

type Pending = Arc<Mutex<VecDeque<CapturedFrame>>>;
type Available = Arc<Condvar>;

/// Fake [`Capture`] that hands out frames pushed by its [`FakeCaptureControl`].
pub struct FakeCapture {
    pending: Pending,
    available: Available,
    polls: Arc<AtomicU64>,
    display: DisplayInfo,
}

/// The control end of a [`FakeCapture`]; kept by the test while the pipeline
/// takes the capture side.
pub struct FakeCaptureControl {
    pending: Pending,
    available: Available,
    polls: Arc<AtomicU64>,
    next_marker: AtomicU64,
    display: DisplayInfo,
}

impl FakeCapture {
    pub fn new(width: u16, height: u16) -> (Self, FakeCaptureControl) {
        let display = DisplayInfo {
            display_id: 0,
            width,
            height,
        };
        let shared = (
            Arc::new(Mutex::new(VecDeque::new())),
            Arc::new(Condvar::new()),
        );
        let polls = Arc::new(AtomicU64::new(0));
        let capture = Self {
            pending: Arc::clone(&shared.0),
            available: Arc::clone(&shared.1),
            polls: Arc::clone(&polls),
            display: display.clone(),
        };
        let control = FakeCaptureControl {
            pending: shared.0,
            available: shared.1,
            polls,
            next_marker: AtomicU64::new(0),
            display,
        };
        (capture, control)
    }
}

impl Capture for FakeCapture {
    fn display(&self) -> DisplayInfo {
        self.display.clone()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        self.polls.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + timeout;
        let mut queue = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(frame) = queue.pop_front() {
                return Ok(Some(frame));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let (guard, _) = self
                .available
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
        }
    }
}

impl FakeCaptureControl {
    /// Push one frame with the next marker (counting up from 1) and the
    /// current monotonic timestamp.
    pub fn push_frame(&self) -> CapturedFrame {
        let marker = self.next_marker.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = CapturedFrame {
            texture: VideoTexture::new(FakeFrame { marker }),
            capture_ns: monotonic_ns(),
            display: self.display.clone(),
        };
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(frame.clone_texture());
        self.available.notify_one();
        frame
    }

    /// How many times the capture side was polled.
    pub fn polls(&self) -> u64 {
        self.polls.load(Ordering::Relaxed)
    }
}

impl CapturedFrame {
    /// The fake pipeline stores frames in the pending queue while also handing
    /// the same frame to the caller; clone the type-erased handle for that.
    fn clone_texture(&self) -> CapturedFrame {
        CapturedFrame {
            texture: VideoTexture(Arc::clone(&self.texture.0)),
            capture_ns: self.capture_ns,
            display: self.display.clone(),
        }
    }
}

/// Fake [`Encoder`]: marker as little-endian `u64` plus zero padding.
pub struct FakeEncoder {
    pub delay: Duration,
    pub frame_bytes: usize,
}

impl Encoder for FakeEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        std::thread::sleep(self.delay);
        let marker = frame
            .texture
            .downcast_ref::<FakeFrame>()
            .map_or(0, |payload| payload.marker);
        let bytes = marker.to_le_bytes();
        let mut data = vec![0u8; self.frame_bytes];
        let head = self.frame_bytes.min(bytes.len());
        data[..head].copy_from_slice(&bytes[..head]);
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data,
            encode_done_ns: monotonic_ns(),
        })
    }
}

/// Fake [`Decoder`]: rebuilds the marker from the first 8 bytes.
pub struct FakeDecoder {
    pub delay: Duration,
}

impl Decoder for FakeDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        std::thread::sleep(self.delay);
        let mut bytes = [0u8; 8];
        let head = frame.data.len().min(bytes.len());
        bytes[..head].copy_from_slice(&frame.data[..head]);
        Ok(Some(VideoTexture::new(FakeFrame {
            marker: u64::from_le_bytes(bytes),
        })))
    }
}

/// Fake [`Presenter`]: records `(submit_ns, render_done_ns)` pairs after
/// `render_delay`; `take_rendered` yields the oldest pair.
#[derive(Default)]
pub struct FakePresenter {
    pub render_delay: Duration,
    rendered: Mutex<VecDeque<(u64, u64)>>,
}

impl Presenter for FakePresenter {
    fn present(&mut self, _texture: &VideoTexture) -> Result<u64, PlatformError> {
        let submitted = monotonic_ns();
        std::thread::sleep(self.render_delay);
        let rendered = monotonic_ns();
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back((submitted, rendered));
        Ok(submitted)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }
}
