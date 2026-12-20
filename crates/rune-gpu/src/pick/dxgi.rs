//! Windows: adapter selection directly over DXGI's adapter list on Rune's direct DX12 instance,
//! probing only the chosen candidate for D3D12 Resource Binding Tier 2+ so sleeping discrete
//! GPUs stay asleep when the primary adapter qualifies.

use super::{Pick, Reason};
use crate::win_com::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_GPU_PREFERENCE_MINIMUM_POWER, DxWrapper,
    IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
};

/// The pick and how many hardware adapters DXGI lists; `None` when the instance has no DXGI
/// factory, an app adapter selector is installed without `WGPU_ADAPTER_NAME`, or no candidate
/// qualifies (including Tier 2+ support and surface presentation). For `WGPU_ADAPTER_NAME` the
/// answer is final: the adapter it names, or the error saying why not, without making a device on
/// any other adapter.
pub(super) fn pick(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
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
    let factory = instance.raw_factory()?;
    let all: Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = (0..)
        .map_while(|i| {
            // SAFETY: `factory` is a live `IDXGIFactory4`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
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
    let by_preference = |preference: DXGI_GPU_PREFERENCE| -> Vec<((u32, i32), IDXGIAdapter1)> {
        let Ok(factory6) = factory.cast::<IDXGIFactory6>() else {
            return Vec::new();
        };
        (0..)
            .map_while(|i| {
                // SAFETY: `factory6` is a live `IDXGIFactory6`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
                unsafe { factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, preference) }.ok()
            })
            .filter_map(|a| {
                // SAFETY: `a` is a live `IDXGIAdapter1` returned by `EnumAdapterByGpuPreference`.
                let d = unsafe { a.GetDesc1() }.ok()?;
                is_hardware(&d).then(|| (luid_key(&d), a))
            })
            .collect()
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
        for (raw_adapter, desc) in &all {
            let label = description(desc);
            if !super::contains_ignore_case(&label, &wanted) {
                continue;
            }
            let Some(adapter) = instance.expose_dxgi_adapter(raw_adapter.clone()) else {
                tried.push(format!(
                    "{label:?} (unsupported D3D12 adapter or Resource Binding Tier 1)"
                ));
                continue;
            };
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
    let primary: Vec<((u32, i32), IDXGIAdapter1, Reason)> = if let Some((power, reason)) =
        super::explicit_power(crate::PowerPreference::from_env(), crate::power::preferred())
    {
        let preference = if power == crate::PowerPreference::HighPerformance {
            DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE
        } else {
            DXGI_GPU_PREFERENCE_MINIMUM_POWER
        };
        by_preference(preference).into_iter().map(|(k, a)| (k, a, reason)).collect()
    } else {
        let display_reason =
            if surface.is_some() || presented { Reason::Display } else { Reason::WindowGpu };
        let mut displays = Vec::new();
        for ids in super::display_devices() {
            for (a, d) in &hardware {
                if (d.VendorId, d.DeviceId) == ids {
                    displays.push((luid_key(d), a.clone(), display_reason));
                }
            }
        }
        if displays.is_empty() {
            by_preference(DXGI_GPU_PREFERENCE_MINIMUM_POWER)
                .into_iter()
                .map(|(k, a)| (k, a, Reason::LowPower))
                .collect()
        } else {
            displays
        }
    };
    let software = all.iter().filter_map(|(a, d)| {
        (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0).then(|| (luid_key(d), a.clone()))
    });
    let (adapter, reason) = select_dxgi_candidate(
        primary,
        hardware.iter().map(|(a, d)| (luid_key(d), a.clone())),
        software,
        |raw_adapter| {
            let adapter = instance.expose_dxgi_adapter(raw_adapter)?;
            surface.is_none_or(|s| adapter.is_surface_supported(s)).then_some(adapter)
        },
    )?;
    Some(Ok((Pick { adapter, reason, compositor: None }, count)))
}

fn luid_key(desc: &DXGI_ADAPTER_DESC1) -> (u32, i32) {
    (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart)
}

/// Probes `primary` candidates first (preserving their `Reason`), then remaining distinct
/// `hardware` candidates, and finally `software` (WARP) candidates with `Reason::LowPower`.
/// Stops immediately on the first accepted candidate so later sleeping GPUs are never probed.
fn select_dxgi_candidate<K, C, A>(
    primary: impl IntoIterator<Item = (K, C, Reason)>,
    hardware: impl IntoIterator<Item = (K, C)>,
    software: impl IntoIterator<Item = (K, C)>,
    mut try_expose: impl FnMut(C) -> Option<A>,
) -> Option<(A, Reason)>
where
    K: Copy + Eq,
{
    let mut tried: Vec<K> = Vec::new();
    for (key, candidate, reason) in primary
        .into_iter()
        .chain(hardware.into_iter().map(|(k, c)| (k, c, Reason::LowPower)))
        .chain(software.into_iter().map(|(k, c)| (k, c, Reason::LowPower)))
    {
        if tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if let Some(adapter) = try_expose(candidate) {
            return Some((adapter, reason));
        }
    }
    None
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
/// device on any hardware adapter.
pub(super) fn pick_software(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
) -> Option<Result<Pick, String>> {
    let factory = instance.raw_factory()?;
    let software: Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = (0..)
        .map_while(|i| {
            // SAFETY: `factory` is a live `IDXGIFactory4`; out-of-range `i` returns `DXGI_ERROR_NOT_FOUND`.
            unsafe { factory.EnumAdapters1(i) }.ok()
        })
        .filter_map(|a| {
            // SAFETY: `a` is a live `IDXGIAdapter1` returned by `EnumAdapters1`.
            unsafe { a.GetDesc1() }.ok().map(|d| (a, d))
        })
        .filter(|(_, d)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
        .collect();
    for (raw_adapter, _) in &software {
        let Some(adapter) = instance.expose_dxgi_adapter(raw_adapter.clone()) else {
            continue;
        };
        if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
            continue;
        }
        return Some(Ok(Pick {
            adapter,
            reason: Reason::SoftwareFallback,
            compositor: None,
        }));
    }
    Some(Err("no usable DXGI software adapter (WARP) is available".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{Reason, select_dxgi_candidate};

    #[test]
    fn primary_tier2_stops_without_probing_secondary_hardware_or_software() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "igpu", Reason::Display)],
            [(1, "igpu"), (2, "dgpu")],
            [(3, "warp")],
            |name| {
                probed.push(name);
                Some(name)
            },
        );
        assert_eq!(picked, Some(("igpu", Reason::Display)));
        assert_eq!(probed, ["igpu"]);
    }

    #[test]
    fn tier1_primary_falls_back_to_tier2_secondary_without_reprobing_primary() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "tier1-igpu", Reason::Display)],
            [(1, "tier1-igpu"), (2, "tier2-dgpu"), (3, "unused-gpu")],
            [(4, "warp")],
            |name| {
                probed.push(name);
                (name != "tier1-igpu").then_some(name)
            },
        );
        assert_eq!(picked, Some(("tier2-dgpu", Reason::LowPower)));
        assert_eq!(probed, ["tier1-igpu", "tier2-dgpu"]);
    }

    #[test]
    fn secondary_primary_candidate_keeps_primary_reason() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [
                (1u32, "tier1-gpu", Reason::EnvPower),
                (2, "tier2-gpu", Reason::EnvPower),
            ],
            [(1, "tier1-gpu"), (2, "tier2-gpu")],
            [(3, "warp")],
            |name| {
                probed.push(name);
                (name == "tier2-gpu").then_some(name)
            },
        );
        assert_eq!(picked, Some(("tier2-gpu", Reason::EnvPower)));
        assert_eq!(probed, ["tier1-gpu", "tier2-gpu"]);
    }

    #[test]
    fn all_tier1_hardware_falls_back_to_warp_or_none_when_unavailable() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a"), (2, "tier1-b")],
            [(3, "warp")],
            |name| {
                probed.push(name);
                (name == "warp").then_some(name)
            },
        );
        assert_eq!(picked, Some(("warp", Reason::LowPower)));
        assert_eq!(probed, ["tier1-a", "tier1-b", "warp"]);

        // `pick_quiet_with_requirement_and_choice` maps `Reason::LowPower` + software info to
        // `PickError::NoHardwareAdapter` when `hardware_only` is true.
        let (_, reason) = picked.unwrap();
        assert_ne!(reason, Reason::EnvName);
        let warp_info = crate::AdapterInfo::new(crate::DeviceType::Cpu, crate::Backend::Dx12);
        assert!(super::super::is_software_info(&warp_info));

        let none = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a")],
            [(2, "warp")],
            |_| Option::<&str>::None,
        );
        assert_eq!(none, None);
    }
}