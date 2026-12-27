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
