//! Exercise the actual Mac capture and sender lifecycle over QUIC loopback
//! without an Apple SDK. Only this standalone test binary provides fake
//! native symbols. No OS permissions, screen or input devices are accessed.
#![cfg(not(target_os = "macos"))]

#[allow(dead_code)]
#[path = "../src/mac_desktop.rs"]
mod mac_desktop;
#[allow(dead_code)]
#[path = "../src/mac_host.rs"]
mod mac_host;

use std::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    time::Duration,
};
use yq_core::{
    platform::InputInjector,
    protocol::{InputKind, permission},
    testutil::connected_pair_with_permission,
};

// All mock symbols belong to this executable. Isolate their display state
// while letting the other test targets and pure policy tests run normally.
static SESSION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static WIDTH: AtomicUsize = AtomicUsize::new(1920);
static RESIZE_ON_OPEN: AtomicUsize = AtomicUsize::new(0);
static RESIZE_ON_ENCODE: AtomicUsize = AtomicUsize::new(0);
static FAIL_SAMPLE_COPY: AtomicBool = AtomicBool::new(false);
static HOLD_AFTER_FAILURE: AtomicBool = AtomicBool::new(false);
static KEY_UPS: AtomicUsize = AtomicUsize::new(0);
static STOP_ON_READ: std::sync::Mutex<Option<fn()>> = std::sync::Mutex::new(None);
static DISPLAY: AtomicUsize = AtomicUsize::new(1);
static ENCODE_WIDTH: AtomicUsize = AtomicUsize::new(0);
static HOLD_FRAME: AtomicBool = AtomicBool::new(false);
static ALLOWED: AtomicBool = AtomicBool::new(true);
static FRAME: AtomicBool = AtomicBool::new(false);
static SCREEN: AtomicUsize = AtomicUsize::new(0);
static POOL: AtomicUsize = AtomicUsize::new(0);
static WHEELS: AtomicUsize = AtomicUsize::new(0);

type Handle = *mut c_void;
fn sentinel() -> Handle {
    ptr::dangling_mut::<u8>().cast()
}

#[unsafe(no_mangle)]
extern "C" fn yqm_supported() -> bool {
    true
}
#[unsafe(no_mangle)]
extern "C" fn yqm_screen() -> bool {
    ALLOWED.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn yqm_input() -> bool {
    true
}
#[unsafe(no_mangle)]
unsafe extern "C" fn yqm_display(w: *mut u32, h: *mut u32) -> u32 {
    // SAFETY: the host passes two writable output slots.
    unsafe {
        *w = WIDTH.load(SeqCst) as u32;
        *h = match *w {
            3840 => 2160,
            2560 => 1440,
            _ => 1080,
        };
    }
    DISPLAY.load(SeqCst) as u32
}
#[unsafe(no_mangle)]
unsafe extern "C" fn yqm_start(
    _: u32,
    _: u16,
    _: u16,
    ctx: *const c_void,
    generation: u64,
    active: unsafe extern "C" fn(*const c_void, u64) -> bool,
) -> Handle {
    // SAFETY: the context is borrowed for this synchronous call only.
    if !unsafe { active(ctx, generation) } {
        return ptr::null_mut();
    }
    SCREEN.fetch_add(1, SeqCst);
    let updated = RESIZE_ON_OPEN.swap(0, SeqCst);
    if updated != 0 {
        WIDTH.store(updated, SeqCst);
    }
    FRAME.store(true, SeqCst);
    sentinel()
}
#[unsafe(no_mangle)]
extern "C" fn yqm_stop(_: Handle) {
    SCREEN.fetch_sub(1, SeqCst);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn yqm_next(_: Handle, timeout: i32, status: *mut i32) -> Handle {
    if let Some(change) = STOP_ON_READ.lock().unwrap().take() {
        change();
        // SAFETY: the host passes one writable stream status slot.
        unsafe { *status = -1 };
        return ptr::null_mut();
    }
    if !HOLD_FRAME.load(SeqCst) && FRAME.swap(false, SeqCst) {
        return sentinel();
    }
    std::thread::sleep(Duration::from_millis(timeout as u64));
    ptr::null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn yqm_release(_: Handle) {}
#[unsafe(no_mangle)]
extern "C" fn yqm_encoder(width: u16, _: u16, _: u32) -> Handle {
    ENCODE_WIDTH.store(usize::from(width), SeqCst);
    POOL.fetch_add(1, SeqCst);
    sentinel()
}
#[unsafe(no_mangle)]
extern "C" fn yqm_destroy_encoder(_: Handle) {
    POOL.fetch_sub(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn yqm_bitrate(_: Handle, _: u32) -> bool {
    true
}

#[repr(C)]
struct Packet {
    data: *const u8,
    sps: *const u8,
    pps: *const u8,
    size: usize,
    sps_size: usize,
    pps_size: usize,
    length_size: i32,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn yqm_encode(
    _: Handle,
    _: Handle,
    _: i64,
    key: bool,
    out: *mut Packet,
) -> Handle {
    let updated = RESIZE_ON_ENCODE.swap(0, SeqCst);
    if updated != 0 {
        WIDTH.store(updated, SeqCst);
    }
    // SAFETY: one writable native packet. The parameter sets are static.
    unsafe {
        *out = Packet {
            data: ptr::null(),
            sps: b"g".as_ptr(),
            pps: b"h".as_ptr(),
            size: 5,
            sps_size: usize::from(key),
            pps_size: usize::from(key),
            length_size: 4,
        };
    }
    sentinel()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn yqm_copy_data(_: Handle, dst: *mut u8, size: usize) -> bool {
    if FAIL_SAMPLE_COPY.swap(false, SeqCst) {
        if HOLD_AFTER_FAILURE.swap(false, SeqCst) {
            HOLD_FRAME.store(true, SeqCst);
        }
        // VideoToolbox has already encoded this reference. Make the next
        // capture available only once the failed sample has been consumed.
        FRAME.store(true, SeqCst);
        return false;
    }
    if size != 5 {
        return false;
    }
    // SAFETY: the host allocated exactly the reported five-byte sample.
    unsafe { ptr::copy_nonoverlapping([0, 0, 0, 1, 0x65].as_ptr(), dst, size) }
    true
}
#[unsafe(no_mangle)]
extern "C" fn yqm_key(_: u16, down: bool, _: u64) {
    if !down {
        KEY_UPS.fetch_add(1, SeqCst);
    }
}
#[unsafe(no_mangle)]
extern "C" fn yqm_text(_: *const u16, _: usize) {}
#[unsafe(no_mangle)]
extern "C" fn yqm_mouse(action: i32, _: i32, _: u16, _: u16, _: i32, _: i32, _: u64) {
    if action == 3 {
        WHEELS.fetch_add(1, SeqCst);
    }
}

async fn released() {
    tokio::time::timeout(Duration::from_secs(2), async {
        while SCREEN.load(SeqCst) != 0 || POOL.load(SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("capture and encoder must both stop");
}

async fn fixture() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = SESSION.lock().await;
    assert_eq!(SCREEN.load(SeqCst), 0);
    assert_eq!(POOL.load(SeqCst), 0);
    WIDTH.store(1920, SeqCst);
    RESIZE_ON_OPEN.store(0, SeqCst);
    RESIZE_ON_ENCODE.store(0, SeqCst);
    FAIL_SAMPLE_COPY.store(false, SeqCst);
    HOLD_AFTER_FAILURE.store(false, SeqCst);
    KEY_UPS.store(0, SeqCst);
    *STOP_ON_READ.lock().unwrap() = None;
    ENCODE_WIDTH.store(0, SeqCst);
    DISPLAY.store(1, SeqCst);
    WHEELS.store(0, SeqCst);
    HOLD_FRAME.store(false, SeqCst);
    ALLOWED.store(true, SeqCst);
    guard
}

#[tokio::test]
async fn mac_same_aspect_resize_blocks_input_until_a_new_keyframe() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    WIDTH.store(3840, SeqCst);
    let mut desktop = mac_host::Desktop::new(remote).await;
    let wheel = InputKind::Wheel {
        dx: 0,
        dy: 120,
        x: 0,
        y: 0,
    };
    desktop.pause(false);
    for seq in 0..2 {
        if seq == 1 {
            HOLD_FRAME.store(true, SeqCst);
            WIDTH.store(2560, SeqCst);
            desktop.input.inject(&wheel).unwrap();
            assert_eq!(WHEELS.load(SeqCst), 1);
            HOLD_FRAME.store(false, SeqCst);
        }
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq);
        assert_eq!((frame.header.width, frame.header.height), (1920, 1080));
        assert!(frame.header.is_keyframe());
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq as usize + 1);
    }
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_resize_during_keyframe_encode_never_publishes_stale_pixels() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let desktop = mac_host::Desktop::new(remote).await;
    RESIZE_ON_ENCODE.store(1440, SeqCst);
    desktop.pause(false);
    let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(frame.header.seq, 0);
    assert!(frame.header.is_keyframe());
    assert_eq!(frame.header.width, 1440);
    assert_eq!(ENCODE_WIDTH.load(SeqCst), 1440);
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_lost_encoded_sample_requires_a_new_keyframe_without_a_stream_restart() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let desktop = mac_host::Desktop::new(remote).await;
    desktop.pause(false);
    for (seq, keyframe) in [(0, true), (2, true), (3, false)] {
        if seq != 0 {
            FAIL_SAMPLE_COPY.store(seq == 2, SeqCst);
            FRAME.store(true, SeqCst);
        }
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq);
        assert_eq!(frame.header.is_keyframe(), keyframe);
        assert_eq!(SCREEN.load(SeqCst), 1);
        assert_eq!(POOL.load(SeqCst), 1);
    }
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_lost_reference_releases_held_keys_and_blocks_input_until_recovery() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut desktop = mac_host::Desktop::new(remote).await;
    let wheel = InputKind::Wheel {
        dx: 0,
        dy: 120,
        x: 0,
        y: 0,
    };
    desktop.pause(false);
    for seq in [0, 2] {
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq);
        assert!(frame.header.is_keyframe());
        desktop.input.inject(&wheel).unwrap();
        if seq == 0 {
            desktop
                .input
                .inject(&InputKind::KeyDown {
                    scan: 0x1e,
                    extended: false,
                })
                .unwrap();
            HOLD_AFTER_FAILURE.store(true, SeqCst);
            FAIL_SAMPLE_COPY.store(true, SeqCst);
            FRAME.store(true, SeqCst);
            tokio::time::timeout(Duration::from_secs(2), async {
                while KEY_UPS.load(SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("broken reference must release held keys");
            desktop.input.inject(&wheel).unwrap();
            assert_eq!(WHEELS.load(SeqCst), 1);
            HOLD_FRAME.store(false, SeqCst);
        }
    }
    assert_eq!(KEY_UPS.load(SeqCst), 1);
    assert_eq!(WHEELS.load(SeqCst), 2);
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_live_resize_during_encode_replaces_the_obsolete_frame_with_a_keyframe() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let desktop = mac_host::Desktop::new(remote).await;
    desktop.pause(false);
    for (seq, width) in [(0, 1920), (1, 1440)] {
        if seq == 1 {
            // No input or pause event to tell the host about the resize.
            // It happens inside VideoToolbox after the desktop is active.
            RESIZE_ON_ENCODE.store(1440, SeqCst);
            FRAME.store(true, SeqCst);
        }
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq);
        assert_eq!(frame.header.width, width);
        assert!(frame.header.is_keyframe());
        assert_eq!(ENCODE_WIDTH.load(SeqCst), usize::from(width));
    }
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_stopped_stream_after_resize_keeps_sequence_and_gates_input() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut desktop = mac_host::Desktop::new(remote).await;
    let wheel = InputKind::Wheel {
        dx: 0,
        dy: 120,
        x: 0,
        y: 0,
    };
    desktop.pause(false);
    for (seq, width) in [(0, 1920), (1, 1440)] {
        if seq == 1 {
            HOLD_FRAME.store(true, SeqCst);
            *STOP_ON_READ.lock().unwrap() = Some(|| WIDTH.store(1440, SeqCst));
            tokio::time::timeout(Duration::from_secs(2), async {
                while ENCODE_WIDTH.load(SeqCst) != 1440 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("same-display resize must reopen the stream");
            desktop.input.inject(&wheel).unwrap();
            assert_eq!(WHEELS.load(SeqCst), 1);
            HOLD_FRAME.store(false, SeqCst);
        }
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq);
        assert_eq!(frame.header.width, width);
        assert!(frame.header.is_keyframe());
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq as usize + 1);
    }
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_stopped_stream_cannot_retry_unchanged_replaced_or_revoked_display() {
    use yq_core::protocol::{
        FEATURE_MAC_HOST, FEATURE_MAC_INPUT, FEATURE_MAC_SCREEN, FEATURE_MAC_UNAVAILABLE,
    };

    let stops: [fn(); 3] = [
        || {},
        || {
            WIDTH.store(1440, SeqCst);
            DISPLAY.store(2, SeqCst);
        },
        || {
            WIDTH.store(1440, SeqCst);
            ALLOWED.store(false, SeqCst);
        },
    ];
    for stop in stops {
        let _guard = fixture().await;
        let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
        let desktop = mac_host::Desktop::new(remote.clone()).await;
        *STOP_ON_READ.lock().unwrap() = Some(stop);
        desktop.pause(false);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let flags = controller.peer_features();
                if flags.has(FEATURE_MAC_HOST)
                    && !flags.has(FEATURE_MAC_INPUT)
                    && (flags.has(FEATURE_MAC_UNAVAILABLE) || !flags.has(FEATURE_MAC_SCREEN))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a non-resize failure must disable the desktop");
        assert_eq!(ENCODE_WIDTH.load(SeqCst), 1920);
        released().await;
        remote.close().await;
    }
}

#[tokio::test]
async fn mac_first_unpause_cannot_capture_a_replacement_main_display() {
    use yq_core::protocol::{FEATURE_MAC_HOST, FEATURE_MAC_INPUT, FEATURE_MAC_UNAVAILABLE};

    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    // Keep the controlled session alive as run_controlled_session does.
    // The desktop task queues its final update just before it returns.
    let desktop = mac_host::Desktop::new(remote.clone()).await;
    assert!(desktop.can_input);
    DISPLAY.store(2, SeqCst);
    desktop.pause(false);
    tokio::time::timeout(Duration::from_secs(2), async {
        // The control reader consumes Features into session state. These
        // announcements are never forwarded to subscribe_control().
        loop {
            let flags = controller.peer_features();
            if flags.has(FEATURE_MAC_UNAVAILABLE) {
                assert!(flags.has(FEATURE_MAC_HOST));
                assert!(!flags.has(FEATURE_MAC_INPUT));
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the controller must learn that the original screen is unavailable");
    assert_eq!(ENCODE_WIDTH.load(SeqCst), 0);
    released().await;
    remote.close().await;
}

#[tokio::test]
async fn mac_resize_during_enumeration_discards_the_first_obsolete_frame() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let desktop = mac_host::Desktop::new(remote).await;
    RESIZE_ON_OPEN.store(1440, SeqCst);
    desktop.pause(false);
    let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(frame.header.seq, 0);
    assert_eq!(frame.header.width, 1440);
    assert!(frame.header.is_keyframe());
    assert_eq!(ENCODE_WIDTH.load(SeqCst), 1440);
    desktop.pause(true);
    released().await;
}

#[tokio::test]
async fn mac_pause_frees_both_resources_and_resume_cannot_replay_stale_input() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut desktop = mac_host::Desktop::new(remote).await;
    let wheel = InputKind::Wheel {
        dx: 0,
        dy: 120,
        x: 0,
        y: 0,
    };
    assert!(desktop.can_input);
    assert_eq!(POOL.load(SeqCst), 0);
    for seq in 0..3 {
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq);
        desktop.pause(false);
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq as u64);
        assert!(frame.header.is_keyframe());
        assert_eq!(frame.header.payload_len, 15);
        assert_eq!(POOL.load(SeqCst), 1);
        assert_eq!(SCREEN.load(SeqCst), 1);
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq + 1);
        if seq == 2 {
            ALLOWED.store(false, SeqCst);
        } else {
            desktop.pause(true);
        }
        released().await;
    }
    desktop.input.inject(&wheel).unwrap();
    assert_eq!(WHEELS.load(SeqCst), 3);
}

#[tokio::test]
async fn mac_resize_rekeys_the_same_screen_and_rejects_a_different_main_display() {
    let _guard = fixture().await;
    let (remote, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut desktop = mac_host::Desktop::new(remote).await;
    let wheel = InputKind::Wheel {
        dx: 0,
        dy: 120,
        x: 0,
        y: 0,
    };
    for (seq, width) in [1920, 1280, 1600].into_iter().enumerate() {
        if seq == 2 {
            desktop.pause(true);
            released().await;
        }
        // The first resize is live. The second occurs while paused.
        HOLD_FRAME.store(true, SeqCst);
        WIDTH.store(width, SeqCst);
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq);
        if seq != 1 {
            desktop.pause(false);
        }
        HOLD_FRAME.store(false, SeqCst);
        let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.header.seq, seq as u64);
        assert!(frame.header.is_keyframe());
        assert_eq!(usize::from(frame.header.width), width);
        assert_eq!(ENCODE_WIDTH.load(SeqCst), width);
        assert_eq!(SCREEN.load(SeqCst), 1);
        assert_eq!(POOL.load(SeqCst), 1);
        desktop.input.inject(&wheel).unwrap();
        assert_eq!(WHEELS.load(SeqCst), seq + 1);
    }
    DISPLAY.store(2, SeqCst);
    desktop.input.inject(&wheel).unwrap();
    assert_eq!(WHEELS.load(SeqCst), 3);
    released().await;
}
