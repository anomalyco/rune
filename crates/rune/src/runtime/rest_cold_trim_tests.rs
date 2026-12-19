//! Tests for [`Tx::request_cold_trim`] and post-frame [`RuntimeCore::trim_after_view_close`].

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::{Cx, El, Env, Runtime, TextStyle, Tx, col, el, memo, text};

#[derive(Default)]
struct CompanionProbe {
    trim_count: usize,
    rest_count: usize,
}

fn probe_rest(slot: &mut CompanionProbe, _: u64) {
    slot.rest_count += 1;
}

fn probe_trim(slot: &mut CompanionProbe, _: u64) {
    slot.trim_count += 1;
}

struct ColdTrimState {
    heavy_open: bool,
    probe: Rc<RefCell<Option<Weak<RefCell<CompanionProbe>>>>>,
}

fn cold_trim_view(s: &ColdTrimState, _: &mut Cx<ColdTrimState>) -> El {
    let slot = crate::runtime_slot_with_trim(
        CompanionProbe::default,
        Some(probe_rest),
        Some(probe_trim),
    );
    *s.probe.borrow_mut() = Some(Rc::downgrade(&slot));

    let mounted = memo("hdr", 1u32, || {
        el().key("hdr")
            .h(24.0)
            .child(text("Mounted workspace header").key("hdr_text"))
    });
    let close_btn = el()
        .key("close_btn")
        .size(80.0, 28.0)
        .on_press(|s: &mut ColdTrimState, tx: &mut Tx| {
            s.heavy_open = false;
            tx.instant();
            tx.request_cold_trim();
        });

    let mut root = col()
        .key("root")
        .size(800.0, 600.0)
        .child(mounted)
        .child(close_btn);
    if s.heavy_open {
        root = root.child(col().key("heavy_view").children((0..240).map(|i| {
            memo(format!("hr{i}"), i, move || {
                el().key(format!("hr{i}"))
                    .h(20.0)
                    .child(text(format!("Code review line {i:04}: fn handle_request() -> Result<(), Error>")))
            })
        })));
    }
    root
}

#[test]
fn tx_request_cold_trim_reclaims_sub_4mib_stale_layouts_and_cold_memos_without_disturbing_mounted() {
    let probe_holder: Rc<RefCell<Option<Weak<RefCell<CompanionProbe>>>>> =
        Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        ColdTrimState {
            heavy_open: true,
            probe: Rc::clone(&probe_holder),
        },
        cold_trim_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().commit.memo_len() >= 241);

    // Seed additional shaped layouts on the heavy-view commit up to ~1.7 MiB on desktop
    // (strictly below the 2 MiB STALE_BYTES ceiling including map_bytes so normal active trims retain them).
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let target_bytes: u64 = 1_700_000;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let target_bytes: u64 = 160 << 10;
    let initial_bytes = rt.core().text.cached_layout_bytes();
    let seeded_bytes = {
        let text_sys = &mut rt.core_mut().text;
        let style = TextStyle::new(14.0, 400.0);
        let body = "let value = compute_diff_hunk(line_index, &source_buffer, &target_buffer); ";
        let mut i = 0usize;
        while text_sys.cached_layout_bytes() < target_bytes {
            let s = format!("heavy_code_{i:04}: {body}{body}{body}{body}");
            drop(text_sys.layout_rich(&s, &[], style, 1.0, Some(640.0)));
            i += 1;
        }
        let seeded = text_sys.cached_layout_bytes().saturating_sub(initial_bytes);
        text_sys.end_commit();
        seeded
    };

    // Close the heavy view via a normal handler calling `Tx::request_cold_trim()` and commit the
    // compact mounted view in a single commit (`rt.click` runs an extra `settle_and_frame` commit
    // first, which would promote `hr0..hr239` and age out `gen 1` `seeded` layouts early).
    let (cx, cy) = rt.find("close_btn").expect("close_btn mounted");
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.heavy_open);
    assert!(rt.core().tree.nodes.len() < 16, "heavy view unmounted cleanly");

    // `hr0..hr239` (shaped 2 commits earlier at gen 0) age out on the close commit under
    // `PROB_MAX_AGE_COMMITS = 1`, while the 1-commit-old seeded layouts (`gen 1`) stay cached
    // until cold trim.
    let stale_before = rt.core().text.cached_layout_bytes();
    assert!(
        stale_before >= seeded_bytes && stale_before < initial_bytes + seeded_bytes,
        "close commit evicts 2-commit-old unmounted layouts while keeping 1-commit-old seeded layouts (stale_before={stale_before}, seeded={seeded_bytes}, initial={initial_bytes})",
    );
    let memo_before = rt.core().commit.memo_len();
    assert!(
        memo_before >= 100,
        "closed view memos remain in cold grace before cold trim ({memo_before})",
    );

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        assert!(
            stale_before <= (2 << 20),
            "test fixture stays below 2 MiB STALE_BYTES ({stale_before})",
        );
        // Confirm periodic active trim_unused does NOT evict these sub-2 MiB layouts or cold memos.
        rt.core_mut().trim_unused();
        assert_eq!(rt.core().text.cached_layout_bytes(), stale_before);
        assert_eq!(rt.core().commit.memo_len(), memo_before);
    }

    let companion = probe_holder
        .borrow()
        .as_ref()
        .and_then(Weak::upgrade)
        .expect("companion slot initialized");
    let trims_before = companion.borrow().trim_count;
    let commits_before = rt.stats.commits;

    // Post-frame host hook consumes the `Tx::request_cold_trim()` latch once.
    assert!(
        rt.core_mut().apply_pending_cold_trim(),
        "Tx::request_cold_trim must latch pending cold trim",
    );
    assert!(
        !rt.core_mut().apply_pending_cold_trim(),
        "cold trim flag must clear once applied",
    );

    let stale_after = rt.core().text.cached_layout_bytes();
    assert!(
        stale_after <= (512 << 10) + (64 << 10),
        "cold trim must reclaim ~3.85 MiB stale layouts down to <= 512 KiB floor (before={stale_before}, after={stale_after})",
    );
    assert_eq!(
        rt.core().commit.memo_len(),
        1,
        "cold trim must flush all cold memos while preserving the live mounted header memo",
    );
    assert_eq!(
        companion.borrow().trim_count,
        trims_before + 1,
        "cold trim must invoke registered companion trim_unused hooks",
    );
    assert_eq!(
        companion.borrow().rest_count,
        0,
        "cold trim must not fire full idle rest hooks",
    );
    assert!(!rt.core().commit.dirty, "cold trim must not mark the view dirty");
    assert_eq!(rt.stats.commits, commits_before, "cold trim must not trigger a commit");

    // Mounted view stays intact with zero rebuild on the following frame.
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.stats.commits, commits_before,
        "mounted view must remain valid without rebuilding after cold trim",
    );
    assert_eq!(rt.core().commit.memo_len(), 1);
}

#[test]
fn idle_rest_defers_eager_scroll_overscan_text_layouts_and_rematerializes_on_scroll() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::ScrollSpec;

    struct ListState {
        clicked: Option<usize>,
    }

    fn list_view(_: &ListState, _: &mut Cx<ListState>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..80).map(|i| {
                el().key(format!("row-{i}"))
                    .h(40.0)
                    .w_full()
                    .on_press(move |s: &mut ListState, _: &mut Tx| s.clicked = Some(i))
                    .child(text(format!("Eager scroll row {i:02} body text")).key(format!("t-{i}")))
            }))
    }

    let mut rt = Runtime::new(ListState { clicked: None }, list_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().commit.eager_scroll_cull.is_empty());

    let t6_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.named("t-6"))
        .expect("row 6 text node");
    assert!(
        !rt.core().tree.nodes[t6_idx].deferred_offscreen()
            && rt.core().tree.nodes[t6_idx].text_layout().is_some(),
        "row 6 starts materialized inside initial 1x overscan (y = 240..280)",
    );

    let cached_before = rt.core().text.cached_layout_count();
    let held_before = rt.core().tree.nodes.iter().filter(|n| n.text_layout().is_some()).count();
    assert!(held_before >= 8, "initial frame materializes visible + overscan rows: {held_before}");

    rt.rest();
    assert!(!rt.stale(), "idle rest must not mark the runtime stale");
    assert!(
        rt.core().tree.nodes[t6_idx].deferred_offscreen()
            && rt.core().tree.nodes[t6_idx].text_layout().is_none(),
        "idle rest must defer offscreen overscan row 6 and drop its TextLayout",
    );
    let held_after = rt.core().tree.nodes.iter().filter(|n| n.text_layout().is_some()).count();
    assert!(
        held_after < held_before,
        "idle rest must drop unseen overscan TextLayouts (before={held_before}, after={held_after})",
    );
    assert!(
        rt.core().text.cached_layout_count() < cached_before,
        "idle rest must evict dropped overscan layouts from TextSystem cache (before={cached_before}, after={})",
        rt.core().text.cached_layout_count(),
    );

    // Scroll > 100 pt down so deferred row 6 (y = 240..280) enters the 200 pt viewport squarely.
    let vp_id = rt.core().commit.eager_scroll_cull.viewports()[0].vp_id;
    for _ in 0..32 {
        rt.wheel(160.0, 100.0, -5.0);
        rt.frame(1.0 / 60.0);
        if rt.core().scroll.scrolls.get(&vp_id).map_or(0.0, |st| st.offset as f32) >= 110.0 {
            break;
        }
    }
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let scroll_y = rt.core().scroll.scrolls.get(&vp_id).map_or(0.0, |st| st.offset as f32);
    assert!(
        (100.0..240.0).contains(&scroll_y),
        "expected scroll_y inside 100..240 so row 6 is visible, got {scroll_y}",
    );

    let t6_now = rt.core().tree.nodes.iter().position(|n| n.named("t-6")).expect("row 6 text node");
    assert!(
        rt.core().paint.seen().get(t6_now).copied().unwrap_or(false),
        "scrolled row 6 must be visible in paint.seen()",
    );
    assert!(
        !rt.core().tree.nodes[t6_now].deferred_offscreen()
            && rt.core().tree.nodes[t6_now].text_layout().is_some(),
        "scrolled row 6 must re-materialize and shape before paint",
    );
    let (row6_top, row6_bot) = (240.0 - scroll_y, 280.0 - scroll_y);
    let painted_row6_glyphs = rt.instances.iter().any(|inst| {
        inst.kind() == Some(crate::render::Kind::Glyph)
            && inst.rect[1] < row6_bot
            && inst.rect[1] + inst.rect[3] > row6_top
    });
    assert!(painted_row6_glyphs, "re-materialized row 6 must paint glyph quads inside {row6_top}..{row6_bot}");

    // Clicking the re-materialized row confirms hit-testing works immediately.
    rt.click("row-6");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked, Some(6), "re-materialized row 6 must be hittable");
}

#[test]
fn hash_usable_cap_is_idempotent_across_shrink_to_targets() {
    use std::collections::{HashMap, HashSet};

    fn check_map<K: Eq + std::hash::Hash, V>(cap: usize) {
        let mut map: HashMap<K, V> = HashMap::with_capacity(256);
        let bound = super::hash_usable_cap(cap);
        assert!(map.capacity() > bound);
        map.shrink_to(cap);
        assert!(
            map.capacity() <= bound,
            "second guarded shrink_to({cap}) would re-trigger (cap={}, bound={bound})",
            map.capacity()
        );
    }

    fn check_set<K: Eq + std::hash::Hash>(cap: usize) {
        let mut set: HashSet<K> = HashSet::with_capacity(256);
        let bound = super::hash_usable_cap(cap);
        assert!(set.capacity() > bound);
        set.shrink_to(cap);
        assert!(
            set.capacity() <= bound,
            "second guarded HashSet::shrink_to({cap}) would re-trigger (cap={}, bound={bound})",
            set.capacity()
        );
    }

    for cap in [0usize, 1, 2, 3, 4, 7, 8, 14, 15, 16, 20, 28, 32, 56, 64, 112, 128] {
        check_map::<u8, u8>(cap);
        check_map::<u64, u64>(cap);
        check_map::<u64, [u64; 8]>(cap);
        check_set::<u8>(cap);
        check_set::<u64>(cap);
        check_set::<[u64; 8]>(cap);
    }
}
