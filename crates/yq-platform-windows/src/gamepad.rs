//! Windows XInput controller polling and virtual gamepad injection.
//!
//! - [`XInputPoller`] dynamically loads `xinput1_4.dll` (falling back to
//!   `xinput9_1_0.dll`) via `LoadLibraryW` + `GetProcAddress("XInputGetState")`,
//!   requiring zero static `.lib` dependency and returning empty/inactive
//!   cleanly when XInput is unavailable.
//! - [`WinGamepadInjector`] implements [`GamepadInjector`], enforces
//!   `pad_index < MAX_GAMEPADS` (`4`), probes optional `ViGEmClient.dll`
//!   dynamically, and falls back cleanly to an in-memory virtual backend when
//!   `ViGEmClient.dll` or the ViGEmBus driver is absent.

use core::ffi::c_void;

use windows::Win32::Foundation::{ERROR_SUCCESS, FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCWSTR, s, w};

use yq_core::gamepad::{GamepadInjector, GamepadSnapshot, MAX_GAMEPADS};
use yq_core::platform::PlatformError;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

/// Controller-side dynamic XInput poller (`xinput1_4.dll` -> `xinput9_1_0.dll`).
pub struct XInputPoller {
    module: Option<HMODULE>,
    get_state: Option<XInputGetStateFn>,
    dll_name: Option<&'static str>,
}

// SAFETY: `HMODULE` and `XInputGetState` are process-wide OS primitives and
// `XInputGetState` is thread-safe across slots.
unsafe impl Send for XInputPoller {}
unsafe impl Sync for XInputPoller {}

impl Default for XInputPoller {
    fn default() -> Self {
        Self::new()
    }
}

impl XInputPoller {
    /// Dynamically loads `xinput1_4.dll` (falling back to `xinput9_1_0.dll`).
    /// Returns an inactive poller without failing if neither DLL is available.
    pub fn new() -> Self {
        for (wide_name, label) in [
            (w!("xinput1_4.dll"), "xinput1_4.dll"),
            (w!("xinput9_1_0.dll"), "xinput9_1_0.dll"),
        ] {
            if let Some(loaded) = Self::try_load(wide_name, label) {
                return loaded;
            }
        }
        Self::inactive()
    }

    /// Constructs an inactive poller (no XInput DLL loaded).
    pub const fn inactive() -> Self {
        Self {
            module: None,
            get_state: None,
            dll_name: None,
        }
    }

    fn try_load(wide_name: PCWSTR, label: &'static str) -> Option<Self> {
        // SAFETY: `LoadLibraryW` and `GetProcAddress` are standard Win32 dynamic
        // loader calls on constant NUL-terminated strings; on failure `module`
        // is freed before returning `None`.
        unsafe {
            let Ok(module) = LoadLibraryExW(wide_name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
                return None;
            };
            let Some(proc) = GetProcAddress(module, s!("XInputGetState")) else {
                let _ = FreeLibrary(module);
                return None;
            };
            let get_state =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, XInputGetStateFn>(proc);
            Some(Self {
                module: Some(module),
                get_state: Some(get_state),
                dll_name: Some(label),
            })
        }
    }

    pub fn is_available(&self) -> bool {
        self.get_state.is_some()
    }

    pub fn dll_name(&self) -> Option<&'static str> {
        self.dll_name
    }

    /// Polls one XInput slot (`0..MAX_GAMEPADS`). Returns `None` when
    /// `pad_index >= 4`, XInput is absent, or the slot is disconnected.
    pub fn poll_slot(&self, pad_index: u8) -> Option<GamepadSnapshot> {
        if pad_index >= MAX_GAMEPADS {
            return None;
        }
        let get_state = self.get_state?;
        let mut state = XInputState::default();
        // SAFETY: `state` is a valid stack-allocated `XINPUT_STATE` out-param.
        let rc = unsafe { get_state(u32::from(pad_index), &mut state) };
        if rc != ERROR_SUCCESS.0 {
            return None;
        }
        Some(GamepadSnapshot {
            pad_index,
            buttons: state.gamepad.w_buttons,
            left_trigger: state.gamepad.b_left_trigger,
            right_trigger: state.gamepad.b_right_trigger,
            thumb_lx: state.gamepad.s_thumb_lx,
            thumb_ly: state.gamepad.s_thumb_ly,
            thumb_rx: state.gamepad.s_thumb_rx,
            thumb_ry: state.gamepad.s_thumb_ry,
        })
    }

    /// Polls all 4 XInput slots and returns connected snapshots in slot order.
    pub fn poll_all(&self) -> Vec<GamepadSnapshot> {
        (0..MAX_GAMEPADS)
            .filter_map(|idx| self.poll_slot(idx))
            .collect()
    }
}

impl Drop for XInputPoller {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: `module` came from `LoadLibraryW` owned exclusively by `self`.
            unsafe {
                let _ = FreeLibrary(module);
            }
        }
    }
}

const VIGEM_ERROR_NONE: u32 = 0x2000_0000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XusbReport {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

impl From<&GamepadSnapshot> for XusbReport {
    fn from(s: &GamepadSnapshot) -> Self {
        Self {
            w_buttons: s.buttons,
            b_left_trigger: s.left_trigger,
            b_right_trigger: s.right_trigger,
            s_thumb_lx: s.thumb_lx,
            s_thumb_ly: s.thumb_ly,
            s_thumb_rx: s.thumb_rx,
            s_thumb_ry: s.thumb_ry,
        }
    }
}

type VigemAllocFn = unsafe extern "C" fn() -> *mut c_void;
type VigemFreeFn = unsafe extern "C" fn(*mut c_void);
type VigemConnectFn = unsafe extern "C" fn(*mut c_void) -> u32;
type VigemDisconnectFn = unsafe extern "C" fn(*mut c_void);
type VigemTargetX360AllocFn = unsafe extern "C" fn() -> *mut c_void;
type VigemTargetFreeFn = unsafe extern "C" fn(*mut c_void);
type VigemTargetAddFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type VigemTargetRemoveFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type VigemTargetX360UpdateFn = unsafe extern "C" fn(*mut c_void, *mut c_void, XusbReport) -> u32;

struct VigemApi {
    module: HMODULE,
    free: VigemFreeFn,
    disconnect: VigemDisconnectFn,
    target_x360_alloc: VigemTargetX360AllocFn,
    target_free: VigemTargetFreeFn,
    target_add: VigemTargetAddFn,
    target_remove: VigemTargetRemoveFn,
    target_x360_update: VigemTargetX360UpdateFn,
}

struct VigemBackend {
    api: VigemApi,
    client: *mut c_void,
    targets: [Option<*mut c_void>; MAX_GAMEPADS as usize],
}

impl VigemBackend {
    fn try_connect() -> Result<Self, String> {
        unsafe {
            let Ok(module) =
                LoadLibraryExW(w!("ViGEmClient.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return Err("ViGEmClient.dll not found; using virtual fallback".into());
            };
            macro_rules! load_sym {
                ($sym:expr, $ty:ty) => {
                    match GetProcAddress(module, $sym) {
                        Some(p) => {
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(p)
                        }
                        None => {
                            let _ = FreeLibrary(module);
                            return Err(format!(
                                "ViGEmClient.dll missing symbol {}; using virtual fallback",
                                stringify!($sym)
                            ));
                        }
                    }
                };
            }
            let alloc: VigemAllocFn = load_sym!(s!("vigem_alloc"), VigemAllocFn);
            let free: VigemFreeFn = load_sym!(s!("vigem_free"), VigemFreeFn);
            let connect: VigemConnectFn = load_sym!(s!("vigem_connect"), VigemConnectFn);
            let disconnect: VigemDisconnectFn =
                load_sym!(s!("vigem_disconnect"), VigemDisconnectFn);
            let target_x360_alloc: VigemTargetX360AllocFn =
                load_sym!(s!("vigem_target_x360_alloc"), VigemTargetX360AllocFn);
            let target_free: VigemTargetFreeFn =
                load_sym!(s!("vigem_target_free"), VigemTargetFreeFn);
            let target_add: VigemTargetAddFn = load_sym!(s!("vigem_target_add"), VigemTargetAddFn);
            let target_remove: VigemTargetRemoveFn =
                load_sym!(s!("vigem_target_remove"), VigemTargetRemoveFn);
            let target_x360_update: VigemTargetX360UpdateFn =
                load_sym!(s!("vigem_target_x360_update"), VigemTargetX360UpdateFn);

            let client = alloc();
            if client.is_null() {
                let _ = FreeLibrary(module);
                return Err("vigem_alloc returned null; using virtual fallback".into());
            }
            let rc = connect(client);
            if rc != VIGEM_ERROR_NONE {
                free(client);
                let _ = FreeLibrary(module);
                return Err(format!(
                    "ViGEmBus driver unavailable (vigem_connect=0x{rc:08X}); using virtual fallback"
                ));
            }
            Ok(Self {
                api: VigemApi {
                    module,
                    free,
                    disconnect,
                    target_x360_alloc,
                    target_free,
                    target_add,
                    target_remove,
                    target_x360_update,
                },
                client,
                targets: [None; MAX_GAMEPADS as usize],
            })
        }
    }

    fn ensure_target(&mut self, pad_index: u8) -> Result<*mut c_void, PlatformError> {
        let idx = usize::from(pad_index);
        if let Some(target) = self.targets[idx] {
            return Ok(target);
        }
        unsafe {
            let target = (self.api.target_x360_alloc)();
            if target.is_null() {
                return Err(PlatformError::Other(
                    "vigem_target_x360_alloc returned null".into(),
                ));
            }
            let rc = (self.api.target_add)(self.client, target);
            if rc != VIGEM_ERROR_NONE {
                (self.api.target_free)(target);
                return Err(PlatformError::Other(format!(
                    "vigem_target_add(pad={pad_index}) failed: 0x{rc:08X}"
                )));
            }
            self.targets[idx] = Some(target);
            Ok(target)
        }
    }

    fn update(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError> {
        let target = self.ensure_target(state.pad_index)?;
        let report = XusbReport::from(state);
        let rc = unsafe { (self.api.target_x360_update)(self.client, target, report) };
        if rc != VIGEM_ERROR_NONE {
            return Err(PlatformError::Other(format!(
                "vigem_target_x360_update(pad={}) failed: 0x{rc:08X}",
                state.pad_index
            )));
        }
        Ok(())
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        let neutral = XusbReport::default();
        let mut first_err: Option<PlatformError> = None;
        for (idx, slot) in self.targets.iter().enumerate() {
            if let Some(target) = *slot {
                let rc = unsafe { (self.api.target_x360_update)(self.client, target, neutral) };
                if rc != VIGEM_ERROR_NONE && first_err.is_none() {
                    first_err = Some(PlatformError::Other(format!(
                        "vigem_target_x360_update(neutral pad={idx}) failed: 0x{rc:08X}"
                    )));
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl Drop for VigemBackend {
    fn drop(&mut self) {
        unsafe {
            for slot in &mut self.targets {
                if let Some(target) = slot.take() {
                    let _ = (self.api.target_remove)(self.client, target);
                    (self.api.target_free)(target);
                }
            }
            (self.api.disconnect)(self.client);
            (self.api.free)(self.client);
            let _ = FreeLibrary(self.api.module);
        }
    }
}

/// In-memory virtual gamepad fallback used when ViGEmBus is absent.
struct VirtualFallbackBackend {
    reason: String,
}

enum Backend {
    Vigem(VigemBackend),
    Fallback(VirtualFallbackBackend),
}

fn neutral_slots() -> [GamepadSnapshot; MAX_GAMEPADS as usize] {
    [
        GamepadSnapshot::neutral(0).expect("slot 0 valid"),
        GamepadSnapshot::neutral(1).expect("slot 1 valid"),
        GamepadSnapshot::neutral(2).expect("slot 2 valid"),
        GamepadSnapshot::neutral(3).expect("slot 3 valid"),
    ]
}

/// Controlled-side virtual Xbox 360 gamepad injector.
///
/// Dynamically probes `ViGEmClient.dll`; when ViGEmBus is unavailable it falls
/// back cleanly to an in-memory virtual backend without failing session startup.
pub struct WinGamepadInjector {
    backend: Backend,
    slots: [GamepadSnapshot; MAX_GAMEPADS as usize],
}

// SAFETY: all access to `VigemBackend` raw handles is serialized through `&mut self`.
unsafe impl Send for WinGamepadInjector {}

impl Default for WinGamepadInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl WinGamepadInjector {
    /// Creates a new injector, probing `ViGEmClient.dll` dynamically and
    /// falling back cleanly when ViGEmBus is absent.
    pub fn new() -> Self {
        match VigemBackend::try_connect() {
            Ok(vigem) => Self {
                backend: Backend::Vigem(vigem),
                slots: neutral_slots(),
            },
            Err(reason) => {
                tracing::info!(reason = %reason, "using virtual gamepad fallback backend");
                Self::with_fallback(reason)
            }
        }
    }

    /// Creates a deterministic in-memory fallback injector (for tests or
    /// environments where ViGEm should not be probed).
    pub fn with_fallback(reason: impl Into<String>) -> Self {
        Self {
            backend: Backend::Fallback(VirtualFallbackBackend {
                reason: reason.into(),
            }),
            slots: neutral_slots(),
        }
    }

    /// Returns `("vigem" | "fallback", human_reason)`.
    pub fn backend_info(&self) -> (&'static str, String) {
        match &self.backend {
            Backend::Vigem(_) => ("vigem", "ViGEmBus virtual Xbox 360 driver active".into()),
            Backend::Fallback(f) => ("fallback", f.reason.clone()),
        }
    }

    /// Returns the last tracked state for `pad_index`, or `None` if out of range.
    pub fn last_state(&self, pad_index: u8) -> Option<GamepadSnapshot> {
        self.slots.get(usize::from(pad_index)).copied()
    }
}

impl GamepadInjector for WinGamepadInjector {
    fn inject_gamepad(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError> {
        if state.pad_index >= MAX_GAMEPADS {
            return Err(PlatformError::Other(format!(
                "gamepad pad_index {} out of range (expected < {MAX_GAMEPADS})",
                state.pad_index
            )));
        }
        if let Backend::Vigem(vigem) = &mut self.backend {
            vigem.update(state)?;
        }
        self.slots[usize::from(state.pad_index)] = *state;
        Ok(())
    }

    fn release_all_gamepads(&mut self) -> Result<(), PlatformError> {
        self.slots = neutral_slots();
        if let Backend::Vigem(vigem) = &mut self.backend {
            vigem.release_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::gamepad::{A, LEFT_SHOULDER};

    #[test]
    fn injector_rejects_out_of_range_pad_index() {
        let mut inj = WinGamepadInjector::with_fallback("test fallback");
        let bad = GamepadSnapshot {
            pad_index: MAX_GAMEPADS,
            buttons: A,
            ..GamepadSnapshot::NEUTRAL
        };
        let err = inj.inject_gamepad(&bad).unwrap_err();
        assert!(err.to_string().contains("out of range"), "got {err}");
        assert!(inj.last_state(MAX_GAMEPADS).is_none());
    }

    #[test]
    fn fallback_injector_tracks_state_and_resets_all_four_slots() {
        let mut inj = WinGamepadInjector::with_fallback("ViGEmClient.dll not installed");
        assert_eq!(
            inj.backend_info(),
            ("fallback", "ViGEmClient.dll not installed".to_string())
        );

        let s0 = GamepadSnapshot {
            pad_index: 0,
            buttons: A | LEFT_SHOULDER,
            left_trigger: 200,
            right_trigger: 64,
            thumb_lx: -16384,
            thumb_ly: 12000,
            thumb_rx: 500,
            thumb_ry: -900,
        };
        let s3 = GamepadSnapshot {
            pad_index: 3,
            buttons: yq_core::gamepad::START,
            ..GamepadSnapshot::NEUTRAL
        };
        inj.inject_gamepad(&s0).unwrap();
        inj.inject_gamepad(&s3).unwrap();
        assert_eq!(inj.last_state(0), Some(s0));
        assert_eq!(inj.last_state(3), Some(s3));

        inj.release_all_gamepads().unwrap();
        for idx in 0..MAX_GAMEPADS {
            let slot = inj.last_state(idx).expect("valid slot");
            assert_eq!(slot.pad_index, idx);
            assert!(slot.is_neutral());
        }
    }

    #[test]
    fn xinput_poller_rejects_out_of_bounds_and_handles_inactive_cleanly() {
        let inactive = XInputPoller::inactive();
        assert!(!inactive.is_available());
        assert_eq!(inactive.dll_name(), None);
        assert_eq!(inactive.poll_slot(0), None);
        assert!(inactive.poll_all().is_empty());

        let poller = XInputPoller::new();
        assert_eq!(poller.poll_slot(MAX_GAMEPADS), None);
        assert_eq!(poller.poll_slot(255), None);
        let all = poller.poll_all();
        assert!(all.len() <= usize::from(MAX_GAMEPADS));
        for snap in all {
            assert!(snap.pad_index < MAX_GAMEPADS);
        }
    }
}
