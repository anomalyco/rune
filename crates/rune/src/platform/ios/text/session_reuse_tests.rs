//! Regression tests for iOS text-session `Vec<FieldLine>` reuse across unchanged frames
//! (`anomalyco/rune#9849`).

use std::rc::Rc;
use std::time::Duration;

use crate::edit::TextEdit;
use crate::el::TextGeometryLine;
use crate::runtime::selection::field_lines::FieldLinesStamp;
use crate::text::{Affinity, TextFlow, TextLayout};
use crate::{Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, text_input};

use super::session::{
    SessionEffect, SessionManager, SyncOutput, sample_runtime, sample_runtime_for,
};

struct State {
    note: TextEdit,
    other: TextEdit,
    width: f32,
    top_pad: f32,
    secure_el: bool,
    single: bool,
    custom_geom: bool,
}

impl State {
    fn new(text: &str) -> Self {
        Self {
            note: TextEdit::new(text),
            other: TextEdit::new("Other field line one\nOther field line two"),
            width: 260.0,
            top_pad: 0.0,
            secure_el: false,
            single: false,
            custom_geom: false,
        }
    }
}

fn view(s: &State, _cx: &mut Cx<State>) -> El {
    let style = TextStyle::new(16.0, 400.0).lh(22.0);
    let mut field = text_input(&s.note, style)
        .key("note")
        .label("Note")
        .w(s.width)
        .h(120.0)
        .on_edit(|s: &mut State| &mut s.note);
    if s.secure_el {
        field = field.secure();
    }
    if s.single {
        field = field.single_line();
    }
    if s.custom_geom {
        field = field.text_geometry(vec![
            TextGeometryLine {
                range: 0..6,
                rect: [0.0, 0.0, 60.0, 20.0],
                carets: vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0],
            },
            TextGeometryLine {
                range: 6..12,
                rect: [0.0, 22.0, 60.0, 20.0],
                carets: vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0],
            },
        ]);
    }
    col()
        .size(400.0, 300.0)
        .padding(s.top_pad)
        .child(field)
        .child(
            text_input(&s.other, style)
                .key("other")
                .label("Other")
                .w(260.0)
                .h(80.0)
                .on_edit(|s: &mut State| &mut s.other),
        )
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..16 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn sync_reusing<S: 'static>(rt: &mut Runtime<S>, mgr: &mut SessionManager) -> (bool, SyncOutput) {
    let snap = sample_runtime_for(rt.core_mut(), mgr.active());
    let reused = snap.reused_lines();
    let out = mgr.sync(snap);
    (reused, out)
}

fn assert_lines_match_fresh<S: 'static>(rt: &mut Runtime<S>, mgr: &SessionManager, label: &str) {
    let fresh = rt.core_mut().focused_field_lines().unwrap_or_default();
    let active = mgr.active().expect("active session");
    assert_eq!(active.all_lines().as_ref(), fresh.as_slice(), "{label}: session lines diverged from fresh focused_field_lines");
}

#[test]
fn selection_and_unchanged_resample_reuse_lines_in_place_with_exact_effects() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<FieldLinesStamp>();

    let mut rt = Runtime::new(
        State::new("Hello world line one\nSecond line wrapping nicely\nThird line\n"),
        view,
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.note.set_caret(0);
        tx.focus("note", false);
    });
    settle(&mut rt);

    let mut mgr = SessionManager::default();
    let (reused0, open) = sync_reusing(&mut rt, &mut mgr);
    assert!(!reused0);
    assert_eq!(open.effects.len(), 1);
    assert!(matches!(open.effects[0], SessionEffect::OpenResponder { .. }));
    let id = mgr.active().expect("active").id;
    assert_lines_match_fresh(&mut rt, &mgr, "initial");
    let ptr_before = mgr.active().expect("active").lines.as_ptr();
    assert!(!mgr.active().expect("active").lines.is_empty());

    // Selection change within the same unchanged layout reuses lines in place and emits 1 effect.
    rt.update(|s, _| s.note.set_selection(0, 5));
    settle(&mut rt);
    let (reused_sel, sel_out) = sync_reusing(&mut rt, &mut mgr);
    assert!(reused_sel, "selection-only change must reuse cached FieldLine buffer");
    assert_eq!(sel_out.effects, vec![SessionEffect::NotifyDocumentChanged { id }]);
    assert_eq!(mgr.active().expect("active").lines.as_ptr(), ptr_before);
    assert_lines_match_fresh(&mut rt, &mgr, "after selection");

    // Unchanged resample reuses lines in place and emits 0 effects.
    let (reused_same, same_out) = sync_reusing(&mut rt, &mut mgr);
    assert!(reused_same, "unchanged resample must reuse cached FieldLine buffer");
    assert!(same_out.effects.is_empty());
    assert_eq!(mgr.active().expect("active").lines.as_ptr(), ptr_before);
    assert_lines_match_fresh(&mut rt, &mgr, "unchanged resample");

    // Cross-session / retired snapshot safety: a reused snapshot sampled against `mgr` must never
    // attach a reuse stamp onto an empty buffer in a different or reset manager.
    let reused_snap = sample_runtime_for(rt.core_mut(), mgr.active());
    assert!(reused_snap.reused_lines());
    let mut other_mgr = SessionManager::default();
    let _ = other_mgr.sync(reused_snap.clone());
    assert!(other_mgr.active().expect("opened").has_no_lines());
    let (reused_after_mismatch, _) = sync_reusing(&mut rt, &mut other_mgr);
    assert!(!reused_after_mismatch, "mismatched session must rebuild instead of reusing empty lines");
    assert_lines_match_fresh(&mut rt, &other_mgr, "recovered mismatched manager");

    // Plain `sample_runtime` (without previous session) continues to populate full lines.
    let full_snap = sample_runtime(rt.core_mut());
    assert!(!full_snap.reused_lines());
    assert_eq!(full_snap.lines, mgr.active().expect("active").lines);
}

#[test]
fn edits_geometry_changes_focus_and_composition_invalidate_reuse() {
    let mut rt = Runtime::new(
        State::new("Hello world\nSecond line wrapping onto another visual row\nThird line\n"),
        view,
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", false));
    settle(&mut rt);

    let mut mgr = SessionManager::default();
    let _ = sync_reusing(&mut rt, &mut mgr);
    assert!(sync_reusing(&mut rt, &mut mgr).0, "primed");

    // 1. Insert, delete, undo, redo.
    rt.update(|s, _| {
        s.note.set_caret(5);
        s.note.insert("!");
    });
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "insert must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "insert");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after insert");

    let id = mgr.active().expect("active").id;
    let del = mgr.mutate(id, |d| d.delete_backward()).expect("delete outcome");
    for e in del.edits {
        rt.core_mut().queue_keyboard_edit(del.target.clone(), e);
    }
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "delete must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "delete");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after delete");

    rt.update(|s, _| s.note.undo());
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "undo must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "undo");

    rt.update(|s, _| s.note.redo());
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "redo must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "redo");

    // 2. Out-of-band same-length mutation on live node text (no frame, unchanged rev/layout id).
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed before oob");
    let idx = rt.core_mut().focused_index().expect("focused");
    rt.core_mut().tree.node_mut(idx)
        .input_mut()
        .expect("input")
        .edit
        .text
        .replace_range(0..1, "Z");
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "out-of-band byte mutation must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "oob");
    rt.core_mut().tree.node_mut(idx)
        .input_mut()
        .expect("input")
        .edit
        .text
        .replace_range(0..1, "H");
    settle(&mut rt);
    let _ = sync_reusing(&mut rt, &mut mgr);
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after restore");

    // 3. IME composition / preedit is never reused while active, and resumes once ended.
    let id = mgr.active().expect("active").id;
    let comp = mgr.mutate(id, |d| d.set_marked_text("abc", (3, 0))).expect("preedit");
    for e in comp.edits {
        rt.core_mut().queue_keyboard_edit(comp.target.clone(), e);
    }
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "preedit start must rebuild");
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "active preedit must not stamp for reuse");
    assert_lines_match_fresh(&mut rt, &mgr, "preedit");
    let unmark = mgr.mutate(id, |d| d.unmark_text()).expect("unmark");
    for e in unmark.edits {
        rt.core_mut().queue_keyboard_edit(unmark.target.clone(), e);
    }
    settle(&mut rt);
    let _ = sync_reusing(&mut rt, &mut mgr);
    assert!(sync_reusing(&mut rt, &mut mgr).0, "reuse resumes after composition ends");

    // 4. Display scale, zoom, width/wrap, and origin/padding changes all force rebuild.
    rt.set_viewport((400.0, 300.0), 3.0);
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "scale change must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "scale");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after scale");

    rt.core_mut().host.zoom.k = 1.5;
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "zoom change must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "zoom");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after zoom");

    rt.update(|s, _| s.width = 110.0);
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "width/wrap change must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "width");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after width");

    rt.update(|s, _| s.top_pad = 18.0);
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "origin change must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "origin");

    // 5. Focus switch, blur/refocus, and no lingering `Rc<ParagraphLayout>` retention.
    let idx = rt.core_mut().focused_index().expect("focused");
    let weak_old = match rt.core_mut().tree.node(idx).text_layout() {
        Some(TextLayout::Paragraphs(pl)) => Rc::downgrade(pl),
        _ => panic!("expected ParagraphLayout"),
    };
    rt.update(|_, tx| tx.focus("other", false));
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "focus switch must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "other field");

    rt.update(|s, tx| {
        s.note = TextEdit::new("x");
        tx.blur();
    });
    settle(&mut rt);
    let (reused_blur, _) = sync_reusing(&mut rt, &mut mgr);
    assert!(!reused_blur);
    assert!(mgr.active().is_none());
    rt.core_mut().text.end_commit();
    let _ = rt.core_mut().text.rest();
    assert!(weak_old.upgrade().is_none(), "SessionManager must not keep old ParagraphLayout alive");
    let _ = mgr.close_all();

    // Refocusing builds fresh lines.
    rt.update(|s, tx| {
        s.note = TextEdit::new("Line A\nLine B\n");
        tx.focus("note", false);
    });
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "refocus must rebuild");
    assert_lines_match_fresh(&mut rt, &mgr, "refocus");
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after refocus");

    // 6. Secure transition clears lines and disables reuse.
    rt.update(|s, _| s.note.set_secure(true));
    settle(&mut rt);
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "secure transition must not reuse");
    assert!(mgr.active().expect("secure session").has_no_lines());
    assert!(!sync_reusing(&mut rt, &mut mgr).0, "secure field must never stamp for reuse");
}

#[test]
fn unsupported_field_kinds_never_stamp_for_reuse() {
    for (label, configure) in [
        ("secure_el", Box::new(|s: &mut State| s.secure_el = true) as Box<dyn Fn(&mut State)>),
        ("single_line", Box::new(|s: &mut State| { s.single = true; s.note = TextEdit::new("Single line only"); })),
        (
            "pill",
            Box::new(|s: &mut State| {
                // Editable fields take `Mark::Pill` from `TextEdit` (`El::pill` is a no-op on inputs).
                s.note.replace_with_pill(0..5, "pill:1", "Hello");
            }),
        ),
        ("replacement", Box::new(|s: &mut State| s.note.set_replacements([(0..5, "REPL")]))),
        ("custom_geom", Box::new(|s: &mut State| s.custom_geom = true)),
    ] {
        let mut st = State::new("Hello\nworld\n");
        configure(&mut st);
        let mut rt = Runtime::new(st, view, (400.0, 300.0), Env::new(true, 2.0));
        rt.set_system_caret_blink(None);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("note", false));
        settle(&mut rt);
        if label == "pill" {
            let core = rt.core();
            let idx = core.focused_index().expect("focused");
            let spec = core.tree.node(idx).text_spec().expect("text_spec");
            assert!(!spec.cold.pills.is_empty(), "pill case must attach a real input pill");
        }
        let mut mgr = SessionManager::default();
        assert!(!sync_reusing(&mut rt, &mut mgr).0, "{label}: initial");
        assert!(!sync_reusing(&mut rt, &mut mgr).0, "{label}: must never stamp for reuse");
        if label != "secure_el" {
            assert_lines_match_fresh(&mut rt, &mgr, label);
        } else {
            assert!(mgr.active().expect("secure").has_no_lines());
        }
    }
}

#[test]
fn scroll_and_deferred_waiting_multiline_field_reuse_and_invalidate() {
    struct ScrollState {
        doc: TextEdit,
    }
    fn scroll_view(s: &ScrollState, _cx: &mut Cx<ScrollState>) -> El {
        col().size(1100.0, 470.0).child(
            col()
                .key("scroller")
                .size(1100.0, 80.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text_input(&s.doc, TextStyle::new(14.0, 400.0).lh(20.0))
                        .key("doc")
                        .w(1080.0)
                        .on_edit(|s: &mut ScrollState| &mut s.doc),
                ),
        )
    }

    // Exceed `AUTO_VIEWPORT_FILL_MIN_BYTES` (64 KiB) so the clipped scroll input stays
    // viewport-bounded and leaves offscreen rows in deferred waiting runs after `settle`.
    let mut text = String::new();
    for i in 0..1_200usize {
        text.push_str(&format!(
            "{i:06} lantern orchard morning bright green park maple tree da!\n"
        ));
    }
    assert!(text.len() > 64 * 1024);
    let row600_pos = text.find("000600 ").expect("row 600");
    let mut rt = Runtime::new(
        ScrollState { doc: TextEdit::new(text) },
        scroll_view,
        (1100.0, 470.0),
        Env::new(true, 1.333),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.doc.set_caret(0);
        tx.focus("doc", false);
    });
    settle(&mut rt);

    {
        let core = rt.core_mut();
        let idx = core.focused_index().expect("focused");
        let Some(TextLayout::Paragraphs(pl)) = core.tree.node(idx).text_layout() else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl.waiting(), "clipped >64 KiB input must retain deferred waiting rows");
        assert!(!TextFlow::Paragraphs(pl).piece_at(row600_pos).shaped, "row 600 must start deferred");
    }

    let mut mgr = SessionManager::default();
    let _ = sync_reusing(&mut rt, &mut mgr);
    assert_lines_match_fresh(&mut rt, &mgr, "deferred initial");

    // Selection within row 0 reuses all 1,201 lines in place, preserving geometry queries.
    let ptr0 = mgr.active().expect("active").lines_ptr();
    rt.update(|s, _| s.doc.set_selection(2, 6));
    settle(&mut rt);
    let (reused, out) = sync_reusing(&mut rt, &mut mgr);
    assert!(reused, "selection on unchanged deferred layout must reuse lines");
    assert_eq!(out.effects.len(), 1);
    assert_eq!(mgr.active().expect("active").lines_ptr(), ptr0);
    assert_lines_match_fresh(&mut rt, &mgr, "deferred selection");
    let active = mgr.active().expect("active");
    let c2 = active.caret_rect_for_position(2);
    let sel = active.selection_rects_for_range(2, 6);
    assert!(!sel.is_empty());
    let _ = active.closest_position_to_point((c2[0] + 1.0, c2[1] + c2[3] * 0.5), None);

    // Unchanged resample emits 0 effects and keeps the exact same buffer/snapshot.
    let (reused2, out2) = sync_reusing(&mut rt, &mut mgr);
    assert!(reused2 && out2.effects.is_empty());
    assert_eq!(mgr.active().expect("active").lines_ptr(), ptr0);

    // Scrolling the ancestor viewport unconditionally shifts `origin` and forces a rebuild.
    let y_before = mgr.active().expect("active").all_lines()[0].rect[1];
    rt.update(|_, tx| tx.scroll_to("scroller", 0.0, 200.0));
    settle(&mut rt);
    let (reused_scroll, _) = sync_reusing(&mut rt, &mut mgr);
    let y_after = mgr.active().expect("active").all_lines()[0].rect[1];
    assert_ne!(y_after.to_bits(), y_before.to_bits(), "scroll must change line 0 origin");
    assert!(!reused_scroll, "scroll changing origin must rebuild lines");
    assert_lines_match_fresh(&mut rt, &mgr, "after scroll");

    // Filling a deferred row (with identical scroll origin) unconditionally bumps `ParagraphLayout::id`
    // and invalidates reuse.
    assert!(sync_reusing(&mut rt, &mut mgr).0, "re-primed after scroll");
    let y_fill_before = mgr.active().expect("active").all_lines()[0].rect[1];
    let (id_before, id_after) = {
        let core = rt.core_mut();
        let idx = core.focused_index().expect("focused");
        let Some(TextLayout::Paragraphs(mut pl)) = core.tree.node_mut(idx).take_text_layout() else {
            panic!("expected ParagraphLayout");
        };
        assert!(!TextFlow::Paragraphs(&pl).piece_at(row600_pos).shaped, "row 600 must remain deferred");
        let id_before = pl.id();
        let bb = TextFlow::Paragraphs(&pl).caret(row600_pos, Affinity::Downstream, 0.0);
        let filled = core.text.fill_paragraphs_in_place(
            &mut pl,
            Duration::MAX,
            (bb.y0, bb.y1.max(bb.y0 + 1.0)),
            0.0,
        );
        assert!(filled.is_some(), "fill_paragraphs_in_place must shape deferred row 600");
        assert!(TextFlow::Paragraphs(&pl).piece_at(row600_pos).shaped, "row 600 must now be shaped");
        let id_after = pl.id();
        core.tree.node_mut(idx).set_text_layout(Some(TextLayout::Paragraphs(pl)));
        (id_before, id_after)
    };
    assert_ne!(id_after, id_before, "filling a deferred row must bump ParagraphLayout::id");
    let (reused_fill, _) = sync_reusing(&mut rt, &mut mgr);
    assert!(!reused_fill, "deferred fill must invalidate reuse even at identical scroll origin");
    assert_eq!(mgr.active().expect("active").all_lines()[0].rect[1].to_bits(), y_fill_before.to_bits());
    assert_lines_match_fresh(&mut rt, &mgr, "after deferred fill");
}
#[test]
fn selection_change_records_pre_reconcile_doc_for_will_change_and_keeps_oldest() {
    let mut rt = Runtime::new(
        State::new("alpha bravo charlie"),
        view,
        (320.0, 200.0),
        Env::default(),
    );
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.note.set_caret(3);
        tx.focus("note", false);
    });
    settle(&mut rt);

    let mut mgr = SessionManager::default();
    let (_, open) = sync_reusing(&mut rt, &mut mgr);
    assert!(matches!(open.effects.first(), Some(SessionEffect::OpenResponder { .. })));
    let id = mgr.active().expect("active").id;
    assert!(mgr.active().expect("active").take_prev_doc().is_none());

    // Unchanged sync does not record a stale pre-reconcile snapshot.
    let (_, same) = sync_reusing(&mut rt, &mut mgr);
    assert!(same.effects.is_empty());
    assert!(mgr.active().expect("active").take_prev_doc().is_none());

    // Double-tap-like selection change from caret 3 to "bravo" (6..11).
    rt.update(|s, _| s.note.set_selection(6, 11));
    settle(&mut rt);
    let (_, sel1) = sync_reusing(&mut rt, &mut mgr);
    assert_eq!(sel1.effects, vec![SessionEffect::NotifyDocumentChanged { id }]);
    assert_eq!(mgr.active().expect("active").doc.selected_range_utf16(), (6, 11));

    // A second change before UIKit is notified keeps the oldest snapshot (caret 3).
    rt.update(|s, _| s.note.set_selection(12, 19));
    settle(&mut rt);
    let (_, sel2) = sync_reusing(&mut rt, &mut mgr);
    assert_eq!(sel2.effects, vec![SessionEffect::NotifyDocumentChanged { id }]);
    let prev = mgr.active().expect("active").take_prev_doc().expect("prev_doc");
    assert_eq!(prev.selected_range_utf16(), (3, 3));
    assert_eq!(mgr.active().expect("active").doc.selected_range_utf16(), (12, 19));
    // Draining clears the snapshot.
    assert!(mgr.active().expect("active").take_prev_doc().is_none());
}
