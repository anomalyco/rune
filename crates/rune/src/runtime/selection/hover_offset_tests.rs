//! Headless tests for engine-tracked zero-redraw `El::on_hover_offset` and `HoverOffsetHandler`.

use std::mem::size_of;
use std::rc::Rc;

use super::links;
use crate::el::TextCold;
use crate::{
    Cx, El, Env, HoverOffsetHandler, Ime, Runtime, ScrollSpec, TextEdit, TextStyle, TouchPhase,
    Transition, Tx, col, el, text, text_input,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
    panic!("never settled");
}

fn node_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn glyph_box<S: 'static>(rt: &Runtime<S>, key: &str, start: usize, end: usize) -> [f32; 4] {
    let core = rt.core();
    let i = node_by_key(rt, key);
    let n = &core.tree.nodes[i];
    let z = core.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
    let scroll_x = n
        .input
        .as_deref()
        .filter(|inp| inp.single_line)
        .map_or(0.0, |_| core.edit.input_scroll.get(n.path.as_str()).copied().unwrap_or(0.0) * z);
    let spec = n.text_spec().expect("text spec");
    let flow = n.text_layout().expect("text layout").view();
    let s = core.env.scale;
    let [ox, oy] = links::origin(core.tree.tables.node_inset(n), spec, flow, core.drawn_box(i), s, z);
    let px = s / z;
    let (bb, _) = flow
        .range_boxes(start, end, true)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no box for {start}..{end} on {key:?}"));
    [
        ox + bb.x0 as f32 / px - scroll_x,
        oy + bb.y0 as f32 / px,
        ox + bb.x1 as f32 / px - scroll_x,
        oy + bb.y1 as f32 / px,
    ]
}

fn mid(r: [f32; 4]) -> (f32, f32) {
    ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
}

#[test]
fn hover_offset_size_invariants_and_zero_cost_when_unset() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<TextCold>() <= 96, "TextCold grew to {}", size_of::<TextCold>());
    assert!(size_of::<Tx>() <= 400, "Tx grew to {}", size_of::<Tx>());
    assert_eq!(size_of::<HoverOffsetHandler>(), size_of::<Rc<dyn Fn()>>());

    // Calling on_hover_offset on a non-text element is a harmless no-op.
    let _plain = el().on_hover_offset(|_: &mut (), _, _| {});

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(280.0, 100.0).padding(12.0).child(
            text("Plain text without hover offset")
                .key("plain")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .w(240.0),
        )
    }

    let mut rt = Runtime::new((), view, (280.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().tree.has_text_hover_offset, "has_text_hover_offset must stay false when unset");

    let b0 = glyph_box(&rt, "plain", 0, 1);
    let b3 = glyph_box(&rt, "plain", 3, 4);
    assert!(!rt.observe_pointer(mid(b0).0, mid(b0).1), "unset on_hover_offset schedules zero redraws");
    assert!(!rt.observe_pointer(mid(b3).0, mid(b3).1), "unset on_hover_offset stays quiet across glyphs");
}

#[test]
fn hover_offset_zero_redraw_in_whitespace_intra_glyph_and_trailing_half_never_snaps() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        static_events: Vec<Option<usize>>,
        input_events: Vec<Option<usize>>,
        ellip_events: Vec<Option<usize>>,
    }

    const LINE: &str = "let alpha = 1;\n\nend"; // "alpha" is bytes 4..9; byte 8 is 'a', byte 9 is ' '

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(360.0, 220.0).padding(12.0).gap(8.0)
            .child(
                text(LINE)
                    .key("doc")
                    .font(style)
                    .w(300.0)
                    .on_hover_offset(|s: &mut State, off, tx| {
                        tx.live_only();
                        s.static_events.push(off);
                    }),
            )
            .child(
                text_input(&s.edit, style)
                    .key("field")
                    .w(300.0)
                    .h(68.0)
                    .on_edit(|s: &mut State| &mut s.edit)
                    .on_hover_offset(|s: &mut State, off, tx| {
                        tx.live_only();
                        s.input_events.push(off);
                    }),
            )
            .child(
                text("alpha beta gamma delta epsilon zeta")
                    .key("ellip")
                    .font(style)
                    .w(80.0)
                    .max_lines(1)
                    .on_hover_offset(|s: &mut State, off, tx| {
                        tx.live_only();
                        s.ellip_events.push(off);
                    }),
            )
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new(LINE), ..State::default() },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);
    assert!(rt.core().tree.has_text_hover_offset);

    // 1. Blank trailing space on line 0 and empty line 1 schedule ZERO redraws and fire nothing.
    let end_char = glyph_box(&rt, "doc", 13, 14);
    let blank_right_x = end_char[2] + 30.0;
    let line0_y = (end_char[1] + end_char[3]) * 0.5;
    let blank_line1_y = end_char[3] + 10.0;
    assert!(!rt.observe_pointer(blank_right_x, line0_y), "blank trailing space needs no redraw");
    assert!(!rt.observe_pointer(blank_right_x + 12.0, line0_y), "moving across blank space stays quiet");
    assert!(!rt.observe_pointer(end_char[0], blank_line1_y), "empty newline row stays quiet");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.static_events.is_empty());

    // 2. Entering byte 4 ('a' of "alpha") wakes observe_pointer once; intra-glyph move stays quiet.
    let b4 = glyph_box(&rt, "doc", 4, 5);
    assert!(rt.observe_pointer(b4[0] + 1.0, (b4[1] + b4[3]) * 0.5), "entering glyph 4 wakes host");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.static_events, [Some(4)]);
    assert!(
        !rt.observe_pointer(b4[0] + 1.5, (b4[1] + b4[3]) * 0.5),
        "intra-glyph move inside byte 4 must not schedule a redraw",
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.static_events, [Some(4)]);

    // 3. Trailing half of byte 8 (last char of 4..9 "alpha") stays inside 4..9 (Some(8), NEVER Some(9)).
    let b8 = glyph_box(&rt, "doc", 8, 9);
    let b8_trailing_x = b8[2] - 0.25;
    let b8_y = (b8[1] + b8[3]) * 0.5;
    assert!(rt.observe_pointer(b8_trailing_x, b8_y));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.static_events, [Some(4), Some(8)], "trailing half of byte 8 must report Some(8), never Some(9)");

    // 4. Moving back into blank trailing space fires None once, then stays quiet.
    assert!(rt.observe_pointer(blank_right_x, line0_y), "leaving glyph into blank space wakes host");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.static_events, [Some(4), Some(8), None]);
    assert!(!rt.observe_pointer(blank_right_x + 15.0, line0_y), "subsequent blank-space move is quiet");

    // 5. Same trailing-half invariant on text_input, plus IME preedit suppression.
    let f8 = glyph_box(&rt, "field", 8, 9);
    assert!(rt.observe_pointer(f8[2] - 0.25, (f8[1] + f8[3]) * 0.5));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.input_events, [Some(8)]);

    rt.update(|s, _| {
        s.edit.set_selection(0, 0);
        s.edit.ime(&Ime::Preedit("xyz".into(), Some((3, 3)), Vec::new()));
    });
    settle(&mut rt);
    assert_eq!(rt.state.input_events.last(), Some(&None), "IME preedit clears hover offset to None");

    // 6. Elided text: glyph before ellipsis reports exact byte; ellipsis itself reports None.
    let e0 = glyph_box(&rt, "ellip", 0, 1);
    rt.pointer_move(mid(e0).0, mid(e0).1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ellip_events.last(), Some(&Some(0)));

    let ellip_i = node_by_key(&rt, "ellip");
    let elision = rt.tree.nodes[ellip_i].elided.expect("narrow truncated text must be elided");
    let ell_box = glyph_box(&rt, "ellip", elision.head, elision.after());
    rt.pointer_move(mid(ell_box).0, mid(ell_box).1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ellip_events.last(), Some(&None), "hovering elision ellipsis must report None");
}

#[test]
fn hover_offset_suppresses_touch_and_drag_handles_scroll_leave_and_unmount() {
    struct State {
        show: bool,
        exiting: bool,
        events: Vec<Option<usize>>,
    }

    const BODY: &str = "alpha beta\ngamma delta\nepsilon zeta";

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut sc = col().key("sc").size(280.0, 100.0).scroll(ScrollSpec::default());
        if s.show {
            let mut t = text(BODY)
                .key("doc")
                .font(TextStyle::new(14.0, 400.0).lh(24.0))
                .w(240.0)
                .selectable(true)
                .on_hover_offset(|s: &mut State, off, _| s.events.push(off));
            if s.exiting {
                t = t.transition(Transition::opacity());
            }
            sc = sc.child(t);
        }
        sc.child(el().size(240.0, 400.0))
    }

    let mut rt = Runtime::new(
        State { show: true, exiting: false, events: Vec::new() },
        view,
        (280.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    let b0 = glyph_box(&rt, "doc", 0, 1);
    let b6 = glyph_box(&rt, "doc", 6, 7);
    let (x0, y0) = mid(b0);
    let (x6, y6) = mid(b6);

    // 1. Touch tap and touch drag never fire on_hover_offset.
    rt.touch(1, TouchPhase::Started, x0, y0, 0.1);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, x6, y6, 0.12);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Ended, x6, y6, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "touch must never fire on_hover_offset: {:?}", rt.state.events);

    // 2. Mouse enter -> press+drag suppresses updates and emits None -> release restores hover.
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [Some(0)]);

    rt.state.events.clear();
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x6, y6);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [None], "drag must clear active hover and suppress mid-drag offsets");

    rt.state.events.clear();
    rt.pointer_up(x6, y6);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [Some(6)], "releasing over byte 6 restores hover offset");

    // 3. Scroll under stationary pointer updates or clears offset.
    rt.state.events.clear();
    rt.wheel(x6, y6, -120.0);
    settle(&mut rt);
    assert_eq!(rt.state.events.last(), Some(&None), "wheel scrolling text off pointer must emit None");

    rt.state.events.clear();
    rt.update(|_, tx| tx.scroll_to_instant("sc", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    if let Some(due) = rt.wake_deadline() {
        rt.frame((due - rt.clock).max(0.0) + 1e-4);
    }
    settle(&mut rt);
    assert_eq!(rt.state.events.last(), Some(&Some(6)), "scrolling back under pointer restores byte 6");

    // 4. Pointer leave emits None.
    rt.state.events.clear();
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [None], "pointer_leave must emit None");

    // 5. Instant unmount while hovered emits None via hover_pruned.
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.state.events.clear();
    rt.update(|s, _| s.show = false);
    settle(&mut rt);
    assert_eq!(rt.state.events, [None], "instant unmount must emit None");

    // 6. Exiting transition unmount emits None once (never twice on prune).
    rt.update(|s, _| {
        s.show = true;
        s.exiting = true;
    });
    settle(&mut rt);
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.state.events.clear();
    rt.update(|s, _| s.show = false);
    settle(&mut rt);
    assert_eq!(rt.state.events, [None], "exiting unmount must emit None exactly once");
}