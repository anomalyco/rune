//! Adapter-specific presentation safeguards for legacy Windows DX12 drivers and software WARP.
//!
//! Two classes of Windows DX12 adapters exhibit blank frames, stale surfaces, or clipped/garbled
//! top-left glyphs under partial-damage redraws, `IDXGISwapChain1::Present1` dirty rectangles
//! (`pDirtyRects`), or mid-session DirectComposition handover:
//! - Legacy Intel Haswell (Gen7.5) and WDDM 1.3/2.0 Intel DX12 drivers (`major < 21`, including
//!   the EOL `20.19.15.x` branch on Windows 10), which drop or corrupt partial updates on
//!   `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` swap chains.
//! - Microsoft WARP software fallback (`DeviceType::Cpu` / `0x1414:0x008C`), commonly reached on
//!   legacy non-D3D12 hardware (WDDM 1.x / Direct3D 10.1 GPUs), where both `Present1` partial
//!   dirty rects and mid-session DirectComposition composition swap chains can corrupt output.
//!
//! Modern Windows 10/11 hardware adapters (Intel driver `>= 21.*` Skylake+/Iris Xe/Arc, AMD, and
//! NVIDIA) and all non-DX12 backends return `None` / `DxgiFromVisual` with zero behavior change.

/// PCI vendor ID for Intel GPUs.
pub const INTEL_VENDOR_ID: u32 = 0x8086;

/// PCI vendor ID for Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
const WARP_VENDOR_ID: u32 = 0x1414;

/// PCI device ID for Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
const WARP_DEVICE_ID: u32 = 0x008C;

/// Lowest Intel Windows WDDM/DX12 driver major version allowed to use partial frames and DX12
/// `Present1` `pDirtyRects` (`20.19.15.x` is WDDM 2.0 EOL; `21.20.x.x` is WDDM 2.1+).
pub const MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR: u16 = 21;

/// Parses a Windows DX12 driver version formatted by `wgpu-hal` as `a.b.c.d` (from
/// `IDXGIAdapter::CheckInterfaceSupport(&IDXGIDevice::IID)`).
///
/// Rejects empty strings, signs, non-digit characters, overflows, and strings that do not contain
/// exactly four dot-separated `u16` components.
pub fn parse_dx12_driver_version(driver: &str) -> Option<[u16; 4]> {
    let trimmed = driver.trim();
    let mut parts = trimmed.split('.');
    let mut out = [0u16; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse::<u16>().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Whether `driver` names a legacy Intel Windows DX12 driver (`1 <= major < 21`, such as
/// `20.19.15.5126` or `10.18.15.4248`).
///
/// Treats `"0.0.0.0"` (used by `wgpu-hal` when `CheckInterfaceSupport` fails) and unparseable
/// strings as unknown (`false`) so modern Intel adapters never trip a false positive.
pub fn is_legacy_intel_dx12_driver(driver: &str) -> bool {
    matches!(
        parse_dx12_driver_version(driver),
        Some([major, ..]) if major >= 1 && major < MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR
    )
}

/// Whether `device_id` (paired with [`INTEL_VENDOR_ID`]) is an Intel 4th-generation Haswell
/// (Gen7.5) GPU, including desktop/mobile GT1/GT2/GT3 (`0x04xx`, e.g. HD 4600 `0x0412`/`0x0416`),
/// ULT (`0x0Axx`), SDV (`0x0Cxx`), and Crystal Well (`0x0Dxx`, e.g. Iris Pro 5200).
pub const fn is_intel_haswell_device_id(device_id: u32) -> bool {
    matches!(
        device_id,
        0x0402 | 0x0406 | 0x040A | 0x040B | 0x040E
            | 0x0412 | 0x0416 | 0x041A | 0x041B | 0x041E
            | 0x0422 | 0x0426 | 0x042A | 0x042B | 0x042E
            | 0x0A02 | 0x0A06 | 0x0A0A | 0x0A0B | 0x0A0E
            | 0x0A12 | 0x0A16 | 0x0A1A | 0x0A1B | 0x0A1E
            | 0x0A22 | 0x0A26 | 0x0A2A | 0x0A2B | 0x0A2E
            | 0x0C02 | 0x0C06 | 0x0C0A | 0x0C0B | 0x0C0E
            | 0x0C12 | 0x0C16 | 0x0C1A | 0x0C1B | 0x0C1E
            | 0x0C22 | 0x0C26 | 0x0C2A | 0x0C2B | 0x0C2E
            | 0x0D02 | 0x0D06 | 0x0D0A | 0x0D0B | 0x0D0E
            | 0x0D12 | 0x0D16 | 0x0D1A | 0x0D1B | 0x0D1E
            | 0x0D22 | 0x0D26 | 0x0D2A | 0x0D2B | 0x0D2E
    )
}

/// Whether `info` describes a Windows DX12 WARP software rasterizer adapter (`DeviceType::Cpu` or
/// Microsoft's `0x1414:0x008C` Basic Render Driver PCI ID).
pub fn is_dx12_warp(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Dx12
        && (info.device_type == wgpu::DeviceType::Cpu
            || (info.vendor == WARP_VENDOR_ID && info.device == WARP_DEVICE_ID))
}

/// Whether `info` describes a legacy Intel Windows DX12 adapter (Haswell Gen7.5 PCI device ID or
/// Intel DX12 driver version `< 21.*`).
pub fn is_legacy_intel_dx12(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Dx12
        && info.vendor == INTEL_VENDOR_ID
        && (is_intel_haswell_device_id(info.device) || is_legacy_intel_dx12_driver(&info.driver))
}

/// Returns the static diagnostic reason when `info` requires whole-frame redraws and whole-frame
/// presents (disabling partial damage and DX12 `Present1` `pDirtyRects`), or `None` when partial
/// presentation is safe.
pub fn whole_frames_reason(info: &wgpu::AdapterInfo) -> Option<&'static str> {
    if is_dx12_warp(info) {
        Some("dx12 warp")
    } else if is_legacy_intel_dx12(info) {
        Some("legacy intel dx12")
    } else {
        None
    }
}

/// Whether `info` forces whole-frame redraws and whole-frame presents.
pub fn forces_whole_frames(info: &wgpu::AdapterInfo) -> bool {
    whole_frames_reason(info).is_some()
}

/// Whether a software WARP Windows DX12 handover should prefer a plain HWND swap chain
/// (`DxgiFromHwnd`) given the parsed `WGPU_DX12_PRESENTATION_SYSTEM` override
/// (`wgpu::Dx12SwapchainKind::from_env()`).
///
/// Honors an explicit `WGPU_DX12_PRESENTATION_SYSTEM=visual` opt-in; when unset (or `hwnd`),
/// WARP uses a plain HWND swap chain to avoid DirectComposition corruption on legacy WDDM 1.x
/// display drivers.
pub const fn warp_handover_prefers_hwnd(env_override: Option<wgpu::Dx12SwapchainKind>) -> bool {
    !matches!(env_override, Some(wgpu::Dx12SwapchainKind::DxgiFromVisual))
}

/// Selects the DX12 swap-chain presentation system for an opaque Windows `Cpu -> Gpu` handover
/// once the resolved adapter is known, honoring any explicit `WGPU_DX12_PRESENTATION_SYSTEM`
/// override (`env_override`).
///
/// Hardware GPUs remain on DirectComposition (`DxgiFromVisual`); DX12 WARP defaults to a plain
/// HWND swap chain (`DxgiFromHwnd`) unless the caller explicitly forces `visual`.
pub fn dx12_handover_swapchain_kind(
    info: &wgpu::AdapterInfo,
    env_override: Option<wgpu::Dx12SwapchainKind>,
) -> wgpu::Dx12SwapchainKind {
    if let Some(explicit) = env_override {
        return explicit;
    }
    if is_dx12_warp(info) {
        wgpu::Dx12SwapchainKind::DxgiFromHwnd
    } else {
        wgpu::Dx12SwapchainKind::DxgiFromVisual
    }
}

#[cfg(test)]
#[path = "present_policy_tests.rs"]
mod tests;
