//! Window following only resizes the session's existing, active virtual output.
//! The manual activation path can mount an adapter and must never be used here.
use super::*;
use windows::Win32::Graphics::Gdi::{DISP_CHANGE_BADMODE, ENUM_DISPLAY_SETTINGS_MODE};

fn changed() -> PlatformError {
    PlatformError::Other("当前虚拟屏或显示布局已变化，请手动匹配".into())
}

/// A rejected request normally leaves the current stream intact. If the OS
/// already switched modes and we cannot verify the result, this stream cannot
/// safely resume input. Stop it and let the session guard restore the layout.
#[derive(Debug)]
pub struct VirtualResizeFailure {
    pub state: VirtualDisplayOutcomeState,
    pub capture_lost: bool,
}

fn verify_attached(
    expected: &SavedDisplayMode,
    current: &[SavedDisplayMode],
) -> Result<(), PlatformError> {
    let mut virtuals = current.iter().filter(|d| d.is_virtual);
    if expected.monitor_path.is_none()
        || !virtuals.next().is_some_and(|d| expected.matches(d))
        || virtuals.next().is_some()
    {
        return Err(changed());
    }
    Ok(())
}

fn active_virtual(
    backend: &mut dyn VirtualDisplayBackend,
    expected: &SavedDisplayMode,
) -> Result<BackendDisplayOutput, PlatformError> {
    let mut virtuals = backend
        .list_active_outputs()?
        .into_iter()
        .filter(|d| d.is_virtual);
    let output = virtuals.next().ok_or_else(changed)?;
    if virtuals.next().is_some()
        || !output
            .device_name
            .eq_ignore_ascii_case(&expected.device_name)
    {
        return Err(changed());
    }
    Ok(output)
}

impl VirtualDisplayController {
    /// The request's target ID must already match the active capture. A
    /// driver fallback to the existing mode is acknowledged without a switch.
    pub fn resize_active_virtual(
        &self,
        display_id: u8,
        current_dims: (u16, u16),
        requested: (u16, u16),
        refresh_hz: u16,
    ) -> Result<VirtualDisplayOutcome, VirtualResizeFailure> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let driver = guard.backend.detect_driver();
        let mut applied = false;
        let result = if !driver.ready {
            Err(PlatformError::Unsupported("虚拟显示器驱动未就绪".into()))
        } else if guard.mode == VirtualDisplayMode::Off
            || guard.recovery_lease.is_none()
            || guard.active_display_id != display_id
            || guard.active_dims != current_dims
            || requested == current_dims
            || sanitize_virtual_resolution(requested.0, requested.1) != requested
            || sanitize_virtual_refresh_hz(refresh_hz) != refresh_hz
        {
            Err(changed())
        } else {
            self.resize_verified(
                &mut guard,
                &driver.backend,
                requested,
                refresh_hz,
                &mut applied,
            )
        };
        match result {
            Ok(dims) => {
                guard.active_dims = dims;
                let note = if dims == requested {
                    "已跟随窗口"
                } else {
                    "驱动已匹配临近分辨率"
                };
                Ok(VirtualDisplayOutcome::of(
                    guard.mode,
                    true,
                    display_id,
                    dims,
                    format!("{note} {}×{}", dims.0, dims.1),
                    dims != current_dims,
                ))
            }
            Err(err) => Err(VirtualResizeFailure {
                capture_lost: applied,
                state: VirtualDisplayOutcomeState {
                    mode: if guard.active_display_id == display_id && !applied {
                        guard.mode
                    } else {
                        VirtualDisplayMode::Off
                    },
                    driver_ready: driver.ready,
                    active_display_id: display_id,
                    width: current_dims.0,
                    height: current_dims.1,
                    message: format!("已停止跟随窗口（{err}）"),
                },
            }),
        }
    }

    fn resize_verified(
        &self,
        guard: &mut ControllerInner,
        backend: &str,
        requested: (u16, u16),
        refresh_hz: u16,
        applied: &mut bool,
    ) -> Result<(u16, u16), PlatformError> {
        let record = guard.recovery_record.as_mut().ok_or_else(changed)?;
        if record.backend != backend
            || read_display_recovery_file(&self.data_dir).as_ref() != Some(record)
        {
            return Err(changed());
        }
        let expected = record.session_output.as_ref().ok_or_else(changed)?.clone();
        let before = active_virtual(guard.backend.as_mut(), &expected)?;
        if before.display_id != guard.active_display_id
            || (before.width, before.height) != guard.active_dims
        {
            return Err(changed());
        }
        let active = guard.backend.capture_original_modes()?;
        verify_attached(&expected, &active)?;
        record.plan(&active)?;
        guard
            .backend
            .resize_existing(&expected, requested, refresh_hz)?;
        *applied = true;

        // The GDI mode is committed before DXGI enumeration catches up. Verify
        // the live layout first; if readback/verification fails, best-effort
        // revert the live virtual display back to `expected` so the ledger
        // never diverges from Windows. Once verified, update the in-memory
        // record before persisting so session teardown can still detach it if
        // disk persistence fails.
        let updated = match (|| -> Result<SavedDisplayMode, PlatformError> {
            let current = guard.backend.capture_original_modes()?;
            let live = current.iter().find(|d| d.is_virtual).ok_or_else(changed)?;
            let mut next = expected.clone();
            next.width = live.width;
            next.height = live.height;
            next.refresh_hz = live.refresh_hz;
            verify_attached(&next, &current)?;
            Ok(next)
        })() {
            Ok(next) => next,
            Err(err) => {
                let prev_dims = (expected.width as u16, expected.height as u16);
                let prev_hz = expected.refresh_hz.clamp(30, 240) as u16;
                let _ = guard.backend.resize_existing(&expected, prev_dims, prev_hz);
                return Err(err);
            }
        };
        if updated != expected {
            record.session_output = Some(updated.clone());
            record.validate()?;
            write_display_recovery_file(&self.data_dir, record)?;
        }
        let dims = (updated.width as u16, updated.height as u16);
        if sanitize_virtual_resolution(dims.0, dims.1) != dims {
            return Err(changed());
        }
        let deadline = Instant::now() + Duration::from_millis(600);
        loop {
            if let Ok(after) = active_virtual(guard.backend.as_mut(), &updated)
                && after.display_id == guard.active_display_id
                && (after.width, after.height) == dims
            {
                return Ok(dims);
            }
            if Instant::now() >= deadline {
                return Err(changed());
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }
}

// Restrict fallback to modes supported by this display at the requested
// refresh rate. Prefer the current mode over a worse fit for small resizes.
fn closest_mode(target: (u16, u16), modes: impl Iterator<Item = (u16, u16)>) -> Option<(u16, u16)> {
    modes
        .filter(|&(w, h)| sanitize_virtual_resolution(w, h) == (w, h))
        .min_by_key(|&(w, h)| {
            u64::from(target.0.abs_diff(w)).pow(2) + u64::from(target.1.abs_diff(h)).pow(2)
        })
}

pub(super) fn supported_size(
    device: PCWSTR,
    requested: (u16, u16),
    refresh_hz: u16,
    bits_per_pel: u32,
) -> Option<(u16, u16)> {
    let modes = (0..4096)
        .map_while(|i| {
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            unsafe { EnumDisplaySettingsW(device, ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }
                .as_bool()
                .then_some(dm)
        })
        .filter(|dm| {
            dm.dmDisplayFrequency == u32::from(refresh_hz) && dm.dmBitsPerPel == bits_per_pel
        })
        .filter_map(|dm| {
            Some((
                u16::try_from(dm.dmPelsWidth).ok()?,
                u16::try_from(dm.dmPelsHeight).ok()?,
            ))
        });
    closest_mode(requested, modes)
}

pub(super) fn resize_win32(
    backend: &mut Win32VddBackend,
    expected: &SavedDisplayMode,
    requested: (u16, u16),
    refresh_hz: u16,
) -> Result<(), PlatformError> {
    let wide = to_wide_nul(&expected.device_name);
    let device = PCWSTR(wide.as_ptr());
    let mut apply = |(width, height): (u16, u16)| {
        // Do not use the global MttVDDPipe, registry staging or a global commit.
        let mut dm = read_current_devmode(&expected.device_name).ok_or_else(changed)?;
        dm.dmPelsWidth = u32::from(width);
        dm.dmPelsHeight = u32::from(height);
        dm.dmDisplayFrequency = u32::from(refresh_hz);
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        verify_attached(expected, &backend.capture_original_modes()?)?;
        Ok::<_, PlatformError>(unsafe {
            ChangeDisplaySettingsExW(device, Some(&dm), None, CDS_TYPE(0), None)
        })
    };
    let mut result = apply(requested)?;
    if result == DISP_CHANGE_BADMODE
        && let Some(dims) = supported_size(device, requested, refresh_hz, expected.bits_per_pel)
        && dims != requested
    {
        if (u32::from(dims.0), u32::from(dims.1)) == (expected.width, expected.height) {
            return Ok(());
        }
        result = apply(dims)?;
    }
    if result != DISP_CHANGE_SUCCESSFUL {
        return Err(PlatformError::Other(format!(
            "虚拟屏无法匹配该尺寸（{}），请手动选择分辨率",
            result.0
        )));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn nearest_mode_skips_out_of_range_or_odd_sizes() {
    let modes = [
        (1917, 1080),
        (640, 470),
        (1600, 900),
        (1920, 1080),
        (2560, 1440),
    ];
    assert_eq!(
        closest_mode((1916, 1080), modes.into_iter()),
        Some((1920, 1080))
    );
    assert_eq!(closest_mode((640, 480), modes[..2].iter().copied()), None);
}
