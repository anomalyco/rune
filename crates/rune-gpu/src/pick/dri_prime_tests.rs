use std::sync::Arc;

use super::DriPrime;
use crate::Backend::{Gl, Vulkan};
use crate::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
use crate::PowerPreference::{HighPerformance, LowPower};
use crate::fallback::Policy;
use crate::pick::{
    AppSelector, Reason, is_auto_deferred_info, pick_with_dri_prime_and_requirement,
};
use crate::selector::AdapterSelector;

fn vk_adapter(
    name: &str,
    device_type: crate::DeviceType,
    vendor: u32,
    device: u32,
    pci: &str,
) -> crate::AdapterInfo {
    crate::AdapterInfo {
        name: name.into(),
        vendor,
        device,
        device_pci_bus_id: pci.into(),
        driver: "Vulkan".into(),
        ..crate::AdapterInfo::new(device_type, Vulkan)
    }
}

#[test]
fn parses_mesa_dri_prime_forms_and_rejects_invalid_or_zero() {
    assert_eq!(DriPrime::parse("1"), Some(DriPrime::Index(1)));
    assert_eq!(DriPrime::parse("2"), Some(DriPrime::Index(2)));
    assert_eq!(DriPrime::parse("1!"), Some(DriPrime::Index(1)));
    assert_eq!(DriPrime::parse("2!"), Some(DriPrime::Index(2)));

    assert_eq!(
        DriPrime::parse("pci-0000_64_00_0"),
        Some(DriPrime::Pci("0000:64:00.0".into()))
    );
    assert_eq!(
        DriPrime::parse("pci-0000_64_00_0!"),
        Some(DriPrime::Pci("0000:64:00.0".into()))
    );
    assert_eq!(
        DriPrime::parse("PCI-0000_C5_00_0"),
        Some(DriPrime::Pci("0000:c5:00.0".into()))
    );

    assert_eq!(
        DriPrime::parse("10de:2820"),
        Some(DriPrime::VendorDevice(0x10de, 0x2820))
    );
    assert_eq!(
        DriPrime::parse("10DE:2820!"),
        Some(DriPrime::VendorDevice(0x10de, 0x2820))
    );
    assert_eq!(
        DriPrime::parse("0x10de:0x2820"),
        Some(DriPrime::VendorDevice(0x10de, 0x2820))
    );

    for invalid in [
        "",
        "!",
        "0",
        "0!",
        "1!!",
        "-1",
        "+1",
        "1a",
        "true",
        "pci-",
        "pci-0000_64_00",
        "pci-0000_64_00_0_0",
        "pci-000_64_00_0",
        "pci-0000:64:00.0",
        "pci-zzzz_00_00_0",
        "10de:",
        ":2820",
        "10de:2820:00",
        "+10de:2820",
        "0x:0x",
        "gggg:0000",
    ] {
        assert_eq!(DriPrime::parse(invalid), None, "expected None for {invalid:?}");
    }
}

#[test]
fn dri_prime_selects_requested_vulkan_gpu_and_falls_back_when_unmatched() {
    let igpu = vk_adapter("AMD Radeon 890M", IntegratedGpu, 0x1002, 0x150e, "0000:c5:00.0");
    let dgpu = vk_adapter("NVIDIA GeForce RTX 4060", DiscreteGpu, 0x10de, 0x2820, "0000:64:00.0");
    let dgpu_gl = crate::AdapterInfo { backend: Gl, ..dgpu.clone() };
    let sw = vk_adapter("llvmpipe", Cpu, 0x10005, 0, "");
    let compositor = Some("0000:c5:00.0");

    let run = |prime: Option<&str>, list: Vec<(crate::AdapterInfo, bool)>| {
        let mut enum_calls = 0usize;
        let res = pick_with_dri_prime_and_requirement(
            None,
            prime,
            AppSelector::None,
            None,
            None,
            compositor,
            Vec::new,
            true,
            true,
            false,
            || {
                enum_calls += 1;
                let adapters: Vec<_> = list.iter().map(|(i, _)| i.name.clone()).collect();
                (adapters, list.clone())
            },
            |_| Err("unexpected request".into()),
            |_| None,
        )
        .unwrap();
        (res.0, res.1, res.2, enum_calls)
    };

    let standard = vec![(igpu.clone(), true), (dgpu.clone(), true), (sw.clone(), true)];
    let mesa_reordered = vec![(dgpu.clone(), true), (igpu.clone(), true), (sw.clone(), true)];
    let strict_hidden = vec![(dgpu.clone(), true)];
    let with_gl_first = vec![(dgpu_gl.clone(), true), (igpu.clone(), true), (dgpu.clone(), true)];

    // Default without DRI_PRIME keeps the compositor's integrated GPU.
    assert_eq!(run(None, standard.clone()), ("AMD Radeon 890M".into(), Reason::Compositor, Some(2), 1));

    // DRI_PRIME=1 / 1! picks the discrete GPU regardless of Mesa layer reordering or `!` hiding.
    for prime in ["1", "1!"] {
        for list in [&standard, &mesa_reordered, &strict_hidden, &with_gl_first] {
            let (name, reason, _, calls) = run(Some(prime), list.clone());
            assert_eq!((name.as_str(), reason, calls), ("NVIDIA GeForce RTX 4060", Reason::DriPrime, 1));
        }
    }

    // PCI bus address and vendor:device forms (with or without `!`) select the exact Vulkan GPU.
    for prime in [
        "pci-0000_64_00_0",
        "pci-0000_64_00_0!",
        "PCI-0000_64_00_0",
        "10de:2820",
        "10DE:2820!",
    ] {
        let (name, reason, _, calls) = run(Some(prime), with_gl_first.clone());
        assert_eq!((name.as_str(), reason, calls), ("NVIDIA GeForce RTX 4060", Reason::DriPrime, 1));
    }

    // Explicit PCI or vendor:device targeting the compositor's GPU selects it directly.
    for prime in ["pci-0000_c5_00_0", "1002:150e"] {
        let (name, reason, _, calls) = run(Some(prime), standard.clone());
        assert_eq!((name.as_str(), reason, calls), ("AMD Radeon 890M", Reason::DriPrime, 1));
    }

    // Unmatched index, PCI, vendor:device, or unusable target falls back to the compositor's GPU
    // while enumerating adapters only once.
    for prime in ["2", "pci-0000_99_00_0", "ffff:ffff", "0", "0!", "bogus"] {
        let (name, reason, _, calls) = run(Some(prime), standard.clone());
        assert_eq!((name.as_str(), reason, calls), ("AMD Radeon 890M", Reason::Compositor, 1), "prime={prime}");
    }
    let unusable_dgpu = vec![(igpu.clone(), true), (dgpu.clone(), false)];
    for prime in ["1", "pci-0000_64_00_0", "10de:2820"] {
        let (name, reason, _, calls) = run(Some(prime), unusable_dgpu.clone());
        assert_eq!((name.as_str(), reason, calls), ("AMD Radeon 890M", Reason::Compositor, 1), "prime={prime}");
    }

    // Single-GPU system with llvmpipe: DRI_PRIME=1 must never pick software rendering.
    let single_gpu = vec![(igpu.clone(), true), (sw.clone(), true)];
    let (name, reason, _, calls) = run(Some("1"), single_gpu);
    assert_eq!((name.as_str(), reason, calls), ("AMD Radeon 890M", Reason::Compositor, 1));
}

#[test]
fn dri_prime_nth_index_handles_three_gpus_and_missing_compositor_pci() {
    let intel = vk_adapter("Intel Iris Xe", IntegratedGpu, 0x8086, 0x9a49, "0000:00:02.0");
    let amd = vk_adapter("AMD Radeon RX 7900", DiscreteGpu, 0x1002, 0x744c, "0000:01:00.0");
    let nvidia = vk_adapter("NVIDIA GeForce RTX 4060", DiscreteGpu, 0x10de, 0x2820, "0000:64:00.0");
    let sw = vk_adapter("llvmpipe", Cpu, 0x10005, 0, "");

    let three = [
        (intel.clone(), true),
        (amd.clone(), true),
        (nvidia.clone(), true),
        (sw.clone(), true),
    ];
    assert_eq!(DriPrime::parse("1").unwrap().pick(Some("0000:00:02.0"), &three), Some(1));
    assert_eq!(DriPrime::parse("2").unwrap().pick(Some("0000:00:02.0"), &three), Some(2));
    assert_eq!(DriPrime::parse("3").unwrap().pick(Some("0000:00:02.0"), &three), None);

    // Without a compositor PCI (e.g. X11/headless), DRI_PRIME=1 picks the non-default GPU
    // regardless of whether the discrete or integrated GPU was enumerated first.
    let igpu_first = [(intel.clone(), true), (nvidia.clone(), true), (sw.clone(), true)];
    let dgpu_first = [(nvidia.clone(), true), (intel.clone(), true), (sw.clone(), true)];
    assert_eq!(DriPrime::parse("1").unwrap().pick(None, &igpu_first), Some(1));
    assert_eq!(DriPrime::parse("1").unwrap().pick(None, &dgpu_first), Some(0));
    assert_eq!(DriPrime::parse("1").unwrap().pick(None, &[(intel, true), (sw, true)]), None);
}

#[test]
fn dri_prime_precedence_env_flags_policy_and_hardware_only() {
    let igpu = vk_adapter("AMD Radeon 890M", IntegratedGpu, 0x1002, 0x150e, "0000:c5:00.0");
    let dgpu = vk_adapter("NVIDIA GeForce RTX 4060", DiscreteGpu, 0x10de, 0x2820, "0000:64:00.0");
    let kepler = vk_adapter("NVIDIA GeForce GTX 650 (NVK GK107)", DiscreteGpu, 0x10de, 0x0fc6, "0000:01:00.0");
    let defer_label = |a: &crate::AdapterInfo| is_auto_deferred_info(a).then(|| a.name.clone());
    let mk_pair = || {
        (
            vec![igpu.clone(), dgpu.clone()],
            vec![(igpu.clone(), true), (dgpu.clone(), true)],
        )
    };
    let pick_igpu: AdapterSelector = Arc::new(|_| Some(0));

    // Reason::DriPrime is from_env (so translucency won't swap it back) with Automatic policy.
    assert!(Reason::DriPrime.is_from_env());
    assert_eq!(Reason::DriPrime.policy(), Policy::Automatic);
    assert_eq!(Reason::DriPrime.describe(), "DRI_PRIME");

    // 1. WGPU_ADAPTER_NAME beats DRI_PRIME and stays Policy::Pinned.
    let (picked, reason, _) = pick_with_dri_prime_and_requirement(
        Some("Radeon"),
        Some("1"),
        AppSelector::Callback(&pick_igpu),
        Some(HighPerformance),
        Some(LowPower),
        Some("0000:c5:00.0"),
        Vec::new,
        true,
        true,
        false,
        mk_pair,
        |_| Err("no request".into()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason, reason.policy()), ("AMD Radeon 890M", Reason::EnvName, Policy::Pinned));

    // 2. DRI_PRIME beats app selector, WGPU_POWER_PREF, app power preference, and compositor.
    let (picked, reason, _) = pick_with_dri_prime_and_requirement(
        None,
        Some("1"),
        AppSelector::Callback(&pick_igpu),
        Some(LowPower),
        Some(LowPower),
        Some("0000:c5:00.0"),
        Vec::new,
        true,
        true,
        true,
        mk_pair,
        |_| Err("DRI_PRIME wins".into()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason), ("NVIDIA GeForce RTX 4060", Reason::DriPrime));

    // 3. DRI_PRIME=0 does not enumerate adapters when power preference handles the pick.
    let mut enum_calls = 0usize;
    let (picked, reason, _) = pick_with_dri_prime_and_requirement(
        None,
        Some("0"),
        AppSelector::None,
        Some(HighPerformance),
        None,
        None,
        Vec::new,
        false,
        false,
        false,
        || {
            enum_calls += 1;
            mk_pair()
        },
        |_| Ok(dgpu.clone()),
        defer_label,
    )
    .unwrap();
    assert_eq!((enum_calls, picked.name.as_str(), reason), (0, "NVIDIA GeForce RTX 4060", Reason::EnvPower));

    // 4. Under hardware_only, an auto-deferred Kepler NVK match falls through to healthy hardware.
    let mk_kepler = || {
        (
            vec![igpu.clone(), kepler.clone()],
            vec![(igpu.clone(), true), (kepler.clone(), true)],
        )
    };
    let (picked, reason, _) = pick_with_dri_prime_and_requirement(
        None,
        Some("1"),
        AppSelector::None,
        None,
        None,
        Some("0000:c5:00.0"),
        Vec::new,
        true,
        true,
        true,
        mk_kepler,
        |_| Err("compositor wins".into()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason), ("AMD Radeon 890M", Reason::Compositor));
}
