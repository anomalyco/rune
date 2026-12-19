//! Unit tests for target-gated steady-state glyph atlas page caps, `LastFrame` growth up to the
//! cap, coldest-page eviction at the cap, and idle page reclamation back to a single page.

use super::*;

#[test]
fn steady_page_caps_match_target_architecture() {
    let mut atlas = Atlas::new();
    #[cfg(not(target_arch = "wasm32"))]
    {
        assert_eq!(MAX_STEADY_PAGES, 4);
        assert_eq!(MAX_STEADY_PAGES_LCD, 5);
    }
    #[cfg(target_arch = "wasm32")]
    {
        assert_eq!(MAX_STEADY_PAGES, 2);
        assert_eq!(MAX_STEADY_PAGES_LCD, 2);
    }
    assert_eq!(atlas.steady_pages(), MAX_STEADY_PAGES);
    atlas.lcd = true;
    assert_eq!(atlas.steady_pages(), MAX_STEADY_PAGES_LCD);
    assert!(MAX_STEADY_PAGES <= MAX_OVERFLOW_PAGES);
    assert!(MAX_STEADY_PAGES_LCD <= MAX_OVERFLOW_PAGES);
}

fn assert_steady_cap_behavior(lcd: bool, steady: usize) {
    let mut atlas = Atlas::new();
    atlas.lcd = lcd;
    assert_eq!(atlas.steady_pages(), steady);

    // Grow to `steady` pages across frames while keeping each prior page in `Use::LastFrame`
    // (touched last frame, not yet touched this frame) with `total_live` well below half a page
    // so `place()` exercises the `steady_pages()` gate rather than `Use::Idle` reuse.
    for page in 0..steady {
        if page > 0 {
            atlas.begin_frame(0);
            for prev in 0..page {
                atlas.touch(prev as u16, 100);
            }
            atlas.begin_frame(0);
            assert_eq!(
                atlas.resets(),
                0,
                "growing below steady cap must not evict (page={page})"
            );
            assert_eq!(atlas.page_count(), page);
        }
        let (placed_page, _, _) = atlas.place(1500, 1500).expect("place page-filling mask");
        assert_eq!(placed_page, page);
        assert_eq!(atlas.page_count(), page + 1);
        assert_eq!(atlas.resets(), 0);
    }

    // Once `steady` pages are all full with `total_live` below half a page (`needed == steady`),
    // `begin_frame(0)` evicts the coldest page (page 1), retains `steady` pages, rotates only
    // page 1's generation, and increments `resets()` for global-epoch consumers.
    atlas.begin_frame(0);
    for p in 0..steady {
        atlas.shelf_mut(p).full = true;
        let texels = if p == 1 { 100 } else { 1_000 };
        atlas.touch(p as u16, texels);
    }
    let gens_before = atlas.page_gens();
    let resets_before = atlas.resets();
    atlas.begin_frame(0);
    assert_eq!(atlas.page_count(), steady);
    assert_eq!(atlas.resets(), resets_before + 1);
    for (p, &before) in gens_before.iter().enumerate().take(steady) {
        if p == 1 {
            assert_ne!(
                atlas.page_gen(p as u16),
                before,
                "coldest page 1 must be evicted"
            );
        } else {
            assert_eq!(
                atlas.page_gen(p as u16),
                before,
                "warmer page {p} must survive"
            );
        }
    }

    // Mid-frame `place()` at the steady cap: refill evicted page 1 (leaving it non-full so
    // `begin_frame(0)` does not evict), keep all `steady` pages `Use::LastFrame` with page 0
    // coldest, then overflow via `place()` and confirm page 0 is recycled with `resets()` bumped.
    let (refill_page, _, _) = atlas.place(1500, 1500).expect("refill evicted page 1");
    assert_eq!(refill_page, 1);
    atlas.begin_frame(0);
    for p in 0..steady {
        let texels = if p == 0 { 100 } else { 1_000 };
        atlas.touch(p as u16, texels);
    }
    let gens_mid = atlas.page_gens();
    let resets_mid = atlas.resets();
    atlas.begin_frame(0);
    assert_eq!(
        atlas.resets(),
        resets_mid,
        "non-full page 1 avoids frame-boundary eviction"
    );
    let (recycled, _, _) = atlas
        .place(1500, 1500)
        .expect("recycle coldest steady page");
    assert_eq!(recycled, 0);
    assert_eq!(atlas.page_count(), steady);
    assert_eq!(atlas.resets(), resets_mid + 1);
    for (p, &before) in gens_mid.iter().enumerate().take(steady) {
        if p == 0 {
            assert_ne!(
                atlas.page_gen(p as u16),
                before,
                "coldest page 0 must be recycled"
            );
        } else {
            assert_eq!(
                atlas.page_gen(p as u16),
                before,
                "warmer page {p} must survive"
            );
        }
    }

    // Once all pages become `Use::Idle`, `reclaim_idle_pages()` still drops every secondary page
    // (`1..steady`) back down to a single page.
    atlas.begin_frame(0);
    atlas.begin_frame(0);
    assert!(atlas.reclaim_idle_pages());
    assert_eq!(atlas.page_count(), 1);
}

#[test]
fn steady_pages_grow_evict_coldest_and_reclaim_when_idle() {
    assert_steady_cap_behavior(false, MAX_STEADY_PAGES);
    assert_steady_cap_behavior(true, MAX_STEADY_PAGES_LCD);
}
