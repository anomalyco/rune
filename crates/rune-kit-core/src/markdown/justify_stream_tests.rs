//! Regression tests for per-document streaming settle parity in unkeyed `Markdown` views.

use rune::{Cx, Env, Runtime, col};

use super::render::{ParaJustify, capture_para_justifies};
use super::*;

const PARA: &str = "Locking lines while text streams in loses most of total-fit's advantage. Justification needs the whole paragraph, so finished text sets each paragraph with total-fit, and streaming text holds each paragraph until it ends, then reveals it line by line in its final positions.";

const SETTLED_PARA: &str = "Earlier paragraphs already settled before the live tail began. Their line breaks come from the global total-fit solver and stay cached across subsequent streamed token appends.";

fn unkeyed_md(src: &str, streaming: bool, selectable: bool, style: &MarkdownStyle) -> El {
    Markdown::new(src)
        .streaming(streaming)
        .selectable(selectable)
        .justify(true)
        .render(style)
}

#[test]
fn same_runtime_unkeyed_same_helper_docs_isolate_greedy_streamed_identity() {
    struct DualUnkeyedState {
        stream_src: String,
        static_src: String,
        streaming: bool,
        flip_static: bool,
        show_late_static: bool,
    }

    let view = |s: &DualUnkeyedState, _: &mut Cx<DualUnkeyedState>| {
        let style = MarkdownStyle::neutral(true);
        let mut root = col()
            .w(240.0)
            .child(unkeyed_md(&s.stream_src, s.streaming, false, &style))
            .child(unkeyed_md(&s.static_src, false, s.flip_static, &style));
        if s.show_late_static {
            root = root.child(unkeyed_md(&s.static_src, false, s.flip_static, &style));
        }
        root
    };

    let mut rt = Runtime::new(
        DualUnkeyedState {
            stream_src: PARA.to_owned(),
            static_src: PARA.to_owned(),
            streaming: true,
            flip_static: false,
            show_late_static: false,
        },
        view,
        (280.0, 2000.0),
        Env::new(true, 1.0),
    );

    // Frame 0: streaming doc + static sibling built via the exact same unkeyed helper.
    let (drew0, log0) = capture_para_justifies(|| rt.frame(0.0));
    assert!(drew0);
    assert_eq!(
        log0,
        vec![
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "same-helper unkeyed static doc must render TotalFit alongside an active stream",
    );

    // Frame 1: settle stream, force static sibling to rebuild (flip_static), and mount a late
    // static sibling through the same unkeyed helper.
    rt.update(|s, tx| {
        s.streaming = false;
        s.flip_static = true;
        s.show_late_static = true;
        tx.instant();
    });
    let (drew1, log1) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew1);
    assert_eq!(
        log1,
        vec![
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "settling preserves Greedy only on the streamed unkeyed doc, not same-helper static siblings",
    );

    // Frame 2: replacing the settled doc's text clears its greedy record without affecting siblings.
    rt.update(|s, tx| {
        s.stream_src = SETTLED_PARA.to_owned();
        tx.instant();
    });
    let (drew2, log2) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew2);
    assert_eq!(
        log2,
        vec![(SETTLED_PARA.to_owned(), ParaJustify::TotalFit)],
        "replacing a settled unkeyed doc's text must clear its stale greedy record",
    );
}

#[test]
fn same_runtime_unkeyed_same_helper_static_before_stream_stays_isolated() {
    struct ReversedState {
        static_src: String,
        stream_src: String,
        streaming: bool,
        flip_static: bool,
    }

    let view = |s: &ReversedState, _: &mut Cx<ReversedState>| {
        let style = MarkdownStyle::neutral(true);
        col()
            .w(240.0)
            .child(unkeyed_md(&s.static_src, false, s.flip_static, &style))
            .child(unkeyed_md(&s.stream_src, s.streaming, false, &style))
    };

    let mut rt = Runtime::new(
        ReversedState {
            static_src: PARA.to_owned(),
            stream_src: PARA.to_owned(),
            streaming: true,
            flip_static: false,
        },
        view,
        (280.0, 2000.0),
        Env::new(true, 1.0),
    );

    let (drew0, log0) = capture_para_justifies(|| rt.frame(0.0));
    assert!(drew0);
    assert_eq!(
        log0,
        vec![
            (PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
    );

    rt.update(|s, tx| {
        s.streaming = false;
        s.flip_static = true;
        tx.instant();
    });
    let (drew1, log1) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew1);
    assert_eq!(
        log1,
        vec![
            (PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
        "earlier static sibling rebuilt on settle must stay TotalFit while later stream keeps Greedy",
    );
}

#[test]
fn same_runtime_unkeyed_same_helper_memo_scopes_stay_isolated_when_sibling_hits_cache() {
    struct MemoScopedState {
        static_src: String,
        stream_src: String,
        static_ver: u64,
        stream_ver: u64,
        streaming: bool,
    }

    let view = |s: &MemoScopedState, _: &mut Cx<MemoScopedState>| {
        let style = MarkdownStyle::neutral(true);
        col()
            .w(240.0)
            .child(rune::memo("static-slot", s.static_ver, || {
                unkeyed_md(&s.static_src, false, s.static_ver > 0, &style)
            }))
            .child(rune::memo("stream-slot", (s.stream_ver, s.streaming), || {
                unkeyed_md(&s.stream_src, s.streaming, false, &style)
            }))
    };

    let mut rt = Runtime::new(
        MemoScopedState {
            static_src: PARA.to_owned(),
            stream_src: PARA.to_owned(),
            static_ver: 0,
            stream_ver: 0,
            streaming: true,
        },
        view,
        (280.0, 2000.0),
        Env::new(true, 1.0),
    );

    let (drew0, log0) = capture_para_justifies(|| rt.frame(0.0));
    assert!(drew0);
    assert_eq!(
        log0,
        vec![
            (PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
    );

    // Static memo hits (closure does not run); stream memo settles and keeps Greedy.
    rt.update(|s, tx| {
        s.streaming = false;
        tx.instant();
    });
    let (drew1, log1) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew1);
    assert_eq!(
        log1,
        vec![(PARA.to_owned(), ParaJustify::Greedy)],
        "settled unkeyed doc inside its own memo scope must keep Greedy when an earlier memo hits",
    );

    // Rebuilding static memo later must stay TotalFit and never inherit stream-slot's Greedy.
    rt.update(|s, tx| {
        s.static_ver += 1;
        tx.instant();
    });
    let (drew2, log2) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew2);
    assert_eq!(
        log2,
        vec![(PARA.to_owned(), ParaJustify::TotalFit)],
        "rebuilding static memo scope must stay TotalFit alongside settled stream memo scope",
    );
}