//! GPU check for window-follow mode changes, without a display driver change
//! or a desktop capture. Run with `cargo test -p yq-platform-windows --test
//! follow_sizes -- --ignored --nocapture` on a Windows H.264 test machine.

#![cfg(windows)]

use std::sync::Arc;
use std::time::Instant;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use yq_core::clock::monotonic_ns;
use yq_core::platform::{CapturedFrame, CodedFrame, Decoder, Encoder, Presenter};
use yq_core::protocol::{Codec, DisplayInfo, FLAG_KEYFRAME, FrameHeader};
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::flutter_present::{FlutterDxgiPresenter, FlutterSurfacePool};
use yq_platform_windows::gpu::{
    adapter_name, create_bgra_texture, pick_render_gpu, readback_bytes, upload_bytes,
};
use yq_platform_windows::texture::WinTexture;

#[test]
#[ignore = "requires Windows H.264 encoding, decoding and D3D11 shared textures"]
fn first_frame_after_each_window_resize() {
    let gpu = pick_render_gpu().unwrap();
    let consumer = pick_render_gpu().unwrap();
    let pool = Arc::new(FlutterSurfacePool::new());
    println!("adapter: {}", adapter_name(&gpu.adapter));
    println!("follow,step,width,height,generation,bytes,rebuild_to_publish_ms");
    let mut last_seq = 0;
    let mut held = None;
    for (step, (width, height)) in [
        (1280, 752),
        (760, 480),
        (1410, 922),
        (1920, 1080),
        (1922, 1082),
        (3840, 2160),
        (1280, 752),
    ]
    .into_iter()
    .enumerate()
    {
        pool.clear_active();
        let (w, h) = (u32::from(width), u32::from(height));
        let source =
            create_bgra_texture(&gpu.device, w, h, Default::default(), Default::default()).unwrap();
        let stride = w as usize * 4;
        let mut pixels = vec![128u8; stride * h as usize];
        // A different luma at every corner catches a stale surface, a wrong
        // crop at a macroblock boundary, or a stale frame on returning to 1280.
        let mut levels = [32u8, 96, 160, 224];
        levels.rotate_left(step % 4);
        let corners = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
        for ((x, y), level) in corners.into_iter().zip(levels) {
            let top = y.saturating_sub(63) as usize;
            let left = x.saturating_sub(63) as usize * 4;
            for row in top..top + 64 {
                let pos = row * stride + left;
                pixels[pos..pos + 64 * 4].fill(level);
            }
        }
        upload_bytes(&gpu.context, &source, &pixels, stride).unwrap();
        let display = DisplayInfo {
            display_id: 1,
            width,
            height,
        };
        let start = Instant::now();
        let mut enc = MfEncoder::new(&gpu, Codec::H264, width, height, 8000, 600).unwrap();
        let mut dec = MfDecoder::new(&gpu, Codec::H264, width, height).unwrap();
        let mut presenter = FlutterDxgiPresenter::new(&gpu, Arc::clone(&pool), w, h).unwrap();
        presenter.enable_hd_text(w, h);
        assert_eq!(pool.frame_metrics(), (0, 0, 0));
        assert!(pool.acquire_surface().is_none());
        let capture_ns = monotonic_ns();
        let encoded = enc
            .encode(
                CapturedFrame {
                    display,
                    capture_ns,
                    texture: WinTexture::new(source).as_video_texture(),
                },
                true,
            )
            .unwrap();
        assert!(encoded.keyframe);
        assert_eq!((encoded.width, encoded.height), (width, height));
        let frame = CodedFrame {
            header: FrameHeader {
                seq: 0,
                capture_ns,
                codec: encoded.codec.as_u8(),
                flags: FLAG_KEYFRAME,
                display_id: 1,
                width: encoded.width,
                height: encoded.height,
                payload_len: encoded.data.len() as u32,
            },
            data: encoded.data,
        };
        // No second input and no end-of-stream drain: a stationary desktop
        // must be presentable on its first IDR alone.
        let decoded = dec
            .decode(&frame)
            .unwrap()
            .expect("single IDR must produce a surface");
        let submitted = presenter.present(&decoded).unwrap();
        let first_ms = start.elapsed().as_secs_f64() * 1000.0;
        let (seq, ready_w, ready_h) = pool.frame_metrics();
        assert!(seq > last_seq);
        last_seq = seq;
        assert_eq!((ready_w, ready_h), (w, h));
        let surface = pool.acquire_surface().unwrap();
        assert_eq!((surface.width, surface.height), (w, h));
        assert_eq!(surface.submitted_ns, submitted);
        assert!(submitted >= capture_ns);
        if let Some((old_id, old_ns)) = held.take() {
            assert_ne!(old_id, surface.slot_id);
            pool.release_surface(old_id, old_ns);
        }
        held = Some((surface.slot_id, surface.submitted_ns));
        // Open the app's own shared surface from a separate D3D11 device.
        // SAFETY: the pool keeps this acquired slot alive until release.
        let mut shared: Option<ID3D11Texture2D> = None;
        unsafe {
            consumer
                .device
                .OpenSharedResource(HANDLE(surface.dxgi_shared_handle), &mut shared)
                .unwrap()
        };
        let out = readback_bytes(&consumer.context, &shared.unwrap(), stride, h as usize).unwrap();
        for ((x, y), level) in corners.into_iter().zip(levels) {
            let seen = out[y as usize * stride + x as usize * 4];
            assert!(
                seen.abs_diff(level) < 24,
                "{w}x{h} corner ({x},{y}): {seen} vs {level}"
            );
        }
        println!(
            "follow,{step},{w},{h},{seq},{},{first_ms:.2}",
            frame.header.payload_len
        );
    }
    let (id, ns) = held.unwrap();
    pool.release_surface(id, ns);
    pool.clear_active();
    assert_eq!(pool.frame_metrics(), (0, 0, 0));
}
