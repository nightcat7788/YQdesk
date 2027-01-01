//! Pure topology checks shared by the Win32 implementation and fake backend.
use super::*;

pub(super) const LEASE_FILE: &str = "display_recovery.lock";

/// Windows denies other opens until this handle closes, including on crash.
/// Keep the lock independent of the JSON file, which is replaced atomically.
pub(super) fn acquire_lease(dir: &Path) -> Result<File, PlatformError> {
    std::fs::create_dir_all(dir).map_err(|e| PlatformError::Other(e.to_string()))?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join(LEASE_FILE))
        .map_err(|e| PlatformError::Other(format!("显示布局正被使用或无法锁定（{e}）")))
}

impl SavedDisplayMode {
    fn same_name(&self, other: &Self) -> bool {
        self.device_name.eq_ignore_ascii_case(&other.device_name)
    }

    fn same_device(&self, current: &Self) -> bool {
        self.same_name(current)
            && self.is_virtual == current.is_virtual
            && self.monitor_path.as_ref().is_none_or(|path| {
                current
                    .monitor_path
                    .as_ref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(path))
            })
    }

    pub(super) fn matches(&self, current: &Self) -> bool {
        self.same_device(current)
            && self.width == current.width
            && self.height == current.height
            && self.refresh_hz == current.refresh_hz
            && self.bits_per_pel == current.bits_per_pel
            && self.pos_x == current.pos_x
            && self.pos_y == current.pos_y
            && self.is_primary == current.is_primary
            && (self.orientation.is_none() || self.orientation == current.orientation)
    }

    fn valid(&self) -> bool {
        self.device_name
            .to_ascii_uppercase()
            .strip_prefix(r"\\.\DISPLAY")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            && (1..=65535).contains(&self.width)
            && (1..=65535).contains(&self.height)
            && (1..=64).contains(&self.bits_per_pel)
            && (1..=65535).contains(&self.refresh_hz)
            && self.orientation.is_none_or(|v| v <= 3)
            && self
                .monitor_path
                .as_ref()
                .is_none_or(|s| !s.is_empty() && !s.contains('\0'))
    }
}

pub(super) struct Plan<'a> {
    pub restore: Vec<&'a SavedDisplayMode>,
    pub detach: Option<&'a SavedDisplayMode>,
}

impl DisplayRecoveryRecord {
    pub(super) fn validate(&self) -> Result<(), PlatformError> {
        let invalid = || PlatformError::Other("显示器恢复记录不完整或版本不兼容".into());
        if self.version > 1
            || self.backend.trim().is_empty()
            || self.displays.len() > 64
            || (!self.displays.is_empty()
                && self.displays.iter().filter(|d| d.is_primary).count() != 1)
            || (self.displays.is_empty() && !self.vdd_mounted_by_session)
        {
            return Err(invalid());
        }
        for (i, display) in self.displays.iter().enumerate() {
            if !display.valid()
                || self.displays[..i]
                    .iter()
                    .any(|other| display.same_name(other))
            {
                return Err(invalid());
            }
        }
        if let Some(target) = &self.session_output {
            let original = self.displays.iter().find(|d| d.same_name(target));
            if self.version != 1
                || !target.is_virtual
                || !target.valid()
                || target.monitor_path.is_none()
                || self.vdd_mounted_by_session != original.is_none()
                || original.is_some_and(|d| !d.same_device(target))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// Capture the exact output returned by the backend. A DISPLAY ordinal
    /// alone cannot distinguish our monitor from an unrelated replacement.
    pub(super) fn note_output(
        &mut self,
        output: &BackendDisplayOutput,
        active: &[SavedDisplayMode],
    ) -> Result<(), PlatformError> {
        let actual = active
            .iter()
            .find(|d| {
                d.device_name.eq_ignore_ascii_case(&output.device_name)
                    && d.is_virtual
                    && d.monitor_path.is_some()
                    && d.valid()
                    && output.is_virtual
                    && d.width == u32::from(output.width)
                    && d.height == u32::from(output.height)
            })
            .ok_or_else(|| PlatformError::Other("无法确认刚配置的虚拟显示器".into()))?;
        let expected = self
            .session_output
            .as_ref()
            .or_else(|| self.displays.iter().find(|d| d.is_virtual));
        if expected.is_some_and(|old| !old.same_device(actual))
            || self
                .displays
                .iter()
                .any(|d| !d.is_virtual && d.same_name(actual))
        {
            return Err(PlatformError::Other("虚拟显示器归属已变化".into()));
        }
        self.session_output = Some(actual.clone());
        self.validate()
    }

    pub(super) fn plan<'a>(
        &'a self,
        current: &[SavedDisplayMode],
    ) -> Result<Plan<'a>, PlatformError> {
        self.validate()?;
        let mut plan = Plan {
            restore: Vec::new(),
            detach: None,
        };
        let changed = || PlatformError::Other("显示布局或设备标识已变化，待手动确认".into());
        for saved in &self.displays {
            let live = current.iter().find(|d| saved.same_name(d)).ok_or_else(|| {
                PlatformError::Other(format!("等待显示器 {} 重新连接", saved.device_name))
            })?;
            if !saved.same_device(live) {
                return Err(changed());
            }
            if !saved.matches(live) {
                // YQdesk only configures a virtual output. Leave independent
                // physical changes, including local primary-screen changes, alone.
                if !self
                    .session_output
                    .as_ref()
                    .is_some_and(|d| d.matches(live))
                {
                    return Err(changed());
                }
                plan.restore.push(saved);
            }
        }

        if self.vdd_mounted_by_session {
            if let Some(owned) = &self.session_output {
                if let Some(live) = current.iter().find(|d| owned.same_name(d)) {
                    if !owned.matches(live) {
                        return Err(changed());
                    }
                    plan.detach = Some(owned);
                } else if current.iter().any(|d| {
                    d.monitor_path
                        .as_ref()
                        .zip(owned.monitor_path.as_ref())
                        .is_some_and(|(id, path)| id.eq_ignore_ascii_case(path))
                }) {
                    return Err(changed());
                }
            } else if current
                .iter()
                .any(|d| d.is_virtual && !self.displays.iter().any(|s| s.same_name(d)))
            {
                // Legacy or interrupted activation. We have no ownership proof.
                return Err(changed());
            }
        }
        Ok(plan)
    }
}

pub(super) fn restore_verified(
    backend: &mut dyn VirtualDisplayBackend,
    record: &DisplayRecoveryRecord,
) -> Result<(), PlatformError> {
    record.validate()?;
    backend.restore_display_modes(record)?;
    let live = backend.capture_original_modes()?;
    let pending = record.plan(&live)?;
    let sole_headless_virtual = record.displays.is_empty()
        && live.len() == 1
        && pending.restore.is_empty()
        && pending.detach.is_some();
    if !pending.restore.is_empty() || (pending.detach.is_some() && !sole_headless_virtual) {
        return Err(PlatformError::Other(
            "显示器布局回读未通过，已保留恢复记录".into(),
        ));
    }
    Ok(())
}
