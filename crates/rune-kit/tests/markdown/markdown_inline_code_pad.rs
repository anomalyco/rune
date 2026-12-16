use rune::render::{KIND_GLYPH, KIND_RECT};
use rune::{Color, Cx, El, Env, Family, Runtime, TextStyle, col, row};
use rune_kit::{Kit, Markdown, MarkdownStyle};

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
const INTER_REGULAR: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

/// Builds a minimal Format 0 `name` table (Windows en-US UTF-16BE) renaming an SFNT face.
fn rename_sfnt_with_tables(base: &[u8], family: &str, extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len() + 1);
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if tag != *b"name" && !extra.iter().any(|(t, _)| *t == tag) {
            tables.push((tag, base[off..off + len].to_vec()));
        }
    }
    let ps = family.replace(' ', "");
    let entries: [(u16, &str); 5] = [(1, family), (2, "Regular"), (4, family), (6, &ps), (16, family)];
    let (mut str_data, mut records) = (Vec::new(), Vec::new());
    for (name_id, val) in entries {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        records.push((name_id, (str_data.len() as u16) - offset, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);
    tables.push((*b"name", name));
    for (tag, data) in extra {
        tables.push((*tag, data.clone()));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&base[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn synthetic_trak_tables() -> [([u8; 4], Vec<u8>); 2] {
    let mut stat = Vec::with_capacity(20);
    stat.extend_from_slice(&1u16.to_be_bytes());
    stat.extend_from_slice(&1u16.to_be_bytes());
    stat.extend_from_slice(&8u16.to_be_bytes());
    stat.extend_from_slice(&0u16.to_be_bytes());
    stat.extend_from_slice(&0u32.to_be_bytes());
    stat.extend_from_slice(&0u16.to_be_bytes());
    stat.extend_from_slice(&0u32.to_be_bytes());
    stat.extend_from_slice(&2u16.to_be_bytes());

    let sizes: [f32; 5] = [12.0, 13.0, 14.0, 24.0, 28.0];
    let vals: [i16; 5] = [0, -12, -22, 6, 28];
    let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
    let size_table = 12 + 8 + 8;
    let values = size_table + sizes.len() * 4;
    let mut trak = vec![0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0];
    trak.extend_from_slice(&1u16.to_be_bytes());
    trak.extend_from_slice(&(sizes.len() as u16).to_be_bytes());
    trak.extend_from_slice(&(size_table as u32).to_be_bytes());
    trak.extend_from_slice(&fixed(0.0));
    trak.extend_from_slice(&0u16.to_be_bytes());
    trak.extend_from_slice(&(values as u16).to_be_bytes());
    for s in sizes {
        trak.extend_from_slice(&fixed(s));
    }
    for v in vals {
        trak.extend_from_slice(&v.to_be_bytes());
    }
    [(*b"STAT", stat), (*b"trak", trak)]
}

/// Regression for #5436: shrink-wrapped Markdown paragraphs and bullets ending in inline code
/// stay on a single line without vertical overflow at both 1× and 2× Retina scale across zero and
/// non-zero `inline_code_pad`, negative tracking, `'trak' 0`, and AAT-tracked `U+202F` fallback
/// fonts, while constrained narrow widths still wrap.
#[test]
fn shrink_wrapped_inline_code_at_2x_scale_stays_single_line_without_overflow() {
    struct WrapCase {
        src: &'static str,
        pad: f32,
        body: TextStyle,
        row_bubble: bool,
        fixed_w: Option<f32>,
    }

    fn wrap_view(c: &WrapCase, _: &mut Cx<WrapCase>) -> El {
        let k = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&k).body_font(c.body).inline_code_pad(c.pad);
        let md = Markdown::new(c.src).render(&style).key("md");
        if let Some(w) = c.fixed_w {
            return col().w_full().items_start().child(col().key("bubble").w(w).child(md));
        }
        if c.row_bubble {
            let bubble = col().key("bubble").child(col().w_full().px(12.0).child(md));
            col().w_full().items_start().child(row().w_full().child(bubble.shrink().min_w(0.0)))
        } else {
            col().w_full().items_start().child(col().key("bubble").child(md))
        }
    }

    let trak_font = rename_sfnt_with_tables(INTER_REGULAR, "TrakSans5436", &synthetic_trak_tables());
    let no_nnbsp_font = rename_sfnt_with_tables(SUBSET_NO_U202F, "NoNarrow5436", &[]);

    let line_h = 22.4_f32;
    let long_bullet = "- Shrink-wrapped markdown list item stays on one line when ending in `cargo test --workspace`";
    let families = [
        Family::Sans,
        Family::Named("TrakSans5436"),
        Family::Named("NoNarrow5436, TrakSans5436"),
    ];

    let max_md_text_h = |rt: &Runtime<WrapCase>| -> f32 {
        let leaves: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| e.text_size.is_some() && e.path.contains("/md/"))
            .collect();
        assert!(
            leaves.iter().any(|e| e.key.as_deref() == Some("b0")),
            "expected markdown paragraph leaf `b0`"
        );
        leaves.iter().map(|e| e.text_size.unwrap()[1]).fold(0.0_f32, f32::max)
    };

    for scale in [1.0_f32, 2.0_f32] {
        let init = WrapCase {
            src: "Run `cargo test`",
            pad: 3.5,
            body: TextStyle::new(14.0, 400.0).lh(line_h),
            row_bubble: true,
            fixed_w: None,
        };
        let mut rt = Runtime::new(init, wrap_view, (1390.0, 600.0), Env::new(true, scale));
        assert!(!rt.add_font(trak_font.clone()).is_empty(), "trak font must register");
        assert!(!rt.add_font(no_nnbsp_font.clone()).is_empty(), "subset font must register");
        let mut t = 0.0_f64;

        for family in families {
            for pad in [0.0_f32, 3.5_f32, 6.0_f32] {
                for (tracking, features) in [(0.0_f32, ""), (-0.25_f32, ""), (0.0_f32, "'trak' 0")] {
                    let body = TextStyle::new(14.0, 400.0)
                        .lh(line_h)
                        .family(family)
                        .tracking(tracking)
                        .features(features);
                    for (src, row_bubble) in [
                        ("Run `cargo test`", true),
                        ("Run `cargo test`", false),
                        (long_bullet, true),
                        (long_bullet, false),
                    ] {
                        rt.update(|s, _| {
                            *s = WrapCase { src, pad, body, row_bubble, fixed_w: None };
                        });
                        rt.frame(t);
                        t += 1.0 / 60.0;
                        let bubble = find_key(&rt, "bubble");
                        let text_h = max_md_text_h(&rt);
                        assert!(
                            text_h <= line_h * 1.35,
                            "premature wrap: src={src:?} scale={scale} pad={pad} tracking={tracking} features={features:?} row={row_bubble} text_h={text_h:.2}"
                        );
                        assert!(
                            (bubble.rect[3] - text_h).abs() < 0.25,
                            "container height ({:.2}) must match text height ({text_h:.2}) without vertical overflow: src={src:?} scale={scale} pad={pad} row={row_bubble}",
                            bubble.rect[3]
                        );
                    }
                }
            }
        }

        if scale == 2.0 {
            // Control cases at 2x: trailing space, trailing punctuation, plain text stay 1 line;
            // a width narrower than the fitted inline code wraps cleanly to 2+ lines.
            let ctrl_body = TextStyle::new(14.0, 400.0)
                .lh(line_h)
                .family(Family::Named("NoNarrow5436, TrakSans5436"));
            for src in ["Run `cargo test` ", "Run `cargo test`.", "Run cargo test"] {
                rt.update(|s, _| {
                    *s = WrapCase { src, pad: 3.5, body: ctrl_body, row_bubble: true, fixed_w: None };
                });
                rt.frame(t);
                t += 1.0 / 60.0;
                assert!(max_md_text_h(&rt) <= line_h * 1.35, "control {src:?} should fit on 1 line");
            }
            rt.update(|s, _| {
                *s = WrapCase { src: "Run `cargo test`", pad: 3.5, body: ctrl_body, row_bubble: false, fixed_w: None };
            });
            rt.frame(t);
            t += 1.0 / 60.0;
            let fit_w = find_key(&rt, "bubble").rect[2];
            rt.update(|s, _| {
                *s = WrapCase { src: "Run `cargo test`", pad: 3.5, body: ctrl_body, row_bubble: false, fixed_w: Some(fit_w - 8.0) };
            });
            rt.frame(t);
            let narrow_h = find_key(&rt, "bubble").rect[3];
            assert!(narrow_h >= line_h * 1.9, "constrained width ({:.2}) must wrap: got h={narrow_h:.2}", fit_w - 8.0);
        }
    }
}

/// Regression: when an inline code chip wraps across two lines in an RTL paragraph followed by a
/// period (`` `dir_rtl = true`. ``), line 2's pill background suppresses left-side pad so it never
/// paints over the trailing `.` sitting opposite `CodePad`.
#[test]
fn wrapped_rtl_inline_code_pill_does_not_paint_over_trailing_period() {
    struct RtlWrap { w: f32 }
    const RTL_SRC: &str = "مرحبا بالعالم و `dir_rtl = true`.";
    const PAD: f32 = 6.0;

    fn rtl_view(s: &RtlWrap, _: &mut Cx<RtlWrap>) -> El {
        let style = MarkdownStyle::neutral(false)
            .body_font(TextStyle::new(14.0, 400.0).lh(22.0))
            .inline_code_bg(CODE_BG)
            .inline_code_pad(PAD);
        col()
            .w_full()
            .h_full()
            .items_start()
            .child(col().key("box").w(s.w).child(Markdown::new(RTL_SRC).render(&style).key("md")))
    }

    let mut rt = Runtime::new(RtlWrap { w: 480.0 }, rtl_view, (520.0, 200.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let single_w = find_key(&rt, "md").rect[2];

    // Shrink column width until the inline code chip wraps onto two visual lines.
    let mut found = None;
    let mut w = single_w.min(360.0);
    let mut t = 1.0 / 60.0;
    while w >= 60.0 {
        rt.update(|s, _| s.w = w);
        rt.frame(t);
        t += 1.0 / 60.0;
        let mut chips = chip_rects(&rt, 1.0);
        chips.sort_by(|a, b| a[1].total_cmp(&b[1]));
        if chips.len() == 2 && (chips[1][1] - chips[0][1]) > 8.0 {
            found = Some((w, chips[0], chips[1]));
            break;
        }
        w -= 4.0;
    }
    let (wrap_w, chip0, chip1) = found.expect("RTL inline code chip should wrap onto 2 lines");
    let line2_glyphs = glyph_quads_in(&rt, 0.0, wrap_w + 20.0, chip1[1] - 4.0, chip1[1] + chip1[3] + 4.0, 1.0);
    assert!(line2_glyphs.len() >= 5, "expected '.' + 'true' glyphs on line 2: {line2_glyphs:?}");
    let dot = line2_glyphs[0];
    let last_code = *line2_glyphs.last().unwrap();
    // Allow the 1.0 px glyph-atlas AA border on `dot` (still rejects unsuppressed PAD = 6.0 / 3.5).
    assert!(
        chip1[0] >= dot[0] + dot[2] - 1.5,
        "wrapped RTL line 2 pill painted over trailing '.': chip0={chip0:?} chip1={chip1:?} dot={dot:?}"
    );
    assert!(
        chip1[0] + chip1[2] >= last_code[0] + last_code[2] + PAD * 0.5,
        "wrapped RTL line 2 pill lost right-side CodePad padding: chip1={chip1:?} last_code={last_code:?}"
    );
}
