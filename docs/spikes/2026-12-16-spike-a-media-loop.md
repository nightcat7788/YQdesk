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
3. wgpu's D3D12 device is reachable although `hal::dx12::Device`'s raw
   field is private: `wgpu::Queue::as_hal::<Dx12>()` →
   `hal::dx12::Queue::as_raw()` → `ID3D12CommandQueue::GetDevice()`.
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

`docs/spikes/reports/present-wgpu-slint.json`, release build, AC power,
1920x1080, 600 frames (10 s x 60 fps), measured under concurrent load
(other build/test agents were running):

| stage | n | p50 (ms) | p95 (ms) | mean (ms) |
|---|---|---|---|---|
| `present_import_ms` | 600 | 0.857 | 3.998 | 1.295 |
| `present_submit_ms` | 600 | 0.001 | 0.003 | 0.002 |
| `present_interval_ms` | 600 | 0.859 | 4.000 | 1.297 |

`zero_copy: true`, route `HalDx12Shared`. Headline finding: the loop is
**not vsync-paced** — `present_interval_ms` sits near 0.9 ms (≈1.1 kHz),
far below the 16.7 ms a display-refresh-bound loop would show. The
interval stage as defined measures the media thread's own pace (NV12
upload enqueue + NV12→RGBA Blt + D3D11 flush-wait + wgpu poll + frame
handoff); Slint/winit redraws are requested asynchronously from the UI
thread, so the on-screen cadence is decoupled from this loop. A
vsync-locked pipeline would need an explicit frame callback/pacing hook
(future work); the 16.7 ms expectation from the plan applies only to a
display-bound loop. `present_submit_ms` confirms the handoff itself is
free (sub-microsecond channel enqueue); the GPU-visible cost lives in the
import stage.
