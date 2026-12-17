//! Deterministic unit and headless runtime tests for DiffView keyboard line cursor navigation,
//! range selection, comment activation, visual affordances, and AccessKit semantics (#4322).

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, Tx, col, el, text_input};
use rune::rune_json::Value;

use super::*;
use crate::Kit;
use crate::diff::{DiffLabel, DiffLook, DiffView, FileStatus, LineKind};

fn numbered(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn shift_key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods { shift: true, ..Mods::default() } }
}

fn text_key(ch: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn find_el<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::ElementInfo {
    let want = format!("/{suffix}");
    rt.elements()
        .into_iter()
        .find(|e| (e.path == suffix || e.path.ends_with(&want)) && !e.exiting)
        .unwrap_or_else(|| panic!("element ending with `{suffix}` not found"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn a11y_find<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|c| a11y_find(c, key))
}

fn a11y_has_state(node: &Value, state: &str) -> bool {
    node.get("states")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|s| s.as_str() == Some(state)))
}

fn has_fill_color<S: 'static>(rt: &Runtime<S>, c: Color) -> bool {
    let want = if rt.srgb_blend() { c.premul_srgb(1.0) } else { c.premul(1.0) };
    rt.instances.iter().any(|inst| {
        (inst.fill[0] - want[0]).abs() < 1e-3
            && (inst.fill[1] - want[1]).abs() < 1e-3
            && (inst.fill[2] - want[2]).abs() < 1e-3
            && (inst.fill[3] - want[3]).abs() < 1e-3
    })
}

struct App {
    diff: DiffState,
    focusable: bool,
    with_comment: bool,
    filter_side: Option<Side>,
    selections: Vec<Option<LineRange>>,
    comments: Vec<LineRange>,
    toggles: Vec<(usize, bool)>,
    note: TextEdit,
    custom_labels: bool,
    hover_color: Option<Color>,
    selected_color: Option<Color>,
    web_focus: bool,
}

impl App {
    fn new(diff: DiffState) -> Self {
        Self {
            diff,
            focusable: true,
            with_comment: true,
            filter_side: None,
            selections: Vec::new(),
            comments: Vec::new(),
            toggles: Vec::new(),
            note: TextEdit::default(),
            custom_labels: false,
            hover_color: None,
            selected_color: None,
            web_focus: false,
        }
    }
}

fn app_view(s: &App, cx: &mut Cx<App>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    let k = Kit::neutral(true);
    let mut dv = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .focusable(s.focusable)
        .on_select(|s: &mut App, sel, _| s.selections.push(sel))
        .on_file_toggle(|s: &mut App, f, expanded, _| s.toggles.push((f, expanded)))
        .annotation(|s: &App, a: &Annotation| {
            col()
                .w_full()
                .child(
                    text_input(&s.note, TextStyle::new(13.0, 400.0))
                        .key(format!("note-{}", a.id))
                        .size(200.0, 24.0)
                        .on_edit(|s: &mut App| &mut s.note),
                )
        });
    if s.with_comment {
        dv = dv.on_comment(|s: &mut App, lines, _| s.comments.push(lines));
    }
    if let Some(side) = s.filter_side {
        dv = dv.comment_filter(move |_, at| at.side == side);
    }
    if s.custom_labels {
        dv = dv.labels(|label| match label {
            DiffLabel::Line { kind, number, text } => {
                let tag = match kind {
                    LineKind::Added => "ajout",
                    LineKind::Removed => "retrait",
                    LineKind::Context => "ligne",
                };
                Some(format!("{tag} {number}: {text}"))
            }
            _ => None,
        });
    }
    if s.hover_color.is_some() || s.selected_color.is_some() {
        let mut look = DiffLook::from_kit(&k);
        if let Some(hover) = s.hover_color {
            look = look.hover(hover);
        }
        if let Some(sel) = s.selected_color {
            look = look.selected(sel, sel);
        }
        dv = dv.look(look);
    }
    col().w_full().h_full().child(dv.build(s, &k))
}

fn mount_app(app: App, size: (f32, f32)) -> Runtime<App> {
    let mut rt = Runtime::new(app, app_view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn focus_diff(rt: &mut Runtime<App>) {
    rt.key(key(Key::Tab));
    settle(rt);
    assert_eq!(focused_key(rt).as_deref(), Some("diff"));
}

#[test]
fn unified_cursor_skips_headers_gaps_notes_collapsed_and_clamps() {
    let old = numbered(40);
    let new = old.replace("line 5\n", "line five\n").replace("line 35\n", "line thirtyfive\n");
    let f0 = FileDiff::from_texts("a.rs", &old, &new);
    let mut binary = FileDiff::from_texts("img.png", "", "");
    binary.binary = true;
    binary.status = FileStatus::Modified;
    let f2_collapsed = FileDiff::from_texts("hidden.rs", "x\n", "y\n");
    let f3 = FileDiff::from_texts("b.rs", "old\n", "new\n");

    let mut diff = DiffState::new(vec![f0, binary, f2_collapsed, f3]);
    diff.set_collapsed(2, true);
    let mut rt = mount_app(App::new(diff), (640.0, 500.0));
    focus_diff(&mut rt);

    assert_eq!(rt.state.diff.cursor(), None);

    // Pressing Up at the top initializes & clamps to the very first line row (file 0, line 2 context).
    rt.key(key(Key::Up));
    settle(&mut rt);
    let first = rt.state.diff.cursor().expect("cursor initialized on first line");
    assert_eq!(first, DiffLine { file: 0, at: LineRef::new(Side::New, 2) });

    // Stepping Up again stays clamped on the first line.
    rt.key(key(Key::Up));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(first));

    // Walk forward through hunk 0, across the fold gap into hunk 1, then past binary + collapsed files into file 3.
    let mut visited = vec![first];
    for _ in 0..40 {
        rt.key(key(Key::Down));
        rt.frame(1.0 / 60.0);
        let cur = rt.state.diff.cursor().expect("cursor stays set");
        if visited.last() != Some(&cur) {
            visited.push(cur);
        }
    }
    settle(&mut rt);

    // Must never visit binary file 1 or collapsed file 2.
    assert!(visited.iter().all(|c| c.file == 0 || c.file == 3), "visited: {visited:?}");
    // Must cross both removed & added lines of hunk 0, jump the gap to hunk 1 (line 32), and end on file 3 line 1 added.
    assert!(visited.contains(&DiffLine { file: 0, at: LineRef::new(Side::Old, 5) }));
    assert!(visited.contains(&DiffLine { file: 0, at: LineRef::new(Side::New, 5) }));
    assert!(visited.contains(&DiffLine { file: 0, at: LineRef::new(Side::New, 32) }));
    let last = DiffLine { file: 3, at: LineRef::new(Side::New, 1) };
    assert_eq!(visited.last().copied(), Some(last));
    assert_eq!(rt.state.diff.cursor(), Some(last));

    // Down at the last line stays clamped.
    rt.key(key(Key::Down));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(last));

    // Home jumps back to first line; End jumps to last line.
    rt.key(key(Key::Home));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(first));

    rt.key(key(Key::End));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(last));
}

#[test]
fn page_up_down_and_hunk_file_jump_cursor_sync_and_scroll() {
    let old = numbered(140);
    let new = old
        .replace("line 10\n", "line ten\n")
        .replace("line 70\n", "line seventy\n")
        .replace("line 130\n", "line one_thirty\n");
    let f0 = FileDiff::from_texts("first.rs", &old, &new);
    let f1 = FileDiff::from_texts("second.rs", &old, &new);
    let mut rt = mount_app(App::new(DiffState::new(vec![f0, f1])), (640.0, 220.0));
    focus_diff(&mut rt);

    // When cursor is None, j/k/]/[ do not create a cursor unexpectedly.
    rt.key(text_key("]"));
    settle(&mut rt);
    assert_eq!(rt.state.diff.visible_file(), 1);
    assert_eq!(rt.state.diff.cursor(), None);

    // Pressing Down initializes the cursor inside the visible file (file 1), not back in file 0.
    rt.key(key(Key::Down));
    settle(&mut rt);
    let c_in_f1 = rt.state.diff.cursor().expect("cursor in file 1");
    assert_eq!(c_in_f1.file, 1);

    // Now that cursor is active, [ jumps back to file 0 and syncs cursor to file 0's first line.
    rt.key(text_key("["));
    settle(&mut rt);
    assert_eq!(rt.state.diff.visible_file(), 0);
    assert_eq!(rt.state.diff.cursor().map(|c| c.file), Some(0));

    // First j visits hunk 0 (row 1 gap); second j advances to hunk 1 (around line 67) and syncs cursor.
    rt.key(text_key("j"));
    settle(&mut rt);
    rt.key(text_key("j"));
    settle(&mut rt);
    let hunk_c = rt.state.diff.cursor().expect("cursor after second j");
    assert!(hunk_c.at.line >= 60, "expected cursor in second hunk, got {hunk_c:?}");

    // PageDown moves forward multiple lines and reveals the cursor row inside the viewport.
    rt.key(key(Key::Home));
    settle(&mut rt);
    let r0 = rt.state.diff.cursor_row().unwrap();
    rt.key(key(Key::PageDown));
    settle(&mut rt);
    let r1 = rt.state.diff.cursor_row().unwrap();
    assert!(r1 > r0 + 1, "PageDown should skip multiple rows: {r0} -> {r1}");

    // Repeated PageUp clamps back to the very first line row.
    for _ in 0..5 {
        rt.key(key(Key::PageUp));
        settle(&mut rt);
    }
    assert_eq!(rt.state.diff.cursor_row(), Some(r0));
    let first_key = rt.state.diff.cursor_key().unwrap();
    let el = find_el(&rt, &first_key);
    assert!(el.rect[1] >= 0.0 && el.rect[1] < 220.0, "cursor row visible: {:?}", el.rect);

    // End scrolls all the way to the last line and reveals it inside the viewport.
    rt.key(key(Key::End));
    settle(&mut rt);
    let last_key = rt.state.diff.cursor_key().unwrap();
    let last_el = find_el(&rt, &last_key);
    assert!(
        last_el.rect[1] >= 0.0 && last_el.rect[1] + last_el.rect[3] <= 221.0,
        "last cursor row revealed in viewport: {:?}",
        last_el.rect
    );
}

#[test]
fn shift_arrow_range_selection_reverses_crosses_files_and_fires_on_select() {
    let f0 = FileDiff::from_texts("a.rs", "a\nb\nc\nd\n", "a\nB\nc\nd\n");
    let f1 = FileDiff::from_texts("b.rs", "x\ny\n", "x\nY\n");
    let mut rt = mount_app(App::new(DiffState::new(vec![f0, f1])), (640.0, 500.0));
    focus_diff(&mut rt);

    // Rows in f0 (unified): c1(New 1), o2(Old 2), n2(New 2), c3(New 3), c4(New 4)
    rt.key(key(Key::Down)); // New(1)
    rt.key(key(Key::Down)); // Old(2)
    settle(&mut rt);
    assert!(rt.state.selections.is_empty(), "plain arrow does not fire on_select");

    // Shift+Down extends from anchor Old(2) -> New(2).
    rt.key(shift_key(Key::Down));
    settle(&mut rt);
    let r1 = LineRange { file: 0, start: LineRef::new(Side::Old, 2), end: LineRef::new(Side::New, 2) };
    assert_eq!(rt.state.diff.selection(), Some(r1));
    assert_eq!(rt.state.selections.last(), Some(&Some(r1)));

    // Shift+Down again extends Old(2) -> New(3).
    rt.key(shift_key(Key::Down));
    settle(&mut rt);
    let r2 = LineRange { file: 0, start: LineRef::new(Side::Old, 2), end: LineRef::new(Side::New, 3) };
    assert_eq!(rt.state.diff.selection(), Some(r2));

    // Shift+Up twice shrinks to Old(2)..=Old(2), then once more reverses past anchor to Old(2)..=New(1).
    rt.key(shift_key(Key::Up));
    rt.key(shift_key(Key::Up));
    rt.key(shift_key(Key::Up));
    settle(&mut rt);
    let rev = LineRange { file: 0, start: LineRef::new(Side::Old, 2), end: LineRef::new(Side::New, 1) };
    assert_eq!(rt.state.diff.selection(), Some(rev));

    // Clamping at first line with Shift+Up does not emit a duplicate on_select.
    let count_before = rt.state.selections.len();
    rt.key(shift_key(Key::Up));
    settle(&mut rt);
    assert_eq!(rt.state.selections.len(), count_before);

    // Shift+End jumps into file 1 -> starts a fresh single-line selection on file 1's last line.
    rt.key(shift_key(Key::End));
    settle(&mut rt);
    let f1_last = LineRange::line(1, LineRef::new(Side::New, 2));
    assert_eq!(rt.state.diff.selection(), Some(f1_last));

    // Escape clears selection and notifies on_select(None); second Escape is a no-op.
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert_eq!(rt.state.diff.selection(), None);
    assert_eq!(rt.state.selections.last(), Some(&None));
    let count_after_esc = rt.state.selections.len();
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert_eq!(rt.state.selections.len(), count_after_esc);

    // Space toggles single-line selection on cursor.
    rt.key(text_key(" "));
    settle(&mut rt);
    assert_eq!(rt.state.diff.selection(), Some(f1_last));
    rt.key(text_key(" "));
    settle(&mut rt);
    assert_eq!(rt.state.diff.selection(), None);
}

#[test]
fn enter_comments_on_cursor_or_selection_and_respects_comment_filter() {
    let f = FileDiff::from_texts("a.rs", "keep\nold\nend\n", "keep\nnew\nend\n");
    let mut rt = mount_app(App::new(DiffState::new(vec![f])), (640.0, 400.0));
    focus_diff(&mut rt);

    // Move to removed line Old(2) and press Enter -> single-line comment.
    rt.key(key(Key::Down)); // New(1)
    rt.key(key(Key::Down)); // Old(2)
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments, vec![LineRange::line(0, LineRef::new(Side::Old, 2))]);

    // Select Old(2)..=New(2) and press Enter -> comments on full selection.
    rt.key(shift_key(Key::Down));
    rt.key(key(Key::Enter));
    settle(&mut rt);
    let range = LineRange { file: 0, start: LineRef::new(Side::Old, 2), end: LineRef::new(Side::New, 2) };
    assert_eq!(rt.state.comments[1], range);

    // Move cursor outside selection to New(3) and press Enter -> comments only on New(3).
    rt.key(key(Key::Down));
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments[2], LineRange::line(0, LineRef::new(Side::New, 3)));

    // Filter to New side only: removed line Old(2) must be blocked.
    rt.state.filter_side = Some(Side::New);
    rt.state.diff.set_selection(None);
    rt.state.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 2) }));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let before = rt.state.comments.len();
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments.len(), before, "filtered removed line blocked");

    // Filter to Old side only in unified mode: context line (cursor at New(1)) falls back to Old(1).
    rt.state.filter_side = Some(Side::Old);
    rt.state.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments.last(), Some(&LineRange::line(0, LineRef::new(Side::Old, 1))));

    // Without on_comment installed, Enter does not fire anything.
    rt.state.with_comment = false;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let before_off = rt.state.comments.len();
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments.len(), before_off);
}

#[test]
fn split_mode_preserves_preferred_side_and_switches_with_left_right() {
    // 2 removed lines vs 1 added line -> Pair(Old 2, New 2) followed by removed-only Line(Old 3).
    let f = FileDiff::from_texts("s.rs", "top\ndel1\ndel2\nbot\n", "top\nadd1\nbot\n");
    let mut diff = DiffState::new(vec![f]);
    diff.set_mode(DiffMode::Split);
    let mut app = App::new(diff);
    app.filter_side = Some(Side::New);
    let mut rt = mount_app(app, (800.0, 400.0));
    focus_diff(&mut rt);

    // Starts on New side of context row 1.
    rt.key(key(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    assert_eq!(rt.state.diff.cursor_key().as_deref(), Some("df0.c1/new"));

    // Down -> Pair row stays on preferred New(2).
    rt.key(key(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 2) }));

    // Down -> removed-only row temporarily falls back to Old(3).
    rt.key(key(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 3) }));

    // Down -> context row returns to preferred New(3)!
    rt.key(key(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 3) }));

    // Left switches to Old(4) on that context row; New-only filter blocks Enter on Old half in split mode!
    rt.key(key(Key::Left));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 4) }));
    assert_eq!(rt.state.diff.cursor_key().as_deref(), Some("df0.c4/old"));
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert!(rt.state.comments.is_empty(), "split mode must not fall back to other half");

    // Right switches back to New(3), where Enter succeeds.
    rt.key(key(Key::Right));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 3) }));
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments, vec![LineRange::line(0, LineRef::new(Side::New, 3))]);

    // Single-column added file in split mode ignores Left/Right and rejects Old in set_cursor.
    let added = FileDiff::from_texts("new.rs", "", "one\ntwo\n");
    rt.update(|s, _| {
        s.diff.set_files(vec![added]);
        s.diff.set_mode(DiffMode::Split);
        s.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 1) }));
    });
    assert_eq!(rt.state.diff.cursor(), None);
}

#[test]
fn accesskit_active_descendant_selected_state_and_visual_hover_tint() {
    let f = FileDiff::from_texts("main.rs", "fn main() {\n    old();\n}\n", "fn main() {\n    new();\n}\n");
    let custom_hover = Color { r: 0.9, g: 0.2, b: 0.4, a: 0.5 };
    let custom_selected = Color { r: 0.1, g: 0.2, b: 0.6, a: 1.0 };
    let mut app = App::new(DiffState::new(vec![f]));
    app.hover_color = Some(custom_hover);
    app.selected_color = Some(custom_selected);
    let mut rt = mount_app(app, (640.0, 400.0));

    // Before any cursor is set: no activeDescendant, no selected state, "+" hidden at rest.
    let tree = rt.accessibility_json();
    let diff_node = a11y_find(&tree, "diff").expect("diff root");
    assert!(diff_node.get("activeDescendant").is_none());
    assert!(!a11y_has_state(a11y_find(&tree, "df0.n2").unwrap(), "selected"));
    assert_eq!(find_el(&rt, "df0.n2/gutter/plus").opacity, 0.0);

    // Focus and move cursor to added line df0.n2 (row 3: c1, o2, n2).
    focus_diff(&mut rt);
    rt.key(key(Key::Down)); // c1
    rt.key(key(Key::Down)); // o2
    rt.key(shift_key(Key::Down)); // n2, selecting o2..=n2
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let diff_node = a11y_find(&tree, "diff").expect("diff root");
    assert_eq!(diff_node["activeDescendant"], "df0.n2");
    let added_node = a11y_find(&tree, "df0.n2").expect("added line item");
    assert_eq!(added_node["role"], "list-item");
    assert_eq!(added_node["name"], "added line 2:     new();");
    assert!(a11y_has_state(added_node, "selected"));
    assert!(a11y_has_state(a11y_find(&tree, "df0.o2").unwrap(), "selected"));
    assert!(!a11y_has_state(a11y_find(&tree, "df0.c1").unwrap(), "selected"));

    // Cursor row's "+" comment button is visible at rest; non-cursor row's "+" stays hidden.
    assert!((find_el(&rt, "df0.n2/gutter/plus").opacity - 1.0).abs() < 1e-3);
    assert_eq!(find_el(&rt, "df0.c1/gutter/plus").opacity, 0.0);

    // Cursor row paints with the hover tint blended over the row's fill color.
    let expected = rune::theme::with_blend(rt.srgb_blend(), || crate::over(custom_hover, custom_selected));
    assert!(has_fill_color(&rt, expected), "expected hover-tinted selected fill {expected:?}");

    // Annotated row uses `df0.n2/line` so active_descendant still resolves to the listitem node.
    rt.update(|s, _| {
        s.diff.set_annotations(vec![Annotation::new(0, LineRef::new(Side::New, 2), "a1")]);
        s.custom_labels = true;
    });
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor_key().as_deref(), Some("df0.n2/line"));
    let tree = rt.accessibility_json();
    let diff_node = a11y_find(&tree, "diff").expect("diff root");
    assert_eq!(diff_node["activeDescendant"], "line");
    let line_node = a11y_find(a11y_find(&tree, "df0.n2").unwrap(), "line").unwrap();
    assert_eq!(line_node["role"], "list-item");
    assert_eq!(line_node["name"], "ajout 2:     new();");

    // Split mode active_descendant points at the active half ("new" / "old").
    rt.update(|s, _| s.diff.set_mode(DiffMode::Split));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor_key().as_deref(), Some("df0.o2/line/new"));
    let tree = rt.accessibility_json();
    assert_eq!(a11y_find(&tree, "diff").unwrap()["activeDescendant"], "new");
    rt.key(key(Key::Left));
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor_key().as_deref(), Some("df0.o2/line/old"));
    let tree = rt.accessibility_json();
    assert_eq!(a11y_find(&tree, "diff").unwrap()["activeDescendant"], "old");
}

#[test]
fn chrome_toggle_annotation_input_pointer_sync_and_state_lifecycle() {
    let f = FileDiff::from_texts("a.rs", "one\ntwo\nthree\n", "one\nTWO\nthree\n");
    let mut diff = DiffState::new(vec![f]);
    diff.set_annotations(vec![Annotation::new(0, LineRef::new(Side::New, 2), "c1")]);
    let mut app = App::new(diff);
    app.web_focus = true;
    let mut rt = mount_app(app, (640.0, 400.0));

    // Tab 1 -> diff root, Tab 2 -> file toggle button. Space/Enter activate toggle, not diff comment.
    rt.key(key(Key::Tab));
    rt.key(key(Key::Tab));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("toggle"));
    rt.key(text_key(" "));
    settle(&mut rt);
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles, vec![(0, false)]);
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(0));
    assert!(rt.state.comments.is_empty());

    // Pressing Down from file toggle moves cursor AND shifts focus back to diff root so Enter comments.
    rt.key(key(Key::Down));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("diff"));
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments, vec![LineRange::line(0, LineRef::new(Side::New, 1))]);

    // Focused annotation text_input blocks arrow keys, Space, Enter, and Escape.
    rt.update(|_, tx| tx.focus("note-c1", true));
    settle(&mut rt);
    let cursor_before = rt.state.diff.cursor();
    let comments_before = rt.state.comments.len();
    for ev in [key(Key::Down), shift_key(Key::Down), key(Key::Home), key(Key::End), key(Key::Enter), text_key(" ")] {
        rt.key(ev);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.diff.cursor(), cursor_before);
    assert_eq!(rt.state.comments.len(), comments_before);
    assert_eq!(rt.state.note.text, " ");

    // Pointer click on line number syncs cursor so subsequent Shift+Down extends from clicked line.
    let nn = find_el(&rt, "df0.c1/gutter/nn");
    rt.pointer_down(nn.rect[0] + 4.0, nn.rect[1] + 4.0);
    rt.pointer_up(nn.rect[0] + 4.0, nn.rect[1] + 4.0);
    settle(&mut rt);
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    assert_eq!(rt.state.diff.selection(), Some(LineRange::line(0, LineRef::new(Side::New, 1))));
    rt.key(shift_key(Key::Down));
    settle(&mut rt);
    assert_eq!(
        rt.state.diff.selection(),
        Some(LineRange { file: 0, start: LineRef::new(Side::New, 1), end: LineRef::new(Side::Old, 2) })
    );

    // Mode switch preserves cursor; collapsing the file clears cursor.
    rt.update(|s, _| s.diff.set_mode(DiffMode::Split));
    assert_eq!(rt.state.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 2) }));
    rt.update(|s, _| s.diff.set_collapsed(0, true));
    assert_eq!(rt.state.diff.cursor(), None);

    // Empty/collapsed diff ignores all cursor keys cleanly without panicking.
    rt.update(|_, tx| tx.focus("diff", true));
    settle(&mut rt);
    for ev in [key(Key::Down), key(Key::Up), key(Key::Home), key(Key::End), key(Key::PageDown), key(Key::PageUp), key(Key::Enter)] {
        rt.key(ev);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.diff.cursor(), None);

    // Pointer cancel restores the previous cursor cleanly.
    rt.update(|s, _| {
        s.diff.set_collapsed(0, false);
        s.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
        s.diff.press_line(0, LineRef::new(Side::Old, 2), false);
        assert_eq!(s.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::Old, 2) }));
        s.diff.cancel_line();
        assert_eq!(s.diff.cursor(), Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    });

    // DiffState::key backward compat & DiffState::handle_key structured return inside a wrapping stop.
    struct Wrap {
        diff: DiffState,
        use_handle_key: bool,
        last: Option<bool>,
        action: Option<DiffAction>,
    }
    let mut wrap_rt = Runtime::new(
        Wrap {
            diff: DiffState::new(vec![FileDiff::from_texts("w.rs", "a\nb\n", "a\nB\n")]),
            use_handle_key: false,
            last: None,
            action: None,
        },
        |s: &Wrap, _: &mut Cx<Wrap>| {
            el().key("wrap")
                .w_full()
                .h_full()
                .focusable(true)
                .on_key(|s: &mut Wrap, ev: &KeyEvent, tx: &mut Tx| {
                    if s.use_handle_key {
                        let act = s.diff.handle_key(ev, tx);
                        s.action = Some(act);
                        act != DiffAction::Ignored
                    } else {
                        let took = s.diff.key(ev, tx);
                        s.last = Some(took);
                        took
                    }
                })
                .child(DiffView::new(|s: &Wrap| &s.diff, |s: &mut Wrap| &mut s.diff).build(s, &Kit::neutral(true)))
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    wrap_rt.frame(0.0);
    wrap_rt.key(key(Key::Tab));
    wrap_rt.frame(1.0 / 60.0);
    wrap_rt.key(KeyEvent { key: Key::Down, mods: Mods { cmd: true, ..Mods::default() } });
    wrap_rt.frame(1.0 / 60.0);
    assert_eq!(wrap_rt.state.last, Some(false), "Cmd+Down ignored");
    wrap_rt.key(key(Key::Down));
    wrap_rt.frame(1.0 / 60.0);
    assert_eq!(wrap_rt.state.last, Some(true));
    wrap_rt.key(key(Key::Enter));
    wrap_rt.frame(1.0 / 60.0);
    assert_eq!(wrap_rt.state.last, Some(false), "DiffState::key leaves Enter unhandled without callback");
    wrap_rt.state.use_handle_key = true;
    wrap_rt.key(key(Key::Enter));
    wrap_rt.frame(1.0 / 60.0);
    assert_eq!(wrap_rt.state.action, Some(DiffAction::Comment(LineRange::line(0, LineRef::new(Side::New, 1)))));
}