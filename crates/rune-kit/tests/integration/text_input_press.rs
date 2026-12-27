//! Pressing anywhere on a `TextInput`, `TextField` or `TextArea` box focuses its editor,
//! places the caret at the nearest end, never blurs a focused field or starts a window drag,
//! and leaves trailing action buttons with their own presses.

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Runtime, TextEdit, col, row, text};
use rune_kit::{IconButton, IconButtonVariant, Kit, TextArea, TextField, TextInput};

struct S {
    input: TextEdit,
    field: TextEdit,
    area: TextEdit,
    actions: usize,
    revealed: bool,
    copied: usize,
}

#[test]
fn textbox_padding_requires_exactly_one_reachable_editor() {
    struct Pair { first: TextEdit, second: TextEdit, hide_second: bool }
    fn view(s: &Pair, _: &mut Cx<Pair>) -> El {
        row().role("textbox").key("box").size(400.0, 60.0).padding(10.0)
            .child(rune::text_input(&s.first, rune::TextStyle::new(13.0, 400.0))
                .key("first").size(120.0, 30.0).on_edit(|s: &mut Pair| &mut s.first))
            .child(col().opacity(if s.hide_second { 0.0 } else { 1.0 }).child(
                rune::text_input(&s.second, rune::TextStyle::new(13.0, 400.0))
                    .key("second").size(120.0, 30.0).on_edit(|s: &mut Pair| &mut s.second)))
    }
    let mut rt = Runtime::new(Pair { first: TextEdit::new("one"), second: TextEdit::new("two"), hide_second: false },
        view, (440.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(2.0, 2.0);
    rt.pointer_up(2.0, 2.0);
    rt.frame(0.0);
    assert!(!rt.state.first.focused && !rt.state.second.focused, "padding cannot choose between two editors");
    rt.update(|s, tx| { s.hide_second = true; tx.instant(); });
    rt.frame(0.0);
    rt.pointer_down(2.0, 2.0);
    rt.pointer_up(2.0, 2.0);
    rt.frame(0.0);
    assert!(rt.state.first.focused && !rt.state.second.focused, "hidden ancestors exclude an editor");
}

#[test]
fn a_copy_button_without_a_handler_still_keeps_its_press() {
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        TextInput::new(s).copy_button().on_edit(|s: &mut TextEdit| s).build(&Kit::neutral(true))
    }
    let mut edit = TextEdit::new("text");
    edit.focused = true;
    edit.set_caret(1);
    let mut rt = Runtime::new(edit, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("action").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.focused);
    assert_eq!(rt.state.range(), (1, 1), "the button press must not place the input's caret");
}

#[test]
fn padding_focus_reaches_an_editor_inside_an_auto_grow_scroll() {
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        TextArea::new(s).auto_grow(2, 2).on_edit(|s: &mut TextEdit| s)
            .build(&Kit::neutral(true)).key("area")
    }
    let mut rt = Runtime::new(TextEdit::new("one\ntwo\nthree\nfour"), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(2.0, 2.0);
    rt.pointer_up(2.0, 2.0);
    rt.frame(0.0);
    assert!(rt.state.focused);
    assert_eq!(rt.state.range(), (0, 0));
}

fn state() -> S {
    S {
        input: TextEdit::new("hunter2"),
        field: TextEdit::new("vault"),
        area: TextEdit::new("notes"),
        actions: 0,
        revealed: false,
        copied: 0,
    }
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let k = Kit::neutral(true);
    let accessories = row()
        .key("accessories")
        .gap(6.0)
        .px(4.0)
        .center_y()
        .child(text("pw").key("hint"))
        .child(
            IconButton::new(k.glyph.check)
                .variant(IconButtonVariant::Ghost)
                .label("Reveal")
                .on_press(|s: &mut S| s.revealed = !s.revealed)
                .build(&k)
                .key("reveal"),
        );
    col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(16.0)
        .child(
            row().key("titlebar").w_full().h(48.0).window_drag().center_y().px(12.0).child(
                TextInput::new(&s.input)
                    .placeholder("Search")
                    .leading_icon(k.glyph.search)
                    .trailing(accessories)
                    .clear_button()
                    .on_edit(|s: &mut S| &mut s.input)
                    .on_action(|s: &mut S, _| s.actions += 1)
                    .build(&k)
                    .key("ti"),
            ),
        )
        .child(
            TextField::new("Label", &s.field)
                .copyable()
                .on_edit(|s: &mut S| &mut s.field)
                .on_action(|s: &mut S, _| s.copied += 1)
                .build(&k)
                .key("tf"),
        )
        .child(TextArea::new(&s.area).on_edit(|s: &mut S| &mut s.area).build(&k).key("ta"))
}

fn find(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap()
}

fn click(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn pressing_any_part_of_a_field_focuses_without_blurring_or_dragging() {
    let mut rt = Runtime::new(state(), view, (480.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let ti = find(&rt, "ti");
    let lead = find(&rt, "leading");
    let hint = find(&rt, "hint");
    let reveal = find(&rt, "reveal");
    let clear = find(&rt, "action");

    // 1. Clicking the leading icon focuses the field, puts the caret at the start, and does not drag the window.
    click(&mut rt, lead.rect[0] + lead.rect[2] * 0.5, lead.rect[1] + lead.rect[3] * 0.5);
    assert!(rt.take_titlebar_action().is_none(), "pressing a field in a titlebar never drags the window");
    assert!(rt.state.input.focused, "leading icon focuses the field");
    assert_eq!(rt.state.input.range(), (0, 0), "leading icon places caret at start");

    // 2. While already focused, clicking the trailing accessory area (not a button) or top/bottom padding keeps focus and moves the caret to the end.
    click(&mut rt, hint.rect[0] + hint.rect[2] * 0.5, ti.rect[1] + 2.0);
    assert!(rt.take_titlebar_action().is_none());
    assert!(rt.state.input.focused, "clicking trailing accessory area or top padding must not blur");
    assert_eq!(rt.state.input.range(), (7, 7), "trailing side places caret at end");

    // Clicking the bottom-left padding moves the caret back to the start without blurring.
    click(&mut rt, ti.rect[0] + 3.0, ti.rect[1] + ti.rect[3] - 2.0);
    assert!(rt.state.input.focused, "clicking bottom-left padding must not blur");
    assert_eq!(rt.state.input.range(), (0, 0), "leading padding places caret at start");

    // 3. Trailing buttons still take their own press.
    click(&mut rt, reveal.rect[0] + reveal.rect[2] * 0.5, reveal.rect[1] + reveal.rect[3] * 0.5);
    assert!(rt.state.revealed, "trailing reveal button takes its own press");
    click(&mut rt, clear.rect[0] + clear.rect[2] * 0.5, clear.rect[1] + clear.rect[3] * 0.5);
    assert_eq!(rt.state.actions, 1, "clear button takes its own press");

    // 4. TextField: leading and trailing padding focus and place the caret; copy button takes its own press.
    let wrapper = find(&rt, "wrapper");
    let copy = find(&rt, "copy");
    click(&mut rt, wrapper.rect[0] + wrapper.rect[2] - 30.0, wrapper.rect[1] + 2.0);
    assert!(rt.state.field.focused, "TextField padding focuses the field");
    assert_eq!(rt.state.field.range(), (5, 5), "TextField trailing padding places caret at end");
    click(&mut rt, wrapper.rect[0] + 3.0, wrapper.rect[1] + wrapper.rect[3] - 2.0);
    assert!(rt.state.field.focused, "TextField leading padding keeps focus");
    assert_eq!(rt.state.field.range(), (0, 0), "TextField leading padding places caret at start");
    click(&mut rt, copy.rect[0] + copy.rect[2] * 0.5, copy.rect[1] + copy.rect[3] * 0.5);
    assert_eq!(rt.state.copied, 1, "TextField copy button takes its own press");

    // 5. TextArea: bottom/trailing padding focuses at end; leading padding focuses at start without blurring.
    let ta = find(&rt, "ta");
    click(&mut rt, ta.rect[0] + ta.rect[2] - 4.0, ta.rect[1] + ta.rect[3] - 4.0);
    assert!(rt.state.area.focused, "TextArea bottom-right padding focuses the field");
    assert_eq!(rt.state.area.range(), (5, 5), "TextArea trailing/bottom padding places caret at end");
    click(&mut rt, ta.rect[0] + 2.0, ta.rect[1] + 4.0);
    assert!(rt.state.area.focused, "TextArea leading padding keeps focus");
    assert_eq!(rt.state.area.range(), (0, 0), "TextArea leading padding places caret at start");
}

#[test]
fn a_launcher_size_style_scales_the_box_and_the_caret() {
    struct Launcher {
        plain: TextEdit,
        big: TextEdit,
        launcher: TextEdit,
        large_small_style: TextEdit,
        tight: TextEdit,
    }
    fn view(s: &Launcher, _: &mut Cx<Launcher>) -> El {
        let k = Kit::neutral(true);
        let style_24 = rune::TextStyle::new(17.0, 400.0).lh(24.0);
        col()
            .child(TextInput::new(&s.plain).on_edit(|s: &mut Launcher| &mut s.plain).build(&k).key("plain"))
            .child(
                TextInput::new(&s.big)
                    .placeholder("Search")
                    .text_style(style_24)
                    .on_edit(|s: &mut Launcher| &mut s.big)
                    .build(&k)
                    .key("big"),
            )
            .child(
                TextInput::new(&s.launcher)
                    .placeholder("Type a command")
                    .leading_icon(k.glyph.search)
                    .clear_button()
                    .text_style(style_24)
                    .height(56.0)
                    .on_edit(|s: &mut Launcher| &mut s.launcher)
                    .build(&k)
                    .key("launcher"),
            )
            .child(
                TextInput::new(&s.large_small_style)
                    .large()
                    .text_style(rune::TextStyle::new(13.0, 500.0).lh(16.0))
                    .build(&k)
                    .key("large-compact"),
            )
            .child(
                TextInput::new(&s.tight)
                    .text_style(style_24)
                    .height(10.0)
                    .build(&k)
                    .key("tight"),
            )
    }
    let state = Launcher {
        plain: TextEdit::new("hi"),
        big: TextEdit::new("hi"),
        launcher: TextEdit::new("hi"),
        large_small_style: TextEdit::new("hi"),
        tight: TextEdit::new("hi"),
    };
    let mut rt = Runtime::new(state, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let by_path = |rt: &Runtime<Launcher>, path: &str| rt.elements().into_iter().find(|e| e.path.ends_with(path)).unwrap();
    let h = |rt: &Runtime<Launcher>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect[3];
    assert_eq!(
        (h(&rt, "plain"), h(&rt, "big"), h(&rt, "launcher"), h(&rt, "large-compact"), h(&rt, "tight")),
        (28.0, 36.0, 56.0, 32.0, 24.0),
        "box grows with style, keeps large's 32 floor, and clamps height to at least line_px"
    );
    let line = |rt: &Runtime<Launcher>| rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("input")).map(|e| e.rect[3]).collect::<Vec<_>>();
    assert_eq!(line(&rt), [16.0, 24.0, 24.0, 16.0, 24.0], "the editor's line follows the style");

    // In the 56 pt launcher box, the 24 pt editor, leading icon, and clear button are all vertically centred.
    let box_rect = by_path(&rt, "launcher").rect;
    let input_rect = by_path(&rt, "launcher/value/input").rect;
    let lead_rect = by_path(&rt, "launcher/value/leading").rect;
    let action_rect = by_path(&rt, "launcher/action").rect;
    let box_cy = box_rect[1] + box_rect[3] * 0.5;
    for (name, r) in [("input", input_rect), ("leading", lead_rect), ("action", action_rect)] {
        assert!(((r[1] + r[3] * 0.5) - box_cy).abs() < 0.01, "{name} is vertically centred in the 56 pt box: {r:?} vs {box_rect:?}");
    }

    // Focus the 56 pt launcher field and check that its caret is 24 pt tall and vertically centred.
    let (x, y) = (box_rect[0] + 40.0, box_cy);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.launcher.focused);
    let caret = by_path(&rt, "launcher/value/input").caret.expect("focused launcher caret");
    assert_eq!(caret[3], 24.0, "caret height matches the 24 pt line height");
    assert!(((caret[1] + caret[3] * 0.5) - box_cy).abs() < 0.01, "caret is vertically centred in the 56 pt box: {caret:?}");
}

#[test]
fn any_unfocusable_element_can_keep_an_outside_field_focused_and_still_press() {
    struct P { field: TextEdit, pressed: usize }
    fn view(s: &P, _: &mut Cx<P>) -> El {
        col().gap(8.0)
            .child(TextInput::new(&s.field).on_edit(|s: &mut P| &mut s.field).build(&Kit::neutral(true)).key("field"))
            .child(row().key("plain").size(100.0, 30.0).on_press(|s: &mut P| s.pressed += 1))
            .child(row().key("keeper").size(100.0, 30.0).preserve_focus_on_press(true).on_press(|s: &mut P| s.pressed += 10))
    }
    let mut field = TextEdit::new("x");
    field.focused = true;
    let mut rt = Runtime::new(P { field, pressed: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("keeper").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressed, 10, "the press still reaches on_press");
    assert!(rt.state.field.focused, "the field keeps focus");
    let (x, y) = rt.find("plain").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.field.focused, "without the flag a press blurs, as before");
}

#[test]
fn a_plain_field_draws_no_box_but_still_focuses_on_a_press_anywhere_and_types() {
    struct P {
        boxed: TextEdit,
        plain: TextEdit,
        invalid: TextEdit,
        disabled: TextEdit,
        actions: usize,
    }
    fn view(s: &P, _: &mut Cx<P>) -> El {
        let k = Kit::neutral(true);
        let style_24 = rune::TextStyle::new(17.0, 400.0).lh(24.0);
        col().gap(8.0)
            .child(
                TextInput::new(&s.boxed)
                    .leading_icon(k.glyph.search)
                    .on_edit(|s: &mut P| &mut s.boxed)
                    .build(&k)
                    .key("boxed"),
            )
            .child(
                row().key("outer-box").role("textbox").w_full().px(12.0).child(
                    TextInput::new(&s.plain)
                        .plain()
                        .placeholder("Type a command")
                        .leading_icon(k.glyph.search)
                        .leading_icon_size(18.0)
                        .text_style(style_24)
                        .height(56.0)
                        .width(None)
                        .clear_button()
                        .on_edit(|s: &mut P| &mut s.plain)
                        .on_action(|s: &mut P, _| s.actions += 1)
                        .build(&k)
                        .key("plain"),
                ),
            )
            .child(
                TextInput::new(&s.invalid)
                    .plain()
                    .placeholder("Bad")
                    .invalid(true)
                    .state(rune_kit::State::Hover)
                    .on_edit(|s: &mut P| &mut s.invalid)
                    .build(&k)
                    .key("invalid"),
            )
            .child(
                TextInput::new(&s.disabled)
                    .plain()
                    .leading_icon(k.glyph.search)
                    .clear_button()
                    .disabled(true)
                    .on_edit(|s: &mut P| &mut s.disabled)
                    .on_action(|s: &mut P, _| s.actions += 10)
                    .build(&k)
                    .key("disabled"),
            )
    }
    let mut rt = Runtime::new(
        P {
            boxed: TextEdit::new("a"),
            plain: TextEdit::new(""),
            invalid: TextEdit::new("err"),
            disabled: TextEdit::new("off"),
            actions: 0,
        },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let k = Kit::neutral(true);
    let info = |rt: &Runtime<P>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let by_path = |rt: &Runtime<P>, path: &str| rt.elements().into_iter().find(|e| e.path.ends_with(path)).unwrap();
    let ink = |rt: &Runtime<P>, key: &str| {
        let r = info(rt, key).rect;
        rt.instances.iter().filter(|i| {
            let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
            cx >= r[0] && cx <= r[0] + r[2] && cy >= r[1] && cy <= r[1] + r[3] && i.rect[2] >= r[2] - 0.5
        }).count()
    };
    let plain = info(&rt, "plain");
    assert_eq!(plain.role, "textbox", "a11y role unchanged");
    assert_eq!(by_path(&rt, "plain/value/input").label.as_deref(), Some("Type a command"), "the editor carries the name");
    assert_eq!(plain.fill.a, 0.0, "no fill");
    assert!(info(&rt, "boxed").fill.a > 0.0);
    assert_eq!(ink(&rt, "plain"), 0, "unfocused plain draws no box, shadow or border");
    assert_eq!(ink(&rt, "invalid"), 0, "hovered + invalid plain draws no box, hover tint or outline");
    assert!(ink(&rt, "boxed") > 0);
    assert_eq!(by_path(&rt, "invalid/value/input").text_color, Some(k.c.danger.fg), "invalid plain shows as red text");
    let dis_inp = by_path(&rt, "disabled/value/input").rect;
    let dis_glyph = rt.instances.iter().find(|i| {
        i.params[1] == rune::render::KIND_GLYPH && i.rect[0] >= dis_inp[0] && i.rect[0] < dis_inp[0] + dis_inp[2] && i.rect[1] >= dis_inp[1] && i.rect[1] < dis_inp[1] + dis_inp[3]
    }).expect("disabled glyph");
    let mut opacity = vec![1.0];
    for i in rt.instances.iter().take_while(|i| !std::ptr::eq(*i, dis_glyph)) {
        if i.params[1] == rune::render::KIND_LAYER { opacity.push(opacity.last().unwrap() * i.fill[3]); }
        if i.params[1] == rune::render::KIND_LAYER_END { opacity.pop(); }
    }
    assert!((dis_glyph.fill[3] * opacity.last().unwrap() - 0.5).abs() < 0.01, "disabled plain dims to 0.5");

    // In the 56 pt plain launcher header, leading icon (18 pt), input (24 pt), placeholder glyphs and clear button (28 pt) are all vertically centred.
    let b = plain.rect;
    let b_cy = b[1] + b[3] * 0.5;
    let lead = by_path(&rt, "plain/value/leading").rect;
    let inp = by_path(&rt, "plain/value/input").rect;
    assert!(!rt.elements().iter().any(|e| e.path.ends_with("plain/action")), "empty plain field hides clear button");
    assert_eq!((b[3], lead[2], lead[3], inp[3]), (56.0, 26.0, 18.0, 24.0));
    for (name, r) in [("leading", lead), ("input", inp)] {
        assert!(((r[1] + r[3] * 0.5) - b_cy).abs() < 0.01, "{name} vertically centred in 56 pt plain box: {r:?} vs {b:?}");
    }
    let placeholder_glyphs: Vec<_> = rt.instances.iter().filter(|i| {
        i.params[1] == rune::render::KIND_GLYPH && i.rect[0] >= inp[0] && i.rect[0] < inp[0] + inp[2] && i.rect[1] >= b[1] && i.rect[1] < b[1] + b[3]
    }).collect();
    assert!(!placeholder_glyphs.is_empty(), "empty plain field paints placeholder glyphs");
    let (py0, py1) = placeholder_glyphs.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| (lo.min(g.rect[1]), hi.max(g.rect[1] + g.rect[3])));
    assert!((((py0 + py1) * 0.5) - b_cy).abs() < 4.0, "placeholder glyphs sit centred in the 56 pt box: {py0}..{py1} vs {b_cy}");

    // Moving the pointer over the plain field draws no hover box.
    rt.pointer_move(b[0] + 50.0, b_cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(ink(&rt, "plain"), 0, "pointer hover over plain draws no tint");

    // Pressing the outer role("textbox") container's padding routes focus to the plain field inside it.
    let outer = info(&rt, "outer-box").rect;
    rt.pointer_down(outer[0] + 2.0, b_cy);
    rt.pointer_up(outer[0] + 2.0, b_cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.plain.focused, "outer role(\"textbox\") padding focuses the plain field");
    assert_eq!(ink(&rt, "plain"), 0, "focused plain draws no outline");
    let caret = by_path(&rt, "plain/value/input").caret.expect("focused plain caret");
    let ime = rt.ime_area.expect("focused plain IME area");
    assert_eq!(caret[3], 24.0);
    assert!(((caret[1] + caret[3] * 0.5) - b_cy).abs() < 0.01, "caret vertically centred: {caret:?}");
    assert!((ime[0] - caret[0]).abs() < 0.01 && (ime[1] - caret[1]).abs() < 0.01 && (ime[3] - 24.0).abs() < 0.01, "IME rect matches caret: {ime:?} vs {caret:?}");

    // Typing and pressing inside the plain field's own padding and clear button work as in the boxed field.
    rt.key(rune::KeyEvent { key: rune::Key::Text("hi".into()), mods: rune::Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.plain.text, "hi");
    let clear = by_path(&rt, "plain/action").rect;
    assert_eq!(clear[3], 28.0);
    assert!((clear[0] + clear[2] - (b[0] + b[2])).abs() < 0.01, "clear button reaches the right edge");
    assert!(((clear[1] + clear[3] * 0.5) - b_cy).abs() < 0.01, "clear vertically centred in 56 pt plain box: {clear:?} vs {b:?}");
    rt.pointer_down(b[0] + 1.0, b[1] + b[3] - 1.0);
    rt.pointer_up(b[0] + 1.0, b[1] + b[3] - 1.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.plain.focused && rt.state.plain.range() == (0, 0), "plain padding keeps focus and moves caret to start");
    rt.key(rune::KeyEvent { key: rune::Key::Text("x".into()), mods: rune::Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.plain.text, "xhi", "typing reaches the field");
    rt.pointer_down(clear[0] + 2.0, clear[1] + 2.0);
    rt.pointer_up(clear[0] + 2.0, clear[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.actions, 1, "on_action still fires");
    assert!(rt.state.plain.focused, "clear button inside plain field does not blur it");
}

#[test]
fn the_leading_icon_size_scales_the_icon_and_moves_the_text() {
    struct P { a: TextEdit, b: TextEdit }
    fn view(s: &P, _: &mut Cx<P>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(TextInput::new(&s.a).leading_icon(k.glyph.search).height(56.0).build(&k).key("a"))
            .child(TextInput::new(&s.b).leading_icon(k.glyph.search).leading_icon_size(24.0).height(56.0).build(&k).key("b"))
    }
    let mut rt = Runtime::new(P { a: TextEdit::new("x"), b: TextEdit::new("x") }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let at = |path: &str| rt.elements().into_iter().find(|e| e.path.ends_with(path)).unwrap().rect;
    let (ia, ib) = (at("a/value/leading"), at("b/value/leading"));
    let (ta, tb) = (at("a/value/input"), at("b/value/input"));
    assert_eq!((ia[2] - 8.0, ib[2] - 8.0), (16.0, 24.0), "icon box is pad plus the icon");
    assert_eq!(tb[0] - ta[0], 8.0, "the text starts 8 points later");
    let (a, b) = (at("a"), at("b"));
    assert!(((ib[1] + ib[3] * 0.5) - (b[1] + b[3] * 0.5)).abs() < 0.01 && ((ia[1] + ia[3] * 0.5) - (a[1] + a[3] * 0.5)).abs() < 0.01);
}

#[test]
fn secure_text_input_revealed_draws_plain_glyphs_and_keeps_secure_protections() {
    struct Form {
        plain: TextEdit,
        secret: TextEdit,
        revealed: bool,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true);
        col().gap(8.0)
            .child(TextInput::new(&s.plain).on_edit(|s: &mut Form| &mut s.plain).build(&k).key("plain"))
            .child(
                TextInput::new(&s.secret)
                    .secure()
                    .revealed(s.revealed)
                    .copy_button()
                    .on_edit(|s: &mut Form| &mut s.secret)
                    .build(&k)
                    .key("secret"),
            )
    }
    let mut plain = TextEdit::new("hé🙂 world");
    plain.set_caret(3);
    let mut secret = TextEdit::new("hé🙂 world");
    secret.set_caret(3);
    secret.focused = true;
    let mut rt = Runtime::new(Form { plain, secret, revealed: true }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert!(rt.state.secret.is_secure() && rt.state.secret.is_revealed());
    assert!(rt.has_secure_focus());
    assert!(rt.find("action").is_none(), "plain copy button stays suppressed on secure TextInput");
    let secret_inp = rt.elements().into_iter().find(|e| e.path.ends_with("secret/value/input")).unwrap();
    assert!(secret_inp.text.is_none(), "accessibility text remains None on revealed secure TextInput");
    let secret_caret = secret_inp.caret.expect("focused revealed TextInput caret");

    // Caret x offset inside the revealed secure TextInput matches the plain TextInput at the same byte.
    rt.update(|s, _| { s.secret.focused = false; s.plain.focused = true; });
    rt.frame(0.0);
    let plain_inp = rt.elements().into_iter().find(|e| e.path.ends_with("plain/value/input")).unwrap();
    let plain_caret = plain_inp.caret.expect("focused plain TextInput caret");
    assert!(((secret_caret[0] - secret_inp.rect[0]) - (plain_caret[0] - plain_inp.rect[0])).abs() < 0.01);

    // Toggling revealed off masks the field and moves the caret to the 2-bullet position for "hé".
    rt.update(|s, _| { s.plain.focused = false; s.secret.focused = true; s.revealed = false; });
    rt.frame(0.0);
    assert!(rt.state.secret.is_secure() && !rt.state.secret.is_revealed());
    let masked_inp = rt.elements().into_iter().find(|e| e.path.ends_with("secret/value/input")).unwrap();
    let masked_caret = masked_inp.caret.expect("focused masked TextInput caret");
    assert_ne!(masked_caret[0], secret_caret[0], "masked bullet width differs from plain text width");
}

#[test]
fn secure_text_area_masks_multiline_secrets_wraps_long_tokens_when_revealed_and_scrolls() {
    use rune::{Key, KeyEvent, Mods};
    struct Form {
        secret: TextEdit,
        revealed: bool,
        submitted: usize,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true);
        col().padding(12.0).child(
            TextArea::new(&s.secret)
                .secure()
                .revealed(s.revealed)
                .placeholder("Paste private key")
                .max_height(100.0)
                .on_edit(|s: &mut Form| &mut s.secret)
                .on_submit(|s: &mut Form, _| s.submitted += 1)
                .build(&k)
                .key("area"),
        )
    }

    let mut rt = Runtime::new(
        Form { secret: TextEdit::new(""), revealed: false, submitted: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let area0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    let inp0 = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll/input")).unwrap();
    assert!(inp0.text.is_none());

    // Focus by clicking the TextArea, paste a multi-line base64 fixture, then press Enter and type.
    rt.pointer_down(area0.rect[0] + 20.0, area0.rect[1] + 20.0);
    rt.pointer_up(area0.rect[0] + 20.0, area0.rect[1] + 20.0);
    rt.frame(0.0);
    assert!(rt.state.secret.is_secure() && rt.has_secure_focus());

    let line_blob = "AAAAB3NzaC1yc2EAAAADAQABAAABAQDfakebase64keymaterialwithoutspaces0123456789ABCDEF==";
    let pem = format!(
        "-----BEGIN FAKE PRIVATE KEY-----\r\n{line_blob}\r\n{line_blob}\r\n{line_blob}"
    );
    rt.paste(&pem);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text("-----END FAKE PRIVATE KEY-----".into()), mods: Mods::default() });
    rt.frame(0.0);

    assert_eq!(rt.state.submitted, 0, "Enter in secure TextArea inserts newline without submitting");
    assert_eq!(rt.state.secret.text.lines().count(), 5);

    // Hidden mode keeps the fixed height and fixed mask regardless of secret length/line count.
    let area_hidden = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    let inp_hidden = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll/input")).unwrap();
    assert_eq!(area_hidden.rect[3], area0.rect[3], "hidden secure TextArea height stays fixed");
    assert_eq!(inp_hidden.rect[3], inp0.rect[3], "hidden secure input height stays 1 line");

    // Reveal: unbroken base64 lines wrap within the TextArea width, and overflowing lines scroll inside max_height.
    rt.update(|s, tx| {
        s.revealed = true;
        tx.instant();
    });
    rt.frame(0.0);
    let area_rev = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    let scroll_rev = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll")).unwrap();
    let inp_rev = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll/input")).unwrap();
    assert!(area_rev.rect[3] <= 100.5, "TextArea respects max_height (got {})", area_rev.rect[3]);
    assert!(
        inp_rev.rect[3] > scroll_rev.rect[3] + 30.0,
        "wrapped multi-line secret is taller than the scroll viewport ({} vs {})",
        inp_rev.rect[3],
        scroll_rev.rect[3]
    );
    assert!(
        inp_rev.rect[2] <= scroll_rev.rect[2] + 0.5,
        "long unbroken base64 lines wrap without overflowing horizontally ({} vs {})",
        inp_rev.rect[2],
        scroll_rev.rect[2]
    );

    // Typing at the end keeps the caret scrolled into view inside the scroll viewport.
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(0.0);
    let scroll_after = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll")).unwrap();
    let inp_after = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll/input")).unwrap();
    let caret = inp_after.caret.expect("focused revealed TextArea caret");
    assert!(
        caret[1] >= scroll_after.rect[1] - 1.0 && caret[1] + caret[3] <= scroll_after.rect[1] + scroll_after.rect[3] + 1.0,
        "caret {caret:?} scrolled into viewport {:?}",
        scroll_after.rect
    );

    // Hiding again restores the fixed 1-line mask height while preserving the multi-line text.
    rt.update(|s, _| s.revealed = false);
    rt.frame(0.0);
    let inp_rehidden = rt.elements().into_iter().find(|e| e.path.ends_with("area/scroll/input")).unwrap();
    assert_eq!(inp_rehidden.rect[3], inp0.rect[3]);
    let area_rehidden = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    assert_eq!(area_rehidden.rect[3], area_hidden.rect[3]);
    assert_eq!(rt.state.secret.text.lines().count(), 5);
}

#[test]
fn secure_text_area_growth_and_small_height_cap_do_not_disclose_hidden_lines() {
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(TextArea::new(s).secure().auto_grow(2, 6).build(&k).key("growing"))
            .child(TextArea::new(s).secure().rows(8).max_height(40.0).build(&k).key("capped"))
    }
    let measure = |secret: &str| {
        let mut rt = Runtime::new(TextEdit::new(secret), view, (320.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.elements().into_iter().map(|e| (e.path, e.rect, e.target, e.caret)).collect::<Vec<_>>()
    };
    let short = measure("fictional");
    let long = measure(&"fictional\n".repeat(100));
    assert_eq!(short, long);
    let capped = short.iter().find(|e| e.0.ends_with("capped")).unwrap();
    assert!(capped.1[3] <= 40.5, "max_height takes precedence over rows: {:?}", capped.1);
}

#[test]
fn secure_text_area_replaces_pristine_secret_on_first_edit() {
    use rune::{Key, KeyEvent, Mods};
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col().padding(12.0).child(
            TextArea::new(s)
                .secure()
                .on_edit(|s: &mut TextEdit| s)
                .build(&k)
                .key("area"),
        )
    }

    let mut rt = Runtime::new(
        TextEdit::new("-----BEGIN FAKE KEY-----\ninitial-line"),
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let area = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    rt.pointer_down(area.rect[0] + 16.0, area.rect[1] + 16.0);
    rt.pointer_up(area.rect[0] + 16.0, area.rect[1] + 16.0);
    rt.frame(0.0);
    assert!(rt.state.is_pristine());

    rt.paste("replacement-line-1\nreplacement-line-2");
    rt.frame(0.0);
    assert_eq!(rt.state.text, "replacement-line-1\nreplacement-line-2");
    assert!(!rt.state.is_pristine());

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text("replacement-line-3".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.text, "replacement-line-1\nreplacement-line-2\nreplacement-line-3");
}

#[test]
fn text_area_on_key_intercepts_paste_and_edit_chords_before_editor() {
    use rune::{Key, KeyEvent, Mods};
    struct State {
        edit: TextEdit,
        consume: bool,
        seen: Vec<Key>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(false);
        col().padding(12.0).child(
            TextArea::new(&s.edit)
                .label("Area")
                .on_edit(|s: &mut State| &mut s.edit)
                .on_key(|s: &mut State, key, _| {
                    s.seen.push(key.key.clone());
                    if s.consume {
                        if matches!(key.key, Key::Command('v')) {
                            s.edit.insert("[handled]");
                        }
                        true
                    } else {
                        false
                    }
                })
                .build(&k)
                .key("area"),
        )
    }

    let clipboard = rune::clipboard::memory();
    clipboard.set_text("clipboard");
    let mut rt = Runtime::new(
        State { edit: TextEdit::new(""), consume: true, seen: Vec::new() },
        view,
        (320.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);

    let area = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("area")).unwrap();
    rt.pointer_down(area.rect[0] + 16.0, area.rect[1] + 16.0);
    rt.pointer_up(area.rect[0] + 16.0, area.rect[1] + 16.0);
    rt.frame(0.0);

    let primary = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), logo: cfg!(target_os = "macos"), ..Mods::default() };
    let primary_shift = Mods { shift: true, ..primary };
    let press = |rt: &mut Runtime<State>, key: Key, mods: Mods| {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.0);
        rt.frame(0.0);
    };

    // Consuming Command('v') in TextArea::on_key prevents clipboard paste.
    press(&mut rt, Key::Command('v'), primary);
    assert_eq!(rt.state.edit.text, "[handled]");

    // Consuming select-all, copy, cut, undo, redo prevents editor handling.
    let sel_before = (rt.state.edit.anchor, rt.state.edit.focus);
    press(&mut rt, Key::Command('a'), primary);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), sel_before);
    press(&mut rt, Key::Command('c'), primary);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("clipboard"));
    press(&mut rt, Key::Command('x'), primary);
    assert_eq!(rt.state.edit.text, "[handled]");
    press(&mut rt, Key::Command('z'), primary);
    assert_eq!(rt.state.edit.text, "[handled]");
    press(&mut rt, Key::Command('z'), primary_shift);
    assert_eq!(rt.state.edit.text, "[handled]");
    if !cfg!(target_os = "macos") {
        press(&mut rt, Key::Command('y'), primary);
        assert_eq!(rt.state.edit.text, "[handled]");
    }

    // Declining in TextArea::on_key lets paste, select-all, copy, cut, undo and redo run normally.
    rt.state.consume = false;
    press(&mut rt, Key::Command('v'), primary);
    assert_eq!(rt.state.edit.text, "[handled]clipboard");
    press(&mut rt, Key::Command('a'), primary);
    assert_eq!(rt.state.edit.selected(), "[handled]clipboard");
    press(&mut rt, Key::Command('c'), primary);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("[handled]clipboard"));
    press(&mut rt, Key::Command('x'), primary);
    assert_eq!(rt.state.edit.text, "");
    press(&mut rt, Key::Command('z'), primary);
    assert_eq!(rt.state.edit.text, "[handled]clipboard");
    press(&mut rt, Key::Command('z'), primary_shift);
    assert_eq!(rt.state.edit.text, "");
    if !cfg!(target_os = "macos") {
        press(&mut rt, Key::Command('z'), primary);
        assert_eq!(rt.state.edit.text, "[handled]clipboard");
        press(&mut rt, Key::Command('y'), primary);
        assert_eq!(rt.state.edit.text, "");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_middle_click_on_kit_textbox_padding_focuses_and_blocks_ancestors_and_autoscroll() {
    use rune::{Cursor, PointerButton, ScrollSpec};
    struct Form {
        input: TextEdit,
        field: TextEdit,
        area: TextEdit,
        grow: TextEdit,
        secret: TextEdit,
        disabled: TextEdit,
        readonly: TextEdit,
        ancestor_middle: usize,
        ancestor_btn: usize,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true);
        col().key("scroller").size(400.0, 520.0).scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full().h(1200.0).padding(12.0).gap(12.0)
                    .on_middle_press(|s: &mut Form| s.ancestor_middle += 1)
                    .child(
                        col().w_full().gap(10.0)
                            .pointer_buttons([PointerButton::Middle])
                            .on_press(|s: &mut Form| s.ancestor_btn += 1)
                            .child(
                                TextInput::new(&s.input)
                                    .leading_icon(k.glyph.search)
                                    .clear_button()
                                    .on_edit(|s: &mut Form| &mut s.input)
                                    .build(&k)
                                    .key("ti"),
                            )
                            .child(
                                TextField::new("Field", &s.field)
                                    .copyable()
                                    .on_edit(|s: &mut Form| &mut s.field)
                                    .build(&k)
                                    .key("tf"),
                            )
                            .child(
                                TextArea::new(&s.area)
                                    .on_edit(|s: &mut Form| &mut s.area)
                                    .build(&k)
                                    .key("ta"),
                            )
                            .child(
                                TextArea::new(&s.grow)
                                    .auto_grow(2, 2)
                                    .on_edit(|s: &mut Form| &mut s.grow)
                                    .build(&k)
                                    .key("grow"),
                            ),
                    )
                    .child(
                        TextInput::new(&s.secret)
                            .secure()
                            .on_edit(|s: &mut Form| &mut s.secret)
                            .build(&k)
                            .key("secret"),
                    )
                    .child(
                        TextInput::new(&s.disabled)
                            .disabled(true)
                            .on_edit(|s: &mut Form| &mut s.disabled)
                            .build(&k)
                            .key("disabled"),
                    )
                    .child(TextInput::new(&s.readonly).build(&k).key("readonly")),
            )
    }
    let mut rt = Runtime::new(
        Form {
            input: TextEdit::new("alpha"),
            field: TextEdit::new("beta"),
            area: TextEdit::new("gamma"),
            grow: TextEdit::new("one\ntwo\nthree"),
            secret: TextEdit::new("hunter2"),
            disabled: TextEdit::new("locked"),
            readonly: TextEdit::new("fixed"),
            ancestor_middle: 0,
            ancestor_btn: 0,
        },
        view,
        (400.0, 520.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let rect = |rt: &Runtime<Form>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
    };
    let mid_click = |rt: &mut Runtime<Form>, x: f32, y: f32| {
        rt.button_down(x, y, PointerButton::Middle);
        rt.pointer_move(x, y + 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!matches!(rt.cursor(), Cursor::Image(_)), "middle-clicking editable wrapper must not start autoscroll");
        rt.button_up(x, y + 60.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
    };

    // TextInput leading icon / padding.
    let lead = rect(&rt, "leading");
    mid_click(&mut rt, lead[0] + lead[2] * 0.5, lead[1] + lead[3] * 0.5);
    assert!(rt.state.input.focused && rt.state.input.range() == (0, 0));

    // TextField wrapper trailing padding.
    let tf = rect(&rt, "wrapper");
    mid_click(&mut rt, tf[0] + tf[2] - 32.0, tf[1] + 2.0);
    assert!(rt.state.field.focused && rt.state.field.range() == (4, 4));

    // TextArea bottom-right padding.
    let ta = rect(&rt, "ta");
    mid_click(&mut rt, ta[0] + ta[2] - 4.0, ta[1] + ta[3] - 4.0);
    assert!(rt.state.area.focused && rt.state.area.range() == (5, 5));

    // Auto-grow TextArea top-left padding.
    let grow = rect(&rt, "grow");
    mid_click(&mut rt, grow[0] + 2.0, grow[1] + 2.0);
    assert!(rt.state.grow.focused && rt.state.grow.range() == (0, 0));

    assert_eq!(rt.state.ancestor_middle, 0, "ancestor on_middle_press must not fire");
    assert_eq!(rt.state.ancestor_btn, 0, "ancestor pointer_buttons([Middle]) must not fire");

    // Secure, disabled, and read-only TextInputs never take primary paste or focus on middle-click.
    for key in ["secret", "disabled", "readonly"] {
        let r = rect(&rt, key);
        rt.button_down(r[0] + 2.0, r[1] + 2.0, PointerButton::Middle);
        rt.button_up(r[0] + 2.0, r[1] + 2.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
    }
    assert!(!rt.state.secret.focused && !rt.state.disabled.focused && !rt.state.readonly.focused);
}
