use std::cell::Cell;
use std::rc::Rc;

use super::pool::{
    self, MAX_CHILDREN_POOL_BYTES, MAX_EXACT_STR_BUF_LEN, MAX_EXACT_STR_POOL_BYTES,
    MAX_HANDLERS_POOL_LEN, MAX_LARGE_CHILDREN_POOL_BYTES, MAX_TEXT_SPEC_POOL_LEN,
};
use super::{
    Cursor, El, ElKey, Handlers, OverlayTarget, TextSpec, TextStr, TxHandler, col, row, text,
};
use crate::cold::{Cold, SharedBox};
use crate::runtime::NodeKey;
use crate::tooling::test_alloc::{ReleaseCheck, allocs, watch_release};
use crate::{Color, Cx, Env, Runtime, memo};

#[test]
fn el_pool_preserves_locked_struct_sizes() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert_eq!(std::mem::size_of::<Option<El>>(), 160, "Option<El> must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
        assert_eq!(std::mem::size_of::<TextSpec>(), 112, "TextSpec must remain 112 bytes");
        assert_eq!(std::mem::size_of::<TextStr>(), 24, "TextStr must remain 24 bytes");
        assert_eq!(std::mem::size_of::<ElKey>(), 24, "ElKey must remain 24 bytes");
        assert_eq!(std::mem::size_of::<NodeKey>(), 16, "NodeKey must remain 16 bytes");
        assert_eq!(std::mem::size_of::<SharedBox<TextSpec>>(), 8);
        assert_eq!(std::mem::size_of::<Option<SharedBox<TextSpec>>>(), 8);
        assert_eq!(std::mem::size_of::<Cold<Handlers>>(), 8);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<TextStr>(), 12, "TextStr must remain 12 bytes on 32-bit");
        assert_eq!(std::mem::size_of::<ElKey>(), 12, "ElKey must remain 12 bytes on 32-bit");
        assert_eq!(std::mem::size_of::<NodeKey>(), 8, "NodeKey must remain 8 bytes on 32-bit");
    }
}

#[test]
fn nested_build_and_flatten_reuses_children_text_specs_and_handlers_and_drains_on_rest() {
    pool::clear_pool();

    // 1. Direct build-and-drop pass over 1,000 nested interactive rows (2,000 text leaves):
    // steady-state iteration performs 0 heap allocations for children, TextSpec, and Handlers.
    let shared_press = TxHandler::any(|_| {});
    let mut batch: Vec<El> = Vec::with_capacity(1000);
    for _ in 0..1000 {
        batch.push(
            row()
                .on_press(shared_press.clone())
                .child(text("alpha"))
                .child(text("beta")),
        );
    }
    batch.clear();
    assert!(pool::children_pool_len() >= 1000);
    assert!(pool::text_spec_pool_len() >= 2000);
    assert!(pool::handlers_pool_len() >= 1000);

    pool::reset_pool_stats();
    let direct_before = allocs();
    for _ in 0..1000 {
        batch.push(
            row()
                .on_press(shared_press.clone())
                .child(text("gamma"))
                .child(text("delta")),
        );
    }
    batch.clear();
    let direct_allocs = allocs() - direct_before;
    let direct_stats = pool::pool_stats();
    assert_eq!(direct_allocs, 0, "warm 1,000-row build+drop must allocate 0 bytes");
    assert_eq!(direct_stats.children_misses, 0);
    assert_eq!(direct_stats.children_hits, 1000);
    assert_eq!(direct_stats.text_spec_misses, 0);
    assert_eq!(direct_stats.text_spec_hits, 2000);
    assert_eq!(direct_stats.handlers_misses, 0);
    assert_eq!(direct_stats.handlers_hits, 1000);

    // 2. End-to-end Runtime commits over 1,000 nested interactive rows (2,000 text leaves):
    // flatten_owned recycles Vec<El>, old_nodes drop recycles SharedBox<TextSpec> & Cold<Handlers>.
    pool::clear_pool();
    struct ListState {
        tick: u32,
        keys: Vec<Rc<str>>,
        on_press: TxHandler,
    }
    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        let label_a = if s.tick % 2 == 0 { "row-a" } else { "row-x" };
        let label_b = if s.tick % 2 == 0 { "row-b" } else { "row-y" };
        col()
            .key("root")
            .size(400.0, 600.0)
            .children(s.keys.iter().map(|k| {
                row()
                    .key(Rc::clone(k))
                    .on_press(s.on_press.clone())
                    .child(text(label_a))
                    .child(text(label_b))
            }))
    }

    let state = ListState {
        tick: 0,
        keys: (0..1000).map(|i| Rc::from(format!("r{i}"))).collect(),
        on_press: TxHandler::any(|_| {}),
    };
    let mut rt = Runtime::new(state, list_view, (400.0, 600.0), Env::new(true, 1.0));

    let cold_before = allocs();
    rt.frame(0.0);
    let cold_allocs = allocs() - cold_before;

    // Commit 1 drops commit 0's `Node`s so commit 0's `SharedBox<TextSpec>` and `Cold<Handlers>`
    // enter `ElPool` alongside recycled `Vec<El>` child buffers.
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(pool::children_pool_len() >= 1000);
    assert!(pool::text_spec_pool_len() >= 2000);
    assert!(pool::handlers_pool_len() >= 1000);

    // Commit 2 (steady state): 0 pool misses and dramatically reduced heap allocations.
    pool::reset_pool_stats();
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    let traffic_before = procwatch::alloc::thread_traffic();
    let steady_before = allocs();
    rt.frame(2.0 / 60.0);
    let steady_allocs = allocs() - steady_before;
    let traffic_after = procwatch::alloc::thread_traffic();

    let stats = pool::pool_stats();
    assert_eq!(stats.children_misses, 0, "steady commit must reuse all Vec<El> child buffers");
    assert!(stats.children_hits >= 1000, "expected >= 1000 Vec<El> hits, got {}", stats.children_hits);
    assert_eq!(stats.text_spec_misses, 0, "steady commit must reuse all SharedBox<TextSpec>s");
    assert!(stats.text_spec_hits >= 2000, "expected >= 2000 TextSpec hits, got {}", stats.text_spec_hits);
    assert_eq!(stats.handlers_misses, 0, "steady commit must reuse all Cold<Handlers>");
    assert!(stats.handlers_hits >= 1000, "expected >= 1000 Handlers hits, got {}", stats.handlers_hits);
    assert!(
        steady_allocs * 5 < cold_allocs,
        "steady commit allocs ({steady_allocs}) must be dramatically below cold commit ({cold_allocs})",
    );
    if let (Some(t0), Some(t1)) = (traffic_before, traffic_after) {
        let delta = t1.delta_since(t0);
        assert!(
            delta.requests < 2000,
            "procwatch thread_traffic steady requests ({}) must reflect pooled reuse",
            delta.requests,
        );
    }

    assert!(pool::pool_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(
            pool::pool_gauge_bytes(),
            pool::pool_bytes(),
            "rune.el.pool gauge lease must match retained pool bytes",
        );
        assert!(pool::pool_gauge_bytes() > 0);
    }

    // Idle `rest()` triggers `register_thread_rest_hook`, draining `ElPool` and its gauge to 0 B.
    rt.rest();
    assert_eq!(pool::children_pool_len(), 0, "rest() must clear pooled child buffers");
    assert_eq!(pool::text_spec_pool_len(), 0, "rest() must clear pooled TextSpecs");
    assert_eq!(pool::handlers_pool_len(), 0, "rest() must clear pooled Handlers");
    assert_eq!(pool::pool_bytes(), 0, "rest() must release all ElPool bytes");
    assert_eq!(pool::pool_gauge_bytes(), 0, "rest() must zero rune.el.pool gauge");
}

#[test]
fn nested_drops_and_closure_captured_elements_never_reenter_or_panic() {
    pool::clear_pool();

    // Deeply nested element tree whose drop clears children recursively outside TLS borrows.
    let mut nested = text("leaf");
    for _ in 0..64 {
        nested = row().child(nested).child(text("sibling"));
    }
    drop(nested);
    assert!(pool::children_pool_len() >= 64);
    assert!(pool::text_spec_pool_len() >= 65);

    // Closure captured inside `Handlers::on_press` owns an `El` with children, text, and its own
    // `Handlers`: dropping the outer `Cold<Handlers>` drops the closure strictly outside TLS.
    pool::clear_pool();
    let captured = row()
        .on_press(TxHandler::any(|_| {}))
        .child(text("captured-child"));
    let outer = row()
        .on_press(TxHandler::any(move |_| {
            let _keep = &captured;
        }))
        .child(text("outer-child"));
    drop(outer);
    assert_eq!(pool::children_pool_len(), 2);
    assert_eq!(pool::text_spec_pool_len(), 2);
    assert_eq!(pool::handlers_pool_len(), 2);

    pool::clear_pool();
}

#[test]
fn shared_text_spec_and_handlers_are_never_mutated_or_recycled_while_shared() {
    pool::clear_pool();

    let accent = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    let original = text("shared-content")
        .color(accent)
        .wrap()
        .on_press(TxHandler::any(|_| {}))
        .cursor(Cursor::Pointer)
        .press_scale(0.95);
    let cloned = original.clone();

    // Test `truncate()` separately since `El::truncate` intentionally clears `wrap`.
    let truncated = text("shared-truncated").truncate();
    let truncated_clone = truncated.clone();

    assert_eq!(original.text.as_ref().unwrap().strong_count(), 2);
    assert_eq!(original.handlers.strong_count(), 2);
    assert_eq!(truncated.text.as_ref().unwrap().strong_count(), 2);

    // Dropping one shared handle must NOT mutate or park either `SharedBox<TextSpec>` or
    // `Cold<Handlers>`.
    drop(original);
    drop(truncated);
    assert_eq!(pool::text_spec_pool_len(), 0, "shared TextSpec must not be recycled");
    assert_eq!(pool::handlers_pool_len(), 0, "shared Handlers must not be recycled");

    let spec = cloned.text.as_deref().unwrap();
    assert_eq!(spec.content, "shared-content");
    assert_eq!(spec.color, accent);
    assert!(spec.wrap);
    assert!(!spec.truncate);
    assert_eq!(cloned.text.as_ref().unwrap().strong_count(), 1);
    assert!(cloned.handlers.on_press.is_some());
    assert_eq!(cloned.handlers.cursor, Some(Cursor::Pointer));
    assert_eq!(cloned.handlers.press_scale, [0.95, 0.95]);
    assert_eq!(cloned.handlers.strong_count(), 1);

    let trunc_spec = truncated_clone.text.as_deref().unwrap();
    assert_eq!(trunc_spec.content, "shared-truncated");
    assert!(trunc_spec.truncate);
    assert!(!trunc_spec.wrap);
    assert_eq!(truncated_clone.text.as_ref().unwrap().strong_count(), 1);

    // Dropping the final unique owners recycles the allocations cleanly.
    drop(cloned);
    drop(truncated_clone);
    assert_eq!(pool::text_spec_pool_len(), 2);
    assert_eq!(pool::handlers_pool_len(), 1);

    // Reusing both recycled TextSpec slots and the recycled Handlers slot must expose pristine
    // default fields with zero leaked state.
    let fresh = text("clean").on_hover(|_: &mut ()| {});
    let fresh2 = text("clean2");
    for (el, expected) in [(&fresh, "clean"), (&fresh2, "clean2")] {
        let fresh_spec = el.text.as_deref().unwrap();
        assert_eq!(fresh_spec.content, expected);
        assert_eq!(fresh_spec.color, Color::WHITE);
        assert!(!fresh_spec.wrap);
        assert!(!fresh_spec.truncate);
        assert!(fresh_spec.exact_lines);
        assert_eq!(fresh_spec.reveal, -1.0);
    }
    assert!(fresh.handlers.on_press.is_none());
    assert!(fresh.handlers.cursor.is_none());
    assert!(!fresh.handlers.has_press_scale());
    assert!(fresh.handlers.on_hover.is_some());
    drop((fresh, fresh2));

    // Generic `SharedBox<T: Clone>` remains backward-compatible and extracts uniquely-owned values
    // via zero-copy `into_inner`.
    let owned_str = String::from("zero-copy-shared-box-payload-exceeding-sso");
    let raw_ptr = owned_str.as_ptr();
    let extracted = SharedBox::new(owned_str).into_inner();
    assert_eq!(extracted.as_ptr(), raw_ptr, "unique SharedBox::into_inner must move without cloning");

    // Shared `MemoCache` subtree keeps its `SharedBox<TextSpec>` and `Cold<Handlers>` intact across
    // repeated commits and idle rest.
    pool::clear_pool();
    fn memo_view(tick: &u32, _: &mut Cx<u32>) -> El {
        col().key("root").size(200.0, 100.0).child(
            memo("cached-row", 0u32, || {
                row()
                    .on_press(TxHandler::any(|_| {}))
                    .cursor(Cursor::Pointer)
                    .child(text("memo-intact").color(Color { r: 0.9, g: 0.1, b: 0.2, a: 1.0 }))
            }),
        ).child(text(format!("tick-{tick}")).key("tick"))
    }
    let mut rt = Runtime::new(0u32, memo_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for t in 1..=3 {
        rt.update(|s, tx| {
            *s = t;
            tx.instant();
        });
        rt.frame(f64::from(t) / 60.0);
    }
    let memo_text = rt
        .tree
        .nodes
        .iter()
        .find_map(|n| n.text().filter(|spec| spec.content == "memo-intact"))
        .expect("memoized TextSpec must stay intact");
    assert_eq!(memo_text.color, Color { r: 0.9, g: 0.1, b: 0.2, a: 1.0 });
    let memo_btn = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("cached-row"))
        .expect("memoized row must stay intact");
    assert!(memo_btn.handlers.on_press.is_some());
    assert_eq!(memo_btn.handlers.cursor, Some(Cursor::Pointer));

    rt.rest();
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn redacted_text_spec_is_never_pooled_and_trim_bounds_pool() {
    pool::clear_pool();

    let secret = text(String::from("super-secret-token-value-exceeding-inline")).secure();
    assert!(secret.text.as_deref().unwrap().redacted);
    drop(secret);
    assert_eq!(pool::text_spec_pool_len(), 0, "redacted TextSpec must never enter ElPool");
    assert_eq!(pool::exact_str_pool_len(), 0, "redacted TextStr must never enter exact_str_bufs");

    // Child buffers up to `256` enter the `<= 256` size-classed bucket (covering `virtual_rows`
    // windows), while buffers exceeding `MAX_LARGE_CHILDREN_POOL_BYTES` (4 MiB) are never parked.
    let window_list = col().children((0..128).map(|_| row()));
    drop(window_list);
    assert_eq!(pool::children_pool_len(), 1, "cap <= 256 child Vec must enter size-classed bucket");
    pool::clear_pool();

    let over_4m_cap = MAX_LARGE_CHILDREN_POOL_BYTES / std::mem::size_of::<El>() + 1;
    let huge_vec: Vec<El> = Vec::with_capacity(over_4m_cap);
    pool::recycle_children(huge_vec);
    assert_eq!(pool::large_children_pool_len(), 0, "child Vec > 4 MiB must never be parked");

    // `trim_pool()` trims excess entries to the warm floor, drains `large_children`, and syncs gauge.
    let mut burst: Vec<El> = (0..200)
        .map(|_| {
            row()
                .on_press(TxHandler::any(|_| {}))
                .child(text("a"))
                .child(text("b"))
        })
        .collect();
    burst.clear();
    assert!(pool::children_pool_len() >= 200);
    assert!(pool::text_spec_pool_len() >= 400);
    assert!(pool::handlers_pool_len() >= 200);
    assert!(pool::pool_bytes() <= MAX_CHILDREN_POOL_BYTES + 1024 * 1024);

    pool::trim_pool();
    assert!(pool::children_pool_len() <= 64);
    assert_eq!(pool::large_children_pool_len(), 0);
    assert!(pool::text_spec_pool_len() <= 64);
    assert!(pool::handlers_pool_len() <= 64);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    pool::clear_pool();
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn exact_str_buf_pool_reuses_buffers_skips_secure_and_drains_on_rest() {
    pool::clear_pool();

    // 1. Non-secure `&str` (`> INLINE_CAP` and `<= 96` B) parks on drop and reuses with 0 allocs.
    let title_a = "Row title exceeding inline cap of 22 bytes";
    let title_b = "Updated title with exact same byte length!";
    assert_eq!(title_a.len(), title_b.len());
    assert!(title_a.len() > 22 && title_a.len() <= MAX_EXACT_STR_BUF_LEN);

    let mut batch: Vec<El> = (0..64).map(|_| text(title_a)).collect();
    batch.clear();
    assert_eq!(pool::exact_str_pool_len(), 64);
    assert_eq!(pool::text_spec_pool_len(), 64);

    pool::reset_pool_stats();
    let before = allocs();
    for _ in 0..64 {
        batch.push(text(title_b));
    }
    for item in &batch {
        assert_eq!(item.text.as_deref().unwrap().content.as_str(), title_b);
    }
    batch.clear();
    let delta = allocs() - before;
    let stats = pool::pool_stats();
    assert_eq!(delta, 0, "warm exact-length &str text build+drop must perform 0 heap allocs");
    assert_eq!(stats.exact_str_hits, 64);
    assert_eq!(stats.exact_str_misses, 0);
    assert_eq!(stats.text_spec_hits, 64);
    assert_eq!(stats.text_spec_misses, 0);

    // 2. Over-allocated `String` (`cap > len`, `<= 96`) reuses pooled buffer AND zeroizes spare cap.
    let mut over_a = String::with_capacity(80);
    over_a.push_str("detail-string-with-spare-cap-for-pool");
    let over_len = over_a.len();
    drop(text(over_a));
    assert!(pool::exact_str_pool_len() >= 65);

    let mut over_b = String::with_capacity(80);
    over_b.push_str("secret-spare-capacity-must-still-wipe");
    assert_eq!(over_b.len(), over_len);
    over_b.push_str("-SENSITIVE-TAIL");
    over_b.truncate(over_len);
    let (ptr, cap) = (over_b.as_ptr(), over_b.capacity());
    pool::reset_pool_stats();
    let (reused_el, check) = watch_release(ptr, cap, || text(over_b));
    assert_eq!(check, ReleaseCheck::Zeroed, "Wiped spare-capacity zeroization must remain intact");
    assert_eq!(
        reused_el.text.as_deref().unwrap().content.as_str(),
        "secret-spare-capacity-must-still-wipe",
    );
    assert_eq!(pool::pool_stats().exact_str_hits, 1);
    drop(reused_el);

    // 3. Strings > 96 bytes and `.secure()` / redacted text are never parked in `exact_str_bufs`.
    pool::clear_pool();
    let too_long = "x".repeat(MAX_EXACT_STR_BUF_LEN + 1);
    drop(text(too_long.as_str()));
    assert_eq!(pool::exact_str_pool_len(), 0, "strings > 96 bytes must not enter exact_str_bufs");

    pool::clear_pool();
    let sec = text("secret-payload-longer-than-twenty-two-bytes").secure();
    let (sec_ptr, sec_len) = {
        let c = &sec.text.as_deref().unwrap().content;
        (c.as_ptr(), c.len())
    };
    let (_, sec_check) = watch_release(sec_ptr, sec_len, || drop(sec));
    assert_eq!(sec_check, ReleaseCheck::Zeroed, "secure TextSpec drop must still zeroize content");
    assert_eq!(pool::exact_str_pool_len(), 0, "secure TextStr must never be pooled");
    assert_eq!(pool::text_spec_pool_len(), 0, "secure TextSpec must never be pooled");

    // 4. End-to-end `Runtime::rest()` drains `exact_str_bufs` and zeroes `rune.el.pool`.
    let mut rt = Runtime::new(
        0u32,
        |tick: &u32, _: &mut Cx<u32>| {
            col()
                .key("root")
                .size(300.0, 200.0)
                .child(text(format!("Dynamic long text row payload tick {tick:04}")))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|t, tx| {
        *t = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(pool::exact_str_pool_len() >= 1);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }
    rt.rest();
    assert_eq!(pool::exact_str_pool_len(), 0, "rest() must drain exact_str_bufs");
    assert_eq!(pool::pool_bytes(), 0, "rest() must release all ElPool bytes");
    assert_eq!(pool::pool_gauge_bytes(), 0, "rest() must zero rune.el.pool gauge");
}

#[test]
fn bucket_256_and_large_children_reuse_buffers_and_drain_on_trim_and_rest() {
    pool::clear_pool();

    // 1. `<= 256` bucket covers `virtual_rows` mounted windows (e.g. 200 children) with 0 allocs.
    let warm_200 = col().children((0..200).map(|_| row()));
    drop(warm_200);
    assert_eq!(pool::children_pool_len(), 1);
    assert_eq!(pool::large_children_pool_len(), 0);

    pool::reset_pool_stats();
    let before = allocs();
    let reuse_200 = col().children((0..200).map(|_| row()));
    drop(reuse_200);
    let delta = allocs() - before;
    let stats = pool::pool_stats();
    assert_eq!(delta, 0, "warm 200-child Vec<El> must reuse <= 256 bucket with 0 allocs");
    assert_eq!(stats.children_hits, 1);
    assert_eq!(stats.children_misses, 0);

    // 2. Two `large_children` slots (`cap > 256`) reuse large lists with 0 allocs.
    pool::clear_pool();
    let list_a = col().children((0..1024).map(|_| row()));
    let list_b = col().children((0..2048).map(|_| row()));
    drop(list_a);
    drop(list_b);
    assert_eq!(pool::large_children_pool_len(), 2);

    pool::reset_pool_stats();
    let before = allocs();
    let list_a2 = col().children((0..1024).map(|_| row()));
    let list_b2 = col().children((0..2048).map(|_| row()));
    drop((list_a2, list_b2));
    let delta = allocs() - before;
    let stats = pool::pool_stats();
    assert_eq!(delta, 0, "warm 2-slot large_children rebuild must perform 0 heap allocs");
    assert_eq!(stats.large_children_hits, 2);
    assert_eq!(stats.large_children_misses, 0);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // 3. `trim_pool()` drains `large_children` immediately.
    pool::trim_pool();
    assert_eq!(pool::large_children_pool_len(), 0, "trim_pool() must drain large_children");
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // 4. End-to-end `Runtime::rest()` drains both `<= 256` and `large_children` to 0 B.
    let mut rt = Runtime::new(
        0u32,
        |tick: &u32, _: &mut Cx<u32>| {
            let n = if tick % 2 == 0 { 600 } else { 601 };
            col()
                .key("root")
                .size(400.0, 400.0)
                .children((0..n).map(|_| row()))
        },
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(pool::large_children_pool_len(), 1);
    rt.rest();
    assert_eq!(pool::children_pool_len(), 0);
    assert_eq!(pool::large_children_pool_len(), 0);
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn children_pool_8mib_active_cap_trims_and_drains_with_exact_gauge() {
    pool::clear_pool();
    assert_eq!(MAX_CHILDREN_POOL_BYTES, 8 << 20);

    // Fill bucket 1 (cap <= 4) past the 8 MiB ceiling and verify excess child Vecs are dropped.
    let one_vec_bytes = 4 * std::mem::size_of::<El>();
    let fit_vecs = MAX_CHILDREN_POOL_BYTES / one_vec_bytes;
    for _ in 0..fit_vecs + 64 {
        pool::recycle_children(Vec::with_capacity(4));
    }
    assert_eq!(
        pool::children_pool_len(),
        fit_vecs,
        "8 MiB active pool must cap retained child Vecs at MAX_CHILDREN_POOL_BYTES"
    );
    let max_meta = fit_vecs.next_power_of_two() * std::mem::size_of::<Vec<El>>();
    assert!(pool::pool_bytes() >= fit_vecs * one_vec_bytes);
    assert!(pool::pool_bytes() <= MAX_CHILDREN_POOL_BYTES + max_meta);
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // Active trim still clamps each bucket to TRIM_KEEP_CHILDREN_PER_BUCKET (64).
    pool::trim_pool();
    assert!(pool::children_pool_len() <= 64);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // Idle rest drains cleanly to 0 B.
    pool::clear_pool();
    assert_eq!(pool::children_pool_len(), 0);
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn right_sized_caps_and_trim_pool_to_live_hint_behave_safely() {
    assert_eq!(MAX_CHILDREN_POOL_BYTES, 8 << 20);
    assert_eq!(MAX_LARGE_CHILDREN_POOL_BYTES, 4 << 20);
    assert_eq!(MAX_TEXT_SPEC_POOL_LEN, 16_384);
    assert_eq!(MAX_EXACT_STR_POOL_BYTES, 3 << 19);
    assert_eq!(MAX_HANDLERS_POOL_LEN, 4_096);

    // 1. Sub-pool caps enforce the right-sized limits.
    pool::clear_pool();
    let fit_large = MAX_LARGE_CHILDREN_POOL_BYTES / std::mem::size_of::<El>();
    pool::recycle_children(Vec::with_capacity(fit_large));
    pool::recycle_children(Vec::with_capacity(1_000));
    assert_eq!(pool::large_children_pool_len(), 1);
    pool::clear_pool();

    let specs: Vec<El> = (0..MAX_TEXT_SPEC_POOL_LEN + 64).map(|_| text("x")).collect();
    drop(specs);
    assert_eq!(pool::text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);
    pool::clear_pool();

    let on_press = TxHandler::any(|_| {});
    let btns: Vec<El> = (0..MAX_HANDLERS_POOL_LEN + 64)
        .map(|_| row().on_press(on_press.clone()))
        .collect();
    drop(btns);
    assert_eq!(pool::handlers_pool_len(), MAX_HANDLERS_POOL_LEN);
    pool::clear_pool();

    let sample = "x".repeat(MAX_EXACT_STR_BUF_LEN);
    let entry_bytes = sample.len() + std::mem::size_of::<Vec<u8>>();
    let fit_strs = MAX_EXACT_STR_POOL_BYTES / entry_bytes;
    let strs: Vec<El> = (0..fit_strs + 64).map(|_| text(sample.as_str())).collect();
    drop(strs);
    assert_eq!(pool::exact_str_pool_len(), fit_strs);
    pool::clear_pool();

    // 2. Below threshold: strict no-op (zero allocs, zero mutations across all sub-pools & scratch).
    drop(col().children((0..6).map(|_| text("s"))));
    pool::recycle_children(Vec::with_capacity(512));
    for _ in 0..100 {
        pool::recycle_children(Vec::with_capacity(4));
    }
    let warm_btns: Vec<El> = (0..100).map(|_| row().on_press(on_press.clone())).collect();
    drop(warm_btns);
    let warm_strs: Vec<El> = (0..100).map(|_| text(sample.as_str())).collect();
    drop(warm_strs);
    assert!(pool::pool_bytes() < (2 << 20));
    assert!(pool::scratch_heap_bytes() > 0);
    let snap = (
        pool::children_pool_len(),
        pool::large_children_pool_len(),
        pool::text_spec_pool_len(),
        pool::handlers_pool_len(),
        pool::exact_str_pool_len(),
        pool::scratch_heap_bytes(),
        pool::pool_bytes(),
        pool::pool_gauge_bytes(),
    );
    let before = allocs();
    pool::trim_pool_to_live_hint(0);
    pool::trim_pool_to_live_hint(usize::MAX);
    assert_eq!(allocs() - before, 0, "below-threshold adaptive trim must allocate 0");
    assert_eq!(
        (
            pool::children_pool_len(),
            pool::large_children_pool_len(),
            pool::text_spec_pool_len(),
            pool::handlers_pool_len(),
            pool::exact_str_pool_len(),
            pool::scratch_heap_bytes(),
            pool::pool_bytes(),
            pool::pool_gauge_bytes(),
        ),
        snap
    );

    // 3. Above threshold: tight boundary check on `4 * live_nodes * size_of::<El>() + 2 MiB`.
    let one_vec_bytes = 4 * std::mem::size_of::<El>();
    let spike_vecs = (3 << 20) / one_vec_bytes;
    for _ in 0..spike_vecs {
        pool::recycle_children(Vec::with_capacity(4));
    }
    let bloated_bytes = pool::pool_bytes();
    assert!(bloated_bytes > (2 << 20));
    let step = 4 * std::mem::size_of::<El>();
    let keep_nodes = (bloated_bytes - (2 << 20)).div_ceil(step);
    assert!(keep_nodes > 0);
    let before = allocs();
    pool::trim_pool_to_live_hint(keep_nodes);
    assert_eq!(allocs() - before, 0, "at-threshold adaptive trim must allocate 0");
    assert_eq!(pool::pool_bytes(), bloated_bytes);

    let trim_nodes = keep_nodes - 1;
    pool::trim_pool_to_live_hint(trim_nodes);
    assert_eq!(pool::children_pool_len(), 65, "bucket 1 trims to 64, bucket 2 keeps its 1 entry");
    assert_eq!(pool::large_children_pool_len(), 0);
    assert_eq!(pool::text_spec_pool_len(), 64);
    assert_eq!(pool::handlers_pool_len(), 64);
    assert_eq!(pool::exact_str_pool_len(), 16);
    assert_eq!(pool::scratch_heap_bytes(), 0);
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // 4. Re-entrant trim invoked from a handler Drop guard during batched El::drop never panics.
    pool::clear_pool();
    for _ in 0..spike_vecs {
        pool::recycle_children(Vec::with_capacity(4));
    }
    let trimmed = Rc::new(Cell::new(false));
    struct TrimOnDrop(Rc<Cell<bool>>);
    impl Drop for TrimOnDrop {
        fn drop(&mut self) {
            pool::trim_pool_to_live_hint(0);
            self.0.set(true);
        }
    }
    let guard = TrimOnDrop(Rc::clone(&trimmed));
    let captured = row().child(text("reentrant-captured"));
    let batch_root = col()
        .children((0..5).map(|_| row()))
        .child(row().on_press(TxHandler::any(move |_| {
            let _keep = (&guard, &captured);
        })));
    drop(batch_root);
    assert!(trimmed.get());
    assert!(pool::children_pool_len() <= 66);
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // 5. RuntimeCore::commit trims on commit 16 (not commits 1..=15) and keeps gauge exact.
    pool::clear_pool();
    let mut rt = Runtime::new(
        0u32,
        |tick: &u32, _: &mut Cx<u32>| {
            col().key("root").size(200.0, 100.0).child(text(format!("t-{tick}")))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, 1);
    for _ in 0..spike_vecs {
        pool::recycle_children(Vec::with_capacity(4));
    }
    for tick in 1..15u32 {
        rt.update(|t, tx| {
            *t = tick;
            tx.instant();
        });
        rt.frame(f64::from(tick) / 60.0);
    }
    assert_eq!(rt.stats.commits, 15);
    assert!(pool::children_pool_len() >= spike_vecs - 1);
    rt.update(|t, tx| {
        *t = 15;
        tx.instant();
    });
    rt.frame(15.0 / 60.0);
    assert_eq!(rt.stats.commits, 16);
    assert!(pool::children_pool_len() <= 65);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }
    rt.rest();
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn batched_recycle_scratch_reuses_with_zero_allocs_and_drains_on_trim_and_rest() {
    pool::clear_pool();
    assert_eq!(pool::scratch_heap_bytes(), 0);

    let title_a = "Batched recycle scratch zero-alloc payload";
    let title_b = "Updated recycle scratch zero-alloc payload";
    assert_eq!(title_a.len(), title_b.len());
    assert!(title_a.len() > 22 && title_a.len() <= MAX_EXACT_STR_BUF_LEN);
    let build = |lbl: &str| {
        col()
            .child(row().child(text(lbl)).child(text("short-a")))
            .child(row().child(text(lbl)).child(text("short-b")))
    };

    // Warm EL_POOL and all four TLS recycle scratch buffers (work, bufs, specs, strs).
    drop(build(title_a));
    assert!(pool::scratch_heap_bytes() > 0, "batched drop must warm TLS scratch");

    // Steady-state multi-child nested drop must allocate 0 heap blocks.
    pool::reset_pool_stats();
    let before = allocs();
    let steady = build(title_b);
    drop(steady);
    let delta = allocs() - before;
    let stats = pool::pool_stats();
    assert_eq!(delta, 0, "steady-state batched multi-child El::drop must perform 0 heap allocs");
    assert_eq!(stats.children_hits, 3);
    assert_eq!(stats.children_misses, 0);
    assert_eq!(stats.text_spec_hits, 4);
    assert_eq!(stats.text_spec_misses, 0);
    assert_eq!(stats.exact_str_hits, 2);
    assert_eq!(stats.exact_str_misses, 0);

    // Re-entrant batched drop inside a child closure falls back cleanly without panicking.
    pool::clear_pool();
    let captured = row()
        .on_press(TxHandler::any(|_| {}))
        .child(text("inner-a"))
        .child(text("inner-b"));
    let outer = col()
        .child(
            row()
                .on_press(TxHandler::any(move |_| {
                    let _keep = &captured;
                }))
                .child(text("outer-a")),
        )
        .child(text("outer-b"));
    drop(outer);
    assert_eq!(pool::children_pool_len(), 3);
    assert_eq!(pool::text_spec_pool_len(), 4);
    assert_eq!(pool::handlers_pool_len(), 2);
    assert!(pool::scratch_heap_bytes() > 0);

    // Warmed rejection path (> 2 large_children slots): repeated drops exceeding the 2-slot cap
    // reuse TLS rejection scratch with 0 heap allocations.
    pool::clear_pool();
    let park_a = col().children((0..512).map(|_| row()));
    let park_b = col().children((0..512).map(|_| row()));
    let extra_warm = col().children((0..512).map(|_| row()));
    let extra_steady = col().children((0..512).map(|_| row()));
    drop(park_a);
    drop(park_b);
    assert_eq!(pool::large_children_pool_len(), 2);
    drop(extra_warm);
    assert_eq!(pool::large_children_pool_len(), 2);
    let before_rej = allocs();
    drop(extra_steady);
    let rej_allocs = allocs() - before_rej;
    assert_eq!(rej_allocs, 0, "warmed rejection path on batched El::drop must perform 0 heap allocs");
    assert_eq!(pool::large_children_pool_len(), 2);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // Transient huge drop shrinks oversized TLS scratch to the bounded ceiling and keeps
    // rune.el.pool gauge accounting exact.
    pool::clear_pool();
    let huge = col().children((0..2_048).map(|_| row().child(text("x"))));
    drop(huge);
    let scratch_after_huge = pool::scratch_heap_bytes();
    assert!(scratch_after_huge > 0);
    assert!(
        scratch_after_huge <= pool::max_retained_scratch_bytes(),
        "retained TLS scratch ({scratch_after_huge} B) must stay capped at <= {} B",
        pool::max_retained_scratch_bytes(),
    );
    assert!(pool::pool_bytes() >= scratch_after_huge);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // trim_pool() shrinks TLS recycle scratch back to 0 capacity and keeps gauge exact.
    pool::trim_pool();
    assert_eq!(pool::scratch_heap_bytes(), 0, "trim_pool() must shrink TLS scratch to 0");
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    // Runtime::rest() runs clear_pool() and drains TLS recycle scratch to 0 capacity.
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| col().key("root").size(200.0, 100.0).child(text("a")).child(text("b")),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    drop(build(title_a));
    assert!(pool::scratch_heap_bytes() > 0);
    rt.rest();
    assert_eq!(pool::scratch_heap_bytes(), 0, "rest() must shrink TLS scratch to 0");
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}

#[test]
fn inherited_secure_child_and_portal_owned_text_are_zeroed_and_unpooled() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("secure-pool-test-popovers");
    let make_secret_child = |s: &str| {
        let child = text(String::from(s));
        let spec = child.text.as_deref().unwrap();
        assert!(!spec.redacted);
        assert!(!spec.content.is_inline() && !spec.content.is_static() && !spec.content.is_shared());
        let (ptr, len) = (spec.content.as_ptr(), spec.content.len());
        (child, ptr, len)
    };

    // Direct child of a `.secure()` container dropped before flattening.
    pool::clear_pool();
    let (child, ptr, len) = make_secret_child("inherited-secret-child-payload-over-inline");
    let tree = col().secure().child(child);
    let (_, check) = watch_release(ptr, len, || drop(tree));
    assert_eq!(check, ReleaseCheck::Zeroed, "inherited-secure owned text must be zeroed on drop");
    assert_eq!(pool::exact_str_pool_len(), 0);
    assert_eq!(pool::text_spec_pool_len(), 0);
    assert_eq!(pool::children_pool_len(), 0);

    // Nested child inside a secure subtree on the `> 4` batched recycle path.
    pool::clear_pool();
    let (child, ptr, len) = make_secret_child("inherited-secret-batched-payload-over-inline");
    let tree = row()
        .children((0..5).map(|_| row()))
        .child(col().secure().child(row().child(child)));
    let (_, check) = watch_release(ptr, len, || drop(tree));
    assert_eq!(check, ReleaseCheck::Zeroed, "batched inherited-secure owned text must be zeroed");
    assert_eq!(pool::exact_str_pool_len(), 0);
    assert_eq!(pool::text_spec_pool_len(), 0);

    // Portal content attached to a childless secure owner (hits the `<= 4` leaf fast path).
    pool::clear_pool();
    let (portal_child, ptr, len) = make_secret_child("inherited-secret-portal-payload-over-inline");
    let tree = row().child(col().secure().portal(POPOVERS, portal_child));
    let (_, check) = watch_release(ptr, len, || drop(tree));
    assert_eq!(check, ReleaseCheck::Zeroed, "portal owned text under secure owner must be zeroed");
    assert_eq!(pool::exact_str_pool_len(), 0);
    assert_eq!(pool::text_spec_pool_len(), 0);

    // Positive control: plain non-secure child owned text is parked in the TLS text pools.
    pool::clear_pool();
    drop(col().child(text(String::from("plain-non-secure-child-payload-over-inline"))));
    assert_eq!(pool::exact_str_pool_len(), 1);
    assert_eq!(pool::text_spec_pool_len(), 1);
    pool::clear_pool();
}

#[test]
fn push_and_extend_children_grow_via_pool_and_preserve_on_miss() {
    pool::clear_pool();
    let cap4: Vec<El> = Vec::with_capacity(4);
    let cap8: Vec<El> = Vec::with_capacity(8);
    let ptr4 = cap4.as_ptr().addr();
    let ptr8 = cap8.as_ptr().addr();
    pool::recycle_children(cap4);
    pool::recycle_children(cap8);

    // Growing 0 -> 4 -> 8 via push_child reuses both parked buffers and parks cap 4 back.
    let mut buf = Vec::new();
    for i in 0..8 {
        pool::push_child(&mut buf, row().opacity(i as f32 * 0.1));
    }
    assert_eq!(buf.len(), 8);
    assert_eq!(buf.as_ptr().addr(), ptr8);
    assert_eq!(buf[0].vis.opacity, 0.0);
    assert_eq!(buf[7].vis.opacity, 0.7);
    let mut check4 = row();
    check4.reserve_children_pooled(4);
    assert_eq!(check4.children.as_ptr().addr(), ptr4);
    drop(check4);

    // Growing 2/4 -> 10 via extend_children reuses a parked cap-10 buffer and parks cap 4 back.
    pool::clear_pool();
    let cap10: Vec<El> = Vec::with_capacity(10);
    let ptr10 = cap10.as_ptr().addr();
    pool::recycle_children(cap10);
    let mut ext: Vec<El> = Vec::with_capacity(4);
    let old_ext_ptr = ext.as_ptr().addr();
    ext.push(row().opacity(0.25));
    ext.push(row().opacity(0.5));
    pool::extend_children(&mut ext, (0..8).map(|_| row()));
    assert_eq!(ext.len(), 10);
    assert_eq!(ext.as_ptr().addr(), ptr10);
    assert_eq!(ext[0].vis.opacity, 0.25);
    assert_eq!(ext[1].vis.opacity, 0.5);
    let mut check_old = row();
    check_old.reserve_children_pooled(4);
    assert_eq!(check_old.children.as_ptr().addr(), old_ext_ptr);

    // Pool miss on growth leaves elements intact and lets Vec grow without discarding entries.
    pool::clear_pool();
    pool::recycle_children(Vec::with_capacity(4));
    let mut miss = Vec::with_capacity(4);
    for i in 0..5 {
        pool::push_child(&mut miss, row().opacity(i as f32 * 0.2));
    }
    assert_eq!(miss.len(), 5);
    assert!(miss.capacity() >= 5);
    assert_eq!(miss[0].vis.opacity, 0.0);
    assert_eq!(miss[4].vis.opacity, 0.8);
    drop((buf, ext, check_old, miss));

    // Cold `push_child` gets `cap = 2`; warm `0 -> 2 -> 4` promotes with 0 allocs and reparks `cap = 2`.
    pool::clear_pool();
    let mut cold = Vec::new();
    pool::push_child(&mut cold, row());
    assert_eq!(cold.capacity(), 2);
    let (c2, c4) = (Vec::<El>::with_capacity(2), Vec::<El>::with_capacity(4));
    let (p2, p4) = (c2.as_ptr().addr(), c4.as_ptr().addr());
    pool::recycle_children(c2);
    pool::recycle_children(c4);
    let (before, mut g, mut b2) = (allocs(), Vec::new(), Vec::new());
    for i in 0..3 { pool::push_child(&mut g, row().opacity(i as f32 * 0.25)); }
    assert_eq!((allocs() - before, g.as_ptr().addr(), g.capacity(), g[2].vis.opacity), (0, p4, 4, 0.5));
    pool::push_child(&mut b2, row());
    assert_eq!((b2.as_ptr().addr(), b2.capacity()), (p2, 2));
    drop((cold, g, b2));
    pool::clear_pool();
    assert_eq!(pool::pool_bytes(), 0);
}
