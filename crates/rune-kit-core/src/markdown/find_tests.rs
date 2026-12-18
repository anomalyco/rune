//! Search over Markdown that contains Mermaid fences: a diagram the crate can't draw is
//! searched as source, and asking whether it draws must never unwind the app.

use super::*;

/// A fence whose only class name ends in one tilde used to panic inside the class parser while
/// `find` merely asked whether the diagram draws; the panic escaped into the search.
#[cfg(feature = "mermaid")]
#[test]
fn a_class_name_ending_in_one_tilde_is_searched_as_source_not_a_panic() {
    let src = "```mermaid\nclassDiagram\n  class A~\n```\n\ntext after";
    let found = find(src, "classDiagram", Case::Sensitive);
    assert_eq!(found.len(), 1, "the undrawable diagram's source is searched: {found:?}");
    assert_eq!(find(src, "text after", Case::Sensitive).len(), 1);

    // A diagram that does draw is still skipped: its source is not searchable text.
    let drawn = "```mermaid\nclassDiagram\n  class A~T~\n```\n\ntext after";
    assert!(find(drawn, "classDiagram", Case::Sensitive).is_empty());
}

/// A document whose one diagram has `i` nodes, so each string is a distinct source.
#[cfg(feature = "mermaid")]
fn doc(i: usize) -> String {
    let diagram: String = (0..240).map(|k| format!("  N{k} --> M{}\n", k + i)).collect();
    format!("```mermaid\nflowchart TD\n{diagram}```\n\nx{i}")
}

#[cfg(feature = "mermaid")]
#[test]
fn asking_again_parses_each_diagram_once_and_the_memo_stays_bounded() {
    reset_supported();
    let src = doc(0);
    find(&src, "x0", Case::Sensitive);
    find(&src, "x0", Case::Sensitive);
    find(&src, "x0", Case::Sensitive);
    assert_eq!(supported_parses(), 1, "the same fence is parsed once across searches");

    // Distinct diagrams (a document redrawn each keystroke) stay inside the memo's byte bound.
    for i in 0..64 {
        find(&doc(i), "x", Case::Sensitive);
        assert!(supported_bytes() <= SUPPORTED_BYTES, "the memo grew past its bound at {i}");
    }
    assert!(supported_bytes() > 0, "the memo kept nothing");

    // The newest diagram is still remembered: asking again parses nothing.
    let newest = doc(63);
    let parsed = supported_parses();
    find(&newest, "x63", Case::Sensitive);
    assert_eq!(supported_parses(), parsed, "the diagram asked about last is still held");
}

#[cfg(feature = "mermaid")]
#[test]
fn memo_stays_bounded_after_runtime_commit_and_releases_on_rest() {
    reset_supported();
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.frame(0.0);
    assert!(rune::commit_generation() > 0, "Runtime::frame advances commit_generation");

    for i in 0..64 {
        find(&doc(i), "x", Case::Sensitive);
        assert!(
            supported_bytes() <= SUPPORTED_BYTES,
            "the memo grew past its bound at {i} ({} > {SUPPORTED_BYTES})",
            supported_bytes(),
        );
    }
    assert!(supported_bytes() > 0, "the memo kept nothing");

    let newest = doc(63);
    let parsed = supported_parses();
    find(&newest, "x63", Case::Sensitive);
    assert_eq!(supported_parses(), parsed, "newest diagram stays cached after commit");

    rt.rest();
    assert_eq!(supported_bytes(), 0, "Runtime::rest() drops supported_bytes() to 0");
    rt.rest();
    assert_eq!(supported_bytes(), 0, "repeated Runtime::rest() stays at 0");

    find(&newest, "x63", Case::Sensitive);
    assert_eq!(supported_parses(), parsed + 1, "diagram reparses once after rest cleared the memo");
    assert!(supported_bytes() > 0);
    rt.rest();
    assert_eq!(supported_bytes(), 0);
}

#[cfg(feature = "mermaid")]
#[test]
fn strict_lru_keeps_touched_entry_and_oversized_diagram_skips_memo() {
    reset_supported();
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.frame(0.0);

    for i in 0..17 {
        find(&doc(i), "x", Case::Sensitive);
    }
    let parsed_after_17 = supported_parses();
    assert_eq!(parsed_after_17, 17);
    assert!(supported_bytes() <= SUPPORTED_BYTES);

    // Touch doc(0) so doc(1) becomes the least-recently-used entry.
    find(&doc(0), "x0", Case::Sensitive);
    assert_eq!(supported_parses(), parsed_after_17, "doc(0) still cached before overflow");

    // Push past 64 KiB so the oldest untouched entry (doc(1)) is evicted while doc(0) stays.
    find(&doc(17), "x", Case::Sensitive);
    find(&doc(18), "x", Case::Sensitive);
    assert!(supported_bytes() <= SUPPORTED_BYTES);

    let before_recheck = supported_parses();
    find(&doc(0), "x0", Case::Sensitive);
    assert_eq!(supported_parses(), before_recheck, "recently touched doc(0) survived LRU eviction");
    find(&doc(1), "x1", Case::Sensitive);
    assert_eq!(supported_parses(), before_recheck + 1, "oldest untouched doc(1) was evicted");

    // A single diagram exceeding SUPPORTED_BYTES is never stored and does not flush resident entries.
    let bytes_before_huge = supported_bytes();
    assert!(bytes_before_huge > 0 && bytes_before_huge <= SUPPORTED_BYTES);
    let huge_body: String = (0..5000).map(|k| format!("  N{k} --> M{}\n", k + 1)).collect();
    assert!(huge_body.len() + 64 > SUPPORTED_BYTES);
    let huge_doc = format!("```mermaid\nflowchart TD\n{huge_body}```\n\nxhuge");
    assert_eq!(find(&huge_doc, "xhuge", Case::Sensitive).len(), 1);
    assert_eq!(supported_bytes(), bytes_before_huge, "oversized diagram skipped memo without evicting resident entries");

    let before_zero = supported_parses();
    find(&doc(0), "x0", Case::Sensitive);
    assert_eq!(supported_parses(), before_zero, "resident doc(0) remained cached after oversized diagram");
    rt.rest();
}

#[test]
fn folded_find_and_rendered_match_across_blocks_and_inline_code() {
    let fold = Case::Folded(crate::search::Fold::default());
    let src = "# Café\n\nUse `code` and cafe\u{0301} in a longer opening paragraph.\n\n- `CODE` item\n- short tail\n";

    let cafe = find(src, "cafe", fold);
    assert_eq!(cafe, Rendered::new(src).find(src, "cafe", fold));
    let cafe_slices: Vec<&str> = cafe.iter().map(|m| &src[m[0].clone()]).collect();
    assert_eq!(cafe_slices, vec!["Café", "cafe\u{0301}"]);

    let code = find(src, "code", fold);
    assert_eq!(code, Rendered::new(src).find(src, "code", fold));
    let code_slices: Vec<&str> = code.iter().map(|m| &src[m[0].clone()]).collect();
    assert_eq!(code_slices, vec!["code", "CODE"]);

    let tail = find(src, "short tail", fold);
    assert_eq!(tail, Rendered::new(src).find(src, "short tail", fold));
    assert_eq!(tail.len(), 1);
    assert_eq!(&src[tail[0][0].clone()], "short tail");

    // Reusing FoldScratch across blocks must not leak matches from an earlier longer block.
    let opening = find(src, "opening", fold);
    assert_eq!(opening.len(), 1);
    assert_eq!(opening, Rendered::new(src).find(src, "opening", fold));
    assert!(find(src, "nonexistent", fold).is_empty());

    // Turkic folding stays consistent across find and Rendered::find across multiple blocks.
    let tr = Case::Folded(crate::search::Fold::for_language("tr"));
    let tr_src = "İstanbul\n\nIstanbul\n\nI\u{0307}stanbul\n";
    let dotted = find(tr_src, "istanbul", tr);
    assert_eq!(dotted, Rendered::new(tr_src).find(tr_src, "istanbul", tr));
    let dotted_slices: Vec<&str> = dotted.iter().map(|m| &tr_src[m[0].clone()]).collect();
    assert_eq!(dotted_slices, vec!["İstanbul", "I\u{0307}stanbul"]);

    let dotless = find(tr_src, "ıstanbul", tr);
    assert_eq!(dotless, Rendered::new(tr_src).find(tr_src, "ıstanbul", tr));
    let dotless_slices: Vec<&str> = dotless.iter().map(|m| &tr_src[m[0].clone()]).collect();
    assert_eq!(dotless_slices, vec!["Istanbul"]);
}
