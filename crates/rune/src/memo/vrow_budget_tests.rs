//! Tests for the configurable per-`MemoCache` cold retention budget for offscreen `virtual_rows`
//! memo entries (`e.virtual_row != 0`).

use super::retention::{
    COLD_MAX_BYTES, COLD_MAX_ENTRIES, VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES,
};
use super::*;
use crate::{Env, el, text};

fn commit_at(mut cache: MemoCache, now_s: f64, view: impl FnOnce()) -> MemoCache {
    let since = cache.next_pass();
    let g = enter(
        cache,
        Env::new(true, 1.0),
        crate::SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
        false,
        false,
        None,
        LayoutRects::default(),
    );
    view();
    cache = g.finish().0;
    cache.keep_since(since, now_s);
    cache
}

fn assert_cold_gauge_exact(cache: &MemoCache) {
    if procwatch::gauges_enabled() {
        assert_eq!(
            cache.gauges.cold_bytes(),
            cache.cold_bytes() as usize,
            "MEMO_COLD_GAUGE must match exact cold_bytes()",
        );
    }
}

#[test]
fn virtual_row_cold_budget_defaults_clamp_preserve_and_drain() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        (VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES),
        (512 << 10, 256)
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(
        (VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES),
        (256 << 10, 64)
    );

    let mut cache = MemoCache::default();
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES),
    );

    // Oversized requests clamp to the platform's general cold memo ceiling and do not evict.
    assert!(!cache.set_virtual_row_cold_budget(u64::MAX, usize::MAX));
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );

    // `clear()` and `emptied()` preserve the configured budget.
    cache.clear();
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );
    let emptied = cache.emptied();
    assert_eq!(
        emptied.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );

    // Seed 2 view-level cold tab memos alongside `VIRTUAL_ROW_COLD_MAX_ENTRIES + 64` virtual-row
    // memos; with the raised budget all virtual-row entries stay warm on unmount.
    let target = VIRTUAL_ROW_COLD_MAX_ENTRIES + 64;
    cache = commit_at(cache, 1.0, || {
        for t in 0..2u32 {
            drop(memo(format!("tab-{t}"), 0u32, || text("tab")));
        }
        for i in 0..target {
            let tag = virtual_row_tag("list", &format!("k-{i}"));
            drop(in_virtual_row(tag, || {
                memo(format!("row-{i}"), 0u32, || text("row"))
            }));
        }
    });
    cache = commit_at(cache, 1.0, || {
        drop(memo("shell", 0u32, el));
    });
    assert_eq!(cache.cold_virtual_row_len(), target);
    assert_eq!(cache.cold_view_len(), 2);
    assert_cold_gauge_exact(&cache);

    // Tight per-call budget in `keep_since_with_byte_budget` still caps below the configured max.
    let since = cache.next_pass();
    let g = enter(
        cache,
        Env::new(true, 1.0),
        crate::SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
        false,
        false,
        None,
        LayoutRects::default(),
    );
    drop(memo("shell", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 32, COLD_MAX_BYTES);
    assert!(cache.cold_virtual_row_len() <= 32);
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );
    assert_cold_gauge_exact(&cache);

    // Shrinking below the currently retained cold virtual rows evicts immediately without
    // touching the tab/view SLRU pool or polluting `GhostRing`.
    assert!(cache.set_virtual_row_cold_budget(VIRTUAL_ROW_COLD_MAX_BYTES, 8));
    assert!(cache.cold_virtual_row_len() <= 8);
    assert_eq!(cache.cold_view_len(), 2);
    assert_eq!(cache.ghost.len(), 0);
    assert_cold_gauge_exact(&cache);

    // Zero bytes evicts remaining cold virtual rows and disables retention on unmount.
    assert!(cache.set_virtual_row_cold_budget(0, 8));
    assert_eq!(cache.cold_virtual_row_len(), 0);
    assert_eq!(cache.cold_view_len(), 2);
    assert_cold_gauge_exact(&cache);
    cache = commit_at(cache, 2.0, || {
        let tag = virtual_row_tag("list", "ephemeral-bytes");
        drop(in_virtual_row(tag, || memo("eb", 0u32, || text("row"))));
    });
    cache = commit_at(cache, 2.0, || drop(memo("shell", 0u32, el)));
    assert_eq!(cache.cold_virtual_row_len(), 0);

    // Zero entries likewise disables cold retention on unmount.
    assert!(!cache.set_virtual_row_cold_budget(16 << 10, 0));
    cache = commit_at(cache, 3.0, || {
        let tag = virtual_row_tag("list", "ephemeral-entries");
        drop(in_virtual_row(tag, || memo("ee", 0u32, || text("row"))));
    });
    cache = commit_at(cache, 3.0, || drop(memo("shell", 0u32, el)));
    assert_eq!(cache.cold_virtual_row_len(), 0);

    // `flush_cold_after_view_close`, `rest`, and native `trim_unused` still drain to zero while
    // keeping the configured budget intact.
    assert!(!cache.set_virtual_row_cold_budget(COLD_MAX_BYTES, COLD_MAX_ENTRIES));
    let seed_cold_row = |c: MemoCache, t: f64, name: &str| {
        let c = commit_at(c, t, || {
            let tag = virtual_row_tag("list", name);
            drop(in_virtual_row(tag, || memo(name, 0u32, || text("row"))));
        });
        commit_at(c, t, || drop(memo("shell", 0u32, el)))
    };

    cache = seed_cold_row(cache, 4.0, "drain-close");
    assert_eq!(cache.cold_virtual_row_len(), 1);
    assert!(cache.flush_cold_after_view_close());
    assert_eq!(cache.cold_virtual_row_len(), 0);
    assert_eq!(cache.live_len(), 1);
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );

    cache = seed_cold_row(cache, 5.0, "drain-rest");
    assert_eq!(cache.cold_virtual_row_len(), 1);
    assert!(cache.rest());
    assert_eq!(cache.cold_virtual_row_len(), 0);
    assert_eq!(cache.cold_bytes(), 0);
    assert_eq!(
        cache.virtual_row_cold_budget(),
        (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        cache = seed_cold_row(cache, 6.0, "drain-age");
        assert_eq!(cache.cold_virtual_row_len(), 1);
        assert!(cache.trim_unused(6.0 + MemoCache::COLD_MAX_AGE_SECS));
        assert_eq!(cache.cold_virtual_row_len(), 0);
        assert_eq!(
            cache.virtual_row_cold_budget(),
            (COLD_MAX_BYTES, COLD_MAX_ENTRIES)
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn virtual_row_cold_budget_flows_through_app_window_spec_shared_and_runtime() {
    use crate::app::shared_runtime::{SharedWindowDefaults, shared_runtime_for_spec};
    use crate::runtime::SharedState;
    use crate::{App, AppSpec, Cx, El, Runtime, SharedWindowSpec, WindowSpec};

    fn empty_view(_: &(), _: &mut Cx<()>) -> El {
        el()
    }
    let spec = || AppSpec::new("vrow", (320.0, 240.0), || (), empty_view);
    let default = (VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES);
    let ceiling = (COLD_MAX_BYTES, COLD_MAX_ENTRIES);
    let custom = (192 << 10, 48);

    let mut rt = Runtime::new((), empty_view, (320.0, 240.0), Env::default());
    assert_eq!(rt.virtual_row_cold_budget(), default);
    rt.set_virtual_row_cold_budget(u64::MAX, usize::MAX);
    assert_eq!(rt.virtual_row_cold_budget(), ceiling);
    rt.set_virtual_row_cold_budget(0, 0);
    assert_eq!(rt.virtual_row_cold_budget(), (0, 0));

    let app_clamped = App::new(spec()).virtual_row_cold_budget(u64::MAX, usize::MAX);
    assert_eq!(app_clamped.runtime.virtual_row_cold_budget, ceiling);
    assert_eq!(
        WindowSpec::from_app("w1", app_clamped)
            .app
            .runtime
            .virtual_row_cold_budget,
        ceiling
    );
    assert_eq!(
        WindowSpec::new("w2", spec())
            .virtual_row_cold_budget(custom.0, custom.1)
            .app
            .runtime
            .virtual_row_cold_budget,
        custom,
    );

    assert_eq!(
        SharedWindowDefaults::default().virtual_row_cold_budget,
        default
    );
    let app_custom = App::new(spec()).virtual_row_cold_budget(custom.0, custom.1);
    let defaults = SharedWindowDefaults::from_app(&app_custom);
    assert_eq!(defaults.virtual_row_cold_budget, custom);
    let shared = SharedState::new(());
    shared.set_defaults_any(Box::new(defaults));
    let shared_rt = shared_runtime_for_spec(
        &SharedWindowSpec::new("secondary", "Secondary", (320.0, 240.0), empty_view),
        shared,
        (320.0, 240.0),
        Env::new(true, 1.0),
        std::sync::Arc::new(|| {}),
        None,
        true,
    );
    assert_eq!(shared_rt.core.virtual_row_cold_budget(), custom);
}
