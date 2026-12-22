//! Tests for range-scoped text tooltips (`El::text_help`, `El::text_helps`, `TextHelp`).

use super::Runtime;
use crate::{
    Cx, Direction, El, Env, InlineIcon, Key, KeyEvent, Link, Mods, PositionedText, ScrollSpec,
    Side, Span, TextCase, TextEdit, TextHelp, TextStyle, col, el, positioned_text, rich, text,
    text_input,
};

const DOT: crate::Icon = crate::Icon {
    name: "dot",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" fill="currentColor"/>"#,
};

/// Moves the pointer to `(x, y)`, rests past `rt.help_delay`, and returns the shown tooltip.
fn rest<S>(rt: &mut Runtime<S>, x: f32, y: f32) -> Option<(String, [f32; 4])> {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(rt.help_delay + 0.1);
    rt.help_tooltip().map(|(t, r)| (t.to_owned(), r))
}

fn node_by_key<S>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

fn mid(r: [f32; 4]) -> (f32, f32) {
    ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
}

#[test]
fn range_tooltip_anchors_to_range_box_not_whole_paragraph_and_scales() {
    fn view(scale: &f32, _: &mut Cx<f32>) -> El {
        let body = "AAAA BBBB CCCC DDDD";
        let label = rich(body, vec![Span::new(5, 9).color(crate::Color::WHITE)])
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .text_help(5..9, "Diagnostic on BBBB");
        el().w_full()
            .h_full()
            .child(el().pin(Some(20.0), Some(20.0), None, None).scale(*scale).child(label))
    }

    for k in [1.0_f32, 1.6] {
        let mut rt = Runtime::new(k, view, (500.0, 300.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.tree.has_text_help, "zoom {k}: has_text_help flag must be set");

        let i = node_by_key(&rt, "doc");
        let whole = rt.drawn_box(i);
        let boxes = rt.core().text_help_boxes(i, whole);
        assert_eq!(boxes.len(), 1, "zoom {k}: expected one box, got {boxes:?}");
        let b = boxes[0].1;
        assert!(
            b[0] > whole[0] && b[2] < whole[2],
            "zoom {k}: range box {b:?} must sit strictly inside paragraph box {whole:?}"
        );

        // Outside the range (over AAAA): no tooltip.
        assert!(
            rest(&mut rt, whole[0] + 4.0, (b[1] + b[3]) * 0.5).is_none(),
            "zoom {k}: hovering outside text_help range shows no tooltip"
        );

        // Inside the range (over BBBB): tooltip anchors tightly to `b`.
        let (mx, my) = mid(b);
        let (tip, r) = rest(&mut rt, mx, my).expect("tooltip on range");
        assert_eq!(tip, "Diagnostic on BBBB");
        let anchor = rt.pointer.help.drawn.as_ref().expect("drawn tooltip").anchor;
        assert!(
            anchor.iter().zip(b).all(|(a, e)| (a - e).abs() < 0.05),
            "zoom {k}: anchor {anchor:?} must match range box {b:?}, not paragraph {whole:?}"
        );
        assert!(
            r[1] >= b[3] && r[0] < b[2] && r[0] + r[2] > b[0],
            "zoom {k}: tip {r:?} must sit under range box {b:?}"
        );

        // `update_help` reuses clipped `help_hits` with zero extra span layout queries.
        let ((), queries) = crate::runtime::count_span_box_queries(|| rt.core_mut().update_help());
        assert_eq!(queries, 0, "zoom {k}: update_help should reuse clipped help_hits");

        // Leaving hides the tooltip.
        assert!(rest(&mut rt, 460.0, 260.0).is_none(), "zoom {k}: leaving hides tooltip");
    }
}

#[test]
fn coexists_with_links_without_blocking_clicks_hover_or_cursor() {
    #[derive(Default)]
    struct S {
        clicked: Vec<String>,
        hovered: Vec<Option<String>>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let label = text("plain alpha beta gamma")
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .selectable(true)
            // alpha (6..11): link without Link::help, overlapped by text_help
            .link(Link::new(6..11, "alpha"))
            .text_help(6..11, "Full URL: https://example.com/alpha")
            // beta (12..16): link WITH Link::help, overridden by overlapping text_help
            .link(Link::new(12..16, "beta").help("Default beta tip"))
            .text_help(12..16, "Override beta tip")
            // gamma (17..22): link WITH Link::help, no text_help overlap
            .link(Link::new(17..22, "gamma").help("Gamma link tip"))
            .on_link(|s: &mut S, id, _| s.clicked.push(id.to_owned()))
            .on_link_hover(|s: &mut S, id, _, _| s.hovered.push(id.map(str::to_owned)));
        el().w_full()
            .h_full()
            .child(el().pin(Some(10.0), Some(10.0), None, None).child(label))
    }

    let mut rt = Runtime::new(S::default(), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let i = node_by_key(&rt, "doc");
    let link_boxes = rt.link_boxes(i, rt.drawn_box(i));
    let alpha = link_boxes.iter().find(|(k, _)| *k == 0).unwrap().1;
    let beta = link_boxes.iter().find(|(k, _)| *k == 1).unwrap().1;
    let gamma = link_boxes.iter().find(|(k, _)| *k == 2).unwrap().1;

    // Hovering alpha shows text_help, fires on_link_hover, and keeps pointer cursor.
    let (ax, ay) = mid(alpha);
    let (tip, _) = rest(&mut rt, ax, ay).expect("alpha text_help");
    assert_eq!(tip, "Full URL: https://example.com/alpha");
    assert_eq!(rt.state.hovered.last().and_then(|v| v.as_deref()), Some("alpha"));
    assert_eq!(rt.cursor(), crate::el::Cursor::Pointer);

    // Clicking alpha activates on_link and dismisses the tooltip.
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    assert!(rt.help_tooltip().is_none(), "press dismisses open text_help tooltip");
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked, ["alpha"]);

    // Hovering beta shows overriding text_help and still activates the link on click.
    let (bx, by) = mid(beta);
    let (tip, _) = rest(&mut rt, bx, by).expect("beta override text_help");
    assert_eq!(tip, "Override beta tip");
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked, ["alpha", "beta"]);

    // Non-overlapping gamma keeps its own Link::help.
    let (gx, gy) = mid(gamma);
    let (tip, _) = rest(&mut rt, gx, gy).expect("gamma Link::help");
    assert_eq!(tip, "Gamma link tip");
}

#[test]
fn drag_selection_works_across_text_help_and_suppresses_tooltips_while_captured() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let label = text("hello annotated world")
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .selectable(true)
            .text_help(0..5, "Greeting")
            .text_help(6..15, "Annotated word");
        el().w_full()
            .h_full()
            .child(el().pin(Some(12.0), Some(12.0), None, None).child(label))
    }

    let mut rt = Runtime::new((), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let i = node_by_key(&rt, "doc");
    let boxes = rt.core().text_help_boxes(i, rt.drawn_box(i));
    let b0 = boxes.iter().find(|(k, _)| *k == 0).unwrap().1;
    let b1 = boxes.iter().find(|(k, _)| *k == 1).unwrap().1;
    let y = (b0[1] + b0[3]) * 0.5;

    // Open tooltip on first range, then drag across into second range.
    assert_eq!(rest(&mut rt, b0[0] + 2.0, y).map(|(t, _)| t).as_deref(), Some("Greeting"));
    rt.pointer_down(b0[0] + 1.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.help_tooltip().is_none(), "mouse-down dismisses tooltip");

    rt.pointer_move(b1[2] - 1.0, y);
    rt.frame(1.0 / 60.0);
    rt.frame(rt.help_delay + 0.2);
    assert!(rt.help_tooltip().is_none(), "dragging across another text_help must not open a tooltip");

    rt.pointer_up(b1[2] - 1.0, y);
    rt.frame(1.0 / 60.0);
    let sel = rt.selected_text().unwrap_or_default();
    assert!(
        sel.contains("annotated") || sel.contains("ello"),
        "drag selection across text_help must succeed, got {sel:?}"
    );
}

#[test]
fn precedence_fallback_element_help_overlapping_ranges_and_inline_icon() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let icon = InlineIcon::glyph(&DOT).size(14.0).gap(4.0).label("Info").help("Icon tip");
        let label = text("AAAA BBBB CCCC")
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .help("Paragraph fallback")
            .inline_icon(5, icon)
            .text_help(0..14, "Outer range")
            .text_help(5..9, "Inner range");
        // Separate element with partial range + fallback help.
        let partial = text("LEFT RIGHT")
            .key("partial")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .help("Whole line fallback")
            .text_help(0..4, "Left only");
        el().w_full()
            .h_full()
            .child(el().pin(Some(10.0), Some(10.0), None, None).child(label))
            .child(el().pin(Some(10.0), Some(70.0), None, None).child(partial))
    }

    let mut rt = Runtime::new((), view, (420.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = node_by_key(&rt, "doc");
    let e = rt.drawn_box(i);
    let help_boxes = rt.core().text_help_boxes(i, e);
    let inner = help_boxes.iter().find(|(k, _)| *k == 1).unwrap().1;
    let icon_box = rt.core().inline_icon_boxes(i, e)[0].1;

    // Later overlapping text_help wins over earlier overlapping text_help.
    assert_eq!(rest(&mut rt, (inner[0] + inner[2]) * 0.5, (inner[1] + inner[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Inner range"));
    // Earlier range shows outside the inner range.
    assert_eq!(rest(&mut rt, e[0] + 4.0, (e[1] + e[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Outer range"));
    // InlineIcon::help wins over text_help on the icon square.
    assert_eq!(rest(&mut rt, (icon_box[0] + icon_box[2]) * 0.5, (icon_box[1] + icon_box[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Icon tip"));

    // Outside any text_help range falls back to El::help anchored to the element box.
    let p = node_by_key(&rt, "partial");
    let pe = rt.drawn_box(p);
    let left_box = rt.core().text_help_boxes(p, pe)[0].1;
    assert_eq!(rest(&mut rt, (left_box[0] + left_box[2]) * 0.5, (left_box[1] + left_box[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Left only"));
    let (fb, fb_rect) = rest(&mut rt, pe[2] - 6.0, (pe[1] + pe[3]) * 0.5).expect("fallback El::help");
    assert_eq!(fb, "Whole line fallback");
    assert!(fb_rect[1] >= pe[3], "fallback tooltip {fb_rect:?} sits under whole element {pe:?}");
}

#[test]
fn wrapped_multiline_range_hits_every_line_and_anchors_to_union() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = "lead alpha_long_token beta_long_token gamma_long_token tail";
        let start = body.find("alpha_long_token").unwrap();
        let end = body.find(" tail").unwrap();
        let label = text(body)
            .key("wrap")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .wrap()
            .w(160.0)
            .text_help(start..end, "Multi-line annotation");
        el().w_full()
            .h_full()
            .child(el().pin(Some(10.0), Some(10.0), None, None).w(160.0).child(label))
    }

    let mut rt = Runtime::new((), view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let i = node_by_key(&rt, "wrap");
    let boxes: Vec<[f32; 4]> = rt.core().text_help_boxes(i, rt.drawn_box(i)).into_iter().map(|(_, r)| r).collect();
    assert!(boxes.len() >= 2, "expected wrapped range to span >= 2 line boxes, got {boxes:?}");
    let union = boxes
        .iter()
        .copied()
        .reduce(|u, r| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])])
        .unwrap();

    for b in &boxes {
        assert!(rest(&mut rt, 290.0, 280.0).is_none());
        let (mx, my) = mid(*b);
        let (tip, _) = rest(&mut rt, mx, my).expect("wrapped line shows tooltip");
        assert_eq!(tip, "Multi-line annotation");
        let anchor = rt.pointer.help.drawn.as_ref().expect("drawn").anchor;
        assert!(
            anchor.iter().zip(union).all(|(a, e)| (a - e).abs() < 0.05),
            "anchor {anchor:?} must match line-box union {union:?}"
        );
    }
}

#[test]
fn scroll_viewport_clips_native_help_regions_and_drawn_tooltips_and_handles_cover() {
    #[derive(Default)]
    struct S {
        cover: bool,
        modal: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut lines = String::new();
        let mut helps = Vec::new();
        for idx in 0..8 {
            if idx > 0 {
                lines.push('\n');
            }
            let start = lines.len();
            lines.push_str(&format!("line-{idx} payload"));
            helps.push(TextHelp::new(start..start + 6, format!("Tip {idx}")));
        }
        let doc = text(lines)
            .key("doc")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .w(180.0)
            .text_helps(helps);
        let scroller = col()
            .key("sc")
            .size(200.0, 50.0)
            .scroll(ScrollSpec::default())
            .child(doc);
        let mut root = el()
            .w_full()
            .h_full()
            .child(el().pin(Some(20.0), Some(20.0), None, None).child(scroller));
        if s.cover {
            root = root.child(
                el().key("cover")
                    .pin(Some(20.0), Some(20.0), None, None)
                    .size(200.0, 30.0)
                    .on_press(|_: &mut S| {}),
            );
        }
        if s.modal {
            root = root.child(
                el().key("sheet")
                    .pin(Some(180.0), Some(180.0), None, None)
                    .size(60.0, 40.0)
                    .modal(false, |_: &mut S| {}),
            );
        }
        root
    }

    // Native macOS region clipping against viewport [20, 20, 220, 70].
    let mut rt = Runtime::new(S::default(), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.pointer.help.native = true;
    rt.frame(0.0);
    let regions = rt.help_regions().to_vec();
    assert!(!regions.is_empty(), "visible scroll lines must register native help regions");
    assert!(regions.iter().any(|(_, t)| t == "Tip 0"), "line 0 is visible: {regions:?}");
    assert!(regions.iter().all(|(_, t)| t != "Tip 6" && t != "Tip 7"), "off-screen lines must be clipped out: {regions:?}");
    for (r, label) in &regions {
        assert!(
            r[1] >= 19.9 && r[3] <= 70.1 && r[3] > r[1],
            "native region {label} {r:?} must stay clipped inside viewport y=20..70"
        );
    }
    // Line 2 spans y=60..80 unclipped -> clipped to y=60..70.
    let tip2 = regions.iter().find(|(_, t)| t == "Tip 2").expect("partially visible line 2");
    assert!((tip2.0[3] - 70.0).abs() < 0.5, "line 2 bottom should clip to 70.0, got {:?}", tip2.0);

    // Drawn tooltip on partially clipped line 2 anchors to the clipped visible rect (y <= 70).
    rt.pointer.help.native = false;
    rt.frame(1.0 / 60.0);
    let (t2x, t2y) = mid(tip2.0);
    let (got, _) = rest(&mut rt, t2x, t2y).expect("visible part of line 2 opens tooltip");
    assert_eq!(got, "Tip 2");
    let anchor = rt.pointer.help.drawn.as_ref().expect("drawn").anchor;
    assert!(anchor[3] <= 70.1, "drawn anchor {anchor:?} must be clipped to scroll viewport bottom 70");
    // Just below the viewport clip (where line 2 would draw if unclipped): no tooltip.
    assert!(rest(&mut rt, t2x, 75.0).is_none(), "clipped-out pixels below scroll viewport must not show tooltip");

    // Scroll down so line 6 enters the viewport and line 0 scrolls out.
    rt.update(|_, tx| {
        tx.scroll_to("sc", 0.0, 100.0);
        tx.instant();
    });
    rt.pointer.help.native = true;
    rt.frame(1.0);
    let after: Vec<&str> = rt.help_regions().iter().map(|(_, t)| t.as_str()).collect();
    assert!(!after.contains(&"Tip 0"), "line 0 scrolled out: {after:?}");
    assert!(after.contains(&"Tip 6"), "line 6 scrolled into view: {after:?}");

    // Cover occludes overlapping native regions; modal hides all background regions.
    let mut covered = Runtime::new(S { cover: true, modal: false }, view, (320.0, 260.0), Env::new(true, 1.0));
    covered.pointer.help.native = true;
    covered.frame(0.0);
    assert!(covered.help_regions().iter().all(|(_, t)| t != "Tip 0"), "covered line 0 must be excluded");
    assert!(covered.help_regions().iter().any(|(_, t)| t == "Tip 2"), "uncovered line 2 stays");

    let mut modal_rt = Runtime::new(S { cover: false, modal: true }, view, (320.0, 260.0), Env::new(true, 1.0));
    modal_rt.pointer.help.native = true;
    modal_rt.frame(0.0);
    assert!(modal_rt.help_regions().is_empty(), "modal suppresses all background text_help regions");
}

#[test]
fn remaps_through_text_case_bidi_isolates_and_elision() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Turkish capital I with dot above: "İ" is 2 UTF-8 bytes, lowercases to "i\u{307}" (3 bytes).
        let cased = text("İ target")
            .key("cased")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .text_case(TextCase::Lowercase)
            .text_help("İ ".len().."İ target".len(), "After expanding char");

        // Bidi isolate inserts LRI (3B) + PDI (3B) around "npm" (4..7), shifting "now" (8..11) -> 14..17.
        let isolated = text("run npm now")
            .key("iso")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .isolate(4..7, Direction::Ltr)
            .text_help(8..11, "After isolate");

        // End truncation: head word stays visible, tail word is completely cut.
        let body_end = "HEAD middle_padding_words_here TAIL";
        let end_tail = body_end.find("TAIL").unwrap();
        let trunc_end = text(body_end)
            .key("trunc_end")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .w(90.0)
            .truncate()
            .text_help(0..4, "Head tip")
            .text_help(end_tail..end_tail + 4, "Tail tip");

        // Middle truncation: both HEAD and TAIL survive around "…", middle word is cut.
        let body_mid = "HEAD middle_padding_words_here_to_elide TAIL";
        let tail_start = body_mid.find("TAIL").unwrap();
        let mid_start = body_mid.find("padding").unwrap();
        let trunc_mid = text(body_mid)
            .key("trunc_mid")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .w(120.0)
            .truncate_middle()
            .text_help(mid_start..mid_start + 7, "Hidden middle")
            .text_help(tail_start..tail_start + 4, "Visible tail");

        col()
            .w_full()
            .h_full()
            .gap(16.0)
            .child(cased)
            .child(isolated)
            .child(trunc_end)
            .child(trunc_mid)
    }

    let mut rt = Runtime::new((), view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. text_case
    let ci = node_by_key(&rt, "cased");
    let cspec = rt.tree.nodes[ci].text_spec().unwrap();
    assert_eq!(cspec.content, "i\u{307} target");
    assert_eq!(cspec.cold.helps[0].range(), 4..10);
    let cb = rt.core().text_help_boxes(ci, rt.drawn_box(ci))[0].1;
    assert_eq!(rest(&mut rt, (cb[0] + cb[2]) * 0.5, (cb[1] + cb[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("After expanding char"));

    // 2. bidi isolate
    let ii = node_by_key(&rt, "iso");
    let ispec = rt.tree.nodes[ii].text_spec().unwrap();
    assert_eq!(ispec.cold.helps[0].range(), 14..17);
    let ib = rt.core().text_help_boxes(ii, rt.drawn_box(ii))[0].1;
    assert_eq!(rest(&mut rt, (ib[0] + ib[2]) * 0.5, (ib[1] + ib[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("After isolate"));

    // 3. end elision
    let te = node_by_key(&rt, "trunc_end");
    let te_boxes = rt.core().text_help_boxes(te, rt.drawn_box(te));
    assert!(te_boxes.iter().any(|(k, _)| *k == 0), "HEAD remains visible");
    assert!(te_boxes.iter().all(|(k, _)| *k != 1), "elided TAIL must emit no help box: {te_boxes:?}");
    let head_b = te_boxes.iter().find(|(k, _)| *k == 0).unwrap().1;
    assert_eq!(rest(&mut rt, (head_b[0] + head_b[2]) * 0.5, (head_b[1] + head_b[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Head tip"));

    // 4. middle elision
    let tm = node_by_key(&rt, "trunc_mid");
    let tm_boxes = rt.core().text_help_boxes(tm, rt.drawn_box(tm));
    assert!(tm_boxes.iter().all(|(k, _)| *k != 0), "elided middle must emit no help box: {tm_boxes:?}");
    let tail_b = tm_boxes.iter().find(|(k, _)| *k == 1).expect("TAIL after ellipsis must stay visible").1;
    assert_eq!(rest(&mut rt, (tail_b[0] + tail_b[2]) * 0.5, (tail_b[1] + tail_b[3]) * 0.5).map(|(t, _)| t).as_deref(), Some("Visible tail"));
}

#[test]
fn secure_text_clears_text_help_and_invalid_inputs_stay_cold() {
    // Plain invalid inputs keep TextCold unallocated.
    let mut plain = text("café")
        .text_help(0..0, "empty range")
        .text_help(std::ops::Range { start: 3, end: 1 }, "inverted range")
        .text_help(0..3, "")
        .text_help(0..4, "mid-char boundary") // 'é' occupies bytes 3..5
        .text_help(99..120, "out of bounds");
    assert!(plain.text.as_ref().unwrap().cold.is_empty(), "invalid text_help must not allocate TextCold");

    // Non-text element and text_input ignore text_help gracefully.
    let non_text = el().size(20.0, 20.0).text_help(0..5, "ignored");
    assert!(non_text.text.is_none());
    let edit = TextEdit::new("editable");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0)).text_help(0..4, "ignored");
    assert!(field.text.as_ref().unwrap().cold.helps.is_empty(), "text_input must ignore static text_help");

    // Out-of-bounds end clamps cleanly to content length when on a char boundary.
    plain = plain.text_help(0..100, "clamped");
    assert_eq!(plain.text.as_ref().unwrap().cold.helps[0].range(), 0.."café".len());

    // Secure text clears text_help in runtime (both hidden and revealed).
    fn view(revealed: &bool, _: &mut Cx<bool>) -> El {
        el().w_full().h_full().child(
            text("top-secret-token")
                .key("sec")
                .font(TextStyle::new(16.0, 400.0))
                .text_help(0..10, "sensitive annotation")
                .secure()
                .revealed(*revealed),
        )
    }
    for rev in [false, true] {
        let mut rt = Runtime::new(rev, view, (300.0, 120.0), Env::new(true, 1.0));
        rt.pointer.help.native = true;
        rt.frame(0.0);
        assert!(!rt.tree.has_text_help, "revealed={rev}: secure text must clear text_help");
        assert!(rt.help_regions().is_empty(), "revealed={rev}: secure text emits no native help regions");
        let i = node_by_key(&rt, "sec");
        assert!(rt.tree.nodes[i].text_spec().unwrap().cold.helps.is_empty());
    }
}

#[test]
fn per_range_side_and_delay_overrides_and_dynamic_update_and_a11y() {
    struct S {
        tip: &'static str,
        active: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut label = text("FAST SLOW PLAIN")
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0));
        if s.active {
            label = label.text_helps([
                TextHelp::new(0..4, s.tip).side(Side::Top).delay(0.05),
                TextHelp::new(5..9, "Slow tip").delay(0.8),
            ]);
        }
        el().w_full()
            .h_full()
            .child(el().pin(Some(40.0), Some(120.0), None, None).child(label))
    }

    let mut rt = Runtime::new(S { tip: "Fast v1", active: true }, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Accessibility tree text stays plain, no extra links/focus stops added, and ElementInfo::help stays None.
    let a11y = rt.accessibility_tree();
    let (_, doc_node) = a11y.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).expect("a11y doc node");
    assert!(doc_node.children().is_empty(), "text_help must not inject child a11y nodes");
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("doc")).expect("element info");
    assert_eq!(info.help, None, "text_help must not populate whole-element ElementInfo::help");
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.focused_key().is_none(), "text_help must not make text a keyboard Tab stop");

    let i = node_by_key(&rt, "doc");
    let boxes = rt.core().text_help_boxes(i, rt.drawn_box(i));
    let fast = boxes.iter().find(|(k, _)| *k == 0).unwrap().1;
    let slow = boxes.iter().find(|(k, _)| *k == 1).unwrap().1;

    // Fast range opens at 0.06s (above, due to Side::Top).
    let (fx, fy) = mid(fast);
    rt.pointer_move(fx, fy);
    rt.frame(1.0 / 60.0);
    rt.frame(0.06);
    let (txt, rect) = rt.help_tooltip().expect("fast range tooltip open");
    assert_eq!(txt, "Fast v1");
    assert!(rect[1] + rect[3] <= fast[1], "Side::Top tooltip {rect:?} must sit above {fast:?}");

    // Updating text_help invalidates keep epoch and updates the open tooltip.
    rt.update(|s, _| s.tip = "Fast v2");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Fast v2"));

    // Move away past skip delay, then test slow range doesn't open at 0.3s but does at 0.9s.
    rt.pointer_move(350.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0);
    let (sx, sy) = mid(slow);
    rt.pointer_move(sx, sy);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert!(rt.help_tooltip().is_none(), "slow 0.8s range must not open at 0.3s");
    rt.frame(0.6);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Slow tip"));

    // Removing all text_help clears has_text_help and closes the tooltip with 0 span queries.
    rt.update(|s, _| s.active = false);
    let ((), queries) = crate::runtime::count_span_box_queries(|| {
        rt.frame(1.0 / 60.0);
    });
    assert!(!rt.tree.has_text_help, "removing all text_help clears has_text_help");
    assert!(rt.help_tooltip().is_none(), "removing text_help closes open tooltip");
    assert_eq!(queries, 0, "unused text_help must perform 0 span box queries");
}

#[test]
fn dir_by_paragraph_and_positioned_text_and_struct_sizes() {
    // Mixed LTR + RTL paragraphs split via dir_by_paragraph clip and shift text_help ranges.
    let mixed = "hello world\nمرحبا بكم";
    let p2_start = mixed.find("مرحبا").unwrap();
    let split = text(mixed)
        .text_help(0..5, "First para")
        .text_help(p2_start..mixed.len(), "Second para")
        .dir_by_paragraph();
    assert_eq!(split.children.len(), 2, "expected 2 split paragraphs");
    assert_eq!(split.children[0].text.as_ref().unwrap().cold.helps[0].text(), "First para");
    assert_eq!(split.children[0].text.as_ref().unwrap().cold.helps[0].range(), 0..5);
    assert_eq!(split.children[1].text.as_ref().unwrap().cold.helps[0].text(), "Second para");
    assert_eq!(split.children[1].text.as_ref().unwrap().cold.helps[0].range(), 0..(mixed.len() - p2_start));

    // positioned_text supports text_help using PositionedText glyph rects.
    let pt = PositionedText::new(
        "ABCD",
        vec![
            [0.0, 0.0, 20.0, 20.0],
            [20.0, 0.0, 20.0, 20.0],
            [40.0, 0.0, 20.0, 20.0],
            [60.0, 0.0, 20.0, 20.0],
        ],
    );
    fn pos_view(pt: &PositionedText, _: &mut Cx<PositionedText>) -> El {
        el().w_full().h_full().child(
            el().pin(Some(10.0), Some(10.0), None, None)
                .child(positioned_text(pt).key("pt").size(80.0, 20.0).text_help(1..3, "BC tip")),
        )
    }
    let mut rt = Runtime::new(pt, pos_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rest(&mut rt, 15.0, 20.0).is_none(), "A has no help");
    assert_eq!(rest(&mut rt, 45.0, 20.0).map(|(t, _)| t).as_deref(), Some("BC tip"));

    // Preserve core element/spec/tx size invariants.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn inline_image_help_shows_tooltip_over_its_box_without_emitting_a11y_image() {
    use crate::{InlineImage, Pixels};
    use rune_a11y::Role;

    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        let label = text("see $a$ $b$ $c$ end")
            .key("doc")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .help("Whole line")
            .inline_image(
                4..7,
                InlineImage::new(px.clone(), 20.0, 12.0, 4.0).label("alpha").help("Image title"),
            )
            .inline_image(8..11, InlineImage::new(px.clone(), 20.0, 12.0, 4.0).label("beta"))
            .inline_image(12..15, InlineImage::new(px.clone(), 20.0, 12.0, 4.0).help(""));
        el().w_full()
            .h_full()
            .child(el().pin(Some(10.0), Some(10.0), None, None).child(label))
    }

    let px = Pixels::new();
    px.set(20, 16, vec![255; 20 * 16 * 4]);
    let mut rt = Runtime::new(px, view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = node_by_key(&rt, "doc");
    let e = rt.drawn_box(i);
    let boxes = rt.core().inline_icon_boxes(i, e);
    assert_eq!(boxes.len(), 1, "only the inline image with non-empty help gets a box: {boxes:?}");
    let (pill_idx, b) = boxes[0];
    assert_eq!(pill_idx, 0);
    assert!(
        (b[2] - b[0] - 20.0).abs() < 1.0 && (b[3] - b[1] - 16.0).abs() < 1.0,
        "inline image box should match 20x16: {b:?}",
    );

    let (mx, my) = mid(b);
    let (tip, tip_rect) = rest(&mut rt, mx, my).expect("inline image tooltip");
    assert_eq!(tip, "Image title");
    assert!(tip_rect[1] >= b[3], "tooltip {tip_rect:?} should anchor under image {b:?}");

    let (fallback, _) = rest(&mut rt, e[2] - 4.0, (e[1] + e[3]) * 0.5).expect("element help");
    assert_eq!(fallback, "Whole line");

    let tree = rt.accessibility_tree();
    assert!(
        !tree.nodes.iter().any(|(_, n)| n.role() == Role::Image),
        "inline images must not emit separate Role::Image accessibility nodes",
    );
}

#[test]
fn scrolled_single_line_pill_inline_image_tooltip_tracks_scroll_and_clips() {
    use crate::{InlineImage, Pixels};

    struct State {
        edit: TextEdit,
        px: Pixels,
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let px = s.px.clone();
        let field = text_input(&s.edit, TextStyle::new(16.0, 400.0).lh(22.0))
            .key("field")
            .single_line()
            .size(120.0, 34.0)
            .padding(6.0)
            .on_edit(|s: &mut State| &mut s.edit)
            .pill_inline_image(move |id| match id {
                "emoji:a" => Some(InlineImage::new(px.clone(), 20.0, 12.0, 4.0).help("First")),
                "emoji:b" => Some(InlineImage::new(px.clone(), 20.0, 12.0, 4.0).help("Second")),
                _ => None,
            });
        el().w_full()
            .h_full()
            .child(el().pin(Some(60.0), Some(40.0), None, None).scale(s.scale).child(field))
    }

    let px = Pixels::new();
    px.set(20, 16, vec![255; 20 * 16 * 4]);
    for k in [1.0_f32, 1.5] {
        let mut edit = TextEdit::new(" ").rich();
        edit.insert_pill("emoji:a", ":a:");
        edit.insert(" ");
        edit.insert(&"x".repeat(40));
        edit.insert(" ");
        edit.insert_pill("emoji:b", ":b:");
        edit.insert(" ");
        edit.focused = true;
        edit.set_caret(0);

        let mut rt = Runtime::new(
            State { edit, px: px.clone(), scale: k },
            view,
            (800.0, 240.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);

        let i = node_by_key(&rt, "field");
        let e = rt.drawn_box(i);
        let pad = 6.0 * k;
        let boxes0 = rt.core().inline_icon_boxes(i, e);
        assert_eq!(boxes0.len(), 1, "scale {k}: only :a: fits before scrolling: {boxes0:?}");
        assert_eq!(boxes0[0].0, 0);
        let a_box = boxes0[0].1;
        let (ax, ay) = mid(a_box);
        let (tip0, _) = rest(&mut rt, ax, ay).expect("first pill tooltip before scroll");
        assert_eq!(tip0, "First");

        rt.update(|s, _| {
            let end = s.edit.text.len();
            s.edit.set_caret(end);
        });
        rt.frame(1.0 / 60.0);

        let i = node_by_key(&rt, "field");
        let path = rt.tree.nodes[i].path.clone();
        let scroll_x = rt.core().edit.input_scroll.get(path.as_str()).copied().unwrap_or(0.0);
        assert!(scroll_x > 100.0, "scale {k}: expected horizontal scroll, got {scroll_x}");

        let e = rt.drawn_box(i);
        let boxes1 = rt.core().inline_icon_boxes(i, e);
        assert_eq!(boxes1.len(), 1, "scale {k}: only :b: fits after scrolling: {boxes1:?}");
        assert_eq!(boxes1[0].0, 1);
        let b_box = boxes1[0].1;
        assert!(
            b_box[0] >= e[0] + pad - 0.1
                && b_box[2] <= e[2] - pad + 0.1
                && b_box[1] >= e[1] - 0.1
                && b_box[3] <= e[3] + 0.1,
            "scale {k}: b_box {b_box:?} must stay clipped inside {e:?}",
        );

        let partial = [e[0], e[1], b_box[0] + 5.0 + pad, e[3]];
        let p_boxes = rt.core().inline_icon_boxes(i, partial);
        assert_eq!(p_boxes.len(), 1, "scale {k}: partial box retained: {p_boxes:?}");
        assert!((p_boxes[0].1[2] - (b_box[0] + 5.0)).abs() < 0.1, "scale {k}: {p_boxes:?}");

        let (bx, by) = mid(b_box);
        let (tip1, tip1_rect) = rest(&mut rt, bx, by).expect("second pill tooltip after scroll");
        assert_eq!(tip1, "Second");
        assert!(tip1_rect[1] >= b_box[3], "scale {k}: tip {tip1_rect:?} below {b_box:?}");
        assert!(rest(&mut rt, ax, ay).is_none(), "scale {k}: scrolled-off :a: must not show tooltip");
        assert!(
            rest(&mut rt, bx + scroll_x * k, by).is_none(),
            "scale {k}: unscrolled :b: position outside field must not show tooltip",
        );
    }
}

#[test]
fn multi_pill_and_elided_inline_icon_boxes_and_replaced_pill_at_parity() {
    use crate::{InlineImage, Pixels};

    struct State {
        edit: TextEdit,
        px: Pixels,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let px_in = s.px.clone();
        let multi = text_input(&s.edit, TextStyle::new(16.0, 400.0).lh(22.0))
            .key("multi")
            .size(420.0, 220.0)
            .on_edit(|s: &mut State| &mut s.edit)
            .pill_inline_image(move |id| {
                if let Some(tag) = id.strip_prefix("img:") {
                    Some(InlineImage::new(px_in.clone(), 18.0, 12.0, 2.0).help(format!("tip-{tag}")))
                } else if id.starts_with("raw:") {
                    Some(InlineImage::new(px_in.clone(), 18.0, 12.0, 2.0))
                } else {
                    None
                }
            });

        // 14 inline images (> INLINE_DRAWN_PILLS = 12) with mixed helped/unhelped entries so
        // middle truncation exercises the heap fallback while keeping first and last visible.
        let mut body = String::new();
        let mut ranges = Vec::new();
        for idx in 0..14 {
            if idx > 0 {
                body.push(' ');
            }
            if idx > 0 && idx < 13 {
                body.push_str(&format!("middle_pad_{idx:02} "));
            }
            let start = body.len();
            body.push_str(&format!("${idx:02}$"));
            ranges.push(start..body.len());
        }
        let mut elided = text(body)
            .key("elided")
            .font(TextStyle::new(16.0, 400.0).lh(22.0))
            .truncate_middle();
        for (idx, range) in ranges.into_iter().enumerate() {
            let mut img = InlineImage::new(s.px.clone(), 16.0, 12.0, 2.0);
            if idx == 0 || idx == 13 || idx % 2 == 0 {
                img = img.help(format!("tip-{idx}"));
            }
            elided = elided.inline_image(range, img);
        }

        col()
            .w_full()
            .h_full()
            .gap(12.0)
            .child(el().pin(Some(10.0), Some(10.0), None, None).child(multi))
            .child(el().pin(Some(10.0), Some(250.0), None, None).child(col().w(160.0).child(elided)))
    }

    let px = Pixels::new();
    px.set(18, 14, vec![255; 18 * 14 * 4]);
    let mut edit = TextEdit::new("").rich();
    for para in 0..4 {
        if para > 0 {
            edit.insert("\n");
        }
        for slot in 0..3 {
            let idx = para * 3 + slot;
            edit.insert("p ");
            if slot == 0 {
                edit.insert_pill(&format!("img:{idx}"), ":i:");
            } else if slot == 1 {
                edit.insert_pill(&format!("raw:{idx}"), ":r:");
            } else {
                edit.insert_pill(&format!("tag:{idx}"), "@t");
            }
            edit.insert(" ");
        }
    }

    let mut rt = Runtime::new(State { edit, px }, view, (520.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mi = node_by_key(&rt, "multi");
    let Some(mspec) = rt.tree.nodes[mi].text_spec() else { panic!("missing multi text_spec") };
    assert_eq!(mspec.cold.pills.len(), 12);
    let Some(mlaid) = rt.tree.nodes[mi].text_layout() else { panic!("missing multi text_layout") };
    let piece_count = mlaid.view().pieces().count();
    let has_sliced = mlaid.view().pieces().any(|p| !p.is_whole());
    assert!(piece_count == 4 && has_sliced, "expected 4 sliced pieces, got {piece_count}");

    let me = rt.drawn_box(mi);
    let mboxes = rt.core().inline_icon_boxes(mi, me);
    let got_ids: Vec<usize> = mboxes.iter().map(|&(k, _)| k).collect();
    assert_eq!(got_ids, vec![0, 3, 6, 9]);
    for &(k, b) in &mboxes {
        let (mx, my) = mid(b);
        assert_eq!(rt.core().replaced_pill_at(mi, mx, my, 0.0), Some(k), "pill {k} hit");
    }
    assert_eq!(rt.core().replaced_pill_at(mi, me[2] - 2.0, me[3] - 2.0, 0.0), None);

    let ei = node_by_key(&rt, "elided");
    let Some(elision) = rt.tree.nodes[ei].elided else { panic!("expected elided layout") };
    let Some(espec) = rt.tree.nodes[ei].text_spec() else { panic!("missing elided text_spec") };
    assert_eq!(espec.cold.pills.len(), 14);
    let want_ids: Vec<usize> = espec
        .cold
        .pills
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            elision.pill_range(p.start as usize, p.end as usize).is_some()
                && p.bare.as_deref().is_some_and(|b| b.help.is_some())
        })
        .map(|(idx, _)| idx)
        .collect();
    assert!(want_ids.contains(&0) && want_ids.contains(&13), "want outer pills visible: {want_ids:?}");
    assert!(want_ids.len() < 8, "expected middle pills elided: {want_ids:?}");

    let ee = rt.drawn_box(ei);
    let eboxes = rt.core().inline_icon_boxes(ei, ee);
    let got_elided: Vec<usize> = eboxes.iter().map(|&(k, _)| k).collect();
    assert_eq!(got_elided, want_ids);
    for &(k, b) in &eboxes {
        let (mx, my) = mid(b);
        assert_eq!(rt.core().replaced_pill_at(ei, mx, my, 0.0), Some(k), "elided pill {k} hit");
    }
}
