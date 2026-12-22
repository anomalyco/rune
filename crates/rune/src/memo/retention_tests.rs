use std::borrow::Cow;
use std::cell::Cell;
use std::sync::Arc;

use super::retention::COLD_GRACE_COMMITS;
use super::*;
use crate::{Cx, Env, GrowthSpec, Pixels, Runtime, ScrollSpec, Tracked, col, el, region_with, text};

thread_local! {
    static TAB_A_BUILDS: Cell<usize> = const { Cell::new(0) };
    static TAB_B_BUILDS: Cell<usize> = const { Cell::new(0) };
    static ROW_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn count_real_build(counter: &'static std::thread::LocalKey<Cell<usize>>) {
    if !SCOPES.with_borrow(|s| s.last().is_some_and(|scope| scope.verifying)) {
        counter.set(counter.get() + 1);
    }
}

fn commit<S>(rt: &mut Runtime<S>) {
    rt.invalidate();
    rt.frame(1.0 / 60.0);
}

fn instant_update<S>(rt: &mut Runtime<S>, f: impl FnOnce(&mut S)) {
    rt.update(|s, tx| {
        tx.instant();
        f(s);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn cross_tab_memos_reuse_within_grace_invalidate_on_change_and_flush_on_rest() {
    struct App {
        tab: u8,
        a_ver: u32,
        a_input: u32,
        a_tracked: Tracked<u32>,
        tick: u32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("tab-a").children([
                memo("a-memo", s.a_ver, || {
                    count_real_build(&TAB_A_BUILDS);
                    text(format!("a-ver {}", s.a_ver))
                }),
                region_with("a-region", s.a_input, || {
                    count_real_build(&TAB_A_BUILDS);
                    let v = *s.a_tracked;
                    text(format!("a-reg {} {v}", s.a_input))
                }),
            ])
        } else {
            col().key("tab-b").child(memo("b-memo", 0u32, || {
                count_real_build(&TAB_B_BUILDS);
                text("b")
            }))
        };
        col().size(200.0, 200.0).children([text(format!("t {}", s.tick)).key("tick"), body])
    }

    TAB_A_BUILDS.set(0);
    TAB_B_BUILDS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, a_ver: 1, a_input: 10, a_tracked: Tracked::new(100), tick: 0 },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(TAB_A_BUILDS.get(), 2);

    // Switch A -> B: A's entries move to cold grace window.
    instant_update(&mut rt, |s| s.tab = 1);
    assert_eq!(TAB_B_BUILDS.get(), 1);
    assert_eq!(rt.commit.memo_live_len(), 1);
    assert_eq!(rt.commit.memo_len(), 3, "tab A's 2 memos retained cold beside tab B's live memo");

    // A few commits on B still within grace window.
    for _ in 0..4 {
        instant_update(&mut rt, |s| s.tick += 1);
    }

    // Switch B -> A: zero rebuilds for A!
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 2, "tab A reused from cold grace window without rebuilding");

    // Mutate Tracked dep while on B -> switching back invalidates only a-region.
    instant_update(&mut rt, |s| s.tab = 1);
    instant_update(&mut rt, |s| *s.a_tracked = 101);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 3, "only a-region rebuilt after Tracked change while unmounted");
    let ar = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("a-region")).and_then(|e| e.text);
    assert_eq!(ar.as_deref(), Some("a-reg 10 101"));

    // Mutate region_with input while on B -> invalidates a-region.
    instant_update(&mut rt, |s| s.tab = 1);
    instant_update(&mut rt, |s| s.a_input = 11);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 4, "a-region rebuilt after region_with input change");

    // Mutate memo version while on B -> invalidates a-memo.
    instant_update(&mut rt, |s| s.tab = 1);
    instant_update(&mut rt, |s| s.a_ver = 2);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 5, "a-memo rebuilt after version change");

    // Change env (dark mode) while on B -> invalidates both A memos on return.
    instant_update(&mut rt, |s| s.tab = 1);
    rt.set_system_dark(false);
    rt.frame(1.0 / 60.0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 7, "both tab A memos rebuilt after env change while unmounted");

    // rest() flushes all cold entries immediately while keeping live entries.
    instant_update(&mut rt, |s| s.tab = 1);
    assert_eq!(rt.commit.memo_len(), 3);
    rt.rest();
    assert_eq!(rt.commit.memo_len(), 1, "rest() drops cold tab A memos and keeps live tab B memo");
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 9, "tab A rebuilds after rest() flushed cold cache");
}

#[test]
fn cold_memos_evict_after_grace_window_and_lru_when_over_cap() {
    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };

    // 1. Age eviction: grace = 3 retains across 3 unmounted commits and evicts on the 4th.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("a", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 3, 16);
    assert!(cache.entries.contains_key("a"));

    for unmounted in 1..=3 {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo("live", 0u32, el));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 3, 16);
        assert!(cache.entries.contains_key("a"), "kept on unmounted commit {unmounted}");
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 3, 16);
    assert!(!cache.entries.contains_key("a"), "evicted after grace window expires");

    // 2. Oldest-first LRU eviction when over max_cold cap (= 2).
    let mut cache = MemoCache::default();
    for id in ["old", "mid", "new"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, el));
        cache = g.finish().0;
        cache.keep_since_with_budget(since, 32, 2);
    }
    // Now "new" is live; "mid" and "old" are cold (count = 2). Unmount "new" so 3 are cold -> "old" evicted.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("cur", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 2);
    assert!(!cache.entries.contains_key("old"), "oldest cold entry evicted first");
    assert!(cache.entries.contains_key("mid"), "second-newest cold entry kept");
    assert!(cache.entries.contains_key("new"), "newest cold entry kept");
    assert!(cache.entries.contains_key("cur"), "live entry kept");
}

#[test]
fn pixels_and_secure_memos_evict_immediately_on_unmount_and_evict_prefix_drops_cold() {
    struct App {
        show: bool,
        px: Option<Pixels>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(100.0, 100.0).children(s.show.then(|| {
            let mut kids = vec![
                memo("plain-item", 0u32, || text("ok")),
                memo("secret-item", 0u32, || text("pw").secure()),
            ];
            if let Some(px) = &s.px {
                let px = px.clone();
                kids.push(memo("px-item", 0u32, move || el().size(10.0, 10.0).pixels(&px)));
            }
            col().key("wrap").children(kids)
        }))
    }

    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let weak = Arc::downgrade(&px.source);
    let mut rt = Runtime::new(App { show: true, px: Some(px) }, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.commit.memo_len(), 3);

    instant_update(&mut rt, |s| {
        s.show = false;
        s.px = None;
    });
    // Only plain-item survives in the cold grace window; px-item and secret-item dropped immediately.
    assert_eq!(rt.commit.memo_len(), 1, "pixels and secure memos must never linger cold");
    assert_eq!(rt.commit.memo_live_len(), 0);
    // Commit once more so the ping-pong spare node buffer releases the previous frame's nodes,
    // and clear atlas pages, proving MemoCache is not pinning `px` while `plain-item` stays cold.
    commit(&mut rt);
    rt.images.clear();
    assert_eq!(rt.commit.memo_len(), 1, "plain-item still retained cold");
    assert!(weak.upgrade().is_none(), "unmounted pixels memo released handle immediately");

    // evict_prefix removes cold entries too.
    rt.commit.evict_memo_prefix("plain-", &mut rt.tree, &mut rt.scene);
    assert_eq!(rt.commit.memo_len(), 0, "evict_prefix must also evict cold entries");
}

#[test]
fn partial_scroll_remount_does_not_revive_cold_view_level_memos() {
    struct App {
        tab: u8,
        tick: u32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let _ = s.tick;
        if s.tab == 0 {
            col().key("tab-a").size(300.0, 200.0).child(memo("a-hdr", 0u32, || {
                TAB_A_BUILDS.set(TAB_A_BUILDS.get() + 1);
                text("A header").h(24.0)
            }))
        } else {
            col().key("tab-b").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                    200,
                    30.0,
                    |_: &App, i| Cow::Owned(format!("r{i}")),
                    |_: &App, i| {
                        memo(format!("rb-{i}"), 0u32, || {
                            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                            text(format!("Row {i}")).h(30.0)
                        })
                    },
                ),
            )
        }
    }

    TAB_A_BUILDS.set(0);
    ROW_BUILDS.set(0);
    let mut rt = Runtime::new(App { tab: 0, tick: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(TAB_A_BUILDS.get(), 1);

    // Switch to tab B and drive many partial scroll remount commits.
    instant_update(&mut rt, |s| s.tab = 1);
    for _ in 0..8 {
        rt.wheel(150.0, 100.0, -240.0);
        rt.frame(1.0 / 120.0);
    }
    // Tab A's view-level memo must remain cold (NOT bumped to live by enter_partial).
    rt.rest();
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 2, "cold view-level memo was not revived by tab B partial remount and flushed on rest()");

    // Verify full Runtime grace-window expiry too.
    instant_update(&mut rt, |s| s.tab = 1);
    for _ in 0..=COLD_GRACE_COMMITS {
        rt.state.tick += 1;
        commit(&mut rt);
    }
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(TAB_A_BUILDS.get(), 3, "cold memo evicted after COLD_GRACE_COMMITS commits");
}

#[cfg(feature = "media")] #[test]
fn native_surface_memos_evict_immediately_on_unmount_without_marking_has_pixels() {
    use crate::{NativeSurface, SurfaceFit};

    struct App {
        show: bool,
        surface: NativeSurface,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(120.0, 120.0).children(s.show.then(|| {
            let s1 = s.surface.clone();
            let s2 = s.surface.clone();
            let s3 = s.surface.clone();
            col().key("wrap").children([
                memo("plain-item", 0u32, || text("ok")),
                memo("surf-root", 0u32, move || el().size(16.0, 16.0).native_surface(&s1, SurfaceFit::Fill)),
                memo("surf-outer", 0u32, move || {
                    let inner = s2.clone();
                    col().child(memo("surf-inner", 0u32, move || {
                        el().size(16.0, 16.0).native_surface(&inner, SurfaceFit::Fit)
                    }))
                }),
                memo("surf-wrap-direct", 0u32, move || {
                    let inner = s3.clone();
                    memo("surf-leaf", 0u32, move || {
                        col().child(el().size(16.0, 16.0).native_surface(&inner, SurfaceFit::Fill))
                    })
                }),
            ])
        }))
    }

    let mut rt = Runtime::new(
        App { show: true, surface: NativeSurface::new() },
        view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.commit.memo_len(), 6, "plain + 5 surface-bearing memos live");
    assert!(!rt.commit.memo_has_pixels(), "has_surface must stay separate from has_pixels so drop_images stays image-only");

    instant_update(&mut rt, |s| s.show = false);
    assert_eq!(rt.commit.memo_len(), 1, "every direct, nested, and wrapped NativeSurface memo evicts immediately on unmount");
    assert_eq!(rt.commit.memo_live_len(), 0);
}

#[test]
fn cold_memos_evict_oldest_and_oversized_entries_under_byte_budget() {
    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };
    let big_tree = |n_children: usize, payload_bytes: usize| {
        let s = "x".repeat(payload_bytes);
        col().children((0..n_children).map(|_| text(s.clone())))
    };

    // 1. A single cold entry larger than max_cold_bytes drops immediately on unmount.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("huge", 0u32, || big_tree(4, 2048)));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    assert!(cache.entries.contains_key("huge"), "live entry kept even when larger than cold budget");

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tiny", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    assert!(!cache.entries.contains_key("huge"), "oversized cold entry dropped immediately on unmount");
    assert_eq!(cache.cold_bytes(), 0);

    // 2. Oldest-first LRU eviction under byte cap when entry count is well below COLD_MAX_ENTRIES.
    let mut cache = MemoCache::default();
    let budget = 12 * 1024;
    for id in ["old", "mid", "new"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, || big_tree(2, 2048)));
        cache = g.finish().0;
        cache.keep_since_with_byte_budget(since, 32, 512, budget);
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("cur", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, budget);
    assert!(cache.cold_bytes() <= budget, "cold bytes {} within budget {budget}", cache.cold_bytes());
    assert!(!cache.entries.contains_key("old"), "oldest large cold entry evicted under byte budget");
    assert!(cache.entries.contains_key("new"), "newest cold entry retained within byte budget");
    assert!(cache.entries.contains_key("cur"), "live entry kept");

    // 3. Same-commit tie breaks parent before nested child so evicted children are not pinned by parent.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab", 0u32, || {
        col().children([
            memo("c0", 0u32, || big_tree(1, 2048)),
            memo("c1", 0u32, || big_tree(1, 2048)),
        ])
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 64 * 1024);
    let c0_weak = std::rc::Rc::downgrade(&cache.entries["tab/c0"].built.0);
    let c1_weak = std::rc::Rc::downgrade(&cache.entries["tab/c1"].built.0);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other", 0u32, el));
    cache = g.finish().0;
    // Budget fits at most one ~2.5 KiB child memo, not parent + both children.
    cache.keep_since_with_byte_budget(since, 32, 512, 3500);
    assert!(!cache.entries.contains_key("tab"), "enclosing parent evicted before its children");
    let dropped_count = usize::from(c0_weak.upgrade().is_none()) + usize::from(c1_weak.upgrade().is_none());
    assert!(dropped_count >= 1, "at least one evicted child Built actually dropped without parent pinning it");
    assert!(cache.cold_bytes() <= 3500);

    // 4. Nested oversized child memo evicts its small enclosing cold parent so allocation drops.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("shell", 0u32, || {
        col().child(memo("mid", 0u32, || {
            col().child(memo("big", 0u32, || big_tree(4, 2048)))
        }))
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    let big_weak = std::rc::Rc::downgrade(&cache.entries["shell/mid/big"].built.0);
    let big_shared_weak = std::rc::Rc::downgrade(&cache.entries["shell/mid/big"].built.children);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    assert!(!cache.entries.contains_key("shell/mid/big"), "oversized nested child dropped");
    assert!(!cache.entries.contains_key("shell/mid"), "enclosing mid parent dropped with oversized child");
    assert!(!cache.entries.contains_key("shell"), "enclosing root parent dropped with oversized child");
    assert!(big_weak.upgrade().is_none(), "oversized nested Built actually released");
    assert!(big_shared_weak.upgrade().is_none(), "oversized nested Shared children actually released");

    // 5. Direct-wrapper memo (`memo("outer", || memo("inner", || big))`) also drops on unmount.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("outer", 0u32, || {
        memo("inner", 0u32, || big_tree(4, 2048))
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    let inner_shared_weak = std::rc::Rc::downgrade(&cache.entries["outer/inner"].built.children);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    assert!(!cache.entries.contains_key("outer/inner"), "oversized inner memo dropped");
    assert!(!cache.entries.contains_key("outer"), "direct wrapper dropped so shared Rc releases");
    assert!(inner_shared_weak.upgrade().is_none(), "direct-wrapped Shared allocation actually released");

    // 6. Large TextCold tooltip string capacity counts toward cold byte cap.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tip-heavy", 0u32, || {
        text("hi").text_help(0..2, "t".repeat(8192))
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    let tip_weak = std::rc::Rc::downgrade(&cache.entries["tip-heavy"].built.0);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 512, 4096);
    assert!(!cache.entries.contains_key("tip-heavy"), "memo with oversized TextCold tooltip dropped");
    assert!(tip_weak.upgrade().is_none(), "oversized TextCold memo actually released");
}

#[test]
fn memo_live_and_cold_gauges_track_lifecycle() {
    use super::retention::{MEMO_COLD_GAUGE, MEMO_LIVE_GAUGE};
    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };
    let mut cache = MemoCache::default();
    assert_eq!(cache.gauges.live_bytes(), 0);
    assert_eq!(cache.gauges.cold_bytes(), 0);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab-a", 0u32, || text("hello memo gauge")));
    cache = g.finish().0;
    if procwatch::gauges_enabled() {
        assert!(cache.gauges.live_bytes() > 0);
    }
    assert_eq!(cache.gauges.cold_bytes(), 0);

    cache.keep_since(since, f64::NAN);
    let live_a = cache.gauges.live_bytes();
    if procwatch::gauges_enabled() {
        assert!(live_a > 0);
        assert!(MEMO_LIVE_GAUGE.get() >= live_a as i64);
    }
    assert_eq!(cache.gauges.cold_bytes(), 0);

    // Switch to tab-b: tab-a moves from live to cold, allocating EntryCold for cold grace metadata.
    let entry_cold_alloc = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<EntryCold>();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab-b", 0u32, || text("active tab")));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    if procwatch::gauges_enabled() {
        assert!(cache.gauges.live_bytes() > 0);
        assert_eq!(cache.gauges.cold_bytes(), live_a + entry_cold_alloc);
        assert_eq!(cache.cold_bytes() as usize, cache.gauges.cold_bytes());
        assert!(MEMO_COLD_GAUGE.get() >= (live_a + entry_cold_alloc) as i64);
    }

    // Warm cold-hit revives tab-a immediately (cold -> live) and collapses EntryCold back to
    // Cold::NONE, releasing the extra allocation; a subsequent mid-commit replacement keeps live
    // exact and cold at 0.
    let live_b = cache.gauges.live_bytes();
    let g = enter_cache(cache);
    drop(memo("tab-a", 0u32, || text("hello memo gauge")));
    cache = g.finish().0;
    assert!(cache.entries["tab-a"].cold.is_empty(), "revival must collapse EntryCold back to Cold::NONE");
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.cold_bytes(), 0, "warm hit transfers cold bytes to live immediately");
        assert_eq!(cache.gauges.live_bytes(), live_b + live_a, "revival releases EntryCold allocation from live gauge");
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab-a", 1u32, || text("x".repeat(256))));
    drop(memo("tab-b", 0u32, || text("active tab")));
    cache = g.finish().0;
    let mid_live = cache.gauges.live_bytes();
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.cold_bytes(), 0);
        assert!(mid_live > live_b + live_a);
    }
    cache.keep_since(since, f64::NAN);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_bytes(), mid_live, "incremental insert_entry matches full keep_since sum");
    }

    // Move tab-a cold again and verify rest() flushes cold to 0 while keeping live counted.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab-b", 0u32, || text("active tab")));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    let live_b = cache.gauges.live_bytes();
    cache.rest();
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_bytes(), live_b);
    }
    assert_eq!(cache.gauges.cold_bytes(), 0);

    // clear() zeroes both gauges.
    cache.clear();
    assert_eq!(cache.gauges.live_bytes(), 0);
    assert_eq!(cache.gauges.cold_bytes(), 0);
}

#[test]
fn entry_cold_bytes_accounts_for_handlers_text_rare_virtual_rows_and_reads() {
    use super::built::CLOSURE_BOX_BYTES;
    use super::retention::{COLD_GRACE_COMMITS, COLD_MAX_BYTES, COLD_MAX_ENTRIES};

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!((COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES), (128, 8192, 16 << 20));
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!((COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES), (16, 256, 2 << 20));

    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };
    let measure_cold = |build: fn() -> El| -> u64 {
        let mut cache = MemoCache::default();
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo("probe", 0u32, build));
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);

        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo("other", 0u32, el));
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);
        cache.cold_bytes()
    };

    let plain_el = measure_cold(el);
    let with_handlers = measure_cold(|| {
        el().on_press(|_: &mut ()| {})
            .on_double_press(|_: &mut ()| {})
            .on_hover(|_: &mut ()| {})
    });
    // In debug builds `on_hover` records its call site in `HandlersRare::sites`; in release
    // builds only `HandlersMid` is allocated for `on_double_press`.
    #[cfg(debug_assertions)]
    let rare_bytes = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<crate::el::HandlersRare>();
    #[cfg(not(debug_assertions))]
    let rare_bytes = 0usize;
    let expected_handlers = (std::mem::size_of::<crate::el::Handlers>()
        + 2 * std::mem::size_of::<usize>()
        + std::mem::size_of::<crate::el::HandlersMid>()
        + rare_bytes
        + 3 * CLOSURE_BOX_BYTES) as u64;
    assert_eq!(
        with_handlers - plain_el,
        expected_handlers,
        "Handlers + HandlersMid + 3 closure boxes must be accounted exactly",
    );

    let plain_text = measure_cold(|| text("hello world"));
    let inline_text = measure_cold(|| text("hello world").uncopied(0..1));
    let min_inline_delta = (std::mem::size_of::<crate::el::TextCold>()
        + std::mem::size_of::<crate::el::TextRare>()) as u64;
    let max_inline_delta = min_inline_delta + std::mem::size_of::<crate::el::TextExtra>() as u64;
    assert!(
        inline_text - plain_text >= min_inline_delta && inline_text - plain_text < max_inline_delta,
        "uncopied inline text must stay in TextRare without allocating TextExtra ({min_inline_delta} <= {} < {max_inline_delta})",
        inline_text - plain_text,
    );
    let rich_text = measure_cold(|| {
        let mut t = text("hello world");
        for _ in 0..32u32 {
            t = t.text_highlight(crate::TextHighlight::new(0..5, crate::Color::WHITE));
            t = t.line_fill(crate::LineFill::new(0, 5).bg(crate::Color::WHITE));
        }
        t
    });
    let min_rich_delta = (std::mem::size_of::<crate::el::TextCold>()
        + std::mem::size_of::<crate::el::TextRare>()
        + 2 * std::mem::size_of::<usize>()
        + std::mem::size_of::<crate::el::TextExtra>()
        + 32 * (std::mem::size_of::<crate::text::TextHighlight>() + std::mem::size_of::<crate::LineFill>())) as u64;
    assert!(
        rich_text - plain_text >= min_rich_delta,
        "TextRare + TextExtra highlights + line_fills vec capacity must count ({} >= {min_rich_delta})",
        rich_text - plain_text,
    );

    let hot_visual = measure_cold(|| {
        el().hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
            .offset(1.0, 2.0)
    });
    let min_hot_vis_delta = (std::mem::size_of::<crate::el::visuals::slot::VisualExtra>()
        + std::mem::size_of::<crate::el::VisualCold>()
        + 2 * std::mem::size_of::<usize>()
        + std::mem::size_of::<crate::el::VisualRare>()) as u64;
    assert_eq!(
        hot_visual - plain_el,
        min_hot_vis_delta,
        "hover_motion + offset must stay in VisualRare without allocating VisualRareExtra",
    );
    let extra_visual = measure_cold(|| {
        el().hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
            .outline(1.0, 2.0, crate::Color::WHITE)
    });
    let expected_extra_vis_delta = min_hot_vis_delta
        + (2 * std::mem::size_of::<usize>()
            + std::mem::size_of::<crate::el::VisualRareExtra>()) as u64;
    assert_eq!(
        extra_visual - plain_el,
        expected_extra_vis_delta,
        "outline must account for VisualRare + VisualRareExtra",
    );

    let with_virtual_rows = measure_cold(|| {
        col().virtual_rows(
            10,
            24.0,
            |_: &(), i| Cow::Owned(format!("r{i}")),
            |_: &(), _| el(),
        )
    });
    let expected_virtual_rows = (std::mem::size_of::<crate::el::ElColdSlotInner>()
        + 2 * std::mem::size_of::<usize>()
        + std::mem::size_of::<crate::el::ElRare>()
        + std::mem::size_of::<crate::el::virtual_rows::RowSource>()
        + 2 * CLOSURE_BOX_BYTES
        + 2 * std::mem::size_of::<usize>()
        + std::mem::size_of::<super::Reads>()
        + std::mem::size_of::<super::deferred::Deferred>()) as u64;
    assert_eq!(
        with_virtual_rows - plain_el,
        expected_virtual_rows,
        "ElCold + RowSource + 2 virtual_rows closures + Deferred read slot must be accounted exactly",
    );

    let with_reads = measure_cold(|| {
        for i in 0..16 {
            let _ = super::layout(&format!("tracked-layout-anchor-key-{i:02}"));
        }
        el()
    });
    let min_reads_delta = (16 * (std::mem::size_of::<super::reads::Read>() + "tracked-layout-anchor-key-00".len())) as u64;
    assert!(
        with_reads - plain_el >= min_reads_delta,
        "Entry::reads Cx vec + key strings must count ({} >= {min_reads_delta})",
        with_reads - plain_el,
    );

    // Nested memo placeholders share their child's root `TextSpec`/`Handlers` by Rc identity and
    // must not double-count them in the parent memo's `own_bytes`, while parent-owned overrides do.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("parent", 0u32, || {
        col().child(memo("child", 0u32, || {
            text("x".repeat(4096)).on_press(|_: &mut ()| {})
        }))
    }));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    let parent_shared = cache.entries["parent"].built.own_bytes;
    let child_own = cache.entries["parent/child"].built.own_bytes;
    assert!(child_own >= 4096, "child memo counts its own 4 KiB text + handler: {child_own}");
    assert!(
        parent_shared < 2048,
        "parent memo must not double-count shared child TextSpec/Handlers: {parent_shared}",
    );

    // Direct wrapper (`memo("wrap", || memo("inner", || ...))`) also avoids double-counting,
    // and overriding handlers on the wrapper charges the wrapper's own `Handlers` copy.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("wrap", 0u32, || {
        memo("inner", 0u32, || text("y".repeat(4096)).on_press(|_: &mut ()| {}))
    }));
    drop(memo("wrap-override", 0u32, || {
        memo("inner2", 0u32, || text("z".repeat(4096))).on_press(|_: &mut ()| {})
    }));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    let wrap_own = cache.entries["wrap"].built.own_bytes;
    let wrap_override_own = cache.entries["wrap-override"].built.own_bytes;
    assert!(wrap_own < 1024, "direct wrapper must not double-count inner TextSpec/Handlers: {wrap_own}");
    assert_eq!(
        wrap_override_own - wrap_own,
        std::mem::size_of::<crate::el::Handlers>() + CLOSURE_BOX_BYTES,
        "wrapper-owned handler override must be charged once on the wrapper",
    );
}

#[test]
fn default_cold_max_bytes_enforces_target_ceiling() {
    use super::retention::COLD_MAX_BYTES;

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(COLD_MAX_BYTES, 16 << 20);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(COLD_MAX_BYTES, 2 << 20);

    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };

    // Four chunks of 30% of COLD_MAX_BYTES (~120% total) exceed the default cap while three (~90%)
    // fit: oldest evicts so cold bytes stay <= COLD_MAX_BYTES.
    let chunk = (COLD_MAX_BYTES as usize) * 3 / 10;
    let mut cache = MemoCache::default();
    for id in ["c0", "c1", "c2", "c3"] {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        drop(memo(id, 0u32, || text("x".repeat(chunk))));
        cache = g.finish().0;
        cache.keep_since(since, f64::NAN);
    }
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    assert!(
        cache.cold_bytes() <= COLD_MAX_BYTES,
        "default cold cap must hold cold bytes ({}) <= COLD_MAX_BYTES ({COLD_MAX_BYTES})",
        cache.cold_bytes(),
    );
    assert!(!cache.entries.contains_key("c0"), "oldest cold memo evicted past COLD_MAX_BYTES");
    assert!(cache.entries.contains_key("c1"), "three newest cold memos (~90% of cap) fit");
    assert!(cache.entries.contains_key("c2"));
    assert!(cache.entries.contains_key("c3"));
    assert!(cache.entries.contains_key("live"));

    // A single entry exceeding COLD_MAX_BYTES stays live while mounted and drops immediately on unmount.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("oversized", 0u32, || text("y".repeat(COLD_MAX_BYTES as usize))));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    assert!(cache.entries.contains_key("oversized"), "live entry over COLD_MAX_BYTES stays cached");

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    assert!(
        !cache.entries.contains_key("oversized"),
        "cold entry over COLD_MAX_BYTES drops immediately on unmount",
    );
    assert!(cache.cold_bytes() <= COLD_MAX_BYTES);
}



#[test]
fn sealed_memo_reads_and_nested_have_zero_slack_and_tight_map_shrink() {
    let enter_cache = |cache: MemoCache| {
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
            false, false,
            None,
            LayoutRects::default(),
        )
    };

    let tracked: Vec<Tracked<u32>> = (0..5u32).map(Tracked::new).collect();
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(region("parent", || {
        // Read each tracked cell multiple times so dedup + shrink_to_fit drops all slack.
        let mut sum = 0u32;
        for _ in 0..3 {
            for t in &tracked {
                sum = sum.wrapping_add(**t);
            }
        }
        // Record 5 Cx layout reads (past power-of-two Vec cap 4 -> 8) and 5 nested memos.
        for i in 0..5 {
            let _ = super::layout(&format!("box-key-{i}"));
        }
        let mut c = col();
        for i in 0..5 {
            c = c.child(memo(format!("child-{i}"), sum, el));
        }
        c
    }));
    let (recorded_val, mut recorded_reads) = super::reads::recording(|| {
        let mut acc = 0u32;
        for _ in 0..3 {
            for t in &tracked {
                acc = acc.wrapping_add(**t);
            }
        }
        for i in 0..5 {
            let _ = super::layout(&format!("rec-key-{i}"));
        }
        acc
    });
    assert_eq!(recorded_val, 30);
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    // Hot builds defer `shrink_to_fit` until cold parking, `trim_unused`, or `rest`.
    cache.trim_unused(f64::NAN);

    let entry = &cache.entries["parent"];
    assert_eq!(entry.reads.states.len(), 5);
    assert_eq!(entry.reads.states.capacity(), entry.reads.states.len(), "trimmed states must have zero slack");
    assert_eq!(entry.reads.deps.capacity(), entry.reads.deps.len(), "trimmed deps must have zero slack");
    assert_eq!(entry.reads.cx.len(), 5);
    assert_eq!(entry.reads.cx.capacity(), entry.reads.cx.len(), "trimmed cx must have zero slack");
    assert_eq!(entry.reads.deferred.capacity(), entry.reads.deferred.len(), "trimmed deferred must have zero slack");
    assert_eq!(entry.cold.nested.len(), 5);
    assert_eq!(entry.cold.nested.capacity(), entry.cold.nested.len(), "trimmed EntryCold::nested must have zero slack");

    recorded_reads.shrink_to_fit();
    assert_eq!(recorded_reads.states.len(), 5);
    assert_eq!(recorded_reads.states.capacity(), recorded_reads.states.len(), "shrunk states must have zero slack");
    assert_eq!(recorded_reads.deps.capacity(), recorded_reads.deps.len(), "shrunk deps must have zero slack");
    assert_eq!(recorded_reads.cx.len(), 5);
    assert_eq!(recorded_reads.cx.capacity(), recorded_reads.cx.len(), "shrunk cx must have zero slack");
    assert_eq!(recorded_reads.deferred.capacity(), recorded_reads.deferred.len(), "shrunk deferred must have zero slack");

    // Populate 260 live memos (512-bucket table, capacity 448), then drop to 150 and rest():
    // old 2x target (300) stayed at 512 buckets (448), whereas 1.25x (187) shrinks to 256 buckets (<= 224).
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for i in 0..260u32 {
        drop(memo(format!("m-{i}"), 0u32, el));
    }
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    let peak_cap = cache.entries.capacity();
    assert!(peak_cap >= 260);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    for i in 0..150u32 {
        drop(memo(format!("m-{i}"), 0u32, el));
    }
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    cache.rest();
    assert_eq!(cache.entries.len(), 150);
    assert!(
        cache.entries.capacity() <= 224 && cache.entries.capacity() < peak_cap,
        "1.25x shrink_sparse hysteresis must shrink 512 -> 256 buckets: {} (peak {peak_cap})",
        cache.entries.capacity()
    );

    // At hashbrown boundary len = 113, repeated rest() stays idempotent.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for i in 0..113u32 {
        drop(memo(format!("m-{i}"), 0u32, el));
    }
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);
    cache.rest();
    let cap_once = cache.entries.capacity();
    cache.rest();
    assert_eq!(cache.entries.len(), 113);
    assert_eq!(cache.entries.capacity(), cap_once, "repeated rest() at len=113 must be idempotent");
}
