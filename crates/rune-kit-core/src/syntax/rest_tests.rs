use std::rc::Rc;

use super::*;

#[test]
fn rest_syntax_cache_clears_live_entries_keeps_caller_spans_and_is_idempotent() {
    std::thread::spawn(|| {
        rest_syntax_cache();
        let mut rt =
            rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);

        let hl = Highlighter::new(|_, code| vec![(0..code.len().min(6), Paint::Kind(Syntax::Keyword))]);
        let theme = SyntaxTheme::neutral(true);
        let src = "pub fn render_block(x: usize) -> usize { x + 1 }\n";

        let held = hl.shared_color_spans(Some("rust"), src, &theme, 0).expect("unweighted theme emits ColorSpan");
        assert!(!held.is_empty());
        let expected = held.to_vec();
        assert_eq!(Rc::strong_count(&held), 2, "caller and SHARED_SPAN_CACHE share Rc<[ColorSpan]>");

        let weak_src = Rc::downgrade(&cached_src(hl.id, Some("rust"), src).expect("CACHE entry present"));
        assert!(shared_span_cached_src(hl.id, Some("rust"), &theme, 0, src).is_some());

        let (cache_len, cache_bytes, cache_gauge, cache_cap) =
            CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity()));
        let (span_len, span_bytes, span_gauge, span_cap) =
            SHARED_SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity()));
        assert!(cache_len == 1 && cache_bytes > 0 && cache_gauge > 0 && cache_cap > 0);
        assert!(span_len == 1 && span_bytes > 0 && span_gauge > 0 && span_cap > 0);
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= (cache_gauge + span_gauge + src.len()) as i64);
        }

        // Soft trim preserves live current-commit entries (e.g. while a sibling window stays active).
        trim_unused();
        assert_eq!(CACHE.with_borrow(|c| c.keys().count()), 1);
        assert_eq!(SHARED_SPAN_CACHE.with_borrow(|c| c.keys().count()), 1);

        // Full rest clears both caches even while `rt` remains on the current live commit.
        rest_syntax_cache();
        assert_eq!(CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())), (0, 0, 0, 0));
        assert_eq!(
            SHARED_SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())),
            (0, 0, 0, 0),
        );
        assert!(weak_src.upgrade().is_none(), "SharedSource and its SYNTAX_GAUGE lease must drop at rest");
        assert_eq!(Rc::strong_count(&held), 1, "cache must release its clone of Rc<[ColorSpan]>");
        assert_eq!(held.as_ref(), expected.as_slice(), "caller's existing Rc<[ColorSpan]> clone stays valid");

        // Second `rest_syntax_cache()` is a zero-op.
        let allocs_before = procwatch::alloc::thread_allocations();
        rest_syntax_cache();
        assert_eq!(procwatch::alloc::thread_allocations(), allocs_before);
        assert_eq!(CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())), (0, 0, 0, 0));
        assert_eq!(
            SHARED_SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())),
            (0, 0, 0, 0),
        );

        // Re-populate on the same live commit and confirm `Runtime::rest()` triggers the hook.
        let _ = hl.shared_color_spans(Some("rust"), src, &theme, 0).expect("re-highlighted");
        assert_eq!(CACHE.with_borrow(|c| c.keys().count()), 1);
        assert_eq!(SHARED_SPAN_CACHE.with_borrow(|c| c.keys().count()), 1);
        rt.rest();
        assert_eq!(CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())), (0, 0, 0, 0));
        assert_eq!(
            SHARED_SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes(), c.capacity())),
            (0, 0, 0, 0),
        );
    })
    .join()
    .unwrap();
}
