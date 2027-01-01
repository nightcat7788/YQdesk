//! macOS controller playback. The receiver's decode worker owns VideoToolbox;
//! Flutter only acquires an already decoded, retained CVPixelBuffer.
use std::sync::{Arc, Mutex, PoisonError};

use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, run_playback_receiver};
use yq_core::platform::{CodedFrame, Decoder, PlatformError, Presenter, VideoTexture};
use yq_core::protocol::Codec;
use yq_core::transport::controller::ControllerSession;

use crate::connection_trace::{FailureReason, MediaObserver, Stage};
use crate::state::AppState;

#[cfg(target_os = "macos")]
mod native {
    use super::{AccessUnit, PlatformError};
    use std::{ffi::c_void, ptr::NonNull};

    unsafe extern "C" {
        fn yq_mac_decoder_create() -> *mut c_void;
        fn yq_mac_decoder_destroy(decoder: *mut c_void);
        fn yq_mac_decoder_decode(
            decoder: *mut c_void,
            sps: *const u8,
            sps_len: usize,
            pps: *const u8,
            pps_len: usize,
            avcc: *const u8,
            avcc_len: usize,
            width: u32,
            height: u32,
            seq: u64,
            out: *mut *mut c_void,
        ) -> i32;
        fn yq_mac_pixel_retain(pixel: *mut c_void);
        fn yq_mac_pixel_release(pixel: *mut c_void);
    }

    pub(super) struct Pixel(NonNull<c_void>);
    // Immutable CVPixelBuffers are shared by retaining their CF reference.
    unsafe impl Send for Pixel {}
    unsafe impl Sync for Pixel {}

    impl Pixel {
        pub(super) fn retain(&self) -> *mut c_void {
            unsafe { yq_mac_pixel_retain(self.0.as_ptr()) };
            self.0.as_ptr()
        }
    }
    impl Drop for Pixel {
        fn drop(&mut self) {
            unsafe { yq_mac_pixel_release(self.0.as_ptr()) }
        }
    }

    pub(super) struct Decoder(NonNull<c_void>);
    // Ownership moves once to the receiver worker. Decode is single-threaded.
    unsafe impl Send for Decoder {}
    impl Drop for Decoder {
        fn drop(&mut self) {
            unsafe { yq_mac_decoder_destroy(self.0.as_ptr()) }
        }
    }
    impl Decoder {
        pub(super) fn new() -> Result<Self, String> {
            NonNull::new(unsafe { yq_mac_decoder_create() })
                .map(Self)
                .ok_or_else(|| "无法创建 VideoToolbox 解码器".into())
        }
        pub(super) fn decode(
            &mut self,
            au: &AccessUnit,
            width: u32,
            height: u32,
            seq: u64,
        ) -> Result<Pixel, PlatformError> {
            let mut pixel = std::ptr::null_mut();
            // The native side copies compressed data before asynchronous use.
            // On success it transfers exactly one owned reference.
            let status = unsafe {
                yq_mac_decoder_decode(
                    self.0.as_ptr(),
                    au.sps.as_ptr(),
                    au.sps.len(),
                    au.pps.as_ptr(),
                    au.pps.len(),
                    au.sample.as_ptr(),
                    au.sample.len(),
                    width,
                    height,
                    seq,
                    &mut pixel,
                )
            };
            if let Some(pixel) = NonNull::new(pixel).map(Pixel)
                && status == 0
            {
                return Ok(pixel);
            }
            Err(PlatformError::Other(format!(
                "VideoToolbox 解码失败 ({status})"
            )))
        }
    }
}

// Only for exercising the real receiver and texture hand-off in non-Apple tests.
#[cfg(all(test, not(target_os = "macos")))]
mod native {
    pub(super) struct Pixel(pub(super) u64);
    pub(super) struct Decoder;
    impl Decoder {
        pub(super) fn new() -> Result<Self, String> {
            Ok(Self)
        }
        pub(super) fn decode(
            &mut self,
            _: &super::AccessUnit,
            _: u32,
            _: u32,
            seq: u64,
        ) -> Result<Pixel, super::PlatformError> {
            Ok(Pixel(seq))
        }
    }
}

#[derive(Default)]
struct AccessUnit {
    sps: Vec<u8>,
    pps: Vec<u8>,
    sample: Vec<u8>,
}

impl AccessUnit {
    // Windows and macOS send Annex B access units. Preserve every slice and
    // convert the NAL delimiters to the four-byte lengths required by AVCC.
    fn prepare(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        self.sample.clear();
        let mut start = None;
        let mut zeros = 0;
        let mut sps = None;
        let mut pps = None;
        let mut picture = false;
        let mut append = |nal: &[u8]| -> Result<(), &'static str> {
            let header = *nal.first().ok_or("empty H.264 NAL")?;
            if header & 0x80 != 0 {
                return Err("invalid H.264 NAL");
            }
            match header & 31 {
                7 | 8 => {
                    if nal.len() > u16::MAX as usize {
                        return Err("oversized parameter set");
                    }
                    let dst = if header & 31 == 7 { &mut sps } else { &mut pps };
                    *dst = Some(nal.to_vec());
                }
                kind => {
                    picture |= matches!(kind, 1 | 5);
                    self.sample
                        .extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    self.sample.extend_from_slice(nal);
                }
            }
            Ok(())
        };
        for (i, &byte) in bytes.iter().enumerate() {
            if byte == 0 {
                zeros += 1;
                continue;
            }
            if byte == 1 && zeros >= 2 {
                if let Some(pos) = start {
                    append(&bytes[pos..i - zeros])?;
                }
                start = Some(i + 1);
            } else if start.is_none() {
                return Err("missing Annex B start code");
            }
            zeros = 0;
        }
        let pos = start.ok_or("empty access unit")?;
        append(&bytes[pos..bytes.len() - zeros])?;
        if !picture {
            return Err("missing H.264 picture");
        }
        if let Some(sps) = sps {
            self.sps = sps;
        }
        if let Some(pps) = pps {
            self.pps = pps;
        }
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err("missing H.264 parameter sets");
        }
        Ok(())
    }
}

struct Frame {
    pixel: native::Pixel,
    width: u32,
    height: u32,
    seq: u64,
}

type Notify = extern "C" fn();

#[derive(Default)]
struct Surface {
    generation: u64,
    callback: Option<Notify>,
    latest: Option<(VideoTexture, u64)>,
    taken: u64,
    rendered: Option<(u64, u64)>,
}

impl Surface {
    fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.clear_frame();
    }

    fn clear_frame(&mut self) {
        self.latest = None;
        self.taken = 0;
        self.rendered = None;
    }

    fn submit(
        &mut self,
        generation: u64,
        texture: &VideoTexture,
        submitted: u64,
    ) -> Result<(), PlatformError> {
        if generation != self.generation {
            return Err(PlatformError::SessionUnavailable("旧接收器已停止".into()));
        }
        let frame = texture
            .downcast_ref::<Frame>()
            .ok_or_else(|| PlatformError::Other("无效的 Mac 纹理".into()))?;
        let (_, width, height) = self.metrics();
        if (width, height) != (frame.width, frame.height) {
            self.clear_frame();
        }
        self.latest = Some((texture.clone(), submitted));
        Ok(())
    }

    fn copy(&mut self) -> Option<&native::Pixel> {
        self.callback?;
        let (texture, submitted) = self.latest.as_ref()?;
        let frame = texture.downcast_ref::<Frame>()?;
        // FrameHeader.seq starts at zero. The UI reserves zero for "waiting".
        let receipt = frame.seq.saturating_add(1);
        if self.taken != receipt {
            self.taken = receipt;
            self.rendered = Some((*submitted, monotonic_ns()));
        }
        Some(&frame.pixel)
    }

    fn metrics(&self) -> (u64, u32, u32) {
        self.latest
            .as_ref()
            .and_then(|(texture, _)| texture.downcast_ref::<Frame>())
            .map_or((0, 0, 0), |frame| (self.taken, frame.width, frame.height))
    }
}

fn surface() -> std::sync::MutexGuard<'static, Surface> {
    static SURFACE: std::sync::LazyLock<Mutex<Surface>> = std::sync::LazyLock::new(Mutex::default);
    SURFACE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notify(callback: Option<Notify>) {
    if let Some(callback) = callback {
        callback();
    }
}

pub(crate) fn clear_active() {
    let mut slot = surface();
    slot.reset();
    let cb = slot.callback;
    drop(slot);
    notify(cb);
}

pub(crate) fn frame_metrics() -> (u64, u32, u32) {
    surface().metrics()
}

#[cfg_attr(target_os = "macos", unsafe(no_mangle))]
pub extern "C" fn yq_ffi_mac_set_frame_callback(callback: Option<Notify>) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut slot = surface();
        slot.callback = callback;
        slot.taken = 0;
        slot.rendered = None;
        let ready = slot.latest.is_some();
        drop(slot);
        if ready {
            notify(callback);
        }
    }));
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn yq_ffi_mac_copy_pixel_buffer() -> *mut std::ffi::c_void {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        surface()
            .copy()
            .map_or(std::ptr::null_mut(), native::Pixel::retain)
    }))
    .unwrap_or(std::ptr::null_mut())
}

struct MacDecoder {
    decoder: native::Decoder,
    unit: AccessUnit,
    generation: u64,
    display: u8,
    observer: Option<MediaObserver>,
}

impl MacDecoder {
    fn picture(&mut self, coded: &CodedFrame) -> Result<VideoTexture, PlatformError> {
        let h = &coded.header;
        h.validate_video_bounds()
            .map_err(|msg| PlatformError::Other(msg.into()))?;
        if h.codec != Codec::H264.as_u8()
            || h.display_id != self.display
            || h.payload_len as usize != coded.data.len()
        {
            return Err(PlatformError::Other(
                "视频帧与当前显示器或编码格式不匹配".into(),
            ));
        }
        self.unit
            .prepare(&coded.data)
            .map_err(|msg| PlatformError::Other(msg.into()))?;
        let (width, height) = (u32::from(h.width), u32::from(h.height));
        let pixel = self.decoder.decode(&self.unit, width, height, h.seq)?;
        Ok(VideoTexture::new(Frame {
            pixel,
            width,
            height,
            seq: h.seq,
        }))
    }
}

impl Decoder for MacDecoder {
    fn expected_display_id(&self) -> Option<u8> {
        Some(self.display)
    }

    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        self.picture(frame).map(Some).inspect_err(|_| {
            let mut slot = surface();
            if slot.generation == self.generation {
                slot.clear_frame();
                let cb = slot.callback;
                drop(slot);
                notify(cb);
                if let Some(observer) = self.observer.take() {
                    observer.record(Stage::Unavailable, Some(FailureReason::DecodeFailed));
                }
            }
        })
    }
}

struct MacPresenter {
    generation: u64,
    observer: Option<MediaObserver>,
}

impl Presenter for MacPresenter {
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError> {
        let mut slot = surface();
        let submitted = monotonic_ns();
        slot.submit(self.generation, texture, submitted)?;
        let cb = slot.callback;
        drop(slot);
        notify(cb);
        Ok(submitted)
    }
    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        let mut slot = surface();
        if slot.generation != self.generation {
            return None;
        }
        let rendered = slot.rendered.take()?;
        drop(slot);
        if let Some(observer) = self.observer.take() {
            observer.record(Stage::FirstFrame, None);
        }
        Some(rendered)
    }
}

pub(crate) fn build_mac_receiver(
    session: &Arc<ControllerSession>,
    state: &Arc<AppState>,
    codec: Codec,
    display: u8,
) -> Result<ReceiverHandle, String> {
    if codec != Codec::H264 {
        return Err("Mac 主控当前仅支持 H.264".into());
    }
    let decoder = native::Decoder::new()?;
    clear_active();
    let generation = surface().generation;
    run_playback_receiver(
        Arc::clone(session),
        MacDecoder {
            decoder,
            unit: AccessUnit::default(),
            generation,
            display,
            observer: Some(MediaObserver::new(state)),
        },
        MacPresenter {
            generation,
            observer: Some(MediaObserver::new(state)),
        },
        ReceiverConfig {
            expected_codec: Some(codec),
            ..ReceiverConfig::default()
        },
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDR: &[u8] = &[
        0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3, 0, 0, 1, 0x65, 4,
    ];

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn loopback_rejects_stale_display_then_presents_one_static_keyframe() {
        use std::time::Duration;
        use yq_core::protocol::{ControlMessage, FLAG_KEYFRAME, FrameHeader};
        use yq_core::testutil::connected_pair;
        extern "C" fn ready() {}
        let (remote, session) = connected_pair().await;
        let mut control = remote.subscribe_control();
        let state = Arc::new(AppState::default());
        assert!(build_mac_receiver(&session, &state, Codec::Hevc, 1).is_err());
        let receiver = build_mac_receiver(&session, &state, Codec::H264, 1).unwrap();
        let send = async |seq, display_id, data: &[u8]| {
            let h = FrameHeader {
                seq,
                capture_ns: monotonic_ns(),
                codec: Codec::H264.as_u8(),
                flags: FLAG_KEYFRAME,
                display_id,
                width: 1280,
                height: 720,
                payload_len: data.len() as u32,
            };
            let mut out = remote.open_video(&h).await.unwrap();
            out.write_payload(data).await.unwrap();
            out.finish().unwrap();
        };
        // A late key from the previous screen must not advance this receiver.
        send(999, 0, IDR).await;
        send(0, 1, &[0, 0, 1]).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let ControlMessage::KeyframeRequest { after_seq } = control.recv().await.unwrap()
                {
                    assert_eq!(after_seq, 0);
                    break;
                }
            }
        })
        .await
        .expect("failed IDR should trigger recovery without a second packet");
        assert_eq!(frame_metrics(), (0, 0, 0));
        send(1, 1, IDR).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while frame_metrics().1 == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(frame_metrics(), (0, 1280, 720));
        yq_ffi_mac_set_frame_callback(Some(ready));
        assert_eq!(surface().copy().unwrap().0, 1);
        assert_eq!(frame_metrics(), (2, 1280, 720));
        yq_ffi_mac_set_frame_callback(None);
        assert_eq!(frame_metrics(), (0, 1280, 720));
        yq_ffi_mac_set_frame_callback(Some(ready));
        assert_eq!(surface().copy().unwrap().0, 1);
        receiver.stop();
        let _ = receiver.join().await;
        yq_ffi_mac_set_frame_callback(None);
        clear_active();
        assert_eq!(frame_metrics(), (0, 0, 0));
    }

    #[test]
    fn static_red_idr_round_trips_through_the_platform_decoder() {
        use yq_core::protocol::{FLAG_KEYFRAME, FrameHeader};
        // Annex B representation of the 64x64 synthetic red sample in
        // scripts/mac_decoder_smoke.m. This uses real VideoToolbox on a Mac.
        let data = vec![
            0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x10, 0x9b, 0x01, 0x10, 0x00, 0x00, 0x03,
            0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc8, 0xf1, 0x22, 0x6a, 0, 0, 0, 1, 0x68, 0xce,
            0x0f, 0xc8, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a, 0x00, 0x02, 0x18, 0xf1,
            0xc0, 0x00, 0x40, 0xf6, 0x38, 0x00, 0x08, 0x79, 0x49, 0xc9, 0xc9, 0xd7, 0x5d, 0x75,
            0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xe0,
        ];
        let coded = CodedFrame {
            header: FrameHeader {
                seq: 0,
                capture_ns: monotonic_ns(),
                codec: Codec::H264.as_u8(),
                flags: FLAG_KEYFRAME,
                display_id: 2,
                width: 64,
                height: 64,
                payload_len: data.len() as u32,
            },
            data,
        };
        let mut decoder = MacDecoder {
            decoder: native::Decoder::new().unwrap(),
            unit: AccessUnit::default(),
            generation: 0,
            display: 2,
            observer: None,
        };
        let frame = decoder.picture(&coded).unwrap();
        drop(decoder);
        extern "C" fn ready() {}
        let mut slot = Surface {
            callback: Some(ready),
            ..Default::default()
        };
        slot.submit(0, &frame, 42).unwrap();
        drop(frame);
        assert_eq!(slot.metrics(), (0, 64, 64));
        assert!(slot.copy().is_some());
        assert_eq!(slot.metrics(), (1, 64, 64));
        assert_eq!(slot.rendered.unwrap().0, 42);
    }

    #[test]
    fn annex_b_preserves_slices_and_reuses_parameter_sets() {
        let mut au = AccessUnit::default();
        au.prepare(IDR).unwrap();
        assert_eq!(au.sps, [0x67, 1]);
        assert_eq!(au.pps, [0x68, 2]);
        assert_eq!(au.sample, [0, 0, 0, 2, 0x65, 3, 0, 0, 0, 2, 0x65, 4]);
        au.prepare(&[0, 0, 1, 0x41, 0, 0, 3, 1]).unwrap();
        assert_eq!(au.sample, [0, 0, 0, 5, 0x41, 0, 0, 3, 1]);
        assert_eq!(au.sps, [0x67, 1]);
    }

    #[test]
    fn truncated_and_parameter_only_units_never_publish_a_picture() {
        for data in [
            &[][..],
            &[1, 2],
            &[0, 0, 1],
            &[0, 0, 1, 0],
            &[0, 0, 1, 0, 0, 1, 1],
            &[0, 0, 1, 0x65, 1],
            &IDR[..11],
        ] {
            assert!(AccessUnit::default().prepare(data).is_err());
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn one_frame_late_registration_coalescing_resize_and_stale_generation() {
        extern "C" fn ready() {}
        let mut slot = Surface::default();
        let texture = |seq, width| {
            VideoTexture::new(Frame {
                pixel: native::Pixel(seq),
                width,
                height: 720,
                seq,
            })
        };
        slot.submit(0, &texture(0, 1280), 10).unwrap();
        assert_eq!(slot.metrics(), (0, 1280, 720));
        assert!(slot.copy().is_none());
        slot.callback = Some(ready);
        assert_eq!(slot.copy().unwrap().0, 0);
        assert_eq!(slot.metrics(), (1, 1280, 720));
        assert_eq!(slot.rendered.take().unwrap().0, 10);
        assert_eq!(slot.copy().unwrap().0, 0);
        assert!(slot.rendered.is_none());
        slot.submit(0, &texture(1, 1280), 11).unwrap();
        slot.submit(0, &texture(2, 1280), 12).unwrap();
        assert_eq!(slot.copy().unwrap().0, 2);
        assert_eq!(slot.rendered.take().unwrap().0, 12);
        slot.submit(0, &texture(3, 960), 13).unwrap();
        assert_eq!(slot.metrics(), (0, 960, 720));
        slot.reset();
        assert!(slot.submit(0, &texture(4, 1280), 14).is_err());
        assert!(slot.copy().is_none());
        assert_eq!(slot.metrics(), (0, 0, 0));
        slot.submit(1, &texture(0, 960), 15).unwrap();
        assert_eq!(slot.copy().unwrap().0, 0);
        assert_eq!(slot.metrics(), (1, 960, 720));
    }
}
