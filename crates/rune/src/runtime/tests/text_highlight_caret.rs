//! Headless runtime and paint tests for collapsed [`TextHighlight::caret`] markers (#6192):
//! empty and non-empty `text`, `rich`, and `text_input`, UTF-8 / out-of-bounds clamping,
//! multi-line soft-wrap affinity (`downstream` vs `upstream`), RTL text, IME preedit shifting,
//! zero reshaping, exact paint rect emission, `Tx::read_layout`, `Tx::read_highlights_after_layout`,
//! and `El`/`Node` size invariants.

use crate::render::Instance;
use crate::runtime::PaintCommand;
use crate::{
    Color, Cx, Direction, El, Env, HighlightLayoutBatch, HighlightLayoutQuery, Ime, Runtime,
    ScrollSpec, Span, TextEdit, TextHighlight, TextStyle, col, rich, text, text_input,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

fn font() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn find_color_rects<S: 'static>(rt: &Runtime<S>, color: Color) -> Vec<(usize, Instance)> {
    rt.instances
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, q)| {
            q.kind() == Some(crate::render::Kind::Rect)
                && q.fill[3] > 0.0
                && (q.fill[0] - color.r * color.a).abs() < 0.02
                && (q.fill[1] - color.g * color.a).abs() < 0.02
                && (q.fill[2] - color.b * color.a).abs() < 0.02
                && (q.fill[3] - color.a).abs() < 0.02
        })
        .collect()
}

fn glyph_rects<S: 'static>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
        .map(|q| q.rect)
        .collect()
}

#[test]
fn size_invariants_and_caret_builder_sanitization() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::types::Node>() <= 104,
            "Node must remain <= 104 bytes"
        );
    }

    let regular_empty = TextHighlight::new(5..5, RED);
    assert!(!regular_empty.is_caret(), "plain TextHighlight::new(a..a) remains a no-op");

    let opted_in = TextHighlight::new(5..5, RED).caret_width(3.0);
    assert!(opted_in.is_caret());
    assert_eq!(opted_in.caret_width, 3.0);

    let caret = TextHighlight::caret(5, RED);
    assert!(caret.is_caret());
    assert_eq!(caret.range(), 5..5);
    assert_eq!(caret.authored_range(), 5..5);
    assert_eq!(caret.caret_width, TextHighlight::DEFAULT_CARET_WIDTH);
    assert_eq!(caret.caret_inset, 0.0);
    assert_eq!(caret.radius, 0.0);
    assert!(!caret.caret_upstream);

    let wide = caret.clone().caret_width(999.0).caret_inset(9999.0).radius(1.5).upstream();
    assert_eq!(wide.caret_width, TextHighlight::MAX_CARET_WIDTH);
    assert_eq!(wide.caret_inset, TextHighlight::MAX_CARET_INSET);
    assert_eq!(wide.radius, 1.5);
    assert!(wide.caret_upstream);

    let clamped_low = TextHighlight::caret(2, RED)
        .caret_width(0.0)
        .caret_inset(-4.0)
        .radius(f32::NAN)
        .downstream();
    assert_eq!(clamped_low.caret_width, TextHighlight::MIN_CARET_WIDTH);
    assert_eq!(clamped_low.caret_inset, 0.0);
    assert_eq!(clamped_low.radius, 0.0);
    assert!(!clamped_low.caret_upstream);

    let nan_w = TextHighlight::caret(2, RED).caret_width(f32::NAN);
    assert_eq!(nan_w.caret_width, TextHighlight::DEFAULT_CARET_WIDTH);

    let widened = TextHighlight::caret(5, RED).with_range(5..8);
    assert!(!widened.is_caret(), "non-collapsed range is not a caret");
    assert_eq!(widened.authored_range(), 5..8);
}

#[test]
fn collapsed_caret_paints_above_glyphs_without_reshaping_and_reads_layout() {
    struct App {
        at: usize,
        width: f32,
        read_rect: Option<[f32; 4]>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(300.0, 80.0).child(
            text("hello world")
                .key("doc")
                .font(font())
                .w(240.0)
                .text_highlight(
                    TextHighlight::caret(s.at, RED)
                        .caret_width(s.width)
                        .radius(1.0)
                        .key("peer-1"),
                ),
        )
    }

    let mut rt = Runtime::new(
        App { at: 0, width: 2.0, read_rect: None },
        view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let glyphs_0 = glyph_rects(&rt);
    assert!(!glyphs_0.is_empty(), "text must emit glyphs");
    let last_glyph_idx = rt.instances.iter().rposition(|q| q.kind() == Some(crate::render::Kind::Glyph)).unwrap();
    let reds_0 = find_color_rects(&rt, RED);
    assert_eq!(reds_0.len(), 1, "caret at 0..0 must emit exactly 1 rect");
    assert!(reds_0[0].0 > last_glyph_idx, "caret marker must paint above glyphs");
    assert!((reds_0[0].1.rect[2] - 2.0).abs() < 0.01, "default caret width is 2.0 pt");
    assert!(reds_0[0].1.rect[3] > 10.0, "caret height spans line box: {:?}", reds_0[0].1.rect);
    assert!((reds_0[0].1.radii[0] - 1.0).abs() < 0.01, "caret radius applied");

    let read_at = |rt: &mut Runtime<App>| -> Option<[f32; 4]> {
        rt.update(|_, tx| {
            tx.read_layout("peer-1", |s: &mut App, rect, _| s.read_rect = rect);
        });
        rt.frame(0.0);
        rt.state.read_rect
    };

    let r0 = read_at(&mut rt).expect("read_layout resolves caret at 0..0");
    assert!((r0[2] - 2.0).abs() < 0.01);
    assert!((r0[0] - reds_0[0].1.rect[0]).abs() <= 1.0);
    assert!((r0[1] - reds_0[0].1.rect[1]).abs() <= 1.0);
    assert!((r0[3] - reds_0[0].1.rect[3]).abs() <= 1.0);

    // Move to mid-string (5..5) and verify zero reshaping and identical glyph positions.
    rt.update(|s, _| s.at = 5);
    rt.frame(0.0);
    assert_eq!(rt.stats.shaped, 0, "moving collapsed caret must never reshape text");
    assert_eq!(glyph_rects(&rt), glyphs_0, "moving collapsed caret must never shift glyphs");
    let reds_5 = find_color_rects(&rt, RED);
    assert_eq!(reds_5.len(), 1);
    assert!(reds_5[0].1.rect[0] > reds_0[0].1.rect[0], "caret at 5 moves right of 0");
    let r5 = read_at(&mut rt).expect("read_layout resolves caret at 5..5");
    assert!(r5[0] > r0[0], "read_layout x at 5 > x at 0");
    assert!((r5[0] - reds_5[0].1.rect[0]).abs() <= 1.0);

    // Move to end-of-string (len..len) with wider bar (4.0 pt).
    rt.update(|s, _| {
        s.at = "hello world".len();
        s.width = 4.0;
    });
    rt.frame(0.0);
    assert_eq!(rt.stats.shaped, 0, "widening or moving caret must never reshape text");
    let reds_end = find_color_rects(&rt, RED);
    assert_eq!(reds_end.len(), 1);
    assert!((reds_end[0].1.rect[2] - 4.0).abs() < 0.01, "custom caret width 4.0 pt");
    assert!(reds_end[0].1.rect[0] > reds_5[0].1.rect[0], "caret at len moves right of 5");
    let r_end = read_at(&mut rt).expect("read_layout resolves caret at len..len");
    assert!((r_end[2] - 4.0).abs() < 0.01);
    assert!(r_end[0] > r5[0]);

    // FrameSnapshot also emits the collapsed caret highlight command.
    let snap = rt.frame_snapshot(0.0);
    let has_snap_caret = snap.snapshot.commands.iter().any(|cmd| {
        matches!(cmd, PaintCommand::Fill { role: "highlight", color, .. } if (color.r - 1.0).abs() < 0.02)
    });
    assert!(has_snap_caret, "frame_snapshot must emit collapsed caret highlight Fill");
}

#[test]
fn empty_string_utf8_clamping_and_rich_text_carets() {
    #[derive(Default)]
    struct App {
        empty_rect: Option<[f32; 4]>,
        clamped_mid_rect: Option<[f32; 4]>,
        clamped_end_rect: Option<[f32; 4]>,
        rich_rect: Option<[f32; 4]>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        // "aé🚀": 'a' (0..1), 'é' (1..3), '🚀' (3..7).
        col()
            .size(300.0, 140.0)
            .child(
                text("")
                    .key("empty")
                    .font(font())
                    .w(120.0)
                    .text_highlight(TextHighlight::caret(0, RED).key("c-empty")),
            )
            .child(
                text("aé🚀")
                    .key("utf8")
                    .font(font())
                    .w(120.0)
                    // Byte 2 is inside 'é' (clamps to 1); byte 999 is past len (clamps to 7).
                    .text_highlight(TextHighlight::caret(2, BLUE).key("c-mid"))
                    .text_highlight(TextHighlight::caret(999, GREEN).key("c-end")),
            )
            .child(
                rich("bold and plain", vec![Span::new(0, 4).weight(700.0)])
                    .key("rich")
                    .font(font())
                    .w(200.0)
                    .text_highlight(TextHighlight::new(0..4, BLUE.alpha(0.3)))
                    .text_highlight(TextHighlight::caret(4, RED).key("c-rich")),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Empty string caret + rich caret both paint red rects.
    let reds = find_color_rects(&rt, RED);
    assert_eq!(reds.len(), 2, "empty text caret and rich text caret must both paint: {reds:?}");
    for (_, q) in &reds {
        assert!((q.rect[2] - 2.0).abs() < 0.01);
        assert!(q.rect[3] > 10.0);
    }

    let blues = find_color_rects(&rt, BLUE);
    assert_eq!(blues.len(), 1, "UTF-8 clamped mid caret must paint");
    let greens = find_color_rects(&rt, GREEN);
    assert_eq!(greens.len(), 1, "out-of-bounds clamped end caret must paint");
    assert!(greens[0].1.rect[0] > blues[0].1.rect[0], "end caret sits right of mid caret");

    rt.update(|_, tx| {
        tx.read_layout("c-empty", |s: &mut App, r, _| s.empty_rect = r);
        tx.read_layout("c-mid", |s: &mut App, r, _| s.clamped_mid_rect = r);
        tx.read_layout("c-end", |s: &mut App, r, _| s.clamped_end_rect = r);
        tx.read_layout("c-rich", |s: &mut App, r, _| s.rich_rect = r);
    });
    rt.frame(0.0);

    let er = rt.state.empty_rect.expect("empty text 0..0 caret layout");
    assert!((er[2] - 2.0).abs() < 0.01 && er[3] > 10.0);
    let mr = rt.state.clamped_mid_rect.expect("UTF-8 clamped mid caret layout");
    let endr = rt.state.clamped_end_rect.expect("out-of-bounds clamped end caret layout");
    assert!(endr[0] > mr[0]);
    let rr = rt.state.rich_rect.expect("rich text caret layout");
    assert!(rr[0] > 0.0 && (rr[2] - 2.0).abs() < 0.01);
}

#[test]
fn wrapped_multiline_downstream_upstream_and_rtl_positions() {
    #[derive(Default)]
    struct App {
        up_rect: Option<[f32; 4]>,
        down_rect: Option<[f32; 4]>,
        rtl_start: Option<[f32; 4]>,
        rtl_mid: Option<[f32; 4]>,
        rtl_end: Option<[f32; 4]>,
        blank_line: Option<[f32; 4]>,
    }

    // "alpha " (6 bytes) wraps before "omega" inside w(55.0).
    const WRAP_TEXT: &str = "alpha omega";
    const WRAP_BOUNDARY: usize = 6;
    const RTL_TEXT: &str = "مرحبا بالعالم";

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let rtl_mid_byte = RTL_TEXT.find(' ').unwrap();
        col()
            .size(300.0, 260.0)
            .child(
                text(WRAP_TEXT)
                    .key("wrap")
                    .font(font())
                    .wrap()
                    .w(55.0)
                    .text_highlight(TextHighlight::caret(WRAP_BOUNDARY, RED).upstream().key("wrap-up"))
                    .text_highlight(TextHighlight::caret(WRAP_BOUNDARY, BLUE).downstream().key("wrap-down")),
            )
            .child(
                text("line1\n\nline3")
                    .key("paras")
                    .font(font())
                    .w(200.0)
                    .text_highlight(TextHighlight::caret(6, GREEN).key("blank")),
            )
            .child(
                text(RTL_TEXT)
                    .key("rtl")
                    .dir(Direction::Rtl)
                    .font(font())
                    .w(200.0)
                    .text_highlight(TextHighlight::caret(0, RED).key("rtl-0"))
                    .text_highlight(TextHighlight::caret(rtl_mid_byte, BLUE).key("rtl-mid"))
                    .text_highlight(TextHighlight::caret(RTL_TEXT.len(), GREEN).key("rtl-end")),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_layout("wrap-up", |s: &mut App, r, _| s.up_rect = r);
        tx.read_layout("wrap-down", |s: &mut App, r, _| s.down_rect = r);
        tx.read_layout("blank", |s: &mut App, r, _| s.blank_line = r);
        tx.read_layout("rtl-0", |s: &mut App, r, _| s.rtl_start = r);
        tx.read_layout("rtl-mid", |s: &mut App, r, _| s.rtl_mid = r);
        tx.read_layout("rtl-end", |s: &mut App, r, _| s.rtl_end = r);
    });
    rt.frame(0.0);

    let up = rt.state.up_rect.expect("upstream wrap caret");
    let down = rt.state.down_rect.expect("downstream wrap caret");
    assert!(down[1] > up[1] + 5.0, "downstream sits on next wrapped line: up={up:?} down={down:?}");
    assert!(up[0] > down[0], "upstream sits at end of first line, downstream at start of second: up={up:?} down={down:?}");

    let blank = rt.state.blank_line.expect("blank paragraph caret");
    assert!(blank[3] > 10.0, "blank paragraph caret has positive line height: {blank:?}");

    let r0 = rt.state.rtl_start.expect("RTL start caret");
    let rmid = rt.state.rtl_mid.expect("RTL mid caret");
    let rend = rt.state.rtl_end.expect("RTL end caret");
    assert!(
        r0[0] > rmid[0] && rmid[0] > rend[0],
        "RTL carets progress right-to-left: start={r0:?} mid={rmid:?} end={rend:?}"
    );
}

#[test]
fn text_input_remote_caret_shifts_across_ime_preedit_and_keeps_local_caret() {
    struct App {
        edit: TextEdit,
        peer_rect: Option<[f32; 4]>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(320.0, 80.0).child(
            text_input(&s.edit, font())
                .key("field")
                .size(280.0, 32.0)
                .caret(BLUE, BLUE.alpha(0.25))
                .on_edit(|s: &mut App| &mut s.edit)
                .text_highlight(TextHighlight::caret(5, RED).key("peer-in-field")),
        )
    }

    let mut edit = TextEdit::new("hello world");
    edit.set_caret(2);
    edit.focused = true;
    let mut rt = Runtime::new(
        App { edit, peer_rect: None },
        view,
        (320.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);

    let reds_before = find_color_rects(&rt, RED);
    assert_eq!(reds_before.len(), 1, "remote caret paints inside text_input");
    let blues_before = find_color_rects(&rt, BLUE);
    assert_eq!(blues_before.len(), 1, "local editing caret still paints alongside remote caret");

    rt.update(|_, tx| {
        tx.read_layout("peer-in-field", |s: &mut App, r, _| s.peer_rect = r);
    });
    rt.frame(0.0);
    let before_rect = rt.state.peer_rect.expect("read_layout finds remote caret in text_input");
    assert!((before_rect[0] - reds_before[0].1.rect[0]).abs() <= 1.0);

    // Start an IME preedit at byte 2 (before the remote peer's byte 5): remote caret must shift right.
    rt.update(|s, _| {
        assert!(!s.edit.ime(&Ime::Preedit("WWW".into(), Some((3, 3)), Vec::new())).submit);
        assert!(s.edit.is_composing());
    });
    rt.frame(0.0);

    let reds_ime = find_color_rects(&rt, RED);
    assert_eq!(reds_ime.len(), 1, "remote caret stays painted during IME preedit");
    assert!(
        reds_ime[0].1.rect[0] > reds_before[0].1.rect[0] + 10.0,
        "remote caret must shift right across earlier IME preedit: before={:?} ime={:?}",
        reds_before[0].1.rect,
        reds_ime[0].1.rect
    );

    rt.update(|_, tx| {
        tx.read_layout("peer-in-field", |s: &mut App, r, _| s.peer_rect = r);
    });
    rt.frame(0.0);
    let ime_rect = rt.state.peer_rect.expect("read_layout resolves shifted remote caret");
    assert!(ime_rect[0] > before_rect[0] + 10.0);
}

#[test]
fn read_highlights_after_layout_resolves_collapsed_caret_and_ignores_elided_or_plain_empty() {
    #[derive(Default)]
    struct App {
        batch: Option<HighlightLayoutBatch>,
    }

    const LONG: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .key("scroll")
            .size(160.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text("hello world")
                    .key("line-0")
                    .font(font())
                    .w(150.0)
                    .text_highlight(TextHighlight::new(0..5, BLUE.alpha(0.3)).key("sel"))
                    .text_highlight(TextHighlight::caret(5, RED).key("peer"))
                    .text_highlight(TextHighlight::new(5..5, RED).key("plain-empty")),
            )
            .child(
                text(LONG)
                    .key("cut-line")
                    .font(font())
                    .max_lines(1)
                    .w(60.0)
                    .h(20.0)
                    .text_highlight(TextHighlight::caret(LONG.len(), RED).key("elided-peer")),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        let q = HighlightLayoutQuery::new("scroll", ["sel", "peer", "plain-empty", "elided-peer"])
            .previous_key("peer");
        tx.read_highlights_after_layout_with(q, |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    let batch = rt.state.batch.as_ref().expect("highlight batch delivered");
    let sel = batch.highlights[0].as_ref().expect("non-collapsed range highlight resolves");
    let peer = batch.highlights[1].as_ref().expect("collapsed caret highlight resolves");
    assert_eq!(peer.range, 5..5);
    assert_eq!(peer.lines.len(), 1);
    assert!((peer.viewport_rect[2] - 2.0).abs() < 0.01);
    assert!(peer.viewport_rect[3] > 10.0);
    // Caret at byte 5 sits right around the end of `0..5` ("hello").
    assert!((peer.viewport_rect[0] - (sel.viewport_rect[0] + sel.viewport_rect[2])).abs() <= 2.5);
    assert_eq!(batch.matched_previous, Some(1), "previous_key anchor matches collapsed caret");
    assert!(batch.highlights[2].is_none(), "TextHighlight::new(5..5) stays a no-op");
    assert!(batch.highlights[3].is_none(), "caret inside elided tail returns None");
}

#[test]
fn caret_width_parity_between_paint_and_layout_reads_at_1x_and_2x() {
    #[derive(Default)]
    struct App {
        read_thin: Option<[f32; 4]>,
        read_med: Option<[f32; 4]>,
        batch: Option<HighlightLayoutBatch>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .key("scroll")
            .size(200.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text("hello world")
                    .key("doc")
                    .font(font())
                    .w(180.0)
                    .text_highlight(TextHighlight::caret(2, RED).caret_width(0.5).key("thin"))
                    .text_highlight(TextHighlight::caret(6, BLUE).caret_width(1.5).key("med")),
            )
    }

    // At 1x: 0.5 pt floors to 1 px (1.0 pt) and 1.5 pt snaps to 2 px (2.0 pt).
    // At 2x: 0.5 pt is 1 px (0.5 pt) and 1.5 pt is 3 px (1.5 pt).
    for (scale, want_thin_pt, want_med_pt) in [(1.0_f32, 1.0_f32, 2.0_f32), (2.0_f32, 0.5_f32, 1.5_f32)] {
        let mut rt = Runtime::new(App::default(), view, (200.0, 80.0), Env::new(true, scale));
        rt.frame(0.0);

        let red = find_color_rects(&rt, RED);
        let blue = find_color_rects(&rt, BLUE);
        assert_eq!(red.len(), 1, "scale={scale}: thin caret paints once");
        assert_eq!(blue.len(), 1, "scale={scale}: medium caret paints once");
        let painted_thin_pt = red[0].1.rect[2] / scale;
        let painted_med_pt = blue[0].1.rect[2] / scale;
        assert!((painted_thin_pt - want_thin_pt).abs() < 1e-4, "scale={scale}: painted thin={painted_thin_pt} want={want_thin_pt}");
        assert!((painted_med_pt - want_med_pt).abs() < 1e-4, "scale={scale}: painted med={painted_med_pt} want={want_med_pt}");

        let snap = rt.frame_snapshot(0.0);
        let snap_thin_w = snap.snapshot.commands.iter().find_map(|cmd| match cmd {
            PaintCommand::Fill { role: "highlight", color, shape, .. } if (color.r - 1.0).abs() < 0.02 => Some(shape.rect[2]),
            _ => None,
        }).expect("snapshot thin caret");
        let snap_med_w = snap.snapshot.commands.iter().find_map(|cmd| match cmd {
            PaintCommand::Fill { role: "highlight", color, shape, .. } if (color.b - 1.0).abs() < 0.02 => Some(shape.rect[2]),
            _ => None,
        }).expect("snapshot med caret");
        assert!((snap_thin_w - painted_thin_pt).abs() < 1e-4, "scale={scale}: snapshot thin={snap_thin_w} painted={painted_thin_pt}");
        assert!((snap_med_w - painted_med_pt).abs() < 1e-4, "scale={scale}: snapshot med={snap_med_w} painted={painted_med_pt}");

        rt.update(|_, tx| {
            tx.read_layout("thin", |s: &mut App, r, _| s.read_thin = r);
            tx.read_layout("med", |s: &mut App, r, _| s.read_med = r);
            tx.read_highlights_after_layout("scroll", ["thin", "med"], |s: &mut App, batch, tx| {
                s.batch = Some(batch);
                tx.live_only();
            });
        });
        rt.frame(0.0);

        let r_thin = rt.state.read_thin.expect("read_layout thin");
        let r_med = rt.state.read_med.expect("read_layout med");
        assert!((r_thin[2] - painted_thin_pt).abs() < 1e-4, "scale={scale}: read_layout thin={} painted={painted_thin_pt}", r_thin[2]);
        assert!((r_med[2] - painted_med_pt).abs() < 1e-4, "scale={scale}: read_layout med={} painted={painted_med_pt}", r_med[2]);

        let batch = rt.state.batch.as_ref().expect("batch delivered");
        let b_thin = batch.highlights[0].as_ref().expect("batch thin");
        let b_med = batch.highlights[1].as_ref().expect("batch med");
        assert!((b_thin.viewport_rect[2] - painted_thin_pt).abs() < 1e-4, "scale={scale}: batch thin={} painted={painted_thin_pt}", b_thin.viewport_rect[2]);
        assert!((b_thin.lines[0][2] - painted_thin_pt).abs() < 1e-4);
        assert!((b_med.viewport_rect[2] - painted_med_pt).abs() < 1e-4, "scale={scale}: batch med={} painted={painted_med_pt}", b_med.viewport_rect[2]);
        assert!((b_med.lines[0][2] - painted_med_pt).abs() < 1e-4);
    }
}

#[test]
fn batched_field_highlight_read_reports_authored_offsets_across_preedit_and_concealed() {
    struct App {
        edit: TextEdit,
        batch: Option<HighlightLayoutBatch>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("scroll")
            .size(300.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text_input(&s.edit, font())
                    .key("field")
                    .size(280.0, 32.0)
                    .on_edit(|s: &mut App| &mut s.edit)
                    .text_highlight(TextHighlight::caret(5, RED).key("peer"))
                    .text_highlight(TextHighlight::new(6..11, BLUE.alpha(0.3)).key("word")),
            )
    }

    let mut edit = TextEdit::new("hello world");
    edit.set_caret(2);
    edit.focused = true;
    let mut rt = Runtime::new(App { edit, batch: None }, view, (300.0, 80.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_highlights_after_layout("scroll", ["peer", "word"], |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let base = rt.state.batch.take().expect("baseline batch");
    let base_peer = base.highlights[0].as_ref().expect("baseline peer");
    let base_word = base.highlights[1].as_ref().expect("baseline word");
    assert_eq!(base_peer.range, 5..5);
    assert_eq!(base_word.range, 6..11);

    // Start IME preedit "WWW" at byte 2: display shifts by +3, authored offsets stay 5..5 / 6..11.
    rt.update(|s, tx| {
        assert!(!s.edit.ime(&Ime::Preedit("WWW".into(), Some((3, 3)), Vec::new())).submit);
        let q = HighlightLayoutQuery::new("scroll", ["peer", "word"]).previous_key("peer");
        tx.read_highlights_after_layout_with(q, |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let ime_batch = rt.state.batch.take().expect("preedit batch");
    assert_eq!(ime_batch.previous_anchor.as_ref().map(|a| a.range.clone()), Some(5..5));
    assert_eq!(ime_batch.matched_previous, Some(0), "previous_key matches authored caret across IME preedit");
    let ime_peer = ime_batch.highlights[0].as_ref().expect("preedit peer");
    let ime_word = ime_batch.highlights[1].as_ref().expect("preedit word");
    assert_eq!(ime_peer.range, 5..5);
    assert_eq!(ime_word.range, 6..11);
    assert!(ime_peer.viewport_rect[0] > base_peer.viewport_rect[0] + 10.0);
    assert!(ime_word.viewport_rect[0] > base_word.viewport_rect[0] + 10.0);

    // Clear IME preedit and conceal 0..4 ("hell"): pre-commit anchor (from IME state) and
    // post-commit layout (from concealed state) must both report authored model offsets.
    rt.update(|s, tx| {
        assert!(!s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new())).submit);
        s.edit.set_concealed([0..4]);
        let q = HighlightLayoutQuery::new("scroll", ["peer", "word"]).previous_key("word");
        tx.read_highlights_after_layout_with(q, |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let conceal_batch = rt.state.batch.take().expect("concealed batch");
    assert_eq!(conceal_batch.previous_anchor.as_ref().map(|a| a.range.clone()), Some(6..11));
    assert_eq!(conceal_batch.matched_previous, Some(1), "previous_key matches authored range from preedit into concealed state");
    let conceal_peer = conceal_batch.highlights[0].as_ref().expect("concealed peer");
    let conceal_word = conceal_batch.highlights[1].as_ref().expect("concealed word");
    assert_eq!(conceal_peer.range, 5..5);
    assert_eq!(conceal_word.range, 6..11);
    assert!(conceal_peer.viewport_rect[0] < base_peer.viewport_rect[0] - 10.0);
    assert!(conceal_word.viewport_rect[0] < base_word.viewport_rect[0] - 10.0);
}

#[test]
fn concealed_interior_caret_preserves_exact_authored_offset_on_field_and_static_text() {
    struct App {
        edit: TextEdit,
        conceal_static: bool,
        batch: Option<HighlightLayoutBatch>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut static_line = text("hello world")
            .key("static-doc")
            .font(font())
            .w(280.0)
            .text_highlight(TextHighlight::caret(2, RED).key("static-inside"));
        if s.conceal_static {
            static_line = static_line.conceal([0..4]);
        }
        col()
            .key("scroll")
            .size(300.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text_input(&s.edit, font())
                    .key("field")
                    .size(280.0, 32.0)
                    .on_edit(|s: &mut App| &mut s.edit)
                    .text_highlight(TextHighlight::caret(2, RED).key("inside"))
                    .text_highlight(TextHighlight::caret(0, BLUE).key("lead"))
                    .text_highlight(TextHighlight::caret(4, GREEN).key("trail")),
            )
            .child(static_line)
    }

    let edit = TextEdit::new("hello world");
    let mut rt = Runtime::new(
        App { edit, conceal_static: false, batch: None },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Conceal 0..4 ("hell") on both the field and static text: authored caret 2..2 collapses to
    // display byte 0, yet both pre-commit anchor and post-layout readback must report exact 2..2
    // (never 4..4 or 0..0 from display->source inversion).
    rt.update(|s, tx| {
        s.edit.set_concealed([0..4]);
        s.conceal_static = true;
        let q = HighlightLayoutQuery::new("scroll", ["inside", "lead", "trail", "static-inside"])
            .previous_key("inside");
        tx.read_highlights_after_layout_with(q, |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let concealed = rt.state.batch.take().expect("concealed interior caret batch");
    assert_eq!(concealed.previous_anchor.as_ref().map(|a| a.range.clone()), Some(2..2));
    assert_eq!(concealed.matched_previous, Some(0), "previous_key matches concealed-interior caret 2..2");
    let c_inside = concealed.highlights[0].as_ref().expect("field concealed-interior caret");
    let c_lead = concealed.highlights[1].as_ref().expect("field concealed leading-edge caret");
    let c_trail = concealed.highlights[2].as_ref().expect("field concealed trailing-edge caret");
    let c_static = concealed.highlights[3].as_ref().expect("static text concealed-interior caret");
    assert_eq!(c_inside.range, 2..2, "field caret inside concealed 0..4 must report authored 2..2");
    assert_eq!(c_lead.range, 0..0, "field caret at concealed start 0..0 must report authored 0..0");
    assert_eq!(c_trail.range, 4..4, "field caret at concealed end 4..4 must report authored 4..4");
    assert_eq!(c_static.range, 2..2, "static caret inside concealed 0..4 must report authored 2..2");
    assert!(
        (c_inside.viewport_rect[0] - c_lead.viewport_rect[0]).abs() < 1e-4
            && (c_inside.viewport_rect[0] - c_trail.viewport_rect[0]).abs() < 1e-4,
        "all three concealed carets render at display byte 0: inside={:?} lead={:?} trail={:?}",
        c_inside.viewport_rect,
        c_lead.viewport_rect,
        c_trail.viewport_rect,
    );

    // Unconceal back to the full string: pre-commit anchor captured from the concealed state must
    // still be 2..2 and match the unconcealed 2..2 caret on both field and static text.
    rt.update(|s, tx| {
        s.edit.set_concealed(std::iter::empty());
        s.conceal_static = false;
        let q = HighlightLayoutQuery::new("scroll", ["inside", "lead", "trail", "static-inside"])
            .previous_key("static-inside");
        tx.read_highlights_after_layout_with(q, |s: &mut App, batch, tx| {
            s.batch = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);
    let restored = rt.state.batch.take().expect("unconcealed batch");
    assert_eq!(restored.previous_anchor.as_ref().map(|a| a.range.clone()), Some(2..2));
    assert_eq!(restored.matched_previous, Some(3), "static concealed-interior anchor matches after unconceal");
    let r_inside = restored.highlights[0].as_ref().expect("restored field inside caret");
    let r_lead = restored.highlights[1].as_ref().expect("restored field lead caret");
    let r_trail = restored.highlights[2].as_ref().expect("restored field trail caret");
    let r_static = restored.highlights[3].as_ref().expect("restored static inside caret");
    assert_eq!(r_inside.range, 2..2);
    assert_eq!(r_lead.range, 0..0);
    assert_eq!(r_trail.range, 4..4);
    assert_eq!(r_static.range, 2..2);
    assert!(
        r_lead.viewport_rect[0] < r_inside.viewport_rect[0]
            && r_inside.viewport_rect[0] < r_trail.viewport_rect[0],
        "unconcealed carets spread across 0 < 2 < 4: lead={:?} inside={:?} trail={:?}",
        r_lead.viewport_rect,
        r_inside.viewport_rect,
        r_trail.viewport_rect,
    );
}
