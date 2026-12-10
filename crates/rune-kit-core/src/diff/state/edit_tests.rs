//! Deterministic state and headless runtime tests for DiffView / DiffState in-place editing
//! of a file's new side (#4271).

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, Tx, col};

use super::*;
use crate::Kit;
use crate::diff::edit::Keyed;
use crate::diff::{DiffOptions, FileStatus, parse};
use crate::diff::{DiffEdit, DiffView};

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
