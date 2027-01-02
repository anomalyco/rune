//! Tests for DX12 adapter UMA classification and propagation across `wrap_adapter_inner`,
//! `qualify_tier2`, `request_device`, and `adopt_device_and_queue`.

use std::sync::{Arc, OnceLock};

use crate::types::{AdapterInfo, Backend, DeviceDescriptor, DeviceType, InstanceFlags};

use super::Dx12Instance;
use super::adapter::{
    DISCRETE_VRAM_HEURISTIC_BYTES, classify_dx12_device_type, record_resolved_uma,
};

#[test]
fn classify_dx12_device_type_prefers_authoritative_uma_and_keeps_warp_cpu() {
    let carve_out_1gib = 1024 * 1024 * 1024;
    let carve_out_256mib = 256 * 1024 * 1024;

    // WARP / software adapters stay `DeviceType::Cpu` even when `UMA = 1` or VRAM > 512 MiB.
    for vram in [0, carve_out_256mib, DISCRETE_VRAM_HEURISTIC_BYTES, carve_out_1gib] {
        for uma in [None, Some(true), Some(false)] {
            assert_eq!(
                classify_dx12_device_type(true, vram, uma),
                DeviceType::Cpu,
                "software adapter must stay Cpu (vram={vram}, uma={uma:?})",
            );
        }
    }

    // Zero-device heuristic (`uma == None`) uses `> 512 MiB` boundary.
    assert_eq!(classify_dx12_device_type(false, 0, None), DeviceType::IntegratedGpu);
    assert_eq!(
        classify_dx12_device_type(false, DISCRETE_VRAM_HEURISTIC_BYTES, None),
        DeviceType::IntegratedGpu,
    );
    assert_eq!(
        classify_dx12_device_type(false, DISCRETE_VRAM_HEURISTIC_BYTES + 1, None),
        DeviceType::DiscreteGpu,
    );
    assert_eq!(classify_dx12_device_type(false, carve_out_1gib, None), DeviceType::DiscreteGpu);

    // Authoritative `D3D12_FEATURE_ARCHITECTURE::UMA` overrides the VRAM heuristic in both directions.
    assert_eq!(
        classify_dx12_device_type(false, carve_out_1gib, Some(true)),
        DeviceType::IntegratedGpu,
    );
    assert_eq!(
        classify_dx12_device_type(false, carve_out_256mib, Some(false)),
        DeviceType::DiscreteGpu,
    );
}

#[test]
fn record_resolved_uma_shares_across_clones_and_ignores_none_and_software() {
    let carve_out_1gib = 1024 * 1024 * 1024;
    let mut base = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Dx12);
    base.name = "AMD Radeon(TM) 780M".into();
    base.vendor = 0x1002;
    base.device = 0x15BF;

    let resolved = Arc::new(OnceLock::new());
    let cloned = Arc::clone(&resolved);

    // Failed UMA query (`None`) leaves heuristic untouched.
    record_resolved_uma(&base, &resolved, false, carve_out_1gib, None);
    assert!(resolved.get().is_none());

    // Authoritative `Some(true)` resolves to `IntegratedGpu` and propagates to shared clones.
    record_resolved_uma(&base, &resolved, false, carve_out_1gib, Some(true));
    assert_eq!(cloned.get().map(|i| i.device_type), Some(DeviceType::IntegratedGpu));
    assert_eq!(cloned.get().map(|i| i.name.as_str()), Some("AMD Radeon(TM) 780M"));

    // Subsequent `None` or conflicting values never overwrite the latched resolution.
    record_resolved_uma(&base, &resolved, false, carve_out_1gib, None);
    record_resolved_uma(&base, &resolved, false, carve_out_1gib, Some(false));
    assert_eq!(cloned.get().map(|i| i.device_type), Some(DeviceType::IntegratedGpu));

    // Software adapters never latch a hardware `DeviceType` even when `UMA = 1`.
    let warp_base = AdapterInfo::new(DeviceType::Cpu, Backend::Dx12);
    let warp_resolved = Arc::new(OnceLock::new());
    record_resolved_uma(&warp_base, &warp_resolved, true, 0, Some(true));
    record_resolved_uma(&warp_base, &warp_resolved, true, carve_out_1gib, Some(false));
    assert!(warp_resolved.get().is_none());
}

#[test]
fn live_dx12_adapter_and_device_info_agree_across_warp_qualify_and_request() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");

    // Zero-device enumeration must not create devices or eagerly populate `resolved_info`.
    let enumerated = instance.enumerate_adapters();
    assert!(!enumerated.is_empty(), "DXGI must list at least one adapter");
    for adapter in &enumerated {
        assert!(adapter.precreated.lock().unwrap().is_none());
        assert!(adapter.resolved_info.get().is_none());
    }

    // WARP stays `DeviceType::Cpu` even though D3D12 reports `UMA = 1` on WARP.
    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    assert_eq!(warp.get_info().device_type, DeviceType::Cpu);
    let (warp_dev, _warp_q) = warp
        .request_device(&DeviceDescriptor::default())
        .expect("open WARP device");
    assert!(warp_dev.is_uma());
    assert_eq!(warp.get_info(), *warp_dev.adapter_info());
    assert_eq!(warp_dev.adapter_info().device_type, DeviceType::Cpu);

    // `qualify_tier2` on a zero-device adapter propagates resolved info to clones and matches
    // the subsequently opened `Dx12Device`.
    for adapter in enumerated {
        let clone = adapter.clone();
        if adapter.qualify_tier2().is_err() {
            continue;
        }
        assert_eq!(adapter.get_info(), clone.get_info());
        let (dev, _q) = adapter
            .request_device(&DeviceDescriptor::default())
            .expect("open qualified DX12 device");
        assert_eq!(adapter.get_info(), *dev.adapter_info());
        assert_eq!(clone.get_info(), *dev.adapter_info());
        break;
    }
}
