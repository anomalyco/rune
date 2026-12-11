//! Regression tests for per-document streaming settle parity and unkeyed sibling isolation.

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

fn keyed_md(key: &str, src: &str, streaming: bool, selectable: bool, style: &MarkdownStyle) -> El {
    Markdown::new(src)
        .key(key)
        .streaming(streaming)
        .selectable(selectable)
        .justify(true)
        .render(style)
}

#[test]
fn removing_earlier_streamed_unkeyed_sibling_never_bleeds_greedy_to_static_sibling() {
    struct RemovalState {
        stream_src: String,
        static_src: String,
        show_stream: bool,
        streaming: bool,
        flip_static: bool,
    }

    let view = |s: &RemovalState, _: &mut Cx<RemovalState>| {
        let style = MarkdownStyle::neutral(true);
        let mut root = col().w(240.0);
        if s.show_stream {
            root = root.child(unkeyed_md(&s.stream_src, s.streaming, false, &style));
        }
        root.child(unkeyed_md(&s.static_src, false, s.flip_static, &style))
    };

    let mut rt = Runtime::new(
        RemovalState {
            stream_src: PARA.to_owned(),
            static_src: PARA.to_owned(),
            show_stream: true,
            streaming: true,
            flip_static: false,
        },
        view,
        (280.0, 2000.0),
        Env::new(true, 1.0),
    );

    // Frame 0: active streamed unkeyed doc uses Greedy; identical static unkeyed sibling uses TotalFit.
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

    // Frame 1: remove the earlier streamed unkeyed sibling so the identical static unkeyed sibling
    // shifts into ordinal 0 and rebuilds; it must still lay out with TotalFit (zero positional bleed).
    rt.update(|s, tx| {
        s.show_stream = false;
        s.streaming = false;
        s.flip_static = true;
        tx.instant();
    });
    let (drew1, log1) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew1);
    assert_eq!(
        log1,
        vec![(PARA.to_owned(), ParaJustify::TotalFit)],
        "removing an earlier streamed unkeyed sibling must never bleed Greedy to the remaining static sibling",
    );
}

#[test]
fn explicit_identity_persists_greedy_on_settle_while_unkeyed_never_bleeds() {
    struct IdentityState {
        stream_src: String,
        static_src: String,
        streaming: bool,
        flip_static: bool,
        stream_buf: AppendableSource,
    }

    let view = |s: &IdentityState, _: &mut Cx<IdentityState>| {
        let style = MarkdownStyle::neutral(true);
        col()
            .w(240.0)
            .child(unkeyed_md(&s.stream_src, s.streaming, false, &style))
            .child(keyed_md("stream-key", &s.stream_src, s.streaming, false, &style))
            .child(
                Markdown::for_stream(s.stream_buf.stream_key())
                    .streaming(s.streaming)
                    .justify(true)
                    .render_str(&style, s.stream_buf.as_str()),
            )
            .child(
                Markdown::new(s.stream_src.as_str())
                    .block_keys([(0, "stream-blk")])
                    .streaming(s.streaming)
                    .justify(true)
                    .render(&style),
            )
            .child(keyed_md("static-key", &s.static_src, false, s.flip_static, &style))
    };

    let mut rt = Runtime::new(
        IdentityState {
            stream_src: PARA.to_owned(),
            static_src: PARA.to_owned(),
            streaming: true,
            flip_static: false,
            stream_buf: AppendableSource::with_text(9002, PARA),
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
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
    );

    // Settling preserves Greedy strictly for explicitly identified documents (Markdown::key,
    // StreamSourceKey, and block_keys), while unkeyed and static documents lay out with TotalFit.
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
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "only explicitly keyed streamed documents preserve Greedy on settle",
    );

    // Replacing text clears stale greedy entries on settled keyed and block_keys documents.
    rt.update(|s, tx| {
        s.stream_src = SETTLED_PARA.to_owned();
        tx.instant();
    });
    let (drew2, log2) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew2);
    assert_eq!(
        log2,
        vec![
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "replacing text clears stale greedy entries while untouched StreamSourceKey keeps Greedy",
    );
}

#[test]
fn same_key_in_distinct_memo_scopes_stays_isolated_when_sibling_hits_cache() {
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
                keyed_md("body", &s.static_src, false, s.static_ver > 0, &style)
            }))
            .child(rune::memo("stream-slot", (s.stream_ver, s.streaming), || {
                keyed_md("body", &s.stream_src, s.streaming, false, &style)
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
        "settled keyed doc inside its own memo scope must keep Greedy when an earlier memo hits",
    );

    // Rebuilding static memo later with the same local key must stay TotalFit.
    rt.update(|s, tx| {
        s.static_ver += 1;
        tx.instant();
    });
    let (drew2, log2) = capture_para_justifies(|| rt.frame(1.0 / 60.0));
    assert!(drew2);
    assert_eq!(
        log2,
        vec![(PARA.to_owned(), ParaJustify::TotalFit)],
        "rebuilding static memo scope with same local key must stay TotalFit",
    );
}
