use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el};

use super::{
    GutterEvent, GutterMarker, GutterPhase, LineNumberGutter, MARKER_LANE_WIDTH, MarkerEvent, MarkerTone,
    gutter_width_for_lines,
};
use crate::Kit;
use crate::code_editor::{CodeEditor, CodeView, FOLD_LANE_WIDTH, FoldRange};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).unwrap_or_else(|| panic!("missing element {key:?}")).rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(cx, cy);
    settle(rt);
}

#[test]
fn gutter_marker_lanes_priority_ties_folds_and_set_clear() {
    struct S {
        edit: TextEdit,
        markers: Vec<GutterMarker>,
        lanes: usize,
        folds: Vec<FoldRange>,
        pressed: Vec<MarkerEvent>,
        gutter_downs: usize,
        interactive: bool,
        rtl: bool,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.edit)
            .key("ed")
            .on_edit(|s: &mut S| &mut s.edit)
            .folds(&s.folds)
            .markers(s.markers.clone())
            .gutter_marker_lanes(s.lanes)
            .on_gutter_press(|s: &mut S, ev: GutterEvent, _| {
                if ev.phase == GutterPhase::Down {
                    s.gutter_downs += 1;
                }
                true
            });
        if s.interactive {
            ed = ed.on_marker_press(|s: &mut S, ev, _| s.pressed.push(ev));
        }
        let mut root = col().size(420.0, 260.0).child(ed.build(&k));
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        root
    }

    let k = Kit::neutral(true);
    let glyph = k.glyph.triangle_right;
    let src = "line 0\nline 1\nline 2\nline 3\nline 4";
    let base_w = gutter_width_for_lines(5, k.ty.mono);

    let mut rt = Runtime::new(
        S {
            edit: TextEdit::new(src),
            markers: Vec::new(),
            lanes: 0,
            folds: Vec::new(),
            pressed: Vec::new(),
            gutter_downs: 0,
            interactive: true,
            rtl: false,
        },
        view,
        (420.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(
        (find_el(&rt, "gutter").unwrap().rect[2] - base_w).abs() < 0.01,
        "empty markers must leave gutter width unchanged"
    );

    // Explicit lane reservation keeps chunked gutter width stable even with zero markers.
    rt.update(|s, _| s.lanes = 2);
    settle(&mut rt);
    assert!((find_el(&rt, "gutter").unwrap().rect[2] - (base_w + 2.0 * MARKER_LANE_WIDTH)).abs() < 0.01);

    // Priority, first-wins tie, second lane, custom color, disabled marker, and folded line.
    rt.update(|s, _| {
        s.lanes = 0;
        s.folds = vec![FoldRange::collapsed(1, 3)];
        s.markers = vec![
            GutterMarker::new("low", 0, glyph).priority(1),
            GutterMarker::new("tie-first", 0, glyph)
                .priority(10)
                .tone(MarkerTone::Warning)
                .label("Warn line 1")
                .help("Check argument"),
            GutterMarker::new("tie-second", 0, glyph).priority(10),
            GutterMarker::new("run-0", 0, glyph).lane(1).tone(MarkerTone::Success).color(Color {
                r: 0.1,
                g: 0.8,
                b: 0.3,
                a: 1.0,
            }),
            GutterMarker::new("header-1", 1, glyph).tone(MarkerTone::Info),
            GutterMarker::new("hidden-2", 2, glyph).tone(MarkerTone::Danger),
            GutterMarker::new("disabled-4", 4, glyph).disabled(true),
        ];
    });
    settle(&mut rt);
    let expected_w = base_w + 2.0 * MARKER_LANE_WIDTH + FOLD_LANE_WIDTH;
    assert!(
        (find_el(&rt, "gutter").unwrap().rect[2] - expected_w).abs() < 0.01,
        "gutter width must include marker lanes and fold lane"
    );

    // Hidden line 2 marker is omitted; header line 1 and line 0 lanes 0..=1 exist.
    assert!(find_el(&rt, "gutter-marker-p2:ed:l1:0:2").is_none());
    let m0 = find_el(&rt, "gutter-marker-p2:ed:l1:0:0").expect("lane 0 line 0");
    let m1 = find_el(&rt, "gutter-marker-p2:ed:l1:1:0").expect("lane 1 line 0");
    assert_eq!(m0.role, "button");
    assert!(m0.focusable);
    assert_eq!(m0.label.as_deref(), Some("Warn line 1"));
    assert!(m0.rect[0] < m1.rect[0], "lane 0 must sit left of lane 1");
    assert!((m0.rect[2] - MARKER_LANE_WIDTH).abs() < 0.01);

    // Fallback accessible label uses 1-based line number (line 1 -> "Marker at line 2").
    let mh = find_el(&rt, "gutter-marker-p2:ed:l1:0:1").expect("fold header marker");
    assert_eq!(mh.label.as_deref(), Some("Marker at line 2"));

    // Clicking marker fires on_marker_press with highest-priority first-tied winner and anchor_key,
    // without falling through to on_gutter_press.
    click_key(&mut rt, "gutter-marker-p2:ed:l1:0:0");
    assert_eq!(rt.state.gutter_downs, 0);
    assert_eq!(
        rt.state.pressed,
        vec![MarkerEvent { id: "tie-first".into(), line: 0, anchor_key: "gutter-marker-p2:ed:l1:0:0".into() }]
    );

    // Disabled marker is not focusable and does not fire press or fall through to gutter.
    let md = find_el(&rt, "gutter-marker-p2:ed:l1:0:4").expect("disabled marker");
    assert!(md.disabled && !md.focusable);
    click_key(&mut rt, "gutter-marker-p2:ed:l1:0:4");
    assert_eq!(rt.state.pressed.len(), 1);
    assert_eq!(rt.state.gutter_downs, 0);

    // Keyboard Enter activates focused marker.
    rt.update(|_, tx| tx.focus("gutter-marker-p2:ed:l1:1:0", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.pressed.len(), 2);
    assert_eq!(rt.state.pressed[1].id, "run-0");

    // RTL parent keeps gutter LTR-isolated (lane 0 still left of lane 1).
    rt.update(|s, _| s.rtl = true);
    settle(&mut rt);
    let m0_rtl = find_el(&rt, "gutter-marker-p2:ed:l1:0:0").unwrap();
    let m1_rtl = find_el(&rt, "gutter-marker-p2:ed:l1:1:0").unwrap();
    assert!(m0_rtl.rect[0] < m1_rtl.rect[0]);

    // Without on_marker_press, markers become non-focusable labeled images and still block
    // primary presses from falling through to the gutter without advertising Action::Click.
    rt.update(|s, _| s.interactive = false);
    settle(&mut rt);
    let m0_static = find_el(&rt, "gutter-marker-p2:ed:l1:0:0").unwrap();
    assert_eq!(m0_static.role, "image");
    assert!(!m0_static.focusable);
    assert!(!rt.accessibility_action("gutter-marker-p2:ed:l1:0:0", rune::a11y::Action::Click, None));
    click_key(&mut rt, "gutter-marker-p2:ed:l1:0:0");
    click_key(&mut rt, "gutter-marker-p2:ed:l1:0:4");
    assert_eq!(rt.state.gutter_downs, 0);
    assert_eq!(rt.state.pressed.len(), 2);

    // Clearing markers and folds removes marker elements and restores base width.
    rt.update(|s, _| {
        s.markers.clear();
        s.folds.clear();
    });
    settle(&mut rt);
    assert!(find_el(&rt, "gutter-marker-p2:ed:l1:0:0").is_none());
    assert!((find_el(&rt, "gutter").unwrap().rect[2] - base_w).abs() < 0.01);
}

#[test]
fn code_view_and_line_number_gutter_align_wrapped_and_chunked_markers() {
    const LONG: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu\nsecond";
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    struct V {
        events: Vec<MarkerEvent>,
    }

    let mut rt = Runtime::new(
        V { events: Vec::new() },
        |_, _| {
            let k = Kit::neutral(true);
            let g = k.glyph.triangle_right;
            col()
                .size(220.0, 260.0)
                .child(
                    CodeView::new(LONG)
                        .key("cv")
                        .wrap(true)
                        .width(Some(200.0))
                        .markers([GutterMarker::new("wrap-0", 0, g)])
                        .on_marker_press(|s: &mut V, ev, _| s.events.push(ev))
                        .build(&k),
                )
                .child(
                    el().key("standalone").child(
                        LineNumberGutter::new("a\nb")
                            .first_line(101)
                            .markers([GutterMarker::new("chunk-1", 1, g)])
                            .build(&k),
                    ),
                )
        },
        (220.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Wrapped marker aligns to first visual row height (not the full multi-row wrapped height).
    let wm = find_el(&rt, "gutter-marker-p2:cv:l1:0:0").expect("wrapped CodeView marker");
    assert!((wm.rect[3] - line_px).abs() < 1.0, "marker height {} must match single visual row {line_px}", wm.rect[3]);

    click_key(&mut rt, "gutter-marker-p2:cv:l1:0:0");
    assert_eq!(rt.state.events.len(), 1);
    assert_eq!(rt.state.events[0].id, "wrap-0");

    // Standalone LineNumberGutter respects first_line in both anchor key and fallback label (101 + 1 = 102).
    let sm = find_el(&rt, "gutter-marker-l101:0:1").expect("standalone gutter marker");
    assert_eq!(sm.label.as_deref(), Some("Marker at line 102"));
    assert_eq!(sm.role, "image");
}

#[test]
fn standalone_gutters_produce_distinct_anchor_keys_and_static_markers_block_selection() {
    use super::markers::marker_anchor_key;
    struct S {
        edit: TextEdit,
        events: Vec<MarkerEvent>,
        gutter_downs: usize,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let g = k.glyph.triangle_right;
        col()
            .size(320.0, 480.0)
            .child(
                LineNumberGutter::new("a\nb")
                    .first_line(1)
                    .markers([GutterMarker::new("c1", 0, g)])
                    .on_marker_press(|s: &mut S, ev, _| s.events.push(ev))
                    .build(&k),
            )
            .child(
                LineNumberGutter::new("a\nb")
                    .first_line(101)
                    .markers([GutterMarker::new("c2", 0, g)])
                    .on_marker_press(|s: &mut S, ev, _| s.events.push(ev))
                    .build(&k),
            )
            .child(
                LineNumberGutter::new("a\nb")
                    .key("left")
                    .markers([GutterMarker::new("l", 0, g)])
                    .on_marker_press(|s: &mut S, ev, _| s.events.push(ev))
                    .build(&k),
            )
            .child(
                LineNumberGutter::new("a\nb")
                    .key("right")
                    .markers([GutterMarker::new("r", 0, g)])
                    .on_marker_press(|s: &mut S, ev, _| s.events.push(ev))
                    .build(&k),
            )
            .child(
                LineNumberGutter::new("a\nb")
                    .key("static")
                    .markers([GutterMarker::new("s", 0, g)])
                    .on_gutter_press(|s: &mut S, ev: GutterEvent, _| {
                        if ev.phase == GutterPhase::Down {
                            s.gutter_downs += 1;
                        }
                        false
                    })
                    .build(&k),
            )
            .child(
                CodeEditor::new(&s.edit)
                    .key("sel")
                    .on_edit(|s: &mut S| &mut s.edit)
                    .markers([GutterMarker::new("info", 0, g)])
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new("alpha\nbeta"), events: Vec::new(), gutter_downs: 0 },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    for (key, id) in [
        ("gutter-marker-l1:0:0", "c1"),
        ("gutter-marker-l101:0:0", "c2"),
        ("gutter-marker-p4:left:l1:0:0", "l"),
        ("gutter-marker-p5:right:l1:0:0", "r"),
    ] {
        click_key(&mut rt, key);
        let ev = rt.state.events.last().expect("marker event");
        assert_eq!((ev.id.as_str(), ev.line, ev.anchor_key.as_str()), (id, 0, key));
    }

    let initial_sel = (rt.state.edit.anchor, rt.state.edit.focus);
    click_key(&mut rt, "gutter-marker-p6:static:l1:0:0");
    click_key(&mut rt, "gutter-marker-p3:sel:l1:0:0");
    assert_eq!(rt.state.gutter_downs, 0);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), initial_sel);

    // Length-prefixed encoding prevents collisions across prefixes and first_line boundaries.
    assert_ne!(marker_anchor_key(Some("left"), 101, 0, 0), marker_anchor_key(Some("left-l101"), 1, 0, 0));
    assert_ne!(marker_anchor_key(Some("left"), 101, 0, 0), marker_anchor_key(Some("left:l101"), 1, 0, 0));
    assert_ne!(marker_anchor_key(None, 101, 0, 0), marker_anchor_key(Some("l101"), 1, 0, 0));
    assert_ne!(marker_anchor_key(None, 101, 0, 0), marker_anchor_key(Some("p0:"), 101, 0, 0));
    assert_eq!(marker_anchor_key(Some(""), 101, 0, 0), marker_anchor_key(None, 101, 0, 0));
}
