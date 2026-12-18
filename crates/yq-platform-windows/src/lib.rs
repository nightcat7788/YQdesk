//! Windows platform layer: screen capture, D3D12 interop, and the Slint UI shell.
//!
//! Every module declaration below must stay wrapped in `#[cfg(windows)]` so
//! this crate compiles as an empty crate on non-Windows targets.
