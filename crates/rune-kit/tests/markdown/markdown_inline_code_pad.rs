use rune::render::{KIND_GLYPH, KIND_RECT};
use rune::{Color, Cx, El, Env, Runtime, TextStyle, col};
use rune_kit::{Markdown, MarkdownStyle};

const SOURCE: &str = "1. Put a small script before `</head>` on every page of example.com. I'll send you the exact code and test it.\n2. Add one line where a letter is sent, so it gets counted. I'll send you that line as well.\n3. Add a sentence to your privacy page about it.";
const CODE_BG: Color = Color { r: 0.12, g: 0.55, b: 0.34, a: 1.0 };
const SUBSET_NO_U202F: &[u8] = include_bytes!("../../../rune/tests/coretext/Inter-Bold-subset.ttf");

struct ListCase {
    pad: f32,
    body: TextStyle,
}

fn list_view(c: &ListCase, _: &mut Cx<ListCase>) -> El {
    let style = MarkdownStyle::neutral(false)
        .body_font(c.body)
        .list(24.0, 8.0)
        .inline_code_bg(Color::BLACK.alpha(0.08))
        .inline_code_font(1.0, 500.0)
        .inline_code_pad(c.pad);
    // Wrap the fixed-width column inside a root container so `apply_root_sizing` does not stretch it.
    col()
        .w_full()
        .h_full()
        .items_start()
        .child(col().key("col").w(340.0).child(Markdown::new(SOURCE).render(&style).key("md")))
}

fn find_suffix<S>(rt: &Runtime<S>, suffix: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn find_key<S>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn glyph_quads_in<S>(rt: &Runtime<S>, x0: f32, x1: f32, y0: f32, y1: f32, scale: f32) -> Vec<[f32; 4]> {
    let mut out: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_GLYPH && i.rect[2] > 0.0 && i.rect[3] > 0.0)
        .map(|i| [i.rect[0] / scale, i.rect[1] / scale, i.rect[2] / scale, i.rect[3] / scale])
        .filter(|r| {
            let cx = r[0] + r[2] * 0.5;
            let cy = r[1] + r[3] * 0.5;
            cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1
        })
        .collect();
    out.sort_by(|a, b| a[0].total_cmp(&b[0]));
    out
}

fn chip_rects<S>(rt: &Runtime<S>, scale: f32) -> Vec<[f32; 4]> {
    let want = CODE_BG.premul(1.0);
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_RECT && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3))
        .map(|i| [i.rect[0] / scale, i.rect[1] / scale, i.rect[2] / scale, i.rect[3] / scale])
        .collect()
}

/// Regression for #3823: increasing `inline_code_pad` (0.0, 3.5, 6.0, 12.0) must never grow the
/// line's height, shift following list items down, or drop line 1's baseline below marker `1.`.
#[test]
fn inline_code_pad_keeps_list_item_height_and_marker_baseline_invariant() {
    let body = TextStyle::new(14.0, 430.0).lh(23.0);
    for scale in [1.0_f32, 1.5_f32, 2.0_f32] {
        let measure = |pad: f32| {
            let mut rt = Runtime::new(ListCase { pad, body }, list_view, (480.0, 400.0), Env::new(false, scale));
            rt.frame(0.0);
            let i0 = find_suffix(&rt, "/i0").rect;
            let i1 = find_suffix(&rt, "/i1").rect;
            let i2 = find_suffix(&rt, "/i2").rect;
            // Tallest glyph in marker column is digit `1` (flat bottom on baseline).
            let marker_glyphs = glyph_quads_in(&rt, i0[0], i0[0] + 24.0, i0[1], i0[1] + 28.0, scale);
            let one = marker_glyphs
                .iter()
                .copied()
                .max_by(|a, b| a[3].total_cmp(&b[3]))
                .expect("marker `1` glyph");
            // Leftmost glyph in item 1 line 1 body is uppercase `P` (flat bottom on baseline).
            let body_glyphs = glyph_quads_in(&rt, i0[0] + 24.0, i0[0] + 64.0, i0[1], i0[1] + 32.0, scale);
            let cap_p = body_glyphs[0];
            (i0[3], i1[1], i2[1], one[1] + one[3], cap_p[1], cap_p[1] + cap_p[3])
        };

        let (h0, y1_0, y2_0, marker_bot_0, p_top_0, p_bot_0) = measure(0.0);
        for pad in [0.0_f32, 3.5, 6.0, 12.0] {
            let (h, y1, y2, marker_bot, p_top, p_bot) = measure(pad);
            assert!(
                (h - h0).abs() < 1e-3,
                "scale={scale} pad={pad}: item 1 height grew ({h0:.4} -> {h:.4})"
            );
            assert!(
                (y1 - y1_0).abs() < 1e-3 && (y2 - y2_0).abs() < 1e-3,
                "scale={scale} pad={pad}: following items shifted (i1 {y1_0:.4}->{y1:.4}, i2 {y2_0:.4}->{y2:.4})"
            );
            assert!(
                (p_top - p_top_0).abs() < 0.02 && (p_bot - p_bot_0).abs() < 0.02,
                "scale={scale} pad={pad}: line 1 text dropped (top {p_top_0:.3}->{p_top:.3}, bot {p_bot_0:.3}->{p_bot:.3})"
            );
            assert!(
                (p_bot - marker_bot).abs() <= 1.0 && (marker_bot - marker_bot_0).abs() < 0.02,
                "scale={scale} pad={pad}: line 1 baseline ({p_bot:.3}) diverged from marker `1.` ({marker_bot:.3})"
            );
        }
    }
}

/// Horizontal padding still expands both the surrounding advance and the painted chip pill by
/// ~`pad` points per side (including inside right-aligned table cells and with paragraph tracking).
#[test]
fn inline_code_pad_expands_horizontal_chip_and_table_width() {
    struct FitCase {
        src: &'static str,
        pad: f32,
        tracking: f32,
        fixed_w: Option<f32>,
    }
    fn fit_view(c: &FitCase, _: &mut Cx<FitCase>) -> El {
        let style = MarkdownStyle::neutral(true)
            .body_font(TextStyle::new(14.0, 430.0).lh(23.0).tracking(c.tracking))
            .inline_code_bg(CODE_BG)
            .inline_code_font(1.0, 500.0)
            .inline_code_pad(c.pad);
        let box_el = match c.fixed_w {
            Some(w) => col().key("box").w(w),
            None => col().key("box").max_w(500.0).min_w(0.0),
        };
        col()
            .w_full()
            .h_full()
            .items_start()
            .child(box_el.child(Markdown::new(c.src).render(&style).key("md").min_w(0.0)))
    }
    let run = |src: &'static str, pad: f32, tracking: f32, fixed_w: Option<f32>| {
        let mut rt = Runtime::new(FitCase { src, pad, tracking, fixed_w }, fit_view, (600.0, 300.0), Env::new(true, 1.0));
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        rt
    };

    for tracking in [0.0_f32, 1.5_f32] {
        let base_rt = run("Run `</head>` now", 0.0, tracking, None);
        let base_box = find_key(&base_rt, "box").rect;
        let base_chip = chip_rects(&base_rt, 1.0)[0];
        for pad in [3.5_f32, 6.0, 12.0] {
            let rt = run("Run `</head>` now", pad, tracking, None);
            let b = find_key(&rt, "box").rect;
            let chips = chip_rects(&rt, 1.0);
            assert_eq!(chips.len(), 1);
            let box_growth = b[2] - base_box[2];
            let chip_growth = chips[0][2] - base_chip[2];
            assert!(
                (box_growth - 2.0 * pad).abs() <= 1.5,
                "tracking={tracking} pad={pad}: expected ~{:.1} pt box growth, got {box_growth:.2}",
                2.0 * pad
            );
            assert!(
                (chip_growth - 2.0 * pad).abs() <= 2.0,
                "tracking={tracking} pad={pad}: expected ~{:.1} pt chip growth, got {chip_growth:.2}",
                2.0 * pad
            );
            assert!(
                (b[3] - base_box[3]).abs() < 1e-3,
                "tracking={tracking} pad={pad}: paragraph height changed ({:.3} -> {:.3})",
                base_box[3], b[3]
            );
        }
    }

    // Table cell column measurement (`content_widths_styled`) counts expanded `inline_code_pad`.
    let table_src = "| h |\n|---:|\n| `</head>` |\n";
    let base_table = run(table_src, 0.0, 0.0, Some(320.0));
    let base_cell = find_suffix(&base_table, "/r0/c0").rect;
    let base_t_chip = chip_rects(&base_table, 1.0)[0];
    let base_right_inset = (base_cell[0] + base_cell[2]) - (base_t_chip[0] + base_t_chip[2]);
    for pad in [3.5_f32, 6.0, 12.0] {
        let rt = run(table_src, pad, 0.0, Some(320.0));
        let cell = find_suffix(&rt, "/r0/c0").rect;
        let growth = cell[2] - base_cell[2];
        assert!(
            (growth - 2.0 * pad).abs() <= 1.5,
            "table pad={pad}: expected ~{:.1} pt column growth, got {growth:.2}",
            2.0 * pad
        );
        assert!(
            (cell[3] - base_cell[3]).abs() < 1e-3,
            "table pad={pad}: cell height changed ({:.3} -> {:.3})",
            base_cell[3], cell[3]
        );
        let chip = chip_rects(&rt, 1.0)[0];
        let right_inset = (cell[0] + cell[2]) - (chip[0] + chip[2]);
        assert!(
            (right_inset - base_right_inset).abs() <= 1.5,
            "table pad={pad}: chip right inset ({right_inset:.2}) drifted from pad=0 inset ({base_right_inset:.2})"
        );
    }
}

/// A body font that has no `U+202F` glyph (forcing fallback for `CodePad`) keeps exact line
/// height across `pad = 0.0, 3.5, 6.0, 12.0` as well.
#[test]
fn inline_code_pad_invariant_with_font_missing_u202f() {
    let body = TextStyle::new(14.0, 700.0).lh(23.0);
    let measure = |pad: f32| {
        let mut rt = Runtime::new(ListCase { pad, body }, list_view, (480.0, 400.0), Env::new(false, 1.0));
        let loaded = rt.add_font(SUBSET_NO_U202F.to_vec());
        assert!(!loaded.is_empty(), "subset font should register");
        rt.frame(0.0);
        find_suffix(&rt, "/i0").rect[3]
    };
    let h0 = measure(0.0);
    for pad in [3.5_f32, 6.0, 12.0] {
        let h = measure(pad);
        assert!((h - h0).abs() < 1e-3, "missing-U+202F font pad={pad}: height grew ({h0:.4} -> {h:.4})");
    }
}

/// Selecting and copying markdown with large `inline_code_pad` omits synthetic `CodePad` bytes
/// (`U+202F`, bidi isolates, and `U+200B`).
#[test]
fn inline_code_pad_stays_uncopied_at_large_padding() {
    for pad in [6.0_f32, 12.0] {
        let mut rt = Runtime::new(
            pad,
            |&p: &f32, _: &mut Cx<f32>| {
                let style = MarkdownStyle::neutral(false)
                    .body_font(TextStyle::new(14.0, 430.0).lh(23.0))
                    .list(24.0, 8.0)
                    .inline_code_pad(p);
                col()
                    .w_full()
                    .h_full()
                    .items_start()
                    .child(col().w(340.0).child(Markdown::new(SOURCE).selectable(true).render(&style).key("md")))
            },
            (480.0, 400.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        let copied = rt.selected_text().expect("selected text");
        assert!(
            copied.contains("Put a small script before </head> on every page of example.com."),
            "pad={pad}: copied text missing expected inline code content: {copied:?}"
        );
        assert!(
            !copied.chars().any(|c| matches!(c, '\u{202f}' | '\u{2066}' | '\u{2069}' | '\u{200b}')),
            "pad={pad}: copied text leaked synthetic CodePad characters: {copied:?}"
        );
    }
}
