//! Windows: the pick made from DXGI's adapter list, which makes no device and loads no driver;
//! wgpu then gets the one adapter chosen (`wgpu_hal::dx12::Instance::expose_adapter`, from the
//! vendored wgpu-hal). wgpu's own `enumerate_adapters` and `request_adapter` make a device on every
//! adapter to describe it, the discrete GPU and WARP included: 1,050,000–1,110,000 µs on a
//! two-GPU laptop, waking a discrete GPU the window never uses.

use super::{Pick, Reason};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
};
use windows::core::Interface;
// Unused when the vendored wgpu-hal's inherent `expose_adapter` takes the call.
#[allow(unused_imports)]
use without_patch::ExposeAdapter as _;

/// An app whose workspace doesn't patch wgpu-hal with Rune's copy (`[patch.crates-io]`, see
/// `vendor/wgpu-hal`) gets wgpu-hal as published, which has no `expose_adapter`: the call then
/// lands here (an inherent method wins over a trait's), and the pick falls back to wgpu's list.
mod without_patch {
    use std::cell::Cell;

    thread_local! {
        pub(super) static UNPATCHED: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub(super) trait ExposeAdapter {
        unsafe fn expose_adapter(&self, _: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) -> Option<wgpu::hal::ExposedAdapter<wgpu::hal::api::Dx12>> {
            UNPATCHED.with(|unpatched| unpatched.set(true));
            None
        }
    }
    impl ExposeAdapter for wgpu::hal::dx12::Instance {}
}

/// The pick and how many hardware adapters DXGI lists; None when the instance isn't DX12's,
/// `wgpu-hal` is unpatched, an app adapter selector is installed without `WGPU_ADAPTER_NAME`,
/// or an automatic choice can't run D3D12 or present to `surface` (the caller then asks wgpu).
/// For `WGPU_ADAPTER_NAME` the answer is final: the adapter it names, or the error saying why
/// not, without making a device on any other adapter.
pub(super) fn pick(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
    presented: bool,
    app_choice: Option<Option<usize>>,
) -> Option<Result<(Pick, usize), String>> {
    let env_name = rune_core::env::var("WGPU_ADAPTER_NAME");
    let selector_wants_pick = match app_choice {
        Some(Some(_)) => true,
        Some(None) => false,
        None => crate::selector::is_set(),
    };
    if env_name.is_none() && selector_wants_pick {
        return None;
    }
    // SAFETY: wgpu's DX12 instance, borrowed for this call.
    let hal = unsafe { instance.as_hal::<wgpu::hal::api::Dx12>() }?;
    // SAFETY: borrow the instance's own `IDXGIFactory4` (inherits `IDXGIFactory1`) so
    // every exposed adapter's LUID exists in the exact factory snapshot `Surface::configure`
    // passes to `CreateSwapChainForComposition` / `CreateSwapChainForHwnd`. A separate
    // `CreateDXGIFactory1` call races with driver reinstalls and display changes, yielding a
    // post-reset LUID unknown to the surface's factory (triggering a null `CDXGIAdapter*`
    // dereference at `[NULL + 0x2B4]` in Windows 11 `dxgi!InternalGetAdapterDesc`).
    let factory = unsafe { hal.raw_factory4() };
    let all: Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = (0..)
        .map_while(|i| {
            // SAFETY: `factory` is a live `IDXGIFactory1`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
            unsafe { factory.EnumAdapters1(i) }.ok()
        })
        .filter_map(|a| {
            // SAFETY: `a` is a live `IDXGIAdapter1` returned by `EnumAdapters1`.
            unsafe { a.GetDesc1() }.ok().map(|d| (a, d))
        })
        .collect();
    let is_hardware = |d: &DXGI_ADAPTER_DESC1| {
        super::is_hardware_dxgi_adapter(
            d.VendorId,
            d.DeviceId,
            d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
        )
    };
    let hardware: Vec<&(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> =
        all.iter().filter(|(_, d)| is_hardware(d)).collect();
    let count = hardware.len();
    let by_preference = |preference: DXGI_GPU_PREFERENCE| -> Option<IDXGIAdapter1> {
        let factory6 = factory.cast::<IDXGIFactory6>().ok()?;
        (0..)
            .map_while(|i| {
                // SAFETY: `factory6` is a live `IDXGIFactory6`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
                unsafe { factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, preference) }.ok()
            })
            .find(|a| {
                // SAFETY: `a` is a live `IDXGIAdapter1` returned by `EnumAdapterByGpuPreference`.
                unsafe { a.GetDesc1() }.is_ok_and(|d| is_hardware(&d))
            })
    };
    let description = |d: &DXGI_ADAPTER_DESC1| {
        let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
        String::from_utf16_lossy(&d.Description[..len])
    };
    if let Some(wanted) = env_name {
        // Software adapters too: `Microsoft Basic Render Driver` names WARP. Try every match
        // in DXGI order: headless Windows lists a non-software WARP entry that `expose_adapter`
        // rejects before the real software WARP adapter, and multi-adapter matches should skip
        // unusable ones just like `by_name`.
        let mut tried = Vec::new();
        for (adapter, desc) in &all {
            let label = description(desc);
            if !super::contains_ignore_case(&label, &wanted) { continue; }
            without_patch::UNPATCHED.with(|unpatched| unpatched.set(false));
            // SAFETY: `adapter` comes from a DXGI factory in this process, as `expose_adapter` asks.
            let Some(exposed) = (unsafe { hal.expose_adapter(adapter) }) else {
                if without_patch::UNPATCHED.with(|unpatched| unpatched.replace(false)) {
                    return None;
                }
                tried.push(format!("{label:?} (can't make a D3D12 device now)"));
                continue;
            };
            // SAFETY: `exposed` was exposed from this same DX12 `instance`'s HAL.
            let adapter = unsafe { instance.create_adapter_from_hal(exposed) };
            if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
                tried.push(format!("{label:?} (can't present to this window)"));
                continue;
            }
            return Some(Ok((Pick { adapter, reason: Reason::EnvName, compositor: None }, count)));
        }
        let error = if tried.is_empty() {
            format!("no GPU adapter matches WGPU_ADAPTER_NAME={wanted:?}")
        } else {
            format!("WGPU_ADAPTER_NAME={wanted:?} matched {}, none usable", tried.join(", "))
        };
        return Some(Err(error));
    }
    let (adapter, reason) = if let Some((power, reason)) =
        super::explicit_power(wgpu::PowerPreference::from_env(), crate::power::preferred())
    {
        let preference = if power == wgpu::PowerPreference::HighPerformance {
            DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE
        } else {
            DXGI_GPU_PREFERENCE_MINIMUM_POWER
        };
        (by_preference(preference)?, reason)
    } else if let Some(found) = super::display_devices()
        .iter()
        .find_map(|ids| hardware.iter().find(|(_, d)| (d.VendorId, d.DeviceId) == *ids))
    {
        // Every device takes the GPU a window would get; `presented` only names the reason.
        (found.0.clone(), if surface.is_some() || presented { Reason::Display } else { Reason::WindowGpu })
    } else {
        (by_preference(DXGI_GPU_PREFERENCE_MINIMUM_POWER).or_else(|| hardware.first().map(|h| h.0.clone()))?, Reason::LowPower)
    };
    // SAFETY: `adapter` comes from a DXGI factory in this process, as `expose_adapter` asks.
    let exposed = unsafe { hal.expose_adapter(&adapter) }?;
    // SAFETY: `exposed` was exposed from this same DX12 `instance`'s HAL.
    let adapter = unsafe { instance.create_adapter_from_hal(exposed) };
    if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
        return None;
    }
    Some(Ok((Pick { adapter, reason, compositor: None }, count)))
}

/// Zero-device DXGI probe: returns `Some(true)` if any hardware DXGI adapter exists (after
/// excluding both `DXGI_ADAPTER_FLAG_SOFTWARE` and headless non-software WARP entries with
/// `VendorId == 0x1414 && DeviceId == 0x008C`), `Some(false)` if only software adapters exist,
/// or `None` if DXGI factory creation fails. Creates no D3D12 device and loads no GPU driver.
pub(super) fn has_hardware_adapter() -> Option<bool> {
    // SAFETY: a DXGI factory and its adapters, asked only for their descriptions.
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    let mut adapters = Vec::new();
    for i in 0.. {
        // SAFETY: `factory` is a live `IDXGIFactory1`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        // SAFETY: `adapter` is a live `IDXGIAdapter1` returned by `EnumAdapters1`.
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let software_flag = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            adapters.push((desc.VendorId, desc.DeviceId, software_flag));
        }
    }
    Some(super::has_hardware_dxgi_in(&adapters))
}

/// Picks a DXGI software adapter (`DXGI_ADAPTER_FLAG_SOFTWARE`, i.e. WARP) without creating a
/// device on any hardware adapter. Returns `None` when the instance is not DX12 or `wgpu-hal`
/// is unpatched so the caller falls through to wgpu's `force_fallback_adapter`.
pub(super) fn pick_software(instance: &wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Option<Result<Pick, String>> {
    // SAFETY: wgpu's DX12 instance, borrowed for this call.
    let hal = unsafe { instance.as_hal::<wgpu::hal::api::Dx12>() }?;
    // SAFETY: borrow the instance's own `IDXGIFactory4` so the WARP adapter's LUID comes
    // from the same DXGI factory snapshot used by `Surface::configure`.
    let factory = unsafe { hal.raw_factory4() };
    let software: Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = (0..)
        .map_while(|i| {
            // SAFETY: `factory` is a live `IDXGIFactory1`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
            unsafe { factory.EnumAdapters1(i) }.ok()
        })
        .filter_map(|a| {
            // SAFETY: `a` is a live `IDXGIAdapter1` returned by `EnumAdapters1`.
            unsafe { a.GetDesc1() }.ok().map(|d| (a, d))
        })
        .filter(|(_, d)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
        .collect();
    for (adapter, _) in &software {
        without_patch::UNPATCHED.with(|unpatched| unpatched.set(false));
        // SAFETY: `adapter` comes from a DXGI factory in this process, as `expose_adapter` asks.
        let Some(exposed) = (unsafe { hal.expose_adapter(adapter) }) else {
            if without_patch::UNPATCHED.with(|unpatched| unpatched.replace(false)) {
                return None;
            }
            continue;
        };
        // SAFETY: `exposed` was exposed from this same DX12 `instance`'s HAL.
        let adapter = unsafe { instance.create_adapter_from_hal(exposed) };
        if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
            continue;
        }
        return Some(Ok(Pick { adapter, reason: Reason::SoftwareFallback, compositor: None }));
    }
    Some(Err("no usable DXGI software adapter (WARP) is available".to_owned()))
}
