# YQdesk's patch to i-slint-renderer-femtovg 1.19.1

A copy of the crates.io package `i-slint-renderer-femtovg` 1.19.1 (Slint's
FemtoVG renderer). What differs from the published package:

- the lines marked `// YQdesk patch:` in `wgpu.rs` (described below), in
  `font_cache.rs` (the `or_insert_with` call site, the `load_font` wrapper
  and the `text_timing` switch) and
  in `lib.rs` (the `RenderTiming` guard; each described under
  `YQ_TEXT_TIMING` below);
- the layout of the sources: this repository's `cargo fmt --all` formats its
  path dependencies too, so the six `.rs` files carry this toolchain's
  rustfmt layout (line breaks, trailing commas, import order). Formatted the
  same way, the published package differs from this directory in the marked
  lines, in the manifest and directory entries listed below, and in nothing
  else — check it with:

  ```sh
  t=$(mktemp -d) && cp -r "$(cygpath -u "$USERPROFILE")/.cargo/registry/src/"index.crates.io-*/i-slint-renderer-femtovg-1.19.1/. "$t/" \
      && (cd "$t" && cargo fmt) && diff -r "$t" vendor/i-slint-renderer-femtovg
  ```

  which should leave exactly: the `Cargo.toml` entries below, this file,
  the missing `tests/`, a `Cargo.lock` that formatting a package on its own
  creates, the registry's bookkeeping files that came with the copy
  (`.cargo-ok`, `.cargo_vcs_info.json`, `Cargo.toml.orig`), and the marked
  lines of `wgpu.rs`, `font_cache.rs` and `lib.rs` (last run on 2026-12-22:
  three hunks in `wgpu.rs`, two in `font_cache.rs`, two in `lib.rs`, two in
  `Cargo.toml`, nothing else);
- in `Cargo.toml`: no `[[test]]` for `image_source` (the published manifest
  lists that test but carries no `slint` dev-dependency, so it cannot build
  from the published package, and a test target that cannot build fails
  YQdesk's `--all-targets` gate), and a `[lints.clippy]` table that allows
  `too_many_arguments` (YQdesk's clippy gate denies warnings; two upstream
  functions take more arguments than clippy allows — no code is touched
  for it);
- no `tests/` directory (the `image_source` test above); this file.

Licence: as in `LICENSES/` (Slint's triple licence; this project relies on
the royalty-free option).

**Why.** Slint configures every wgpu surface with `PresentMode::AutoVsync`
in `resize`, and until then with whatever `get_default_config` picked; it
exposes no setting for either. On the reference machine (Intel Arc 130T,
Windows 11) that costs a stream window a whole refresh per frame: with Fifo
a 1920x1080 window presenting 60 frames a second waited 15.1 ms p50 in
`present()` (0.4 ms with `Immediate`, measured with a bare wgpu window), and
the stream window showed `render_ms` of 15-20 instead of about 2. A stream's
frames arrive already paced by their source, so the wait only delays the
stream window by a frame.

**What.** A process-wide choice,
`i_slint_renderer_femtovg::wgpu::set_present_mode(PresentMode::Immediate)`;
the default stays Slint's `AutoVsync`, and `wgpu::present_mode()` reports
what is in effect. It is applied where Slint sets the mode:
`configure_surface_from_init_result` and `resize`. Upstream's comment above
the patched line in `resize` — preferring the FIFO modes for frame pacing
and energy efficiency — is left as published and no longer describes the
behaviour: the line under it now sets the mode chosen above. `Immediate` is only kept
where the surface lists it: wgpu rejects a present mode the surface does not
support, and its DX12 backend lists `Immediate` only when the surface has
the tearing feature. So `configure_surface_from_init_result`, the one place
that has the surface's capabilities, puts the process back on `AutoVsync`
for good when the first surface does not list `Immediate` — `resize` has no
capabilities to check against, and a later `set_present_mode` must not undo
the fallback. The `[patch.crates-io]` table in the workspace root points the
dependency at this directory.

**YQ_TEXT_TIMING.** An opt-in switch for measuring where the first render
that draws text spends its time (plan B Task 17: font loading, glyph
rasterization, or pipeline and shader work — plan A measured 1.3–2.5 s on
the first text render and the fix depends on the answer). With
`YQ_TEXT_TIMING` set to a non-empty value the renderer logs to stderr how
long each of the first eight renders on a thread took
(`yq text timing: render #N on this thread: X ms`) and how long each font
load took (`yq text timing: font load (B bytes, index I): X ms`): the
`load_font` wrapper and the `text_timing` check in `font_cache.rs`, and the
`RenderTiming` guard at the top of `internal_render_transformed` in `lib.rs`
— a guard because that function returns early in several places, and each
of them must print its line. Without the variable the code path is what it
was before the patch, except for the counting: every render makes two
thread-local accesses, and on each thread's first eight renders one
`std::env::var_os` call (after the eighth the guard short-circuits and stops
asking); every font load makes one such call.
It stays in this copy because the question comes back: the next Slint
upgrade or a change of render path (plan C's startup work) needs the same
measurement, and it must run on a real desktop with real fonts.

**Cost.** `Immediate` presents without waiting for the vertical blank, so a
window the display scans out directly can tear; windows the desktop
compositor composes (the usual case for a windowed stream) do not.

**On a Slint upgrade.** Copy the new package's files over this directory,
run `cargo fmt --all` (so the new files get the same layout as the old
ones), and read `git diff`: it shows what the new version changed and, as
removed lines, this patch. Re-apply the marked places, drop the package's
`tests/` directory and its `[[test]]` entry again, keep the `[lints.clippy]`
table, and run the stream scenario with and without
`YQ_STREAM_PRESENT_MODE=vsync`. If a newer Slint exposes the present mode
itself, delete this directory and the patch entry.
