//! The controlled machine's speaker mute on the [`SpeakerMute`] trait:
//! `IAudioEndpointVolume` on the default render endpoint.
//!
//! Grant and restore are the session's business, not this control's: the
//! controller only sends a mute request to a session holding the CONTROL
//! grant (the receiver-side permission check lives in the app wiring, and
//! the session records the original mute state before its first mute and
//! restores it on the way out - `MuteGuard` in the controlled side's audio
//! block, so a dropped session never leaves the machine silent). This type
//! only executes the two calls, `SetMute`/`GetMute`, and reports every
//! `HRESULT` as a typed error: a device that vanished under the endpoint
//! volume interface is [`PlatformError::DeviceLost`], everything else
//! [`PlatformError::Other`] - never a panic.

use std::ptr;

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use yq_core::platform::{PlatformError, SpeakerMute};

use crate::audio_capture::wasapi_error;

/// The endpoint volume control of the machine's default render endpoint.
pub struct EndpointMute {
    volume: IAudioEndpointVolume,
}

// SAFETY: `IAudioEndpointVolume` is an agile (free-threaded) COM interface
// activated in the MTA: no field is bound to a thread or apartment, so
// moving the control between threads is sound (the session's mute guard
// owns it wherever it runs; `ensure_mta` re-joins any caller).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mute_type_is_send() {
        // The trait demands Send so the session's mute guard can own the
        // control across the task's threads; the COM wrapper must satisfy
        // it statically. This is a compile-time check with a value to keep
        // clippy honest.
        fn assert_send<T: Send>() {}
        assert_send::<EndpointMute>();
    }
}
