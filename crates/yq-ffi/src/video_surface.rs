//! Zero-copy DXGI shared GPU surface bridge exposed through C-ABI for the
//! Flutter Windows C++ runner (`FlutterDesktopTextureRegistrar`).
//!
//! On Windows, delegates to [`yq_platform_windows::flutter_present::FlutterSurfacePool`].
//! macOS uses a retained CVPixelBuffer. Other platforms use their own paths.

use std::ffi::c_void;
use std::sync::OnceLock;

#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use yq_platform_windows::flutter_present::FlutterSurfacePool;

/// C callback invoked when a newly decoded and color-converted frame is ready
/// in the triple-buffered DXGI shared surface pool.
pub type YqFrameReadyCallback = Option<unsafe extern "C" fn(user_data: *mut c_void)>;

/// C-ABI GPU surface descriptor returned by `yq_ffi_acquire_dxgi_surface`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YqDxgiSurface {
    pub dxgi_shared_handle: *mut c_void,
    pub width: u32,
    pub height: u32,
    pub slot_id: u32,
    pub submitted_ns: u64,
}

impl Default for YqDxgiSurface {
    fn default() -> Self {
        Self {
            dxgi_shared_handle: std::ptr::null_mut(),
            width: 0,
            height: 0,
            slot_id: 0,
            submitted_ns: 0,
        }
    }
}

/// Process-wide video surface bridge so the Flutter runner may register its
/// external texture callback before `yq_ffi_init` and safely acquire/release
/// surfaces across reconnects and resolution switches.
pub struct VideoSurfaceBridge {
    #[cfg(windows)]
    pool: Arc<FlutterSurfacePool>,
}

impl VideoSurfaceBridge {
    fn new() -> Self {
        Self {
            #[cfg(windows)]
            pool: Arc::new(FlutterSurfacePool::new()),
        }
    }

    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<VideoSurfaceBridge> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    #[cfg(windows)]
    pub fn pool(&self) -> Arc<FlutterSurfacePool> {
        Arc::clone(&self.pool)
    }

    pub fn set_frame_callback(&self, cb: YqFrameReadyCallback, user_data: *mut c_void) {
        #[cfg(windows)]
        self.pool.set_frame_callback(cb, user_data);
        #[cfg(not(windows))]
        {
            let _ = (cb, user_data);
        }
    }

    pub fn acquire_dxgi_surface(&self) -> Option<YqDxgiSurface> {
        #[cfg(windows)]
        {
            self.pool.acquire_surface().map(|s| YqDxgiSurface {
                dxgi_shared_handle: s.dxgi_shared_handle,
                width: s.width,
                height: s.height,
                slot_id: s.slot_id,
                submitted_ns: s.submitted_ns,
            })
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn release_dxgi_surface(&self, slot_id: u32, submitted_ns: u64) {
        #[cfg(windows)]
        self.pool.release_surface(slot_id, submitted_ns);
        #[cfg(not(windows))]
        {
            let _ = (slot_id, submitted_ns);
        }
    }

    pub fn clear_active(&self) {
        #[cfg(windows)]
        self.pool.clear_active();
        #[cfg(target_os = "macos")]
        crate::mac_controller::clear_active();
    }

    pub fn frame_metrics(&self) -> (u64, u32, u32) {
        #[cfg(windows)]
        {
            self.pool.frame_metrics()
        }
        #[cfg(target_os = "macos")]
        {
            crate::mac_controller::frame_metrics()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            (0, 0, 0)
        }
    }
}
