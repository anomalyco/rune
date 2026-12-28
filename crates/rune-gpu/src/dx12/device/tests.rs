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
fn device_limits_report_fl11_texture_dimensions_and_allow_16k_textures() {
    use super::Dx12Instance;
    use crate::dx12::descriptor_heap::device_limits;
    use crate::types::{
        DeviceDescriptor, Extent3d, InstanceFlags, TextureDescriptor, TextureDimension,
        TextureFormat, TextureUsages,
    };

    let reported = device_limits(u32::MAX);
    assert_eq!(reported.max_texture_dimension_1d, 16_384);
    assert_eq!(reported.max_texture_dimension_2d, 16_384);
    assert_eq!(reported.max_texture_dimension_3d, 2_048);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let adapter_limits = adapter.limits();
    assert_eq!(adapter_limits.max_texture_dimension_1d, 16_384);
    assert_eq!(adapter_limits.max_texture_dimension_2d, 16_384);
    assert_eq!(adapter_limits.max_texture_dimension_3d, 2_048);

    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_16k_texture_limits"),
            required_limits: adapter_limits,
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    assert_eq!(device.limits().max_texture_dimension_1d, 16_384);
    assert_eq!(device.limits().max_texture_dimension_2d, 16_384);
    assert_eq!(device.limits().max_texture_dimension_3d, 2_048);

    let make_desc = |dimension, width, height, usage| TextureDescriptor {
        label: Some("dx12_16k_probe"),
        size: Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension,
        format: TextureFormat::Rgba8Unorm,
        usage,
        view_formats: &[][..],
    };
    let tex_1d = device.create_texture(&make_desc(
        TextureDimension::D1,
        16_384,
        1,
        TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
    ));
    assert!(tex_1d.is_ok(), "16384 1D texture should succeed: {:?}", tex_1d.err());

    let usage_2d = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
    for (width, height) in [(16_384, 4), (4, 16_384)] {
        let tex = device.create_texture(&make_desc(TextureDimension::D2, width, height, usage_2d));
        assert!(tex.is_ok(), "{width}x{height} 2D texture should succeed: {:?}", tex.err());
    }
    let over_1d = device.create_texture(&make_desc(
        TextureDimension::D1,
        16_385,
        1,
        TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
    ));
    assert!(matches!(over_1d, Err(Dx12Error::InvalidArgument(_))), "16385 1D texture should fail validation");
    for (width, height) in [(16_385, 4), (4, 16_385)] {
        let tex = device.create_texture(&make_desc(TextureDimension::D2, width, height, usage_2d));
        assert!(
            matches!(tex, Err(Dx12Error::InvalidArgument(_))),
            "{width}x{height} 2D texture should fail validation",
        );
    }
    let over_3d = device.create_texture(&TextureDescriptor {
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 2_049 },
        ..make_desc(TextureDimension::D3, 4, 4, TextureUsages::TEXTURE_BINDING)
    });
    assert!(matches!(over_3d, Err(Dx12Error::InvalidArgument(_))), "2049 3D texture should fail validation");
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

#[test]
fn root_sig_key_normalizes_min_binding_size_and_separates_distinct_layouts() {
    use core::hash::{Hash, Hasher};
    use std::num::{NonZeroU32, NonZeroU64};

    use rune_core::FxHasher;

    use crate::dx12::pipeline::{
        Dx12BindGroupLayout, Dx12PipelineLayout, Dx12PipelineLayoutDescriptor, RootSigKey,
        RootSignatureCache,
    };
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, SamplerBindingType, ShaderStages,
        TextureSampleType, TextureViewDimension,
    };

    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RootSigKey>();
    assert_send_sync::<RootSignatureCache>();
    assert_send_sync::<Dx12PipelineLayout>();

    let hash_of = |key: &RootSigKey| -> u64 {
        let mut h = FxHasher::default();
        key.hash(&mut h);
        h.finish()
    };
    let buf = |binding,
               visibility,
               ty,
               has_dynamic_offset,
               min_bytes: Option<u64>,
               count: Option<u32>| BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: min_bytes.and_then(NonZeroU64::new),
        },
        count: count.and_then(NonZeroU32::new),
    };
    let key_for = |groups: &[Option<&Dx12BindGroupLayout>], immediate_size: u32| {
        RootSigKey::from_desc(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: groups,
            immediate_size,
        })
    };

    let bgl_none = Dx12BindGroupLayout::new(
        Some("a"),
        &[buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, false, None, None)],
    );
    let bgl_64 = Dx12BindGroupLayout::new(
        Some("b"),
        &[buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, false, Some(64), None)],
    );
    let bgl_256 = Dx12BindGroupLayout::new(
        None,
        &[buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, false, Some(256), None)],
    );
    assert_eq!(key_for(&[Some(&bgl_none)], 0), key_for(&[Some(&bgl_64)], 0));
    assert_eq!(key_for(&[Some(&bgl_none)], 0), key_for(&[Some(&bgl_256)], 0));
    assert_eq!(hash_of(&key_for(&[Some(&bgl_none)], 0)), hash_of(&key_for(&[Some(&bgl_64)], 0)));

    // Trailing `None` slots canonicalize; `Some(&[])` stays distinct from `None`.
    assert_eq!(key_for(&[], 0), key_for(&[None], 0));
    assert_eq!(key_for(&[], 0), key_for(&[None, None, None, None], 0));
    assert_eq!(key_for(&[Some(&bgl_none)], 4), key_for(&[Some(&bgl_none), None], 4));
    let bgl_empty = Dx12BindGroupLayout::new(None, &[]);
    assert_ne!(key_for(&[], 0), key_for(&[Some(&bgl_empty)], 0));
    assert_ne!(key_for(&[None], 0), key_for(&[Some(&bgl_empty)], 0));

    let base = key_for(&[Some(&bgl_none)], 0);
    let variants = [
        Dx12BindGroupLayout::new(
            None,
            &[buf(1, ShaderStages::VERTEX, BufferBindingType::Uniform, false, None, None)],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[buf(0, ShaderStages::FRAGMENT, BufferBindingType::Uniform, false, None, None)],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, true, None, None)],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[buf(
                0,
                ShaderStages::VERTEX,
                BufferBindingType::Storage { read_only: true },
                false,
                None,
                None,
            )],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[buf(
                0,
                ShaderStages::VERTEX,
                BufferBindingType::Storage { read_only: false },
                false,
                None,
                None,
            )],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, false, None, Some(2))],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            }],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        ),
        Dx12BindGroupLayout::new(
            None,
            &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX,
                ty: BindingType::ExternalTexture,
                count: None,
            }],
        ),
    ];
    for variant in &variants {
        assert_ne!(base, key_for(&[Some(variant)], 0));
    }
    assert_ne!(base, key_for(&[Some(&bgl_none)], 4));

    // Entry order and interior `None` gaps both affect register / group-index mappings.
    let e0 = buf(0, ShaderStages::VERTEX, BufferBindingType::Uniform, false, None, None);
    let e1 = buf(1, ShaderStages::FRAGMENT, BufferBindingType::Uniform, false, None, None);
    let bgl_01 = Dx12BindGroupLayout::new(None, &[e0, e1]);
    let bgl_10 = Dx12BindGroupLayout::new(None, &[e1, e0]);
    assert_ne!(key_for(&[Some(&bgl_01)], 0), key_for(&[Some(&bgl_10)], 0));
    assert_ne!(
        key_for(&[Some(&bgl_none), None, Some(&bgl_64)], 0),
        key_for(&[Some(&bgl_none), Some(&bgl_64)], 0),
    );
}

#[test]
fn root_signature_cache_weak_lifecycle_race_drop_outside_mutex_and_trim() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use crate::dx12::pipeline::{
        Dx12PipelineLayoutDescriptor, ROOT_SIG_PRUNE_THRESHOLD, RootSigKey, RootSignatureCache,
    };

    struct DropProbe {
        id: u32,
        cache: Arc<RootSignatureCache<Self>>,
        drops: Arc<AtomicUsize>,
        unlocked_on_drop: Arc<AtomicBool>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            if !self.cache.is_unlocked() {
                self.unlocked_on_drop.store(false, Ordering::Relaxed);
            }
        }
    }

    let key = |immediate_size| {
        RootSigKey::from_desc(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size,
        })
    };

    let cache = Arc::new(RootSignatureCache::<DropProbe>::default());
    let drops = Arc::new(AtomicUsize::new(0));
    let unlocked_on_drop = Arc::new(AtomicBool::new(true));
    let make_probe = |id| DropProbe {
        id,
        cache: Arc::clone(&cache),
        drops: Arc::clone(&drops),
        unlocked_on_drop: Arc::clone(&unlocked_on_drop),
    };

    let mut builds = 0usize;
    let first = cache
        .get_or_try_insert(key(0), || {
            builds += 1;
            Ok::<_, &str>(make_probe(1))
        })
        .expect("initial insert");
    let second = cache
        .get_or_try_insert(key(0), || {
            builds += 1;
            Ok::<_, &str>(make_probe(2))
        })
        .expect("cache hit");
    assert_eq!(builds, 1);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(cache.entry_count(), 1);

    // Builder error must leave the cache unmodified.
    let err = cache.get_or_try_insert(key(4), || Err::<DropProbe, _>("boom"));
    assert!(err.is_err());
    assert_eq!(cache.entry_count(), 1);

    // Concurrent race: losing `Arc` must be dropped strictly outside the cache mutex.
    let race_key = key(8);
    let winner_slot: Mutex<Option<Arc<DropProbe>>> = Mutex::new(None);
    let raced = cache
        .get_or_try_insert(race_key.clone(), || {
            assert!(cache.is_unlocked(), "builder must run outside cache mutex");
            let winner = cache
                .get_or_try_insert(race_key.clone(), || Ok::<_, &str>(make_probe(10)))
                .expect("winner insert");
            *winner_slot.lock().unwrap() = Some(winner);
            Ok::<_, &str>(make_probe(20))
        })
        .expect("loser reuses winner");
    let winner = winner_slot.into_inner().unwrap().expect("winner recorded");
    assert!(Arc::ptr_eq(&raced, &winner));
    assert_eq!(raced.id, 10);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(unlocked_on_drop.load(Ordering::Relaxed));

    drop((first, second, raced, winner));
    assert_eq!(drops.load(Ordering::Relaxed), 3);
    assert_eq!(cache.entry_count(), 2);
    cache.trim_unused();
    assert_eq!(cache.entry_count(), 0);
    assert_eq!(cache.capacity(), 0);

    // Dead `Weak` entries are pruned once insert reaches `ROOT_SIG_PRUNE_THRESHOLD`.
    for i in 0..ROOT_SIG_PRUNE_THRESHOLD as u32 {
        let entry = cache
            .get_or_try_insert(key(i * 4), || Ok::<_, &str>(make_probe(100 + i)))
            .expect("fill");
        drop(entry);
    }
    assert_eq!(cache.entry_count(), ROOT_SIG_PRUNE_THRESHOLD);
    let survivor = cache
        .get_or_try_insert(key(4096), || Ok::<_, &str>(make_probe(999)))
        .expect("prune on insert");
    assert_eq!(cache.entry_count(), 1);
    drop(survivor);
    cache.trim_unused();
    assert_eq!(cache.entry_count(), 0);

    // Non-empty `trim_unused` shrinks bloated capacity with hysteresis while preserving live slots.
    let mut kept = Vec::new();
    for i in 0..64u32 {
        let entry = cache
            .get_or_try_insert(key(i * 4), || Ok::<_, &str>(make_probe(1000 + i)))
            .expect("grow");
        kept.push(entry);
    }
    let cap_before = cache.capacity();
    kept.truncate(2);
    cache.trim_unused();
    assert_eq!(cache.entry_count(), 2);
    assert!(cache.capacity() < cap_before);
    drop(kept);
    cache.trim_unused();
    assert_eq!(cache.entry_count(), 0);
    assert_eq!(cache.capacity(), 0);
    assert!(unlocked_on_drop.load(Ordering::Relaxed));
}

#[test]
fn warp_pipeline_layout_shares_root_signature_and_trims_dead_entries() {
    use std::num::NonZeroU64;
    use std::sync::Arc;

    use super::Dx12Instance;
    use crate::dx12::pipeline::Dx12PipelineLayoutDescriptor;
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, DeviceDescriptor, InstanceFlags,
        ShaderStages,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, _queue) =
        warp.request_device(&DeviceDescriptor::default()).expect("create WARP D3D12 device");
    let device_clone = device.clone();
    let (other_device, _other_queue) =
        warp.request_device(&DeviceDescriptor::default()).expect("create second WARP device");

    let ubo = |visibility, min_bytes: Option<u64>| BindGroupLayoutEntry {
        binding: 0,
        visibility,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: min_bytes.and_then(NonZeroU64::new),
        },
        count: None,
    };
    let bgl_none = device.create_bind_group_layout(Some("none"), &[ubo(ShaderStages::VERTEX, None)]);
    let bgl_64 = device.create_bind_group_layout(Some("64"), &[ubo(ShaderStages::VERTEX, Some(64))]);
    let bgl_frag =
        device.create_bind_group_layout(Some("frag"), &[ubo(ShaderStages::FRAGMENT, None)]);

    let pl_a = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("a"),
            bind_group_layouts: &[Some(&bgl_none)],
            immediate_size: 0,
        })
        .expect("pl_a");
    let pl_b = device_clone
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("b"),
            bind_group_layouts: &[Some(&bgl_64), None],
            immediate_size: 0,
        })
        .expect("pl_b");
    let pl_a2 = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("a2"),
            bind_group_layouts: &[Some(&bgl_none)],
            immediate_size: 0,
        })
        .expect("pl_a2");
    assert_eq!(pl_a.raw.as_raw().addr(), pl_a2.raw.as_raw().addr());
    assert_eq!(pl_a.raw.as_raw().addr(), pl_b.raw.as_raw().addr());
    assert_eq!(pl_a.root_signature_hash, pl_b.root_signature_hash);
    assert!(Arc::ptr_eq(pl_a.group_layouts[0].as_ref().expect("a layout"), &bgl_none.entries));
    assert!(Arc::ptr_eq(pl_b.group_layouts[0].as_ref().expect("b layout"), &bgl_64.entries));
    assert_eq!(device.root_signatures.entry_count(), 1);
    assert_eq!(other_device.root_signatures.entry_count(), 0);

    // Exported `PipelineLayout` equality tracks per-handle identity (`id`), not the shared COM
    // root signature pointer, while clones preserve identity and invalid `None` layouts stay equal.
    let wrap = |pl: &crate::dx12::pipeline::Dx12PipelineLayout| {
        crate::dx12::exports::PipelineLayout { raw: Some(pl.clone()), layouts: Arc::from([]) }
    };
    let exp_a = wrap(&pl_a);
    let exp_a2 = wrap(&pl_a2);
    let exp_b = wrap(&pl_b);
    let exp_invalid_1 = crate::dx12::exports::PipelineLayout { raw: None, layouts: Arc::from([]) };
    let exp_invalid_2 = crate::dx12::exports::PipelineLayout { raw: None, layouts: Arc::from([]) };
    assert_ne!(pl_a.id, pl_a2.id);
    assert_ne!(pl_a.id, pl_b.id);
    assert_eq!(exp_a.clone(), exp_a);
    assert_ne!(exp_a, exp_a2);
    assert_ne!(exp_a, exp_b);
    assert_ne!(exp_a2, exp_b);
    assert_eq!(exp_invalid_1, exp_invalid_2);
    assert_ne!(exp_a, exp_invalid_1);
    drop((exp_a, exp_a2, exp_b, pl_a2));

    let pl_frag = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_frag)],
            immediate_size: 0,
        })
        .expect("pl_frag");
    assert_ne!(pl_a.raw.as_raw().addr(), pl_frag.raw.as_raw().addr());
    assert_eq!(device.root_signatures.entry_count(), 2);

    let pl_packed = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_none), Some(&bgl_frag)],
            immediate_size: 0,
        })
        .expect("pl_packed");
    let pl_gapped = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_none), None, Some(&bgl_frag)],
            immediate_size: 0,
        })
        .expect("pl_gapped");
    assert_eq!(device.root_signatures.entry_count(), 4);
    assert!(pl_packed.bind_groups[1].is_some() && pl_packed.bind_groups[2].is_none());
    assert!(pl_gapped.bind_groups[1].is_none() && pl_gapped.bind_groups[2].is_some());
    assert_ne!(pl_packed.bindings.resource_map, pl_gapped.bindings.resource_map);

    let pl_a_keep = pl_a.clone();
    drop((pl_a, pl_b, pl_frag, pl_packed, pl_gapped));
    device.trim_unused();
    assert_eq!(device.root_signatures.entry_count(), 1);
    drop(pl_a_keep);
    device.trim_unused();
    assert_eq!(device.root_signatures.entry_count(), 0);
}

#[test]
fn cpu_pool_alloc_batch_free_batch_recycling_and_rollback() {
    use rune_alloc::SmallBuf;

    use super::Dx12Instance;
    use crate::dx12::descriptor_heap::{CpuHandle, CpuPool, FixedSizeHeap};
    use crate::types::{DeviceDescriptor, InstanceFlags};
    use crate::win_com::d3d12::D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, _queue) =
        warp.request_device(&DeviceDescriptor::default()).expect("create WARP D3D12 device");
    let pool = CpuPool::new(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 4);

    let slots_of = |buf: &SmallBuf<CpuHandle, 12>| -> Vec<(usize, u32)> {
        buf.iter().map(|h| (h.heap_index, h.slot_index)).collect()
    };

    let mut out: SmallBuf<CpuHandle, 12> = SmallBuf::new();
    pool.alloc_batch(&device.raw, 0, &mut out).expect("empty alloc_batch");
    assert!(out.is_empty());
    assert_eq!(pool.heap_count(), 0);
    // SAFETY: empty slice contains no handles to double-free.
    unsafe { pool.free_batch(&[]) };
    assert_eq!(pool.heap_count(), 0);

    // Mid-batch failure starting from an empty pool rolls back slots and retires the new chunk.
    let mut allowed = 1usize;
    let empty_err = pool.alloc_batch_with(6, &mut out, || {
        if allowed == 0 {
            return Err(Dx12Error::OutOfMemory("injected".into()));
        }
        allowed -= 1;
        FixedSizeHeap::new(&device.raw, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 4)
    });
    assert!(matches!(empty_err, Err(Dx12Error::OutOfMemory(_))));
    assert!(out.is_empty());
    assert_eq!(pool.heap_count(), 0);

    // Allocate across two 4-slot chunks, free in one batch, verify LIFO order and warm floor.
    pool.alloc_batch(&device.raw, 6, &mut out).expect("alloc 6");
    assert_eq!(pool.heap_count(), 2);
    assert!(!out.spilled());
    assert_eq!(slots_of(&out), [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1)]);
    core::mem::take(&mut out).with_slice(|slice| {
        // SAFETY: all 6 handles were uniquely allocated from `pool` and never passed to the GPU.
        unsafe { pool.free_batch(slice) };
    });
    assert_eq!(pool.heap_count(), 1);

    pool.alloc_batch(&device.raw, 4, &mut out).expect("realloc 4");
    assert_eq!(pool.heap_count(), 1);
    assert_eq!(slots_of(&out), [(0, 0), (0, 1), (0, 2), (0, 3)]);

    // Keep `(0, 0)` pinned and return 3 slots; failing a 10-slot batch rolls back partial work
    // across heap 0 and the newly grown heap 1 while leaving the `out` prefix intact.
    let pinned = out.remove(0);
    core::mem::take(&mut out).with_slice(|slice| {
        // SAFETY: the 3 removed handles are unique, live in `pool`, and unused by the GPU.
        unsafe { pool.free_batch(slice) };
    });
    out.push(pinned);
    let mut allowed_partial = 1usize;
    let partial_err = pool.alloc_batch_with(10, &mut out, || {
        if allowed_partial == 0 {
            return Err(Dx12Error::OutOfMemory("injected".into()));
        }
        allowed_partial -= 1;
        FixedSizeHeap::new(&device.raw, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 4)
    });
    assert!(matches!(partial_err, Err(Dx12Error::OutOfMemory(_))));
    assert_eq!(slots_of(&out), [(0, 0)]);
    assert_eq!(pool.heap_count(), 1);

    let mut recheck: SmallBuf<CpuHandle, 12> = SmallBuf::new();
    pool.alloc_batch(&device.raw, 3, &mut recheck).expect("realloc rolled-back 3");
    assert_eq!(pool.heap_count(), 1);
    assert_eq!(slots_of(&recheck), [(0, 1), (0, 2), (0, 3)]);
    recheck.with_slice(|slice| {
        // SAFETY: unique handles from `pool`, unused by the GPU.
        unsafe { pool.free_batch(slice) };
    });
    core::mem::take(&mut out).with_slice(|slice| {
        // SAFETY: unique handle from `pool`, unused by the GPU.
        unsafe { pool.free_batch(slice) };
    });

    // Spilled batch (> 12 inline slots) allocates across 4 chunks and pops back to 1 warm chunk.
    let mut big: SmallBuf<CpuHandle, 12> = SmallBuf::with_capacity(16);
    pool.alloc_batch(&device.raw, 16, &mut big).expect("alloc 16");
    assert_eq!(big.len(), 16);
    assert!(big.spilled());
    assert_eq!(pool.heap_count(), 4);
    big.with_slice(|slice| {
        // SAFETY: all 16 handles are unique, live in `pool`, and unused by the GPU.
        unsafe { pool.free_batch(slice) };
    });
    assert_eq!(pool.heap_count(), 1);
}

#[test]
fn pipeline_library_driver_gate_disables_pre_31_intel_only() {
    use super::adapter::supports_d3d12_pipeline_library_driver;
    use crate::present_policy::INTEL_VENDOR_ID;

    for blocked in [
        [1, 0, 0, 0],
        [21, 20, 16, 4534],
        [22, 20, 16, 4771],
        [26, 20, 100, 7325],
        [30, 0, 101, 1934],
        [30, 99, 99, 9999],
    ] {
        assert!(
            !supports_d3d12_pipeline_library_driver(INTEL_VENDOR_ID, Some(blocked)),
            "expected Intel driver {blocked:?} to disable ID3D12PipelineLibrary"
        );
    }

    for allowed in [
        None,
        Some([0, 0, 0, 0]),
        Some([31, 0, 0, 0]),
        Some([31, 0, 101, 5590]),
        Some([32, 0, 101, 6078]),
    ] {
        assert!(
            supports_d3d12_pipeline_library_driver(INTEL_VENDOR_ID, allowed),
            "expected Intel driver {allowed:?} to allow ID3D12PipelineLibrary"
        );
    }

    // Non-Intel vendors are unaffected regardless of driver major version.
    for vendor in [0x10DE, 0x1002] {
        assert!(supports_d3d12_pipeline_library_driver(vendor, Some([21, 20, 16, 4534])));
        assert!(supports_d3d12_pipeline_library_driver(vendor, None));
    }
}

#[test]
fn parallel_dxil_pso_gate_blocks_software_and_pre_31_intel() {
    use super::adapter::supports_parallel_dxil_pso;
    use crate::present_policy::INTEL_VENDOR_ID;

    for vendor in [0x1414, 0x10DE, 0x1002, INTEL_VENDOR_ID] {
        assert!(!supports_parallel_dxil_pso(true, vendor, Some([32, 0, 101, 8860])));
        assert!(!supports_parallel_dxil_pso(true, vendor, None));
    }
    for blocked in [[1, 0, 0, 0], [21, 20, 16, 4534], [30, 0, 101, 1934]] {
        assert!(!supports_parallel_dxil_pso(false, INTEL_VENDOR_ID, Some(blocked)));
    }
    for allowed in [None, Some([0, 0, 0, 0]), Some([31, 0, 0, 0]), Some([32, 0, 101, 8860])] {
        assert!(supports_parallel_dxil_pso(false, INTEL_VENDOR_ID, allowed));
    }
    for vendor in [0x10DE, 0x1002] {
        assert!(supports_parallel_dxil_pso(false, vendor, Some([21, 20, 16, 4534])));
        assert!(supports_parallel_dxil_pso(false, vendor, None));
    }
}

#[test]
fn adapter_and_device_report_16bit_norm_and_create_views() {
    use super::Dx12Instance;
    use crate::dx12::{map_texture_format, map_texture_format_srv};
    use crate::types::{
        DeviceDescriptor, Extent3d, Features, InstanceFlags, TextureAspect, TextureDescriptor,
        TextureDimension, TextureFormat as Tf, TextureFormatFeatureFlags, TextureUsages,
        TextureViewDescriptor,
    };
    use crate::win_com::dxgi::{
        DXGI_FORMAT_R16_SNORM, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_SNORM,
        DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16G16B16A16_SNORM, DXGI_FORMAT_R16G16B16A16_UNORM,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    for adapter in instance.enumerate_adapters() {
        assert!(adapter.features().contains(Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(adapter.precreated.lock().unwrap().is_none(), "features() must stay zero-device");
    }

    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    assert!(warp.features().contains(Features::TEXTURE_FORMAT_16BIT_NORM));
    let (default_dev, _q1) = warp.request_device(&DeviceDescriptor::default()).expect("default dev");
    assert!(default_dev.features().contains(Features::TEXTURE_FORMAT_16BIT_NORM));
    let explicit_desc = DeviceDescriptor { required_features: Features::TEXTURE_FORMAT_16BIT_NORM, ..Default::default() };
    let (explicit_dev, _q2) = warp.request_device(&explicit_desc).expect("explicit 16-bit norm dev");
    assert!(explicit_dev.features().contains(Features::TEXTURE_FORMAT_16BIT_NORM));

    let formats = [
        (Tf::R16Unorm, DXGI_FORMAT_R16_UNORM), (Tf::R16Snorm, DXGI_FORMAT_R16_SNORM),
        (Tf::Rg16Unorm, DXGI_FORMAT_R16G16_UNORM), (Tf::Rg16Snorm, DXGI_FORMAT_R16G16_SNORM),
        (Tf::Rgba16Unorm, DXGI_FORMAT_R16G16B16A16_UNORM), (Tf::Rgba16Snorm, DXGI_FORMAT_R16G16B16A16_SNORM),
    ];
    let basic = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC | TextureUsages::COPY_DST;
    for (format, expected_dxgi) in formats {
        assert_eq!(map_texture_format(format), expected_dxgi);
        let caps = warp.get_texture_format_features(format);
        assert!(caps.allowed_usages.contains(basic), "{format:?} missing basic usages: {caps:?}");
        assert!(caps.flags.contains(TextureFormatFeatureFlags::FILTERABLE), "{format:?} unfilterable");
        let desc = TextureDescriptor {
            label: Some("dx12_16bit_norm"), size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format, usage: basic, view_formats: &[][..],
        };
        let tex = default_dev.create_texture(&desc).expect("create 16-bit norm texture");
        tex.create_view(&TextureViewDescriptor::default()).expect("create 16-bit norm view");
    }
    assert_eq!(map_texture_format_srv(Tf::P010, TextureAspect::Plane0), DXGI_FORMAT_R16_UNORM);
    assert_eq!(map_texture_format_srv(Tf::P010, TextureAspect::Plane1), DXGI_FORMAT_R16G16_UNORM);
}
