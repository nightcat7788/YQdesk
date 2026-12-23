//! Windows platform layer: screen capture, D3D12 interop, and the Slint UI shell.
//!
//! Every module declaration below must stay wrapped in `#[cfg(windows)]` so
//! this crate compiles as an empty crate on non-Windows targets.

#[cfg(windows)]
pub mod anim_window;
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
pub mod color;
#[cfg(windows)]
pub mod decoder;
#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod dpi;
#[cfg(windows)]
pub mod encoder;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub mod gpu_wait;
#[cfg(windows)]
pub mod imgutil;
#[cfg(windows)]
pub mod input;
#[cfg(windows)]
pub mod media;
#[cfg(windows)]
pub mod present;
#[cfg(windows)]
pub mod slint_ui;
#[cfg(windows)]
pub mod synth;
#[cfg(windows)]
pub mod synth_capture;
#[cfg(windows)]
pub mod texture;
#[cfg(windows)]
mod texture_pool;
