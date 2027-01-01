//! Words flowed as separate selectable texts draw one continuous highlight per line.

use std::ops::Range;

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, col, row, text};

fn view(_: &(), _: &mut Cx<()>) -> El {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let hl = rune::color::hex("#3080ff").unwrap().alpha(0.3);
    let words = ["one ", "two ", "three ", "four"].map(|w| text(w).font(style).selectable(true).selection_color(hl));
    row().w_full().padding(10.0).selection_group(true).children(words)
}

#[test]
fn a_run_of_words_is_one_rect() {
    let mut rt = Runtime::new((), view, (400.0, 100.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let want = rune::color::hex("#3080ff").unwrap().alpha(0.3).premul(1.0);
    let n = rt.instances.iter().filter(|i| i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)).count();
    assert_eq!(n, 1, "four words, one highlight");
}

fn chipped(_: &(), _: &mut Cx<()>) -> El {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let big = TextStyle::new(11.0, 400.0).lh(14.0);
    let hl = rune::color::hex("#3080ff").unwrap().alpha(0.3);
    let chip = row().padding(6.0).child(text("abc").font(big).selectable(true).selection_color(hl));
    row().w_full().padding(10.0).selection_group(true)
        .child(text("one ").font(style).selectable(true).selection_color(hl))
        .child(chip)
        .child(text(" two").font(style).selectable(true).selection_color(hl))
}

#[test]
fn a_chip_does_not_break_the_run() {
    let mut rt = Runtime::new((), chipped, (400.0, 100.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let want = rune::color::hex("#3080ff").unwrap().alpha(0.3).premul(1.0);
    let n = rt.instances.iter().filter(|i| i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)).count();
    assert_eq!(n, 1, "words and the chip between them, one highlight");
}

#[derive(Clone, Copy)]
struct Bubble {
    content: &'static str,
    use_gradient: bool,
    grouped: bool,
}

fn bubble_view(s: &Bubble, _: &mut Cx<Bubble>) -> El {
    let bg = Color::srgb(0x333333);
    let hl = rune::color::hex("#3080ff").unwrap().alpha(0.3);
    let mut bubble = col().key("bubble").px(12.0).py(8.0);
    bubble = if s.use_gradient { bubble.gradient(bg, bg) } else { bubble.fill(bg) };
    if s.grouped {
        bubble = bubble.selection_group(true);
    }
    col().size(400.0, 100.0).child(
        bubble.child(
            text(s.content)
                .key("msg")
                .font(TextStyle::new(15.0, 400.0).lh(22.0))
                .selectable(true)
                .selection_color(hl),
        ),
    )
}

fn bubble_selection(state: Bubble, range: Range<usize>) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let mut rt = Runtime::new(state, bubble_view, (400.0, 100.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_text("msg", range));
    rt.frame(1.0 / 60.0);
    let want = rune::color::hex("#3080ff").unwrap().alpha(0.3).premul(1.0);
    let rects: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3))
        .map(|i| i.rect)
        .collect();
    assert_eq!(rects.len(), 1, "expected one selection highlight rect, got {rects:?}");
    let elements = rt.elements();
    let bubble = elements.iter().find(|e| e.key.as_deref() == Some("bubble")).unwrap().rect;
    let msg = elements.iter().find(|e| e.key.as_deref() == Some("msg")).unwrap().rect;
    (rects[0], bubble, msg)
}

#[test]
fn filled_box_padding_is_not_highlighted() {
    for grouped in [false, true] {
        let (filled, bubble, msg) = bubble_selection(
            Bubble { content: "Testing testing", use_gradient: false, grouped },
            0..7,
        );
        let (gradient, _, _) = bubble_selection(
            Bubble { content: "Testing testing", use_gradient: true, grouped },
            0..7,
        );
        assert!(bubble[3] <= 1.8 * filled[3], "bubble should stay compact: bubble={bubble:?} sel={filled:?}");
        assert_eq!(filled, gradient, "grouped={grouped}: .fill and .gradient highlights must match");
        assert!(filled[0] >= msg[0] - 0.5, "grouped={grouped}: left padding highlighted: sel={filled:?} msg={msg:?}");
        assert!(filled[1] >= msg[1] - 0.5, "grouped={grouped}: top padding highlighted: sel={filled:?} msg={msg:?}");
        assert!(
            filled[1] + filled[3] <= msg[1] + msg[3] + 0.5,
            "grouped={grouped}: bottom padding highlighted: sel={filled:?} msg={msg:?}",
        );

        let (second_filled, _, second_msg) = bubble_selection(
            Bubble { content: "Hi there", use_gradient: false, grouped },
            3..8,
        );
        let (second_gradient, _, _) = bubble_selection(
            Bubble { content: "Hi there", use_gradient: true, grouped },
            3..8,
        );
        assert_eq!(second_filled, second_gradient, "grouped={grouped}: mid-line selection must match .gradient");
        assert!(
            second_filled[0] > second_msg[0] + 1.0,
            "grouped={grouped}: mid-line selection stretched to left edge: sel={second_filled:?} msg={second_msg:?}",
        );
    }
}

fn intersect_clip(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

fn clipped_selection_rects(instances: &[rune::render::Instance], want: [f32; 4]) -> (Vec<([f32; 4], [f32; 4])>, usize) {
    use rune::render::{Kind, NO_CLIP};
    let mut stack: Vec<[f32; 4]> = Vec::new();
    let mut out = Vec::new();
    let mut layers = 0usize;
    for inst in instances {
        match inst.kind() {
            Some(Kind::Layer) => {
                layers += 1;
                let parent = stack.last().copied().unwrap_or(NO_CLIP);
                stack.push(intersect_clip(parent, inst.clip));
            }
            Some(Kind::LayerEnd) => {
                stack.pop();
            }
            Some(Kind::Rect) if inst.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3) => {
                let eff_clip = intersect_clip(stack.last().copied().unwrap_or(NO_CLIP), inst.clip);
                out.push((inst.rect, eff_clip));
            }
            _ => {}
        }
    }
    (out, layers)
}

#[test]
fn clipped_cells_in_rounded_body_keep_highlights_across_scales() {
    fn table_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0).lh(18.0);
        let hl = rune::color::hex("#3080ff").unwrap().alpha(0.3);
        let cell_text = |key: &'static str, s: &'static str| {
            text(s).key(key).font(style).selectable(true).selection_color(hl)
        };
        let make_row = |lk, ls, rk, rs| {
            row()
                .w_full()
                .child(col().items_start().px(12.0).py(9.0).clip_soft(0.0).child(cell_text(lk, ls)))
                .child(col().grow(1.0).items_start().px(12.0).py(9.0).clip_soft(0.0).child(cell_text(rk, rs)))
        };
        col().size(600.0, 240.0).padding(16.0).child(
            col()
                .key("body")
                .w(520.0)
                .clip_rounded(3.0)
                .selection_group(true)
                .child(make_row("r0_l", "Longest left first row", "r0_r", "First right cell"))
                .child(make_row("r1_l", "Middle left", "r1_r", "Middle right cell"))
                .child(make_row("r2_l", "This row has the longest left text", "r2_r", "Last right cell")),
        )
    }

    let want = rune::color::hex("#3080ff").unwrap().alpha(0.3).premul(1.0);
    for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
        let mut rt = Runtime::new((), table_view, (600.0, 240.0), Env::new(true, scale));
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(1.0 / 60.0);

        let copied = rt.selected_text().unwrap_or_default();
        assert!(copied.contains("First right cell") && copied.contains("Last right cell"), "scale={scale}: {copied:?}");

        let (sels, layers) = clipped_selection_rects(&rt.instances, want);
        if (scale - 1.25).abs() < 1e-3 || (scale - 1.75).abs() < 1e-3 {
            assert!(layers >= 4, "scale={scale}: expected corner cells to open clip layers, got {layers}");
        }
        assert_eq!(sels.len(), 6, "scale={scale}: expected one highlight rect per cell, got {sels:?}");

        let elements = rt.elements();
        for key in ["r0_l", "r0_r", "r1_l", "r1_r", "r2_l", "r2_r"] {
            let er = elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            let (tx0, ty0, tx1, ty1) = (er[0] * scale, er[1] * scale, (er[0] + er[2]) * scale, (er[1] + er[3]) * scale);
            let matched = sels.iter().find(|(r, c)| {
                let vx0 = r[0].max(c[0]);
                let vx1 = (r[0] + r[2]).min(c[2]);
                let vy0 = r[1].max(c[1]);
                let vy1 = (r[1] + r[3]).min(c[3]);
                vx1 > vx0 && vy1 > vy0 && vx0 <= tx0 + 2.0 && vx1 >= tx1 - 2.0 && vy0 <= ty0 + 2.0 && vy1 >= ty1 - 2.0
            });
            let (rect, _) = matched.unwrap_or_else(|| {
                panic!("scale={scale} {key}: missing visible highlight covering [{tx0}, {ty0}, {tx1}, {ty1}] in {sels:?}")
            });
            assert!(
                rect[0] >= tx0 - 2.0 && rect[0] + rect[2] <= tx1 + 2.0,
                "scale={scale} {key}: highlight bled into cell padding: rect={rect:?} text=[{tx0}, {tx1}]",
            );
        }
    }
}

#[test]
fn selection_does_not_merge_across_isolated_layer_boundary() {
    fn layered_row(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let hl = rune::color::hex("#3080ff").unwrap().alpha(0.3);
        let w = |s: &'static str| text(s).font(style).selectable(true).selection_color(hl);
        row()
            .w_full()
            .padding(10.0)
            .gap(8.0)
            .selection_group(true)
            .child(w("before"))
            .child(row().opacity(0.9).child(w("middle")))
            .child(w("after"))
    }

    let mut rt = Runtime::new((), layered_row, (400.0, 100.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let want = rune::color::hex("#3080ff").unwrap().alpha(0.3).premul(1.0);
    let (sels, layers) = clipped_selection_rects(&rt.instances, want);
    assert!(layers >= 1, "expected opacity(0.9) sibling to open an isolated layer");
    assert_eq!(sels.len(), 3, "expected separate highlights across layer boundaries, got {sels:?}");
}
