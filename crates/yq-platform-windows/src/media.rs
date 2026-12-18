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

use yq_core::platform::{Capture, PlatformError};
use yq_core::protocol::Codec;

use crate::capture_dxgi::DxgiCapture;
use crate::capture_wgc::WgcCapture;
use crate::decoder::MfDecoder;
use crate::encoder::MfEncoder;
use crate::gpu::{Gpu, pick_render_gpu};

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
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = if wgc {
        Box::new(WgcCapture::new(&gpu, display_id)?)
    } else {
        Box::new(DxgiCapture::new(&gpu, display_id)?)
    };
    let encoder = MfEncoder::new(&gpu, codec, width, height, bitrate_kbps, gop)?;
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
