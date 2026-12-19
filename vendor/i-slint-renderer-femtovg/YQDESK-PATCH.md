# YQdesk's patch to i-slint-renderer-femtovg 1.19.1

A copy of the crates.io package `i-slint-renderer-femtovg` 1.19.1 (Slint's
FemtoVG renderer), unchanged except for the lines marked `// YQdesk patch:`
in `wgpu.rs`, one `[lints.clippy]` table in `Cargo.toml` (YQdesk's clippy
gate denies warnings, and two upstream functions take more arguments than
clippy allows; no code is touched for it), and without the package's own
`image_source` test (the published manifest lists it but carries no `slint`
dev-dependency, so it cannot build from the published package, and a test
target that cannot build fails YQdesk's `--all-targets` gate). Licence: as
in `LICENSES/` (Slint's triple licence; this project relies on the
royalty-free option).

**Why.** Slint configures every wgpu surface with `PresentMode::AutoVsync`
(and with `get_default_config`'s Fifo until the first resize) and exposes no
setting for it. On the reference machine (Intel Arc 130T, Windows 11) the
backend advertises only `Immediate` and `Fifo`, and there with Fifo a
1920x1080 window presenting 60 frames a second waits a whole refresh on
every frame: 15.1 ms p50 in `present()` measured with a bare wgpu window,
0.4 ms with `Immediate`; in the stream window that showed as `render_ms`
15-20 instead of about 2. A stream's frames arrive already paced by their
source, so the wait only delays the stream window by a frame.

**What.** A process-wide choice,
`i_slint_renderer_femtovg::wgpu::set_present_mode(PresentMode::Immediate)`;
the default stays Slint's `AutoVsync`, and `wgpu::present_mode()` reports
what is in effect. It is applied where Slint sets the mode:
`configure_surface_from_init_result` and `resize`. `Immediate` is only kept
where the surface lists it — wgpu rejects a present mode the adapter does
not support, and a driver without the tearing feature lists none — so on
such a machine the process falls back to `AutoVsync` at its first surface.
The `[patch.crates-io]` table in the workspace root points the dependency at
this directory.

**Cost.** `Immediate` presents without waiting for the vertical blank, so a
window the display scans out directly can tear; windows the desktop
compositor composes (the usual case for a windowed stream) do not.

**On a Slint upgrade.** Diff this directory against the new crates.io
package, re-apply the marked places in `wgpu.rs`, and run the stream
scenario with and without `YQ_STREAM_PRESENT_MODE=vsync`. If a newer Slint
exposes the present mode itself, delete this directory and the patch entry.
