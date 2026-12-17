# Spike A: media loop (phase 0)

Working notes for the media-loop measurement spike: capture → convert →
encode → decode → present, one stage per task, each stage measured on the
render GPU. This file records the investigations the JSON reports cannot
carry. Task sections are appended as the phase progresses.

## Task 9: present path through wgpu + Slint

Goal: show decoded NV12 frames in a real window whose renderer is Slint's
own wgpu-30 renderer (femtovg over wgpu 30), and measure what each frame
costs to get there.

### Step 1: how can an NV12 D3D11 frame reach a wgpu texture?

The decoded frame lives on the D3D11 render GPU (`media_loop::d3d11`). wgpu
and Slint render on their own D3D12 device. One frame must cross that API
boundary every present. Routes investigated, in the order the brief pinned:

#### Route 1 — `wgpu-hal` D3D12 `texture_from_raw` (adopted: works)

Mechanism (all verified against the actual slint 1.19.1 / wgpu 30.0.2 /
wgpu-hal 30.0.2 sources):

1. Slint's `unstable-wgpu-30` feature re-exports the whole wgpu crate as
   `slint::wgpu_30::wgpu`, and wgpu re-exports wgpu-hal as `wgpu::hal`
   (`pub extern crate wgpu_hal as hal;`), so the hal crate version cannot
   drift from the renderer's wgpu.
2. The wgpu device/queue must be created by us so the backend is pinned:
   `slint::BackendSelector::require_wgpu_30(WGPUConfiguration::Manual {
   instance, adapter, device, queue })` accepts a fully self-created wgpu
   stack. We create the `Instance` with `Backends::DX12`, enumerate its
   adapters, and pick the one whose DXGI LUID equals `pick_render_gpu`'s
   adapter (`Adapter::as_hal::<Dx12>()` → `hal::dx12::Adapter::as_raw()` →
   `GetDesc1()`).
3. wgpu's D3D12 device is reachable from two public paths in wgpu-hal
   30.0.2: `hal::dx12::Device::raw_device()` (device.rs:457) and, the one
   the code uses, `wgpu::Queue::as_hal::<Dx12>()` →
   `hal::dx12::Queue::as_raw()` → `ID3D12CommandQueue::GetDevice()`.
   Both hand back wgpu's own D3D12 device, which is what
   `OpenSharedHandle` needs.
4. The converted RGBA frame goes into a D3D11 texture created with
   `D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE`; its
   NT handle (`IDXGIResource1::CreateSharedHandle`) is opened on wgpu's
   D3D12 device (`OpenSharedHandle`) and the resulting `ID3D12Resource` is
   wrapped with `hal::dx12::Device::texture_from_raw` +
   `wgpu::Device::create_texture_from_hal` (`TextureUses::UNINITIALIZED`).
   Slint then displays it with `slint::Image::try_from(wgpu::Texture)`
   (accepted formats: `Rgba8Unorm`/`Rgba8UnormSrgb`; required usages:
   `TEXTURE_BINDING | RENDER_ATTACHMENT` — hence RGBA, not BGRA, on the
   converter output).
5. wgpu-hal 30 is built against `windows` 0.62 while this crate uses
   `windows` 0.101, so the D3D12 calls go through a renamed
   `windows 0.62` dependency (`windows-d3d12`); the two sides exchange only
   the raw NT handle value, no COM object crosses the version boundary.

Result: **works, zero copy** (`zero_copy = true` in the test and the
measurement notes). Verified live: the imported texture shows the converted
synthetic pattern in the Slint window and the WGC screenshot of the window
contains it. Per frame the route costs one D3D11 `VideoProcessorBlt` into
the shared RGBA texture plus a CPU-side barrier (D3D11 fence flush-wait and
a wgpu `Device::poll(Wait)` that serializes against Slint's previous
render); no cross-API D3D12 fence is wired in the spike — that would be the
production-grade sync.

Version pins at the time of writing: slint 1.19.1, wgpu 30.0.2,
wgpu-hal 30.0.2, windows 0.101.0 + windows 0.62.2 (renamed for hal calls).

#### Route 2 — `wgpu-native-texture-interop` crate (blocked)

The crate exists on crates.io (0.2.0, MPL-2.0, repo `mark-ik/wgpu-graft`),
but its dependency list pins `wgpu ^29.0.1` and `wgpu-hal ^29.0.1`. Slint's
`unstable-wgpu-30` renderer links wgpu 30.0.2, and wgpu handles/texture
types are not convertible across major versions; adding the crate would
pull a second, incompatible wgpu. **Does not work for this stack**; the
version must match the renderer's wgpu exactly (controller ruling), and it
cannot.

#### Route 3 — D3D11On12 (not exercised; route 1 adopted)

Not implemented because route 1 works. Feasibility notes for later tasks:
`D3D11On12CreateDevice` can wrap wgpu's D3D12 device (reachable as in route
1 step 3), `CreateWrappedResource` can expose wgpu-owned BGRA/RGBA
textures to a D3D11 video processor, and `ID3D11On12Device1::Unwrap/
CreateWrappedResource` fences (`ID3D11On12Device::WaitForFence`) would give
a cleaner cross-API sync than the CPU-side barrier. The cost over route 1
is one extra device layer and per-frame fence plumbing; the win would be
eliminating the shared-NTHANDLE requirement and the CPU barrier.

#### Fallback — CPU readback + `Queue::write_texture` (implemented, not used)

Fully implemented behind the route decision (`ImportRoute::
CpuReadbackUpload`): convert → staging readback → `write_texture`, reports
`zero_copy = false`. It activates automatically if route 1 fails at
runtime, and the concrete route-1 error is recorded in the report notes.

### Step 5: visual check

`target/wgpu-slint.png` (WGC capture of the presenter's own window): the
synthetic NV12 pattern (horizontal Y gradient plus the moving 64px detail
block) fills the client area, and the semi-transparent black stats overlay
with white text sits in the top-right corner. Colors/levels look right,
i.e. the NV12→RGBA video-processor conversion and the hal import deliver
correct pixels to the wgpu renderer.

### Measurement

Executed commands (release build, AC power, 1920x1080, 600 frames =
10 s x 60 fps, measured under concurrent load — other build/test agents
were running):

```
cargo run --release -p media-loop -- --mode present --present wgpu-slint \
  --width 1920 --height 1080 --seconds 10 \
  --out docs/spikes/reports/present-wgpu-slint.json
```

(`cargo run` from the worktree root; the `--release` flag is the
difference from the brief's Run line — all published numbers are from
release builds.) Test command:

```
cargo test -p media-loop -- --ignored wgpu_slint
```

Report: `docs/spikes/reports/present-wgpu-slint.json`. Stage definitions:
`present_import_ms` = NV12→RGBA conversion + import-or-upload (until the
pixels are accessible to wgpu); `present_submit_ms` = handing the wgpu
texture to the Slint UI thread; `present_call_ms` = duration of the
whole `present()` call; `present_interval_ms` = gap between consecutive
`present()` calls, measured start-to-start, which includes the per-frame
synthetic NV12 synthesis and upload that precede each call.

| stage | n | p50 (ms) | p95 (ms) | p99 (ms) | mean (ms) |
|---|---|---|---|---|---|
| `present_import_ms` | 600 | 0.619 | 1.989 | 3.111 | 0.796 |
| `present_submit_ms` | 600 | 0.001 | 0.002 | 0.005 | 0.001 |
| `present_call_ms` | 600 | 0.623 | 1.992 | 3.115 | 0.800 |
| `present_interval_ms` | 599 | 4.962 | 7.678 | 9.036 | 5.253 |

`zero_copy: true`, route `HalDx12Shared`. Headline finding: the loop is
**not vsync-paced** — the start-to-start interval sits near 5 ms
(≈200 Hz), below the 16.7 ms a display-refresh-bound loop would show.
That gap decomposes into ~0.6 ms `present()` call (NV12→RGBA Blt +
D3D11 flush-wait + wgpu poll + frame handoff — see `present_call_ms`)
plus ~4.4 ms of synthetic NV12 synthesis and upload that precede each
call; Slint/winit redraws are requested asynchronously from the UI
thread, so the on-screen cadence is decoupled from this loop. A
vsync-locked pipeline would need an explicit frame callback/pacing hook
(future work); the 16.7 ms expectation from the plan applies only to a
display-bound loop. `present_submit_ms` confirms the handoff itself is
free (microsecond channel enqueue); the GPU-visible cost lives in the
import stage.

## 上屏路径二：D3D11 直接呈现（Task 10）

Goal: the upper bound for Task 9's route — the same synthetic NV12 frames
shown through a plain flip-model DXGI swap chain owned by a plain Win32
window, no wgpu, no Slint, no UI thread. Frames converted NV12→BGRA on the
render GPU straight into the swap chain's back buffer and shown with
`IDXGISwapChain1::Present1(0, 0)`; the pixels never leave GPU memory, so
`zero_copy = true` by construction and there is no cross-API sync at all
(single D3D11 device end to end).

### What was built

- `win32_window.rs`: `Win32Window` — `CreateWindowExW` normal overlapped
  window (not topmost), `AdjustWindowRect` sizes the outer window so the
  client area equals the requested frame size (Windows clamps it on a
  smaller screen; `DXGI_SCALING_STRETCH` then fits the 1920x1080 back
  buffer to the actual client area), non-blocking `PeekMessageW` pump whose
  wndproc flags `WM_CLOSE` so `pump_events()` reports a user-closed window,
  `Drop` destroys the window so no run leaves one behind.
- `present_d3d11.rs`: `D3d11Presenter` — `ColorConverter` (one instance,
  warmed), factory reached device → adapter → factory (each `GetParent` one
  hop, then `QueryInterface` to `IDXGIFactory2`), `CreateSwapChainForHwnd`
  with `DXGI_FORMAT_B8G8R8A8_UNORM`, `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`, 2
  buffers, `DXGI_SCALING_STRETCH`. Per frame: `GetBuffer(0)` →
  `nv12_to_bgra` blt into the back buffer → `gpu_flush_and_wait` (the
  import timestamp is completion-inclusive, matching Task 9's import
  definition) → `Present1(0, 0)` (enqueue; measured to never block on the
  compositor at sync interval 0). `screenshot` reuses
  `capture_window::capture_window` (Task 3's single-frame WGC capture) on
  the presenter's own HWND after a `gpu_flush_and_wait`.
- `present.rs`: `Presenter::D3d11(D3d11Presenter)`; `--present d3d11`
  routes through the same `run_present` loop as `wgpu-slint`, so the two
  presenters emit identical stages (`present_import_ms`, `present_submit_ms`,
  `present_call_ms`, `present_interval_ms`).

Windows 0.101 API facts that forced adjustments to the brief's plan:

1. `IDXGIDevice::GetParent` gives the **adapter**, not the factory (the
   factory is the adapter's parent); a direct `GetParent::<IDXGIFactory2>`
   fails with E_NOINTERFACE. The presenter walks device → adapter →
   factory1 → casts to factory2. A fresh global `CreateDXGIFactory1`
   factory also works, but the device's own factory is the canonical pair.
2. `Present1(0, 0, null)` **access-violates inside the driver** on this
   stack (Intel Arc 130T iGPU, Windows 11). `Present(0, 0)` works; passing
   a **zeroed `DXGI_PRESENT_PARAMETERS`** (DirtyRectsCount = 0 → whole
   frame dirty) makes `Present1` work. The presenter uses the zeroed
   struct — the brief's `Present1(0, 0)` otherwise unchanged.
3. `DXGI_SWAP_EFFECT`/`DXGI_SCALING` constants live in
   `Win32::Graphics::Dxgi` in windows 0.101, not in `...::Dxgi::Common`.

### Step 4: visual check

`spikes/media-loop/target/d3d11.png` (WGC capture of the presenter's own
window): normal window titled "YQdesk media-loop present" (title bar with
min/max/close, not topmost); the synthetic NV12 pattern fills the client
area — horizontal Y gradient black→white across the width — with the
moving 64px detail block visible near the top-left where frame 9 of the
test puts it. No Slint stats overlay on this route (no UI toolkit; the
progress goes to stdout). NV12→BGRA conversion and flip present deliver
correct pixels.

### Measurement

Executed commands (release build, AC power, measured under concurrent
load — other build/test agents were running; the controller re-measures in
a quiet window later):

```
cargo run --release -p media-loop -- --mode present --present d3d11 \
  --width 1920 --height 1080 --seconds 10 \
  --out docs/spikes/reports/present-d3d11.json
```

(`cargo run` from the worktree root, `--release` per controller ruling
R20.) Test command:

```
cargo test -p media-loop -- --ignored d3d11_presenter
```

Report: `docs/spikes/reports/present-d3d11.json`. Count: **600 frames**
(10 s x 60 fps target; the run itself finished in ~3.3 s because the loop
is not display-paced, see below). Render adapter: Intel(R) Arc(TM) 130T
GPU (16GB), vendor 0x8086. The screen clamped the window's client area to
1540x941; the swap chain stayed 1920x1080 and `DXGI_SCALING_STRETCH` fits
it to the window, so the timed stages (blt and present on the full
1920x1080 back buffer) measure the intended workload.

| stage | n | p50 (ms) | p95 (ms) | p99 (ms) | mean (ms) |
|---|---|---|---|---|---|
| `present_import_ms` | 600 | 0.705 | 1.077 | 1.207 | 0.735 |
| `present_submit_ms` | 600 | 0.189 | 0.340 | 0.721 | 0.213 |
| `present_call_ms` | 600 | 0.908 | 1.330 | 1.694 | 0.951 |
| `present_interval_ms` | 599 | 5.312 | 9.793 | 10.496 | 6.093 |

`zero_copy: true`. Side-by-side with Task 9's wgpu+Slint row (same
machine, same 1920x1080 synthetic source, both release, both under
concurrent load). Both routes' `present_import_ms` are completion costs —
conversion blt plus a wait for the GPU to finish it — so the import
medians are directly comparable:

| route | `present_import_ms` p50 | `present_call_ms` p50 | `present_interval_ms` p50 | vsync-paced? |
|---|---|---|---|---|
| Task 9 wgpu + Slint (`HalDx12Shared`) | 0.619 ms | 0.623 ms | 4.962 ms | no (~5 ms) |
| Task 10 D3D11 flip direct | 0.705 ms | 0.908 ms | 5.312 ms | no (~5 ms) |

Headline finding: the brief expected `present_interval_ms` to sit near
16.7 ms here (flip-model back-pressure pacing the loop). It does not:
with sync interval 0 into a DWM-composed window, `Present1` returns
without ever blocking (`present_submit_ms` p50 = 0.189 ms), so the loop
runs free at a ~5.3 ms median — qualitatively the same as the Slint loop.
The plan's 16.7 ms applies only to a display-bound loop; getting there
needs sync interval 1 or a `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`
pacing hook (future work).

Comparison, re-derived after the import fix (the first version of this
section compared an enqueue-only D3D11 import against Task 9's
completion-inclusive import — invalid, replaced by the numbers above):
with both imports completion-inclusive, the direct route's whole present
call is ~0.29 ms slower in median than Slint's (0.908 vs 0.623 ms). The
difference is the extra work the D3D11 route does that Task 9 defers:
its flush-wait covers the *blt itself* finishing on the GPU before the
timestamp, and then `Present1` re-serializes against that finished blt,
where Slint's route folds the barrier into the wgpu poll it already had
to pay. Even so the two routes land within ~0.1 ms on the import stage
(0.705 vs 0.619 ms) — the NV12→BGRA conversion plus completion costs
about the same on either path, and the direct route removes the wgpu
import, the UI thread and the cross-API sync entirely.
