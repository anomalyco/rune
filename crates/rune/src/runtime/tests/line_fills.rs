//! Headless Runtime tests for `LineFill` and `El::line_fills` / `El::line_fill`.

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::{Env, Ime, LineFill, TextEdit, TextStyle};

const CODE_BG: Color = Color { r: 0.15, g: 0.25, b: 0.45, a: 1.0 };
const QUOTE_BAR: Color = Color { r: 0.85, g: 0.45, b: 0.15, a: 1.0 };

fn approx_color(inst: &[f32; 4], c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    (inst[0] - want[0]).abs() < 0.03
        && (inst[1] - want[1]).abs() < 0.03
        && (inst[2] - want[2]).abs() < 0.03
        && (inst[3] - want[3]).abs() < 0.03
}

#[test]
fn line_fills_paint_full_width_bg_and_left_bar_under_glyphs() {
    struct S {
        edit: TextEdit,
        fills: Vec<LineFill>,
        width: f32,
    }
    let doc = "intro\n```\nlet x = 1;\n\nlet y = 2;\n```\n> quoted note that wraps across lines when narrow";
    let code_start = doc.find("```").unwrap();
    let code_end = doc.rfind("```").unwrap() + 3;
    let quote_start = doc.find("> quoted").unwrap();
    let quote_end = doc.len();

    let view = |s: &S, _: &mut Cx<S>| {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .w(s.width)
            .min_h(160.0)
            .padding(8.0);
        if let Some((first, rest)) = s.fills.split_first() {
            field = field.line_fill(*first).line_fills(rest.iter().copied());
        }
        col().key("root").padding(10.0).child(field)
    };

    let mut rt_plain = Runtime::new(
        S { edit: TextEdit::new(doc), fills: Vec::new(), width: 320.0 },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    assert!(!rt_plain.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)));
    assert!(!rt_plain.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, QUOTE_BAR)));
    let a11y_plain = rt_plain.accessibility_tree();

    let fills = vec![
        LineFill::new(code_start, code_end).bg(CODE_BG).radius(8.0),
        LineFill::new(quote_start, quote_end).left_bar(3.0, QUOTE_BAR),
    ];
    let mut rt = Runtime::new(
        S { edit: TextEdit::new(doc), fills, width: 320.0 },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(rt.state.edit.is_plain());
    assert_eq!(rt.state.edit.history_len(), (0, 0));
    let a11y_filled = rt.accessibility_tree();
    let val = |t: &rune_a11y::TreeUpdate| {
        t.nodes.iter().find(|(_, n)| n.role() == rune_a11y::Role::MultilineTextInput || n.role() == rune_a11y::Role::TextInput)
            .and_then(|(_, n)| n.value().map(str::to_owned))
    };
    assert_eq!(val(&a11y_filled), val(&a11y_plain));

    let bg_idx = rt.instances.iter().position(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG))
        .expect("code block LineFill::bg emits a rect");
    let bar_idx = rt.instances.iter().position(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, QUOTE_BAR))
        .expect("quote LineFill::left_bar emits a bar rect");
    let first_glyph_idx = rt.instances.iter().position(|q| q.kind() == Some(crate::render::Kind::Glyph))
        .expect("field emits text glyphs");

    assert!(bg_idx < first_glyph_idx, "LineFill::bg ({bg_idx}) must paint under glyphs ({first_glyph_idx})");
    assert!(bar_idx < first_glyph_idx, "LineFill::left_bar ({bar_idx}) must paint under glyphs ({first_glyph_idx})");

    let bg = rt.instances[bg_idx];
    let bar = rt.instances[bar_idx];
    assert!((bg.rect[2] - 304.0).abs() < 1.5, "LineFill::bg spans full field inner width: {:?}", bg.rect);
    assert!((bg.radii[0] - 8.0).abs() < 0.01, "custom radius preserved: {:?}", bg.radii);
    assert!(bg.rect[3] >= 90.0, "multi-line code block height: {:?}", bg.rect);
    assert!((bar.rect[0] - bg.rect[0]).abs() < 0.5, "left_bar aligns with fill left edge: {:?} vs {:?}", bar.rect, bg.rect);
    assert!((bar.rect[2] - 3.0).abs() < 0.5, "left_bar width is 3pt: {:?}", bar.rect);
    assert!(bar.rect[1] >= bg.rect[1] + bg.rect[3] - 1.0, "quote bar starts below code block");

    rt.update(|s, _| s.width = 160.0);
    rt.frame(0.0);
    let tall_bar = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, QUOTE_BAR)).unwrap();
    assert!(tall_bar.rect[3] > bar.rect[3] + 15.0, "wrapped quote bar grows vertically: {} -> {}", bar.rect[3], tall_bar.rect[3]);
}

#[test]
fn line_fills_shift_cleanly_across_ime_preedit_and_ignore_empty_or_secure_fields() {
    struct S {
        edit: TextEdit,
        code: (usize, usize),
        secure: bool,
    }
    let doc = "alpha\nline1\nline2\nomega";
    let code_start = doc.find("line1").unwrap();
    let code_end = doc.find("line2").unwrap() + "line2".len();

    let view = |s: &S, _: &mut Cx<S>| {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .w(240.0)
            .line_fills([
                LineFill::new(s.code.0, s.code.1).bg(CODE_BG),
                LineFill::new(3, 3).bg(QUOTE_BAR),
                LineFill::new(8, 4).bg(QUOTE_BAR),
                LineFill::new(0, 5),
                LineFill::new(0, 5).left_bar(0.0, QUOTE_BAR),
            ]);
        if s.secure {
            field = field.secure();
        }
        col().key("root").child(field)
    };

    let mut rt = Runtime::new(
        S { edit: TextEdit::new(doc), code: (code_start, code_end), secure: false },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let fills_of = |rt: &Runtime<S>| -> Vec<LineFill> {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap().text().unwrap().cold.line_fills.clone()
    };
    assert_eq!(fills_of(&rt).len(), 1, "only the valid visible LineFill is kept");
    assert_eq!(fills_of(&rt)[0].range(), code_start..code_end);

    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_caret(0);
        s.edit.ime(&Ime::Preedit("あ".into(), None, Vec::new()));
    });
    rt.frame(0.0);
    let shift = "あ".len();
    assert_eq!(fills_of(&rt)[0].range(), (code_start + shift)..(code_end + shift));

    rt.update(|s, _| {
        s.edit.ime(&Ime::Commit(String::new()));
        s.edit.set_caret(code_start + 2);
        s.edit.ime(&Ime::Preedit("漢字".into(), None, Vec::new()));
    });
    rt.frame(0.0);
    let inside_shift = "漢字".len();
    assert_eq!(fills_of(&rt).len(), 1, "IME preedit inside a LineFill keeps one contiguous fill");
    assert_eq!(fills_of(&rt)[0].range(), code_start..(code_end + inside_shift));
    let bg_count = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)).count();
    assert_eq!(bg_count, 1, "one contiguous background rect during IME composition");

    rt.update(|s, _| {
        s.edit.ime(&Ime::Commit(String::new()));
        s.secure = true;
    });
    rt.frame(0.0);
    assert!(fills_of(&rt).is_empty(), "secure field must not retain line_fills");
    assert!(!rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)));
}

#[test]
fn line_fills_work_on_static_and_rtl_text_and_empty_text_emits_nothing() {
    let view = |body: &String, _: &mut Cx<String>| {
        col().key("root").child(
            text(body.clone())
                .key("t")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .w(260.0)
                .wrap()
                .line_fill(LineFill::new(0, body.len()).bg(CODE_BG).left_bar(2.0, QUOTE_BAR)),
        )
    };
    let mut rt_empty = Runtime::new(String::new(), view, (300.0, 80.0), Env::new(true, 1.0));
    rt_empty.frame(0.0);
    assert!(!rt_empty.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)));

    let mut rt_rtl = Runtime::new("שלום עולם\nשורה שנייה".into(), view, (300.0, 100.0), Env::new(true, 1.0));
    rt_rtl.frame(0.0);
    let bg = rt_rtl.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)).unwrap();
    let bar = rt_rtl.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, QUOTE_BAR)).unwrap();
    assert!((bg.rect[2] - 260.0).abs() < 1.5);
    assert!(bg.rect[3] >= 35.0);
    assert!((bar.rect[2] - 2.0).abs() < 0.5);
}

#[test]
fn line_fill_outset_clamping_equality_hash_and_el_sizes() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash_of = |f: LineFill| -> u64 {
        let mut h = DefaultHasher::new();
        f.hash(&mut h);
        h.finish()
    };

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    let base = LineFill::new(2, 10).bg(CODE_BG).left_bar(2.0, QUOTE_BAR).radius(4.0);
    assert_eq!(base.outset_x.to_bits(), 0);
    assert_eq!(base.outset_y.to_bits(), 0);
    assert_eq!(base, base.outset(0.0, 0.0));
    assert_eq!(hash_of(base), hash_of(base.outset(0.0, 0.0)));

    for bad in [-0.0_f32, -1.0, -100.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let clamped = base.outset(bad, bad);
        assert_eq!(clamped.outset_x.to_bits(), 0.0_f32.to_bits(), "bad x={bad:?}");
        assert_eq!(clamped.outset_y.to_bits(), 0.0_f32.to_bits(), "bad y={bad:?}");
        assert_eq!(clamped, base, "bad={bad:?} must clamp to default +0.0");
        assert_eq!(hash_of(clamped), hash_of(base));

        let cx = base.outset(6.0, 2.0).outset_x(bad);
        assert_eq!(cx.outset_x.to_bits(), 0.0_f32.to_bits());
        assert_eq!(cx.outset_y, 2.0);
        let cy = base.outset(6.0, 2.0).outset_y(bad);
        assert_eq!(cy.outset_x, 6.0);
        assert_eq!(cy.outset_y.to_bits(), 0.0_f32.to_bits());

        let r = base.radius(bad);
        assert_eq!(r.radius.to_bits(), 0.0_f32.to_bits());
    }

    let both = base.outset(6.0, 1.5);
    let chained = base.outset_x(6.0).outset_y(1.5);
    assert_eq!(both, chained);
    assert_eq!(hash_of(both), hash_of(chained));

    let diff_x = base.outset(7.0, 1.5);
    let diff_y = base.outset(6.0, 2.5);
    assert_ne!(both, diff_x);
    assert_ne!(both, diff_y);
    assert_ne!(hash_of(both), hash_of(diff_x));
    assert_ne!(hash_of(both), hash_of(diff_y));
}

#[test]
fn line_fill_outset_expands_bg_and_left_bar_without_shifting_glyphs() {
    struct S {
        edit: TextEdit,
        code: (usize, usize),
        quote: (usize, usize),
        outset: Option<(f32, f32)>,
    }
    let doc = "before\nfirst code line\nsecond code line\nthird code line\nafter\nquote line";
    let code = (doc.find("first code").unwrap(), doc.find("third code line").unwrap() + "third code line".len());
    let quote = (doc.find("quote line").unwrap(), doc.len());

    let view = |s: &S, _: &mut Cx<S>| {
        let mut code_fill = LineFill::new(s.code.0, s.code.1)
            .bg(CODE_BG)
            .left_bar(3.0, QUOTE_BAR)
            .radius(3.0);
        let mut quote_fill = LineFill::new(s.quote.0, s.quote.1).left_bar(2.0, QUOTE_BAR);
        if let Some((ox, oy)) = s.outset {
            code_fill = code_fill.outset(ox, oy);
            quote_fill = quote_fill.outset(ox, oy);
        }
        col().key("root").padding(20.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("field")
                .w(280.0)
                .min_h(180.0)
                .padding(12.0)
                .line_fills([code_fill, quote_fill]),
        )
    };

    let glyph_rects = |rt: &Runtime<S>| -> Vec<[f32; 4]> {
        rt.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
            .map(|q| q.rect)
            .collect()
    };
    let find_rects = |rt: &Runtime<S>, c: Color| -> Vec<crate::render::Instance> {
        rt.instances
            .iter()
            .copied()
            .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, c))
            .collect()
    };

    for scale in [1.0_f32, 2.0_f32] {
        let mut rt = Runtime::new(
            S { edit: TextEdit::new(doc), code, quote, outset: Some((0.0, 0.0)) },
            view,
            (400.0, 300.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);

        let base_glyphs = glyph_rects(&rt);
        let base_bgs = find_rects(&rt, CODE_BG);
        let base_bars = find_rects(&rt, QUOTE_BAR);
        assert_eq!(base_bgs.len(), 1, "merged multi-line fill emits one bg rect");
        assert_eq!(base_bars.len(), 2, "code bar + standalone quote bar");
        let base_bg = base_bgs[0].rect;
        let base_code_bar = base_bars[0].rect;
        let base_quote_bar = base_bars[1].rect;

        // Default omitted outset matches explicit (0.0, 0.0) bit-for-bit.
        let mut rt_default = Runtime::new(
            S { edit: TextEdit::new(doc), code, quote, outset: None },
            view,
            (400.0, 300.0),
            Env::new(true, scale),
        );
        rt_default.frame(0.0);
        assert_eq!(find_rects(&rt_default, CODE_BG)[0].rect, base_bg);
        assert_eq!(find_rects(&rt_default, QUOTE_BAR)[0].rect, base_code_bar);

        // Update outset dynamically (also verifies PaintKeep invalidation on outset change).
        let (ox_pt, oy_pt) = (6.0_f32, 1.0_f32);
        let (ox, oy) = (ox_pt * scale, oy_pt * scale);
        rt.update(|s, _| s.outset = Some((ox_pt, oy_pt)));
        rt.frame(0.0);

        let pad_glyphs = glyph_rects(&rt);
        assert_eq!(pad_glyphs, base_glyphs, "outset must not move any glyph (scale={scale})");

        let pad_bgs = find_rects(&rt, CODE_BG);
        let pad_bars = find_rects(&rt, QUOTE_BAR);
        assert_eq!(pad_bgs.len(), 1, "multi-line range remains one merged bg rect");
        let pad_bg = pad_bgs[0].rect;
        let pad_code_bar = pad_bars[0].rect;
        let pad_quote_bar = pad_bars[1].rect;

        assert!((pad_bg[0] - (base_bg[0] - ox)).abs() < 1e-4, "bg x: {pad_bg:?} vs {base_bg:?}");
        assert!((pad_bg[1] - (base_bg[1] - oy)).abs() < 1e-4, "bg y (above first line): {pad_bg:?} vs {base_bg:?}");
        assert!((pad_bg[2] - (base_bg[2] + 2.0 * ox)).abs() < 1e-4, "bg w: {pad_bg:?} vs {base_bg:?}");
        assert!((pad_bg[3] - (base_bg[3] + 2.0 * oy)).abs() < 1e-4, "bg h (top first + bottom last): {pad_bg:?} vs {base_bg:?}");

        assert!((pad_code_bar[0] - pad_bg[0]).abs() < 1e-4, "left_bar aligns with expanded bg left edge");
        assert!((pad_code_bar[1] - (base_code_bar[1] - oy)).abs() < 1e-4, "left_bar top expands by oy");
        assert!((pad_code_bar[2] - base_code_bar[2]).abs() < 1e-4, "left_bar width unchanged");
        assert!((pad_code_bar[3] - (base_code_bar[3] + 2.0 * oy)).abs() < 1e-4, "left_bar height expands by 2*oy");

        assert!((pad_quote_bar[0] - (base_quote_bar[0] - ox)).abs() < 1e-4, "standalone left_bar shifts left by ox");
        assert!((pad_quote_bar[1] - (base_quote_bar[1] - oy)).abs() < 1e-4, "standalone left_bar top expands by oy");
        assert!((pad_quote_bar[3] - (base_quote_bar[3] + 2.0 * oy)).abs() < 1e-4, "standalone left_bar height expands by 2*oy");
    }
}

#[test]
fn line_fill_outset_rtl_ime_preservation_and_offscreen_bleed_culling() {
    const RTL_BODY: &str = "שלום עולם\nשורה שנייה";
    let make_rtl = |ox: f32, oy: f32| {
        let mut rt = Runtime::new(
            (ox, oy),
            |&(ox, oy): &(f32, f32), _: &mut Cx<(f32, f32)>| {
                col().key("root").padding(20.0).child(
                    text(RTL_BODY)
                        .key("t")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .w(240.0)
                        .wrap()
                        .line_fill(
                            LineFill::new(0, RTL_BODY.len())
                                .bg(CODE_BG)
                                .left_bar(2.0, QUOTE_BAR)
                                .outset(ox, oy),
                        ),
                )
            },
            (320.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let rt0 = make_rtl(0.0, 0.0);
    let rt1 = make_rtl(6.0, 1.5);
    let glyphs = |rt: &Runtime<(f32, f32)>| -> Vec<[f32; 4]> {
        rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect).collect()
    };
    assert_eq!(glyphs(&rt0), glyphs(&rt1), "RTL glyphs must not shift with outset");
    let bg0 = rt0.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)).unwrap().rect;
    let bg1 = rt1.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG)).unwrap().rect;
    let bar1 = rt1.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, QUOTE_BAR)).unwrap().rect;
    assert!((bg1[0] - (bg0[0] - 6.0)).abs() < 1e-4);
    assert!((bg1[1] - (bg0[1] - 1.5)).abs() < 1e-4);
    assert!((bg1[2] - (bg0[2] + 12.0)).abs() < 1e-4);
    assert!((bg1[3] - (bg0[3] + 3.0)).abs() < 1e-4);
    assert!((bar1[0] - bg1[0]).abs() < 1e-4);

    // IME preedit range mapping preserves outset values.
    let mut rt_ime = Runtime::new(
        TextEdit::new("ab\ncd"),
        |edit: &TextEdit, _: &mut Cx<TextEdit>| {
            col().key("root").child(
                text_input(edit, TextStyle::new(14.0, 400.0).lh(20.0))
                    .key("f")
                    .w(200.0)
                    .line_fill(LineFill::new(3, 5).bg(CODE_BG).outset(6.0, 1.5)),
            )
        },
        (240.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_ime.update(|e, _| {
        e.focused = true;
        e.set_caret(0);
        e.ime(&Ime::Preedit("あ".into(), None, Vec::new()));
    });
    rt_ime.frame(0.0);
    let mapped = rt_ime
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("f"))
        .unwrap()
        .text()
        .as_ref()
        .unwrap()
        .cold
        .line_fills[0];
    assert_eq!((mapped.outset_x, mapped.outset_y), (6.0, 1.5));

    // Paint bleed keeps a text node positioned just past the viewport edge from being culled when
    // its LineFill outset reaches into view.
    let plain_el = text("plain");
    assert_eq!(plain_el.text.as_ref().unwrap().line_fill_outset_pt(), 0.0);
    assert_eq!(plain_el.text.as_ref().unwrap().paint_bleed_pt(), 0.0);

    let mut rt_edge = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().key("root").child(
                text("below")
                    .key("edge")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .w(120.0)
                    .h(20.0)
                    .offset(0.0, 108.0)
                    .line_fill(LineFill::new(0, 5).bg(CODE_BG).outset(0.0, 16.0)),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_edge.frame(0.0);
    let edge_node = rt_edge.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("edge")).unwrap();
    assert_eq!(edge_node.text().unwrap().line_fill_outset_pt(), 16.0);
    assert_eq!(edge_node.text().unwrap().paint_bleed_pt(), 16.0);
    let edge_bg = rt_edge
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, CODE_BG))
        .expect("LineFill vertical outset reaching into viewport must not be culled");
    assert!(edge_bg.rect[1] < 100.0, "outset top enters viewport: {:?}", edge_bg.rect);
}
