//! Streaming Mermaid fences in [`Markdown`]: a live open fence keeps its last good drawing over
//! a complete line that draws nothing, grows line by line with motion off, and shows its source
//! once it closes or its header names a type the built-in renderer does not draw.
//!
//! The drawing is a fence's own, never the answer for its failing text: a failing frame holds the
//! card, its nodes and its extent, and the next line that draws replaces it.

#![cfg(feature = "mermaid")]

use rune::{Env, Runtime, col};

use super::*;

struct Doc {
    src: String,
    motion: bool,
    max_items: usize,
    streaming: bool,
}

fn view(s: &Doc, _: &mut rune::Cx<Doc>) -> El {
    let style = MarkdownStyle::neutral(true).diagram_max_items(s.max_items);
    col().w(680.0).child(
        Markdown::new(s.src.as_str())
            .streaming(s.streaming)
            .streaming_motion(s.motion)
            .key("doc")
            .render(&style)
            .key("md"),
    )
}

fn doc(src: &str, motion: bool, max_items: usize) -> Doc {
    Doc { src: src.to_owned(), motion, max_items, streaming: true }
}

fn keys<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.key).collect()
}

fn has<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// Asserts nothing moves, reveals or animates, and every element has landed where it belongs.
fn assert_still(rt: &mut Runtime<Doc>, context: &str) {
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    assert!(!rt.animating, "{context}: nothing may animate");
    for e in rt.elements().into_iter().filter(|e| !e.exiting) {
        assert!(!e.moving && !e.revealing, "{context}: {:?} moves or reveals", e.key);
        // Pieces are placed by an offset inside the drawing's fit, so compare the sliding frame
        // rather than every leaf's authored point.
        if matches!(e.key.as_deref(), Some("card" | "diagram")) {
            for axis in 0..4 {
                assert!(
                    (e.rect[axis] - e.target[axis]).abs() < 1e-2,
                    "{context}: {:?} sits at {:?}, not {:?}",
                    e.key,
                    e.rect,
                    e.target
                );
            }
        }
    }
}

const OPEN: &str = "```mermaid\nflowchart TD\n  A[Start] --> B[Next]\n";

#[test]
fn an_open_fence_holds_its_last_drawing_through_a_line_that_draws_nothing() {
    let run = |motion: bool| {
        let mut rt = Runtime::new(doc(OPEN, motion, 3), view, (720.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(has(&rt, "card") && has(&rt, "n:A") && has(&rt, "n:B"));
        assert!(!has(&rt, "source"), "a drawable fence never shows its source");
        if !motion {
            assert_still(&mut rt, "first drawing");
        }

        // A third node and edge take the diagram past its three-item limit: the line draws nothing.
        rt.update(|s, _| s.src.push_str("  B --> C[Done]\n"));
        let animated = rt.frame(1.0 / 120.0);
        assert!(
            has(&rt, "card") && has(&rt, "n:A") && has(&rt, "n:B"),
            "motion={motion}: the last drawing holds: {:?}",
            keys(&rt)
        );
        assert!(!has(&rt, "n:C"), "motion={motion}: the failing line draws nothing");
        assert!(!has(&rt, "source"), "motion={motion}: an open fence never snaps back to raw source: {:?}", keys(&rt));
        if !motion {
            assert!(!animated, "holding the last drawing animates nothing");
            assert_still(&mut rt, "held drawing");
        }

        // Closing the fence is final: a diagram that still draws nothing shows its source once.
        rt.update(|s, _| s.src.push_str("```\n"));
        rt.frame(1.0 / 120.0);
        assert!(
            has(&rt, "source"),
            "motion={motion}: a closed invalid diagram falls back to its source: {:?}",
            keys(&rt)
        );
        assert!(!has(&rt, "card"), "motion={motion}: and never labels the stale drawing final");
    };
    run(true);
    run(false);
}

const UNSUPPORTED: &str = "```mermaid\nkanban\n  todo[Task]\n";

#[test]
fn an_unsupported_header_shows_its_source_even_while_open() {
    let mut rt = Runtime::new(doc(UNSUPPORTED, false, 400), view, (720.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(has(&rt, "source"), "an unsupported header never holds a quiet placeholder: {:?}", keys(&rt));
    assert!(!has(&rt, "card") && !has(&rt, "n:A"));
}

#[test]
fn motion_only_chooses_transitions_not_an_open_fences_growing_shape() {
    let run = |motion: bool| {
        let mut rt = Runtime::new(
            doc("```mermaid\nflowchart TD\n  A[Start] --> B[Next]\n  B --> C[Done]\n", motion, 400),
            view,
            (720.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..240 {
            rt.frame(1.0 / 120.0);
        }
        let diagram = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("diagram"))
            .expect("an open drawable fence holds a diagram");
        (diagram.target, rt.animating)
    };
    let (animated, _) = run(true);
    let (still, animating) = run(false);
    assert!(!animating, "reduce motion settles to zero animation");
    assert_eq!(still, animated, "reduce motion draws the open fence's growing layout at the same geometry");
}

#[test]
fn a_stream_that_ends_with_the_fence_open_draws_its_unfinished_last_line() {
    // A live open fence draws only its complete lines. A stream that ends with the fence still
    // open is final: it draws every byte, unterminated last line included.
    let streamed = |streaming: bool| {
        let mut state = doc("```mermaid\nflowchart TD\n  A[Start] --> B[Next]\n  B --> C[Done]", false, 400);
        state.streaming = streaming;
        let mut rt = Runtime::new(state, view, (720.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        has(&rt, "n:C")
    };
    assert!(!streamed(true), "a live open fence withholds its unfinished line");
    assert!(streamed(false), "an open fence at end of stream draws its unfinished last line");
}

#[test]
fn a_one_line_open_fence_draws_once_its_first_line_completes_and_handles_crlf() {
    let mut rt = Runtime::new(
        doc("```mermaid\nflowchart TD; A", false, 400),
        view,
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!has(&rt, "card") && !has(&rt, "source"), "partial first line holds quiet room");

    rt.update(|s, _| s.src.push_str(" --> B\n"));
    rt.frame(1.0 / 120.0);
    assert!(
        has(&rt, "card") && has(&rt, "n:A") && has(&rt, "n:B"),
        "completed 1-line open fence renders immediately: {:?}",
        keys(&rt)
    );

    let mut crlf = Runtime::new(
        doc("```mermaid\r\nflowchart TD\r\n  A --> B\r\n", false, 3),
        view,
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    crlf.frame(0.0);
    assert!(has(&crlf, "n:A") && has(&crlf, "n:B"));
    crlf.update(|s, _| s.src.push_str("  B --> C"));
    crlf.frame(1.0 / 120.0);
    assert!(has(&crlf, "n:A") && has(&crlf, "n:B") && !has(&crlf, "n:C"));
}

struct SettledAndLive {
    intro: String,
    live: String,
    settled: String,
}

struct TwoLive {
    a: String,
    b: String,
}

#[test]
fn unkeyed_sibling_markdown_documents_in_same_scope_never_clobber_or_cross_contaminate() {
    // 1. Settled siblings (both cached plain-text before AND settled Mermaid after) alongside a
    //    live streaming unkeyed sibling in the same (scope, row): the cached plain-text sibling
    //    must keep advancing ordinal 0 on cache hits, and the settled Mermaid sibling's
    //    `forget_fence` must never wipe the live streaming sibling's held drawing.
    let view_mixed = |s: &SettledAndLive, _: &mut rune::Cx<SettledAndLive>| -> El {
        let style = MarkdownStyle::neutral(true).diagram_max_items(3);
        col()
            .w(680.0)
            .child(Markdown::new(s.intro.as_str()).render(&style))
            .child(Markdown::new(s.live.as_str()).streaming(true).streaming_motion(false).render(&style))
            .child(Markdown::new(s.settled.as_str()).render(&style))
    };
    let mut mixed = Runtime::new(
        SettledAndLive {
            intro: "# Notes\n\nCached plain sibling.\n".to_owned(),
            live: "```mermaid\nflowchart TD\n  L1 --> L2\n".to_owned(),
            settled: "```mermaid\nflowchart TD\n  S1 --> S2\n```\n".to_owned(),
        },
        view_mixed,
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    mixed.frame(0.0);
    assert!(has(&mixed, "n:L1") && has(&mixed, "n:L2") && has(&mixed, "n:S1") && has(&mixed, "n:S2"));
    assert!(!has(&mixed, "source"));

    mixed.update(|s, _| s.live.push_str("  L2 --> L3\n"));
    mixed.frame(1.0 / 120.0);
    assert!(
        has(&mixed, "n:L1") && has(&mixed, "n:L2") && has(&mixed, "n:S1") && has(&mixed, "n:S2"),
        "live unkeyed sibling holds L1->L2 despite cached plain sibling and settled Mermaid sibling: {:?}",
        keys(&mixed)
    );
    assert!(!has(&mixed, "n:L3") && !has(&mixed, "source"));

    // 2. Two live streaming unkeyed siblings in the same (scope, row): each keeps its own FenceId
    //    and held drawing, and neither cross-contaminates or forgets the other.
    let view_two = |s: &TwoLive, _: &mut rune::Cx<TwoLive>| -> El {
        let style = MarkdownStyle::neutral(true).diagram_max_items(3);
        col()
            .w(680.0)
            .child(Markdown::new(s.a.as_str()).streaming(true).streaming_motion(false).render(&style))
            .child(Markdown::new(s.b.as_str()).streaming(true).streaming_motion(false).render(&style))
    };
    let mut two = Runtime::new(
        TwoLive {
            a: "```mermaid\nflowchart TD\n  A1 --> B1\n".to_owned(),
            b: "```mermaid\nflowchart TD\n  X2 --> Y2\n".to_owned(),
        },
        view_two,
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    two.frame(0.0);
    assert!(has(&two, "n:A1") && has(&two, "n:B1") && has(&two, "n:X2") && has(&two, "n:Y2"));

    // Both siblings hit the item limit on different diagrams: each holds its own drawing.
    two.update(|s, _| {
        s.a.push_str("  B1 --> C1\n");
        s.b.push_str("  Y2 --> Z2\n");
    });
    two.frame(1.0 / 120.0);
    assert!(
        has(&two, "n:A1") && has(&two, "n:B1") && has(&two, "n:X2") && has(&two, "n:Y2"),
        "both live unkeyed siblings hold their own distinct drawings: {:?}",
        keys(&two)
    );
    assert!(!has(&two, "n:C1") && !has(&two, "n:Z2") && !has(&two, "source"));

    // Closing sibling A forgets only sibling A (falling back to source), leaving sibling B held.
    two.update(|s, _| s.a.push_str("```\n"));
    two.frame(1.0 / 120.0);
    assert!(has(&two, "source"), "closed failing sibling A falls back to source");
    assert!(!has(&two, "n:A1") && !has(&two, "n:B1"), "sibling A no longer shows stale drawing");
    assert!(has(&two, "n:X2") && has(&two, "n:Y2"), "sibling B keeps its own held drawing");
}
