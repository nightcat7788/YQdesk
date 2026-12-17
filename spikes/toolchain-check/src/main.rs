//! Phase 0 spike: verifies the Rust toolchain and GPU stack.
//!
//! Enumerates adapters via DXGI (`CreateDXGIFactory1`) and via wgpu,
//! then prints a single JSON report on stdout.

use serde_json::{Value, json};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};

fn rustc_version() -> String {
    std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn enumerate_dxgi_adapters() -> windows::core::Result<Vec<Value>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut adapters = Vec::new();
    for index in 0.. {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(_) => break, // DXGI_ERROR_NOT_FOUND: no more adapters
        };
        let desc = unsafe { adapter.GetDesc1()? };
        adapters.push(json!({
            "name": utf16_to_string(&desc.Description),
            "vendor_id": desc.VendorId,
            "adapter_luid": format!(
                "{:08x}-{:08x}",
                desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart
            ),
        }));
    }
    Ok(adapters)
}

/// Minimal executor for the adapter-enumeration future, which completes on
/// the first poll. No external async runtime needed.
fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
        std::thread::yield_now();
    }
}

fn enumerate_wgpu_adapters() -> Vec<Value> {
    let instance = wgpu::Instance::default();
    let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    adapters
        .iter()
        .map(|adapter| {
            let info = adapter.get_info();
            json!({
                "backend": format!("{:?}", info.backend),
                "name": info.name,
                "device_type": format!("{:?}", info.device_type),
            })
        })
        .collect()
}

fn main() {
    let dxgi_adapters = enumerate_dxgi_adapters()
        .map_err(|e| format!("{e}"))
        .unwrap_or_else(|e| vec![json!({"error": e})]);

    let report = json!({
        "rustc": rustc_version(),
        "dxgi_adapters": dxgi_adapters,
        "wgpu_adapters": enumerate_wgpu_adapters(),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
