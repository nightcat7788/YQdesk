# Phase 0 环境记录（2026-12-16）

## 工具链

- rustc：`rustc 1.100.1 (20ddd0171 2026-11-25)`
- cargo：`cargo 1.100.1 (3acc79c0c 2026-11-05)`
- 工具链：`stable-x86_64-pc-windows-msvc`（rustup 默认，rustfmt / clippy 已装）
- MSVC：VS 2022 Build Tools `VC/Tools/MSVC/14.44.35207`
- Windows SDK：`10.0.26100.0`

## 依赖版本（Cargo.lock 实际锁定）

- `windows` 0.101.0（features：`Win32_Graphics_Dxgi`、`Win32_Graphics_Direct3D`、`Win32_Foundation`、`Win32_System_Com`）
- `wgpu` 30.0.2
- `serde_json` 1.0.157

## Step 5：`cargo run -p toolchain-check` 输出原文

```json
{
  "dxgi_adapters": [
    {
      "adapter_luid": "00000000-0000f90f",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-000172a4",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)",
      "vendor_id": 32902
    },
    {
      "adapter_luid": "00000000-0000fd43",
      "name": "Microsoft Basic Render Driver",
      "vendor_id": 5140
    }
  ],
  "rustc": "rustc 1.100.1 (20ddd0171 2026-11-25)",
  "wgpu_adapters": [
    {
      "backend": "Vulkan",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    },
    {
      "backend": "Dx12",
      "device_type": "Cpu",
      "name": "Microsoft Basic Render Driver"
    },
    {
      "backend": "Gl",
      "device_type": "IntegratedGpu",
      "name": "Intel(R) Arc(TM) 130T GPU (16GB)"
    }
  ]
}
```

结论：DXGI 与 wgpu 均枚举到 `Intel(R) Arc(TM) 130T GPU (16GB)`（vendor_id 32902 = 0x8086 Intel），
wgpu 存在 `Dx12` 后端适配器，满足 Phase 0 验证预期。
