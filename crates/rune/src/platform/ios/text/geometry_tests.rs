//! Host-runnable tests for `platform::ios::text::geometry` and `TextDoc::field_byte` / `offset_of`:
//! UTF-16 <-> full-field UTF-8 offset conversion (ASCII, CJK, emoji surrogate pairs, windowed
//! paragraphs), caret rects, multi-line selection rects, RTL runs, trailing newlines, hit-testing,
//! and end-to-end integration against real Parley layout via `RuntimeCore::focused_field_lines`.

use crate::edit::{Ime, ImeText, TextEdit};
use crate::platform::ios::field_touch::{
    FieldTouchEffect, FieldTouchEvent, FieldTouchPhase, FieldTouchState, step_field_touch,
};
use crate::runtime::KeyboardEdit;
use crate::runtime::selection::field_lines::FieldLine;
use crate::{Cx, El, Env, Runtime, TextStyle, col, text_input};

use super::doc::{DocKind, TextDoc};
use super::geometry::{
    CARET_WIDTH, SelectionRect, caret_rect_for_position, character_range_at_point,
    closest_field_byte_to_point, closest_position_to_point, first_rect_for_range,
    selection_rects_for_range,
};
use super::session::{
    SessionEffect, SessionManager, sample_runtime, sample_runtime_for, select_caret_field_byte,
};

fn windowed_doc(text: &str, base_start: usize, sel: std::ops::Range<usize>) -> TextDoc {
    let ime = ImeText {
        text: text.to_owned(),
        start: base_start,
        selection: sel,
    };
    TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false)
}

fn synthetic_line(
    range: std::ops::Range<usize>,
    rect: [f32; 4],
    lengths: &[u8],
    widths: &[f32],
    rtl: bool,
) -> FieldLine {
    let mut positions = Vec::with_capacity(widths.len());
    if rtl {
        let mut right = rect[2];
        for &w in widths {
            right -= w;
            positions.push(right.max(0.0));
        }
    } else {
        let mut x = 0.0;
        for &w in widths {
            positions.push(x);
            x += w;
        }
    }
    FieldLine {
        range,
        rect,
        lengths: lengths.to_vec(),
        positions,
        widths: widths.to_vec(),
        rtl,
        continues_line: false,
    }
}

#[test]
fn doc_field_byte_and_offset_of_round_trip_with_surrogate_pairs_cjk_and_base_start() {
    // "a日😀b":
    //   'a'  -> local 0..1, u16 0..1
    //   '日' -> local 1..4, u16 1..2
    //   '😀' -> local 4..8, u16 2..4 (surrogate pair!)
    //   'b'  -> local 8..9, u16 4..5
    let base = 42;
    let doc = windowed_doc("a日😀b", base, 0..0);

    assert_eq!(doc.field_byte(0), Some(base));
    assert_eq!(doc.field_byte(1), Some(base + 1));
    assert_eq!(doc.field_byte(2), Some(base + 4));
    // Interior of surrogate pair (u16 index 3) floors to emoji start and ceils to emoji end.
    assert_eq!(doc.field_byte(3), Some(base + 4));
    assert_eq!(doc.field_byte_ceil(3), Some(base + 8));
    assert_eq!(doc.field_byte(4), Some(base + 8));
    assert_eq!(doc.field_byte(5), Some(base + 9));
    // Out-of-bounds UTF-16 clamps cleanly to document end.
    assert_eq!(doc.field_byte(99), Some(base + 9));

    // Exact inverse within the window:
    assert_eq!(doc.offset_of(base), Some(0));
    assert_eq!(doc.offset_of(base + 1), Some(1));
    assert_eq!(doc.offset_of(base + 4), Some(2));
    assert_eq!(doc.offset_of(base + 8), Some(4));
    assert_eq!(doc.offset_of(base + 9), Some(5));
    // Mid-UTF-8 byte snaps down cleanly to character start.
    assert_eq!(doc.offset_of(base + 6), Some(2));

    // Outside active window: `offset_of` returns None; `offset_of_clamped` clamps.
    assert_eq!(doc.offset_of(base - 1), None);
    assert_eq!(doc.offset_of(base + 10), None);
    assert_eq!(doc.offset_of_clamped(base - 1), Some(0));
    assert_eq!(doc.offset_of_clamped(base + 10), Some(5));

    // SecureField and AppEditor never expose field byte offsets.
    let sec = TextDoc::new(DocKind::SecureField, true, false, None, None, true);
    assert_eq!(sec.field_byte(0), None);
    assert_eq!(sec.offset_of(0), None);
    let app = TextDoc::new(
        DocKind::AppEditor,
        false,
        false,
        None,
        Some(("abc", Some((3, 3)))),
        false,
    );
    assert_eq!(app.field_byte(0), None);
    assert_eq!(app.offset_of(0), None);
}

#[test]
fn caret_first_and_selection_rects_cover_multiline_emoji_and_trailing_newline() {
    // Line 0: "hi😀\n" (bytes 0..7: 'h'=1, 'i'=1, '😀'=4, '\n'=1; u16: 0,1,2..4,4..5)
    // Line 1: "ab"    (bytes 7..9: 'a'=1, 'b'=1; u16: 5,6,7)
    let doc = windowed_doc("hi😀\nab", 0, 0..0);
    let lines = vec![
        synthetic_line(0..7, [10.0, 20.0, 36.0, 20.0], &[1, 1, 4, 1], &[8.0, 6.0, 22.0, 0.0], false),
        synthetic_line(7..9, [10.0, 40.0, 16.0, 20.0], &[1, 1], &[8.0, 8.0], false),
    ];
    let fb = [0.0, 0.0, 2.0, 18.0];

    // Caret at start of 'h', 'i', '😀', after '😀' (before '\n'), start of 'a', end of 'b'.
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 0), [10.0, 20.0, CARET_WIDTH, 20.0]);
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 1), [18.0, 20.0, CARET_WIDTH, 20.0]);
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 2), [24.0, 20.0, CARET_WIDTH, 20.0]);
    // Interior of surrogate pair (u16 3) snaps to '😀' start.
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 3), [24.0, 20.0, CARET_WIDTH, 20.0]);
    // After '😀' (u16 4, byte 6 = '\n'): caret sits at right of '😀' (10 + 36 = 46).
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 4), [46.0, 20.0, CARET_WIDTH, 20.0]);
    // Start of line 1 ('a' at u16 5, byte 7).
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 5), [10.0, 40.0, CARET_WIDTH, 20.0]);
    // End of document (u16 7, byte 9).
    assert_eq!(caret_rect_for_position(&doc, &lines, fb, 7), [26.0, 40.0, CARET_WIDTH, 20.0]);

    // Cross-line selection spanning "i😀\na" (u16 1..6, bytes 1..8):
    let rects = selection_rects_for_range(&doc, &lines, 1, 6);
    assert_eq!(
        rects,
        vec![
            SelectionRect {
                rect: [18.0, 20.0, 28.0, 20.0],
                contains_start: true,
                contains_end: false,
                rtl: false,
                is_vertical: false,
            },
            SelectionRect {
                rect: [10.0, 40.0, 8.0, 20.0],
                contains_start: false,
                contains_end: true,
                rtl: false,
                is_vertical: false,
            },
        ]
    );

    // `first_rect_for_range` returns the first line's selection rect, and falls back to caret for
    // empty ranges.
    assert_eq!(first_rect_for_range(&doc, &lines, fb, 1, 6), [18.0, 20.0, 28.0, 20.0]);
    assert_eq!(first_rect_for_range(&doc, &lines, fb, 5, 5), [10.0, 40.0, CARET_WIDTH, 20.0]);

    // Trailing empty line after '\n' places caret at the new row.
    let doc_nl = windowed_doc("hi\n", 0, 3..3);
    let lines_nl = vec![
        synthetic_line(0..3, [10.0, 20.0, 14.0, 20.0], &[1, 1, 1], &[8.0, 6.0, 0.0], false),
        FieldLine {
            range: 3..3,
            rect: [10.0, 40.0, 0.0, 20.0],
            lengths: Vec::new(),
            positions: Vec::new(),
            widths: Vec::new(),
            rtl: false,
            continues_line: false,
        },
    ];
    assert_eq!(caret_rect_for_position(&doc_nl, &lines_nl, fb, 3), [10.0, 40.0, CARET_WIDTH, 20.0]);
}

#[test]
fn closest_position_and_character_range_hit_test_ltr_rtl_and_clamp_ranges() {
    // "a😀b\nxy"
    // Line 0: 'a' [10..20], '😀' [20..40] (u16 1..3), 'b' [40..50] (u16 3..4), '\n' [50..50]
    // Line 1: 'x' [10..20] (u16 5..6), 'y' [20..30] (u16 6..7)
    let doc = windowed_doc("a😀b\nxy", 0, 0..0);
    let lines = vec![
        synthetic_line(0..7, [10.0, 20.0, 40.0, 20.0], &[1, 4, 1, 1], &[10.0, 20.0, 10.0, 0.0], false),
        synthetic_line(7..9, [10.0, 40.0, 20.0, 20.0], &[1, 1], &[10.0, 10.0], false),
    ];

    // Left half of '😀' (x=24) -> u16 1; right half of '😀' (x=36) -> u16 3 (past surrogate pair!).
    assert_eq!(closest_position_to_point(&doc, &lines, (24.0, 30.0), None), 1);
    assert_eq!(closest_position_to_point(&doc, &lines, (36.0, 30.0), None), 3);
    // Past end of line 0 (x=200, y=30) lands BEFORE '\n' (u16 4), not on line 1.
    assert_eq!(closest_position_to_point(&doc, &lines, (200.0, 30.0), None), 4);
    // Below line 1 clamps to line 1.
    assert_eq!(closest_position_to_point(&doc, &lines, (28.0, 90.0), None), 7);
    // `withinRange` clamps cleanly.
    assert_eq!(closest_position_to_point(&doc, &lines, (28.0, 90.0), Some((1, 4))), 4);

    // `characterRangeAtPoint:` returns full 2-code-unit surrogate pair range for '😀'.
    assert_eq!(character_range_at_point(&doc, &lines, (30.0, 30.0)), Some((1, 3)));
    assert_eq!(character_range_at_point(&doc, &lines, (15.0, 50.0)), Some((5, 6)));
    // Outside all character boxes returns None.
    assert_eq!(character_range_at_point(&doc, &lines, (200.0, 30.0)), None);
    assert_eq!(character_range_at_point(&doc, &lines, (15.0, 5.0)), None);

    // RTL run: logical char 0 ("א", 2 bytes) sits on the RIGHT [30..40], logical char 1 ("ב", 2 bytes) on the LEFT [20..30].
    let rtl_doc = windowed_doc("אב", 0, 0..0);
    let rtl_lines = vec![synthetic_line(0..4, [20.0, 10.0, 20.0, 20.0], &[2, 2], &[10.0, 10.0], true)];
    let fb = [0.0, 0.0, 2.0, 18.0];
    // Caret at logical 0 sits on the right edge (x=40); logical 1 in middle (x=30); logical 2 on left (x=20).
    assert_eq!(caret_rect_for_position(&rtl_doc, &rtl_lines, fb, 0)[0], 40.0);
    assert_eq!(caret_rect_for_position(&rtl_doc, &rtl_lines, fb, 1)[0], 30.0);
    assert_eq!(caret_rect_for_position(&rtl_doc, &rtl_lines, fb, 2)[0], 20.0);
    // Tapping right half of 'א' (x=38) -> logical 0; tapping left half of 'ב' (x=22) -> logical 2.
    assert_eq!(closest_position_to_point(&rtl_doc, &rtl_lines, (38.0, 20.0), None), 0);
    assert_eq!(closest_position_to_point(&rtl_doc, &rtl_lines, (22.0, 20.0), None), 2);
}

#[test]
fn focused_field_lines_and_session_snapshot_answer_geometry_from_real_runtime() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
        secret: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col()
            .size(320.0, 200.0)
            .child(
                text_input(&s.note, TextStyle::new(16.0, 400.0).lh(22.0))
                    .key("note")
                    .label("Note")
                    .w(110.0)
                    .h(100.0)
                    .on_edit(|s: &mut S| &mut s.note),
            )
            .child(
                text_input(&s.secret, TextStyle::new(16.0, 400.0).lh(22.0))
                    .key("secret")
                    .label("Password")
                    .w(280.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.secret),
            )
    }

    let mut secret = TextEdit::new("topsecret");
    secret.set_secure(true);
    let mut rt = Runtime::new(
        S {
            note: TextEdit::new("Hello world wrapping onto line two"),
            secret,
        },
        view,
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);

    let snap = sample_runtime(rt.core_mut());
    assert!(snap.lines.len() >= 2, "expected two visual lines, got {:?}", snap.lines);

    let mut mgr = SessionManager::default();
    let _ = mgr.sync(snap);
    let active = mgr.active().expect("active session");

    let c0 = caret_rect_for_position(&active.doc, &active.lines, active.caret_rect, 0);
    let c5 = caret_rect_for_position(&active.doc, &active.lines, active.caret_rect, 5);
    assert!(c5[0] > c0[0], "caret at index 5 must sit right of index 0: c0={c0:?}, c5={c5:?}");
    assert_eq!(c0[1], c5[1], "same line y");

    // Selection across the full wrapped paragraph spans multiple visual lines with start/end flags.
    let total_u16 = active.doc.utf16_len();
    let rects = selection_rects_for_range(&active.doc, &active.lines, 0, total_u16);
    assert!(rects.len() >= 2, "expected wrapped selection to span >= 2 lines, got {rects:?}");
    assert!(rects.first().unwrap().contains_start && !rects.first().unwrap().contains_end);
    assert!(!rects.last().unwrap().contains_start && rects.last().unwrap().contains_end);
    assert!(rects.last().unwrap().rect[1] > rects.first().unwrap().rect[1]);

    // Hit-testing the center of line 0's first character lands at index 0 or 1.
    let hit = closest_position_to_point(
        &active.doc,
        &active.lines,
        (c0[0] + 1.0, c0[1] + c0[3] * 0.5),
        None,
    );
    assert!(hit <= 1, "expected hit near start, got {hit}");

    // Focusing a secure password field MUST publish zero lines.
    rt.update(|_, tx| tx.focus("secret", false));
    rt.frame(0.0);
    let sec_snap = sample_runtime(rt.core_mut());
    assert!(sec_snap.lines.is_empty(), "secure field must never expose line geometry");
}

#[test]
fn closest_field_byte_and_select_caret_cross_paragraph_window() {
    // "ab\r\n\ncd\nef":
    //   line 0: "ab\r\n" (0..4)
    //   line 1: "\n"     (4..5, empty paragraph)
    //   line 2: "cd\n"   (5..8)
    //   line 3: "ef"     (8..10)
    let full = b"ab\r\n\ncd\nef";
    let lines = vec![
        synthetic_line(0..4, [10.0, 0.0, 20.0, 20.0], &[1, 1, 2], &[10.0, 10.0, 0.0], false),
        synthetic_line(4..5, [10.0, 20.0, 0.0, 20.0], &[1], &[0.0], false),
        synthetic_line(5..8, [10.0, 40.0, 20.0, 20.0], &[1, 1, 1], &[10.0, 10.0, 0.0], false),
        synthetic_line(8..10, [10.0, 60.0, 20.0, 20.0], &[1, 1], &[10.0, 10.0], false),
    ];
    let mut doc = windowed_doc("cd", 5, 2..2);

    // `UITextInput` position query stays clamped to the active paragraph window.
    assert_eq!(closest_position_to_point(&doc, &lines, (18.0, 10.0), None), 0);
    assert_eq!(closest_position_to_point(&doc, &lines, (28.0, 70.0), None), 2);

    // Full-field hit-test reaches earlier and later paragraphs and stops before `\r\n` / `\n`.
    assert_eq!(closest_field_byte_to_point(&doc, &lines, Some(full), (12.0, 10.0)), Some(0));
    assert_eq!(closest_field_byte_to_point(&doc, &lines, Some(full), (200.0, 10.0)), Some(2));
    assert_eq!(closest_field_byte_to_point(&doc, &lines, Some(full), (200.0, 30.0)), Some(4));
    assert_eq!(closest_field_byte_to_point(&doc, &lines, Some(full), (28.0, 70.0)), Some(10));

    // Empty lines, non-finite points, and non-plain docs return `None`.
    assert_eq!(closest_field_byte_to_point(&doc, &[], Some(full), (12.0, 10.0)), None);
    assert_eq!(closest_field_byte_to_point(&doc, &lines, Some(full), (f32::NAN, 10.0)), None);
    let mut sec = TextDoc::new(DocKind::SecureField, false, true, None, None, true);
    let mut app = TextDoc::new(DocKind::AppEditor, false, true, None, None, false);
    assert_eq!(closest_field_byte_to_point(&sec, &lines, Some(full), (12.0, 10.0)), None);
    assert_eq!(closest_field_byte_to_point(&app, &lines, Some(full), (12.0, 10.0)), None);
    assert!(select_caret_field_byte(&mut sec, 1).is_empty());
    assert!(select_caret_field_byte(&mut app, 1).is_empty());

    // In-window moves update `doc` synchronously and deduplicate unchanged positions.
    assert!(select_caret_field_byte(&mut doc, 7).is_empty());
    assert_eq!(
        select_caret_field_byte(&mut doc, 6),
        vec![KeyboardEdit::Ime(Ime::Select(6..6))]
    );
    assert_eq!(doc.selected_range_utf16(), (1, 1));

    // Out-of-window moves emit `Ime::Select` for the full-field byte offset while keeping `doc`'s
    // shadow selection valid until the next post-frame reconcile.
    assert_eq!(
        select_caret_field_byte(&mut doc, 1),
        vec![KeyboardEdit::Ime(Ime::Select(1..1))]
    );
    assert_eq!(doc.selected_range_utf16(), (1, 1));

    // Dragging out of the window mid-composition finishes composition before selecting.
    let _ = doc.set_marked_text("x", (1, 1));
    assert!(doc.is_composing());
    assert_eq!(
        select_caret_field_byte(&mut doc, 1),
        vec![
            KeyboardEdit::FinishComposition,
            KeyboardEdit::Ime(Ime::Select(1..1)),
        ]
    );
    assert!(!doc.is_composing());
}

#[test]
fn caret_drag_moves_across_paragraphs_and_shifts_session_window_in_runtime() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col().size(400.0, 300.0).child(
            text_input(&s.note, TextStyle::new(16.0, 400.0).lh(22.0))
                .key("note")
                .label("Note")
                .w(320.0)
                .h(200.0)
                .on_edit(|s: &mut S| &mut s.note),
        )
    }

    let text = "alpha bravo\n\ncharlie delta\necho";
    let mut note = TextEdit::new(text);
    note.set_selection(text.len(), text.len());
    let mut rt = Runtime::new(S { note }, view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);

    let mut mgr = SessionManager::default();
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let active = mgr.active().expect("active session");
    let sid = active.id;
    assert_eq!(active.doc.text(), "echo");
    assert_eq!(active.doc.base_start(), 27);
    let lines = active.all_lines().into_owned();
    assert_eq!(lines.len(), 4, "expected 4 paragraph lines, got {lines:?}");

    let mut ft = FieldTouchState::default();
    let touch_snap = rt.core().touch_selection_snapshot().expect("caret snapshot");
    let _ = step_field_touch(
        &mut ft,
        FieldTouchEvent::Sync {
            snapshot: Some(touch_snap),
            focus_gen: rt.core().focus_gen(),
            menu_opened: false,
        },
    );
    let caret_x = touch_snap.start.x;
    let caret_y = (touch_snap.start.top + touch_snap.start.bottom) * 0.5;
    let _ = step_field_touch(
        &mut ft,
        FieldTouchEvent::TouchBegan {
            id: 1,
            x: caret_x,
            y: caret_y,
            time_secs: 1.0,
            menu_visible: false,
            allow_caret_tap: true,
        },
    );

    let drag_to = |rt: &mut Runtime<S>,
                   mgr: &mut SessionManager,
                   ft: &mut FieldTouchState,
                   x: f32,
                   y: f32| {
        let effs = step_field_touch(ft, FieldTouchEvent::TouchMoved { id: 1, x, y });
        let target = effs
            .into_iter()
            .find_map(|e| match e {
                FieldTouchEffect::MoveFloatingCursor { target } => Some(target),
                _ => None,
            })
            .expect("caret drag emits MoveFloatingCursor");
        let byte = mgr
            .active_for(sid)
            .and_then(|s| s.closest_field_byte_to_point(target))
            .expect("full-field hit byte");
        let outcome = mgr
            .mutate(sid, |doc| select_caret_field_byte(doc, byte))
            .expect("active session mutation");
        for edit in outcome.edits {
            rt.core_mut().queue_keyboard_edit(outcome.target.clone(), edit);
        }
        rt.frame(0.0);
        let snap = sample_runtime_for(rt.core_mut(), mgr.active());
        let sync_out = mgr.sync(snap);
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: rt.core().touch_selection_snapshot(),
                focus_gen: rt.core().focus_gen(),
                menu_opened: false,
            },
        );
        assert!(
            matches!(ft.phase, FieldTouchPhase::DraggingCaret { touch_id: 1, .. }),
            "cross-paragraph sync must keep DraggingCaret active"
        );
        (byte, sync_out)
    };

    // Drag from line 3 ("echo") up to the first line ("alpha bravo").
    let l0 = &lines[0].rect;
    let (b0, out0) = drag_to(&mut rt, &mut mgr, &mut ft, l0[0] + 1.0, l0[1] + l0[3] * 0.5);
    assert!(b0 <= 1, "expected hit near start of first paragraph, got {b0}");
    assert_eq!(rt.state.note.range(), (b0, b0));
    assert!(out0.effects.contains(&SessionEffect::NotifyDocumentChanged { id: sid }));
    assert_eq!(mgr.active().unwrap().doc.base_start(), 0);
    assert_eq!(mgr.active().unwrap().doc.text(), "alpha bravo");

    // Drag onto the blank second line past its right edge: lands on byte 12, not 13 ("charlie").
    let l1 = &lines[1].rect;
    let (b1, _) = drag_to(&mut rt, &mut mgr, &mut ft, l1[0] + 200.0, l1[1] + l1[3] * 0.5);
    assert_eq!(b1, 12);
    assert_eq!(rt.state.note.range(), (12, 12));
    assert_eq!(mgr.active().unwrap().doc.base_start(), 12);
    assert_eq!(mgr.active().unwrap().doc.text(), "");

    // Drag back down to the end of line 3 ("echo").
    let l3 = &lines[3].rect;
    let (b3, _) = drag_to(&mut rt, &mut mgr, &mut ft, l3[0] + l3[2] + 40.0, l3[1] + l3[3] * 0.5);
    assert_eq!(b3, text.len());
    assert_eq!(rt.state.note.range(), (text.len(), text.len()));
    assert_eq!(mgr.active().unwrap().doc.text(), "echo");
}

#[test]
fn lazy_session_closest_field_byte_crosses_paragraphs() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col().size(400.0, 8000.0).child(
            text_input(&s.note, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("note")
                .label("Note")
                .w(320.0)
                .h(7000.0)
                .on_edit(|s: &mut S| &mut s.note),
        )
    }

    let mut body = String::new();
    for i in 0..300 {
        if i == 1 {
            body.push('\n');
        } else {
            body.push_str(&format!("line {i:03}\n"));
        }
    }
    let mut note = TextEdit::new(&body);
    note.set_selection(body.len(), body.len());
    let mut rt = Runtime::new(S { note }, view, (400.0, 8000.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);

    let mut mgr = SessionManager::default();
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let active = mgr.active().expect("active session");
    assert!(active.is_lazy_lines(), "300-line field should use LazyFieldLines");
    assert_eq!(active.doc.base_start(), body.len());

    let all = active.all_lines();
    let l0 = all[0].rect;
    let l1 = all[1].rect;
    assert_eq!(
        active.closest_field_byte_to_point((l0[0] + 1.0, l0[1] + l0[3] * 0.5)),
        Some(0)
    );
    // Blank line 1 ("line 000\n" is 9 bytes) must stop at byte 9, before its `\n`.
    assert_eq!(
        active.closest_field_byte_to_point((l1[0] + 200.0, l1[1] + l1[3] * 0.5)),
        Some(9)
    );
}