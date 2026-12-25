//! Shared Media Foundation helpers used by both `encoder.rs` and `decoder.rs`.

use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MF_E_DXGI_VIDEO_DEVICE_LOCKED, MF_E_VIDEO_DEVICE_LOCKED, MFCreateAttributes,
    MFMediaType_Video, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_HEVC,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HRESULT, PWSTR};
use yq_core::platform::PlatformError;
use yq_core::protocol::Codec;

use crate::gpu::Gpu;

/// Maps a Windows error onto [`PlatformError`]: a lost GPU device (TDR,
/// desktop switch, driver reset) is [`PlatformError::SessionUnavailable`],
/// everything else is [`PlatformError::Other`].
pub(crate) fn map_mf_err(context: &str, err: windows::core::Error) -> PlatformError {
    if is_device_lost(err.code()) {
        PlatformError::SessionUnavailable(format!("{context}: {err}"))
    } else {
        PlatformError::Other(format!("{context}: {err}"))
    }
}

pub(crate) fn is_device_lost(code: HRESULT) -> bool {
    code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DEVICE_RESET
        || code == MF_E_VIDEO_DEVICE_LOCKED
        || code == MF_E_DXGI_VIDEO_DEVICE_LOCKED
}

/// Elementary-stream GUID for `codec` (used by hardware MF encoder output
/// and decoder input). [`Codec::Yuv444`] runs through the dedicated lossless
/// YCoCg-R pipeline (`crate::true_color`) rather than Media Foundation MFTs.
pub(crate) fn coded_subtype(codec: Codec) -> Result<GUID, PlatformError> {
    match codec {
        Codec::H264 => Ok(MFVideoFormat_H264),
        Codec::Hevc => Ok(MFVideoFormat_HEVC),
        Codec::Av1 => Ok(MFVideoFormat_AV1),
        Codec::Yuv444 => Err(PlatformError::Unsupported(
            "Codec::Yuv444 uses software YCoCg-R pipeline, not Media Foundation".into(),
        )),
    }
}

pub(crate) fn pack_two32(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | u64::from(low)
}

/// Reads an MFT's friendly name safely. `GetAllocatedString`'s `pcchLength`
/// excludes the terminating NUL, so all `len` UTF-16 code units are kept.
pub(crate) fn friendly_name(activation: &IMFActivate, fallback: &str) -> String {
    unsafe {
        let mut pwstr = PWSTR::null();
        let mut len = 0u32;
        if activation
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pwstr, &mut len)
            .is_err()
            || pwstr.0.is_null()
        {
            return fallback.to_string();
        }
        let chars = (len as usize).min(512);
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, chars));
        CoTaskMemFree(Some(pwstr.0.cast()));
        name
    }
}

/// Enumerates hardware MFTs in `category` on `gpu`'s adapter (filtered by
/// `MFT_ENUM_ADAPTER_LUID` via `MFTEnum2`), matching `input_subtype` ->
/// `output_subtype`.
///
/// The adapter attribute blob is exactly 8 bytes (the LUID) on current
/// Windows builds; anything else fails with `ERROR_INSUFFICIENT_BUFFER`.
pub(crate) fn enumerate_hardware_mfts_on_adapter(
    gpu: &Gpu,
    category: GUID,
    input_subtype: GUID,
    output_subtype: GUID,
) -> Result<Vec<IMFActivate>, PlatformError> {
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: input_subtype,
    };
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: output_subtype,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut attrs = None;
    unsafe {
        MFCreateAttributes(&mut attrs, 1).map_err(|e| map_mf_err("MFCreateAttributes", e))?;
    }
    let attrs = attrs.ok_or_else(|| {
        PlatformError::Other("MFCreateAttributes produced no attribute store".into())
    })?;
    let mut luid_blob = [0u8; 8];
    luid_blob[0..4].copy_from_slice(&gpu.adapter.AdapterLuid.LowPart.to_le_bytes());
    luid_blob[4..8].copy_from_slice(&gpu.adapter.AdapterLuid.HighPart.to_le_bytes());
    unsafe {
        attrs
            .SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid_blob)
            .map_err(|e| map_mf_err("set MFT_ENUM_ADAPTER_LUID", e))?;
    }
    let mut count = 0u32;
    // MFTEnum2 allocates the activation array itself (CoTaskMemAlloc); the
    // caller takes the references and frees the array with CoTaskMemFree.
    let mut activations: *mut Option<IMFActivate> = std::ptr::null_mut();
    unsafe {
        MFTEnum2(
            category,
            flags,
            Some(&input_type),
            Some(&output_type),
            Some(&attrs),
            &mut activations,
            &mut count,
        )
        .map_err(|e| map_mf_err("MFTEnum2", e))?;
        if activations.is_null() {
            return Ok(Vec::new());
        }
        let out = if count == 0 {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts(activations, count as usize);
            // MFTEnum2 hands out each IMFActivate already AddRef'd for the caller:
            // transfer that reference out of the array (ptr::read) instead of
            // cloning it, which would leak the reference held by the array slot
            // (CoTaskMemFree below frees only the array memory, not the COM refs).
            slice
                .iter()
                .filter_map(|slot| std::ptr::read(slot))
                .collect()
        };
        CoTaskMemFree(Some(activations.cast()));
        Ok(out)
    }
}
