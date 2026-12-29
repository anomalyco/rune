//! Headless Runtime and CPU-boot pixel tests for per-source-line [`LineLayout`] (`El::line_layouts`,
//! `El::set_line_layouts`) on editable text fields and static text (#3948).

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::memo;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::{Env, Family, Ime, Key, KeyEvent, LineLayout, Mods, TextEdit, TextStyle, Tx};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn ink_in_rect(px: &[u8], w: u32, [x0, y0, x1, y1]: [u32; 4]) -> usize {
    let mut lit = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            if px[i] > 16 || px[i + 1] > 16 || px[i + 2] > 16 {
                lit += 1;
            }
        }
    }
    lit
}

fn mono() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0).family(Family::Mono)
}

#[test]
fn el_line_layouts_normalizes_trims_and_preserves_struct_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let plain = text("hello");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());

    let defaulted = text("hello").line_layouts(vec![
        LineLayout::default(),
        LineLayout { first_line_x: -0.0, wrap_x: f32::NAN, nowrap: false },
        LineLayout { first_line_x: f32::INFINITY, wrap_x: f32::NEG_INFINITY, nowrap: false },
    ]);
    assert!(defaulted.text.as_ref().unwrap().cold.is_empty(), "all-default/non-finite layouts must not allocate cold state");

    let mut el = text("a\nb\nc").line_layouts(vec![
        LineLayout { first_line_x: -24.0, wrap_x: 16.0, nowrap: false },
        LineLayout::default(),
        LineLayout::default(),
    ]);
    assert_eq!(el.text.as_ref().unwrap().cold.line_layouts.len(), 1, "trailing defaults trimmed");
    el.set_line_layouts(Vec::new());
    assert!(el.text.as_ref().unwrap().cold.line_layouts.is_empty());
}

#[test]
fn text_input_paint_caret_hit_test_and_a11y_match_per_line_offsets() {
    let body = concat!(
        "## Heading line that outdents into the left padding gutter and wraps onto line two.\n",
        "tag: Hanging line starts flush and indents wrapped continuation lines cleanly.\n",
        "Plain line with default layout.\n",
        "\n",
        "After blank.",
    );
    let mut edit = TextEdit::new(body);
    edit.focused = true;
    edit.set_caret(0);

    let layouts = vec![
        LineLayout { first_line_x: -40.0, wrap_x: 0.0, nowrap: false },
        LineLayout { first_line_x: 0.0, wrap_x: 32.0, nowrap: false },
        LineLayout::default(),
        LineLayout { first_line_x: 24.0, wrap_x: 0.0, nowrap: false },
    ];

    struct S {
        edit: TextEdit,
        layouts: Vec<LineLayout>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").padding(12.0).child(
            text_input(&s.edit, mono())
                .key("field")
                .label("Editor")
                .w(280.0)
                .pl(48.0)
                .color(Color::WHITE)
                .line_layouts(s.layouts.clone())
                .on_edit(|st: &mut S| &mut st.edit),
        )
    }

    let mut rt = Runtime::new(S { edit, layouts }, view, (340.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let field_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap();
    let [bx, by, _, _] = field_el.rect;
    let content_x = bx + 48.0;

    // 1. Caret at byte 0 sits in the left padding gutter at content_x - 40 = bx + 8.
    let c0 = field_el.caret.expect("focused field exposes caret");
    assert!((c0[0] - (content_x - 40.0)).abs() < 1.5, "outdented caret x={} != {}", c0[0], content_x - 40.0);

    // 2. Rendered CPU pixels: ink inside left padding on line 0 (`##`), absent on line 0 continuation.
    let px = render_cpu(&rt, 340, 260);
    let pad_l0 = ink_in_rect(&px, 340, [(bx + 6.0) as u32, by as u32, (bx + 42.0) as u32, (by + 18.0) as u32]);
    let pad_l1 = ink_in_rect(&px, 340, [(bx + 6.0) as u32, (by + 18.0) as u32, (bx + 42.0) as u32, (by + 36.0) as u32]);
    assert!(pad_l0 > 10, "outdented line 0 prefix must paint inside left padding (ink={pad_l0})");
    assert_eq!(pad_l1, 0, "line 0 continuation must stay out of left padding (ink={pad_l1})");

    // 3. Pointer click inside the outdent gutter hits line 0 byte 0..3 (not clamped past prefix).
    rt.pointer_down(content_x - 39.0, by + 9.0);
    rt.pointer_up(content_x - 39.0, by + 9.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.focus, 0, "clicking left edge of outdented prefix places caret at byte 0");

    // 4. Blank indented paragraph (line 3) caret X is at content_x + 24.
    let blank_byte = body.find("\n\n").unwrap() + 1;
    rt.state.edit.set_caret(blank_byte);
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    let c_blank = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().caret.unwrap();
    assert!(
        (c_blank[0] - (content_x + 24.0)).abs() < 1.5,
        "blank paragraph 3 caret x={} != {}",
        c_blank[0],
        content_x + 24.0,
    );

    // 5. Accessibility text runs reflect exact per-line x-origins (outdent, hanging continuation, blank).
    let tree = rt.accessibility_tree();
    let mut by_id = std::collections::HashMap::new();
    let mut parent = std::collections::HashMap::new();
    for (id, n) in &tree.nodes {
        by_id.insert(*id, n);
        for &child in n.children() {
            parent.insert(child, *id);
        }
    }
    let runs: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == rune_a11y::Role::TextRun)
        .map(|(id, n)| {
            let mut b = n.bounds().unwrap();
            let mut cur = *id;
            while let Some(anc) = by_id.get(&cur) {
                if let Some(t) = anc.transform() {
                    let c = t.as_coeffs();
                    b.x0 += c[4];
                    b.x1 += c[4];
                    b.y0 += c[5];
                    b.y1 += c[5];
                }
                let Some(&p) = parent.get(&cur) else { break };
                cur = p;
            }
            (n.value().unwrap_or_default().to_owned(), b)
        })
        .collect();
    let heading_run = runs.iter().find(|(v, _)| v.starts_with("##")).expect("heading run");
    assert!(
        (heading_run.1.x0 - f64::from(content_x - 40.0)).abs() < 1.5,
        "a11y heading run x0={} != {}",
        heading_run.1.x0,
        content_x - 40.0,
    );
    let tag_idx = runs.iter().position(|(v, _)| v.starts_with("tag:")).expect("tag run");
    let tag_first = &runs[tag_idx];
    let tag_cont = &runs[tag_idx + 1];
    assert!((tag_first.1.x0 - f64::from(content_x)).abs() < 1.5, "a11y tag first line x0={}", tag_first.1.x0);
    assert!(
        (tag_cont.1.x0 - f64::from(content_x + 32.0)).abs() < 1.5,
        "a11y tag continuation x0={} != {}",
        tag_cont.1.x0,
        content_x + 32.0,
    );
    let blank_run = runs.iter().find(|(v, _)| v == "\n").expect("blank newline run");
    assert!(
        (blank_run.1.x0 - f64::from(content_x + 24.0)).abs() < 1.5,
        "a11y blank paragraph x0={} != {}",
        blank_run.1.x0,
        content_x + 24.0,
    );
}

#[test]
fn ime_preedit_spanning_or_inserting_newlines_preserves_later_line_layouts() {
    let mut edit = TextEdit::new("first\nsecond\nthird");
    edit.focused = true;
    let a = LineLayout { first_line_x: -16.0, wrap_x: 0.0, nowrap: false };
    let b = LineLayout { first_line_x: 24.0, wrap_x: 32.0, nowrap: false };
    let c = LineLayout { first_line_x: 0.0, wrap_x: 0.0, nowrap: true };
    let committed = vec![a, b, c];

    // 1. Insert 2 newlines via IME preedit inside line 0: display has 5 lines [a, a, a, b, c].
    edit.set_caret(2);
    assert!(!edit.ime(&Ime::Preedit("X\nY\nZ".into(), Some((5, 5)), Vec::new())).submit);
    let el = text_input(&edit, mono()).line_layouts(committed.clone());
    assert_eq!(el.text.as_ref().unwrap().cold.line_layouts, vec![a, a, a, b, c]);

    // 2. Replace a multi-line selection spanning lines 0..=1 with single-line preedit: [a, c].
    assert!(!edit.ime(&Ime::Preedit(String::new(), None, Vec::new())).submit);
    edit.anchor = 2;
    edit.focus = 9; // inside "second"
    assert!(!edit.ime(&Ime::Preedit("mid".into(), Some((3, 3)), Vec::new())).submit);
    let el2 = text_input(&edit, mono()).line_layouts(committed.clone());
    assert_eq!(el2.text.as_ref().unwrap().cold.line_layouts, vec![a, c]);

    // 3. Replace selection spanning lines 0..=1 with 3-line preedit: [a, a, a, c].
    assert!(!edit.ime(&Ime::Preedit("p\nq\nr".into(), Some((5, 5)), Vec::new())).submit);
    let el3 = text_input(&edit, mono()).line_layouts(committed.clone());
    assert_eq!(el3.text.as_ref().unwrap().cold.line_layouts, vec![a, a, a, c]);

    // 4. Clearing preedit restores committed layouts [a, b, c].
    assert!(!edit.ime(&Ime::Preedit(String::new(), None, Vec::new())).submit);
    let el4 = text_input(&edit, mono()).line_layouts(committed.clone());
    assert_eq!(el4.text.as_ref().unwrap().cold.line_layouts, committed);
}

#[test]
fn mixed_wrapped_and_wide_nowrap_line_scrolls_horizontally_paints_and_hits() {
    let wide = "wide_0123456789_abcdefghijklmnopqrstuvwxyz_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_tail";
    let text_val = format!(
        "Short prose paragraph that wraps inside the 200pt column width smoothly.\n{wide}\nBottom line."
    );
    let mut edit = TextEdit::new(text_val.clone());
    edit.focused = true;
    let wide_start = text_val.find(wide).unwrap();
    edit.set_caret(wide_start);

    let mut rt = Runtime::new(
        edit,
        |e: &TextEdit, _: &mut Cx<TextEdit>| {
            col().w_full().h_full().child(
                col().key("vp").size(200.0, 120.0).scroll_xy().scroll_margin(8.0).child(
                    text_input(e, mono())
                        .key("field")
                        .label("Mixed")
                        .w(200.0)
                        .px(8.0)
                        .color(Color::WHITE)
                        .line_layouts(vec![
                            LineLayout::default(),
                            LineLayout { first_line_x: 0.0, wrap_x: 0.0, nowrap: true },
                            LineLayout::default(),
                        ])
                        .on_edit(|s: &mut TextEdit| s),
                ),
            )
        },
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let vp_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    let max_x = rt.scroll.scrolls[&vp_id].x.max;
    assert!(max_x > 250.0, "wide nowrap line must expand scroll_xy horizontal max (got {max_x})");

    // Move caret to end of wide line (Cmd+Right on macOS/iOS where plain End jumps to document
    // end, End elsewhere): follow_caret scrolls right past the 200pt prose box.
    let line_end = if cfg!(any(target_os = "macos", target_os = "ios")) {
        KeyEvent { key: Key::Right, mods: Mods { cmd: true, ..Mods::default() } }
    } else {
        KeyEvent { key: Key::End, mods: Mods::default() }
    };
    rt.key(line_end);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.focus, wide_start + wide.len(), "line-end key must land at end of wide line");
    let off_x = rt.scroll.scrolls[&vp_id].x.offset;
    assert!(off_x > 220.0, "End on wide nowrap line must scroll horizontally past prose box (got {off_x})");
    let els = rt.elements();
    let vp_r = els.iter().find(|e| e.key.as_deref() == Some("vp")).unwrap().rect;
    let caret_r = els.iter().find(|e| e.key.as_deref() == Some("field")).unwrap().caret.unwrap();
    assert!(
        caret_r[0] >= vp_r[0] - 1.0 && caret_r[0] + caret_r[2] <= vp_r[0] + vp_r[2] + 2.0,
        "caret {caret_r:?} must stay visible inside viewport {vp_r:?}",
    );

    // Even scrolled past the 200pt prose box, the wide line's glyphs must NOT be culled!
    let px = render_cpu(&rt, 240, 160);
    let cy = caret_r[1].max(0.0) as u32;
    let row_ink = ink_in_rect(&px, 240, [4, cy, 196, (cy + 18).min(160)]);
    assert!(row_ink > 20, "scrolled-in wide nowrap line must remain painted (ink={row_ink})");

    // Clicking on the scrolled-in wide line hits the text field and moves the caret into the tail.
    let click_x = (caret_r[0] - 32.0).max(vp_r[0] + 10.0);
    let click_y = caret_r[1] + caret_r[3] * 0.5;
    rt.pointer_down(click_x, click_y);
    rt.pointer_up(click_x, click_y);
    rt.frame(2.0 / 60.0);
    assert!(
        rt.state.focus > wide_start + 30 && rt.state.focus < wide_start + wide.len(),
        "clicking scrolled-in wide line must hit near tail (got {}, wide={}..{})",
        rt.state.focus,
        wide_start,
        wide_start + wide.len(),
    );
}

#[test]
fn dynamic_update_memo_invalidation_secure_clear_and_dir_by_paragraph() {
    struct S {
        wrap_x: f32,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let wx = s.wrap_x;
        let m = memo("memo-t", wx.to_bits(), move || {
            text("Memo line that wraps onto a continuation line when narrow enough.")
                .w(180.0)
                .font(mono())
                .wrap()
                .line_layouts(vec![LineLayout { first_line_x: 0.0, wrap_x: wx, nowrap: false }])
        });
        col().key("root").child(m).child(
            text_input(&s.edit, mono())
                .key("sec")
                .secure()
                .line_layouts(vec![LineLayout { first_line_x: -30.0, wrap_x: 20.0, nowrap: true }]),
        ).child(
            text("First English line\nمرحبا بالعالم")
                .key("split")
                .w(220.0)
                .font(mono())
                .wrap()
                .spans([crate::Span::new(0, 5).bold()])
                .line_layouts(vec![
                    LineLayout { first_line_x: 10.0, wrap_x: 0.0, nowrap: false },
                    LineLayout { first_line_x: 0.0, wrap_x: 25.0, nowrap: true },
                ])
                .dir_by_paragraph(),
        )
    }

    let mut rt = Runtime::new(S { wrap_x: 0.0, edit: TextEdit::new("secret") }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Secure field wipes line_layouts.
    let sec = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("sec")).unwrap();
    assert!(sec.text().unwrap().cold.line_layouts.is_empty(), "secure field must clear line_layouts");

    // dir_by_paragraph splits line_layouts per paragraph.
    let p0 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p0")).unwrap();
    let p1 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p1")).unwrap();
    assert_eq!(p0.text().unwrap().cold.line_layouts, vec![LineLayout { first_line_x: 10.0, wrap_x: 0.0, nowrap: false }]);
    assert_eq!(p1.text().unwrap().cold.line_layouts, vec![LineLayout { first_line_x: 0.0, wrap_x: 25.0, nowrap: true }]);

    let cont_x = |rt: &Runtime<S>| {
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("memo-t")).unwrap();
        let l = n.text_layout().unwrap().single().unwrap();
        let line1 = l.get(1).unwrap();
        let m = line1.metrics();
        m.inline_min_coord + m.offset
    };
    assert!(cont_x(&rt).abs() < 0.1);

    // Updating wrap_x invalidates memo and updates continuation line X, then settles idle.
    rt.state.wrap_x = 42.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!((cont_x(&rt) - 42.0).abs() < 0.1, "updated wrap_x must take effect (got {})", cont_x(&rt));
    for step in 2..=10 {
        if !rt.frame(f64::from(step) / 60.0) {
            break;
        }
    }
    assert!(!rt.frame(11.0 / 60.0), "settled window with line_layouts must stay idle");
}