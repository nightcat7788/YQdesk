//! The controlled machine's speaker mute on the [`SpeakerMute`] trait
//! (`IAudioEndpointVolume` on the default render endpoint) plus the
//! reference-counted RAII [`SpeakerMuteCoordinator`] and `<data_dir>/mute_recovery.json`
//! crash self-healing helper.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use yq_core::platform::{PlatformError, SpeakerMute};

use crate::audio_capture::wasapi_error;

/// Recovery file persisted inside `<data_dir>` before muting system speakers so
/// an abnormal exit / crash can restore the user's pre-session speaker state on
/// the next `yq_ffi_init`.
pub const MUTE_RECOVERY_FILENAME: &str = "mute_recovery.json";
/// Maximum consecutive failed startup self-healing attempts before retiring a
/// permanently unrecoverable `mute_recovery.json`.
pub const MUTE_RECOVERY_MAX_ATTEMPTS: u32 = 5;

/// Independent reasons capable of holding the controlled machine's speakers muted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MuteReason {
    /// Controller requested `ControlMessage::SetSpeakerMute { muted: true, .. }`.
    Remote,
    /// Controlled-side privacy curtain is active.
    Privacy,
}

impl MuteReason {
    const fn bit(self) -> u8 {
        match self {
            Self::Remote => 1 << 0,
            Self::Privacy => 1 << 1,
        }
    }
}

/// On-disk JSON payload persisted in `<data_dir>/mute_recovery.json`
/// (`{"originalMuted": false}` / `{"originalMuted": true}` with optional
/// `"failedAttempts": N`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MuteRecoveryRecord {
    pub original_muted: bool,
    pub failed_attempts: u32,
}

impl MuteRecoveryRecord {
    pub fn to_json_bytes(self) -> Vec<u8> {
        if self.failed_attempts == 0 {
            if self.original_muted {
                br#"{"originalMuted":true}"#.to_vec()
            } else {
                br#"{"originalMuted":false}"#.to_vec()
            }
        } else {
            format!(
                r#"{{"originalMuted":{},"failedAttempts":{}}}"#,
                self.original_muted, self.failed_attempts
            )
            .into_bytes()
        }
    }

    pub fn from_json_str(raw: &str) -> Option<Self> {
        let inner = raw.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
        let mut original_muted: Option<bool> = None;
        let mut failed_attempts: u32 = 0;
        for part in inner.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (key, val) = trimmed.split_once(':')?;
            match key.trim() {
                r#""originalMuted""# => {
                    original_muted = match val.trim() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => return None,
                    };
                }
                r#""failedAttempts""# => {
                    failed_attempts = val.trim().parse::<u32>().ok()?;
                }
                _ => return None,
            }
        }
        Some(Self {
            original_muted: original_muted?,
            failed_attempts,
        })
    }
}

/// The endpoint volume control of the machine's default render endpoint.
pub struct EndpointMute {
    volume: IAudioEndpointVolume,
}

// SAFETY: `IAudioEndpointVolume` is an agile (free-threaded) COM interface
// activated in the MTA: no field is bound to a thread or apartment, so
// moving the control between threads is sound (`ensure_mta` re-joins any caller).
unsafe impl Send for EndpointMute {}

impl EndpointMute {
    /// Activates `IAudioEndpointVolume` on the default render endpoint.
    /// Fails with the real error when no usable audio device is there.
    pub fn new() -> Result<Self, PlatformError> {
        crate::encoder::ensure_mta();
        // SAFETY: plain COM construction and interface activation; every
        // HRESULT is checked and mapped onto a typed error, and the
        // interfaces are released by their RAII wrappers on drop.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|err| wasapi_error("mute enumerator", err))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|err| wasapi_error("mute default endpoint", err))?;
            let volume: IAudioEndpointVolume = device
                .Activate(CLSCTX_ALL, Some(ptr::null::<PROPVARIANT>()))
                .map_err(|err| wasapi_error("mute activate endpoint volume", err))?;
            Ok(Self { volume })
        }
    }
}

impl SpeakerMute for EndpointMute {
    fn get_muted(&self) -> Result<bool, PlatformError> {
        crate::encoder::ensure_mta();
        // SAFETY: a property read on the endpoint volume interface.
        let muted = unsafe {
            self.volume
                .GetMute()
                .map_err(|err| wasapi_error("mute get", err))?
        };
        Ok(muted.as_bool())
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), PlatformError> {
        crate::encoder::ensure_mta();
        // SAFETY: a property write on the endpoint volume interface; the
        // event context GUID is null (no subscriber event).
        unsafe {
            self.volume
                .SetMute(muted, ptr::null())
                .map_err(|err| wasapi_error("mute set", err))?;
        }
        Ok(())
    }
}

type MuteFactory = Box<dyn Fn() -> Result<Box<dyn SpeakerMute>, PlatformError> + Send + Sync>;

struct CoordinatorInner {
    device: Option<Box<dyn SpeakerMute>>,
    active_reasons: u8,
    original_muted: Option<bool>,
    restore_on_end: bool,
}

impl CoordinatorInner {
    fn ensure_device<'a>(
        &'a mut self,
        factory: &MuteFactory,
    ) -> Result<&'a mut dyn SpeakerMute, PlatformError> {
        if self.device.is_none() {
            self.device = Some(factory()?);
        }
        Ok(self.device.as_deref_mut().expect("device initialized"))
    }

    fn get_muted_with_retry(&mut self, factory: &MuteFactory) -> Result<bool, PlatformError> {
        match self.ensure_device(factory)?.get_muted() {
            Ok(muted) => Ok(muted),
            Err(PlatformError::DeviceLost(_)) => {
                self.device = None;
                self.ensure_device(factory)?.get_muted()
            }
            Err(err) => Err(err),
        }
    }

    fn set_muted_with_retry(
        &mut self,
        factory: &MuteFactory,
        muted: bool,
    ) -> Result<(), PlatformError> {
        match self.ensure_device(factory)?.set_muted(muted) {
            Ok(()) => Ok(()),
            Err(PlatformError::DeviceLost(_)) => {
                self.device = None;
                self.ensure_device(factory)?.set_muted(muted)
            }
            Err(err) => Err(err),
        }
    }
}

fn recovery_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MUTE_RECOVERY_FILENAME)
}

fn write_recovery_record(data_dir: &Path, record: MuteRecoveryRecord) -> Result<(), PlatformError> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| PlatformError::Other(format!("create mute recovery dir: {e}")))?;
    let payload = record.to_json_bytes();
    let final_path = recovery_file_path(data_dir);
    let tmp_path = data_dir.join("mute_recovery.json.tmp");

    let write_tmp = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&payload)?;
        f.sync_all()?;
        Ok(())
    })();

    match write_tmp {
        Ok(()) => {
            if std::fs::rename(&tmp_path, &final_path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                std::fs::write(&final_path, &payload)
                    .map_err(|e| PlatformError::Other(format!("write mute recovery: {e}")))?;
            }
        }
        Err(_) => {
            std::fs::write(&final_path, &payload)
                .map_err(|e| PlatformError::Other(format!("write mute recovery: {e}")))?;
        }
    }
    Ok(())
}

fn write_recovery_file(data_dir: &Path, original_muted: bool) -> Result<(), PlatformError> {
    write_recovery_record(
        data_dir,
        MuteRecoveryRecord {
            original_muted,
            failed_attempts: 0,
        },
    )
}

fn remove_recovery_file(data_dir: &Path) {
    let _ = std::fs::remove_file(recovery_file_path(data_dir));
    let _ = std::fs::remove_file(data_dir.join("mute_recovery.json.tmp"));
}

/// Thread-safe reference-counted coordinator unifying [`MuteReason::Remote`]
/// and [`MuteReason::Privacy`] so interleaved toggles or session disconnects
/// never trap the controlled machine's speakers in a muted state.
pub struct SpeakerMuteCoordinator {
    data_dir: PathBuf,
    factory: MuteFactory,
    inner: Mutex<CoordinatorInner>,
}

impl SpeakerMuteCoordinator {
    /// Creates a coordinator backed by Windows [`EndpointMute`] on the default
    /// render endpoint.
    pub fn new(data_dir: PathBuf) -> Self {
        Self::with_factory(data_dir, || {
            EndpointMute::new().map(|m| Box::new(m) as Box<dyn SpeakerMute>)
        })
    }

    /// Creates a coordinator with an already-constructed [`SpeakerMute`]
    /// implementation (primarily for deterministic unit testing).
    pub fn with_device(data_dir: PathBuf, device: Box<dyn SpeakerMute>) -> Self {
        Self {
            data_dir,
            factory: Box::new(|| Err(PlatformError::DeviceLost("injected device lost".into()))),
            inner: Mutex::new(CoordinatorInner {
                device: Some(device),
                active_reasons: 0,
                original_muted: None,
                restore_on_end: true,
            }),
        }
    }

    /// Creates a coordinator using a custom [`SpeakerMute`] factory.
    pub fn with_factory<F>(data_dir: PathBuf, factory: F) -> Self
    where
        F: Fn() -> Result<Box<dyn SpeakerMute>, PlatformError> + Send + Sync + 'static,
    {
        Self {
            data_dir,
            factory: Box::new(factory),
            inner: Mutex::new(CoordinatorInner {
                device: None,
                active_reasons: 0,
                original_muted: None,
                restore_on_end: true,
            }),
        }
    }

    /// Creates an RAII session guard whose `Drop` (or explicit
    /// [`SessionMuteGuard::restore_now`]) immediately restores `original_muted`
    /// and removes `mute_recovery.json` even while `Arc<SpeakerMuteCoordinator>`
    /// clones are still held by background tasks.
    pub fn session_guard(self: &Arc<Self>) -> SessionMuteGuard {
        SessionMuteGuard {
            coord: Arc::clone(self),
        }
    }

    /// Updates [`MuteReason::Remote`] along with its `restore_on_end` policy.
    pub fn set_remote_mute(&self, muted: bool, restore_on_end: bool) -> Result<(), PlatformError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.restore_on_end = restore_on_end;
        self.apply_reason_locked(&mut guard, MuteReason::Remote, muted)
    }

    /// Sets or clears an individual [`MuteReason`].
    pub fn set_muted(&self, reason: MuteReason, muted: bool) -> Result<(), PlatformError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.apply_reason_locked(&mut guard, reason, muted)
    }

    fn apply_reason_locked(
        &self,
        guard: &mut CoordinatorInner,
        reason: MuteReason,
        muted: bool,
    ) -> Result<(), PlatformError> {
        let bit = reason.bit();
        if muted {
            if guard.active_reasons == 0 {
                let orig = guard.get_muted_with_retry(&self.factory)?;
                // Persist recovery file BEFORE muting system speakers so a hard
                // crash at any point afterwards self-heals on next startup.
                write_recovery_file(&self.data_dir, orig)?;
                if let Err(err) = guard.set_muted_with_retry(&self.factory, true) {
                    remove_recovery_file(&self.data_dir);
                    return Err(err);
                }
                guard.original_muted = Some(orig);
                guard.active_reasons = bit;
            } else {
                guard.active_reasons |= bit;
            }
            Ok(())
        } else {
            if guard.active_reasons & bit == 0 {
                return Ok(());
            }
            let next = guard.active_reasons & !bit;
            if next != 0 {
                // Another reason is still holding the speakers muted.
                guard.active_reasons = next;
                return Ok(());
            }
            // All active mute reasons have cleared mid-session: restore
            // `original_muted` and remove `mute_recovery.json`.
            guard.active_reasons = 0;
            let orig = guard.original_muted.take();
            guard.restore_on_end = true;
            let res = if let Some(orig_val) = orig {
                guard.set_muted_with_retry(&self.factory, orig_val)
            } else {
                Ok(())
            };
            if res.is_ok() {
                remove_recovery_file(&self.data_dir);
            }
            res
        }
    }

    /// Idempotently clears all active mute reasons at session end, restoring
    /// `original_muted` when `restore_on_end` is enabled and deleting
    /// `mute_recovery.json`.
    pub fn restore_and_clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let had_active = guard.active_reasons != 0 || guard.original_muted.is_some();
        guard.active_reasons = 0;
        let orig = guard.original_muted.take();
        let should_restore = guard.restore_on_end;
        guard.restore_on_end = true;
        if had_active {
            let mut restore_ok = true;
            if should_restore
                && let Some(orig_val) = orig
                && let Err(err) = guard.set_muted_with_retry(&self.factory, orig_val)
            {
                restore_ok = false;
                tracing::warn!(
                    error = %err,
                    "会话结束恢复被控端扬声器音量状态失败，保留 mute_recovery.json 待下次启动自愈"
                );
            }
            if restore_ok {
                remove_recovery_file(&self.data_dir);
            }
        }
    }
}

impl Drop for SpeakerMuteCoordinator {
    fn drop(&mut self) {
        self.restore_and_clear();
    }
}

/// Session-scoped RAII guard ensuring speaker mute restoration runs immediately
/// when a controlled session exits (prior to slow background task `join`s).
pub struct SessionMuteGuard {
    coord: Arc<SpeakerMuteCoordinator>,
}

impl SessionMuteGuard {
    /// Immediately restores speaker mute state and removes `mute_recovery.json`.
    /// Subsequent calls (including `Drop`) are no-ops.
    pub fn restore_now(&self) {
        self.coord.restore_and_clear();
    }
}

impl Drop for SessionMuteGuard {
    fn drop(&mut self) {
        self.coord.restore_and_clear();
    }
}

/// Checks `<data_dir>/mute_recovery.json` on startup and restores the original
/// system speaker mute state if a previous session crashed while muted.
pub fn recover_stale_mute(data_dir: &Path) -> bool {
    recover_stale_mute_with(data_dir, || {
        EndpointMute::new().map(|m| Box::new(m) as Box<dyn SpeakerMute>)
    })
}

/// Testable core of [`recover_stale_mute`] accepting an injectable
/// [`SpeakerMute`] constructor.
pub fn recover_stale_mute_with<F>(data_dir: &Path, open_device: F) -> bool
where
    F: FnOnce() -> Result<Box<dyn SpeakerMute>, PlatformError>,
{
    let path = recovery_file_path(data_dir);
    if !path.exists() {
        return false;
    }
    match std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| MuteRecoveryRecord::from_json_str(&raw))
    {
        Some(mut record) => {
            let outcome = open_device().and_then(|mut dev| dev.set_muted(record.original_muted));
            match outcome {
                Ok(()) => {
                    tracing::info!(
                        original_muted = record.original_muted,
                        "检测到残留 mute_recovery.json，已自愈恢复扬声器静音状态"
                    );
                    remove_recovery_file(data_dir);
                    true
                }
                Err(err) => {
                    record.failed_attempts = record.failed_attempts.saturating_add(1);
                    if record.failed_attempts >= MUTE_RECOVERY_MAX_ATTEMPTS {
                        tracing::warn!(
                            error = %err,
                            attempts = record.failed_attempts,
                            "执行 mute_recovery.json 扬声器静音自愈超过重试上限，已清理残留文件"
                        );
                        remove_recovery_file(data_dir);
                        true
                    } else {
                        tracing::warn!(
                            error = %err,
                            attempts = record.failed_attempts,
                            "执行 mute_recovery.json 扬声器静音自愈失败，保留恢复文件以待重试"
                        );
                        let _ = write_recovery_record(data_dir, record);
                        false
                    }
                }
            }
        }
        None => {
            tracing::warn!("检测到损坏的 mute_recovery.json，已自动清理");
            remove_recovery_file(data_dir);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeAudioState {
        muted: bool,
        set_calls: Vec<bool>,
        recovery_existed_before_mute: bool,
    }

    struct FakeSpeakerMute {
        state: Arc<Mutex<FakeAudioState>>,
        recovery_path: PathBuf,
    }

    impl FakeSpeakerMute {
        fn new(initial_muted: bool, recovery_path: PathBuf) -> (Self, Arc<Mutex<FakeAudioState>>) {
            let state = Arc::new(Mutex::new(FakeAudioState {
                muted: initial_muted,
                set_calls: Vec::new(),
                recovery_existed_before_mute: false,
            }));
            (
                Self {
                    state: Arc::clone(&state),
                    recovery_path,
                },
                state,
            )
        }
    }

    impl SpeakerMute for FakeSpeakerMute {
        fn get_muted(&self) -> Result<bool, PlatformError> {
            Ok(self.state.lock().unwrap().muted)
        }

        fn set_muted(&mut self, muted: bool) -> Result<(), PlatformError> {
            let mut guard = self.state.lock().unwrap();
            if muted
                && self.recovery_path.exists()
                && let Ok(raw) = std::fs::read_to_string(&self.recovery_path)
                && MuteRecoveryRecord::from_json_str(&raw).is_some()
            {
                guard.recovery_existed_before_mute = true;
            }
            guard.muted = muted;
            guard.set_calls.push(muted);
            Ok(())
        }
    }

    #[test]
    fn the_mute_type_is_send() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<EndpointMute>();
        assert_send::<SpeakerMuteCoordinator>();
        assert_sync::<SpeakerMuteCoordinator>();
    }

    #[test]
    fn cross_toggling_privacy_and_remote_mute_writes_recovery_first_and_never_locks_muted() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = dir.path().join(MUTE_RECOVERY_FILENAME);
        let (fake, state) = FakeSpeakerMute::new(false, rec_path.clone());
        let coord = SpeakerMuteCoordinator::with_device(dir.path().to_path_buf(), Box::new(fake));

        // 1. Remote mute ON: must persist mute_recovery.json BEFORE set_muted(true).
        coord.set_remote_mute(true, true).unwrap();
        assert!(state.lock().unwrap().muted);
        assert!(state.lock().unwrap().recovery_existed_before_mute);
        let record =
            MuteRecoveryRecord::from_json_str(&std::fs::read_to_string(&rec_path).unwrap())
                .unwrap();
        assert!(!record.original_muted);

        // 2. Privacy curtain ON while remote mute already active: keeps originalMuted = false!
        coord.set_muted(MuteReason::Privacy, true).unwrap();
        assert!(state.lock().unwrap().muted);
        let record2 =
            MuteRecoveryRecord::from_json_str(&std::fs::read_to_string(&rec_path).unwrap())
                .unwrap();
        assert!(!record2.original_muted);

        // 3. Remote mute OFF while privacy still ON: speakers MUST remain muted!
        coord.set_remote_mute(false, true).unwrap();
        assert!(state.lock().unwrap().muted);
        assert!(rec_path.exists());

        // 4. Privacy OFF: all reasons cleared -> restores originalMuted (false) & deletes recovery file!
        coord.set_muted(MuteReason::Privacy, false).unwrap();
        assert!(!state.lock().unwrap().muted);
        assert!(!rec_path.exists());

        // 5. Reverse interleaving: Privacy ON -> Remote ON -> Privacy OFF -> Remote OFF.
        coord.set_muted(MuteReason::Privacy, true).unwrap();
        assert!(state.lock().unwrap().muted);
        coord.set_remote_mute(true, true).unwrap();
        coord.set_muted(MuteReason::Privacy, false).unwrap();
        assert!(state.lock().unwrap().muted);
        assert!(rec_path.exists());
        coord.set_remote_mute(false, true).unwrap();
        assert!(!state.lock().unwrap().muted);
        assert!(!rec_path.exists());
    }

    #[test]
    fn drop_session_guard_and_stale_recovery_self_heal_speakers_reliably() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = dir.path().join(MUTE_RECOVERY_FILENAME);

        // Case 1: SessionMuteGuard drops BEFORE background Arc clone drops -> restores immediately!
        {
            let (fake, state) = FakeSpeakerMute::new(false, rec_path.clone());
            let coord = Arc::new(SpeakerMuteCoordinator::with_device(
                dir.path().to_path_buf(),
                Box::new(fake),
            ));
            let session_guard = coord.session_guard();
            let bg_clone = Arc::clone(&coord);
            coord.set_muted(MuteReason::Privacy, true).unwrap();
            bg_clone.set_remote_mute(true, true).unwrap();
            assert!(state.lock().unwrap().muted);
            assert!(rec_path.exists());

            // Dropping session_guard restores immediately even while bg_clone lives!
            drop(session_guard);
            assert!(!state.lock().unwrap().muted);
            assert!(!rec_path.exists());
            let calls_after_guard = state.lock().unwrap().set_calls.len();

            // Dropping remaining Arcs is a clean idempotent no-op.
            drop(bg_clone);
            drop(coord);
            assert_eq!(state.lock().unwrap().set_calls.len(), calls_after_guard);
        }

        // Case 2: Originally muted machine (originalMuted: true) stays muted on restore.
        {
            let (fake, state) = FakeSpeakerMute::new(true, rec_path.clone());
            let coord =
                SpeakerMuteCoordinator::with_device(dir.path().to_path_buf(), Box::new(fake));
            coord.set_muted(MuteReason::Privacy, true).unwrap();
            let record =
                MuteRecoveryRecord::from_json_str(&std::fs::read_to_string(&rec_path).unwrap())
                    .unwrap();
            assert!(record.original_muted);
            coord.set_muted(MuteReason::Privacy, false).unwrap();
            assert!(state.lock().unwrap().muted);
            assert!(!rec_path.exists());
        }

        // Case 3: restore_on_end = false leaves muted at session end while deleting recovery file.
        {
            let (fake, state) = FakeSpeakerMute::new(false, rec_path.clone());
            let coord =
                SpeakerMuteCoordinator::with_device(dir.path().to_path_buf(), Box::new(fake));
            coord.set_remote_mute(true, false).unwrap();
            assert!(state.lock().unwrap().muted);
            drop(coord);
            assert!(state.lock().unwrap().muted);
            assert!(!rec_path.exists());
        }

        // Case 4: Simulated process crash left stale mute_recovery.json on disk.
        assert!(!recover_stale_mute_with(dir.path(), || {
            panic!("must not open audio device when no recovery file exists")
        }));
        std::fs::write(&rec_path, r#"{"originalMuted":false}"#).unwrap();
        let (fake2, state2) = FakeSpeakerMute::new(true, rec_path.clone());
        let recovered = recover_stale_mute_with(dir.path(), || Ok(Box::new(fake2)));
        assert!(recovered);
        assert!(!state2.lock().unwrap().muted);
        assert!(!rec_path.exists());
    }

    #[test]
    fn stale_mute_recovery_keeps_file_on_transient_err_and_deletes_on_ok_corrupt_or_cap() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = dir.path().join(MUTE_RECOVERY_FILENAME);
        std::fs::write(&rec_path, r#"{"originalMuted":false}"#).unwrap();

        // 1. Transient open/set failure keeps mute_recovery.json on disk.
        assert!(!recover_stale_mute_with(dir.path(), || {
            Err(PlatformError::DeviceLost("audio endpoint busy".into()))
        }));
        assert!(
            rec_path.exists(),
            "transient error must keep mute_recovery.json"
        );
        let parsed =
            MuteRecoveryRecord::from_json_str(&std::fs::read_to_string(&rec_path).unwrap())
                .unwrap();
        assert!(!parsed.original_muted);
        assert_eq!(parsed.failed_attempts, 1);

        // 2. Next attempt succeeds -> restores and deletes mute_recovery.json.
        let (fake_ok, state_ok) = FakeSpeakerMute::new(true, rec_path.clone());
        assert!(recover_stale_mute_with(dir.path(), || Ok(Box::new(
            fake_ok
        ))));
        assert!(!state_ok.lock().unwrap().muted);
        assert!(!rec_path.exists());

        // 3. Corrupt JSON is deleted without invoking device.
        std::fs::write(&rec_path, b"not-json").unwrap();
        assert!(recover_stale_mute_with(dir.path(), || {
            panic!("corrupt json must not open audio device")
        }));
        assert!(!rec_path.exists());

        // 4. Exceeding MUTE_RECOVERY_MAX_ATTEMPTS retires the stale file.
        std::fs::write(&rec_path, r#"{"originalMuted":false}"#).unwrap();
        for _ in 1..MUTE_RECOVERY_MAX_ATTEMPTS {
            assert!(!recover_stale_mute_with(dir.path(), || {
                Err(PlatformError::Other("transient".into()))
            }));
            assert!(rec_path.exists());
        }
        assert!(recover_stale_mute_with(dir.path(), || {
            Err(PlatformError::Other("transient".into()))
        }));
        assert!(!rec_path.exists());
    }
}
