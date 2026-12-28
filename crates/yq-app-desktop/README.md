# `yq-app-desktop` (Archived Legacy Slint Desktop Prototype)

> **Status**: Archived / Opt-in Legacy Crate.
>
> The active 5-platform production client for YQdesk lives in `app_flutter/` (Flutter + `yq-ffi` zero-copy DXGI hardware pipeline).
>
> `yq-app-desktop` is retained in workspace `members` purely for historical regression/benchmark harnesses (`tools/run-phase1a-bench.ps1` and `tools/check.ps1`), and has been removed from `Cargo.toml` `default-members` so routine `cargo build` / `cargo test` commands do not compile Slint, `wgpu`, or `winit`.
>
> To build or test this legacy prototype explicitly:
> ```powershell
> cargo test -p yq-app-desktop
> ```
