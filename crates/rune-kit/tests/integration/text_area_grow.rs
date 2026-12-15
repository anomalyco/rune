//! `TextArea::auto_grow`: the field fits its lines between a minimum and maximum, springs
//! between heights, then scrolls inside with the caret in view.
use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit};
use rune_kit::{Kit, TextArea};

struct S { draft: TextEdit, sent: usize }

fn view(s: &S, _: &mut Cx<S>) -> El {
    rune::col().w_full().h_full().padding(20.0).child(
        TextArea::new(&s.draft).auto_grow(1, 4).width(None)
            .on_edit(|s: &mut S| &mut s.draft)
            .on_submit(|s: &mut S, _| s.sent += 1)
            .build(&Kit::neutral(true)).key("composer"),
    )
}

fn find(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap()
}

fn height(e: &ElementInfo) -> f32 { e.target[3] }

fn settle(rt: &mut Runtime<S>) {
    for _ in 0..90 { rt.frame(1.0 / 60.0); }
}

fn key(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

#[test]
fn auto_grow_fits_lines_springs_and_then_scrolls() {
    let line = 17.5;
    let mut draft = TextEdit::new("");
    draft.focused = true;
    let mut rt = Runtime::new(S { draft, sent: 0 }, view, (400.0, 400.0), Env::new(true, 2.0));
    settle(&mut rt);
    let one = height(&find(&rt, "composer"));
    assert!((one - (line + 16.0)).abs() < 0.01, "one row plus padding: {one}");

    // Shift+Enter adds a line; the height springs to two rows rather than jumping.
    key(&mut rt, Key::Enter, Mods { shift: true, ..Mods::default() });
    rt.ime(Ime::Commit("second".into()));
    rt.frame(1.0 / 60.0);
    let shell = find(&rt, "composer");
    assert!((height(&shell) - (2.0 * line + 16.0)).abs() < 0.01, "targets two rows: {:?}", shell.target);
    assert!(shell.rect[3] > one + 0.5 && shell.rect[3] < 2.0 * line + 16.0 - 0.5, "mid-spring: {:?}", shell.rect);
    settle(&mut rt);
    assert!((find(&rt, "composer").rect[3] - (2.0 * line + 16.0)).abs() < 0.05, "lands on two rows");

    // Past four rows it stops growing and scrolls, keeping the caret on screen.
    for n in 3..=7 {
        key(&mut rt, Key::Enter, Mods { shift: true, ..Mods::default() });
        rt.ime(Ime::Commit(format!("line {n}")));
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    let shell = find(&rt, "composer");
    assert!((height(&shell) - (4.0 * line + 16.0)).abs() < 0.01, "capped at four rows: {:?}", shell.target);
    let viewport = find(&rt, "scroll");
    let input = find(&rt, "input");
    assert!(height(&input) > 6.5 * line, "the field holds all seven lines: {:?}", input.target);
    let caret = input.caret.expect("caret");
    assert!(caret[1] >= viewport.rect[1] - 0.01 && caret[1] + caret[3] <= viewport.rect[1] + viewport.rect[3] + 0.01,
        "caret {caret:?} inside {:?}", viewport.rect);
    assert!(input.rect[1] < viewport.rect[1] - 2.0 * line, "scrolled to the last line");

    // Enter still submits; clearing the draft shrinks it back to one row.
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.sent, 1);
    key(&mut rt, Key::Command('a'), Mods { cmd: true, ..Mods::default() });
    key(&mut rt, Key::Backspace, Mods::default());
    settle(&mut rt);
    assert!((find(&rt, "composer").rect[3] - one).abs() < 0.05, "back to one row: {:?}", find(&rt, "composer").rect);
}

#[test]
fn stick_bottom_pins_auto_grow_and_max_height_viewports_and_preserves_default() {
    #[derive(Clone, Copy)]
    enum Mode {
        AutoGrow,
        MaxHeight,
        PlainRows,
    }

    struct App {
        draft: TextEdit,
        mode: Mode,
        stick: bool,
    }

    fn area_view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut ta = TextArea::new(&s.draft)
            .label("Composer")
            .width(None)
            .stick_bottom(s.stick)
            .on_edit(|s: &mut App| &mut s.draft);
        ta = match s.mode {
            Mode::AutoGrow => ta.auto_grow(1, 3),
            Mode::MaxHeight => ta.max_height(80.0).scroll_bar(true),
            Mode::PlainRows => ta.rows(3),
        };
        rune::col().w_full().h_full().padding(16.0).child(ta.build(&k).key("composer"))
    }

    let settle_app = |rt: &mut Runtime<App>| {
        for _ in 0..90 {
            rt.frame(1.0 / 60.0);
        }
    };
    let make_lines = |n: usize| (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");

    // 1. auto_grow + stick_bottom(true): starts pinned at bottom, follows growth, detaches on wheel up.
    let mut rt = Runtime::new(
        App { draft: TextEdit::new(make_lines(10)), mode: Mode::AutoGrow, stick: true },
        area_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true), "auto_grow stick_bottom starts at bottom");

    rt.update(|s, _| s.draft.text = make_lines(16));
    settle_app(&mut rt);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true), "auto_grow stick_bottom follows appended lines");

    let scroll_top = |rt: &Runtime<App>| {
        let vp = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll")).unwrap();
        let inp = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("input")).unwrap();
        vp.rect[1] - inp.rect[1]
    };

    // Scrolling up detaches and preserves scrolled-up position when more lines arrive.
    let vp = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll")).unwrap().rect;
    rt.wheel(vp[0] + vp[2] * 0.5, vp[1] + vp[3] * 0.5, 240.0);
    settle_app(&mut rt);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(false), "wheel up detaches auto_grow stick_bottom");
    let before = scroll_top(&rt);

    rt.update(|s, _| s.draft.text = make_lines(22));
    settle_app(&mut rt);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(false), "stays detached after appending more lines");
    let after = scroll_top(&rt);
    assert!((after - before).abs() < 1.0, "detached offset preserved: {before} -> {after}");

    // Starting short and pasting past max_rows keeps the viewport pinned to the bottom.
    let mut draft = TextEdit::new("first");
    draft.focused = true;
    draft.set_caret(draft.text.len());
    let mut rt_grow = Runtime::new(
        App { draft, mode: Mode::AutoGrow, stick: true },
        area_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt_grow);
    rt_grow.paste(&format!("\n{}", make_lines(10)));
    settle_app(&mut rt_grow);
    assert_eq!(rt_grow.scroll_at_bottom("scroll"), Some(true), "pasting past max_rows stays pinned at bottom");

    // 2. max_height + stick_bottom(true) (with scroll_bar): starts pinned, follows growth, detaches on wheel up.
    let mut rt_max = Runtime::new(
        App { draft: TextEdit::new(make_lines(10)), mode: Mode::MaxHeight, stick: true },
        area_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt_max);
    assert_eq!(rt_max.scroll_at_bottom("scroll"), Some(true), "max_height stick_bottom starts at bottom");

    rt_max.update(|s, _| s.draft.text = make_lines(16));
    settle_app(&mut rt_max);
    assert_eq!(rt_max.scroll_at_bottom("scroll"), Some(true), "max_height stick_bottom follows appended lines");

    let vp = rt_max.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll")).unwrap().rect;
    rt_max.wheel(vp[0] + vp[2] * 0.5, vp[1] + vp[3] * 0.5, 240.0);
    settle_app(&mut rt_max);
    assert_eq!(rt_max.scroll_at_bottom("scroll"), Some(false), "wheel up detaches max_height stick_bottom");

    // 3. Default stick_bottom(false): both auto_grow and max_height open at the top and stay there.
    for mode in [Mode::AutoGrow, Mode::MaxHeight] {
        let mut rt_def = Runtime::new(
            App { draft: TextEdit::new(make_lines(10)), mode, stick: false },
            area_view,
            (360.0, 260.0),
            Env::new(true, 1.0),
        );
        settle_app(&mut rt_def);
        assert_eq!(rt_def.scroll_at_bottom("scroll"), Some(false), "default opens at top");
        assert!(scroll_top(&rt_def).abs() < 0.01, "default starts at offset 0: {}", scroll_top(&rt_def));
        rt_def.update(|s, _| s.draft.text = make_lines(16));
        settle_app(&mut rt_def);
        assert_eq!(rt_def.scroll_at_bottom("scroll"), Some(false), "default stays at top on append");
        assert!(scroll_top(&rt_def).abs() < 0.01, "default keeps offset 0: {}", scroll_top(&rt_def));
    }

    // 4. Plain rows (no internal scroll viewport): stick_bottom(true) is a no-op.
    let mut rt_plain = Runtime::new(
        App { draft: TextEdit::new(make_lines(6)), mode: Mode::PlainRows, stick: true },
        area_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt_plain);
    assert_eq!(rt_plain.scroll_at_bottom("scroll"), None, "no scroll viewport without auto_grow or max_height");
}

#[test]
fn scroll_fade_applies_to_auto_grow_and_max_height_only_and_keeps_chrome_crisp() {
    use rune::render::{KIND_GLYPH, KIND_RECT, unpack_fade};
    use rune::{ScrollBars, ScrollFade};
    use rune_kit::{Button, ControlSize};

    #[derive(Clone, Copy)]
    enum Mode {
        AutoGrow,
        MaxHeight,
        PlainRows,
    }

    struct App {
        draft: TextEdit,
        mode: Mode,
        with_chrome: bool,
    }

    fn fade_view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut ta = TextArea::new(&s.draft)
            .label("Composer")
            .width(None)
            .scroll_fade(ScrollFade::strength(12.0))
            .on_edit(|s: &mut App| &mut s.draft);
        ta = match s.mode {
            Mode::AutoGrow => ta.auto_grow(2, 4),
            Mode::MaxHeight => ta.max_height(80.0),
            Mode::PlainRows => ta.rows(3),
        };
        if s.with_chrome {
            ta = ta
                .scroll_bar(true)
                .trailing(Button::new("Send").control_size(ControlSize::Small).build(&k).key("send"));
        }
        rune::col().w_full().h_full().padding(16.0).child(ta.build(&k).key("composer"))
    }

    let settle_app = |rt: &mut Runtime<App>| {
        for _ in 0..90 {
            rt.frame(1.0 / 60.0);
        }
    };
    let make_lines = |n: usize| (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let rect_close = |a: [f32; 4], b: [f32; 4]| {
        (a[0] - b[0]).abs() < 0.75
            && (a[1] - b[1]).abs() < 0.75
            && (a[2] - b[2]).abs() < 0.75
            && (a[3] - b[3]).abs() < 0.75
    };
    let rect_inside = |inner: [f32; 4], outer: [f32; 4]| {
        inner[0] >= outer[0] - 1.0
            && inner[0] + inner[2] <= outer[0] + outer[2] + 1.0
            && inner[1] >= outer[1] - 1.0
            && inner[1] + inner[3] <= outer[1] + outer[3] + 1.0
    };
    let glyph_fades = |rt: &Runtime<App>| -> Vec<[f32; 4]> {
        let els = rt.elements();
        let [rx, ry, rw, rh] = els
            .iter()
            .find(|e| e.key.as_deref() == Some("scroll"))
            .or_else(|| els.iter().find(|e| e.key.as_deref() == Some("input")))
            .expect("editor viewport or input")
            .rect;
        let fades: Vec<[f32; 4]> = rt
            .instances()
            .iter()
            .filter(|i| i.params[1] == KIND_GLYPH && i.fill[3] > 0.0)
            .filter(|i| {
                let cx = i.rect[0] + i.rect[2] * 0.5;
                let cy = i.rect[1] + i.rect[3] * 0.5;
                cx >= rx - 1.0 && cx <= rx + rw + 1.0 && cy >= ry - 1.0 && cy <= ry + rh + 1.0
            })
            .map(|i| unpack_fade(i.fade).0)
            .collect();
        assert!(!fades.is_empty(), "expected painted text glyphs inside editor rect [{rx}, {ry}, {rw}, {rh}]");
        fades
    };

    // 1. auto_grow(2, 4) + ScrollFade::strength(12.0) + scroll_bar(true) + trailing(..):
    //    fitting 2 lines stays unfaded; 12 lines fades bottom at y=0, both edges mid-doc
    //    (leaving scroll-bar thumb and trailing accessory unfaded), and top only at bottom.
    let mut rt = Runtime::new(
        App { draft: TextEdit::new(make_lines(2)), mode: Mode::AutoGrow, with_chrome: true },
        fade_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.set_system_scroll_bars(ScrollBars::Always);
    settle_app(&mut rt);
    let fit_fades = glyph_fades(&rt);
    assert!(fit_fades.iter().all(|&f| f == [0.0; 4]), "2 lines fit without fade: {fit_fades:?}");

    rt.update(|s, _| s.draft.text = make_lines(12));
    settle_app(&mut rt);
    let max_y = rt.scroll_max_f64("scroll").expect("auto_grow scroll max").1;
    assert!(max_y > 40.0, "12 lines overflow 4-row auto_grow viewport: max_y={max_y}");
    let top_fades = glyph_fades(&rt);
    assert!(
        top_fades.iter().all(|f| f[1] == 0.0 && f[3] > 0.0),
        "y=0 carries bottom fade only: {top_fades:?}"
    );

    let mid = (max_y * 0.5) as f32;
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, mid));
    settle_app(&mut rt);
    let mid_fades = glyph_fades(&rt);
    assert!(
        mid_fades.iter().all(|f| f[1] > 0.0 && f[3] > 0.0),
        "mid-doc carries nonzero top and bottom fades: {mid_fades:?}"
    );

    let thumb_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/scroll-bar/thumb-slot/thumb"))
        .expect("scroll-bar thumb element")
        .rect;
    assert!(thumb_rect[2] > 0.0 && thumb_rect[3] > 0.0, "scroll-bar thumb has non-zero size: {thumb_rect:?}");
    let thumb_inst = rt
        .instances()
        .iter()
        .find(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.0 && rect_close(i.rect, thumb_rect))
        .expect("painted scroll-bar thumb rect");
    assert_eq!(unpack_fade(thumb_inst.fade).0, [0.0; 4], "scroll-bar thumb stays unfaded");

    let trail_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("trailing"))
        .expect("trailing element")
        .rect;
    let trail_insts: Vec<_> = rt
        .instances()
        .iter()
        .filter(|i| {
            (i.params[1] == KIND_RECT || i.params[1] == KIND_GLYPH)
                && (i.fill[3] > 0.0 || i.border[3] > 0.0)
                && rect_inside(i.rect, trail_rect)
        })
        .collect();
    assert!(!trail_insts.is_empty(), "trailing accessory paints instances");
    assert!(
        trail_insts.iter().all(|i| unpack_fade(i.fade).0 == [0.0; 4]),
        "trailing accessory stays unfaded"
    );

    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    settle_app(&mut rt);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true), "scrolled to bottom");
    let bot_fades = glyph_fades(&rt);
    assert!(
        bot_fades.iter().all(|f| f[1] > 0.0 && f[3] == 0.0),
        "bottom carries top fade only: {bot_fades:?}"
    );

    // 2. max_height(80.0) (without auto_grow) + ScrollFade::strength(12.0): mid-doc fades both edges.
    let mut rt_max = Runtime::new(
        App { draft: TextEdit::new(make_lines(12)), mode: Mode::MaxHeight, with_chrome: false },
        fade_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt_max);
    let max_h_limit = rt_max.scroll_max_f64("scroll").expect("max_height scroll max").1;
    assert!(max_h_limit > 40.0, "12 lines overflow max_height(80.0): max_y={max_h_limit}");
    let mid_max = (max_h_limit * 0.5) as f32;
    rt_max.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, mid_max));
    settle_app(&mut rt_max);
    let max_mid_fades = glyph_fades(&rt_max);
    assert!(
        max_mid_fades.iter().all(|f| f[1] > 0.0 && f[3] > 0.0),
        "max_height mid-doc carries nonzero top and bottom fades: {max_mid_fades:?}"
    );

    // 3. Fixed .rows(3) (neither auto_grow nor max_height) + ScrollFade::strength(12.0): clean no-op.
    let mut rt_plain = Runtime::new(
        App { draft: TextEdit::new(make_lines(6)), mode: Mode::PlainRows, with_chrome: false },
        fade_view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle_app(&mut rt_plain);
    assert_eq!(rt_plain.scroll_max_f64("scroll"), None, "fixed rows creates no internal scroll viewport");
    let plain_fades = glyph_fades(&rt_plain);
    assert!(
        plain_fades.iter().all(|&f| f == [0.0; 4]),
        "fixed rows scroll_fade is a no-op: {plain_fades:?}"
    );
}
