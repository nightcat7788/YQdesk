//! Shared Media Foundation helpers used by both `encoder.rs` and `decoder.rs`.

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MF_E_DXGI_VIDEO_DEVICE_LOCKED, MF_E_VIDEO_DEVICE_LOCKED, MFCreateAttributes,
    MFMediaType_Video, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_HEVC,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, PWSTR};
use yq_core::platform::PlatformError;
use yq_core::protocol::Codec;

use crate::gpu::{Gpu, map_gpu_error};

/// A locked device can be retried. A reset requires a fresh device.
pub(crate) fn map_mf_err(context: &str, err: windows::core::Error) -> PlatformError {
    if err.code() == MF_E_VIDEO_DEVICE_LOCKED || err.code() == MF_E_DXGI_VIDEO_DEVICE_LOCKED {
        PlatformError::SessionUnavailable(format!("{context}: {err}"))
    } else {
        map_gpu_error(context, err)
    }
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

/// Respect an explicit clean-point decision, including FALSE. Some MFTs
/// omit the attribute entirely, in which case inspect the coded picture.
pub(crate) fn sample_is_keyframe(codec: Codec, data: &[u8], clean_point: Option<u32>) -> bool {
    clean_point.map_or_else(|| bitstream_is_keyframe(codec, data), |v| v != 0)
}

fn bitstream_is_keyframe(codec: Codec, data: &[u8]) -> bool {
    match codec {
        Codec::H264 | Codec::Hevc => annex_b_is_keyframe(codec, data),
        Codec::Av1 => av1_is_keyframe(data).unwrap_or(false),
        Codec::Yuv444 => false,
    }
}

/// Three- and four-byte Annex B start codes both end in 00 00 01.
/// Only the first coded slice decides. VPS/SPS/PPS can precede any picture.
fn annex_b_is_keyframe(codec: Codec, data: &[u8]) -> bool {
    for (i, prefix) in data.windows(3).enumerate() {
        if prefix != [0, 0, 1] {
            continue;
        }
        let Some((&header, rest)) = data[i + 3..].split_first() else {
            return false;
        };
        if header & 0x80 != 0 {
            return false;
        }
        if codec == Codec::H264 {
            match header & 0x1f {
                5 => return header & 0x60 != 0 && !rest.is_empty(), // IDR
                1..=4 | 19..=21 => return false,
                _ => continue,
            }
        }
        let nal_type = (header >> 1) & 0x3f;
        if nal_type <= 31 {
            // BLA, IDR or CRA, with a valid nuh_temporal_id_plus1.
            return matches!(nal_type, 16..=21) && rest.first().is_some_and(|b| b & 7 != 0);
        }
    }
    false
}

/// Read the first frame's uncompressed header from a low-overhead OBU
/// stream. A sequence header alone says nothing about refresh.
fn av1_is_keyframe(mut data: &[u8]) -> Option<bool> {
    let mut reduced_still = false;
    while !data.is_empty() {
        let (&header, mut rest) = data.split_first()?;
        if header & 0x81 != 0 {
            return None; // forbidden or reserved bit
        }
        if header & 0x04 != 0 {
            rest = rest.get(1..)?; // extension
        }
        let mut size = rest.len();
        if header & 0x02 != 0 {
            // OBU sizes are LEB128 with a maximum of eight bytes.
            let end = rest.iter().take(8).position(|b| b & 0x80 == 0)?;
            let mut value = 0u64;
            for (i, &byte) in rest[..=end].iter().enumerate() {
                value |= u64::from(byte & 0x7f) << (7 * i);
            }
            size = usize::try_from(value).ok()?;
            rest = &rest[end + 1..];
        }
        let payload = rest.get(..size)?;
        data = &rest[size..];
        match (header >> 3) & 0x0f {
            1 => {
                // still_picture and reduced_still_picture_header
                reduced_still = payload.first()? & 0x18 == 0x18;
            }
            3 | 6 => {
                // FRAME_HEADER or FRAME. Reduced still pictures infer a
                // displayed keyframe. Otherwise require show_existing_frame=0,
                // frame_type=KEY_FRAME and show_frame=1 to reset references.
                let first = payload.first()?;
                return Some(reduced_still || first & 0xf0 == 0x10);
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const H264_SPS_PPS_P: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x41, 0x9a,
    ];
    const H264_IDR: &[u8] = &[0, 0, 1, 0x65, 0x88];

    #[test]
    fn media_foundation_lock_is_transient_but_reset_is_fatal() {
        use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_RESET;

        let locked = map_mf_err("test", MF_E_DXGI_VIDEO_DEVICE_LOCKED.into());
        let reset = map_mf_err("test", DXGI_ERROR_DEVICE_RESET.into());
        assert!(matches!(locked, PlatformError::SessionUnavailable(_)));
        assert!(matches!(reset, PlatformError::DeviceLost(_)));
    }

    #[test]
    fn clean_point_metadata_takes_precedence_over_bitstream_fallback() {
        assert!(sample_is_keyframe(Codec::H264, H264_IDR, None));
        assert!(!sample_is_keyframe(Codec::H264, H264_IDR, Some(0)));
        assert!(sample_is_keyframe(Codec::H264, &[42], Some(1)));
    }

    #[test]
    fn repeated_parameter_sets_do_not_turn_dependent_pictures_into_keyframes() {
        assert!(!sample_is_keyframe(Codec::H264, H264_SPS_PPS_P, None));
        assert!(!bitstream_is_keyframe(Codec::H264, &H264_SPS_PPS_P[..11]));
        assert!(!bitstream_is_keyframe(Codec::H264, &[0, 0, 1, 0x65]));
        assert!(!bitstream_is_keyframe(
            Codec::Hevc,
            &[0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x02, 1]
        ));
        assert!(!bitstream_is_keyframe(Codec::Hevc, &[0, 0, 1, 0x26]));
    }

    #[tokio::test]
    async fn repeated_sps_after_a_gap_requests_an_idr_before_decoding_resumes() {
        use std::time::Duration;
        use yq_core::clock::monotonic_ns;
        use yq_core::media::recv::{ReceiverConfig, run_receiver};
        use yq_core::protocol::{ControlMessage, FLAG_KEYFRAME, FrameHeader};
        use yq_core::testutil::{FakeDecoder, FakePresenter, connected_pair, settle_clock};

        let (remote, controller) = connected_pair().await;
        settle_clock(&controller).await;
        let mut requests = remote.subscribe_control();
        let receiver = run_receiver(
            controller,
            FakeDecoder {
                delay: Duration::ZERO,
            },
            FakePresenter::default(),
            ReceiverConfig::default(),
        )
        .unwrap();
        // Frame 2 is missing. The repeated headers in frame 3 must not
        // let it bypass the receiver's keyframe request.
        for (seq, data) in [
            (0, H264_IDR),
            (1, H264_SPS_PPS_P),
            (3, H264_SPS_PPS_P),
            (4, H264_IDR),
        ] {
            let key = sample_is_keyframe(Codec::H264, data, None);
            let header = FrameHeader {
                seq,
                capture_ns: monotonic_ns(),
                codec: Codec::H264 as u8,
                flags: if key { FLAG_KEYFRAME } else { 0 },
                display_id: 0,
                width: 640,
                height: 480,
                payload_len: data.len() as u32,
            };
            let mut stream = remote.open_video(&header).await.unwrap();
            stream.write_payload(data).await.unwrap();
            stream.finish().unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                if seq == 3 {
                    loop {
                        if let ControlMessage::KeyframeRequest { after_seq: 1 } =
                            requests.recv().await.unwrap()
                        {
                            break;
                        }
                    }
                    assert!(receiver.drain_traces().is_empty());
                } else {
                    loop {
                        let traces = receiver.drain_traces();
                        if !traces.is_empty() {
                            assert_eq!(traces.len(), 1);
                            assert_eq!(traces[0].seq, seq);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("receiver stalled at frame {seq}"));
        }
        receiver.stop();
        receiver.join().await.unwrap();
    }

    #[test]
    fn bitstream_keyframe_detector_identifies_h264_hevc_av1() {
        assert!(bitstream_is_keyframe(
            Codec::H264,
            &[0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88]
        ));
        assert!(!bitstream_is_keyframe(
            Codec::H264,
            &[0, 0, 0, 1, 0x41, 0x9A]
        ));
        assert!(bitstream_is_keyframe(
            Codec::Hevc,
            &[0, 0, 0, 1, 0x26, 0x01]
        ));
        assert!(!bitstream_is_keyframe(
            Codec::Hevc,
            &[0, 0, 0, 1, 0x02, 0x01]
        ));
        // OBU_TEMPORAL_DELIMITER (type=2, has_size=1, size=0) + OBU_SEQUENCE_HEADER (type=1)
        assert!(!bitstream_is_keyframe(
            Codec::Av1,
            &[0x12, 0x00, 0x0A, 0x04, 0x00, 0x00, 0x00, 0x00]
        ));
        // A displayed key frame, a dependent frame after a sequence header,
        // a show-existing-frame and a truncated OBU.
        assert!(bitstream_is_keyframe(Codec::Av1, &[0x32, 0x01, 0x10]));
        assert!(bitstream_is_keyframe(Codec::Av1, &[0x1a, 0x01, 0x10]));
        assert!(!bitstream_is_keyframe(
            Codec::Av1,
            &[0x0a, 1, 0, 0x32, 0x01, 0x30]
        ));
        assert!(!bitstream_is_keyframe(Codec::Av1, &[0x32, 0x01, 0x80]));
        assert!(!bitstream_is_keyframe(Codec::Av1, &[0x32, 0x02, 0x10]));
        assert!(!bitstream_is_keyframe(Codec::Av1, &[0x32, 0x01, 0x00]));
    }
}
