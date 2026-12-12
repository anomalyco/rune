//! One fence's last good drawing across the frames of a stream: held over a complete line that
//! draws nothing, replaced by the next line that draws, and dropped with the fence.

use rune::{Env, Runtime};

use crate::canvas::scenes::inject_failure;
use crate::{
    DiagramStyle, FenceId, Hover, forget_fence, render_streamed, try_render_streaming_fence,
};

const HEAD: &str = "flowchart TD\n  A[Start] --> B[Next]\n";

fn id() -> FenceId {
    FenceId {
        document: 7,
        index: 0,
        offset: 0,
    }
}

/// The keys an element draws, laid out in a view.
fn shown(el: rune::El) -> Vec<String> {
    let mut rt = Runtime::new(
        el,
        |el: &rune::El, _: &mut rune::Cx<rune::El>| el.clone(),
        (600.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key)
        .collect()
}

fn has(keys: &[String], want: &[&str]) -> bool {
    want.iter().all(|w| keys.iter().any(|k| k == w))
}

#[test]
fn a_recoverable_failure_holds_the_same_drawing_and_the_next_line_replaces_it() {
    let style = DiagramStyle::neutral(true);
    let paint = style.text;
    let first =
        try_render_streaming_fence(HEAD, &style, Hover::Edges, paint, id()).expect("first drawing");
    assert!(!first.held);

    // A complete line the parser can read no drawing from (a real one is a size bound; the
    // injection stands in for it) holds the drawing that did paint.
    inject_failure();
    let failing = format!("{HEAD}  B --> C[Done]\n");
    let held = try_render_streaming_fence(&failing, &style, Hover::Edges, paint, id())
        .expect("the last good drawing");
    assert!(held.held);

    // The next line that draws replaces it, keeping every key it had.
    let recovered = format!("{failing}  C --> D[Last]\n");
    let recovered = try_render_streaming_fence(&recovered, &style, Hover::Edges, paint, id())
        .expect("recovered drawing");
    assert!(!recovered.held);

    let first_keys = shown(first.el);
    assert!(has(&first_keys, &["n:A", "n:B", "e:A>B"]));
    let held_keys = shown(held.el);
    assert!(has(&held_keys, &["n:A", "n:B", "e:A>B"]));
    assert!(!held_keys.iter().any(|k| k.starts_with("n:C")));
    let recovered_keys = shown(recovered.el);
    assert!(has(&recovered_keys, &["n:A", "n:B", "n:C", "n:D"]));
    assert!(first_keys.iter().all(|k| recovered_keys.contains(k)));
}

#[test]
fn a_first_failure_has_nothing_to_hold_and_a_forgotten_fence_starts_over() {
    let style = DiagramStyle::neutral(true);
    let paint = style.text;
    inject_failure();
    assert!(
        try_render_streaming_fence(HEAD, &style, Hover::Edges, paint, id()).is_err(),
        "nothing was painted to hold"
    );
    forget_fence(id());
    assert!(
        try_render_streaming_fence(HEAD, &style, Hover::Edges, paint, id()).is_ok(),
        "a forgotten fence draws its own lines again"
    );
}

#[test]
fn a_fence_over_its_item_limit_holds_a_real_last_drawing() {
    let style = DiagramStyle::neutral(true).max_items(3);
    let paint = style.text;
    let first = try_render_streaming_fence(HEAD, &style, Hover::Edges, paint, id())
        .expect("two nodes and an edge draw");
    assert!(!first.held);
    let failing = format!("{HEAD}  B --> C[Done]\n");
    let held = try_render_streaming_fence(&failing, &style, Hover::Edges, paint, id())
        .expect("the drawing within the limit holds");
    assert!(held.held);
    // Closing draws all bytes, laid out afresh: a final failure draws nothing, so source shows.
    assert!(render_streamed(&failing, &style, Hover::Edges, paint).is_none());
}
