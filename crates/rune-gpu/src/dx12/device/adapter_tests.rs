//! DX12 adapter `DeviceType` classification and UMA resolution tests.

use super::Dx12Instance;
use super::adapter::{
    DISCRETE_VRAM_HEURISTIC_BYTES, classify_device_type, create_tier2_device, is_software_desc,
};
use crate::types::{DeviceDescriptor, DeviceType, InstanceFlags};
use crate::win_com::d3d12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, ID3D12CommandQueue,
};
use crate::win_com::dxgi::{DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE};

const ONE_GIB: usize = 1024 * 1024 * 1024;

#[test]
fn classify_device_type_prefers_uma_and_preserves_software_and_fallback() {
    // Authoritative UMA overrides > 512 MiB BIOS carve-outs (e.g. AMD Radeon 780M/880M/890M).
    for vram in [
        0,
        DISCRETE_VRAM_HEURISTIC_BYTES,
        DISCRETE_VRAM_HEURISTIC_BYTES + 1,
        ONE_GIB,
        usize::MAX,
    ] {
        assert_eq!(
            classify_device_type(false, vram, Some(true)),
            DeviceType::IntegratedGpu,
            "UMA adapter with {vram} bytes must be IntegratedGpu",
        );
        assert_eq!(
            classify_device_type(false, vram, Some(false)),
            DeviceType::DiscreteGpu,
            "non-UMA adapter with {vram} bytes must be DiscreteGpu",
        );
    }

    // Software adapters (including WARP, which reports UMA = 1) always stay Cpu.
    for vram in [0, DISCRETE_VRAM_HEURISTIC_BYTES, ONE_GIB] {
        for uma in [Some(true), Some(false), None] {
            assert_eq!(
                classify_device_type(true, vram, uma),
                DeviceType::Cpu,
                "software adapter (vram={vram}, uma={uma:?}) must stay Cpu",
            );
        }
    }

    // Zero-device enumeration and failed architecture queries fall back to > 512 MiB.
    assert_eq!(classify_device_type(false, 0, None), DeviceType::IntegratedGpu);
    assert_eq!(
        classify_device_type(false, DISCRETE_VRAM_HEURISTIC_BYTES, None),
        DeviceType::IntegratedGpu,
    );
    assert_eq!(
        classify_device_type(false, DISCRETE_VRAM_HEURISTIC_BYTES + 1, None),
        DeviceType::DiscreteGpu,
    );
    assert_eq!(classify_device_type(false, ONE_GIB, None), DeviceType::DiscreteGpu);

    // Software descriptor detection covers both DXGI_ADAPTER_FLAG_SOFTWARE and WARP PCI IDs.
    let flagged = DXGI_ADAPTER_DESC1 {
        Flags: DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
        ..Default::default()
    };
    let warp_ids = DXGI_ADAPTER_DESC1 {
        VendorId: 0x1414,
        DeviceId: 0x008C,
        ..Default::default()
    };
    let apu = DXGI_ADAPTER_DESC1 {
        VendorId: 0x1002,
        DeviceId: 0x15BF,
        DedicatedVideoMemory: ONE_GIB,
        ..Default::default()
    };
    assert!(is_software_desc(&flagged));
    assert!(is_software_desc(&warp_ids));
    assert!(!is_software_desc(&apu));
}

#[test]
fn warp_stays_cpu_and_uma_resolution_propagates_across_clones_and_paths() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    assert_eq!(warp.info().device_type, DeviceType::Cpu);
    assert_eq!(warp.get_info().device_type, DeviceType::Cpu);

    let (warp_dev, _warp_q) =
        warp.request_device(&DeviceDescriptor::default()).expect("create WARP device");
    assert!(warp_dev.is_uma(), "WARP reports UMA = 1");
    assert_eq!(warp_dev.adapter_info().device_type, DeviceType::Cpu);
    assert_eq!(warp.get_info(), *warp_dev.adapter_info());

    // Synthetic 1 GiB carve-out hardware descriptor backed by WARP's UMA-reporting IDXGIAdapter1.
    let mut carveout_desc = warp.desc;
    carveout_desc.VendorId = 0x1002;
    carveout_desc.DeviceId = 0x15BF;
    carveout_desc.Flags = 0;
    carveout_desc.DedicatedVideoMemory = ONE_GIB;

    // 1. Metadata-only wrapper starts on the heuristic; None never latches or overwrites.
    let meta = instance.wrap_adapter(warp.raw.clone(), carveout_desc);
    let meta_clone = meta.clone();
    assert_eq!(meta.info().device_type, DeviceType::DiscreteGpu);
    meta.record_uma(None);
    assert!(meta.resolved_info.get().is_none(), "failed query must not latch heuristic");
    assert_eq!(meta.info().device_type, DeviceType::DiscreteGpu);

    meta.record_uma(Some(true));
    assert_eq!(meta.info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(meta_clone.get_info().device_type, DeviceType::IntegratedGpu);
    meta.record_uma(None);
    meta.record_uma(Some(false));
    assert_eq!(meta.info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(meta_clone.info().device_type, DeviceType::IntegratedGpu);

    // 2. qualify_tier2 resolves UMA across clones before request_device, and device info matches.
    let qualified = instance.wrap_adapter(warp.raw.clone(), carveout_desc);
    let qualified_clone = qualified.clone();
    assert_eq!(qualified.get_info().device_type, DeviceType::DiscreteGpu);
    qualified.qualify_tier2().expect("qualify Tier 2 on WARP-backed adapter");
    assert_eq!(qualified.get_info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(qualified_clone.get_info().device_type, DeviceType::IntegratedGpu);
    let (q_dev, _q) =
        qualified.request_device(&DeviceDescriptor::default()).expect("open qualified device");
    assert_eq!(q_dev.adapter_info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(qualified.get_info(), *q_dev.adapter_info());

    // 3. Direct request_device on a metadata-only adapter resolves UMA on the adapter too.
    let direct = instance.wrap_adapter(warp.raw.clone(), carveout_desc);
    let direct_clone = direct.clone();
    let (d_dev, _dq) =
        direct.request_device(&DeviceDescriptor::default()).expect("open direct device");
    assert_eq!(direct.get_info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(direct_clone.get_info().device_type, DeviceType::IntegratedGpu);
    assert_eq!(direct.get_info(), *d_dev.adapter_info());

    // 4. Precreated device handed to wrap_adapter_inner is immediately resolved as IntegratedGpu.
    let precreated =
        create_tier2_device(&instance.lib, &warp.raw, "Synthetic 780M").expect("precreate device");
    let wrapped = instance.wrap_adapter_inner(
        warp.raw.clone(),
        carveout_desc,
        "Synthetic 780M".to_owned(),
        Some(precreated),
    );
    assert_eq!(wrapped.get_info().device_type, DeviceType::IntegratedGpu);

    // 5. adopt_device_and_queue keeps adapter and device info consistent (WARP stays Cpu).
    let raw_dev = warp_dev.raw_device().clone();
    let queue_desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
        Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: creating a direct command queue on a live `ID3D12Device`.
    let raw_queue: ID3D12CommandQueue =
        unsafe { raw_dev.CreateCommandQueue(&queue_desc) }.expect("create direct queue");
    let (adopted_adapter, adopted_dev, _adopted_q) = instance
        .adopt_device_and_queue(raw_dev, raw_queue, &DeviceDescriptor::default())
        .expect("adopt WARP device");
    assert_eq!(adopted_adapter.get_info().device_type, DeviceType::Cpu);
    assert_eq!(adopted_adapter.get_info(), *adopted_dev.adapter_info());
}

#[test]
fn live_dx12_adapters_match_device_info_after_qualify() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapters = instance.enumerate_adapters();
    assert!(!adapters.is_empty(), "DXGI must list at least one adapter");

    let mut checked = 0usize;
    for adapter in adapters {
        assert!(
            adapter.precreated.lock().unwrap().is_none(),
            "enumerate_adapters must stay zero-device",
        );
        if adapter.qualify_tier2().is_err() {
            continue;
        }
        let queried_uma = adapter.precreated.lock().unwrap().as_ref().and_then(|p| p.2);
        let after_qualify = adapter.get_info();
        let (device, _queue) = adapter
            .request_device(&DeviceDescriptor::default())
            .expect("open qualified live DX12 adapter");
        assert_eq!(after_qualify, *device.adapter_info(), "adapter {}", after_qualify.name);
        assert_eq!(adapter.get_info(), *device.adapter_info(), "adapter {}", after_qualify.name);
        if adapter.is_software() {
            assert_eq!(after_qualify.device_type, DeviceType::Cpu);
        } else if let Some(uma) = queried_uma {
            let expected = if uma { DeviceType::IntegratedGpu } else { DeviceType::DiscreteGpu };
            assert_eq!(after_qualify.device_type, expected, "adapter {}", after_qualify.name);
        }
        checked += 1;
    }
    assert!(checked >= 1, "expected at least one Tier 2+ DX12 adapter");
}
