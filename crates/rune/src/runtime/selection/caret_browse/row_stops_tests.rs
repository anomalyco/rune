//! Headless runtime tests for opt-in per-message/row `Tab` / `Shift+Tab` caret stops inside a
//! `selection_group(true).caret_browsing(true).caret_row_stops(true)` host (`#4292`).

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::collections::HashSet;

use rune_a11y::Role;
use rune_json::Value;

use crate::runtime::ElementInfo;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Link, Mods, Runtime, ScrollSpec, TextStyle, Tx, col, row, text,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn plain(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn shift(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }
}

fn copy_key() -> KeyEvent {
    KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } }
}

fn find_elem<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn caret_target_key_and_byte<S: 'static>(rt: &Runtime<S>) -> Option<(String, usize)> {
    let core = rt.core();
    let (fi, byte, _) = core.caret_browse_focus_in(&core.tree.nodes)?;
    let key = core.tree.node(fi).key.as_deref().unwrap_or(core.tree.node(fi).path.as_str()).to_owned();
    Some((key, byte))
}

fn vrange<S: 'static>(rt: &Runtime<S>, list_key: &str) -> std::ops::Range<usize> {
    let path = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(list_key)).unwrap().path.clone();
    rt.core().commit.virtuals[path.as_str()].range.clone()
}

fn button_el(label: &str, key: &str) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .w(48.0)
        .h(20.0)
        .focusable(true)
        .child(text(label).font(style()).color(Color::WHITE))
}

fn doc_text(i: usize) -> String {
    format!("message {i:03} body payload")
}

fn format_virtual_range(range: &crate::VirtualDocumentCopyRange) -> String {
    let s = range.start();
    let e = range.end();
    if s.row_index() == e.row_index() {
        let line = doc_text(s.row_index());
        return line[s.byte_offset().min(line.len())..e.byte_offset().min(line.len())].to_owned();
    }
    let mut parts = Vec::new();
    for r in s.row_index()..=e.row_index() {
        let line = doc_text(r);
        let slice = if r == s.row_index() {
            &line[s.byte_offset().min(line.len())..]
        } else if r == e.row_index() {
            &line[..e.byte_offset().min(line.len())]
        } else {
            &line[..]
        };
        parts.push(slice.to_owned());
    }
    parts.join("\n")
}

struct Transcript {
    rows: usize,
    row_stops: bool,
    overscan: f32,
    outside_buttons: bool,
    trailing_dividers: usize,
    button_on_rows: Vec<usize>,
    host_focus_changes: usize,
    explicit_active: Option<&'static str>,
    copy_calls: std::rc::Rc<std::cell::Cell<usize>>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            rows: 100,
            row_stops: true,
            overscan: 0.0,
            outside_buttons: true,
            trailing_dividers: 0,
            button_on_rows: Vec::new(),
            host_focus_changes: 0,
            explicit_active: None,
            copy_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
        }
    }
}

fn build_transcript(s: &Transcript, _: &mut Cx<Transcript>) -> El {
    let total = s.rows;
    let trailing = s.trailing_dividers;
    let btn_rows = s.button_on_rows.clone();
    let copy_calls = s.copy_calls.clone();

    let list = col()
        .key("list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_overscan(s.overscan, s.overscan)
        .virtual_document_copy(1, move |range| {
            copy_calls.set(copy_calls.get() + 1);
            Some(format_virtual_range(range))
        })
        .virtual_rows(
            total,
            20.0,
            |_: &Transcript, i| format!("r{i}").into(),
            move |_: &Transcript, i| {
                if trailing > 0 && i >= total - trailing {
                    return row()
                        .w_full()
                        .h(20.0)
                        .child(text("--- divider ---").font(style()).color(Color::WHITE));
                }
                let mut r = row().w_full().h(20.0).gap(6.0).child(
                    text(doc_text(i))
                        .key(format!("m{i}"))
                        .font(style())
                        .color(Color::WHITE)
                        .selectable(true),
                );
                if btn_rows.contains(&i) {
                    r = r.child(button_el("Act", &format!("btn{i}")));
                }
                r
            },
        );

    let mut group = col()
        .key("doc")
        .label("Transcript")
        .w_full()
        .selection_group(true)
        .caret_browsing(true)
        .caret_row_stops(s.row_stops)
        .on_focus_change(|st: &mut Transcript, _, _| st.host_focus_changes += 1)
        .child(list);
    if let Some(active) = s.explicit_active {
        group = group.active_descendant(active);
    }

    let mut root = col().w_full().h_full();
    if s.outside_buttons {
        root = root.child(button_el("Before", "before"));
    }
    root = root.child(
        col()
            .key("vp")
            .w(420.0)
            .h(120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(group),
    );
    if s.outside_buttons {
        root = root.child(button_el("After", "after"));
    }
    root
}

#[test]
fn sizes_and_false_does_not_allocate_focus_spec() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    let bare = col().caret_row_stops(false);
    assert!(bare.cold.focus.is_empty(), "caret_row_stops(false) on fresh El must not allocate FocusSpec");
}

#[test]
fn default_false_keeps_single_stop_and_no_implicit_active_descendant() {
    let mut rt = Runtime::new(
        Transcript { row_stops: false, ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Tab 1: before -> Tab 2: doc (row 0) -> Tab 3: after (single stop!).
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("before"));

    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m0".into(), 0)));
    let tree = rt.accessibility_tree();
    let (_, doc_ak) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    assert_eq!(doc_ak.active_descendant(), None, "default caret_row_stops(false) must not set active_descendant");

    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("after"));
}

#[test]
fn acceptance_100_virtual_rows_tab_unmounted_shift_select_and_virtual_document_copy() {
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        Transcript::default(),
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let initial = vrange(&rt, "list");
    assert!(initial.contains(&0) && !initial.contains(&9), "row 9 must start unmounted: {initial:?}");

    // Tab onto `before`, then into `doc` row 0.
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("before"));

    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m0".into(), 0)));
    let changes_on_enter = rt.state.host_focus_changes;
    assert_eq!(changes_on_enter, 1);

    // 1. Tab from first message (0) through tenth message (9), crossing unmounted rows.
    for expected in 1..10usize {
        rt.key(plain(Key::Tab));
        rt.frame(0.0);
        assert_eq!(rt.presented_focus_key(), Some("doc"), "focus stays on host at row {expected}");
        assert_eq!(
            caret_target_key_and_byte(&rt),
            Some((format!("m{expected}"), 0)),
            "Tab lands at message {expected} start"
        );
        assert!(!rt.core().has_nonempty_selection());
        assert!(!rt.core().edit.selectable.pending_move.is_seeking());
    }
    assert_eq!(
        rt.state.host_focus_changes, changes_on_enter,
        "stepping between rows keeps focus on host without refiring on_focus_change"
    );
    assert!(vrange(&rt, "list").contains(&9), "unmounted row 9 was mounted and scrolled in");

    // Shift+Tab back from message 9 to message 3 (crossing back into recycled rows).
    for expected in (3..9usize).rev() {
        rt.key(shift(Key::Tab));
        rt.frame(0.0);
        assert_eq!(rt.presented_focus_key(), Some("doc"));
        assert_eq!(caret_target_key_and_byte(&rt), Some((format!("m{expected}"), 0)));
        assert!(!rt.core().has_nonempty_selection());
    }

    // 2. Shift-select from message 3 byte 0 into message 5 (past "message 005" = 11 bytes).
    rt.key(shift(Key::Down));
    rt.key(shift(Key::Down));
    for _ in 0..11 {
        rt.key(shift(Key::Right));
    }
    rt.frame(0.0);
    assert!(rt.core().has_nonempty_selection());

    // 3. Copy the selection and verify exact `virtual_document_copy` bytes.
    let expected_copy = format!("{}\n{}\n{}", doc_text(3), doc_text(4), &doc_text(5)[..11]);
    rt.key(copy_key());
    rt.frame(0.0);
    assert!(rt.state.copy_calls.get() >= 1, "virtual_document_copy provider must serve Cmd/Ctrl+C");
    assert_eq!(board.content().expect("Cmd/Ctrl+C copied virtual selection").text(), expected_copy);

    // Extend further across unmounted rows with Shift+PageDown and copy again.
    rt.key(shift(Key::PageDown));
    rt.key(shift(Key::PageDown));
    rt.frame(0.0);
    let (end_key, end_byte) = caret_target_key_and_byte(&rt).expect("mounted focus after Shift+PageDown");
    let end_row: usize = end_key.strip_prefix('m').unwrap().parse().unwrap();
    assert!(end_row > 10, "extended across unmounted rows to {end_row}");
    assert!(!vrange(&rt, "list").contains(&3), "anchor row 3 is now pinned offscreen");
    let calls_before = rt.state.copy_calls.get();
    rt.key(copy_key());
    rt.frame(0.0);
    assert!(rt.state.copy_calls.get() > calls_before);
    let copied = board.content().expect("copied cross-unmounted range").text().to_owned();
    assert!(copied.starts_with(&doc_text(3)));
    assert!(copied.ends_with(&doc_text(end_row)[..end_byte]));
}

#[test]
fn interleaved_tab_and_shift_tab_with_links_buttons_multi_text_and_dividers() {
    struct Interleaved {
        opened: Vec<String>,
    }
    let build = |_: &Interleaved, _: &mut Cx<Interleaved>| {
        // Row 0: selectable text with two inline links + trailing button.
        let r0 = row()
            .key("r0")
            .w_full()
            .h(20.0)
            .gap(6.0)
            .child(
                text("see docs and faq now")
                    .key("t0")
                    .font(style())
                    .color(Color::WHITE)
                    .selectable(true)
                    .link(Link::new(4..8, "l0a"))
                    .link(Link::new(13..16, "l0b"))
                    .on_link(|s: &mut Interleaved, id: &str, _| s.opened.push(id.to_owned())),
            )
            .child(button_el("Copy", "b0"));

        // Row 1: two selectable paragraphs inside one message -> single caret stop at p1a:0.
        let r1 = col()
            .key("r1")
            .w_full()
            .child(text("author alice").key("p1a").font(style()).color(Color::WHITE).selectable(true))
            .child(text("hello world").key("p1b").font(style()).color(Color::WHITE).selectable(true));

        // Row 2: non-selectable divider with no controls -> skipped completely.
        let r2 = row()
            .key("r2")
            .w_full()
            .h(20.0)
            .child(text("--- yesterday ---").font(style()).color(Color::WHITE));

        // Row 3: non-selectable divider WITH a button -> button still visited, no caret stop.
        let r3 = row()
            .key("r3")
            .w_full()
            .h(20.0)
            .child(text("--- load ---").font(style()).color(Color::WHITE))
            .child(button_el("Load", "b3"));

        // Row 4: selectable text + button.
        let r4 = row()
            .key("r4")
            .w_full()
            .h(20.0)
            .gap(6.0)
            .child(text("final message").key("t4").font(style()).color(Color::WHITE).selectable(true))
            .child(button_el("Like", "b4"));

        let group = col()
            .key("doc")
            .label("Chat")
            .w_full()
            .selection_group(true)
            .caret_browsing(true)
            .caret_row_stops(true)
            .child(r0)
            .child(r1)
            .child(r2)
            .child(r3)
            .child(r4);

        col()
            .w_full()
            .h_full()
            .child(button_el("Before", "before"))
            .child(group)
            .child(button_el("After", "after"))
    };

    let mut rt = Runtime::new(Interleaved { opened: Vec::new() }, build, (440.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snapshot = |rt: &Runtime<Interleaved>| -> String {
        let focus = rt.presented_focus_key().unwrap_or("<none>");
        if focus == "doc" {
            let (k, b) = caret_target_key_and_byte(rt).unwrap_or_else(|| ("?".into(), usize::MAX));
            return format!("doc@{k}:{b}");
        }
        if let Some(lk) = rt.core().link_focus() {
            return format!("{focus}#link-{lk}");
        }
        focus.to_owned()
    };

    let expected_forward = [
        "before",
        "doc@t0:0",
        "l0a#link-0",
        "l0b#link-1",
        "b0",
        "doc@p1a:0",
        "b3",
        "doc@t4:0",
        "b4",
        "after",
    ];
    let mut got_forward = Vec::new();
    for _ in 0..expected_forward.len() {
        rt.key(plain(Key::Tab));
        rt.frame(0.0);
        got_forward.push(snapshot(&rt));
    }
    assert_eq!(got_forward, expected_forward, "forward Tab must interleave caret stops, links, and buttons");

    // Walk all the way back with Shift+Tab: exact mirror of forward order.
    let mut got_backward = vec![snapshot(&rt)];
    for _ in 0..expected_forward.len() - 1 {
        rt.key(shift(Key::Tab));
        rt.frame(0.0);
        got_backward.push(snapshot(&rt));
    }
    let expected_backward: Vec<&str> = expected_forward.into_iter().rev().collect();
    assert_eq!(got_backward, expected_backward, "Shift+Tab must be the exact reverse mirror");

    // Verify activating a focused inline link via Enter still works inside the group.
    rt.key(plain(Key::Tab)); // doc@t0:0
    rt.key(plain(Key::Tab)); // t0#link-0 (l0a)
    rt.key(plain(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.opened, vec!["l0a".to_owned()]);
}

#[test]
fn tab_and_shift_tab_collapse_active_selection_before_moving() {
    let mut rt = Runtime::new(
        Transcript { rows: 30, button_on_rows: vec![5], ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Enter doc at row 0, move to row 3.
    rt.key(plain(Key::Tab)); // before
    for _ in 0..4 {
        rt.key(plain(Key::Tab)); // m0, m1, m2, m3
    }
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m3".into(), 0)));

    // Forward selection row 3 -> row 5: Tab collapses to trailing edge (row 5) -> visits btn5!
    rt.key(shift(Key::Down));
    rt.key(shift(Key::Down));
    rt.key(shift(Key::Right));
    rt.frame(0.0);
    assert!(rt.core().has_nonempty_selection());

    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.core().has_nonempty_selection(), "Tab must collapse active selection");
    assert_eq!(rt.presented_focus_key(), Some("btn5"), "Tab after selection ending in row 5 visits btn5");

    // Return to row 5 caret stop, build BACKWARD selection row 5 -> row 3.
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m5".into(), 0)));
    rt.key(shift(Key::Up));
    rt.key(shift(Key::Up));
    rt.frame(0.0);
    assert!(rt.core().has_nonempty_selection());

    // Shift+Tab collapses to leading edge (row 3) and moves to row 2 start.
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.core().has_nonempty_selection(), "Shift+Tab must collapse active selection");
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m2".into(), 0)));

    // Forward selection row 2 -> row 4, Shift+Tab collapses to leading edge (row 2) -> row 1 start.
    rt.key(shift(Key::Down));
    rt.key(shift(Key::Down));
    rt.frame(0.0);
    assert!(rt.core().has_nonempty_selection());
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.core().has_nonempty_selection());
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m1".into(), 0)));

    // Offscreen anchor at row 1 + Shift+PageDown x3 -> Shift+Tab collapses to offscreen row 1 -> lands on row 0!
    rt.key(shift(Key::PageDown));
    rt.key(shift(Key::PageDown));
    rt.key(shift(Key::PageDown));
    rt.frame(0.0);
    assert!(!vrange(&rt, "list").contains(&1), "anchor row 1 pinned offscreen");
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.core().has_nonempty_selection(), "Shift+Tab collapses offscreen-anchor selection");
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m0".into(), 0)));

    // Active selection starting at row 0 -> Shift+Tab collapses selection and exits to `before`.
    rt.key(shift(Key::Down));
    rt.frame(0.0);
    assert!(rt.core().has_nonempty_selection());
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.core().has_nonempty_selection(), "exiting via Shift+Tab collapses active selection");
    assert_eq!(rt.presented_focus_key(), Some("before"));
}

#[test]
fn shift_tab_from_after_mounts_last_row_and_skips_trailing_dividers() {
    // 1. Last row has a button -> Shift+Tab from `after` mounts row 99 and focuses `btn99`.
    let mut rt = Runtime::new(
        Transcript { rows: 100, button_on_rows: vec![99], ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!vrange(&rt, "list").contains(&99));

    // Shift+Tab from nothing focuses `after`.
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("after"));

    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert!(vrange(&rt, "list").contains(&99));
    assert_eq!(rt.presented_focus_key(), Some("btn99"));

    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m99".into(), 0)));

    // 2. Trailing non-selectable dividers (rows 98, 99) are skipped on both exit and reverse entry.
    let mut rt2 = Runtime::new(
        Transcript { rows: 100, trailing_dividers: 2, ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);

    rt2.key(shift(Key::Tab)); // after
    rt2.key(shift(Key::Tab)); // skips dividers 99, 98 -> lands on m97:0
    rt2.frame(0.0);
    assert_eq!(rt2.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt2), Some(("m97".into(), 0)));

    // Forward Tab from m97 skips dividers 98, 99 and exits cleanly to `after`.
    rt2.key(plain(Key::Tab));
    rt2.frame(0.0);
    assert_eq!(rt2.presented_focus_key(), Some("after"));
}

#[test]
fn wheel_recycled_caret_row_advances_to_next_logical_row_and_sole_host_wraps() {
    let mut rt = Runtime::new(
        Transcript { rows: 40, outside_buttons: false, ..Transcript::default() },
        build_transcript,
        (440.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.key(plain(Key::Tab)); // m0
    rt.key(plain(Key::Tab)); // m1
    rt.key(plain(Key::Tab)); // m2
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m2".into(), 0)));

    // Wheel-scroll far down so row 2 is recycled/unmounted (`EndRef::Offscreen`).
    rt.wheel(200.0, 60.0, -400.0);
    rt.frame(0.0);
    assert!(!vrange(&rt, "list").contains(&2), "row 2 must be unmounted after wheel scroll");

    // Tab still advances logically from row 2 -> row 3, scrolling it back into view.
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("doc"));
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m3".into(), 0)));

    // Wrap-around when host is the only Tab stop: Shift+Tab from row 0 wraps to row 39.
    for _ in 0..3 {
        rt.key(shift(Key::Tab));
    }
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m0".into(), 0)));
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m39".into(), 0)));
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(caret_target_key_and_byte(&rt), Some(("m0".into(), 0)));
}

#[test]
fn accessibility_updates_text_selection_active_descendant_and_web_mirror() {
    let mut rt = Runtime::new(
        Transcript { rows: 30, button_on_rows: vec![0], ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Transcript");
    rt.frame(0.0);
    drop(rt.a11y_update());
    let mut mirror = crate::runtime::web_a11y::A11yMirror::default();

    // Enter doc at row 0.
    rt.key(plain(Key::Tab)); // before
    rt.key(plain(Key::Tab)); // doc @ r0
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some(), "entering doc emits AccessKit update");

    let check_a11y_row = |rt: &Runtime<Transcript>, row_idx: usize| {
        let tree = rt.accessibility_tree();
        let all_ids: HashSet<_> = tree.nodes.iter().map(|(id, _)| *id).collect();
        let (doc_id, doc_ak) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
        assert_eq!(tree.focus, *doc_id, "AccessKit focus stays on group host");
        let row_key = format!("r{row_idx}");
        let (row_id, _) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(row_key.as_str())).unwrap();
        assert_eq!(
            doc_ak.active_descendant(),
            Some(*row_id),
            "host active_descendant must point to mounted row {row_key}"
        );
        assert!(all_ids.contains(row_id));
        let sel = doc_ak.text_selection().expect("host publishes TextSelection");
        assert_eq!(sel.anchor, sel.focus, "collapsed caret selection at offset 0");
        assert_eq!(sel.focus.character_index, 0);
        let (_, run) = tree.nodes.iter().find(|(id, _)| *id == sel.focus.node).unwrap();
        assert_eq!(run.role(), Role::TextRun);
        assert!(run.value().unwrap_or("").starts_with(&format!("message {row_idx:03}")));
    };

    check_a11y_row(&rt, 0);
    let web0: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("web focus r0")).unwrap();
    assert_eq!(web0["f"], "Transcript");
    assert_eq!(web0["ro"], true);
    assert!(web0["t"].as_str().unwrap_or("").contains("message 000"), "web proxy announces row 0: {web0}");
    assert_eq!(web0["sel"]["a"], 0);
    assert_eq!(web0["sel"]["f"], 0);
    assert!(web0["sel"]["fp"].as_str().unwrap_or("").ends_with("/m0"));

    // Tab to inner button `btn0`: host loses focus, active_descendant clears.
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("btn0"));
    let tree_btn = rt.accessibility_tree();
    let (_, doc_btn) = tree_btn.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    assert_eq!(doc_btn.active_descendant(), None);
    assert_eq!(doc_btn.text_selection(), None);

    // Tab onto row 1, then all the way to unmounted row 8 -> both AccessKit & web mirror update!
    rt.key(plain(Key::Tab)); // r1
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    check_a11y_row(&rt, 1);
    let web1: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("web focus r1")).unwrap();
    assert!(web1["t"].as_str().unwrap_or("").contains("message 001"), "web proxy announces row 1: {web1}");
    assert_eq!(web1["sel"]["a"], 0);
    assert!(web1["sel"]["fp"].as_str().unwrap_or("").ends_with("/m1"));

    for _ in 2..=8 {
        rt.key(plain(Key::Tab));
    }
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    check_a11y_row(&rt, 8);
    let web8: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("web focus r8")).unwrap();
    assert!(web8["t"].as_str().unwrap_or("").contains("message 008"));
    assert!(web8["sel"]["fp"].as_str().unwrap_or("").ends_with("/m8"));

    // Explicit El::active_descendant takes precedence over the implicit caret row.
    let mut rt_exp = Runtime::new(
        Transcript { rows: 10, explicit_active: Some("r2"), ..Transcript::default() },
        build_transcript,
        (440.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_exp.frame(0.0);
    rt_exp.key(plain(Key::Tab)); // before
    rt_exp.key(plain(Key::Tab)); // doc @ r0
    rt_exp.frame(0.0);
    let tree_exp = rt_exp.accessibility_tree();
    let (_, doc_exp) = tree_exp.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    let (r2_id, _) = tree_exp.nodes.iter().find(|(_, n)| n.author_id() == Some("r2")).unwrap();
    assert_eq!(doc_exp.active_descendant(), Some(*r2_id), "explicit El::active_descendant must win");

    // Unkeyed, unlabelled mounted row container falls back to the in-tree text node (no dangling id).
    let build_unkeyed = |_: &(), _: &mut Cx<()>| {
        col()
            .key("doc")
            .label("Unkeyed")
            .size(300.0, 120.0)
            .selection_group(true)
            .caret_browsing(true)
            .caret_row_stops(true)
            .child(row().w_full().h(20.0).child(text("alpha").key("ta").font(style()).selectable(true)))
            .child(row().w_full().h(20.0).child(text("beta").key("tb").font(style()).selectable(true)))
    };
    let mut rt_u = Runtime::new((), build_unkeyed, (320.0, 140.0), Env::new(true, 1.0));
    rt_u.frame(0.0);
    rt_u.key(plain(Key::Tab));
    rt_u.frame(0.0);
    let tree_u = rt_u.accessibility_tree();
    let all_u: HashSet<_> = tree_u.nodes.iter().map(|(id, _)| *id).collect();
    let (_, doc_u) = tree_u.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    let (ta_id, _) = tree_u.nodes.iter().find(|(_, n)| n.author_id() == Some("ta")).unwrap();
    assert_eq!(doc_u.active_descendant(), Some(*ta_id));
    assert!(all_u.contains(ta_id));
}

#[test]
fn header_footer_beside_virtual_rows_in_scroll_wrapper_and_live_toggle() {
    let build = |s: &bool, _: &mut Cx<bool>| {
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                2,
                20.0,
                |_: &bool, i| format!("vr{i}").into(),
                |_: &bool, i| {
                    row()
                        .w_full()
                        .h(20.0)
                        .child(text(format!("vrow {i}")).key(format!("vm{i}")).font(style()).selectable(true))
                },
            );
        let group = col()
            .key("doc")
            .label("Wrapped")
            .w_full()
            .selection_group(true)
            .caret_browsing(true)
            .caret_row_stops(*s)
            .child(
                col()
                    .w_full()
                    .child(text("HEADER").key("hdr").font(style()).selectable(true))
                    .child(list)
                    .child(text("FOOTER").key("ftr").font(style()).selectable(true)),
            );
        col()
            .w_full()
            .h_full()
            .child(button_el("Before", "before"))
            .child(col().key("vp").w(320.0).h(120.0).scroll(ScrollSpec { stick_bottom: false }).child(group))
            .child(button_el("After", "after"))
    };

    let mut rt = Runtime::new(false, build, (340.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Starts with caret_row_stops(false): single Tab stop.
    rt.key(plain(Key::Tab)); // before
    rt.key(plain(Key::Tab)); // doc
    rt.key(plain(Key::Tab)); // after
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("after"));

    // Toggle caret_row_stops to true live (verifies PaintKeep `same_focus` invalidation).
    rt.state = true;
    rt.core_mut().commit.dirty = true;
    rt.frame(0.0);

    // Shift+Tab from `after` enters at FOOTER, then vm1, vm0, HEADER, before.
    for expected in ["ftr", "vm1", "vm0", "hdr"] {
        rt.key(shift(Key::Tab));
        rt.frame(0.0);
        assert_eq!(rt.presented_focus_key(), Some("doc"));
        assert_eq!(caret_target_key_and_byte(&rt), Some((expected.into(), 0)));
    }
    rt.key(shift(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("before"));
    assert!(find_elem(&rt, "before").unwrap().focused);
}