//! media-loop: Phase 0 prototype measuring what it costs to move one frame
//! between GPU memory and CPU memory on the render GPU.

pub mod anim_window;
pub mod args;
pub mod capture;
pub mod capture_dxgi;
pub mod capture_wgc;
pub mod capture_window;
pub mod color;
pub mod d3d11;
pub mod decoder;
pub mod encoder;
pub mod gpu_wait;
pub mod imgutil;
pub mod loop_run;
pub mod present;
pub mod present_d3d11;
pub mod present_wgpu;
pub mod synth;
pub mod win32_window;
