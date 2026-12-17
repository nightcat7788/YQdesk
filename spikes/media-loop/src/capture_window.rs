//! Single-frame WGC capture of one window (HWND). A reusable helper for the
//! present spike's `screenshot` and for any later task that needs to see
//! what a specific window actually shows: create a two-buffer frame pool on
//! the render GPU's device, start the session, wait for the first frame,
//! copy it into an owned BGRA texture, and stop.

use std::time::{Duration, Instant};

use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
};
use windows::core::{BOOL, Error, Interface, factory, init_mta};

use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::System::Threading::GetCurrentProcessId;

use crate::d3d11::{self, Gpu};

/// Captures exactly one frame of the window `hwnd` through
/// Windows.Graphics.Capture, on `gpu`'s D3D11 device, and returns it as an
/// owned BGRA (`DXGI_FORMAT_B8G8R8A8_UNORM`) texture. `timeout` bounds how
/// long the wait for the first captured frame may take; the session is
/// always closed before returning.
pub fn capture_window(gpu: &Gpu, hwnd: HWND, timeout: Duration) -> Result<ID3D11Texture2D, String> {
    init_mta().map_err(|e| format!("init_mta: {e}"))?;
    unsafe {
        let interop: IGraphicsCaptureItemInterop =
            factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| format!("capture interop factory: {e}"))?;
        let item: GraphicsCaptureItem = interop
            .CreateForWindow(hwnd)
            .map_err(|e| format!("CreateForWindow: {e}"))?;

        let device = direct3d_device(&gpu.device)?;
        let size = item.Size().map_err(|e| format!("capture item size: {e}"))?;

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| format!("capture frame pool: {e}"))?;
        let session: GraphicsCaptureSession = pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("capture session: {e}"))?;
        session
            .StartCapture()
            .map_err(|e| format!("StartCapture: {e}"))?;

        // Poll for the first frame. With nothing buffered yet
        // `TryGetNextFrame` returns a null frame, which windows-core maps to
        // its sentinel error code; sleep a little and retry until the
        // deadline.
        let deadline = Instant::now() + timeout;
        let empty = Error::empty().code();
        let mut captured: Option<ID3D11Texture2D> = None;
        let mut error: Option<String> = None;
        while Instant::now() < deadline {
            match pool.TryGetNextFrame() {
                Ok(frame) => {
                    match copy_frame_out(gpu, &frame) {
                        Ok(tex) => captured = Some(tex),
                        Err(e) => error = Some(e),
                    }
                    // Dropping the frame hands the pool buffer back.
                    drop(frame);
                    break;
                }
                Err(e) if e.code() == empty => {}
                Err(e) => {
                    error = Some(format!("TryGetNextFrame: {e}"));
                    break;
                }
            }
            std::thread::sleep(Duration::from_micros(400));
        }

        let _ = session.Close();
        let _ = pool.Close();

        if let Some(e) = error {
            return Err(e);
        }
        captured.ok_or_else(|| format!("no WGC frame within {timeout:?}"))
    }
}

/// Copies the frame's surface into an owned BGRA texture on `gpu`'s device.
fn copy_frame_out(
    gpu: &Gpu,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
) -> Result<ID3D11Texture2D, String> {
    let surface = frame.Surface().map_err(|e| format!("frame surface: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| format!("cast: {e}"))?;
    let src: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| e.to_string())?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { src.GetDesc(&mut desc) };

    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let owned = d3d11::create_bgra_texture(&gpu.device, desc.Width, desc.Height, none, misc)
        .map_err(|e| format!("create capture copy texture: {e}"))?;
    unsafe { gpu.context.CopyResource(&owned, &src) };
    Ok(owned)
}

/// Finds the visible top-level window of this process whose title equals
/// `title`. Used to locate the presenter's own Slint window, which is
/// created on the UI thread.
pub fn find_window_by_title(title: &str) -> Option<HWND> {
    let mut search = WindowSearch {
        needle: title.encode_utf16().collect(),
        pid: unsafe { GetCurrentProcessId() },
        found: None,
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut search as *mut _ as isize),
        )
    };
    search.found
}

struct WindowSearch {
    needle: Vec<u16>,
    pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    unsafe {
        let search = &mut *(lparam.0 as *mut WindowSearch);
        let mut actual_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut actual_pid));
        if actual_pid != search.pid {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut buf);
        if buf[..len as usize] == search.needle[..] {
            search.found = Some(hwnd);
            return BOOL(0); // stop enumeration
        }
        BOOL(1)
    }
}

fn direct3d_device(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Result<windows::Graphics::DirectX::Direct3D11::IDirect3DDevice, String> {
    let dxgi: IDXGIDevice = device
        .cast()
        .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))?;
    inspectable
        .cast::<windows::Graphics::DirectX::Direct3D11::IDirect3DDevice>()
        .map_err(|e| format!("cast IDirect3DDevice: {e}"))
}
