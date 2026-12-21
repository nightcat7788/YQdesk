//! Assembles the real Windows media hardware behind the [`yq_core::platform`]
//! traits: one call per side builds everything a pipeline needs.
//!
//! Both constructors pick the render GPU once and build every component on
//! that same adapter — capture, BGRA→NV12 conversion and encoding on the
//! controlled side, decoding on the controller side — which is the
//! precondition for keeping the frames in GPU memory end to end. The Media
//! Foundation encoder/decoder join the MTA and start MF themselves; the
//! captures initialize their own COM apartment too, so callers need no COM
//! setup of their own.

use yq_core::platform::{Capture, PlatformError, RateControl};
use yq_core::protocol::Codec;

use crate::capture_dxgi::DxgiCapture;
use crate::capture_wgc::WgcCapture;
use crate::decoder::MfDecoder;
use crate::encoder::MfEncoder;
use crate::gpu::{Gpu, pick_render_gpu};
use crate::synth_capture::{SynthCapture, SynthDetail};

/// The controlled side's media hardware: the render [`Gpu`], the desktop
/// capture erased behind a trait object (`wgc` decides the concrete type),
/// and the hardware [`MfEncoder`].
pub struct ControlledMedia {
    pub gpu: Gpu,
    pub capture: Box<dyn Capture>,
    pub encoder: MfEncoder,
}

/// Builds the controlled side's capture and encoder on one adapter: picks
/// the render GPU once, creates a [`WgcCapture`] when `wgc` is true and a
/// [`DxgiCapture`] otherwise, and configures a hardware [`MfEncoder`] of
/// `codec` at `width` x `height`, `bitrate_kbps` CBR and `gop` GOP on that
/// same GPU. Sharing one `Gpu` is what keeps capture, conversion and
/// encoding on one graphics card (the zero-copy premise).
pub fn controlled_media(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        display_id,
        wgc,
        RateControl::default(),
    )
}

/// [`controlled_media`] with the rate-control mode made explicit (Task 4:
/// CBR pads cheap frames up to the constructed budget, UnconstrainedVBR
/// does not; neither holds rich content to the bitrate). The bench's
/// weak-net scenario is the caller (`--rc`); every other call site keeps
/// [`controlled_media`]'s CBR default.
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = if wgc {
        Box::new(WgcCapture::new(&gpu, display_id)?)
    } else {
        Box::new(DxgiCapture::new(&gpu, display_id)?)
    };
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}

/// Builds the controlled side's media for a synthetic source (plan C
/// Task 9): the encoder is exactly [`controlled_media`]'s; the "capture"
/// is a [`SynthCapture`] drawing deterministic `width x height` BGRA
/// frames at `fps` with `detail`'s entropy, on the same GPU as the
/// encoder. No desktop session and no window are involved: this is the
/// 4K path a machine without a 4K panel can still measure end to end
/// (design section 8, 验证硬件的限制). The reported display id is 0,
/// matching [`controlled_media`]'s DXGI default.
pub fn controlled_media_synth(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_synth_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        detail,
        fps,
        RateControl::default(),
    )
}

/// [`controlled_media_synth`] with the rate-control mode made explicit —
/// the same knob as [`controlled_media_with_rate_control`], for the same
/// caller (`--rc`).
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_synth_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = Box::new(SynthCapture::new(
        &gpu,
        u32::from(width),
        u32::from(height),
        fps,
        detail,
    )?);
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}

/// Builds the controller side's decode hardware on the *given* [`Gpu`]: a
/// hardware [`MfDecoder`] of `codec` at `width` x `height` bound to the
/// D3D11 device that `gpu` already carries.
///
/// Sharing the render `Gpu` with the UI thread is safe: the Slint side
/// only reads the adapter LUID from it (`create_wgpu_manual` creates its
/// own wgpu device on that adapter), so the window and the decoder end up
/// on one adapter and the controller holds one D3D11 device instead of
/// two.
pub fn controller_decoder_on(
    gpu: &Gpu,
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<MfDecoder, PlatformError> {
    MfDecoder::new(gpu, codec, width, height)
}

/// Picks the render GPU and builds the controller side's decode hardware
/// on it: see [`controller_decoder_on`].
pub fn controller_decoder(
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<(Gpu, MfDecoder), PlatformError> {
    let gpu = pick_render_gpu()?;
    let decoder = controller_decoder_on(&gpu, codec, width, height)?;
    Ok((gpu, decoder))
}

/// The size a pre-built controller decoder is built for ([`NOMINAL_DECODE_WIDTH`]
/// x [`NOMINAL_DECODE_HEIGHT`]) when the stream's real size is not known yet
/// (before the connect, no welcome message). The size is deliberately
/// **nominal**: since fix F7 (a) the decoder follows the stream — the output
/// type renegotiation on the first keyframe sets the real dimensions — so
/// only the *codec* has to match; the size never has to.
pub const NOMINAL_DECODE_WIDTH: u16 = 1920;
/// See [`NOMINAL_DECODE_WIDTH`].
pub const NOMINAL_DECODE_HEIGHT: u16 = 1080;

/// Builds the controller side's decode hardware ahead of the connect, at
/// the nominal size, on the *given* [`Gpu`] (see [`controller_decoder_on`]
/// for why sharing the render GPU is safe). This is [`controller_decoder_on`]
/// for H.264 at [`NOMINAL_DECODE_WIDTH`] x [`NOMINAL_DECODE_HEIGHT`]; the
/// renegotiation on the first keyframe sets the real dimensions.
///
/// What the pre-build buys: the first decoder of a process pays the
/// first-use MFT enumeration (146 + 40 ms on the start-up diagnostic's
/// machine) plus the D3D-manager attachment — several hundred milliseconds
/// that would otherwise land between the connect and the first frame.
/// Starting this build before the connect (while the window comes up)
/// takes it off that path. Whether the pre-built decoder can actually be
/// used for a session is [`can_reuse_prebuilt`]'s call.
pub fn controller_decoder_prebuilt(gpu: &Gpu) -> Result<MfDecoder, PlatformError> {
    controller_decoder_on(
        gpu,
        Codec::H264,
        NOMINAL_DECODE_WIDTH,
        NOMINAL_DECODE_HEIGHT,
    )
}

/// Whether the decoder built by [`controller_decoder_prebuilt`] can be used
/// for a session that negotiated `codec`: true for H.264 (the codec the
/// pre-built decoder is made for), false for every other codec — the caller
/// then builds at the negotiated codec and size as before, and drops the
/// pre-build.
pub fn can_reuse_prebuilt(codec: Codec) -> bool {
    codec == Codec::H264
}

#[cfg(test)]
mod tests {
    use super::can_reuse_prebuilt;
    use yq_core::protocol::Codec;

    #[test]
    fn can_reuse_prebuilt_is_true_only_for_h264() {
        // 预建解码器是按 H.264 建的：只有 H.264 能复用；其余编解码器必须
        // 按协商结果现建。
        assert!(can_reuse_prebuilt(Codec::H264));
        assert!(!can_reuse_prebuilt(Codec::Hevc));
        assert!(!can_reuse_prebuilt(Codec::Av1));
    }
}
