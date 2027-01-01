//! Windows platform layer: screen capture, D3D12 interop, and the Slint UI shell.
//!
//! Every module declaration below must stay wrapped in `#[cfg(windows)]` so
//! this crate compiles as an empty crate on non-Windows targets.

#[cfg(windows)]
pub mod audio_capture;
#[cfg(windows)]
pub mod audio_mute;
#[cfg(windows)]
pub mod audio_playback;
#[cfg(windows)]
pub mod capture_dxgi;
#[cfg(windows)]
pub mod capture_wgc;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod clipboard_stream;
#[cfg(windows)]
pub mod color;
#[cfg(windows)]
pub mod cursor;
#[cfg(windows)]
pub mod decoder;
#[cfg(windows)]
pub mod desktop_switch;
#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod dpi;
#[cfg(windows)]
pub mod encoder;
#[cfg(windows)]
pub mod encoder_sw;
#[cfg(windows)]
pub mod flutter_present;
#[cfg(windows)]
pub mod gamepad;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub mod gpu_wait;
#[cfg(windows)]
pub(crate) mod hdr_tonemap;
#[cfg(windows)]
pub mod input;
pub mod input_guard;
#[cfg(windows)]
pub mod job_object;
#[cfg(windows)]
pub mod media;
#[cfg(windows)]
mod mf_common;
#[cfg(windows)]
pub mod overlay;
#[cfg(windows)]
mod overlay_paint;
#[cfg(windows)]
pub mod power;
#[cfg(all(windows, feature = "legacy-slint"))]
pub mod present;
#[cfg(windows)]
pub mod privacy_curtain;
#[cfg(all(windows, feature = "legacy-slint"))]
pub mod slint_ui;
#[cfg(all(windows, feature = "testutil"))]
pub mod synth_capture;
#[cfg(windows)]
pub mod sysinfo;
#[cfg(windows)]
pub mod texture;
#[cfg(windows)]
mod texture_pool;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod true_color;
#[cfg(windows)]
pub mod ui_automation;
#[cfg(windows)]
pub mod mtt_device;
#[cfg(windows)]
pub mod vdd_installer;
#[cfg(windows)]
pub mod virtual_display;
#[cfg(windows)]
pub mod window_fit;

#[cfg(windows)]
pub use gamepad::{WinGamepadInjector, XInputPoller};
#[cfg(windows)]
pub use media::{controlled_encoder_for, controller_decoder_for};
#[cfg(windows)]
pub use true_color::{WinYuv444Decoder, WinYuv444Encoder};

/// Normalizes a Windows path into a NUL-terminated UTF-16 buffer suitable for
/// Shell APIs (`ILCreateFromPathW`):
/// - Converts `/` to `\`.
/// - Strips `\\?\UNC\` to `\\` and `\\?\` to the plain Win32 path.
#[cfg(windows)]
fn normalize_shell_path_wide(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let mut units: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
        .collect();

    const BS: u16 = b'\\' as u16;
    const Q: u16 = b'?' as u16;
    let is_ext_prefix =
        units.len() >= 4 && units[0] == BS && units[1] == BS && units[2] == Q && units[3] == BS;
    if is_ext_prefix {
        let is_unc = units.len() >= 8
            && matches!(units[4], 0x55 | 0x75) // 'U' | 'u'
            && matches!(units[5], 0x4E | 0x6E) // 'N' | 'n'
            && matches!(units[6], 0x43 | 0x63) // 'C' | 'c'
            && units[7] == BS;
        if is_unc {
            let mut unc = Vec::with_capacity(units.len().saturating_sub(6) + 1);
            unc.push(BS);
            unc.push(BS);
            unc.extend_from_slice(&units[8..]);
            units = unc;
        } else {
            units.drain(..4);
        }
    }
    units.push(0);
    units
}

/// Opens Windows Explorer with `path` selected using Shell API
/// (`SHOpenFolderAndSelectItems`) instead of spawning `explorer /select,{path}`,
/// avoiding comma/space argument injection on peer-supplied file names.
///
/// Runs on a fresh STA thread because `SHOpenFolderAndSelectItems` requires an
/// STA apartment and the calling thread may already belong to the MTA.
#[cfg(windows)]
pub fn open_folder_and_select(
    path: &std::path::Path,
) -> Result<(), yq_core::platform::PlatformError> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows::core::PCWSTR;

    let wide = normalize_shell_path_wide(path);
    let display = path.display().to_string();

    let handle = std::thread::Builder::new()
        .name("yq-shell-select".into())
        .spawn(move || {
            // SAFETY: fresh thread dedicated to STA Shell API calls; `pidl` is
            // checked for null and freed via `ILFree`, and `CoUninitialize` is
            // paired whenever `CoInitializeEx` succeeds.
            unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                if hr.is_err() {
                    return Err(yq_core::platform::PlatformError::Other(format!(
                        "CoInitializeEx(STA) failed: {hr}"
                    )));
                }
                let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
                if pidl.is_null() {
                    CoUninitialize();
                    return Err(yq_core::platform::PlatformError::Other(format!(
                        "ILCreateFromPathW returned null for {display}"
                    )));
                }
                let res = SHOpenFolderAndSelectItems(pidl, None, 0);
                ILFree(Some(pidl));
                CoUninitialize();
                res.map_err(|e| {
                    yq_core::platform::PlatformError::Other(format!(
                        "SHOpenFolderAndSelectItems: {e}"
                    ))
                })
            }
        })
        .map_err(|e| {
            yq_core::platform::PlatformError::Other(format!(
                "failed to spawn STA thread for open_folder_and_select: {e}"
            ))
        })?;

    handle.join().map_err(|_| {
        yq_core::platform::PlatformError::Other("open_folder_and_select STA thread panicked".into())
    })?
}

#[cfg(all(windows, test))]
mod lib_tests {
    use super::normalize_shell_path_wide;
    use std::path::Path;

    fn wide_to_string(w: &[u16]) -> String {
        assert_eq!(w.last().copied(), Some(0), "must be NUL-terminated");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn normalize_shell_path_handles_slashes_and_extended_prefixes() {
        assert_eq!(
            wide_to_string(&normalize_shell_path_wide(Path::new(
                "C:/Users/Alice/file.txt"
            ))),
            r"C:\Users\Alice\file.txt"
        );
        assert_eq!(
            wide_to_string(&normalize_shell_path_wide(Path::new(
                r"\\?\C:\Users\Alice\file.txt"
            ))),
            r"C:\Users\Alice\file.txt"
        );
        assert_eq!(
            wide_to_string(&normalize_shell_path_wide(Path::new(
                r"\\?\C:/Users/Alice/file.txt"
            ))),
            r"C:\Users\Alice\file.txt"
        );
        assert_eq!(
            wide_to_string(&normalize_shell_path_wide(Path::new(
                r"\\?\UNC\server\share\dir/file.txt"
            ))),
            r"\\server\share\dir\file.txt"
        );
        assert_eq!(
            wide_to_string(&normalize_shell_path_wide(Path::new(
                r"\\server\share/file.txt"
            ))),
            r"\\server\share\file.txt"
        );
    }
}
