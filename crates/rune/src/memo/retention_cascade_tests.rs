//! Tests for parent-first cohort cascade eviction and shared-digest `Rc` refcount protection
//! in [`MemoCache::keep_since`].

use std::rc::Rc;

use super::super::*;
use crate::{Env, col, el, text};

fn enter_cache(cache: MemoCache) -> Guard {
    enter(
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
        None,
        LayoutRects::default(),
    )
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
fn parent_first_cascade_frees_evicted_children_under_count_and_byte_caps() {
    // 1. Entry-count cap: 4 depth-0 sibling rows each with 3 nested digest leaves (16 cold entries).
    //    Capping to 8 entries evicts 2 complete rows + their 6 unshared leaves, leaving 2 intact
    //    rows + 6 leaves, and every evicted child's `Rc<Built>` drops to strong_count == 0.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for r in 0..4u64 {
        drop(memo(format!("row-{r}"), 0u32, move || {
            col().children(
                (0..3u64)
                    .map(move |l| cached((r + 1, l + 100), move || text(format!("leaf {r}:{l}")))),
            )
        }));
    }
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 64);
    let leaf_weaks: Vec<(super::super::key::DigestKey, _)> = cache
        .digest_entries
        .iter()
        .map(|(&dk, e)| (dk, Rc::downgrade(&e.built.0)))
        .collect();
    assert_eq!(cache.entries.len(), 4);
    assert_eq!(leaf_weaks.len(), 12);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other-tab", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 8);

    assert_eq!(
        cache.entries.len() - 1 + cache.digest_entries.len(),
        8,
        "count-cap cascade hits exact max_cold == 8",
    );
    let surviving_rows = (0..4u64)
        .filter(|r| cache.entries.contains_key(format!("row-{r}").as_str()))
        .count();
    assert_eq!(
        surviving_rows, 2,
        "parent-first cascade keeps 2 intact sibling rows instead of evicting all 4 parents",
    );
    let mut evicted_leaves = 0usize;
    for (dk, weak) in &leaf_weaks {
        if !cache.digest_entries.contains_key(dk) {
            assert!(
                weak.upgrade().is_none(),
                "evicted leaf digest must drop to strong_count == 0 (never pinned by surviving parent)",
            );
            evicted_leaves += 1;
        }
    }
    assert_eq!(
        evicted_leaves, 6,
        "all 6 leaves of the 2 evicted rows dropped cleanly"
    );
    assert_cold_gauge_exact(&cache);

    // 2. Byte-cap pressure across 6 sibling depth-0 rows (~2 KiB leaf each): capping to 9 KiB
    //    cascades evicted rows with their leaves, freeing every evicted leaf's `Rc<Built>`.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for r in 0..6u64 {
        drop(memo(format!("srow-{r}"), 0u32, move || {
            col().child(cached((r + 10, 1), || text("z".repeat(2048))))
        }));
    }
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);
    let byte_weaks: Vec<(super::super::key::DigestKey, _)> = cache
        .digest_entries
        .iter()
        .map(|(&dk, e)| (dk, Rc::downgrade(&e.built.0)))
        .collect();

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other-tab", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 9 * 1024);

    assert!(cache.cold_bytes() <= 9 * 1024);
    let surviving_rows = (0..6u64)
        .filter(|r| cache.entries.contains_key(format!("srow-{r}").as_str()))
        .count();
    assert!(
        surviving_rows >= 2,
        "byte-cap cascade preserves intact sibling depth-0 rows (survived={surviving_rows})",
    );
    for (dk, weak) in &byte_weaks {
        if !cache.digest_entries.contains_key(dk) {
            assert!(
                weak.upgrade().is_none(),
                "byte-evicted leaf digest must drop to strong_count == 0",
            );
        }
    }
    assert_cold_gauge_exact(&cache);
}

#[test]
fn shared_digest_pinned_by_surviving_younger_parent_is_not_cascade_evicted() {
    let mut cache = MemoCache::default();

    // Commit 1: older parent `p1` builds unshared leaf `(100, 1)` and shared digest `(999, 999)`.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("p1", 0u32, || {
        col().children([
            cached((100, 1), || text("u".repeat(2048))),
            cached((999, 999), || text("s".repeat(2048))),
        ])
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);

    let u1_key = cache
        .digest_entries
        .keys()
        .copied()
        .find(|dk| dk.h1 == 100 && dk.h2 == 1)
        .expect("unshared leaf key in p1");
    let shared_key = cache
        .digest_entries
        .keys()
        .copied()
        .find(|dk| dk.h1 == 999 && dk.h2 == 999)
        .expect("shared digest key in p1");
    let shared_placeholder = cache.digest_entries[&shared_key].built.placeholder(None);
    let u1_weak = Rc::downgrade(&cache.digest_entries[&u1_key].built.0);
    let shared_weak = Rc::downgrade(&cache.digest_entries[&shared_key].built.0);

    // Commit 2: younger parent `p2` embeds a placeholder referencing the same `shared_key`
    // `BuiltRc` (strong_count = 3: cache + p1.built + p2.built) plus its own unshared leaf.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("p2", 0u32, move || {
        col().children([
            cached((200, 2), || text("v".repeat(2048))),
            shared_placeholder,
        ])
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);
    assert_eq!(Rc::strong_count(&cache.digest_entries[&u1_key].built.0), 2);
    assert_eq!(
        Rc::strong_count(&cache.digest_entries[&shared_key].built.0),
        3
    );

    // Commit 3: unmount `p2` too so all 5 entries are cold:
    // {p1, u1, shared} (cold_since = 2) and {p2, u2} (cold_since = 3).
    // Cap to 3 cold entries: `p1` + `u1` evict, while `shared` stays pinned by surviving `p2`
    // (`strong_count == 2` after dropping `p1`) so cascade skips it and keeps gauges exact.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 3);

    assert!(!cache.entries.contains_key("p1"), "older parent p1 evicted");
    assert!(
        !cache.digest_entries.contains_key(&u1_key),
        "unshared child u1 cascade-evicted"
    );
    assert!(
        u1_weak.upgrade().is_none(),
        "unshared child u1 dropped to strong_count == 0"
    );

    assert!(
        cache.entries.contains_key("p2"),
        "younger parent p2 survived"
    );
    assert!(
        cache.digest_entries.contains_key(&shared_key),
        "shared digest pinned by surviving p2 must stay cached and accounted",
    );
    assert_eq!(
        Rc::strong_count(&cache.digest_entries[&shared_key].built.0),
        2,
        "shared digest refcount dropped from 3 -> 2 (cache + surviving p2)",
    );
    assert!(
        shared_weak.upgrade().is_some(),
        "shared digest Built stays alive for p2"
    );
    assert_cold_gauge_exact(&cache);
}

#[test]
fn memo_gauges_track_tables_and_budget_cached_closures_in_cold_cap() {
    use super::{MEMO_LIVE_GAUGE, entry_cold_bytes};

    let mut cache = MemoCache::default();
    cache.flattened.reserve(64);
    cache.flattened_lists.reserve(32);
    cache.flattened_siblings.reserve(32);
    cache.pure_counts.reserve(32);
    cache.split_scratch.reserve(256);
    cache.sync_gauges();
    if procwatch::gauges_enabled() {
        let tables_before = cache.gauges.table_bytes();
        let flat_entry = std::mem::size_of::<(u64, crate::runtime::memo_reuse::FlattenedMemo)>();
        assert!(tables_before >= 64 * flat_entry);
        assert!(MEMO_LIVE_GAUGE.get() >= tables_before as i64);
        cache.rest();
        assert!(cache.gauges.table_bytes() <= tables_before);
    }

    let payload = [7u8; 512];
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("memo-small", 0u32, || el().on_press(|_: &mut ()| {})));
    drop(memo("memo-large", 0u32, || {
        el().on_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        })
    }));
    // Outer wrapper sharing inner memo's `Rc<Shared>` must not double-count child closures.
    drop(memo("memo-wrap", 0u32, || {
        memo("memo-inner", 0u32, || {
            col().child(el().on_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            }))
        })
    }));
    // Directly wrapped root sharing inner root's `Rc<Handlers>` must not double-count either.
    drop(memo("memo-wrap-root", 0u32, || {
        memo("memo-inner-root", 0u32, || {
            el().on_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            })
        })
    }));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    // Dynamic handler closure excess is computed during sealing and budgeted inside `entry_cold_bytes`.
    let extra_large = cache.entries["memo-large"].built.closure_extra_bytes;
    let extra_inner = cache.entries["memo-wrap/memo-inner"].built.closure_extra_bytes;
    let extra_wrap = cache.entries["memo-wrap"].built.closure_extra_bytes;
    let extra_inner_root = cache.entries["memo-wrap-root/memo-inner-root"]
        .built
        .closure_extra_bytes;
    let extra_wrap_root = cache.entries["memo-wrap-root"].built.closure_extra_bytes;
    assert!(
        extra_large >= 448,
        "512 B capture excess expected >= 448 (got {extra_large})",
    );
    assert!(extra_inner >= 448);
    assert!(extra_inner_root >= 448);
    assert_eq!(
        extra_wrap, 0,
        "wrapper sharing inner Rc<Shared> must not double-count",
    );
    assert_eq!(
        extra_wrap_root, 0,
        "directly wrapped root sharing inner Rc<Handlers> must not double-count",
    );
    let small_bytes = entry_cold_bytes(&cache.entries["memo-small"]);
    let large_bytes = entry_cold_bytes(&cache.entries["memo-large"]);
    assert_eq!(large_bytes, small_bytes + extra_large as u64);

    let total_extra = extra_large + extra_inner + extra_inner_root;
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_closure_bytes(), total_extra);
        assert_eq!(cache.gauges.cold_closure_bytes(), 0);
    }

    // Moving memos cold transfers cached closure attribution from live to cold without re-walking.
    let since2 = cache.next_pass();
    let g2 = enter_cache(cache);
    drop(memo("memo-small", 0u32, || el().on_press(|_: &mut ()| {})));
    cache = g2.finish().0;
    cache.keep_since(since2, f64::NAN);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_closure_bytes(), 0);
        assert_eq!(cache.gauges.cold_closure_bytes(), total_extra);
        assert_eq!(cache.gauges.cold_bytes(), cache.cold_bytes() as usize);
    }

    // Tight byte budget below `large_bytes` (but above `small_bytes`) evicts large-closure cold memos.
    let budget = small_bytes + 64;
    assert!(budget < large_bytes);
    let since3 = cache.next_pass();
    let g3 = enter_cache(cache);
    drop(memo("memo-small", 0u32, || el().on_press(|_: &mut ()| {})));
    cache = g3.finish().0;
    cache.keep_since_with_byte_budget(since3, 32, 512, budget);
    assert!(!cache.entries.contains_key("memo-large"), "closure-heavy cold memo evicted under byte cap");
    assert!(!cache.entries.contains_key("memo-wrap-root"), "wrapper of oversized closure memo evicted");
    assert!(cache.cold_bytes() <= budget);
    assert_cold_gauge_exact(&cache);

    // clear() releases backing tables and zeroes table_bytes() honestly.
    cache.clear();
    assert_eq!(cache.gauges.table_bytes(), 0);
    assert_eq!(cache.entries.capacity(), 0);
}

fn gradient_stroke_pan_shape(paths: usize, pan_x: f32) -> crate::Shape {
    let style = crate::StrokeStyle::new()
        .with_cap(crate::LineCap::Butt)
        .with_join(crate::LineJoin::Miter);
    let base_stroke = crate::Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 };
    let stop0 = crate::Color { r: 0.05, g: 0.6, b: 1.0, a: 1.0 };
    let stop1 = crate::Color { r: 0.8, g: 0.15, b: 0.7, a: 0.4 };
    let mut shape = crate::Shape::with_capacity(paths * 2);
    for idx in 0..paths {
        let col_i = (idx % 20) as f32;
        let row_i = (idx / 20) as f32;
        let ox = pan_x + col_i * 36.0;
        let oy = 10.0 + row_i * 34.0;
        let skew = ((idx as f32) * 0.37).sin() * 4.0;
        let stroke_pts: Vec<[f32; 2]> = (0..=24)
            .map(|k| {
                let t = k as f32 / 24.0;
                let u = 1.0 - t;
                let u2 = u * u;
                let t2 = t * t;
                let p0 = [ox, oy + 14.0];
                let c1 = [ox + 10.0, oy + skew];
                let c2 = [ox + 20.0, oy + 28.0 - skew];
                let p3 = [ox + 30.0, oy + 14.0];
                [
                    u2 * u * p0[0] + 3.0 * u2 * t * c1[0] + 3.0 * u * t2 * c2[0] + t2 * t * p3[0],
                    u2 * u * p0[1] + 3.0 * u2 * t * c1[1] + 3.0 * u * t2 * c2[1] + t2 * t * p3[1],
                ]
            })
            .collect();
        let mut ribbon = Vec::with_capacity(stroke_pts.len() * 2);
        for &[x, y] in &stroke_pts {
            ribbon.push([x, y - 2.0]);
        }
        for &[x, y] in stroke_pts.iter().rev() {
            ribbon.push([x, y + 2.0]);
        }
        let grad = crate::ShapeGradient::linear([ox, oy + 14.0], [ox + 30.0, oy + 14.0], [(0.0, stop0), (1.0, stop1)]);
        shape = shape
            .stroke_styled(stroke_pts, false, 4.0, style.clone(), base_stroke)
            .fill_gradient(ribbon, grad);
    }
    shape
}

#[test]
fn visual_rare_retained_bytes_accounts_for_shape_builder_grid_and_radial_stops() {
    let bare = el().shadow(2.0, 4.0, crate::Color::BLACK);
    let bare_bytes = bare.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();

    // 1. El::shape bytes must be non-zero and scale proportionally with path count.
    let small_shape = gradient_stroke_pan_shape(10, 0.0);
    let large_shape = gradient_stroke_pan_shape(200, 0.0);
    assert!(large_shape.retained_bytes() > small_shape.retained_bytes() * 10);
    let el_small = el().shape(small_shape);
    let el_large = el().shape(large_shape);
    let small_bytes = el_small.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    let large_bytes = el_large.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    assert!(small_bytes > bare_bytes, "10-path El::shape must exceed bare VisualRare");
    assert!(
        large_bytes > small_bytes * 10,
        "200-path El::shape ({large_bytes} B) must scale past 10x 10-path El::shape ({small_bytes} B)"
    );

    // 2. El::live_shape (`shape_builder`) must account for its underlying LiveShape buffers.
    let live = crate::LiveShape::new(gradient_stroke_pan_shape(100, 0.0));
    let el_live = el().live_shape(&live);
    let live_bytes = el_live.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    assert!(
        live_bytes > bare_bytes + 32 * 1024,
        "100-path live_shape must account for LiveShape buffers (got {live_bytes} B)"
    );

    // 3. grid(...) (`VisualRare::grid`) must account for GridRow text and vector overlays.
    let row = Rc::new(
        crate::el::GridRow::new("hello grid row", Vec::new(), crate::TextStyle::new(13.0, 400.0))
            .shape(gradient_stroke_pan_shape(40, 0.0)),
    );
    let el_grid = crate::el::grid(80, 8.0, 16.0, vec![row]);
    let grid_bytes = el_grid.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    assert!(
        grid_bytes > bare_bytes + 16 * 1024,
        "grid with 40-path overlay must account for GridRow shape bytes (got {grid_bytes} B)"
    );

    // 4. El::radial_gradient (`VisualRare::radial`) must account for its stop slice length.
    let el_r2 = el().radial_gradient(
        [0.5, 0.5],
        1.0f32,
        [(0.0, crate::Color::BLACK), (1.0, crate::Color::WHITE)],
    );
    let stops16: Vec<(f32, crate::Color)> = (0..16)
        .map(|i| (i as f32 / 15.0, crate::Color::WHITE))
        .collect();
    let el_r16 = el().radial_gradient([0.5, 0.5], 1.0f32, stops16);
    let r2_bytes = el_r2.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    let r16_bytes = el_r16.vis.cold.get().unwrap().rare.get().unwrap().retained_bytes();
    assert!(
        r16_bytes >= r2_bytes + 14 * std::mem::size_of::<(f32, crate::Color)>(),
        "radial_gradient must account for stop slice bytes (r2={r2_bytes}, r16={r16_bytes})"
    );
}

#[test]
fn unmounted_shape_memos_evict_under_cold_max_bytes_across_120_frame_pan() {
    use super::COLD_MAX_BYTES;

    // 120 continuous pan frames (< COLD_GRACE_COMMITS = 128), each unmounting the prior frame's
    // 200-path gradient-stroke El::shape memo. Without VisualRare shape byte accounting, all 120
    // unmounted memos would stay resident past COLD_MAX_BYTES for 128 commits.
    let paths = if COLD_MAX_BYTES >= (16 << 20) { 300 } else { 200 };
    let mut cache = MemoCache::default();
    for frame in 0..120usize {
        let pan_x = 10.0 + (frame as f32 * 0.2).sin() * 40.0;
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(format!("pan-frame-{frame}"), 0u32, move || {
            el().shape(gradient_stroke_pan_shape(paths, pan_x))
        }));
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);

        assert!(
            cache.cold_bytes() <= COLD_MAX_BYTES,
            "frame {frame}: cold bytes ({}) exceeded COLD_MAX_BYTES ({COLD_MAX_BYTES})",
            cache.cold_bytes(),
        );
        assert_cold_gauge_exact(&cache);
    }

    assert!(
        !cache.entries.contains_key("pan-frame-0"),
        "oldest unmounted 200-path shape memo must evict under COLD_MAX_BYTES before 128 commits",
    );
    assert!(
        cache.entries.contains_key("pan-frame-119"),
        "active pan frame's shape memo must remain resident",
    );
    assert!(
        cache.entries.len() < 120,
        "unmounted shape memos must evict under COLD_MAX_BYTES (retained {} of 120)",
        cache.entries.len(),
    );
}

#[test]
fn cold_slru_and_ghost_ring_resist_scans_promote_cyclic_tabs_and_flush_on_rest() {
    use super::GHOST_RING_CAP;

    // 1. Reused warm tabs promote into the 80% protected segment and survive one-shot scans,
    //    while evicted cyclic tab keys enter the ghost ring and promote directly on re-insert.
    let mut cache = MemoCache::default();
    for id in ["t0", "t1"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, || text("w".repeat(1024))));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 64, 10);
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("t0", 0u32, || text("w".repeat(1024))));
    drop(memo("t1", 0u32, || text("w".repeat(1024))));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 64, 10);
    assert!(cache.entries["t0"].promoted && cache.entries["t1"].promoted);

    // One-shot scan of 12 distinct tabs under `max_cold = 5` (4 protected / 1 probationary):
    // t0 & t1 stay protected while scan tabs evict from probationary and populate the ghost ring.
    for i in 0..12u32 {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(format!("scan-{i}"), 0u32, || text("s".repeat(1024))));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 64, 5);
    }
    assert!(cache.entries.contains_key("t0"), "promoted t0 must survive one-shot scan");
    assert!(cache.entries.contains_key("t1"), "promoted t1 must survive one-shot scan");
    assert!(!cache.entries.contains_key("scan-0"), "oldest one-shot scan entry evicted");
    assert!(!cache.ghost.is_empty(), "capacity evictions populate ghost promotion ring");
    assert_cold_gauge_exact(&cache);

    // Cyclic revisit of evicted `scan-0`: ghost ring promotes it directly (`promoted = true`).
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("scan-0", 0u32, || text("s".repeat(1024))));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 64, 5);
    assert!(
        cache.entries["scan-0"].promoted,
        "re-inserting a recently evicted key from the ghost ring must promote directly",
    );

    // Protected overflow (> 80% cap = 4 of 5): promote 6 tabs so oldest protected demotes into
    // probationary rather than discarding active working sets ahead of budget.
    for id in ["p0", "p1", "p2", "p3", "p4", "p5"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, || text("p".repeat(512))));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 64, 32);
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for id in ["p0", "p1", "p2", "p3", "p4", "p5"] {
        drop(memo(id, 0u32, || text("p".repeat(512))));
    }
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 64, 32);
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live-now", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 64, 5);
    let cold_entries: Vec<&Entry> = cache.entries.values().filter(|e| e.cold.cold_since != 0).collect();
    assert_eq!(cold_entries.len(), 5, "total cold entries must fill full 100% cap");
    let prot_left = cold_entries.iter().filter(|e| e.promoted).count();
    assert!(prot_left <= 4, "protected segment capped at 80% (got {prot_left})");
    assert_cold_gauge_exact(&cache);

    // 2. Ghost ring stays strictly bounded at 4,096 slots with zero unbounded growth.
    let mut ring = super::GhostRing::default();
    for h in 1..=(GHOST_RING_CAP as u64 + 64) {
        ring.push(h);
    }
    assert_eq!(ring.len(), GHOST_RING_CAP);
    assert!(!ring.contains(1));
    assert!(ring.contains(GHOST_RING_CAP as u64 + 64));

    // 3. MemoCache::rest() flushes all cold entries to 0 B, clears the ghost ring, and releases
    //    `park_staging` capacity (which `table_bytes()` accounts for while active).
    cache.park_staging.reserve(64);
    cache.sync_tables_gauge();
    let staging_cap_bytes =
        cache.park_staging.capacity() * std::mem::size_of::<crate::runtime::memo_reuse::ParkedFlatSubtree>();
    if procwatch::gauges_enabled() {
        assert!(cache.gauges.table_bytes() >= staging_cap_bytes);
    }
    cache.rest();
    assert_eq!(cache.cold_bytes(), 0, "rest() must flush cold bytes to 0 B");
    assert_eq!(cache.ghost.len(), 0, "rest() must clear ghost ring");
    assert_eq!(cache.park_staging.capacity(), 0, "rest() must release park_staging capacity");
    assert_cold_gauge_exact(&cache);
}

#[test]
fn slru_enforces_parent_first_for_direct_wrappers_revisits_skipped_leaves_and_promotes_cross_commit_only() {
    // 1. Same-commit multi-pass measurement retries (two `enter` passes before `keep_since`)
    //    must NOT promote a newly built entry; only a hit in a later commit promotes it.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("retry-row", 0u32, || text("first pass")));
    cache = g.finish().0;
    assert!(!cache.entries["retry-row"].promoted);
    let g = enter_cache(cache);
    drop(memo("retry-row", 0u32, || text("first pass")));
    cache = g.finish().0;
    assert!(
        !cache.entries["retry-row"].promoted,
        "same-commit retry pass must not falsely promote an entry",
    );
    cache.keep_since_with_budget(since, 64, 32);
    assert!(!cache.entries["retry-row"].promoted);

    // Next commit (`keep_epoch` incremented by `keep_since`): reuse promotes the entry.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("retry-row", 0u32, || text("first pass")));
    cache = g.finish().0;
    assert!(
        cache.entries["retry-row"].promoted,
        "reusing an entry in a distinct subsequent commit must promote it",
    );
    cache.keep_since_with_budget(since, 64, 32);

    // 2. Ghost-promoted protected direct wrapper holding a probationary child (`Rc<Shared>` shared
    //    without retaining `BuiltRc`): eviction must never drop the child before the wrapper, and
    //    once over budget must evict the wrapper first so `Rc<Shared>` drops to strong_count == 0.
    let mut cache = MemoCache::default();
    // Seed `"wrap"` into the ghost ring via a prior capacity eviction.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("wrap", 0u32, || text("w".repeat(1024))));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 64, 1);
    for id in ["evict-a", "evict-b"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, || text("e".repeat(1024))));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 64, 1);
    }
    assert!(!cache.entries.contains_key("wrap"));
    assert!(cache.ghost.contains(hash_of(&EntryKey::Named(Rc::from("wrap")))));

    // Rebuild `"wrap"` as a direct wrapper around a brand-new probationary `"inner"` child:
    // `"wrap"` promotes via ghost ring (`promoted = true`) while `"wrap/inner"` stays probationary.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("wrap", 0u32, || memo("inner", 0u32, || text("z".repeat(4096)))));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 64, 64 * 1024);
    assert!(cache.entries["wrap"].promoted, "ghost-promoted direct wrapper is protected");
    assert!(!cache.entries["wrap/inner"].promoted, "unseen direct-wrapped child is probationary");
    let shared_weak = Rc::downgrade(&cache.entries["wrap/inner"].built.children);
    assert_eq!(Rc::strong_count(&cache.entries["wrap/inner"].built.0), 1);
    assert_eq!(Rc::strong_count(&cache.entries["wrap/inner"].built.children), 2);

    // Unmount into a tight byte cap (2 KiB < 4 KiB child): wrapper must evict first, releasing
    // the child and dropping the shared `Rc<Shared>` to strong_count == 0.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 64, 2048);
    assert!(!cache.entries.contains_key("wrap"), "protected direct wrapper evicted before child");
    assert!(!cache.entries.contains_key("wrap/inner"), "direct-wrapped child evicted with wrapper");
    assert!(
        shared_weak.upgrade().is_none(),
        "direct-wrapped Rc<Shared> must actually drop to strong_count == 0",
    );
    assert!(cache.cold_bytes() <= 2048);
    assert_cold_gauge_exact(&cache);

    // 3. Externally embedded placeholders: 3 probationary depth-0 leaves built outside a
    //    protected parent's closure (`parent.nested` is empty!) are skipped while pinned, then
    //    revisited and reclaimed in the convergence loop once the protected parent evicts.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    let l0 = memo("ext-0", 0u32, || text("a".repeat(2048)));
    let l1 = memo("ext-1", 0u32, || text("b".repeat(2048)));
    let l2 = memo("ext-2", 0u32, || text("c".repeat(2048)));
    drop(memo("holder", 0u32, move || col().children([l0, l1, l2])));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 64, 64 * 1024);
    assert!(cache.entries["holder"].cold.nested.is_empty(), "externally embedded leaves are not in holder.nested");

    // Promote only `"holder"` in commit 2 (leaves remain probationary because they weren't re-hit).
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("holder", 0u32, || unreachable!("holder hits cache")));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 64, 64 * 1024);
    assert!(cache.entries["holder"].promoted);
    assert!(!cache.entries["ext-0"].promoted);
    assert!(!cache.entries["ext-1"].promoted);
    assert!(!cache.entries["ext-2"].promoted);
    let weaks = [
        Rc::downgrade(&cache.entries["ext-0"].built.0),
        Rc::downgrade(&cache.entries["ext-1"].built.0),
        Rc::downgrade(&cache.entries["ext-2"].built.0),
    ];

    // Unmount into a 1 KiB budget: pass 1 skips pinned ext-0..2, evicts holder (dropping their
    // strong_count 2 -> 1), and pass 2 revisits and reclaims ext-0..2 down to <= 1 KiB.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live-small", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 64, 64, 1024);
    assert!(!cache.entries.contains_key("holder"));
    for (i, w) in weaks.iter().enumerate() {
        assert!(!cache.entries.contains_key(format!("ext-{i}").as_str()), "ext-{i} reclaimed on revisit");
        assert!(w.upgrade().is_none(), "ext-{i} Built actually dropped to strong_count == 0");
    }
    assert!(
        cache.cold_bytes() <= 1024,
        "convergence loop must finish within budget (got {} B)",
        cache.cold_bytes(),
    );
    assert_cold_gauge_exact(&cache);
}

#[test]
fn virtual_row_cold_entries_use_isolated_budget_drop_on_removal_and_protect_tabs() {
    use super::{VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES};

    let mut cache = MemoCache::default();

    // 1. Seed 4 view-level tab memos (`virtual_row == 0`) across 2 commits so they promote,
    //    then unmount them so they sit warm in the tab/view SLRU pool.
    for _ in 0..2 {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        for t in 0..4u32 {
            drop(memo(format!("tab-{t}"), 0u32, || text(format!("Tab {t} payload"))));
        }
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);
    }

    // 2. Churn `VIRTUAL_ROW_COLD_MAX_ENTRIES + 128` offscreen virtual-row memos (`virtual_row != 0`)
    //    across commits: cold virtual-row count and bytes must stay within the compact isolated
    //    budget, never evict the 4 cold tabs, and never pollute `GhostRing`.
    let total_vrows = VIRTUAL_ROW_COLD_MAX_ENTRIES + 128;
    for chunk_start in (0..total_vrows).step_by(32) {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo("active-shell", 0u32, el));
        for i in chunk_start..(chunk_start + 32).min(total_vrows) {
            let tag = virtual_row_tag("list", &format!("k-{i}"));
            drop(in_virtual_row(tag, || {
                memo(format!("row-{i}"), 0u32, || text("x".repeat(3072)))
            }));
        }
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);
    }
    // Move the last batch cold too.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("active-shell", 0u32, el));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    assert!(
        cache.cold_virtual_row_len() <= VIRTUAL_ROW_COLD_MAX_ENTRIES,
        "cold virtual-row entries ({}) must stay <= {VIRTUAL_ROW_COLD_MAX_ENTRIES}",
        cache.cold_virtual_row_len(),
    );
    assert!(
        cache.cold_virtual_row_bytes() <= VIRTUAL_ROW_COLD_MAX_BYTES,
        "cold virtual-row bytes ({}) must stay <= {VIRTUAL_ROW_COLD_MAX_BYTES}",
        cache.cold_virtual_row_bytes(),
    );
    assert_eq!(cache.cold_view_len(), 4, "all 4 cold tab memos must survive virtual-row churn");
    for t in 0..4u32 {
        assert!(cache.entries.contains_key(format!("tab-{t}").as_str()), "tab-{t} preserved");
    }
    assert_eq!(cache.ghost.len(), 0, "virtual-row cold evictions must not pollute tab GhostRing");
    assert_cold_gauge_exact(&cache);

    // 3. Explicit virtual-list row drop (`note_dropped_virtual_row`) immediately evicts cold
    //    entries for the dropped row while preserving still-live rows and other scrolled-out rows.
    let tag_drop = virtual_row_tag("list", "deleted-row");
    let tag_keep = virtual_row_tag("list", "scrolled-row");
    let tag_live = virtual_row_tag("list", "live-row");
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("active-shell", 0u32, el));
    for (tag, name) in [(tag_drop, "d"), (tag_keep, "k"), (tag_live, "l")] {
        drop(in_virtual_row(tag, || memo(name, 0u32, || text("row"))));
    }
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    // Next commit: `tag_live` stays mounted, `tag_drop` and `tag_keep` unmount, and the list
    // reports both `tag_drop` and (defensively) `tag_live` as dropped.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("active-shell", 0u32, el));
    drop(in_virtual_row(tag_live, || memo("l", 0u32, || text("row"))));
    cache = g.finish().0;
    cache.note_dropped_virtual_row(tag_drop);
    cache.note_dropped_virtual_row(tag_live);
    cache.keep_since(since, f64::NAN);

    assert!(
        !cache.entries.values().any(|e| e.virtual_row == tag_drop),
        "cold entry whose virtual list dropped it must evict immediately",
    );
    assert!(
        cache.entries.values().any(|e| e.virtual_row == tag_keep && e.cold.cold_since != 0),
        "scrolled-out virtual row not dropped by its list stays warm within budget",
    );
    assert!(
        cache.entries.values().any(|e| e.virtual_row == tag_live && e.cold.cold_since == 0),
        "still-live virtual row must never be dropped even if its tag was noted",
    );
    assert_cold_gauge_exact(&cache);
}

#[test]
fn live_runtime_virtual_rows_evict_dropped_row_memos_on_splice_and_full_rekey() {
    use std::borrow::Cow;
    use std::cell::Cell;

    use crate::{Cx, El, GrowthSpec, Runtime, ScrollSpec, VirtualFill};

    struct ListState {
        keys: Vec<String>,
        k2_builds: Rc<Cell<usize>>,
        k3_builds: Rc<Cell<usize>>,
    }

    fn view(s: &ListState, _: &mut Cx<ListState>) -> El {
        col()
            .key("root")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows(
                                s.keys.len(),
                                24.0,
                                |s: &ListState, i| Cow::Borrowed(s.keys[i].as_str()),
                                |s: &ListState, i| {
                                    let k = &s.keys[i];
                                    let k2_builds = Rc::clone(&s.k2_builds);
                                    let k3_builds = Rc::clone(&s.k3_builds);
                                    memo(format!("row-{k}"), 1u32, || {
                                        if k == "k2" {
                                            k2_builds.set(k2_builds.get() + 1);
                                        } else if k == "k3" {
                                            k3_builds.set(k3_builds.get() + 1);
                                        }
                                        text(k.as_str()).h(24.0)
                                    })
                                },
                            ),
                    ),
            )
    }

    let k2_builds = Rc::new(Cell::new(0usize));
    let k3_builds = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        ListState {
            keys: (0..40).map(|i| format!("k{i}")).collect(),
            k2_builds: Rc::clone(&k2_builds),
            k3_builds: Rc::clone(&k3_builds),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(k2_builds.get(), 1);
    assert_eq!(k3_builds.get(), 1);
    assert!(rt.commit.memo_live_len() > 0);
    assert_eq!(rt.commit.memo_len(), rt.commit.memo_live_len());

    // 1. Bounded splice deletion (1 of 40 keys <= 25%) routes through live TLS MemoCache and
    //    evicts k2 immediately on keep_since instead of retaining it cold.
    rt.update(|s, tx| {
        tx.instant();
        s.keys.remove(2);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_len(),
        rt.commit.memo_live_len(),
        "bounded splice deletion must evict dropped virtual-row memo immediately (zero cold entries)",
    );
    assert_eq!(k3_builds.get(), 1, "surviving mounted row k3 stays cached");

    // Re-inserting k2 must rebuild it (proving its prior memo was actually evicted, not cold-hit).
    rt.update(|s, tx| {
        tx.instant();
        s.keys.insert(2, "k2".to_owned());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(k2_builds.get(), 2, "re-inserted k2 must build fresh after splice eviction");
    assert_eq!(k3_builds.get(), 1, "surviving mounted row k3 still cached");

    // 2. Full rekey (> 25% keys replaced) also routes dropped keys to the live TLS MemoCache and
    //    evicts all dropped mounted rows immediately with zero cold remnants.
    rt.update(|s, tx| {
        tx.instant();
        s.keys = (0..40).map(|i| format!("fresh-{i}")).collect();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_live_len() > 0);
    assert_eq!(
        rt.commit.memo_len(),
        rt.commit.memo_live_len(),
        "full rekey must evict dropped virtual-row memos immediately (zero cold entries)",
    );
}