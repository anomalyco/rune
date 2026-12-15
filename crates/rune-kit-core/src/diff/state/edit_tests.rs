//! Deterministic state and headless runtime tests for DiffView / DiffState in-place editing
//! of a file's new side (#4271).

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, Tx, col};

use super::*;
use crate::Kit;
use crate::diff::edit::Keyed;
use crate::diff::{DiffOptions, FileStatus, parse};
use crate::diff::{DiffEdit, DiffLook, DiffView};

fn numbered(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn text_key(ch: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() }
}

fn cmd_key(ch: char, shift: bool) -> KeyEvent {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    KeyEvent { key: Key::Command(ch), mods: Mods { cmd: mac, ctrl: !mac, shift, ..Mods::default() } }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
}

fn find_el<S: 'static>(rt: &Runtime<S>, suffix: &str) -> Option<rune::ElementInfo> {
    let want = format!("/{suffix}");
    rt.elements()
        .into_iter()
        .find(|e| (e.path == suffix || e.path.ends_with(&want)) && !e.exiting)
}

fn sample() -> DiffState {
    let old = numbered(100);
    let new = old.replace("line 50\n", "line fifty\n");
    DiffState::new(vec![
        FileDiff::from_texts("a.txt", &old, &new),
        FileDiff::from_texts("b.txt", "b\n", "b!\n"),
    ])
}

fn caret_row(s: &DiffState, file: usize) -> Row {
    let key = format!("df{file}.edit");
    let r = s
        .keys
        .iter()
        .position(|k| k.format_buf().as_str() == key)
        .unwrap_or_else(|| panic!("missing edit key {key}"));
    s.rows[r]
}

struct App {
    diff: DiffState,
    look: Option<DiffLook>,
    focusable: bool,
    with_on_edit: bool,
    stop_on_escape: bool,
    cancel_on_escape: bool,
    stop_on_change: bool,
    events: Vec<(usize, DiffEdit, Option<String>)>,
    comments: Vec<LineRange>,
}

impl App {
    fn new(diff: DiffState) -> Self {
        Self {
            diff,
            look: None,
            focusable: false,
            with_on_edit: true,
            stop_on_escape: false,
            cancel_on_escape: false,
            stop_on_change: false,
            events: Vec::new(),
            comments: Vec::new(),
        }
    }
}

fn app_view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut dv = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .focusable(s.focusable)
        .on_comment(|s: &mut App, range, _| s.comments.push(range));
    if let Some(look) = s.look {
        dv = dv.look(look);
    }
    if s.with_on_edit {
        dv = dv.on_edit(|s: &mut App, file, ev, _| {
            let text = s.diff.edit_text();
            s.events.push((file, ev, text));
            match ev {
                DiffEdit::Escape if s.cancel_on_escape => {
                    assert!(s.diff.cancel_edit());
                }
                DiffEdit::Escape if s.stop_on_escape => s.diff.stop_edit(),
                DiffEdit::Changed if s.stop_on_change => s.diff.stop_edit(),
                _ => {}
            }
        });
    }
    col().w_full().h_full().child(dv.build(s, &k))
}

fn mount(app: App, size: (f32, f32)) -> Runtime<App> {
    let mut rt = Runtime::new(app, app_view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

#[test]
fn start_edit_opens_ranges_recomputes_diff_and_stop_edit_commits() {
    let mut s = sample();
    assert!(s.can_edit(0));
    assert!(s.can_edit(1));
    assert!(!s.can_edit(2));
    assert!(s.rows.iter().any(|r| matches!(r, Row::Gap { f: 0, .. })));

    assert!(s.start_edit(0, 10, DiffOptions::new()));
    assert_eq!(s.editing(), Some(0));
    assert_eq!(s.edit_line(), Some(LineRef::new(Side::New, 10)));
    assert_eq!(s.edit_key().as_deref(), Some("df0.edit"));
    assert!(!s.rows.iter().any(|r| matches!(r, Row::Gap { f: 0, .. })));
    assert!(matches!(caret_row(&s, 0), Row::Ctx { new: 10, .. }));

    // Typing turns the context line into an added line while keeping its stable row key.
    let mut tx = Tx::default();
    s.edit_field_opt().unwrap().insert("x");
    assert_eq!(s.edit_input(&mut tx), Some(0));
    let expected = numbered(100)
        .replace("line 10\n", "xline 10\n")
        .replace("line 50\n", "line fifty\n");
    assert_eq!(s.edit_text().as_deref(), Some(expected.as_str()));
    let r = caret_row(&s, 0);
    assert_eq!(s.row_line(r, Side::New), Some(10));
    assert_eq!(s.row_line(r, Side::Old), None);
    assert_eq!((s.files()[0].additions(), s.files()[0].deletions()), (2, 2));

    // Down moves the active edit row to line 11.
    assert_eq!(s.edit_typed(&key(Key::Down), &mut tx), Keyed::Moved);
    assert_eq!(s.edit_line(), Some(LineRef::new(Side::New, 11)));
    assert_eq!(s.row_line(caret_row(&s, 0), Side::New), Some(11));

    // stop_edit keeps the edited diff in place and clears the fallible field lens.
    s.stop_edit();
    assert_eq!(s.editing(), None);
    assert!(s.edit_text().is_none());
    assert!(s.edit_line().is_none());
    assert!(s.edit_key().is_none());
    assert!(s.edit_field_opt().is_none());
    assert!(!s.keys.iter().any(|k| k.format_buf().as_str().ends_with(".edit")));
    assert_eq!(s.files()[0].text(Side::New), Some(expected.as_str()));
}

#[test]
fn cancel_edit_reverts_new_text_and_diff() {
    let mut s = DiffState::new(vec![FileDiff::from_texts("a.rs", "one\ntwo\n", "one\ntwo\n")]);
    assert!(!s.cancel_edit());
    assert!(s.start_edit(0, 2, DiffOptions::new()));
    let mut tx = Tx::default();
    s.edit_field_opt().unwrap().insert("edited ");
    assert_eq!(s.edit_input(&mut tx), Some(0));
    assert_eq!(s.files()[0].additions(), 1);

    assert!(s.cancel_edit());
    assert_eq!(s.editing(), None);
    assert!(s.edit_field_opt().is_none());
    assert_eq!(s.files()[0].text(Side::New), Some("one\ntwo\n"));
    assert_eq!(s.files()[0].hunks.len(), 0);
    // Zero-hunk file returns to Row::Note once editing ends.
    assert!(s.rows.iter().any(|r| matches!(r, Row::Note(0))));
}

#[test]
fn refuses_deleted_binary_patch_and_oob_without_disturbing_active_edit() {
    let editable = FileDiff::from_texts("ok.rs", "a\n", "b\n");
    let deleted = FileDiff::between(Some("gone.rs".into()), None, "x\n", "");
    let emptied = FileDiff::from_texts("empty.rs", "x\n", "");
    let mut binary = FileDiff::from_texts("img.png", "a", "b");
    binary.binary = true;
    let patch = parse("--- a/p.rs\n+++ b/p.rs\n@@ -1 +1 @@\n-old\n+new\n").pop().unwrap();

    let mut s = DiffState::new(vec![editable, deleted, emptied, binary, patch]);
    assert!(s.can_edit(0));
    for idx in [1, 2, 3, 4, 99] {
        assert!(!s.can_edit(idx), "file {idx} must not be editable");
        assert!(!s.start_edit(idx, 1, DiffOptions::new()));
        assert_eq!(s.editing(), None);
    }

    assert!(s.start_edit(0, 1, DiffOptions::new()));
    // Refusing an invalid target leaves the current edit session intact.
    assert!(!s.start_edit(1, 1, DiffOptions::new()));
    assert!(!s.edit_places(1));
    assert!(!s.edit_places(2));
    assert!(!s.edit_places(3));
    assert!(!s.edit_places(4));
    assert_eq!(s.editing(), Some(0));
}

#[test]
fn zero_hunk_file_stays_visible_while_editing_and_on_undo_back_to_clean() {
    let mut s = DiffState::new(vec![FileDiff::from_texts("same.rs", "alpha\nbeta\n", "alpha\nbeta\n")]);
    // Read-only unchanged file renders Row::Note.
    assert!(s.rows.iter().any(|r| matches!(r, Row::Note(0))));

    assert!(s.start_edit(0, 2, DiffOptions::new()));
    assert!(!s.rows.iter().any(|r| matches!(r, Row::Note(0))));
    assert!(matches!(caret_row(&s, 0), Row::Ctx { f: 0, old: 2, new: 2 }));
    assert!(s.file_code_width(0, TextStyle::new(13.0, 400.0)) > 0.0);

    // Edit then undo back to 0 hunks: the editable row stays mounted, not collapsed to Note.
    let mut tx = Tx::default();
    s.edit_field_opt().unwrap().insert("!");
    assert_eq!(s.edit_input(&mut tx), Some(0));
    assert_eq!(s.files()[0].hunks.len(), 1);
    assert_eq!(s.edit_typed(&cmd_key('z', false), &mut tx), Keyed::Changed);
    assert_eq!(s.files()[0].hunks.len(), 0);
    assert!(!s.rows.iter().any(|r| matches!(r, Row::Note(0))));
    assert!(matches!(caret_row(&s, 0), Row::Ctx { f: 0, old: 2, new: 2 }));

    s.stop_edit();
    assert!(s.rows.iter().any(|r| matches!(r, Row::Note(0))));
}

#[test]
fn emptying_file_or_breaking_without_final_newline_keeps_edit_tail_row() {
    // Emptying a single-line modified file in split mode keeps both columns and an EditTail row.
    let mut s = DiffState::new(vec![FileDiff::from_texts("one.txt", "hello", "hello")]);
    s.set_mode(DiffMode::Split);
    assert!(s.start_edit(0, 1, DiffOptions::new()));
    s.edit_field_opt().unwrap().clear();
    let mut tx = Tx::default();
    assert_eq!(s.edit_input(&mut tx), Some(0));
    assert_eq!(s.edit_text().as_deref(), Some(""));
    assert_eq!(s.single_column(0), None, "split mode must not collapse to old-only while editing");
    assert_eq!(caret_row(&s, 0), Row::EditTail { f: 0, new: 1 });

    // Breaking a file without a trailing newline keeps line 2 addressable via EditTail.
    let mut s2 = DiffState::new(vec![FileDiff::from_texts("noeof.txt", "a\n", "a")]);
    assert!(s2.start_edit(0, 1, DiffOptions::new()));
    s2.edit_field_opt().unwrap().set_caret(1);
    assert_eq!(s2.edit_typed(&key(Key::Enter), &mut tx), Keyed::Changed);
    assert_eq!(s2.edit_line(), Some(LineRef::new(Side::New, 2)));
    assert_eq!(caret_row(&s2, 0), Row::EditTail { f: 0, new: 2 });
}

#[test]
fn preserves_diff_options_and_invalidates_only_new_side_highlight_chunks() {
    let opts = DiffOptions::new().context(1).ignore_edge_whitespace(true);
    let mut s = DiffState::new(vec![FileDiff::from_texts_with("a.rs", "fn a() {}\n", "fn a() {}\n", opts)]);
    // Populate both Old and New highlight chunks for file 0.
    assert!(!s.highlights(0, Side::Old, 1).is_empty());
    assert!(!s.highlights(0, Side::New, 1).is_empty());
    assert!(s.chunks.borrow().contains(&(0, Side::Old, 0)));
    assert!(s.chunks.borrow().contains(&(0, Side::New, 0)));

    assert!(s.start_edit(0, 1, opts));
    let mut tx = Tx::default();
    s.edit_field_opt().unwrap().set_caret(0);
    s.edit_field_opt().unwrap().insert("   ");
    assert_eq!(s.edit_input(&mut tx), Some(0));
    // Leading whitespace ignored under `opts`, so hunks stay empty while text updated.
    assert_eq!(s.edit_text().as_deref(), Some("   fn a() {}\n"));
    assert_eq!(s.files()[0].hunks.len(), 0);
    assert!(s.chunks.borrow().contains(&(0, Side::Old, 0)), "old-side chunks remain cached");
    assert!(!s.chunks.borrow().contains(&(0, Side::New, 0)), "new-side chunks invalidated");
}

#[test]
fn set_files_reload_keeps_edit_only_when_new_text_matches() {
    let mut s = sample();
    assert!(s.start_edit(0, 1, DiffOptions::new()));
    s.edit_field_opt().unwrap().insert("x");
    assert_eq!(s.edit_input(&mut Tx::default()), Some(0));
    let saved_text = s.edit_text().unwrap();

    // Reloaded after save with files reordered: edit follows to index 1.
    s.set_files(vec![
        FileDiff::from_texts("b.txt", "b\n", "b!\n"),
        FileDiff::from_texts("a.txt", &numbered(100), &saved_text),
    ]);
    assert_eq!(s.editing(), Some(1));
    assert_eq!(s.edit_text().as_deref(), Some(saved_text.as_str()));

    // External disk edit changes text: editing stops cleanly.
    s.set_files(vec![FileDiff::from_texts("a.txt", &numbered(100), "changed on disk\n")]);
    assert_eq!(s.editing(), None);
    assert!(s.edit_field_opt().is_none());
}

#[test]
fn headless_unified_readonly_defaults_and_keyboard_cursor_unchanged() {
    let diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\nkeep\n", "new\nkeep\n")]);
    let mut app = App::new(diff);
    app.focusable = true;
    app.with_on_edit = false;
    let mut rt = mount(app, (640.0, 320.0));

    // Read-only default has no inline text field.
    assert!(find_el(&rt, "field").is_none());
    assert_eq!(rt.state.diff.editing(), None);

    // #4605 keyboard cursor & commenting work cleanly when not editing.
    rt.key(key(Key::Tab));
    settle(&mut rt);
    rt.key(key(Key::Down));
    settle(&mut rt);
    assert!(rt.state.diff.cursor().is_some());
    rt.key(key(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.comments.len(), 1);
}

#[test]
fn headless_unified_edit_typing_callbacks_cross_file_click_and_escape() {
    let diff = DiffState::new(vec![
        FileDiff::from_texts("a.rs", "old\nkeep\n", "new\nkeep\n"),
        FileDiff::from_texts("b.rs", "one\n", "two\n"),
    ]);
    let mut app = App::new(diff);
    app.stop_on_escape = false;
    let mut rt = mount(app, (640.0, 400.0));

    // Enter edit mode on file 0, line 1 ("new").
    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    settle(&mut rt);
    assert!(find_el(&rt, "df0.edit/code/field").is_some());

    // Clicking a deleted old-side-only row must NOT move the edit caret away from line 1.
    let del_code = find_el(&rt, "df0.o1/code").expect("removed row code cell");
    rt.pointer_down(del_code.rect[0] + 14.0, del_code.rect[1] + 6.0);
    rt.pointer_up(del_code.rect[0] + 14.0, del_code.rect[1] + 6.0);
    settle(&mut rt);
    assert_eq!(rt.state.diff.editing(), Some(0));
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 1)));

    // Type inside the active field via headless keyboard input.
    let field = find_el(&rt, "df0.edit/code/field").expect("edit field");
    rt.pointer_down(field.rect[0] + 2.0, field.rect[1] + 6.0);
    rt.pointer_up(field.rect[0] + 2.0, field.rect[1] + 6.0);
    settle(&mut rt);
    rt.key(text_key("Z"));
    settle(&mut rt);
    assert_eq!(rt.state.diff.edit_text().as_deref(), Some("Znew\nkeep\n"));
    assert_eq!(rt.state.events.last(), Some(&(0, DiffEdit::Changed, Some("Znew\nkeep\n".into()))));

    // Clicking a new-side line in file 1 emits Left (with file 0's text) then Started (file 1's text).
    let b_code = find_el(&rt, "df1.n1/code").expect("file 1 new line code");
    rt.pointer_down(b_code.rect[0] + 14.0, b_code.rect[1] + 6.0);
    rt.pointer_up(b_code.rect[0] + 14.0, b_code.rect[1] + 6.0);
    settle(&mut rt);
    assert_eq!(rt.state.diff.editing(), Some(1));
    let n = rt.state.events.len();
    assert_eq!(rt.state.events[n - 2], (0, DiffEdit::Left, Some("Znew\nkeep\n".into())));
    assert_eq!(rt.state.events[n - 1], (1, DiffEdit::Started, Some("two\n".into())));

    // Escape with an on_edit handler notifies the app without stopping automatically.
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert_eq!(rt.state.events.last().map(|(f, e, _)| (*f, *e)), Some((1, DiffEdit::Escape)));
    assert_eq!(rt.state.diff.editing(), Some(1));

    // With cancel_on_escape enabled, Escape reverts file 1's edits cleanly.
    rt.key(text_key("X"));
    settle(&mut rt);
    assert_eq!(rt.state.diff.edit_text().as_deref(), Some("Xtwo\n"));
    rt.state.cancel_on_escape = true;
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert_eq!(rt.state.diff.editing(), None);
    assert_eq!(rt.state.diff.files()[1].text(Side::New), Some("two\n"));
    assert!(find_el(&rt, "field").is_none());
}

#[test]
fn headless_escape_without_handler_stops_edit_and_keeps_changes() {
    let diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", "new\n")]);
    let mut app = App::new(diff);
    app.with_on_edit = false;
    let mut rt = mount(app, (640.0, 240.0));

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    settle(&mut rt);
    rt.key(text_key("!"));
    settle(&mut rt);
    assert_eq!(rt.state.diff.edit_text().as_deref(), Some("!new\n"));

    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert_eq!(rt.state.diff.editing(), None);
    assert_eq!(rt.state.diff.files()[0].text(Side::New), Some("!new\n"));
}

#[test]
fn headless_split_mode_edits_new_side_only_and_supports_added_single_column() {
    let mut diff = DiffState::new(vec![
        FileDiff::from_texts("mod.rs", "old1\nctx\n", "new1\nctx\n"),
        FileDiff::between(None, Some("add.rs".into()), "", "added\n"),
    ]);
    diff.set_mode(DiffMode::Split);
    let mut rt = mount(App::new(diff), (800.0, 360.0));

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    settle(&mut rt);
    // In split mode, only the new half hosts `field`; the old half stays read-only.
    assert!(find_el(&rt, "df0.edit/new/code/field").is_some());
    assert!(find_el(&rt, "df0.edit/old/code/field").is_none());

    // Clicking the old half of context line 2 does NOT move the edit caret.
    let old_ctx = find_el(&rt, "df0.c2/old/code").expect("old context cell");
    rt.pointer_down(old_ctx.rect[0] + 14.0, old_ctx.rect[1] + 6.0);
    rt.pointer_up(old_ctx.rect[0] + 14.0, old_ctx.rect[1] + 6.0);
    settle(&mut rt);
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 1)));

    // Clicking the new half of context line 2 moves the caret to line 2.
    let new_ctx = find_el(&rt, "df0.c2/new/code").expect("new context cell");
    rt.pointer_down(new_ctx.rect[0] + 14.0, new_ctx.rect[1] + 6.0);
    rt.pointer_up(new_ctx.rect[0] + 14.0, new_ctx.rect[1] + 6.0);
    settle(&mut rt);
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));

    // Single-column added file is also editable in split mode.
    rt.update(|s, _| {
        assert_eq!(s.diff.single_column(1), Some(Side::New));
        assert!(s.diff.start_edit(1, 1, DiffOptions::new()));
    });
    settle(&mut rt);
    assert!(find_el(&rt, "df1.edit/new/code/field").is_some());
    assert_eq!(rt.state.diff.files()[1].status, FileStatus::Added);
}

#[test]
fn headless_on_edit_opt_drops_stale_events_after_exiting_edit_mode() {
    let diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", "new\n")]);
    let mut app = App::new(diff);
    app.stop_on_change = true;
    let mut rt = mount(app, (640.0, 240.0));

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    settle(&mut rt);

    // Typing triggers `on_edit(Changed)`, which calls `stop_edit()` immediately inside the hook.
    // Sending another key & paste before the next frame must drop cleanly via `on_edit_opt`!
    rt.key(text_key("A"));
    rt.key(text_key("B"));
    rt.paste("more\nlines");
    settle(&mut rt);

    assert_eq!(rt.state.diff.editing(), None);
    assert_eq!(rt.state.diff.files()[0].text(Side::New), Some("Anew\n"));
    assert!(find_el(&rt, "field").is_none());
}

fn assert_no_exiting<S: 'static>(rt: &Runtime<S>, step: &str) {
    let ghosts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.exiting)
        .map(|e| e.path)
        .collect();
    assert!(ghosts.is_empty(), "expected zero exiting ghost rows on {step}, found {ghosts:?}");
}

#[test]
fn headless_wrapped_unified_edit_wraps_grows_same_frame_without_ghosts() {
    let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
    let text = format!("{long}\nsecond line\nthird line\n");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("wrap.txt", &text, &text)]);
    diff.set_wrap(true);
    let mut rt = mount(App::new(diff), (320.0, 360.0));
    let line_h = LINE_H;

    // Entering edit mode lands immediately with a multi-line wrapped field and zero ghost rows.
    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified start_edit");
    assert!(!rt.state.diff.edit_field_ref().unwrap().is_single_line());

    let field_before = find_el(&rt, "df0.edit/code/field").expect("wrapped edit field");
    let row_before = find_el(&rt, "df0.edit").expect("edit row");
    let next_before = find_el(&rt, "df0.c2").expect("row below edit");
    assert!(
        field_before.rect[3] >= 2.0 * line_h - 0.5,
        "expected wrapped multi-line field, got height {}",
        field_before.rect[3],
    );
    assert!(
        next_before.rect[1] >= row_before.rect[1] + row_before.rect[3] - 0.5,
        "row below overlaps wrapped edit row: next_y={} edit_bottom={}",
        next_before.rect[1],
        row_before.rect[1] + row_before.rect[3],
    );

    // Focus the field and type enough words to force another wrapped visual line; the row height
    // and row below must update on the very same frame with zero fading ghosts.
    rt.pointer_down(field_before.rect[0] + 2.0, field_before.rect[1] + 6.0);
    rt.pointer_up(field_before.rect[0] + 2.0, field_before.rect[1] + 6.0);
    rt.frame(0.0);
    for chunk in [" extra_word_one", " extra_word_two", " extra_word_three", " extra_word_four"] {
        rt.key(text_key(chunk));
        rt.frame(0.0);
        assert_no_exiting(&rt, "unified typing");
    }
    let field_after = find_el(&rt, "df0.edit/code/field").expect("wrapped edit field after typing");
    let row_after = find_el(&rt, "df0.edit").expect("edit row after typing");
    let next_after = find_el(&rt, "df0.c2").expect("row below after typing");
    assert!(
        field_after.rect[3] >= field_before.rect[3] + line_h - 1.0,
        "typing should grow wrapped field height: before={} after={}",
        field_before.rect[3],
        field_after.rect[3],
    );
    assert!(
        next_after.rect[1] >= row_after.rect[1] + row_after.rect[3] - 0.5,
        "row below must shift same-frame without overlap: next_y={} edit_bottom={}",
        next_after.rect[1],
        row_after.rect[1] + row_after.rect[3],
    );
    assert!(
        (next_after.rect[1] - next_after.target[1]).abs() < 0.5,
        "row below must land immediately (presented={}, target={})",
        next_after.rect[1],
        next_after.target[1],
    );

    // Enter, Down/Up, stop_edit, and cancel_edit all land without exiting ghosts.
    rt.key(key(Key::Enter));
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified Enter");

    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified Down");

    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified Up");

    rt.update(|s, _| s.diff.stop_edit());
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified stop_edit");
    assert!(rt.state.diff.instant_edit_rows());

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    rt.frame(0.0);
    rt.key(text_key("!"));
    rt.frame(0.0);
    rt.update(|s, _| {
        assert!(s.diff.cancel_edit());
    });
    rt.frame(0.0);
    assert_no_exiting(&rt, "unified cancel_edit");

    // Once a subsequent non-edit state change bumps rev, instant_edit_rows clears so non-edit
    // animations (like gap expand/collapse) stay intact.
    rt.update(|s, _| s.diff.set_wrap(false));
    assert!(!rt.state.diff.instant_edit_rows());
}

#[test]
fn headless_wrapped_split_edit_wraps_grows_same_frame_and_syncs_wrap_toggle() {
    let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
    let text = format!("{long}\nsecond line\n");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("split.txt", &text, &text)]);
    diff.set_mode(DiffMode::Split);
    diff.set_wrap(true);
    let mut rt = mount(App::new(diff), (460.0, 360.0));
    let line_h = LINE_H;

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    rt.frame(0.0);
    assert_no_exiting(&rt, "split start_edit");

    let field_before = find_el(&rt, "df0.edit/new/code/field").expect("split wrapped edit field");
    let row_before = find_el(&rt, "df0.edit").expect("split edit row");
    let next_before = find_el(&rt, "df0.c2").expect("split row below");
    assert!(
        field_before.rect[3] >= 2.0 * line_h - 0.5,
        "split wrapped field should be multi-line, got height {}",
        field_before.rect[3],
    );
    assert!(next_before.rect[1] >= row_before.rect[1] + row_before.rect[3] - 0.5);

    rt.pointer_down(field_before.rect[0] + 2.0, field_before.rect[1] + 6.0);
    rt.pointer_up(field_before.rect[0] + 2.0, field_before.rect[1] + 6.0);
    rt.frame(0.0);
    for chunk in [" more_split_a", " more_split_b", " more_split_c"] {
        rt.key(text_key(chunk));
        rt.frame(0.0);
        assert_no_exiting(&rt, "split typing");
    }
    let field_after = find_el(&rt, "df0.edit/new/code/field").expect("split field after typing");
    let row_after = find_el(&rt, "df0.edit").expect("split row after typing");
    let next_after = find_el(&rt, "df0.c2").expect("split row below after typing");
    assert!(field_after.rect[3] >= field_before.rect[3] + line_h - 1.0);
    assert!(next_after.rect[1] >= row_after.rect[1] + row_after.rect[3] - 0.5);

    // Toggling wrap off and back on syncs single-line mode on the active field immediately.
    rt.update(|s, _| s.diff.set_wrap(false));
    rt.frame(0.0);
    assert!(rt.state.diff.edit_field_ref().unwrap().is_single_line());
    let unwrapped_field = find_el(&rt, "df0.edit/new/code/field").expect("unwrapped split field");
    assert!(unwrapped_field.rect[3] <= line_h + 1.0);

    rt.update(|s, _| s.diff.set_wrap(true));
    rt.frame(0.0);
    assert!(!rt.state.diff.edit_field_ref().unwrap().is_single_line());
    let rewrapped_field = find_el(&rt, "df0.edit/new/code/field").expect("rewrapped split field");
    assert!(rewrapped_field.rect[3] >= 2.0 * line_h - 0.5);
}

#[test]
fn headless_wrapped_up_down_steps_visual_lines_before_crossing_diff_rows() {
    let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi";
    let text = format!("top\n{long}\nbottom\n");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("nav.txt", &text, &text)]);
    diff.set_wrap(true);
    let mut rt = mount(App::new(diff), (300.0, 360.0));

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 2, DiffOptions::new()));
    });
    settle(&mut rt);
    let field = find_el(&rt, "df0.edit/code/field").expect("wrapped field");
    rt.pointer_down(field.rect[0] + 2.0, field.rect[1] + 6.0);
    rt.pointer_up(field.rect[0] + 2.0, field.rect[1] + 6.0);
    rt.update(|s, _| s.diff.edit_field_opt().unwrap().set_caret(2));
    settle(&mut rt);

    let (start_vis, total_vis) = rt.input_visual_line("field").expect("field visual line");
    assert_eq!(start_vis, 0);
    assert!(total_vis >= 2, "expected >= 2 wrapped visual lines, got {total_vis}");

    // Down walks visual lines 0 -> 1 -> ... -> total_vis - 1 while staying on diff line 2.
    for expected_vis in 1..total_vis {
        let prev_focus = rt.state.diff.edit_field_ref().unwrap().focus;
        rt.key(key(Key::Down));
        rt.frame(0.0);
        assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
        assert_eq!(rt.input_visual_line("field").map(|(l, _)| l), Some(expected_vis));
        assert!(rt.state.diff.edit_field_ref().unwrap().focus > prev_focus);
    }

    // One more Down from the bottom visual line crosses to diff line 3.
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 3)));

    // Pressing Up from column 0 of line 3 lands on the last visual line of wrapped line 2
    // without skipping its lower visual lines, then walks upward before crossing to line 1.
    assert_eq!(rt.state.diff.edit_field_ref().unwrap().focus, 0);
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
    let (bottom_vis, total_vis) = rt.input_visual_line("field").expect("field visual line after Up");
    assert_eq!(
        bottom_vis + 1,
        total_vis,
        "Up into wrapped preceding row must land on its last visual line (got {bottom_vis}/{total_vis})",
    );

    for expected_vis in (0..bottom_vis).rev() {
        let prev_focus = rt.state.diff.edit_field_ref().unwrap().focus;
        rt.key(key(Key::Up));
        rt.frame(0.0);
        assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
        assert_eq!(rt.input_visual_line("field").map(|(l, _)| l), Some(expected_vis));
        assert!(rt.state.diff.edit_field_ref().unwrap().focus < prev_focus);
    }

    // One more Up from visual line 0 crosses to diff line 1.
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 1)));
}

#[test]
fn headless_click_to_place_hits_wrapped_second_visual_line_and_proportional_font() {
    // Part A: clicking visual line 2 of another wrapped row places the caret on visual line 2.
    let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
    let text = format!("top\n{long}\n");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("click.txt", &text, &text)]);
    diff.set_wrap(true);
    let mut rt = mount(App::new(diff), (300.0, 360.0));
    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    rt.frame(0.0);

    let code_el = find_el(&rt, "df0.c2/code").expect("wrapped line 2 code cell");
    let avail_w = (code_el.rect[2] - 36.0).max(0.0);
    let k = Kit::neutral(true);
    let mono_font = TextStyle { size: k.text_size(13.0), line_height: k.text_size(LINE_H), ..k.ty.mono };
    let metrics = rune::text::measure_line_metrics_with(
        long,
        mono_font,
        Some(avail_w),
        rune::text::RichLayoutOptions::new().direction(rune::Direction::Ltr),
    );
    assert!(metrics.len() >= 2, "expected line 2 to wrap onto >= 2 visual lines");
    let vis2 = &metrics[1];
    let vis2_text = &long[vis2.range.clone()];
    let target_rel = vis2_text.floor_char_boundary(vis2_text.len() / 2);
    let target_x = rune::text::measure_byte_x_with(
        vis2_text,
        target_rel,
        mono_font,
        rune::text::RichLayoutOptions::default(),
    );
    let click_x = code_el.rect[0] + 12.0 + target_x;
    let click_y = code_el.rect[1] + (vis2.block_min + vis2.block_max) * 0.5;
    rt.pointer_down(click_x, click_y);
    rt.pointer_up(click_x, click_y);
    rt.frame(0.0);
    assert_no_exiting(&rt, "wrapped click-to-place");
    assert_eq!(rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
    let placed = rt.state.diff.edit_field_ref().unwrap().focus;
    assert!(
        placed >= vis2.range.start && placed <= vis2.range.end,
        "caret {placed} must land on visual line 2 ({:?})",
        vis2.range,
    );
    assert!(
        placed.abs_diff(vis2.range.start + target_rel) <= 1,
        "caret {placed} should land near clicked byte {}",
        vis2.range.start + target_rel,
    );

    // Part B: proportional font via DiffLook::code_font places caret using shaped glyph widths.
    let prop_font = TextStyle::new(15.0, 400.0).lh(24.0);
    let line2 = "iiiiiiiiiiiiWWWWWWWWWWWW";
    let prop_text = format!("top\n{line2}\n");
    let prop_diff = DiffState::new(vec![FileDiff::from_texts("prop.txt", &prop_text, &prop_text)]);
    let mut prop_app = App::new(prop_diff);
    prop_app.look = Some(DiffLook::neutral(true).code_font(prop_font));
    let mut prop_rt = mount(prop_app, (640.0, 300.0));
    prop_rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    prop_rt.frame(0.0);

    let ltr_opts = rune::text::RichLayoutOptions::new().direction(rune::Direction::Ltr);
    for want_byte in [12usize, 18usize] {
        prop_rt.update(|s, _| {
            assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
        });
        prop_rt.frame(0.0);
        let code_el = find_el(&prop_rt, "df0.c2/code").expect("proportional line 2 code cell");
        let x_off = rune::text::measure_byte_x_with(line2, want_byte, prop_font, ltr_opts);
        let click_x = code_el.rect[0] + 12.0 + x_off;
        let click_y = code_el.rect[1] + 12.0;
        prop_rt.pointer_down(click_x, click_y);
        prop_rt.pointer_up(click_x, click_y);
        prop_rt.frame(0.0);
        assert_eq!(prop_rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
        let got = prop_rt.state.diff.edit_field_ref().unwrap().focus;
        assert_eq!(got, want_byte, "proportional click at x={x_off} must land at byte {want_byte}");
    }

    // Part C: RTL/bidi line under DiffView's forced LTR direction hits the visually closest
    // char boundary without assuming the left edge (lx <= 0) is byte 0.
    let bidi_line = "שלום";
    let bidi_text = format!("top\n{bidi_line}\n");
    let bidi_diff = DiffState::new(vec![FileDiff::from_texts("bidi.txt", &bidi_text, &bidi_text)]);
    let mut bidi_rt = mount(App::new(bidi_diff), (640.0, 300.0));
    bidi_rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    bidi_rt.frame(0.0);
    let bidi_code = find_el(&bidi_rt, "df0.c2/code").expect("bidi line 2 code cell");
    // Click at the left edge of the text (lx = 0.0).
    bidi_rt.pointer_down(bidi_code.rect[0] + 12.0, bidi_code.rect[1] + 10.0);
    bidi_rt.pointer_up(bidi_code.rect[0] + 12.0, bidi_code.rect[1] + 10.0);
    bidi_rt.frame(0.0);
    assert_eq!(bidi_rt.state.diff.edit_line(), Some(LineRef::new(Side::New, 2)));
    let got_left = bidi_rt.state.diff.edit_field_ref().unwrap().focus;
    let x_got = rune::text::measure_byte_x_with(bidi_line, got_left, mono_font, ltr_opts);
    let mut bounds: Vec<usize> = bidi_line.char_indices().map(|(i, _)| i).collect();
    bounds.push(bidi_line.len());
    let min_x = bounds
        .iter()
        .map(|&b| rune::text::measure_byte_x_with(bidi_line, b, mono_font, ltr_opts))
        .fold(f32::INFINITY, f32::min);
    assert!(
        (x_got - min_x).abs() <= 0.5,
        "left-edge click on RTL line must pick leftmost char boundary (got byte {got_left} at x={x_got}, min_x={min_x})",
    );
    if rune::text::measure_byte_x_with(bidi_line, 0, mono_font, ltr_opts) > min_x + 1.0 {
        assert_ne!(got_left, 0, "left edge of RTL run must not blindly map to byte 0");
    }
}

#[test]
fn headless_wrapped_edit_breaks_long_unbroken_token_without_horizontal_overflow() {
    let token = "super_long_unbroken_identifier_without_any_spaces_or_punctuation_0123456789abcdef";
    let text = format!("{token}\nafter\n");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("long.rs", &text, &text)]);
    diff.set_wrap(true);
    let mut rt = mount(App::new(diff), (300.0, 320.0));

    rt.update(|s, _| {
        assert!(s.diff.start_edit(0, 1, DiffOptions::new()));
    });
    rt.frame(0.0);
    assert_no_exiting(&rt, "long token start_edit");

    let code_el = find_el(&rt, "df0.edit/code").expect("long token code container");
    let field_el = find_el(&rt, "df0.edit/code/field").expect("long token edit field");
    let edit_row = find_el(&rt, "df0.edit").expect("long token edit row");
    let next_row = find_el(&rt, "df0.c2").expect("row below long token");
    assert!(
        field_el.rect[3] >= 2.0 * LINE_H - 0.5,
        "unbroken identifier must wrap across multiple lines, got height {}",
        field_el.rect[3],
    );
    assert!(
        field_el.rect[2] <= code_el.rect[2] - 36.0 + 1.0
            && field_el.rect[0] + field_el.rect[2] <= code_el.rect[0] + code_el.rect[2] + 1.0,
        "wrapped edit field must not overflow horizontally: field={:?} code={:?}",
        field_el.rect,
        code_el.rect,
    );
    assert!(next_row.rect[1] >= edit_row.rect[1] + edit_row.rect[3] - 0.5);
}
