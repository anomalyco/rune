//! Unit tests for batched post-layout highlight geometry reads
//! (`Tx::read_highlights_after_layout` and `Tx::read_highlights_after_layout_with`).

use crate::runtime::count_span_box_queries;
use crate::{
    Color, Cx, El, Env, GrowthSpec, HighlightLayout, HighlightLayoutBatch, HighlightLayoutQuery, Runtime,
    ScrollSpec, TextEdit, TextHighlight, TextStyle, Tx, col, el, row, text, text_input,
};

fn font() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn approx(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

fn approx_rect(got: [f32; 4], want: [f32; 4], tol: f32, label: &str) {
    assert!(
        got.iter().zip(want).all(|(a, b)| (a - b).abs() <= tol),
        "{label}: got {got:?}, want {want:?} (tol {tol})"
    );
}

fn union_xywh(rects: &[[f32; 4]]) -> [f32; 4] {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for &[x, y, w, h] in rects {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + w);
        y1 = y1.max(y + h);
    }
    [x0, y0, x1 - x0, y1 - y0]
}

#[derive(Default)]
struct ListState {
    rows: Vec<(String, String, Vec<(usize, usize, String)>)>,
    header_h: f32,
    pre_rect: Option<Option<[f32; 4]>>,
    batches: Vec<HighlightLayoutBatch>,
    rev: usize,
}

fn make_row(id: usize, label: &str, key: &str) -> (String, String, Vec<(usize, usize, String)>) {
    let body = format!("row {id:02} {label}");
    let start = body.find(label).unwrap();
    (format!("r-{id}"), body, vec![(start, start + label.len(), key.to_owned())])
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let header = el().key("header").w_full().h(s.header_h);
    let content = col().key("content").w_full().children(s.rows.iter().map(|(rk, body, marks)| {
        let mut t = text(body.clone()).key(rk.as_str()).font(font()).w_full().h(20.0);
        for (a, b, mk) in marks {
            t = t.text_highlight(TextHighlight::new(*a..*b, Color::WHITE).key(mk.as_str()));
        }
        t
    }));
    let viewport = col()
        .key("scroll")
        .w(200.0)
        .h(80.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content);
    col().size(200.0, 200.0).children([header, viewport])
}

#[test]
fn size_budgets_are_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn reads_post_commit_and_post_scroll_including_offscreen_highlights() {
    let state = ListState {
        rows: (0..12).map(|i| make_row(i, "needle", &format!("m-{i}"))).collect(),
        header_h: 30.0,
        ..ListState::default()
    };
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Move header down by 20pt, add a brand-new row m-12, scroll down 60pt, and compare
    // pre-commit `read_layout` against post-layout `read_highlights_after_layout`.
    rt.update(|s, tx| {
        s.header_h = 50.0;
        s.rows.push(make_row(12, "needle", "m-12"));
        tx.scroll_to_instant("scroll", 0.0, 60.0);
        tx.read_layout("m-12", |s: &mut ListState, r, _| s.pre_rect = Some(r));
        tx.read_highlights_after_layout(
            "scroll",
            ["m-0", "m-3", "m-5", "m-12", "missing", ""],
            |s: &mut ListState, batch, tx| {
                s.batches.push(batch);
                tx.live_only();
            },
        );
    });
    rt.frame(0.0);

    assert_eq!(rt.state.pre_rect, Some(None), "read_layout runs pre-commit before m-12 exists");
    assert!(!rt.core().commit.dirty, "tx.live_only() must not mark next frame dirty");
    assert_eq!(rt.state.batches.len(), 1);

    let batch = &rt.state.batches[0];
    approx_rect(batch.viewport_rect.expect("viewport rect"), [0.0, 50.0, 200.0, 80.0], 0.01, "vp");
    assert!(approx(batch.scroll_offset[0], 0.0, 0.01));
    assert!(approx(batch.scroll_offset[1], 60.0, 0.01));
    // 13 rows * 20pt = 260pt; viewport = 80pt => max = 180pt.
    assert!(approx(batch.scroll_max[1], 180.0, 0.01));

    let m0 = batch.highlights[0].as_ref().expect("offscreen above highlight still returned");
    let m3 = batch.highlights[1].as_ref().expect("visible top highlight");
    let m5 = batch.highlights[2].as_ref().expect("visible mid highlight");
    let m12 = batch.highlights[3].as_ref().expect("offscreen below highlight still returned");
    assert!(batch.highlights[4].is_none(), "missing key -> None");
    assert!(batch.highlights[5].is_none(), "empty key -> None");

    // m-0 sits at content y 0..20, scrolled by 60 -> viewport y around -60..-40.
    assert!(m0.top() < -40.0 && m0.bottom() <= -40.0 + 0.5, "m0 above fold: {:?}", m0.viewport_rect);
    // m-3 sits at content y 60..80, scrolled by 60 -> viewport y around 0..20.
    assert!(m3.top() >= -0.5 && m3.bottom() <= 20.5, "m3 at viewport top: {:?}", m3.viewport_rect);
    // m-5 is 40pt below m-3.
    assert!(approx(m5.top() - m3.top(), 40.0, 0.5), "m5 vs m3 delta");
    // m-12 sits at content y 240..260, scrolled by 60 -> viewport y around 180..200 (below fold 80).
    assert!(m12.top() >= 180.0 - 0.5, "m12 below fold: {:?}", m12.viewport_rect);

    // Window rect == viewport rect shifted by viewport origin (0, 50).
    for (label, h) in [("m0", m0), ("m3", m3), ("m12", m12)] {
        approx_rect(
            h.window_rect,
            [h.viewport_rect[0], h.viewport_rect[1] + 50.0, h.viewport_rect[2], h.viewport_rect[3]],
            0.01,
            label,
        );
    }

    // `content_rect` recovers unscrolled scroll-content vertical position (for scrollbar ticks).
    let c0 = batch.content_rect(m0);
    let c12 = batch.content_rect(m12);
    assert!(c0[1] >= -0.5 && c0[1] < 20.0, "c0 content y: {c0:?}");
    assert!(approx(c12[1] - c0[1], 240.0, 0.5), "c12 - c0 content delta");

    // Matches `Tx::read_layout` on the settled frame.
    let m3_win = m3.window_rect;
    rt.state.pre_rect = None;
    rt.update(|_, tx| {
        tx.read_layout("m-3", |s: &mut ListState, r, tx| {
            s.pre_rect = Some(r);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    approx_rect(m3_win, rt.state.pre_rect.flatten().expect("settled m-3"), 0.01, "matches read_layout");
}

#[test]
fn wrapped_multiline_highlight_reports_lines_and_exact_union() {
    #[derive(Default)]
    struct WrapState {
        batch: Option<HighlightLayoutBatch>,
    }
    const BODY: &str = "intro alpha beta gamma delta epsilon zeta eta theta iota kappa outro";
    let start = BODY.find("alpha").unwrap();
    let end = BODY.find("kappa").unwrap() + "kappa".len();

    fn view(_: &WrapState, _: &mut Cx<WrapState>) -> El {
        let start = BODY.find("alpha").unwrap();
        let end = BODY.find("kappa").unwrap() + "kappa".len();
        let t = text(BODY)
            .key("para")
            .font(font())
            .wrap()
            .w_full()
            .text_highlight(TextHighlight::new(start..end, Color::WHITE).key("span"));
        col().size(120.0, 200.0).children([
            el().w_full().h(24.0),
            col().key("scroll").size(120.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(t),
        ])
    }

    let mut rt = Runtime::new(WrapState::default(), view, (120.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.read_highlights_after_layout("scroll", ["span"], |s: &mut WrapState, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let batch = rt.state.batch.as_ref().expect("batch delivered");
    let span = batch.highlights[0].as_ref().expect("wrapped span");
    assert!(span.lines.len() >= 2, "expected multi-line wrap, got {} lines", span.lines.len());
    approx_rect(span.viewport_rect, union_xywh(&span.lines), 0.01, "viewport union == lines union");
    let win_lines = batch.window_lines(span);
    approx_rect(span.window_rect, union_xywh(&win_lines), 0.01, "window union == window_lines union");
    assert_eq!(span.range, start..end);
}

#[test]
fn previous_key_anchor_tracks_surviving_highlight_across_rekey_and_range_edit() {
    let state = ListState {
        rows: vec![
            ("r-a".into(), "first line plain".into(), vec![]),
            ("r-b".into(), "second match word".into(), vec![(7, 12, "match-0".into())]),
        ],
        ..ListState::default()
    };
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Edit adds a new highlight in r-a ("match-0") and narrows r-b's highlight ("mat", 7..10),
    // re-keying r-b's highlight to "match-1" while keeping the same mounted NodeId + byte start 7.
    rt.update(|s, tx| {
        s.rows[0].2 = vec![(0, 5, "match-0".into())];
        s.rows[1].2 = vec![(7, 10, "match-1".into())];
        let query = HighlightLayoutQuery::new("scroll", ["match-0", "match-1"])
            .previous_key("match-0");
        tx.read_highlights_after_layout_with(query, |s: &mut ListState, batch, tx| {
            s.batches.push(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let b1 = &rt.state.batches[0];
    let anchor = b1.previous_anchor.as_ref().expect("pre-commit anchor captured");
    let anchor_node = anchor.node;
    assert_eq!(anchor.range, 7..12);
    assert_eq!(b1.matched_previous, Some(1), "old match-0 survived as new match-1");
    let h1 = b1.highlights[1].as_ref().unwrap();
    assert_eq!(h1.node, anchor_node);
    assert_eq!(h1.range, 7..10);
    assert!(h1.matches_anchor(anchor));

    // Now delete r-b's highlight: anchor is still captured pre-commit, but matched_previous is None.
    rt.update(|s, tx| {
        s.rows[1].2.clear();
        let query = HighlightLayoutQuery::new("scroll", ["match-0"])
            .previous_key("match-1");
        tx.read_highlights_after_layout_with(query, |s: &mut ListState, batch, tx| {
            s.batches.push(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let b2 = &rt.state.batches[1];
    assert_eq!(b2.previous_anchor.as_ref().map(|a| (a.node, a.range.clone())), Some((anchor_node, 7..10)));
    assert_eq!(b2.matched_previous, None);

    // Querying with a missing previous_key yields None/None.
    rt.update(|_, tx| {
        let query = HighlightLayoutQuery::new("scroll", ["match-0"])
            .previous_key_opt(Some("no-such-mark"));
        tx.read_highlights_after_layout_with(query, |s: &mut ListState, batch, tx| {
            s.batches.push(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let b3 = &rt.state.batches[2];
    assert_eq!(b3.previous_anchor, None);
    assert_eq!(b3.matched_previous, None);
}

#[test]
fn in_frame_button_handler_captures_anchor_pre_commit_and_applies_callback_next_frame() {
    #[derive(Default)]
    struct App {
        narrowed: bool,
        active: Option<usize>,
        matched_prev: Option<Option<usize>>,
        callback_scroll_seen: Option<f32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let btn = el().key("btn").size(80.0, 24.0).on_press(|s: &mut App, tx: &mut Tx| {
            s.narrowed = true;
            let query = HighlightLayoutQuery::new("scroll", ["m-0", "m-1", "m-2"])
                .previous_key("m-0");
            tx.read_highlights_after_layout_with(query, |s: &mut App, batch, tx| {
                s.matched_prev = Some(batch.matched_previous);
                s.active = batch.matched_previous;
                // Scroll mutation queued from callback applies on the NEXT frame.
                tx.scroll_to_instant("scroll", 0.0, 40.0);
                // Chained post-layout read also defers to the NEXT frame (no same-frame loop).
                tx.read_highlights_after_layout("scroll", ["m-1"], |s: &mut App, b2, tx| {
                    s.callback_scroll_seen = Some(b2.scroll_offset[1]);
                    tx.live_only();
                });
            });
        });
        let rows = (0..10).map(|i| {
            let mut t = text(format!("line {i} foo bar"))
                .key(format!("row-{i}"))
                .font(font())
                .w_full()
                .h(20.0);
            if !s.narrowed && i == 4 {
                t = t.text_highlight(TextHighlight::new(7..10, Color::WHITE).key("m-0"));
            } else if s.narrowed {
                if i == 1 {
                    t = t.text_highlight(TextHighlight::new(7..10, Color::WHITE).key("m-0"));
                } else if i == 4 {
                    t = t.text_highlight(TextHighlight::new(7..9, Color::WHITE).key("m-1"));
                } else if i == 8 {
                    t = t.text_highlight(TextHighlight::new(7..10, Color::WHITE).key("m-2"));
                }
            }
            t
        });
        let vp = col()
            .key("scroll")
            .size(180.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().children(rows));
        col().size(180.0, 120.0).children([btn, vp])
    }

    let mut rt = Runtime::new(App::default(), view, (180.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits_after_init = rt.core().commit.commits;

    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);

    // Exactly one commit for the button press (no synchronous second layout pass).
    assert_eq!(rt.core().commit.commits, commits_after_init + 1);
    assert_eq!(rt.state.matched_prev, Some(Some(1)));
    assert_eq!(rt.state.active, Some(1));
    assert_eq!(rt.state.callback_scroll_seen, None, "chained read must wait for next frame");
    assert!(rt.core().stale(), "callback mutation + scroll must keep runtime stale for next frame");

    // Next frame commits the state change, applies the scroll, and runs the chained read.
    rt.frame(0.0);
    assert_eq!(rt.core().commit.commits, commits_after_init + 2);
    assert_eq!(rt.state.callback_scroll_seen, Some(40.0));
    assert!(!rt.core().stale(), "after live_only chained read, runtime is clean");
}

#[test]
fn viewport_scoping_excludes_sibling_panes_exiting_nodes_and_above_overlays() {
    #[derive(Default)]
    struct Split {
        keep_second: bool,
        batch_a: Option<HighlightLayoutBatch>,
        batch_b: Option<HighlightLayoutBatch>,
        batch_horiz: Option<HighlightLayoutBatch>,
        batch_missing: Option<HighlightLayoutBatch>,
    }

    fn pane(key: &'static str, keep_second: bool, with_overlay: bool) -> El {
        let mut kids = vec![
            text("alpha match")
                .key("r0")
                .font(font())
                .w_full()
                .h(20.0)
                .text_highlight(TextHighlight::new(6..11, Color::WHITE).key("shared")),
        ];
        if keep_second {
            kids.push(
                text("beta match")
                    .key("r1")
                    .font(font())
                    .w_full()
                    .h(20.0)
                    .text_highlight(TextHighlight::new(5..10, Color::WHITE).key("leaving")),
            );
        }
        if with_overlay {
            kids.push(
                text("floating match")
                    .key("tip")
                    .above("r0", 4.0)
                    .font(font())
                    .text_highlight(TextHighlight::new(9..14, Color::WHITE).key("overlay-mark")),
            );
        }
        col()
            .key(key)
            .size(120.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().children(kids))
    }

    fn view(s: &Split, _: &mut Cx<Split>) -> El {
        let horiz = col()
            .key("horiz")
            .size(120.0, 40.0)
            .scroll_x()
            .child(
                text("wide match")
                    .font(font())
                    .w(240.0)
                    .h(20.0)
                    .text_highlight(TextHighlight::new(5..10, Color::WHITE).key("h-mark")),
            );
        col().size(260.0, 140.0).children([
            row().size(260.0, 80.0).children([
                pane("left", s.keep_second, true),
                pane("right", true, false),
            ]),
            horiz,
        ])
    }

    let mut rt = Runtime::new(Split { keep_second: true, ..Split::default() }, view, (260.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Animated removal of `r1` inside `left`: it is exiting on this commit, so `leaving` must be
    // excluded from `left`, while `right`'s `leaving` stays live and isolated.
    rt.update(|s, tx| {
        s.keep_second = false;
        tx.animated();
        tx.read_highlights_after_layout_with(
            HighlightLayoutQuery::new("left", ["shared", "r0/shared", "leaving", "overlay-mark"])
                .previous_key("shared"),
            |s: &mut Split, b, tx| { s.batch_a = Some(b); tx.live_only(); },
        );
        tx.read_highlights_after_layout_with(
            HighlightLayoutQuery::new("right", ["shared", "leaving"]).previous_key("shared"),
            |s: &mut Split, b, tx| { s.batch_b = Some(b); tx.live_only(); },
        );
        tx.read_highlights_after_layout("horiz", ["h-mark"], |s: &mut Split, b, tx| {
            s.batch_horiz = Some(b);
            tx.live_only();
        });
        tx.read_highlights_after_layout("nope", ["shared"], |s: &mut Split, b, tx| {
            s.batch_missing = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let a = rt.state.batch_a.as_ref().unwrap();
    let b = rt.state.batch_b.as_ref().unwrap();
    let a_shared = a.highlights[0].as_ref().expect("left shared");
    let a_scoped = a.highlights[1].as_ref().expect("left scoped r0/shared");
    let b_shared = b.highlights[0].as_ref().expect("right shared");
    assert_eq!(a_shared.node, a_scoped.node);
    assert_ne!(a_shared.node, b_shared.node, "panes must resolve their own highlight node");
    assert_eq!(a.previous_anchor.as_ref().unwrap().node, a_shared.node);
    assert_eq!(b.previous_anchor.as_ref().unwrap().node, b_shared.node);
    assert_eq!(a.matched_previous, Some(0));
    assert_eq!(b.matched_previous, Some(0));
    assert!(a_shared.window_rect[0] < 120.0);
    assert!(b_shared.window_rect[0] >= 120.0);
    assert!(approx(a_shared.viewport_rect[0], b_shared.viewport_rect[0], 0.5));
    assert!(a.highlights[2].is_none(), "exiting row highlight excluded");
    assert!(a.highlights[3].is_none(), "El::above overlay highlight excluded");
    assert!(b.highlights[1].is_some(), "right pane's live `leaving` unaffected");

    let h = rt.state.batch_horiz.as_ref().unwrap();
    assert_eq!(h.viewport_rect, None, "horizontal-only viewport is not a vertical scroll viewport");
    assert_eq!(h.highlights, vec![None]);

    let m = rt.state.batch_missing.as_ref().unwrap();
    assert_eq!(m.viewport_rect, None);
    assert_eq!(m.highlights, vec![None]);
}

#[test]
fn nested_horizontal_scroll_and_outer_vertical_scroll_preserve_relative_coords() {
    #[derive(Default)]
    struct Nested {
        batch: Option<HighlightLayoutBatch>,
    }

    fn view(_: &Nested, _: &mut Cx<Nested>) -> El {
        let code = col()
            .key("code-x")
            .size(160.0, 40.0)
            .scroll_x()
            .child(
                text("0123456789 target_word trailing text to overflow horizontally")
                    .font(font())
                    .w(400.0)
                    .h(20.0)
                    .text_highlight(TextHighlight::new(11..22, Color::WHITE).key("tok")),
            );
        let inner = col()
            .key("inner-y")
            .size(160.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().children([el().w_full().h(30.0), code, el().w_full().h(120.0)]));
        col()
            .key("outer-y")
            .size(180.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().children([el().w_full().h(50.0), inner, el().w_full().h(150.0)]))
    }

    let mut rt = Runtime::new(Nested::default(), view, (180.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_highlights_after_layout("inner-y", ["tok"], |s: &mut Nested, b, tx| {
            s.batch = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let base = rt.state.batch.take().unwrap();
    let base_tok = base.highlights[0].as_ref().unwrap();

    rt.update(|_, tx| {
        tx.scroll_to_instant("outer-y", 0.0, 25.0);
        tx.scroll_to_instant("inner-y", 0.0, 15.0);
        tx.scroll_to_instant("code-x", 40.0, 0.0);
        tx.read_highlights_after_layout("inner-y", ["tok"], |s: &mut Nested, b, tx| {
            s.batch = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let moved = rt.state.batch.take().unwrap();
    let moved_tok = moved.highlights[0].as_ref().unwrap();

    approx_rect(moved.viewport_rect.unwrap(), [0.0, 25.0, 160.0, 80.0], 0.01, "outer scrolled inner vp");
    assert!(approx(moved_tok.viewport_rect[0], base_tok.viewport_rect[0] - 40.0, 0.05));
    assert!(approx(moved_tok.viewport_rect[1], base_tok.viewport_rect[1] - 15.0, 0.05));
    assert!(approx(moved_tok.window_rect[1], base_tok.window_rect[1] - 40.0, 0.05));
}

#[test]
fn virtual_rows_resolves_newly_mounted_highlight_after_same_frame_scroll() {
    #[derive(Default)]
    struct Virt {
        batch: Option<HighlightLayoutBatch>,
    }

    fn view(_: &Virt, _: &mut Cx<Virt>) -> El {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            200,
            20.0,
            |_: &Virt, i| format!("vr-{i}").into(),
            |_: &Virt, i| {
                let mut t = text(format!("item {i:03} hit")).font(font()).w_full().h(20.0);
                if i == 0 || i == 150 {
                    t = t.text_highlight(TextHighlight::new(9..12, Color::WHITE).key(format!("vm-{i}")));
                }
                t
            },
        );
        col()
            .key("scroll")
            .size(180.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new(Virt::default(), view, (180.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Before scrolling: vm-0 is mounted, vm-150 is unmounted (virtualized out).
    rt.update(|_, tx| {
        tx.read_highlights_after_layout("scroll", ["vm-0", "vm-150"], |s: &mut Virt, b, tx| {
            s.batch = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let first = rt.state.batch.take().unwrap();
    assert!(first.highlights[0].is_some(), "vm-0 mounted at top");
    assert!(first.highlights[1].is_none(), "vm-150 unmounted at top");

    // Jump straight to row 150 (y = 3000) and read in the same transaction.
    rt.update(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 3000.0);
        tx.read_highlights_after_layout("scroll", ["vm-0", "vm-150"], |s: &mut Virt, b, tx| {
            s.batch = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let second = rt.state.batch.take().unwrap();
    assert!(second.highlights[0].is_none(), "vm-0 scrolled out and unmounted");
    let vm150 = second.highlights[1].as_ref().expect("vm-150 mounted by same-frame scroll");
    assert!(vm150.top() >= -1.0 && vm150.top() < 100.0, "vm-150 inside viewport: {:?}", vm150.viewport_rect);
}

#[test]
fn update_if_false_wakes_frame_without_rebuilding_and_scales_with_requested_keys() {
    let mut body = String::new();
    let mut marks = Vec::new();
    for i in 0..40 {
        if i > 0 {
            body.push(' ');
        }
        let start = body.len();
        body.push_str(&format!("w{i:02}"));
        let end = body.len();
        let key = if i == 2 || i == 37 { "dup".to_owned() } else { format!("k{i}") };
        marks.push((start, end, key));
    }

    let state = ListState {
        rows: vec![("doc".into(), body, marks)],
        ..ListState::default()
    };
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits_before = rt.core().commit.commits;

    // A normal commit without highlight reads does zero span-box queries.
    let ((), idle_q) = count_span_box_queries(|| {
        rt.update(|s, _| s.rev += 1);
        rt.frame(0.0);
    });
    assert_eq!(idle_q, 0, "no highlight read requested -> zero span-box queries");
    let commits_after_rev = rt.core().commit.commits;
    assert_eq!(commits_after_rev, commits_before + 1);

    // `update_if` returning false with only a highlight read still reports stale, does NOT rebuild
    // the view, deduplicates repeated keys, and queries only the 5 matching spans (not all 40).
    let (stale, read_q) = count_span_box_queries(|| {
        let stale = rt.update_if(|_, tx| {
            tx.read_highlights_after_layout(
                "scroll",
                ["k3", "k3", "k17", "k33", "dup", "absent"],
                |s: &mut ListState, batch, tx| {
                    s.batches.push(batch);
                    tx.live_only();
                },
            );
            false
        });
        rt.frame(0.0);
        stale
    });
    assert!(stale, "highlight read alone must wake a frame");
    assert_eq!(rt.core().commit.commits, commits_after_rev, "no view commit needed");
    assert_eq!(read_q, 5, "should query only 5 unique matching highlights (k3, k17, k33, 2x dup), got {read_q}");

    let batch = rt.state.batches.last().unwrap();
    assert_eq!(batch.highlights[0], batch.highlights[1], "duplicate selector returns identical layout");
    let dup: &HighlightLayout = batch.highlights[4].as_ref().expect("shared key resolved");
    assert_eq!(dup.lines.len(), 2, "two highlights sharing key `dup` both contribute line rects");
    assert!(batch.highlights[5].is_none());
}

#[test]
fn elided_and_empty_highlights_do_not_capture_anchors_or_report_geometry() {
    #[derive(Default)]
    struct Elide {
        batch: Option<HighlightLayoutBatch>,
    }

    const LONG: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";

    fn view(_: &Elide, _: &mut Cx<Elide>) -> El {
        let tail_start = LONG.find("omicron").unwrap();
        let tail_end = LONG.len();
        let t = text(LONG)
            .key("t")
            .font(font())
            .max_lines(1)
            .w(80.0)
            .h(20.0)
            .text_highlight(TextHighlight::new(tail_start..tail_end, Color::WHITE).key("cut"))
            .text_highlight(TextHighlight::new(2..2, Color::WHITE).key("empty"))
            .text_highlight(TextHighlight::new(0..5, Color::WHITE).key("head"));
        col()
            .key("scroll")
            .size(80.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(t)
    }

    let mut rt = Runtime::new(Elide::default(), view, (80.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        let q = HighlightLayoutQuery::new("scroll", ["cut", "empty", "head"]).previous_key("cut");
        tx.read_highlights_after_layout_with(q, |s: &mut Elide, b, tx| {
            s.batch = Some(b);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let b = rt.state.batch.as_ref().unwrap();
    assert_eq!(b.previous_anchor, None, "fully elided previous_key must not capture anchor");
    assert!(b.highlights[0].is_none(), "fully elided highlight -> None");
    assert!(b.highlights[1].is_none(), "empty highlight range -> None");
    assert!(b.highlights[2].is_some(), "visible head highlight resolves");
}

#[test]
fn previous_anchor_reports_pre_commit_rects_and_visibility_across_fold() {
    let state = ListState {
        rows: (0..12).map(|i| make_row(i, "needle", &format!("m-{i}"))).collect(),
        header_h: 30.0,
        ..ListState::default()
    };
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Scroll down 60pt so m-0 sits above fold (-60..-40), m-4 is on-screen (20..40), and m-9
    // sits below the 80pt viewport fold (120..140).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 60.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        for prev in ["m-0", "m-4", "m-9"] {
            let q = HighlightLayoutQuery::new("scroll", ["m-0", "m-4", "m-9"]).previous_key(prev);
            tx.read_highlights_after_layout_with(q, |s: &mut ListState, batch, tx| {
                s.batches.push(batch);
                tx.live_only();
            });
        }
    });
    rt.frame(0.0);

    assert_eq!(rt.state.batches.len(), 3);
    for (idx, expect_visible, label) in [(0, false, "above"), (1, true, "on-screen"), (2, false, "below")] {
        let batch = &rt.state.batches[idx];
        let hl = batch.highlights[idx].as_ref().expect(label);
        let anchor = batch.previous_anchor.as_ref().expect(label);
        assert_eq!(anchor.node, hl.node, "{label} node");
        assert_eq!(anchor.range, hl.range, "{label} range");
        assert_eq!(anchor.visible, expect_visible, "{label} visible");
        assert_eq!(anchor.is_visible(), expect_visible, "{label} is_visible");
        approx_rect(anchor.viewport_rect.expect(label), hl.viewport_rect, 0.01, label);
        approx_rect(anchor.window_rect.expect(label), hl.window_rect, 0.01, label);
        assert!(approx(anchor.top().unwrap(), hl.top(), 0.01), "{label} top");
        assert!(approx(anchor.bottom().unwrap(), hl.bottom(), 0.01), "{label} bottom");
    }

    let above = rt.state.batches[0].previous_anchor.as_ref().unwrap();
    let on_screen = rt.state.batches[1].previous_anchor.as_ref().unwrap();
    let below = rt.state.batches[2].previous_anchor.as_ref().unwrap();
    assert!(above.bottom().unwrap() <= -40.0 + 0.5, "m-0 above fold: {:?}", above.viewport_rect);
    assert!(on_screen.top().unwrap() >= 20.0 - 0.5 && on_screen.bottom().unwrap() <= 40.5);
    assert!(below.top().unwrap() >= 120.0 - 0.5, "m-9 below fold: {:?}", below.viewport_rect);
    assert!(approx(on_screen.window_rect.unwrap()[1], on_screen.viewport_rect.unwrap()[1] + 30.0, 0.01));
}

#[test]
fn previous_anchor_visibility_uses_pre_commit_viewport_on_same_commit_find_bar_shrink() {
    #[derive(Default)]
    struct FindBar { open: bool, batches: Vec<HighlightLayoutBatch> }

    fn view(s: &FindBar, _: &mut Cx<FindBar>) -> El {
        let vp_h = if s.open { 160.0 } else { 200.0 };
        let content = col().w_full().children([
            el().w_full().h(185.0),
            text("bottom needle").key("row-btm").font(TextStyle::new(12.0, 400.0).lh(15.0)).w_full().h(15.0)
                .text_highlight(TextHighlight::new(7..13, Color::WHITE).key("m-btm")),
            el().w_full().h(40.0),
        ]);
        let mut kids = vec![col().key("scroll").size(200.0, vp_h).scroll(ScrollSpec { stick_bottom: false }).child(content)];
        if s.open { kids.push(el().key("find-bar").size(200.0, 40.0)); }
        col().size(200.0, 200.0).children(kids)
    }

    let mut rt = Runtime::new(FindBar::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Open the 40pt Find bar in the same commit as the highlight read: viewport shrinks from
    // 200pt to 160pt post-commit, yet `m-btm` (y = 185..200) was visible pre-commit.
    rt.update(|s, tx| {
        s.open = true;
        let q = HighlightLayoutQuery::new("scroll", ["m-btm"]).previous_key("m-btm");
        tx.read_highlights_after_layout_with(q, |s: &mut FindBar, b, tx| { s.batches.push(b); tx.live_only(); });
    });
    rt.frame(0.0);

    let b0 = &rt.state.batches[0];
    approx_rect(b0.viewport_rect.expect("shrunk viewport"), [0.0, 0.0, 200.0, 160.0], 0.01, "shrunk vp");
    let post = b0.highlights[0].as_ref().expect("post-commit m-btm");
    assert!(post.top() >= 184.0 && post.bottom() <= 200.5, "m-btm sits in 185..200: {:?}", post.viewport_rect);
    let pre = b0.previous_anchor.as_ref().expect("pre-commit anchor");
    assert!(pre.visible && pre.is_visible(), "pre-commit 200pt viewport contained y=185..200: {pre:?}");
    approx_rect(pre.viewport_rect.unwrap(), post.viewport_rect, 0.01, "pre viewport_rect");
    approx_rect(pre.window_rect.unwrap(), post.window_rect, 0.01, "pre window_rect");

    // Once the 160pt viewport is settled pre-commit, the same y = 185..200 highlight is offscreen.
    rt.update(|_, tx| {
        let q = HighlightLayoutQuery::new("scroll", ["m-btm"]).previous_key("m-btm");
        tx.read_highlights_after_layout_with(q, |s: &mut FindBar, b, tx| { s.batches.push(b); tx.live_only(); });
    });
    rt.frame(0.0);

    let after = rt.state.batches[1].previous_anchor.as_ref().expect("post-shrink anchor");
    assert!(!after.visible && !after.is_visible(), "160pt pre-commit viewport excludes y=185..200: {after:?}");
}

#[test]
fn previous_anchor_unions_partially_scrolled_wrapped_match_and_handles_collapsed_caret() {
    #[derive(Default)]
    struct WrapCaret { batches: Vec<HighlightLayoutBatch> }
    const BODY: &str = "intro alpha beta gamma delta epsilon zeta eta theta iota kappa outro";

    fn view(_: &WrapCaret, _: &mut Cx<WrapCaret>) -> El {
        let start = BODY.find("alpha").unwrap();
        let end = BODY.find("kappa").unwrap() + "kappa".len();
        let caret_row = text("caret target").key("caret-row").font(font()).w_full().h(20.0)
            .text_highlight(TextHighlight::caret(5, Color::WHITE).key("caret"));
        let para = text(BODY).key("para").font(font()).wrap().w_full()
            .text_highlight(TextHighlight::new(start..end, Color::WHITE).key("wrap"));
        let content = col().w_full().children([caret_row, para, el().w_full().h(160.0)]);
        col().size(120.0, 120.0).children([
            el().w_full().h(20.0),
            col().key("scroll").size(120.0, 80.0).scroll(ScrollSpec { stick_bottom: false }).child(content),
        ])
    }

    let mut rt = Runtime::new(WrapCaret::default(), view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        let q = HighlightLayoutQuery::new("scroll", ["caret", "wrap"]).previous_key("caret");
        tx.read_highlights_after_layout_with(q, |s: &mut WrapCaret, b, tx| { s.batches.push(b); tx.live_only(); });
    });
    rt.frame(0.0);

    let b0 = &rt.state.batches[0];
    let caret_hl = b0.highlights[0].as_ref().expect("caret layout");
    let wrap_hl = b0.highlights[1].as_ref().expect("wrapped layout");
    assert!(wrap_hl.lines.len() >= 2, "expected multi-line wrap, got {} lines", wrap_hl.lines.len());
    let caret_anchor = b0.previous_anchor.as_ref().expect("on-screen caret anchor");
    assert_eq!(caret_anchor.range, 5..5);
    assert!(caret_anchor.visible && caret_anchor.is_visible());
    approx_rect(caret_anchor.viewport_rect.unwrap(), caret_hl.viewport_rect, 0.01, "caret viewport_rect");
    approx_rect(caret_anchor.window_rect.unwrap(), caret_hl.window_rect, 0.01, "caret window_rect");

    // Scroll past caret_row and the first line of `wrap` so `wrap` straddles the top viewport edge.
    let first_line_bottom = wrap_hl.lines[0][1] + wrap_hl.lines[0][3];
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, first_line_bottom + 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        for prev in ["wrap", "caret"] {
            let q = HighlightLayoutQuery::new("scroll", ["caret", "wrap"]).previous_key(prev);
            tx.read_highlights_after_layout_with(q, |s: &mut WrapCaret, b, tx| { s.batches.push(b); tx.live_only(); });
        }
    });
    rt.frame(0.0);

    let wrap_scrolled = rt.state.batches[1].highlights[1].as_ref().expect("scrolled wrap");
    let wrap_anchor = rt.state.batches[1].previous_anchor.as_ref().expect("scrolled wrap anchor");
    assert!(wrap_anchor.top().unwrap() < 0.0 && wrap_anchor.bottom().unwrap() > 0.0, "straddles top fold: {:?}", wrap_anchor.viewport_rect);
    assert!(wrap_anchor.visible, "partially scrolled wrapped match must stay visible");
    approx_rect(wrap_anchor.viewport_rect.unwrap(), wrap_scrolled.viewport_rect, 0.01, "wrap union viewport_rect");
    approx_rect(wrap_anchor.window_rect.unwrap(), wrap_scrolled.window_rect, 0.01, "wrap union window_rect");

    let caret_off = rt.state.batches[2].previous_anchor.as_ref().expect("offscreen caret anchor");
    assert!(!caret_off.visible && caret_off.bottom().unwrap() <= 0.0, "scrolled-above caret: {caret_off:?}");

    // Zero-width collapsed caret boundary semantics (`w == 0.0 && h > 0.0`) and empty viewports.
    for (rect, vp, want) in [
        ([0.0, 10.0, 0.0, 16.0], (200.0, 80.0), true),
        ([200.0, 10.0, 0.0, 16.0], (200.0, 80.0), true),
        ([-0.5, 10.0, 0.0, 16.0], (200.0, 80.0), false),
        ([200.5, 10.0, 0.0, 16.0], (200.0, 80.0), false),
        ([10.0, -16.0, 0.0, 16.0], (200.0, 80.0), false),
        ([10.0, 80.0, 0.0, 16.0], (200.0, 80.0), false),
        ([10.0, 10.0, 0.0, 0.0], (200.0, 80.0), false),
        ([10.0, 10.0, 20.0, 16.0], (0.0, 80.0), false),
        ([10.0, 10.0, 20.0, 16.0], (200.0, 0.0), false),
    ] {
        assert_eq!(super::rect_visible_in_viewport(rect, vp.0, vp.1), want, "rect={rect:?} vp={vp:?}");
    }
}

#[test]
fn previous_anchor_applies_single_line_text_input_horizontal_scroll() {
    struct SingleLine { edit: TextEdit, batches: Vec<HighlightLayoutBatch> }
    let body = format!("head_hit {} tail_hit", "abcdefghij".repeat(12));
    let tail_end = body.len();

    fn view(s: &SingleLine, _: &mut Cx<SingleLine>) -> El {
        let tail_start = s.edit.text.rfind("tail_hit").unwrap();
        let tail_end = s.edit.text.len();
        let field = text_input(&s.edit, font()).key("field").single_line().size(180.0, 28.0)
            .on_edit(|s: &mut SingleLine| &mut s.edit)
            .text_highlight(TextHighlight::new(0..8, Color::WHITE).key("head"))
            .text_highlight(TextHighlight::new(tail_start..tail_end, Color::WHITE).key("tail"))
            .text_highlight(TextHighlight::caret(tail_end, Color::WHITE).key("end-caret"));
        let vp = col().key("scroll").size(200.0, 80.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().children([field, el().w_full().h(120.0)]));
        col().size(240.0, 120.0).children([
            el().w_full().h(20.0),
            row().size(240.0, 80.0).children([el().size(20.0, 80.0), vp]),
        ])
    }

    let mut edit = TextEdit::new(body);
    edit.focused = true;
    edit.set_caret(tail_end);
    let mut rt = Runtime::new(SingleLine { edit, batches: Vec::new() }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    let scroll_x = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().single_line_scroll;
    assert!(scroll_x > 200.0, "expected single-line horizontal scroll > 200pt, got {scroll_x}");

    rt.update(|_, tx| {
        for prev in ["head", "tail", "end-caret"] {
            let q = HighlightLayoutQuery::new("scroll", ["head", "tail", "end-caret"]).previous_key(prev);
            tx.read_highlights_after_layout_with(q, |s: &mut SingleLine, b, tx| { s.batches.push(b); tx.live_only(); });
        }
    });
    rt.frame(0.0);

    let head_hl = rt.state.batches[0].highlights[0].as_ref().expect("head layout");
    let head = rt.state.batches[0].previous_anchor.as_ref().expect("head anchor");
    let hv = head.viewport_rect.expect("head viewport_rect");
    assert!(!head.visible && !head.is_visible() && hv[0] + hv[2] < 0.0, "head scrolled left: {hv:?}");
    approx_rect(hv, head_hl.viewport_rect, 0.01, "head viewport_rect");
    approx_rect(head.window_rect.unwrap(), head_hl.window_rect, 0.01, "head window_rect");

    let tail_hl = rt.state.batches[1].highlights[1].as_ref().expect("tail layout");
    let tail = rt.state.batches[1].previous_anchor.as_ref().expect("tail anchor");
    let tv = tail.viewport_rect.expect("tail viewport_rect");
    let tw = tail.window_rect.expect("tail window_rect");
    assert!(tail.visible && tail.is_visible(), "scrolled tail must be visible: {tv:?}");
    assert!(tv[0] >= -1.0 && tv[0] + tv[2] <= 200.5, "scrolled tail inside viewport: {tv:?}");
    approx_rect(tv, tail_hl.viewport_rect, 0.01, "tail viewport_rect");
    approx_rect(tw, tail_hl.window_rect, 0.01, "tail window_rect");
    approx_rect(tw, [tv[0] + 20.0, tv[1] + 20.0, tv[2], tv[3]], 0.01, "tail window vs viewport");

    let caret_hl = rt.state.batches[2].highlights[2].as_ref().expect("caret layout");
    let caret = rt.state.batches[2].previous_anchor.as_ref().expect("caret anchor");
    let cv = caret.viewport_rect.expect("caret viewport_rect");
    assert!(caret.visible && caret.is_visible(), "scrolled end caret must stay visible: {cv:?}");
    approx_rect(cv, caret_hl.viewport_rect, 0.01, "caret viewport_rect");
    assert!((cv[0] - (tv[0] + tv[2])).abs() <= 4.0, "end caret ({cv:?}) aligns with scrolled tail ({tv:?})");
}