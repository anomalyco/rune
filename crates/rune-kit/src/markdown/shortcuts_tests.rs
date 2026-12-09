use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

use super::super::*;
use super::parse_shortcut_caps;

fn assert_caps(raw: &str, want: &[&str]) {
    let got = parse_shortcut_caps(raw);
    let want: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(got.as_deref(), Some(want.as_slice()), "expected {raw:?} -> {want:?}, got {got:?}");
}

fn assert_not_shortcut(raw: &str) {
    assert_eq!(
        parse_shortcut_caps(raw),
        None,
        "expected {raw:?} to stay plain inline code",
    );
}

#[test]
fn parses_symbol_chords_word_chords_sequences_and_standalone_keys() {
    assert_caps("⌘⇧K", &["⌘", "⇧", "K"]);
    assert_caps("⌥⌘K", &["⌥", "⌘", "K"]);
    assert_caps("⌘⏎", &["⌘", "⏎"]);
    assert_caps("⌘,", &["⌘", ","]);
    assert_caps("⌃`", &["⌃", "`"]);
    assert_caps("⌥↑", &["⌥", "↑"]);
    assert_caps("⌘+", &["⌘", "+"]);
    assert_caps("⌘-", &["⌘", "-"]);
    assert_caps("⌘+⇧+K", &["⌘", "⇧", "K"]);

    assert_caps("Ctrl+Shift+P", &["CTRL", "SHIFT", "P"]);
    assert_caps("cmd+k", &["CMD", "K"]);
    assert_caps("Alt+F4", &["ALT", "F4"]);
    assert_caps("Ctrl++", &["CTRL", "+"]);
    assert_caps("Ctrl+-", &["CTRL", "-"]);
    assert_caps("Ctrl+Page Up", &["CTRL", "PAGE UP"]);
    assert_caps("Ctrl-C", &["CTRL", "C"]);
    assert_caps("Cmd-Shift-P", &["CMD", "SHIFT", "P"]);

    assert_caps("⌘ K", &["⌘", "K"]);
    assert_caps("⌥ ⌘ K", &["⌥", "⌘", "K"]);
    assert_caps("Ctrl Shift B", &["CTRL", "SHIFT", "B"]);
    assert_caps("⌘K ⌘S", &["⌘", "K", "⌘", "S"]);
    assert_caps("Ctrl+K Ctrl+C", &["CTRL", "K", "CTRL", "C"]);

    assert_caps("Esc", &["ESC"]);
    assert_caps("esc", &["ESC"]);
    assert_caps("Escape", &["ESCAPE"]);
    assert_caps("Tab", &["TAB"]);
    assert_caps("Enter", &["ENTER"]);
    assert_caps("Return", &["RETURN"]);
    assert_caps("Backspace", &["BACKSPACE"]);
    assert_caps("Delete", &["DELETE"]);
    assert_caps("Del", &["DEL"]);
    assert_caps("Space", &["SPACE"]);
    assert_caps("PgUp", &["PGUP"]);
    assert_caps("PgDn", &["PGDN"]);
    assert_caps("Page Up", &["PAGE UP"]);
    assert_caps("Page Down", &["PAGE DOWN"]);
    assert_caps("Caps Lock", &["CAPS LOCK"]);
    assert_caps("F1", &["F1"]);
    assert_caps("F12", &["F12"]);
    assert_caps("F24", &["F24"]);
    assert_caps("⌘", &["⌘"]);
    assert_caps("⇧", &["⇧"]);
    assert_caps("⏎", &["⏎"]);
    assert_caps("⎋", &["⎋"]);
    assert_caps("↑↓", &["↑", "↓"]);
}

#[test]
fn rejects_mixed_labels_keywords_identifiers_flags_and_single_letters() {
    for raw in [
        "",
        " ",
        "⌘⇧K › Composer chrome",
        "⌘⇧K › Tables",
        "Esc to cancel",
        "return",
        "delete",
        "del",
        "tab",
        "space",
        "super",
        "mod",
        "option",
        "Option",
        "Option<T>",
        "Option A",
        "opt-in",
        "mod-rs",
        "super-fast",
        "shift-left",
        "meta-data",
        "win-arm64",
        "--help",
        "-v",
        "a",
        "K",
        "1",
        "+",
        "f1",
        "F0",
        "F25",
        "src/main.rs",
    ] {
        assert_not_shortcut(raw);
    }
}

#[test]
fn renders_shortcut_only_spans_as_keycaps_keeps_mixed_code_boxes_and_preserves_copy() {
    struct Doc {
        src: &'static str,
        keycaps: bool,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = MarkdownStyle::neutral(true).shortcut_keycaps(s.keycaps);
        col().w(560.0).child(Markdown::new(s.src).selectable(true).render(&style).key("md"))
    }

    let src = "Open `⌘⇧K › Composer chrome` or press `⌥⌘K`, `⌘⏎`, or `Esc`.";
    let mut rt = Runtime::new(Doc { src, keycaps: true }, view, (560.0, 240.0), Env::new(true, 2.0));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    let els = rt.elements();
    let sc0: Vec<&str> = els
        .iter()
        .filter(|e| e.path.contains("/sc0/k"))
        .filter_map(|e| e.text.as_deref())
        .collect();
    let sc1: Vec<&str> = els
        .iter()
        .filter(|e| e.path.contains("/sc1/k"))
        .filter_map(|e| e.text.as_deref())
        .collect();
    let sc2: Vec<&str> = els
        .iter()
        .filter(|e| e.path.contains("/sc2/k"))
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(sc0, vec!["⌥", "⌘", "K"]);
    assert_eq!(sc1, vec!["⌘", "⏎"]);
    assert_eq!(sc2, vec!["ESC"]);
    assert!(
        !els.iter().any(|e| e.path.contains("/sc3")),
        "mixed span `⌘⇧K › Composer chrome` must stay an inline code box, not a 4th shortcut group",
    );

    // Copying the paragraph yields the exact original text with zero padding/isolate leaks or duplication.
    let want = "Open ⌘⇧K › Composer chrome or press ⌥⌘K, ⌘⏎, or Esc.";
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(want));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some(want));

    // Toggling `shortcut_keycaps(false)` removes all keycap boxes and keeps copy identical.
    rt.update(|s, _| s.keycaps = false);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0")),
        "shortcut_keycaps(false) must render plain inline code boxes",
    );
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(want));
}

#[test]
fn standalone_shortcut_paragraph_copies_authored_text() {
    let mut rt = Runtime::new(
        "`⌥⌘K`",
        |src: &&str, _| {
            let style = MarkdownStyle::neutral(true);
            col().w(320.0).child(Markdown::new(*src).selectable(true).render(&style).key("md"))
        },
        (320.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("⌥⌘K"));
}

#[test]
fn streaming_waits_for_closing_backtick_and_links_stay_clickable() {
    struct StreamDoc {
        src: &'static str,
        streaming: bool,
    }
    fn view(s: &StreamDoc, _: &mut Cx<StreamDoc>) -> El {
        let style = MarkdownStyle::neutral(true);
        col().w(480.0).child(Markdown::new(s.src).streaming(s.streaming).render(&style).key("md"))
    }

    // Open trailing code span while streaming: might become `` `⌘⇧K › Composer chrome` ``, so wait.
    let mut rt = Runtime::new(
        StreamDoc { src: "Open `⌘⇧K", streaming: true },
        view,
        (480.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0")));

    // Closed code span while streaming: mounts keycaps immediately.
    rt.update(|s, _| s.src = "Press `⌘⇧K`");
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0/k2")));

    // Linked shortcut spans remain links rather than inert keycaps.
    rt.update(|s, _| {
        s.src = "See [`⌘⇧K`](https://example.com) for details.";
        s.streaming = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0")));
}

#[test]
fn table_columns_fit_shortcut_keycaps_and_find_highlights_attach_key() {
    let table_src = "| Action | Key |\n|---|---|\n| Cancel | `Ctrl+Shift+Backspace` |";
    let mut rt = Runtime::new(
        table_src,
        |src: &&str, _| {
            let matches = find(src, "Ctrl+Shift+Backspace", Case::Insensitive);
            let hl = Highlight::current().key("find-active");
            let items: Vec<(Vec<Range<usize>>, Highlight)> = matches.into_iter().map(|r| (r, hl.clone())).collect();
            let style = MarkdownStyle::neutral(true);
            col().w(520.0).child(Markdown::new(*src).highlights(items).render(&style).key("md"))
        },
        (520.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let Some(active) = els.iter().find(|e| e.key.as_deref() == Some("find-active")) else {
        panic!("find-active on keycap group");
    };
    let Some(cell) = els.iter().find(|e| e.path.ends_with("/r0/c1")) else {
        panic!("shortcut table cell");
    };
    assert!(
        cell.rect[2] >= active.rect[2],
        "table column width ({}) must fit shortcut keycaps ({})",
        cell.rect[2],
        active.rect[2],
    );
}