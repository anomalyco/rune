use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::Dx12Error;
use crate::win_com::d3d12::{
    DebugLayerState, claim_debug_layer_enable, try_enable_debug_layer_once_in,
    with_device_creation_guard_in,
};
use crate::win_com::dxgi::{
    DXGI_CREATE_FACTORY_DEBUG, DXGI_ERROR_SDK_COMPONENT_MISSING, IDXGIFactory4,
};
use crate::win_com::{ComInterface, DxWrapper, HResult};

use super::loader::{D3d12Lib, create_factory_with};

#[test]
fn debug_factory_sdk_component_missing_falls_back_and_latches() {
    let unavailable = AtomicBool::new(false);

    let mut first_calls = Vec::new();
    let first = create_factory_with(true, &unavailable, |flags| {
        first_calls.push(flags);
        if flags == DXGI_CREATE_FACTORY_DEBUG.0 {
            Err(DXGI_ERROR_SDK_COMPONENT_MISSING)
        } else {
            Ok(Some(42u32))
        }
    });
    assert_eq!(first.expect("fallback factory"), 42);
    assert_eq!(first_calls, [DXGI_CREATE_FACTORY_DEBUG.0, 0]);
    assert!(unavailable.load(Ordering::Relaxed));

    let mut second_calls = Vec::new();
    let second = create_factory_with(true, &unavailable, |flags| {
        second_calls.push(flags);
        Ok(Some(99u32))
    });
    assert_eq!(second.expect("latched non-debug factory"), 99);
    assert_eq!(second_calls, [0]);
}

#[test]
fn debug_factory_retries_any_debug_failure_and_propagates_non_debug_errors() {
    let debug_failures: [Result<Option<u32>, HResult>; 5] = [
        Err(HResult::E_NOINTERFACE),
        Err(HResult::E_INVALIDARG),
        Err(HResult::E_FAIL),
        Err(HResult::from_win32(126)),
        Ok(None),
    ];
    for failure in debug_failures {
        let unavailable = AtomicBool::new(false);
        let mut calls = Vec::new();
        let factory = create_factory_with(true, &unavailable, |flags| {
            calls.push(flags);
            if flags != 0 {
                failure
            } else {
                Ok(Some(7u32))
            }
        });
        assert_eq!(factory.expect("fallback after debug failure"), 7);
        assert_eq!(calls, [DXGI_CREATE_FACTORY_DEBUG.0, 0]);
        assert!(unavailable.load(Ordering::Relaxed));
    }

    let unavailable = AtomicBool::new(false);
    let mut oom_calls = Vec::new();
    let oom: Result<u32, Dx12Error> = create_factory_with(true, &unavailable, |flags| {
        oom_calls.push(flags);
        if flags != 0 {
            Err(DXGI_ERROR_SDK_COMPONENT_MISSING)
        } else {
            Err(HResult::E_OUTOFMEMORY)
        }
    });
    assert_eq!(oom_calls, [DXGI_CREATE_FACTORY_DEBUG.0, 0]);
    assert!(matches!(
        &oom,
        Err(Dx12Error::OutOfMemory(msg)) if msg.contains("CreateDXGIFactory2")
    ));

    let mut null_calls = Vec::new();
    let null_err: Result<u32, Dx12Error> = create_factory_with(true, &unavailable, |flags| {
        null_calls.push(flags);
        Ok(None)
    });
    assert_eq!(null_calls, [0]);
    assert!(matches!(
        &null_err,
        Err(Dx12Error::MissingLibrary("CreateDXGIFactory2 returned null"))
    ));
}

#[test]
fn claim_debug_layer_enable_runs_once_and_skips_after_device_creation() {
    let mut created = DebugLayerState::DeviceCreated;
    assert!(!claim_debug_layer_enable(&mut created));
    assert_eq!(created, DebugLayerState::DeviceCreated);

    let mut fresh = DebugLayerState::Unattempted;
    assert!(claim_debug_layer_enable(&mut fresh));
    assert_eq!(fresh, DebugLayerState::Attempted);
    assert!(!claim_debug_layer_enable(&mut fresh));
    assert_eq!(fresh, DebugLayerState::Attempted);
}

#[test]
fn shared_debug_layer_guard_tracks_only_non_null_successful_device_creation() {
    let lock = Mutex::new(DebugLayerState::Unattempted);

    // Failed creation and null/probe (S_FALSE + null pointer) must not mark a device created.
    let failed = with_device_creation_guard_in(
        &lock,
        || (HResult::E_FAIL, ptr::null_mut::<c_void>()),
        |&(hr, raw)| hr.is_ok() && !raw.is_null(),
    );
    assert_eq!(failed.0, HResult::E_FAIL);
    assert_eq!(*lock.lock().unwrap(), DebugLayerState::Unattempted);

    let probe = with_device_creation_guard_in(
        &lock,
        || (HResult::S_FALSE, ptr::null_mut::<c_void>()),
        |&(hr, raw)| hr.is_ok() && !raw.is_null(),
    );
    assert_eq!(probe.0, HResult::S_FALSE);
    assert_eq!(*lock.lock().unwrap(), DebugLayerState::Unattempted);

    let mut enable_calls = 0usize;
    assert!(try_enable_debug_layer_once_in(&lock, || enable_calls += 1));
    assert!(!try_enable_debug_layer_once_in(&lock, || enable_calls += 1));
    assert_eq!(enable_calls, 1);
    assert_eq!(*lock.lock().unwrap(), DebugLayerState::Attempted);

    // Once a non-null device succeeds (e.g. via win_com::d3d12::D3D12CreateDevice), enabling is skipped.
    let after_device = Mutex::new(DebugLayerState::Unattempted);
    let mut sentinel = 1u8;
    let sentinel_ptr = ptr::from_mut(&mut sentinel).cast::<c_void>();
    let ok = with_device_creation_guard_in(
        &after_device,
        || (HResult::S_OK, sentinel_ptr),
        |&(hr, raw)| hr.is_ok() && !raw.is_null(),
    );
    assert_eq!(ok.0, HResult::S_OK);
    assert_eq!(*after_device.lock().unwrap(), DebugLayerState::DeviceCreated);

    let mut skipped_calls = 0usize;
    assert!(!try_enable_debug_layer_once_in(&after_device, || skipped_calls += 1));
    assert_eq!(skipped_calls, 0);

    // Subsequent failed or probe calls must keep DeviceCreated intact.
    let _ = with_device_creation_guard_in(
        &after_device,
        || (HResult::E_INVALIDARG, ptr::null_mut::<c_void>()),
        |&(hr, raw)| hr.is_ok() && !raw.is_null(),
    );
    assert_eq!(*after_device.lock().unwrap(), DebugLayerState::DeviceCreated);
}

#[test]
fn live_system32_factory_recovers_when_debug_flag_is_rejected() {
    let lib = D3d12Lib::load().expect("load System32 d3d12.dll and dxgi.dll");
    let unavailable = AtomicBool::new(false);
    let mut observed_flags = Vec::new();

    let factory = create_factory_with(true, &unavailable, |flags| {
        observed_flags.push(flags);
        if (flags & DXGI_CREATE_FACTORY_DEBUG.0) != 0 {
            return Err(DXGI_ERROR_SDK_COMPONENT_MISSING);
        }
        let mut raw: *mut c_void = ptr::null_mut();
        // SAFETY: System32 `CreateDXGIFactory2` writes an owned `IDXGIFactory4` COM pointer.
        unsafe { (lib.create_factory2_fn)(flags, &IDXGIFactory4::IID, &mut raw) }.ok()?;
        // SAFETY: `CreateDXGIFactory2` succeeded, so `raw` is either null or an owned `IDXGIFactory4`.
        Ok(unsafe { IDXGIFactory4::from_raw_opt(raw) })
    })
    .expect("live IDXGIFactory4 after forced debug-flag rejection");

    assert_eq!(observed_flags, [DXGI_CREATE_FACTORY_DEBUG.0, 0]);
    assert!(unavailable.load(Ordering::Relaxed));
    // SAFETY: `IsCurrent` is a read-only query on a live `IDXGIFactory4`.
    let is_current = unsafe { factory.IsCurrent() };
    assert!(is_current);
}

#[test]
fn general_heap_capacity_and_device_limits_clamp_requested_views() {
    use super::Dx12Instance;
    use crate::dx12::descriptor_heap::{GENERAL_HEAP_CAPACITY, device_limits};
    use crate::types::{DeviceDescriptor, InstanceFlags, Limits, RequestAdapterOptions};

    assert_eq!(GENERAL_HEAP_CAPACITY, 65_536);
    assert_eq!(device_limits(0).max_non_sampler_bindings, 1);
    assert_eq!(device_limits(16_384).max_non_sampler_bindings, 16_384);
    assert_eq!(device_limits(32_768).max_non_sampler_bindings, 32_768);
    assert_eq!(device_limits(GENERAL_HEAP_CAPACITY).max_non_sampler_bindings, 65_536);
    assert_eq!(device_limits(1_000_000).max_non_sampler_bindings, 65_536);
    assert_eq!(device_limits(u32::MAX).max_non_sampler_bindings, 65_536);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    assert_eq!(adapter.limits().max_non_sampler_bindings, GENERAL_HEAP_CAPACITY);

    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_general_heap_32k"),
            required_limits: Limits { max_non_sampler_bindings: 32_768, ..Limits::default() },
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    assert_eq!(device.limits().max_non_sampler_bindings, 32_768);
    assert_eq!(device.descriptor_heap_stats().general_capacity, 32_768);
}

#[test]
fn resource_binding_tier_predicate_and_error_display() {
    use super::adapter::supports_d3d12_resource_binding_tier;
    use crate::win_com::d3d12::{
        D3D12_RESOURCE_BINDING_TIER, D3D12_RESOURCE_BINDING_TIER_1,
        D3D12_RESOURCE_BINDING_TIER_2, D3D12_RESOURCE_BINDING_TIER_3,
    };

    assert!(!supports_d3d12_resource_binding_tier(D3D12_RESOURCE_BINDING_TIER(-1)));
    assert!(!supports_d3d12_resource_binding_tier(D3D12_RESOURCE_BINDING_TIER(0)));
    assert!(!supports_d3d12_resource_binding_tier(D3D12_RESOURCE_BINDING_TIER_1));
    assert!(supports_d3d12_resource_binding_tier(D3D12_RESOURCE_BINDING_TIER_2));
    assert!(supports_d3d12_resource_binding_tier(D3D12_RESOURCE_BINDING_TIER_3));

    let err = Dx12Error::UnsupportedResourceBindingTier {
        adapter: "Legacy Tier 1 GPU".to_owned(),
        tier: D3D12_RESOURCE_BINDING_TIER_1.0,
    };
    let msg = err.to_string();
    assert!(msg.contains("Legacy Tier 1 GPU"), "missing adapter name: {msg}");
    assert!(msg.contains("Tier 1"), "missing reported tier: {msg}");
    assert!(msg.contains("Tier 2"), "missing required tier: {msg}");
    assert!(!err.is_device_lost());
}

#[test]
fn precreated_device_slot_hands_off_once_across_clones_and_warp_reuses_it() {
    use std::sync::Arc;
    use super::Dx12Instance;
    use super::adapter::take_precreated;
    use crate::types::{DeviceDescriptor, InstanceFlags};

    let slot = Arc::new(Mutex::new(Some(123u32)));
    let cloned = Arc::clone(&slot);
    assert_eq!(take_precreated(&slot), Some(123));
    assert_eq!(take_precreated(&slot), None);
    assert_eq!(take_precreated(&cloned), None);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let enumerated = instance.enumerate_adapters();
    assert!(!enumerated.is_empty(), "DXGI must list at least one adapter");
    for adapter in &enumerated {
        assert!(
            adapter.precreated.lock().unwrap().is_none(),
            "enumerate_adapters must stay strictly zero-device"
        );
    }

    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    let precreated_ptr = warp
        .precreated
        .lock()
        .unwrap()
        .as_ref()
        .expect("checked WARP adapter caches precreated device")
        .0
        .as_raw();
    let (first_dev, _q1) = warp
        .request_device(&DeviceDescriptor::default())
        .expect("first WARP request_device consumes precreated device");
    assert_eq!(first_dev.raw_device().as_raw(), precreated_ptr);
    assert!(warp.precreated.lock().unwrap().is_none());

    let (second_dev, _q2) = warp
        .request_device(&DeviceDescriptor::default())
        .expect("second WARP request_device cleanly creates a new device");
    assert_ne!(second_dev.key(), first_dev.key());
}
