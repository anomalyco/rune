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
