use std::cell::Cell;
use std::rc::Rc;

use crate::edit::Affinity as EditAffinity;
use crate::{
    Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, Tx, col, text_input,
};

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn field_rect<S: 'static>(rt: &Runtime<S>, name: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(name))
        .expect("field element")
        .rect
}

struct MotionApp {
    edit: TextEdit,
    expanded: bool,
    top_expanded: f32,
    width: f32,
    zoom: f32,
    read_cx_caret: bool,
    cx_caret: Rc<Cell<Option<[f32; 4]>>>,
    tx_caret: Option<[f32; 4]>,
}

impl MotionApp {
    fn new(text: &str, focus: usize) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        edit.set_caret(focus);
        Self {
            edit, expanded: false, top_expanded: 66.0, width: 240.0, zoom: 1.0,
            read_cx_caret: false, cx_caret: Rc::new(Cell::new(None)), tx_caret: None,
        }
    }
}

fn motion_view(s: &MotionApp, cx: &mut Cx<MotionApp>) -> El {
    if (s.zoom - 1.0).abs() > 1e-6 { cx.zoom(s.zoom); }
    if s.read_cx_caret { s.cx_caret.set(cx.caret("field")); }
    let top = if s.expanded { s.top_expanded } else { 22.0 };
    col().size(s.width, 320.0).pt(top).child(
        text_input(&s.edit, TextStyle::new(15.0, 400.0).lh(22.0))
            .key("field")
            .w_full()
            .on_edit(|s: &mut MotionApp| &mut s.edit)
            .on_input_key(|s: &mut MotionApp, ev, tx| {
                s.tx_caret = tx.input_caret("field");
                if matches!(ev.key, Key::Enter) { s.expanded = !s.expanded; }
                true
            }),
    )
}

#[test]
fn input_caret_tracks_drawn_origin_through_motion_and_reversal() {
    let mut app = MotionApp::new("aa\nbb\ncc\ndd\nee\nff\ngg\nhh", 9);
    app.read_cx_caret = true;
    let cx_caret = app.cx_caret.clone();
    let mut rt = Runtime::new(app, motion_view, (240.0, 320.0), Env::new(true, 2.0));
    rt.set_system_caret_blink(None);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert!(cx_caret.get().is_some(), "Cx::caret populated on initial frame");

    let mut commits_after_input = rt.core().commit.commits;
    let (mut saw_mid_down, mut saw_mid_return) = (false, false);
    for i in 0..=144 {
        let toggle = matches!(i, 1 | 73 | 76 | 79);
        let prev_caret = toggle.then(|| {
            rt.state.tx_caret = None;
            let prev = rt.input_caret("field");
            rt.key(key(Key::Enter));
            prev
        }).flatten();
        rt.frame(1.0 / 120.0);
        if toggle {
            assert_eq!(rt.state.tx_caret, prev_caret, "frame {i}: Tx::input_caret matches prior drawn frame");
            commits_after_input = rt.core().commit.commits;
        } else {
            assert_eq!(rt.core().commit.commits, commits_after_input, "frame {i}: no spurious motion commits");
        }
        let rect = field_rect(&rt, "field");
        if rect[1] > 22.5 && rect[1] < 65.5 {
            if i <= 72 { saw_mid_down = true; } else { saw_mid_return = true; }
        }
        let [x, y, _, h] = rt.input_caret("field").expect("caret rect");
        assert_eq!(rt.state.edit.focus, 9);
        assert_eq!(
            rt.text_offset_at("field", x, y + h * 0.5),
            Some(9),
            "frame {i}: caret disagrees with text_offset_at (rect_y={}, caret_y={y})",
            rect[1]
        );
        assert_eq!(rt.text_offset_at("field", x, rect[1] + 3.5 * 22.0), Some(9));
    }
    assert!(saw_mid_down && saw_mid_return, "field should animate downward and back");
}

#[test]
fn unfocused_single_line_overflow_reports_zero_scroll_matching_hit_test() {
    struct SingleApp { edit: TextEdit }
    fn view(s: &SingleApp, _: &mut Cx<SingleApp>) -> El {
        col().size(200.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .single_line()
                .w(80.0)
                .h(28.0)
                .on_edit(|s: &mut SingleApp| &mut s.edit),
        )
    }

    let focus = 40;
    let mut edit = TextEdit::new("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    edit.focused = true;
    edit.set_caret(focus);
    let mut rt = Runtime::new(SingleApp { edit }, view, (200.0, 80.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let focused = rt.input_caret("field").expect("focused single-line caret");
    let box_r = field_rect(&rt, "field");
    assert!(focused[0] <= box_r[0] + box_r[2] + 2.0, "focused={focused:?} box={box_r:?}");
    assert_eq!(rt.text_offset_at("field", focused[0], focused[1] + focused[3] * 0.5), Some(focus));

    rt.state.edit.focused = false;
    rt.invalidate();
    rt.frame(0.0);

    let unfocused = rt.input_caret("field").expect("unfocused single-line caret");
    assert!(unfocused[0] > focused[0] + 100.0, "focused={focused:?} unfocused={unfocused:?}");
    assert_eq!(
        rt.text_offset_at("field", unfocused[0], unfocused[1] + unfocused[3] * 0.5),
        Some(focus),
        "unfocused caret must match text_offset_at at scroll 0.0"
    );
}

#[test]
fn ime_preedit_cursor_agrees_with_ime_area_during_motion() {
    let mut rt = Runtime::new(
        MotionApp::new("line0\nline1\nline2\nline3\nline4", 6),
        motion_view,
        (240.0, 320.0),
        Env::new(true, 2.0),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("かん".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);

    rt.state.expanded = true;
    rt.invalidate();
    let mut saw_mid = false;
    for i in 0..30 {
        if i == 10 {
            rt.state.expanded = false;
            rt.invalidate();
        }
        rt.frame(1.0 / 120.0);
        let rect = field_rect(&rt, "field");
        if rect[1] > 22.5 && rect[1] < 65.5 { saw_mid = true; }
        let caret = rt.input_caret("field").expect("caret during preedit");
        let area = rt.ime_area().expect("ime_area during preedit");
        assert!((caret[0] - area[0]).abs() <= 1.0, "frame {i}: x caret={caret:?} area={area:?}");
        assert!((caret[1] - area[1]).abs() <= 1.0, "frame {i}: y caret={caret:?} area={area:?}");
        assert!((caret[3] - area[3]).abs() <= 1.0, "frame {i}: h caret={caret:?} area={area:?}");
    }
    assert!(saw_mid, "preedit field should move through intermediate frames");
}

#[test]
fn soft_wrap_affinity_distinguishes_lines_mid_spring() {
    let mut app = MotionApp::new("alpha beta gamma delta epsilon zeta eta theta", 0);
    app.width = 100.0;
    app.top_expanded = 110.0;
    let mut rt = Runtime::new(app, motion_view, (160.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let wrap_byte = rt.text_line("field", 0).and_then(|l| l.next).expect("text must soft-wrap");

    rt.state.expanded = true;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    rt.state.edit.anchor = wrap_byte;
    rt.state.edit.focus = wrap_byte;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let up_box = field_rect(&rt, "field");
    let up = rt.input_caret("field").expect("upstream caret");
    let up_hit = rt.text_offset_at("field", up[0], up[1] + up[3] * 0.5).expect("upstream hit");
    assert!((wrap_byte - 1..=wrap_byte).contains(&up_hit), "wrap={wrap_byte} up_hit={up_hit}");

    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let dn_box = field_rect(&rt, "field");
    let dn = rt.input_caret("field").expect("downstream caret");
    assert_eq!(rt.text_offset_at("field", dn[0], dn[1] + dn[3] * 0.5), Some(wrap_byte));

    assert!(up_box[1] > 22.0 && up_box[1] < 100.0 && dn_box[1] > 22.0 && dn_box[1] < 100.0);
    let (up_rel_y, dn_rel_y) = (up[1] - up_box[1], dn[1] - dn_box[1]);
    assert!(up_rel_y < 10.0, "upstream stays on drawn line 0: {up_rel_y}");
    assert!(dn_rel_y > up_rel_y + 15.0 && dn_rel_y < 40.0, "up={up_rel_y} dn={dn_rel_y}");
    assert!(up[0] > dn[0], "upstream at line 0 end, downstream at line 1 start: up={up:?} dn={dn:?}");
}

#[test]
fn input_caret_falls_back_when_drawn_box_is_absent() {
    let mut rt = Runtime::new(
        MotionApp::new("aa\nbb\ncc\ndd\nee", 9),
        motion_view,
        (240.0, 320.0),
        Env::new(true, 2.0),
    );
    rt.commit(&Tx::default());
    assert!(!rt.core().tree.built);
    let pre = rt.input_caret("field").expect("pre-draw fallback caret");
    assert_eq!(rt.text_offset_at("field", pre[0], pre[1] + pre[3] * 0.5), Some(9));

    rt.frame(0.0);
    let drawn = rt.input_caret("field").expect("drawn caret");
    assert!((drawn[1] - pre[1]).abs() <= 0.5, "pre={pre:?} drawn={drawn:?}");

    rt.rest();
    let after_rest = rt.input_caret("field").expect("caret after rest");
    assert_eq!(rt.text_offset_at("field", after_rest[0], after_rest[1] + after_rest[3] * 0.5), Some(9));

    rt.core_mut().paint.drawn.clear();
    let cleared = rt.input_caret("field").expect("fallback when drawn cache is empty");
    assert!((cleared[1] - drawn[1]).abs() <= 0.5, "cleared={cleared:?} drawn={drawn:?}");
    assert_eq!(rt.text_offset_at("field", cleared[0], cleared[1] + cleared[3] * 0.5), Some(9));

    rt.state.expanded = true;
    rt.invalidate();
    rt.commit(&Tx::default());
    assert!(!rt.core().tree.built);
    let committed = rt.input_caret("field").expect("fallback after commit before build");
    assert!((committed[1] - (drawn[1] + 44.0)).abs() <= 0.5, "drawn={drawn:?} committed={committed:?}");
    assert_eq!(rt.text_offset_at("field", committed[0], committed[1] + committed[3] * 0.5), Some(9));
}

#[test]
fn input_caret_matches_hit_test_across_zoom_and_viewport_updates() {
    for zoom in [0.8_f32, 1.25_f32] {
        let mut app = MotionApp::new("aa\nbb\ncc\ndd\nee\nff", 9);
        app.zoom = zoom;
        let mut rt = Runtime::new(app, motion_view, (360.0, 460.0), Env::new(true, 2.0));
        rt.set_system_caret_blink(None);
        rt.frame(0.0);
        assert!((rt.zoom() - zoom).abs() < 1e-5);

        rt.state.expanded = true;
        rt.invalidate();
        for i in 0..8 {
            rt.frame(1.0 / 120.0);
            let rect = field_rect(&rt, "field");
            let [x, y, _, h] = rt.input_caret("field").expect("zoomed caret");
            assert!((y - rect[1] - 66.0).abs() <= 8.0, "zoom={zoom} frame {i}: y={y} rect={rect:?}");
            assert_eq!(rt.text_offset_at("field", x, y + h * 0.5), Some(9), "zoom={zoom} frame {i}");
        }

        rt.set_viewport((320.0, 420.0), 1.5);
        rt.frame(1.0 / 120.0);
        let [x, y, _, h] = rt.input_caret("field").expect("post-set_viewport caret");
        assert_eq!(rt.text_offset_at("field", x, y + h * 0.5), Some(9), "zoom={zoom} set_viewport");

        rt.state.expanded = false;
        rt.invalidate();
        for i in 0..8 {
            let delta = i as f32 * 4.0;
            rt.step_viewport((360.0 + delta, 460.0 + delta), 2.0);
            rt.frame(1.0 / 120.0);
            let [sx, sy, _, sh] = rt.input_caret("field").expect("post-step_viewport caret");
            assert_eq!(rt.text_offset_at("field", sx, sy + sh * 0.5), Some(9), "zoom={zoom} step {i}");
        }
    }
}
