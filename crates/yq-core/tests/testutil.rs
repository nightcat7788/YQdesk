use std::time::Duration;
use yq_core::platform::*;
use yq_core::testutil::*;

#[test]
fn fake_capture_times_out_and_counts_polls() {
    let (mut capture, control) = FakeCapture::new(1920, 1080);
    for _ in 0..3 {
        assert!(
            capture
                .next_frame(Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(control.polls(), 3);
}

#[test]
fn fake_encoder_keeps_the_marker_and_the_keyframe_flag() {
    let (_capture, control) = FakeCapture::new(1920, 1080);
    let mut encoder = FakeEncoder {
        delay: Duration::ZERO,
        frame_bytes: 100,
    };
    let out = encoder.encode(control.push_frame(), true).unwrap();
    assert!(out.keyframe);
    assert_eq!((out.width, out.height), (1920, 1080));
    assert_eq!(out.data.len(), 100);
    let mut decoder = FakeDecoder {
        delay: Duration::ZERO,
    };
    let texture = decoder
        .decode(&CodedFrame {
            header: yq_core::protocol::FrameHeader {
                seq: 0,
                capture_ns: 0,
                codec: 0,
                flags: 0,
                display_id: 0,
                width: 1920,
                height: 1080,
                payload_len: 100,
            },
            data: out.data,
        })
        .unwrap()
        .unwrap();
    assert_eq!(texture.downcast_ref::<FakeFrame>().unwrap().marker, 1);
}
