use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

use super::super::*;
use super::parse_shortcut_strokes;

fn parse_shortcut_caps(raw: &str) -> Option<Vec<String>> {
    parse_shortcut_strokes(raw).map(|s| s.into_iter().flatten().collect())
}

fn assert_caps(raw: &str, want: &[&str]) {
    let got = parse_shortcut_caps(raw);
    let want: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(got.as_deref(), Some(want.as_slice()), "expected {raw:?} -> {want:?}, got {got:?}");
}

fn assert_strokes(raw: &str, want: &[&[&str]]) {
    let got = parse_shortcut_strokes(raw);
    let want: Vec<Vec<String>> = want
        .iter()
        .map(|st| st.iter().map(|s| (*s).to_owned()).collect())
        .collect();
    assert_eq!(got.as_deref(), Some(want.as_slice()), "expected {raw:?} -> {want:?}, got {got:?}");
}

fn assert_not_shortcut(raw: &str) {
    assert_eq!(
        parse_shortcut_strokes(raw),
        None,
        "expected {raw:?} to stay plain inline code",
    );
}

#[test]
fn parses_symbol_chords_word_chords_sequences_and_unambiguous_standalone_keys() {
    assert_caps("⌘⇧K", &["⌘", "⇧", "K"]);
    assert_caps("⌥⌘K", &["⌥", "⌘", "K"]);
    assert_caps("⌘⏎", &["⌘", "⏎"]);
    assert_caps("⌘,", &["⌘", ","]);
    assert_caps("⌃`", &["⌃", "`"]);
    assert_caps("⌥↑", &["⌥", "↑"]);
    assert_caps("⌘+", &["⌘", "+"]);
    assert_caps("⌘-", &["⌘", "-"]);
    assert_caps("⌘+⇧+K", &["⌘", "⇧", "K"]);
    assert_caps("⌘Page Up", &["⌘", "PAGE UP"]);

    assert_caps("Ctrl+Shift+P", &["CTRL", "SHIFT", "P"]);
    assert_caps("Ctrl+C", &["CTRL", "C"]);
    assert_caps("CTRL+C", &["CTRL", "C"]);
    assert_caps("Cmd+K", &["CMD", "K"]);
    assert_caps("Alt+Enter", &["ALT", "ENTER"]);
    assert_caps("Shift+Tab", &["SHIFT", "TAB"]);
    assert_caps("Alt+F4", &["ALT", "F4"]);
    assert_caps("Ctrl+-", &["CTRL", "-"]);
    assert_caps("Ctrl-+", &["CTRL", "+"]);
    assert_caps("Ctrl+Plus", &["CTRL", "+"]);
    assert_caps("Ctrl+Minus", &["CTRL", "-"]);
    assert_caps("Ctrl+Page Up", &["CTRL", "PAGE UP"]);
    assert_caps("Ctrl-Page Up", &["CTRL", "PAGE UP"]);
    assert_caps("Ctrl-Page Down", &["CTRL", "PAGE DOWN"]);
    assert_caps("Ctrl-Caps Lock", &["CTRL", "CAPS LOCK"]);
    assert_caps("Ctrl-C", &["CTRL", "C"]);
    assert_caps("Cmd-Shift-P", &["CMD", "SHIFT", "P"]);
    assert_caps("Option+Enter", &["OPTION", "ENTER"]);
    assert_caps("Option+↑", &["OPTION", "↑"]);
    assert_caps("Option+Cmd+K", &["OPTION", "CMD", "K"]);
    assert_caps("Cmd+Option+I", &["CMD", "OPTION", "I"]);
    assert_caps("Opt+K", &["OPT", "K"]);

    assert_caps("⌘ K", &["⌘", "K"]);
    assert_caps("⌥ ⌘ K", &["⌥", "⌘", "K"]);
    assert_caps("Ctrl Shift B", &["CTRL", "SHIFT", "B"]);
    assert_strokes("⌘K ⌘S", &[&["⌘", "K"], &["⌘", "S"]]);
    assert_strokes("Ctrl+K Ctrl+C", &[&["CTRL", "K"], &["CTRL", "C"]]);

    assert_caps("Esc", &["ESC"]);
    assert_caps("Backspace", &["BACKSPACE"]);
    assert_caps("PgUp", &["PGUP"]);
    assert_caps("PgDn", &["PGDN"]);
    assert_caps("Page Up", &["PAGE UP"]);
    assert_caps("Page Down", &["PAGE DOWN"]);
    assert_caps("Caps Lock", &["CAPS LOCK"]);
    assert_caps("⌘", &["⌘"]);
    assert_caps("⇧", &["⇧"]);
    assert_caps("⌘⇧", &["⌘", "⇧"]);
    assert_caps("⏎", &["⏎"]);
    assert_caps("⎋", &["⎋"]);
}

#[test]
fn rejects_false_positives_verbs_arithmetic_duplicates_and_bad_punctuation() {
    for raw in [
        "",
        " ",
        "⌘⇧K › Composer chrome",
        "⌘⇧K › Tables",
        "Esc to cancel",
        "DELETE",
        "RETURN",
        "TAB",
        "SPACE",
        "ENTER",
        "DEL",
        "ESCAPE",
        "ESC",
        "esc",
        "return",
        "delete",
        "del",
        "tab",
        "space",
        "enter",
        "super",
        "mod",
        "option",
        "Tab",
        "Enter",
        "Return",
        "Delete",
        "Del",
        "Space",
        "Escape",
        "Option",
        "Option<T>",
        "Option A",
        "Option-A",
        "Option+A",
        "Option-1",
        "Option+1",
        "F1",
        "F12",
        "F24",
        "f1",
        "F0",
        "F25",
        "←",
        "→",
        "↑",
        "↓",
        "↖",
        "↘",
        "␣",
        "↑↓",
        "→→→",
        "⌘⌘",
        "⌘⌘⌘",
        "shift++",
        "mod++",
        "opt++",
        "win++",
        "alt++",
        "alt--",
        "cmd--",
        "ctrl--",
        "Ctrl++",
        "Ctrl--",
        "⌘++",
        "mod+1",
        "shift+1",
        "opt+x",
        "win+1",
        "alt-0",
        "alt-1",
        "ctrl-1",
        "cmd-0",
        "cmd+k",
        "command-menu",
        "alt-left",
        "opt-in",
        "mod-rs",
        "super-fast",
        "shift-left",
        "meta-data",
        "win-arm64",
        "Ctrl+Ctrl+C",
        "Ctrl+Control+C",
        "Alt+Opt+K",
        "⌘⌘K",
        "⌘+⌘+K",
        "⌘ ⌘ K",
        "Ctrl+$",
        "Ctrl+_",
        "Ctrl+{",
        "Ctrl+}",
        "--help",
        "-v",
        "a",
        "K",
        "1",
        "+",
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

    let want = "Open ⌘⇧K › Composer chrome or press ⌥⌘K, ⌘⏎, or Esc.";
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(want));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some(want));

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
fn multi_stroke_sequence_renders_wider_gap_between_strokes() {
    let mut rt = Runtime::new(
        "Press `⌘K ⌘S` to open shortcuts.",
        |src: &&str, _| {
            let style = MarkdownStyle::neutral(true);
            col().w(420.0).child(Markdown::new(*src).render(&style).key("md"))
        },
        (420.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let cap = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).expect(k).rect;
    let (k0, k1, k2, k3) = (cap("k0"), cap("k1"), cap("k2"), cap("k3"));
    let intra_a = k1[0] - (k0[0] + k0[2]);
    let inter = k2[0] - (k1[0] + k1[2]);
    let intra_b = k3[0] - (k2[0] + k2[2]);
    assert!((intra_a - intra_b).abs() < 0.5, "intra-stroke gaps should match: {intra_a} vs {intra_b}");
    assert!(inter > intra_a + 2.0, "inter-stroke gap ({inter}) must be noticeably wider than intra-stroke ({intra_a})");
}

#[test]
fn partial_drag_selection_at_inline_box_boundary_preserves_shortcut_text() {
    let src = "Press `⌥⌘K` now";
    let mut rt = Runtime::new(
        src,
        |s: &&str, _| {
            let style = MarkdownStyle::neutral(true);
            col().w(360.0).child(Markdown::new(*s).selectable(true).render(&style).key("md"))
        },
        (360.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.set_text_drag_and_drop(false);
    rt.frame(0.0);
    let els = rt.elements();
    let chip = els.iter().find(|e| e.key.as_deref() == Some("sc0")).expect("sc0").rect;
    let para = els.iter().find(|e| e.text.as_deref().is_some_and(|t| t.contains("Press"))).expect("para").rect;
    let cy = chip[1] + chip[3] * 0.5;

    let drag = |rt: &mut Runtime<&str>, x0: f32, x1: f32| {
        rt.pointer_down(x0, cy);
        rt.pointer_move(x1, cy);
        rt.pointer_up(x1, cy);
        rt.frame(1.0 / 60.0);
        rt.selected_text()
    };

    let from_chip = drag(&mut rt, chip[0] + 2.0, para[0] + para[2] - 1.0);
    assert_eq!(from_chip.as_deref(), Some("⌥⌘K now"));

    let to_chip = drag(&mut rt, para[0] + 1.0, chip[0] + chip[2] - 2.0);
    assert_eq!(to_chip.as_deref(), Some("Press ⌥⌘K"));

    let chip_only = drag(&mut rt, chip[0] + 2.0, chip[0] + chip[2] - 2.0);
    assert_eq!(chip_only.as_deref(), Some("⌥⌘K"));
}

#[test]
fn standalone_shortcut_paragraph_copies_authored_text_and_has_selection_geometry() {
    struct SelState {
        src: &'static str,
        rects: std::rc::Rc<std::cell::RefCell<Vec<[f32; 4]>>>,
    }
    for (src, want) in [("`⌥⌘K`", "⌥⌘K"), ("`Ctrl+Shift+P`", "Ctrl+Shift+P")] {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut rt = Runtime::new(
            SelState { src, rects: seen.clone() },
            |s: &SelState, cx: &mut Cx<SelState>| {
                *s.rects.borrow_mut() = cx.selection_rects();
                let style = MarkdownStyle::neutral(true);
                col().w(320.0).child(Markdown::new(s.src).selectable(true).render(&style).key("md"))
            },
            (320.0, 120.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let chip = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sc0")).expect("sc0").rect;
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);
        assert_eq!(rt.selected_text().as_deref(), Some(want));
        let rects = seen.borrow().clone();
        assert!(!rects.is_empty(), "{src}: selection_rects must be non-empty for shortcut-only selection");
        assert!(
            rects.iter().any(|r| r[2] >= chip[2] - 1.0 && r[3] >= chip[3] - 1.0),
            "{src}: selection_rects {rects:?} should cover keycap chip {chip:?}",
        );
    }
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

    let mut rt = Runtime::new(
        StreamDoc { src: "Open `⌘⇧K", streaming: true },
        view,
        (480.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0")));

    rt.update(|s, _| s.src = "Press `⌘⇧K`");
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0/k2")));

    rt.update(|s, _| {
        s.src = "See [`⌘⇧K`](https://example.com) for details.";
        s.streaming = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.elements().iter().any(|e| !e.exiting && e.path.contains("/sc0")));
}

#[test]
fn table_columns_fit_keycaps_and_find_highlight_reads_resolve_inside_shortcuts() {
    struct FindState {
        src: &'static str,
        read_rect: Option<[f32; 4]>,
        partial_rect: Option<[f32; 4]>,
    }
    let table_src = "| Action | Key |\n|---|---|\n| Cancel | `Ctrl+Shift+Backspace` |";
    let mut rt = Runtime::new(
        FindState { src: table_src, read_rect: None, partial_rect: None },
        |s: &FindState, _| {
            let full = find(s.src, "Ctrl+Shift+Backspace", Case::Insensitive);
            let partial = find(s.src, "Shift", Case::Insensitive);
            let mut items: Vec<(Vec<Range<usize>>, Highlight)> = full
                .into_iter()
                .map(|r| (r, Highlight::current().key("find-active")))
                .collect();
            items.extend(partial.into_iter().map(|r| (r, Highlight::new().key("find-partial"))));
            let style = MarkdownStyle::neutral(true);
            col()
                .key("vp")
                .scroll(rune::ScrollSpec::default())
                .size(520.0, 200.0)
                .child(Markdown::new(s.src).highlights(items).render(&style).key("md"))
        },
        (520.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_highlights_after_layout("vp", ["find-active", "find-partial"], |s: &mut FindState, batch, _| {
            s.read_rect = batch.highlights[0].as_ref().map(|h| h.window_rect);
            s.partial_rect = batch.highlights[1].as_ref().map(|h| h.window_rect);
        });
    });
    rt.frame(1.0 / 60.0);

    let full_rect = rt.state.read_rect.expect("read_highlights_after_layout for full shortcut match");
    let partial_rect = rt.state.partial_rect.expect("read_highlights_after_layout for partial shortcut match");
    assert!(full_rect[2] > 20.0 && full_rect[3] > 10.0, "unexpected full highlight rect: {full_rect:?}");
    assert!((full_rect[2] - partial_rect[2]).abs() < 0.5, "partial match should highlight the full shortcut chip");

    let els = rt.elements();
    let chip = els.iter().find(|e| e.key.as_deref() == Some("sc0")).expect("sc0 chip");
    let mark = els.iter().find(|e| e.role == "mark" && e.key.as_deref() == Some("find-active")).expect("mark element");
    let cell = els.iter().find(|e| e.path.ends_with("/r0/c1")).expect("shortcut table cell");
    assert!((mark.rect[2] - chip.rect[2]).abs() < 0.5, "mark rect must match chip rect");
    assert!(
        cell.rect[2] >= chip.rect[2],
        "table column width ({}) must fit shortcut keycaps ({})",
        cell.rect[2],
        chip.rect[2],
    );
}

#[test]
fn duplicate_highlight_keys_stay_unique_and_active_highlight_beats_passive_regardless_of_order() {
    const ACTIVE_BG: Color = Color { r: 0.95, g: 0.4, b: 0.1, a: 1.0 };
    const PASSIVE_BG: Color = Color { r: 0.2, g: 0.2, b: 0.8, a: 1.0 };
    let src = "Press `⌘K` or `⌘S`.";
    let mut rt = Runtime::new(
        src,
        |s: &&str, _| {
            let k_match = find(s, "⌘K", Case::Sensitive).into_iter().next().unwrap();
            let s_match = find(s, "⌘S", Case::Sensitive).into_iter().next().unwrap();
            let items = vec![
                (k_match.clone(), Highlight::new().bg(ACTIVE_BG).key("shared")),
                (k_match, Highlight::new().bg(PASSIVE_BG)),
                (s_match, Highlight::new().bg(PASSIVE_BG).key("shared")),
            ];
            let style = MarkdownStyle::neutral(true);
            col().w(400.0).child(Markdown::new(*s).highlights(items).render(&style).key("md"))
        },
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("sc0")));
    assert!(els.iter().any(|e| e.key.as_deref() == Some("sc1")));
    let cap0 = els.iter().find(|e| e.path.ends_with("/sc0/k0")).expect("sc0/k0");
    assert_eq!(cap0.fill, ACTIVE_BG, "keyed active highlight must beat later passive highlight");
}

#[test]
fn shortcuts_preserve_strikethrough_and_respect_caller_color() {
    const HEADING_INK: Color = Color { r: 0.1, g: 0.7, b: 0.3, a: 1.0 };
    const TH_INK: Color = Color { r: 0.8, g: 0.2, b: 0.5, a: 1.0 };
    let src = "# Use `⌘K`\n\n~~`⌘S`~~\n\n| `Esc` |\n|---|\n| ok |";
    let mut rt = Runtime::new(
        src,
        |s: &&str, _| {
            let style = MarkdownStyle::neutral(true)
                .heading_color(HEADING_INK)
                .table_header_text(TH_INK);
            col().w(400.0).child(Markdown::new(*s).render(&style).key("md"))
        },
        (400.0, 260.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let heading_cap = els.iter().find(|e| e.text.as_deref() == Some("K")).expect("heading K cap");
    assert_eq!(heading_cap.text_color, Some(HEADING_INK), "heading keycap must inherit heading_color");
    let th_cap = els.iter().find(|e| e.text.as_deref() == Some("ESC")).expect("table head ESC cap");
    assert_eq!(th_cap.text_color, Some(TH_INK), "table header keycap must inherit table_header_text");
    let struck_k = els.iter().find(|e| e.text.as_deref() == Some("S")).expect("struck S cap");
    assert!(struck_k.path.contains("/sc0/k1"));
}

#[test]
fn translucent_highlight_without_fg_preserves_base_ink() {
    const HEADING_INK: Color = Color { r: 0.1, g: 0.7, b: 0.3, a: 1.0 };
    const TH_INK: Color = Color { r: 0.8, g: 0.2, b: 0.5, a: 1.0 };
    const QUOTE_INK: Color = Color { r: 0.2, g: 0.5, b: 0.9, a: 1.0 };
    const CODE_INK: Color = Color { r: 0.9, g: 0.6, b: 0.1, a: 1.0 };
    const OVERRIDE_FG: Color = Color { r: 0.05, g: 0.05, b: 0.05, a: 1.0 };
    const HL_BG: Color = Color { r: 1.0, g: 0.9, b: 0.2, a: 0.35 };

    let src = "# Use `⌘K`\n\n> Press `⌘B`\n\n| `Esc` |\n|---|\n| ok |";
    let mut rt = Runtime::new(
        src,
        |s: &&str, _| {
            let mut items = Vec::new();
            for needle in ["⌘K", "⌘B", "Esc"] {
                items.extend(find(s, needle, Case::Sensitive).into_iter().map(|r| (r, Highlight::new().bg(HL_BG))));
            }
            let style = MarkdownStyle::neutral(true)
                .heading_color(HEADING_INK)
                .table_header_text(TH_INK)
                .quote(QUOTE_INK, 2.0, 12.0, QUOTE_INK);
            col().w(400.0).child(Markdown::new(*s).highlights(items).render(&style).key("md"))
        },
        (400.0, 260.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    assert_eq!(els.iter().find(|e| e.text.as_deref() == Some("K")).unwrap().text_color, Some(HEADING_INK));
    assert_eq!(els.iter().find(|e| e.text.as_deref() == Some("B")).unwrap().text_color, Some(QUOTE_INK));
    assert_eq!(els.iter().find(|e| e.text.as_deref() == Some("ESC")).unwrap().text_color, Some(TH_INK));

    let mut rt_code = Runtime::new(
        src,
        |s: &&str, _| {
            let items: Vec<_> = find(s, "⌘K", Case::Sensitive)
                .into_iter()
                .map(|r| (r, Highlight::new().bg(HL_BG)))
                .collect();
            let style = MarkdownStyle::neutral(true)
                .heading_color(HEADING_INK)
                .inline_code_text(CODE_INK);
            col().w(400.0).child(Markdown::new(*s).highlights(items).render(&style).key("md"))
        },
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt_code.frame(0.0);
    assert_eq!(rt_code.elements().iter().find(|e| e.text.as_deref() == Some("K")).unwrap().text_color, Some(CODE_INK));

    let mut rt_fg = Runtime::new(
        "# Use `⌘K`",
        |s: &&str, _| {
            let items: Vec<_> = find(s, "⌘K", Case::Sensitive)
                .into_iter()
                .map(|r| (r, Highlight::new().bg(HL_BG).fg(OVERRIDE_FG)))
                .collect();
            let style = MarkdownStyle::neutral(true).heading_color(HEADING_INK);
            col().w(400.0).child(Markdown::new(*s).highlights(items).render(&style).key("md"))
        },
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt_fg.frame(0.0);
    assert_eq!(rt_fg.elements().iter().find(|e| e.text.as_deref() == Some("K")).unwrap().text_color, Some(OVERRIDE_FG));
}