//! Windows: adapter selection directly over DXGI's adapter list on Rune's direct DX12 instance,
//! probing only the chosen candidate for D3D12 Resource Binding Tier 2+ so sleeping discrete
//! GPUs stay asleep when the primary adapter qualifies.

use super::{Pick, PickError, Reason};
use crate::win_com::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_GPU_PREFERENCE_MINIMUM_POWER, DxWrapper,
    IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
};

/// The pick and how many hardware adapters DXGI lists. Returns `Ok(None)` strictly when delegating
/// (the instance has no DXGI factory, or an app adapter selector is installed without
/// `WGPU_ADAPTER_NAME`). When DXGI selection runs and no candidate qualifies, returns a definitive
/// `Err(PickError)` so callers never fall through to metadata-only enumeration of rejected Tier 1
/// adapters. When `hardware_only` is `true`, software (WARP) adapters are never probed (except
/// when explicitly pinned via `WGPU_ADAPTER_NAME`).
pub(super) fn pick(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
    presented: bool,
    hardware_only: bool,
    app_choice: Option<Option<usize>>,
) -> Result<Option<(Pick, usize)>, PickError> {
    let env_name = rune_core::env::var("WGPU_ADAPTER_NAME");
    let selector_wants_pick = match app_choice {
        Some(Some(_)) => true,
        Some(None) => false,
        None => crate::selector::is_set(),
    };
    if env_name.is_none() && selector_wants_pick {
        return Ok(None);
    }
    let Some(factory) = instance.raw_factory() else {
        return Ok(None);
    };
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
        // unusable ones just like `by_name`. Explicit pins bypass `hardware_only`.
        let adapter = select_dxgi_by_name(
            &wanted,
            all.iter().map(|(a, d)| (description(d), a.clone())),
            |raw_adapter| {
                let adapter = instance
                    .expose_dxgi_adapter(raw_adapter)
                    .ok_or("unsupported D3D12 adapter or Resource Binding Tier 1")?;
                if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
                    return Err("can't present to this window");
                }
                Ok(adapter)
            },
        )?;
        return Ok(Some((Pick { adapter, reason: Reason::EnvName, compositor: None }, count)));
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
    let software_entries: Vec<(&IDXGIAdapter1, &DXGI_ADAPTER_DESC1)> = all
        .iter()
        .filter_map(|(a, d)| (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0).then_some((a, d)))
        .collect();
    let (adapter, reason) = select_dxgi_candidate(
        primary,
        hardware.iter().map(|(a, d)| (luid_key(d), a.clone())),
        software_entries.iter().map(|(a, d)| (luid_key(d), (*a).clone())),
        hardware_only,
        |raw_adapter| {
            let adapter = instance.expose_dxgi_adapter(raw_adapter)?;
            surface.is_none_or(|s| adapter.is_surface_supported(s)).then_some(adapter)
        },
    )
    .map_err(|err| match err {
        PickError::NoHardwareAdapter(_) if count == 0 => software_entries
            .first()
            .map(|(_, d)| format!("only software GPU adapter available ({})", description(d)))
            .map_or(err, PickError::NoHardwareAdapter),
        other => other,
    })?;
    Ok(Some((Pick { adapter, reason, compositor: None }, count)))
}

/// Evaluates an app adapter selector against zero-device enumerated DXGI adapters and, when the
/// selector returns `None`, an out-of-bounds/unusable index, or a software/deferred adapter under
/// `hardware_only`, delegates straight back to [`pick`] with `app_choice = Some(None)` so fallback
/// selection never enters `request_adapter`'s `request_warp_adapter()` `D3D12CreateDevice` path.
pub(super) fn pick_with_selector(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
    presented: bool,
    hardware_only: bool,
    app_selector: &super::AppSelector<'_>,
    compositor: Option<&str>,
) -> Result<Option<(Pick, Option<usize>)>, PickError> {
    if instance.raw_factory().is_none()
        || matches!(app_selector, super::AppSelector::None | super::AppSelector::Preselected(None))
    {
        return Ok(None);
    }
    let mut adapters = rune_core::task::block_on(
        instance.enumerate_adapters(crate::backend::default_wgpu_backends()),
    );
    let infos: Vec<_> = adapters
        .iter()
        .map(|a| (a.get_info(), surface.is_none_or(|s| a.is_surface_supported(s))))
        .collect();
    let count = Some(infos.iter().filter(|(info, _)| !super::is_software_info(info)).count());
    let chosen = match app_selector {
        super::AppSelector::Callback(selector) => super::by_selector((*selector).as_ref(), compositor, &infos),
        super::AppSelector::Preselected(index) => super::by_selected_index(*index, compositor, &infos),
        super::AppSelector::None => None,
    };
    if let Some(index) = chosen
        && (!hardware_only || !super::is_auto_deferred_info(&infos[index].0))
    {
        return Ok(Some((
            Pick { adapter: adapters.swap_remove(index), reason: Reason::AppAdapter, compositor: compositor.map(str::to_owned) },
            count,
        )));
    }
    let Some((picked, n)) = pick(instance, surface, presented, hardware_only, Some(None))? else {
        return Ok(None);
    };
    if hardware_only && picked.reason != Reason::EnvName {
        let info = picked.adapter.get_info();
        if super::is_software_info(&info) {
            let label = if info.name.is_empty() { format!("{:?}", info.device_type) } else { info.name };
            return Err(PickError::NoHardwareAdapter(format!("only software GPU adapter available ({label})")));
        }
    }
    Ok(Some((picked, Some(n))))
}

fn luid_key(desc: &DXGI_ADAPTER_DESC1) -> (u32, i32) {
    (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart)
}

fn select_dxgi_by_name<C, A>(
    wanted: &str,
    candidates: impl IntoIterator<Item = (String, C)>,
    mut try_expose: impl FnMut(C) -> Result<A, &'static str>,
) -> Result<A, PickError> {
    let mut tried = Vec::new();
    for (label, candidate) in candidates {
        if !super::contains_ignore_case(&label, wanted) {
            continue;
        }
        match try_expose(candidate) {
            Ok(adapter) => return Ok(adapter),
            Err(why) => tried.push(format!("{label:?} ({why})")),
        }
    }
    let error = if tried.is_empty() {
        format!("no GPU adapter matches WGPU_ADAPTER_NAME={wanted:?}")
    } else {
        format!("WGPU_ADAPTER_NAME={wanted:?} matched {}, none usable", tried.join(", "))
    };
    Err(PickError::Unavailable(error))
}

/// Probes `primary` candidates first (preserving their `Reason`), then remaining distinct
/// `hardware` candidates with `Reason::LowPower`. When `hardware_only` is `false`, also probes
/// `software` (WARP) candidates with `Reason::LowPower`; when `hardware_only` is `true`,
/// `software` is never iterated or probed. Stops immediately on the first accepted candidate so
/// later sleeping GPUs are never probed.
fn select_dxgi_candidate<K, C, A>(
    primary: impl IntoIterator<Item = (K, C, Reason)>,
    hardware: impl IntoIterator<Item = (K, C)>,
    software: impl IntoIterator<Item = (K, C)>,
    hardware_only: bool,
    mut try_expose: impl FnMut(C) -> Option<A>,
) -> Result<(A, Reason), PickError>
where
    K: Copy + Eq,
{
    let mut tried: Vec<K> = Vec::new();
    for (key, candidate, reason) in primary
        .into_iter()
        .chain(hardware.into_iter().map(|(k, c)| (k, c, Reason::LowPower)))
    {
        if tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if let Some(adapter) = try_expose(candidate) {
            return Ok((adapter, reason));
        }
    }
    let tried_hardware = !tried.is_empty();
    if hardware_only {
        let msg = if tried_hardware {
            "no qualifying hardware DX12 adapter available (Resource Binding Tier 2+ required)"
        } else {
            "no hardware DX12 adapter available"
        };
        return Err(PickError::NoHardwareAdapter(msg.to_owned()));
    }
    for (key, candidate) in software {
        if tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if let Some(adapter) = try_expose(candidate) {
            return Ok((adapter, Reason::LowPower));
        }
    }
    let msg = if tried_hardware {
        "no usable DX12 adapter available (hardware failed Resource Binding Tier 2+ check or surface support, and no software adapter qualified)"
    } else {
        "no usable DX12 adapter available"
    };
    Err(PickError::Unavailable(msg.to_owned()))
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
    use super::{PickError, Reason, select_dxgi_by_name, select_dxgi_candidate};

    #[test]
    fn primary_tier2_stops_without_probing_secondary_hardware_or_software() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "igpu", Reason::Display)],
            [(1, "igpu"), (2, "dgpu")],
            [(3, "warp")],
            false,
            |name| {
                probed.push(name);
                Some(name)
            },
        );
        assert_eq!(picked, Ok(("igpu", Reason::Display)));
        assert_eq!(probed, ["igpu"]);
    }

    #[test]
    fn tier1_primary_falls_back_to_tier2_secondary_without_reprobing_primary() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "tier1-igpu", Reason::Display)],
            [(1, "tier1-igpu"), (2, "tier2-dgpu"), (3, "unused-gpu")],
            [(4, "warp")],
            false,
            |name| {
                probed.push(name);
                (name != "tier1-igpu").then_some(name)
            },
        );
        assert_eq!(picked, Ok(("tier2-dgpu", Reason::LowPower)));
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
            true,
            |name| {
                probed.push(name);
                (name == "tier2-gpu").then_some(name)
            },
        );
        assert_eq!(picked, Ok(("tier2-gpu", Reason::EnvPower)));
        assert_eq!(probed, ["tier1-gpu", "tier2-gpu"]);
    }

    #[test]
    fn hardware_only_all_tier1_returns_no_hardware_without_probing_warp() {
        let mut probed = Vec::new();
        let panic_software = std::iter::from_fn(|| -> Option<(u32, &str)> {
            panic!("software (WARP) must never be probed when hardware_only is true")
        });
        let err: Result<(&str, Reason), PickError> = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a"), (2, "tier1-b")],
            panic_software,
            true,
            |name| {
                probed.push(name);
                None
            },
        );
        assert!(matches!(err, Err(PickError::NoHardwareAdapter(_))), "got {err:?}");
        assert_eq!(probed, ["tier1-a", "tier1-b"]);

        let mut empty_probed = Vec::new();
        let panic_software_empty = std::iter::from_fn(|| -> Option<(u32, &str)> {
            panic!("software (WARP) must never be probed when hardware_only is true")
        });
        let empty_err: Result<(&str, Reason), PickError> = select_dxgi_candidate(
            std::iter::empty::<(u32, &str, Reason)>(),
            std::iter::empty::<(u32, &str)>(),
            panic_software_empty,
            true,
            |name| {
                empty_probed.push(name);
                None
            },
        );
        assert!(matches!(empty_err, Err(PickError::NoHardwareAdapter(_))), "got {empty_err:?}");
        assert!(empty_probed.is_empty());
    }

    #[test]
    fn all_tier1_hardware_falls_back_to_warp_or_returns_unavailable_err() {
        let mut probed = Vec::new();
        let picked = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a"), (2, "tier1-b")],
            [(3, "warp")],
            false,
            |name| {
                probed.push(name);
                (name == "warp").then_some(name)
            },
        );
        assert_eq!(picked, Ok(("warp", Reason::LowPower)));
        assert_eq!(probed, ["tier1-a", "tier1-b", "warp"]);

        let mut unavail_probed = Vec::new();
        let unavail = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a")],
            [(2, "warp")],
            false,
            |name| {
                unavail_probed.push(name);
                Option::<&str>::None
            },
        );
        assert!(matches!(unavail, Err(PickError::Unavailable(_))), "got {unavail:?}");
        assert_eq!(unavail_probed, ["tier1-a", "warp"]);

        let no_sw = select_dxgi_candidate(
            [(1u32, "tier1-a", Reason::Display)],
            [(1, "tier1-a")],
            std::iter::empty::<(u32, &str)>(),
            false,
            |_| Option::<&str>::None,
        );
        assert!(matches!(no_sw, Err(PickError::Unavailable(_))), "got {no_sw:?}");
    }

    #[test]
    fn explicit_name_override_matches_warp_and_skips_unusable_tier1() {
        let mut probed = Vec::new();
        let picked = select_dxgi_by_name(
            "basic render",
            [
                ("Legacy Tier 1 GPU".to_owned(), "tier1"),
                ("Microsoft Basic Render Driver".to_owned(), "headless-warp"),
                ("Microsoft Basic Render Driver".to_owned(), "warp"),
            ],
            |candidate| {
                probed.push(candidate);
                if candidate == "warp" {
                    Ok(candidate)
                } else {
                    Err("unsupported D3D12 adapter or Resource Binding Tier 1")
                }
            },
        );
        assert_eq!(picked, Ok("warp"));
        assert_eq!(probed, ["headless-warp", "warp"]);

        let err = select_dxgi_by_name(
            "legacy",
            [("Legacy Tier 1 GPU".to_owned(), "tier1")],
            |_| Err::<&str, _>("unsupported D3D12 adapter or Resource Binding Tier 1"),
        )
        .unwrap_err();
        let msg = match err {
            PickError::Unavailable(msg) => msg,
            other => panic!("expected Unavailable, got {other:?}"),
        };
        assert!(msg.contains("Resource Binding Tier 1"), "got {msg}");

        let missing = select_dxgi_by_name(
            "nonexistent",
            [("Legacy Tier 1 GPU".to_owned(), "tier1")],
            Ok::<&str, &'static str>,
        )
        .unwrap_err();
        assert!(matches!(missing, PickError::Unavailable(ref m) if m.contains("WGPU_ADAPTER_NAME=")));
    }
}