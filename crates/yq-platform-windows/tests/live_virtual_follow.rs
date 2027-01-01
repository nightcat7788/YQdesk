//! Interactive Windows test. Mount or reuse one virtual secondary monitor.
//! Run on an idle desktop with YQDESK_LIVE_VDD=1 and --ignored --nocapture.
//! A hidden Win32 client area drives the host controller directly.
//! Flutter debounce, networking and video encoding are measured separately.
#![cfg(windows)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, MoveWindow, WS_EX_NOACTIVATE, WS_POPUP,
};
use windows::core::{Interface, w};
use yq_core::platform::Capture;
use yq_core::protocol::VirtualDisplayMode;
use yq_platform_windows::capture_dxgi::DxgiCapture;
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::gpu::pick_render_gpu;
use yq_platform_windows::virtual_display::{
    SavedDisplayMode, VirtualDisplayBackend, VirtualDisplayController, Win32VddBackend,
    display_recovery_path, sanitize_virtual_resolution,
};

type Size = (u16, u16);

struct Canvas(HWND);

impl Canvas {
    fn new() -> Self {
        // SAFETY: STATIC is a system class. No visible style, owner or activation.
        Self(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("YQdesk follow probe"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .expect("create hidden client window")
        })
    }

    fn resize(&self, target: Size) -> Size {
        let mut rect = RECT::default();
        // SAFETY: this thread owns the window and the output RECT.
        unsafe {
            MoveWindow(self.0, 0, 0, target.0.into(), target.1.into(), false).unwrap();
            GetClientRect(self.0, &mut rect).unwrap();
        }
        let measured = (rect.right as u16, rect.bottom as u16);
        assert_eq!(measured, target);
        sanitize_virtual_resolution(measured.0, measured.1)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the creating thread drops the window exactly once.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

// list_active_outputs can fall back to GDI. Check DXGI independently so two
// GDI readings cannot be reported as a working capture target.
fn dxgi_size(name: &str) -> Option<Size> {
    let gpu = pick_render_gpu().unwrap();
    let device: IDXGIDevice = gpu.device.cast().unwrap();
    // SAFETY: the owning device and adapter outlive their enumerated outputs.
    let adapter = unsafe { device.GetAdapter() }.unwrap();
    for index in 0..64 {
        let Ok(output) = (unsafe { adapter.EnumOutputs(index) }) else {
            break;
        };
        let desc = unsafe { output.GetDesc() }.unwrap();
        let n = desc
            .DeviceName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.DeviceName.len());
        if desc.AttachedToDesktop.as_bool()
            && String::from_utf16_lossy(&desc.DeviceName[..n]).eq_ignore_ascii_case(name)
        {
            let r = desc.DesktopCoordinates;
            return Some(((r.right - r.left) as u16, (r.bottom - r.top) as u16));
        }
    }
    None
}

fn layout() -> Vec<SavedDisplayMode> {
    let mut modes = Win32VddBackend.capture_original_modes().unwrap();
    modes.sort_by(|a, b| a.device_name.cmp(&b.device_name));
    modes
}

fn confirm(original: &[SavedDisplayMode], screen: &SavedDisplayMode, size: Size, hz: u16) {
    let mut expected = original.to_vec();
    let current = expected.iter_mut().find(|m| m.is_virtual).unwrap();
    current.width = size.0.into();
    current.height = size.1.into();
    current.refresh_hz = hz.into();
    assert_eq!(
        layout(),
        expected,
        "GDI mode, identity or physical layout changed unexpectedly"
    );
    assert_eq!(
        dxgi_size(&screen.device_name),
        Some(size),
        "capture GPU readback"
    );
}

// Read just the dimensions of an actual first frame. Never persist pixels.
fn first_frame(id: u8, size: Size) {
    let gpu = pick_render_gpu().unwrap();
    let mut capture = DxgiCapture::new(&gpu, id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(frame) = capture.next_frame(Duration::from_millis(60)).unwrap() {
            assert_eq!(frame.display.display_id, id);
            assert_eq!((frame.display.width, frame.display.height), size);
            println!("capture id={id} size={size:?}");
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no first frame on virtual monitor"
        );
    }
}

#[test]
#[ignore = "changes a real secondary virtual monitor; requires YQDESK_LIVE_VDD=1"]
fn window_client_pixels_follow_on_existing_virtual_monitor() {
    enable_per_monitor_v2().unwrap();
    let mut backend = Win32VddBackend;
    let driver = backend.detect_driver();
    assert!(
        driver.ready,
        "no usable virtual driver: {}",
        driver.status_message
    );
    let original = layout();
    let mut virtuals = original.iter().filter(|d| d.is_virtual);
    let initial = virtuals.next();
    assert!(
        virtuals.next().is_none()
            && initial.is_none_or(|s| s.monitor_path.is_some() && !s.is_primary),
        "ambiguous or primary virtual monitor"
    );
    let active = backend.list_active_outputs().unwrap();
    let primary = active
        .iter()
        .find(|d| d.is_primary && !d.is_virtual)
        .expect("physical primary");
    let previous = initial.map(|s| (s.width as u16, s.height as u16));
    assert_eq!(
        std::env::var("YQDESK_LIVE_VDD").as_deref(),
        Ok("1"),
        "read-only checks passed; opt in before changing a real virtual monitor"
    );

    // Share the application's lease. Leave its recovery evidence intact if
    // the driver becomes unavailable during a test or the process crashes.
    let dir = std::env::var("YQDESK_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("YQdesk"));
    let recovery = display_recovery_path(&dir);
    assert!(
        !recovery.try_exists().unwrap(),
        "another recovery is pending"
    );
    let physical_size = (primary.width, primary.height);
    let controller = Arc::new(VirtualDisplayController::new(
        dir,
        primary.display_id,
        physical_size,
    ));
    let guard = controller.session_guard();
    let canvas = Canvas::new();
    let request = canvas.resize(previous.unwrap_or((1902, 1078)));
    let outcome = controller.apply_mode(
        VirtualDisplayMode::MatchClient,
        request.0,
        request.1,
        60,
        primary.display_id,
        physical_size,
    );
    let state = outcome.state;
    let start = (state.width, state.height);
    println!(
        "match id={} request={request:?} start={start:?} {}",
        state.active_display_id, state.message
    );
    assert_eq!(state.mode, VirtualDisplayMode::MatchClient);
    let mounted = layout();
    let screen = mounted.iter().find(|d| d.is_virtual).unwrap();
    assert!(!screen.is_primary && screen.monitor_path.is_some());
    let mut expected = original.clone();
    if initial.is_none() {
        expected.push(screen.clone());
        expected.sort_by(|a, b| a.device_name.cmp(&b.device_name));
    }
    let target = backend
        .list_active_outputs()
        .unwrap()
        .into_iter()
        .find(|d| d.is_virtual && d.device_name == screen.device_name)
        .expect("virtual output missing from capture GPU");
    assert_eq!(state.active_display_id, target.display_id);
    assert_eq!((target.width, target.height), start);
    assert!(recovery.is_file());
    confirm(&expected, screen, start, 60);
    first_frame(target.display_id, start);

    let other = if start == (1600, 900) {
        (1280, 720)
    } else {
        (1600, 900)
    };
    let wrong = controller
        .resize_active_virtual(primary.display_id, start, other, 60)
        .expect_err("physical display ID accepted");
    assert!(!wrong.capture_lost);
    confirm(&expected, screen, start, 60);
    println!("physical ID rejected; layout unchanged");

    let mut current = start;
    let mut switches = 0;
    let mut exact = 0;
    for size in [
        (2560, 1440),
        (1920, 1080),
        (1410, 922),
        (2560, 1440),
        (1920, 1080),
    ] {
        let requested = canvas.resize(size);
        if requested == current {
            continue;
        }
        let began = Instant::now();
        let reply = controller
            .resize_active_virtual(target.display_id, current, requested, 60)
            .expect("live resize failed");
        let ms = began.elapsed().as_secs_f64() * 1000.0;
        let state = reply.state;
        let actual = (state.width, state.height);
        assert_eq!(state.active_display_id, target.display_id);
        assert_eq!(state.mode, VirtualDisplayMode::MatchClient);
        assert_eq!(reply.should_switch_capture, actual != current);
        confirm(&expected, screen, actual, 60);
        first_frame(target.display_id, actual);
        println!(
            "canvas={requested:?} gdi_dxgi={actual:?} host_ms={ms:.2} {}",
            state.message
        );
        switches += usize::from(current != actual);
        exact += usize::from(actual == requested);
        current = actual;
    }
    guard.restore_now();
    assert_eq!(layout(), original, "original GDI layout not restored");
    assert!(!recovery.try_exists().unwrap(), "recovery still pending");
    // The restore guard verifies GDI; allow DXGI to catch up independently.
    let restored = Instant::now();
    while dxgi_size(&screen.device_name) != previous {
        assert!(
            restored.elapsed() < Duration::from_millis(600),
            "restored DXGI size mismatch"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    println!("restored={previous:?} switches={switches} exact={exact}");
    assert!(switches >= 2, "not enough real mode changes");
    assert!(exact > 0, "all requests fell back to other display modes");
}
