use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::Dx12Error;
use crate::win_com::dxgi::{
    DXGI_CREATE_FACTORY_DEBUG, DXGI_ERROR_SDK_COMPONENT_MISSING, IDXGIFactory4,
};
use crate::win_com::{ComInterface, DxWrapper, HResult};

use super::loader::{
    D3d12Lib, DebugLayerState, claim_debug_layer_enable, create_factory_with,
};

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
