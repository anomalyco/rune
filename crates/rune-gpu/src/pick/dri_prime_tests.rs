use std::sync::Arc;

use super::{DriPrime, parse, select};
use crate::fallback::Policy;
use crate::pick::{
    AppSelector, Reason, is_auto_deferred_info, pick_with_selector_and_requirement as pick_sel,
};
use crate::selector::AdapterSelector;
use crate::{AdapterInfo, Backend, DeviceType, PowerPreference};

fn gpu(
    name: &str,
    backend: Backend,
    ty: DeviceType,
    pci: &str,
    vendor: u32,
    device: u32,
) -> AdapterInfo {
    let mut info = AdapterInfo::new(ty, backend);
    info.name = name.to_owned();
    info.device_pci_bus_id = pci.to_owned();
    info.vendor = vendor;
    info.device = device;
    info
}

#[test]
fn parse_accepts_mesa_forms_and_trailing_bang() {
    assert_eq!(parse("1"), Some(DriPrime::Index(1)));
    assert_eq!(parse("2!"), Some(DriPrime::Index(2)));
    assert_eq!(parse(" 3 "), Some(DriPrime::Index(3)));
    assert_eq!(
        parse("pci-0000_64_00_0"),
        Some(DriPrime::Pci("0000:64:00.0".to_owned()))
    );
    assert_eq!(
        parse("PCI-0000_C5_00_0!"),
        Some(DriPrime::Pci("0000:c5:00.0".to_owned()))
    );
    assert_eq!(parse("10de:2820"), Some(DriPrime::VendorDevice(0x10de, 0x2820)));
    assert_eq!(parse("10DE:2820!"), Some(DriPrime::VendorDevice(0x10de, 0x2820)));
    assert_eq!(parse("10005:0"), Some(DriPrime::VendorDevice(0x10005, 0)));
}

#[test]
fn parse_rejects_empty_zero_and_malformed_values() {
    for bad in [
        "",
        "   ",
        "!",
        "0",
        "00",
        "0!",
        "1!!",
        "+1",
        "-1",
        "99999999999999999999999999999999",
        "pci-",
        "pci-0000_64_00",
        "pci-0000_64_00_0_1",
        "pci-000_64_00_0",
        "pci-0000_zz_00_0",
        "pci-0000:64:00.0",
        "10de:",
        ":2820",
        "10de:2820:0",
        "+10de:2820",
        "0x10de:0x2820",
        "0:0",
        "123456789:1",
        "nvidia",
        "éééé",
    ] {
        assert_eq!(parse(bad), None, "expected None for {bad:?}");
    }
}

#[test]
fn select_index_skips_compositor_software_and_unusable_adapters() {
    let igpu = gpu("AMD iGPU", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:c5:00.0", 0x1002, 0x1900);
    let dgpu1 = gpu("NVIDIA RTX 4070", Backend::Vulkan, DeviceType::DiscreteGpu, "0000:01:00.0", 0x10de, 0x2820);
    let dgpu2 = gpu("AMD RX 7900", Backend::Vulkan, DeviceType::DiscreteGpu, "0000:64:00.0", 0x1002, 0x744c);
    let sw = gpu("llvmpipe", Backend::Vulkan, DeviceType::Cpu, "", 0x10005, 0);

    let list = [(sw.clone(), true), (igpu.clone(), true), (dgpu1.clone(), true), (dgpu2.clone(), true)];
    assert_eq!(select(&DriPrime::Index(1), Some("0000:C5:00.0"), &list), Some(2));
    assert_eq!(select(&DriPrime::Index(2), Some("0000:c5:00.0"), &list), Some(3));
    assert_eq!(select(&DriPrime::Index(3), Some("0000:c5:00.0"), &list), None);

    // Works when Mesa's device-select layer already moved the dGPU to index 0 or hid the iGPU.
    let reordered = [(dgpu1.clone(), true), (igpu.clone(), true)];
    assert_eq!(select(&DriPrime::Index(1), Some("0000:c5:00.0"), &reordered), Some(0));
    let hidden = [(dgpu1.clone(), true)];
    assert_eq!(select(&DriPrime::Index(1), Some("0000:c5:00.0"), &hidden), Some(0));

    // Compositor on the dGPU offloads to the iGPU.
    assert_eq!(select(&DriPrime::Index(1), Some("0000:01:00.0"), &reordered), Some(1));

    // Single GPU plus software rasterizer does not offload to llvmpipe.
    let single = [(igpu.clone(), true), (sw, true)];
    assert_eq!(select(&DriPrime::Index(1), Some("0000:c5:00.0"), &single), None);

    // Unusable dGPU is skipped.
    let unusable = [(igpu, true), (dgpu1, false), (dgpu2, true)];
    assert_eq!(select(&DriPrime::Index(1), Some("0000:c5:00.0"), &unusable), Some(2));
}

#[test]
fn select_index_without_compositor_excludes_default_low_power_gpu() {
    let igpu = gpu("Intel iGPU", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:00:02.0", 0x8086, 0x9a49);
    let dgpu = gpu("NVIDIA dGPU", Backend::Vulkan, DeviceType::DiscreteGpu, "0000:01:00.0", 0x10de, 0x2820);

    // Regardless of enumeration order, the integrated GPU is the default and DRI_PRIME=1 picks dGPU.
    let normal = [(igpu.clone(), true), (dgpu.clone(), true)];
    assert_eq!(select(&DriPrime::Index(1), None, &normal), Some(1));
    assert_eq!(select(&DriPrime::Index(1), Some(""), &normal), Some(1));
    let reordered = [(dgpu, true), (igpu, true)];
    assert_eq!(select(&DriPrime::Index(1), None, &reordered), Some(0));

    // Non-PCI adapters (empty PCI bus ID) still exclude the default adapter by index.
    let soc_a = gpu("SoC A", Backend::Vulkan, DeviceType::IntegratedGpu, "", 0x1, 0x1);
    let soc_b = gpu("SoC B", Backend::Vulkan, DeviceType::DiscreteGpu, "", 0x2, 0x2);
    assert_eq!(select(&DriPrime::Index(1), None, &[(soc_a, true), (soc_b, true)]), Some(1));
}

#[test]
fn select_pci_vendor_device_and_index_prefer_vulkan_over_gl() {
    let igpu_vk = gpu("AMD iGPU", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:c5:00.0", 0x1002, 0x1900);
    let dgpu_gl = gpu("NVIDIA GL", Backend::Gl, DeviceType::DiscreteGpu, "0000:64:00.0", 0x10de, 0x2820);
    let dgpu_vk = gpu("NVIDIA VK", Backend::Vulkan, DeviceType::DiscreteGpu, "0000:64:00.0", 0x10de, 0x2820);
    let list = [(igpu_vk, true), (dgpu_gl.clone(), true), (dgpu_vk, true)];

    assert_eq!(select(&parse("pci-0000_64_00_0").unwrap(), Some("0000:c5:00.0"), &list), Some(2));
    assert_eq!(select(&parse("10de:2820").unwrap(), Some("0000:c5:00.0"), &list), Some(2));
    assert_eq!(select(&parse("1").unwrap(), Some("0000:c5:00.0"), &list), Some(2));

    // Falls back to GL when no Vulkan adapter matches.
    let gl_only = [(dgpu_gl, true)];
    assert_eq!(select(&parse("10de:2820").unwrap(), None, &gl_only), Some(0));
    assert_eq!(select(&parse("10de:ffff").unwrap(), None, &gl_only), None);
}

#[test]
fn pick_precedence_reason_and_fallback_for_dri_prime() {
    let igpu = gpu("AMD iGPU", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:c5:00.0", 0x1002, 0x1900);
    let dgpu = gpu("NVIDIA RTX 4070", Backend::Vulkan, DeviceType::DiscreteGpu, "0000:64:00.0", 0x10de, 0x2820);
    let sw = gpu("llvmpipe", Backend::Vulkan, DeviceType::Cpu, "", 0x10005, 0);
    let defer_label = |a: &AdapterInfo| is_auto_deferred_info(a).then(|| a.name.clone());
    let mk_enum = || {
        let (a0, a1, a2) = (igpu.clone(), dgpu.clone(), sw.clone());
        move || (vec![a0.clone(), a1.clone(), a2.clone()], vec![(a0.clone(), true), (a1.clone(), true), (a2.clone(), true)])
    };
    let pick_igpu: AdapterSelector = Arc::new(|_| Some(0));

    // DRI_PRIME beats app selector, power preference, and compositor GPU, and counts as from_env
    // with Policy::Automatic (matching WGPU_POWER_PREF).
    for value in ["1", "pci-0000_64_00_0", "10de:2820!"] {
        let (picked, reason, count) = pick_sel(
            None,
            Some(value),
            AppSelector::Callback(&pick_igpu),
            Some(PowerPreference::LowPower),
            Some(PowerPreference::LowPower),
            Some("0000:c5:00.0"),
            Vec::new,
            true,
            true,
            true,
            mk_enum(),
            |_| Err("DRI_PRIME should win".to_owned()),
            defer_label,
        )
        .unwrap();
        assert_eq!((picked.name.as_str(), reason, count), ("NVIDIA RTX 4070", Reason::DriPrime, Some(2)));
        assert!(reason.is_from_env());
        assert_eq!(reason.policy(), Policy::Automatic);
        assert_eq!(reason.describe(), "DRI_PRIME");
    }

    // WGPU_ADAPTER_NAME still beats DRI_PRIME.
    let (picked, reason, _) = pick_sel(
        Some("AMD"),
        Some("1"),
        AppSelector::None,
        None,
        None,
        Some("0000:c5:00.0"),
        Vec::new,
        true,
        true,
        true,
        mk_enum(),
        |_| Err("WGPU_ADAPTER_NAME should win".to_owned()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason), ("AMD iGPU", Reason::EnvName));

    // Unmatched DRI_PRIME leaves the usual compositor choice standing.
    for value in ["2", "pci-0000_99_00_0", "10de:dead", "0", "bogus"] {
        let (picked, reason, _) = pick_sel(
            None,
            Some(value),
            AppSelector::None,
            None,
            None,
            Some("0000:c5:00.0"),
            Vec::new,
            true,
            true,
            true,
            mk_enum(),
            |_| Err("compositor should win".to_owned()),
            defer_label,
        )
        .unwrap();
        assert_eq!((picked.name.as_str(), reason), ("AMD iGPU", Reason::Compositor), "value={value:?}");
    }

    // Empty / "0" / malformed DRI_PRIME does not enumerate adapters unnecessarily.
    let mut enum_calls = 0;
    let (picked, reason, _) = pick_sel(
        None,
        Some("0"),
        AppSelector::None,
        Some(PowerPreference::LowPower),
        None,
        None,
        Vec::new,
        false,
        false,
        false,
        || {
            enum_calls += 1;
            (Vec::new(), Vec::new())
        },
        |_| Ok(igpu.clone()),
        defer_label,
    )
    .unwrap();
    assert_eq!((enum_calls, picked.name.as_str(), reason), (0, "AMD iGPU", Reason::EnvPower));

    // Explicit software vendor:device is deferred under hardware_only and accepted otherwise.
    let (picked, reason, _) = pick_sel(
        None,
        Some("10005:0"),
        AppSelector::None,
        None,
        None,
        Some("0000:c5:00.0"),
        Vec::new,
        true,
        true,
        true,
        mk_enum(),
        |_| Err("compositor should win".to_owned()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason), ("AMD iGPU", Reason::Compositor));
    let (picked, reason, _) = pick_sel(
        None,
        Some("10005:0"),
        AppSelector::None,
        None,
        None,
        Some("0000:c5:00.0"),
        Vec::new,
        false,
        false,
        false,
        mk_enum(),
        |_| Err("DRI_PRIME should win".to_owned()),
        defer_label,
    )
    .unwrap();
    assert_eq!((picked.name.as_str(), reason), ("llvmpipe", Reason::DriPrime));
}
