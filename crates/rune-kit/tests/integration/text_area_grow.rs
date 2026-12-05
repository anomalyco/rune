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
