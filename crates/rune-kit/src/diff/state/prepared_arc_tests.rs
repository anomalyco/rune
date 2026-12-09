use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, Env, Runtime, TouchPhase, col};

use super::*;
use crate::Kit;
use crate::diff::{DiffLook, DiffMode, DiffSelectEvent, DiffSelectPhase, DiffView, FileDiff, LineRef, Side, parse};

fn patch_file(path: &str, lines: usize, changed_at: usize) -> (FileDiff, Arc<str>) {
    let old = (1..=lines).map(|i| format!("line {i}\n")).collect::<String>();
    let mut new_lines: Vec<String> = (1..=lines).map(|i| format!("line {i}\n")).collect();
    new_lines[changed_at - 1] = format!("changed {changed_at}\n");
    let new = new_lines.concat();
    let patch = FileDiff::from_texts(path, &old, &new).patch();
    let mut parsed = parse(&patch);
    (parsed.remove(0), Arc::from(new))
}

#[test]
fn prepared_attach_file_text_zero_rebuild_and_shared_arc_ptr() {
    let (fd, full) = patch_file("src/a.rs", 1200, 30);
    let mut prepared = PreparedDiff::new(vec![fd]);
    assert!(prepared.attach_file_text(0, Arc::clone(&full)));
    assert!(!prepared.attach_file_text(5, "out of bounds"));

    let mut state = prepared.into_state();
    assert_eq!(state.rev(), 1, "into_state must perform zero extra rebuilds after PreparedDiff");
    assert_ne!(state.keys_rev(), 0);
    let stored = state.attached_text(0).expect("attached text installed");
    assert!(Arc::ptr_eq(stored, &full), "DiffState must share exact Arc<str> pointer");
    assert!(state.can_expand(0));
    assert_eq!(state.digits(0), 4, "1200-line attached text widens digits to 4");
    assert_eq!(state.line_text(0, LineRef::new(Side::New, 500)), Some("line 500"));

    // Re-adopting an identical PreparedDiff keeps keys_rev steady (no virtual-list rekey).
    let keys_rev_before = state.keys_rev();
    let (fd2, full2) = patch_file("src/a.rs", 1200, 30);
    let prepared2 = PreparedDiff::new(vec![fd2]).with_attached_texts([(0, Arc::clone(&full2))]);
    let _ = state.adopt_prepared(prepared2);
    assert_eq!(state.keys_rev(), keys_rev_before, "identical row keys preserve keys_rev");
    assert!(Arc::ptr_eq(state.attached_text(0).unwrap(), &full2));
}

#[test]
fn batch_attach_file_texts_rebuilds_once_and_shares_arcs() {
    let (f0, t0) = patch_file("a.rs", 120, 20);
    let (f1, t1) = patch_file("b.rs", 120, 40);
    let (f2, t2) = patch_file("c.rs", 120, 60);
    let mut state = DiffState::new(vec![f0, f1, f2]);
    let rev_before = state.rev();

    let added = state.attach_file_texts([
        (0, Arc::clone(&t0)),
        (1, Arc::clone(&t1)),
        (2, Arc::clone(&t2)),
        (99, Arc::from("ignored")),
    ]);
    assert_eq!(added, 3);
    assert_eq!(state.rev(), rev_before + 1, "batch attach must rebuild layout at most once");
    assert!(Arc::ptr_eq(state.attached_text(0).unwrap(), &t0));
    assert!(Arc::ptr_eq(state.attached_text(1).unwrap(), &t1));
    assert!(Arc::ptr_eq(state.attached_text(2).unwrap(), &t2));

    // Empty/invalid batch triggers zero rebuilds.
    assert_eq!(state.attach_file_texts([(99, Arc::from("x"))]), 0);
    assert_eq!(state.rev(), rev_before + 1);
}

#[test]
fn into_send_drop_is_send_static_and_drops_sole_owner_off_thread() {
    fn assert_send_static<T: Send + 'static>(v: T) -> T {
        v
    }

    let (fd, full) = patch_file("src/big.rs", 100, 20);
    let mut state = DiffState::new(vec![fd]);
    assert!(state.attach_file_text(0, Arc::clone(&full)));
    assert_eq!(Arc::strong_count(&full), 2);

    // Move owned state into Send + 'static drop payload without dropping on UI thread yet.
    let payload = assert_send_static(state.into_send_drop());
    assert_eq!(Arc::strong_count(&full), 2, "attached Arc must stay alive inside Send payload");
    std::thread::spawn(move || drop(payload)).join().unwrap();
    assert_eq!(Arc::strong_count(&full), 1, "worker drop must release attached Arc off-thread");

    // Shared Rc files decrement without cloning while sole-owner attached texts still move off-thread.
    let shared: SharedFileDiffs = Rc::new(vec![FileDiff::from_texts("s.rs", "a\n", "b\n")]);
    let mut st = DiffState::default();
    st.set_shared_files(Rc::clone(&shared));
    assert_eq!(Rc::strong_count(&shared), 2);
    let p2 = assert_send_static(st.into_send_drop());
    assert_eq!(Rc::strong_count(&shared), 1, "shared Rc refcount decremented cleanly");
    std::thread::spawn(move || drop(p2)).join().unwrap();
}

#[test]
fn select_event_lifecycle_touch_tap_marked_line_and_annotation_gutter() {
    let f = FileDiff::from_texts("a.rs", "one\ntwo\nthree\nfour\n", "one\nTWO\nthree\nfour\n");
    struct App {
        diff: DiffState,
        legacy: Vec<Option<LineRange>>,
        events: Vec<DiffSelectEvent>,
        marked_new_line: Option<u32>,
    }
    const ACCENT: Color = Color { r: 0.92, g: 0.25, b: 0.55, a: 1.0 };
    const ADD_BAR: Color = Color { r: 0.15, g: 0.85, b: 0.35, a: 1.0 };

    let mut rt = Runtime::new(
        App { diff: DiffState::new(vec![f]), legacy: Vec::new(), events: Vec::new(), marked_new_line: Some(3) },
        |s: &App, _| {
            let k = Kit::neutral(true);
            let look = DiffLook::from_kit(&k).accent(ACCENT, Color::WHITE).added_bar(ADD_BAR);
            col().w_full().h_full().child(
                DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                    .look(look)
                    .touch_select_code(true)
                    .marked_line(|a: &App, _file, side, line| side == Side::New && a.marked_new_line == Some(line))
                    .on_select(|a: &mut App, sel, _| a.legacy.push(sel))
                    .on_select_event(|a: &mut App, ev, _| a.events.push(ev))
                    .build(s, &k),
            )
        },
        (640.0, 320.0),
        Env::default(),
    );
    rt.set_srgb_blend(false);
    rt.frame(1.0 / 60.0);

    // 1. Gutter press + release fires Active then Ended, and preserves legacy on_select.
    let (nx, ny) = rt.find("diff/scroll/rows/df0.c1/gutter/nn").expect("line 1 new number");
    rt.pointer_down(nx, ny);
    rt.frame(1.0 / 60.0);
    let l1 = LineRange::line(0, LineRef::new(Side::New, 1));
    assert_eq!(rt.state.events, vec![DiffSelectEvent { file: 0, phase: DiffSelectPhase::Active(Some(l1)) }]);
    assert!(rt.state.legacy.is_empty(), "legacy on_select waits for release");

    rt.pointer_up(nx, ny);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.events,
        vec![
            DiffSelectEvent { file: 0, phase: DiffSelectPhase::Active(Some(l1)) },
            DiffSelectEvent { file: 0, phase: DiffSelectPhase::Ended(Some(l1)) },
        ]
    );
    assert_eq!(rt.state.legacy, vec![Some(l1)]);

    // 2. Re-clicking the already-selected single line emits SingleLineReclick and legacy None.
    rt.state.events.clear();
    rt.state.legacy.clear();
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, vec![DiffSelectEvent { file: 0, phase: DiffSelectPhase::SingleLineReclick(l1) }]);
    assert_eq!(rt.state.legacy, vec![None]);

    // 3. Touch tap on code cell toggles single-line selection; mouse click does not.
    rt.state.events.clear();
    let (cx, cy) = rt.find("diff/scroll/rows/df0.c3/code").expect("line 3 code cell");
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "mouse click on code cell must not select line");

    rt.touch(1, TouchPhase::Started, cx, cy, 0.0);
    rt.touch(1, TouchPhase::Ended, cx, cy, 0.04);
    rt.frame(1.0 / 60.0);
    let l3 = LineRange::line(0, LineRef::new(Side::New, 3));
    assert_eq!(
        rt.state.events,
        vec![
            DiffSelectEvent { file: 0, phase: DiffSelectPhase::Active(Some(l3)) },
            DiffSelectEvent { file: 0, phase: DiffSelectPhase::Ended(Some(l3)) },
        ]
    );

    // 4. Split mode marked_line marks only the right (New) pane bar on context line 3,
    //    and keeps add_bar intact on added line 2.
    rt.update(|s, tx| {
        tx.instant();
        s.diff.set_selection(None);
        s.diff.set_mode(DiffMode::Split);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let rects_with = |rt: &Runtime<App>, c: Color| -> Vec<[f32; 4]> {
        let want = c.premul(1.0);
        rt.instances
            .iter()
            .filter(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && (i.fill[0] - want[0]).abs() < 0.02
                    && (i.fill[1] - want[1]).abs() < 0.02
                    && (i.fill[2] - want[2]).abs() < 0.02
            })
            .map(|i| i.rect)
            .collect()
    };
    let accent_rects = rects_with(&rt, ACCENT);
    assert!(!accent_rects.is_empty(), "context marked line paints accent bar");
    assert!(
        accent_rects.iter().all(|r| r[0] >= 319.0),
        "split New-side mark must paint on right pane: {accent_rects:?}"
    );
    assert!(!rects_with(&rt, ADD_BAR).is_empty(), "added line bar remains intact");

    // Mark added line 2: add_bar must still be painted (never overwritten by accent bar).
    rt.update(|s, tx| {
        tx.instant();
        s.marked_new_line = Some(2);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rects_with(&rt, ADD_BAR).is_empty(), "marking added line must not overlap add_bar");
    assert!(rects_with(&rt, ACCENT).is_empty(), "unmarked context lines have no accent bar");

    // 5. annotation_gutter_w: Unified (BAR + 2*number_w) vs Split (BAR + number_w) + attached-text digits.
    let (fd_patch, full_1500) = patch_file("wide.rs", 1500, 10);
    let mut g_state = DiffState::new(vec![fd_patch]);
    let dv = DiffView::new(|a: &DiffState| a, |a: &mut DiffState| a);
    let unified_3 = dv.annotation_gutter_w(&g_state, 0);
    g_state.set_mode(DiffMode::Split);
    let split_3 = dv.annotation_gutter_w(&g_state, 0);
    assert!(unified_3 > split_3 + 20.0, "unified has 2 number cols vs split 1: u={unified_3} s={split_3}");
    let single_num_w = unified_3 - split_3;
    assert!((split_3 - (3.0 + single_num_w)).abs() < 0.01, "split gutter = BAR(3) + number_w");

    g_state.attach_file_text(0, full_1500);
    let split_4 = dv.annotation_gutter_w(&g_state, 0);
    assert!(split_4 > split_3, "attached 1500-line text widens gutter from 3 to 4 digits: {split_3} -> {split_4}");
}
