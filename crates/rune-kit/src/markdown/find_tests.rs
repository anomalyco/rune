//! Search over Markdown that contains Mermaid fences: a diagram the crate can't draw is
//! searched as source, and asking whether it draws must never unwind the app.

use super::*;

/// A fence whose only class name ends in one tilde used to panic inside the class parser while
/// `find` merely asked whether the diagram draws; the panic escaped into the search.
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
fn doc(i: usize) -> String {
    let diagram: String = (0..240).map(|k| format!("  N{k} --> M{}\n", k + i)).collect();
    format!("```mermaid\nflowchart TD\n{diagram}```\n\nx{i}")
}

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
