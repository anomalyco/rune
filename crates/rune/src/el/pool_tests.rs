use std::rc::Rc;

use super::pool::{self, MAX_CHILDREN_POOL_BYTES};
use super::{Cursor, El, Handlers, TextSpec, TxHandler, col, row, text};
use crate::cold::{Cold, SharedBox};
use crate::tooling::test_alloc::allocs;
use crate::{Color, Cx, Env, Runtime, memo};

#[test]
fn el_pool_preserves_locked_struct_sizes() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert_eq!(std::mem::size_of::<Option<El>>(), 160, "Option<El> must remain 160 bytes");
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 144, "Node must remain 144 bytes");
        assert_eq!(std::mem::size_of::<TextSpec>(), 112, "TextSpec must remain 112 bytes");
        assert_eq!(std::mem::size_of::<SharedBox<TextSpec>>(), 8);
        assert_eq!(std::mem::size_of::<Option<SharedBox<TextSpec>>>(), 8);
        assert_eq!(std::mem::size_of::<Cold<Handlers>>(), 8);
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
    assert_eq!(cloned.handlers.press_scale, Some(0.95));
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
    assert!(fresh.handlers.press_scale.is_none());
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

    let secret = text(String::from("super-secret-token-value")).secure();
    assert!(secret.text.as_deref().unwrap().redacted);
    drop(secret);
    assert_eq!(pool::text_spec_pool_len(), 0, "redacted TextSpec must never enter ElPool");

    // Oversized child buffers (`cap > 64`) are never parked.
    let huge = col().children((0..128).map(|_| row()));
    drop(huge);
    assert_eq!(pool::children_pool_len(), 0, "cap > 64 child Vec must not enter ElPool");

    // `trim_pool()` trims excess entries to the warm floor and syncs the gauge lease.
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
    assert!(pool::text_spec_pool_len() <= 64);
    assert!(pool::handlers_pool_len() <= 64);
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    pool::clear_pool();
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
}
