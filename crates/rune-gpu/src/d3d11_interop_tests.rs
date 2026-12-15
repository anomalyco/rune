#![cfg_attr(target_os = "windows", allow(unsafe_code))]

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{SystemDllCache, system_dll_cache_key};

#[test]
fn system_dll_cache_key_rejects_paths_and_lowercases_bare_names() {
    assert_eq!(system_dll_cache_key(""), None);
    assert_eq!(system_dll_cache_key("..\\d3d11.dll"), None);
    assert_eq!(system_dll_cache_key("dir/d3d11.dll"), None);
    assert_eq!(system_dll_cache_key("C:/Windows/System32/d3d11.dll"), None);
    assert_eq!(system_dll_cache_key("C:d3d11.dll"), None);
    assert_eq!(system_dll_cache_key("d3d11.dll\0evil"), None);
    assert_eq!(system_dll_cache_key("d3d11.dll").as_deref(), Some("d3d11.dll"));
    assert_eq!(system_dll_cache_key("CoreMessaging.dll").as_deref(), Some("coremessaging.dll"));
    assert_eq!(system_dll_cache_key("DCOMP.DLL").as_deref(), Some("dcomp.dll"));
}

#[test]
fn system_dll_cache_loads_once_per_case_folded_name_and_never_caches_failures() {
    let cache = SystemDllCache::new();
    let loads = AtomicUsize::new(0);
    let frees = AtomicUsize::new(0);

    // Invalid names never invoke the loader.
    assert_eq!(
        cache.get_or_load(
            "..\\dcomp.dll",
            |_| {
                loads.fetch_add(1, Ordering::SeqCst);
                Some(0x1000)
            },
            |_| {
                frees.fetch_add(1, Ordering::SeqCst);
            },
        ),
        None
    );
    assert_eq!(loads.load(Ordering::SeqCst), 0);

    // Failed loads (None) and null handles (Some(0)) are not cached.
    assert_eq!(
        cache.get_or_load(
            "missing.dll",
            |_| {
                loads.fetch_add(1, Ordering::SeqCst);
                None
            },
            |_| {
                frees.fetch_add(1, Ordering::SeqCst);
            },
        ),
        None
    );
    assert_eq!(
        cache.get_or_load(
            "missing.dll",
            |_| {
                loads.fetch_add(1, Ordering::SeqCst);
                Some(0)
            },
            |_| {
                frees.fetch_add(1, Ordering::SeqCst);
            },
        ),
        None
    );
    assert_eq!(loads.load(Ordering::SeqCst), 2);

    // Successful load is cached across repeated calls and ASCII case variants.
    let first = cache.get_or_load(
        "dcomp.dll",
        |_| {
            loads.fetch_add(1, Ordering::SeqCst);
            Some(0x2000)
        },
        |_| {
            frees.fetch_add(1, Ordering::SeqCst);
        },
    );
    let second = cache.get_or_load(
        "dcomp.dll",
        |_| {
            loads.fetch_add(1, Ordering::SeqCst);
            Some(0x9999)
        },
        |_| {
            frees.fetch_add(1, Ordering::SeqCst);
        },
    );
    let upper = cache.get_or_load(
        "DCOMP.DLL",
        |_| {
            loads.fetch_add(1, Ordering::SeqCst);
            Some(0x8888)
        },
        |_| {
            frees.fetch_add(1, Ordering::SeqCst);
        },
    );
    assert_eq!(first, Some(0x2000));
    assert_eq!(second, Some(0x2000));
    assert_eq!(upper, Some(0x2000));
    assert_eq!(loads.load(Ordering::SeqCst), 3);
    assert_eq!(frees.load(Ordering::SeqCst), 0);

    // Distinct DLLs get distinct cache entries.
    let uxtheme = cache.get_or_load(
        "uxtheme.dll",
        |_| {
            loads.fetch_add(1, Ordering::SeqCst);
            Some(0x3000)
        },
        |_| {
            frees.fetch_add(1, Ordering::SeqCst);
        },
    );
    assert_eq!(uxtheme, Some(0x3000));
    assert_eq!(loads.load(Ordering::SeqCst), 4);
}

#[test]
fn system_dll_cache_releases_lock_across_load_and_frees_racing_duplicate() {
    let cache = SystemDllCache::new();
    let freed = AtomicUsize::new(0);

    // Simulate a concurrent/re-entrant first load of the same DLL while the outer load is in
    // flight. Succeeding proves the cache mutex is not held during `load` or `free`, and that the
    // racing outer call frees its duplicate handle and returns the winning entry.
    let result = cache.get_or_load(
        "uxtheme.dll",
        |_| {
            let winner = cache.get_or_load("UXTHEME.DLL", |_| Some(0x4000), |_| {});
            assert_eq!(winner, Some(0x4000));
            Some(0x5000)
        },
        |dup| {
            // Re-reading the cache inside `free` also proves the mutex is not held during `free`.
            assert_eq!(cache.get_or_load("uxtheme.dll", |_| Some(0x7000), |_| {}), Some(0x4000));
            freed.store(dup, Ordering::SeqCst);
        },
    );
    assert_eq!(result, Some(0x4000));
    assert_eq!(freed.load(Ordering::SeqCst), 0x5000);
}

#[cfg(target_os = "windows")]
mod win32 {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    use super::super::{
        create_d3d11_device_for_luid, create_shared_fence, create_shared_render_target,
        d3d12_device_luid, load_system_dll,
    };

    #[test]
    fn load_system_dll_rejects_paths_and_caches_d3d11() {
        assert!(load_system_dll("").is_none());
        assert!(load_system_dll("..\\d3d11.dll").is_none());
        assert!(load_system_dll("C:/Windows/System32/d3d11.dll").is_none());
        let first = load_system_dll("d3d11.dll").expect("d3d11.dll");
        let second = load_system_dll("d3d11.dll").expect("d3d11.dll cached");
        let upper = load_system_dll("D3D11.DLL").expect("D3D11.DLL cached");
        assert_eq!(first, second);
        assert_eq!(first, upper);
    }

    #[test]
    fn shared_fence_and_render_target_round_trip_on_adapter() {
        let mut desc = crate::InstanceDescriptor::new_without_display_handle();
        desc.backends = crate::Backends::DX12;
        let instance = crate::Instance::new(desc);
        let pick = match crate::pick::pick(&instance, None, false) {
            Ok(pick) => pick,
            Err(err) => {
                if crate::skip_test_without_gpu(&err) {
                    return;
                }
                unreachable!();
            }
        };
        let (device, _queue) =
            rune_core::task::block_on(pick.adapter.request_device(&crate::DeviceDescriptor::default()))
                .expect("d3d12 device");
        let (d3d12, luid) = d3d12_device_luid(&device).expect("d3d12 device and luid");
        let d3d11 = create_d3d11_device_for_luid(luid, false, false).expect("d3d11 device");
        assert_eq!(d3d11.luid.LowPart, luid.LowPart);
        assert_eq!(d3d11.luid.HighPart, luid.HighPart);

        let fence = create_shared_fence(&d3d12, &d3d11.device5).expect("shared fence");
        // SAFETY: CPU signal on D3D12 fence is visible on the opened D3D11 fence.
        unsafe {
            fence.d3d12.Signal(7).expect("signal d3d12 fence");
            assert_eq!(fence.d3d11.GetCompletedValue(), 7);
        }

        assert!(
            create_shared_render_target(&d3d12, &d3d11.device1, (0, 64), DXGI_FORMAT_B8G8R8A8_UNORM)
                .is_err()
        );
        let target = create_shared_render_target(
            &d3d12,
            &d3d11.device1,
            (64, 48),
            DXGI_FORMAT_B8G8R8A8_UNORM,
        )
        .expect("shared render target");
        assert_eq!(target.size, (64, 48));
        let mut d11_desc = Default::default();
        // SAFETY: plain query on a live D3D11 texture opened from D3D12.
        unsafe { target.d3d11.GetDesc(&mut d11_desc) };
        assert_eq!((d11_desc.Width, d11_desc.Height), (64, 48));
        assert_eq!(d11_desc.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
    }
}
