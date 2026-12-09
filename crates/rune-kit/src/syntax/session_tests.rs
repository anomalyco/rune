use super::*;
use crate::Kit;

#[test]
fn syntax_session_highlights_past_128_kib_and_merges_adjacent_kinds() {
    let body = "let value = 42;\n".repeat(9_000); // ~144 KiB (> MAX_SOURCE 128 KiB)
    assert!(body.len() > MAX_SOURCE);
    let src = format!("/*\n{body}*/\nfn after() -> usize {{ 1 }}\n");

    // Existing one-shot builtin stays backward-compatible and caps at 128 KiB.
    let capped = builtin(Some("rust"), &src);
    assert!(capped.iter().all(|(r, _)| r.end <= MAX_SOURCE));

    // SyntaxSession highlights all the way past 128 KiB with no cutoff.
    let mut session = SyntaxSession::for_path("src/large.rs", &src);
    assert_eq!(session.lang_name(), "rust");
    let lc = session.line_count();
    let tail_line = lc - 2; // `fn after() -> usize { 1 }`
    assert_eq!(session.line_status(tail_line), Some(LineStatus::Pending));

    while !session.is_viewport_ready(tail_line..lc) {
        let _ = session.step(tail_line..lc, StepBudget::new(512, 64 * 1024));
    }
    let hl = session.line_highlights(tail_line).unwrap();
    assert_eq!(hl.status, LineStatus::Ready);
    assert_eq!(hl.revision, 0);
    let line_off = session.line_byte_offset(tail_line).unwrap();
    assert!(
        hl.highlights.iter().any(|(r, p)| src[line_off + r.start..line_off + r.end].trim_end() == "fn"
            && *p == Paint::Kind(Syntax::Keyword)),
        "expected `fn` keyword past 128 KiB: {:?}",
        hl.highlights
    );

    // Adjacent runs with identical Syntax kind are merged.
    for pair in hl.highlights.windows(2) {
        assert!(!(pair[0].0.end == pair[1].0.start && pair[0].1 == pair[1].1));
    }

    let kit = Kit::neutral(true);
    let theme = SyntaxTheme::from_kit(&kit);
    let (status, spans) = session.line_spans(tail_line, &theme, 100).unwrap();
    assert_eq!(status, LineStatus::Ready);
    assert_eq!(spans.len(), hl.highlights.len());
    assert!(spans.iter().all(|sp| sp.start >= 100));
}

#[test]
fn syntax_session_unknown_lang_evict_and_long_line_plain() {
    let mut unknown = SyntaxSession::new(Some("not-a-real-lang"), "hello\nworld");
    assert_eq!(unknown.lang_name(), "plain");
    assert!(!unknown.is_pending());
    assert_eq!(unknown.line_status(0), Some(LineStatus::Plain));
    assert!(unknown.line_highlights(0).unwrap().highlights.is_empty());

    let long_src = format!("let x = {}0; /* open\nstill */ let y = 1;\n", "1 + ".repeat(200));
    let mut s = SyntaxSession::with_config(
        Some("rust"),
        &long_src,
        SessionConfig::new().with_max_line_bytes(Some(128)),
    );
    s.flush();
    assert_eq!(s.line_status(0), Some(LineStatus::Plain));
    let l1 = s.line_highlights(1).unwrap();
    assert_eq!(l1.status, LineStatus::Ready);
    // Highlights folds the trailing space after `*/` into the comment run.
    assert_eq!(l1.highlights[0], (0..9, Paint::Kind(Syntax::Comment)));
    assert_eq!(l1.highlights[1], (9..13, Paint::Kind(Syntax::Keyword)));

    assert!(s.memory_bytes() > 0);
    s.evict();
    assert!(s.is_evicted());
    assert_eq!(s.memory_bytes(), 0);
}

#[test]
fn syntax_session_pool_enforces_entry_and_byte_budgets_in_lru_order() {
    let mut pool = SyntaxSessionPool::new(2, 16 << 20);
    pool.open("a.rs", Some("rust"), "fn a() {}\n").flush();
    pool.open("b.rs", Some("rust"), "fn b() {}\n").flush();
    // Touch a.rs so b.rs becomes LRU.
    assert!(pool.get_mut(&"a.rs").is_some());
    pool.open("c.rs", Some("rust"), "fn c() {}\n").flush();
    assert_eq!(pool.len(), 2);
    assert!(pool.get_mut(&"b.rs").is_none());
    assert!(pool.get_mut(&"a.rs").is_some());
    assert!(pool.get_mut(&"c.rs").is_some());

    // Tight byte budget evicts older entries while keeping the MRU active session.
    let mut tight = SyntaxSessionPool::new(8, 1);
    tight.open("one.rs", Some("rust"), "let x = 1;\n");
    tight.open("two.rs", Some("rust"), "let y = 2;\n");
    assert_eq!(tight.len(), 1);
    assert!(tight.get_mut(&"two.rs").is_some());
    assert_eq!(tight.evict_oldest(), Some("two.rs"));
    assert!(tight.is_empty());
    assert_eq!(tight.total_bytes(), 0);
}