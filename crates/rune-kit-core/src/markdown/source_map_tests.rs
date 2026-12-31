//! Tests for [`MarkdownSourceMap`] covering outer bidi isolate marks, diff fence lines,
//! `InputTransform` replacements (including equal-length and multi-byte UTF-8), and
//! UTF-8 char-boundary safety.

use std::ops::Range;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use crate::markdown::Dialect;
use crate::{InputEdit, InputTransform, Kit, Markdown, MarkdownSourceMap};

struct DocState {
    src: &'static str,
    transform: Option<InputTransform>,
}

fn render_doc(src: &'static str, transform: Option<InputTransform>) -> (Runtime<DocState>, String) {
    fn view(s: &DocState, _: &mut Cx<DocState>) -> El {
        let mut md = Markdown::new(s.src).selectable(true);
        if let Some(t) = &s.transform {
            md = md.input_transform(t.clone());
        }
        col().size(600.0, 800.0).child(md.build(&Kit::neutral(true)).key("md"))
    }
    let mut rt = Runtime::new(DocState { src, transform }, view, (600.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let root = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("md"))
        .expect("markdown root")
        .path;
    (rt, root)
}

fn select_drawn(
    rt: &mut Runtime<DocState>,
    root: &str,
    needle: &str,
    path_contains: Option<&str>,
) -> (String, Range<usize>) {
    let (full_path, at) = rt
        .elements()
        .into_iter()
        .filter(|e| path_contains.is_none_or(|sub| e.path.contains(sub)))
        .find_map(|e| Some((e.path, e.text.as_deref()?.find(needle)?)))
        .unwrap_or_else(|| panic!("missing drawn element for {needle:?} (filter {path_contains:?})"));
    let len = needle.len();
    rt.update(move |_, tx| tx.select_text(full_path, at..at + len));
    rt.frame(1.0 / 60.0);
    let sel = rt.selection().unwrap_or_else(|| panic!("no selection for {needle:?}"));
    let piece = sel.texts().iter().find(|p| p.is_selected()).expect("selected piece");
    assert_eq!(piece.text(), needle);
    let rel = piece
        .path()
        .strip_prefix(root)
        .and_then(|s| s.strip_prefix('/'))
        .expect("path under markdown root")
        .to_owned();
    (rel, piece.range())
}

#[test]
fn inline_code_and_bidi_isolates_map_to_exact_source_bytes() {
    const SRC: &str = "Say `cargo test` then stop";
    let (mut rt, root) = render_doc(SRC, None);
    let map = MarkdownSourceMap::new(SRC);

    let (path, range) = select_drawn(&mut rt, &root, "cargo", None);
    assert_eq!(map.source_range(&path, range), Some(5..10));
    assert_eq!(&SRC[5..10], "cargo");

    let (path, range) = select_drawn(&mut rt, &root, "test", None);
    assert_eq!(map.source_range(&path, range), Some(11..15));
    assert_eq!(&SRC[11..15], "test");

    let (path, range) = select_drawn(&mut rt, &root, "then", None);
    assert_eq!(map.source_range(&path, range), Some(17..21));
    assert_eq!(&SRC[17..21], "then");

    // Multi-byte UTF-8, RTL text, multiple inline-code spans, paths, and table cells.
    const RICH: &str = concat!(
        "שלום `café_1` עולם `日本語` סוף\n\n",
        "פתח src/lib.rs עם --flag כאן\n\n",
        "| ראש `th_code` | עמודה |\n| --- | --- |\n| תא `td_code` | ערך |\n",
    );
    let (mut rt, root) = render_doc(RICH, None);
    let map = MarkdownSourceMap::new(RICH);
    for needle in ["שלום", "café_1", "עולם", "日本語", "סוף", "src/lib.rs", "--flag", "כאן", "th_code", "td_code"] {
        let (path, range) = select_drawn(&mut rt, &root, needle, None);
        let got = map.source_range(&path, range).unwrap_or_else(|| panic!("unmapped {needle:?}"));
        assert_eq!(&RICH[got], needle, "mismatch for {needle:?}");
    }

    // A range covering only an outer LRI isolate mark returns `None`, while including it snaps cleanly.
    let (p_path, p_text) = rt
        .elements()
        .into_iter()
        .find_map(|e| {
            let t = e.text?;
            t.contains("src/lib.rs").then_some((e.path, t))
        })
        .expect("path paragraph");
    let rel = p_path.strip_prefix(&root).and_then(|s| s.strip_prefix('/')).unwrap();
    let at = p_text.find("src/lib.rs").unwrap();
    let end = at + "src/lib.rs".len();
    assert_eq!(&p_text[at - 3..at], "\u{2066}");
    assert_eq!(&p_text[end..end + 3], "\u{2069}");
    assert_eq!(map.source_range(rel, at - 3..at), None);
    let want = map.source_range(rel, at..end).unwrap();
    assert_eq!(map.source_range(rel, at - 3..end + 3), Some(want));
}

#[test]
fn diff_fence_lines_map_relative_to_each_drawn_row() {
    const SRC: &str = "Run `cargo` here.\n\n```\nold\nword\n```\n\n```diff\n-old\n+new\n```";
    let (mut rt, root) = render_doc(SRC, None);
    let map = MarkdownSourceMap::new(SRC);

    let (path, range) = select_drawn(&mut rt, &root, "old", Some("/l0"));
    assert_eq!(map.source_range(&path, range), Some(46..49));
    assert_eq!(&SRC[46..49], "old");

    let (path, range) = select_drawn(&mut rt, &root, "new", Some("/l1"));
    assert_eq!(map.source_range(&path, range), Some(51..54));
    assert_eq!(&SRC[51..54], "new");

    // Out-of-bounds diff row and container path without a row segment return `None`.
    assert_eq!(map.source_range("b2/l9/#0", 0..1), None);
    assert_eq!(map.source_range("b2", 0..1), None);

    // CRLF endings, empty diff row, and multi-byte UTF-8 lines.
    const CRLF: &str = "```diff\r\n-café\r\n\r\n+naïve 日本\r\n```\r\n";
    let (mut rt, root) = render_doc(CRLF, None);
    let map = MarkdownSourceMap::new(CRLF);

    let (path, range) = select_drawn(&mut rt, &root, "café", Some("/l0"));
    let got = map.source_range(&path, range).expect("l0 café");
    assert_eq!(&CRLF[got], "café");

    // Empty row renders a single placeholder space and has no mapped source bytes of its own.
    assert_eq!(map.source_range("b0/l1/#0", 0..1), None);

    let (path, range) = select_drawn(&mut rt, &root, "日本", Some("/l2"));
    let got = map.source_range(&path, range).expect("l2 日本");
    assert_eq!(&CRLF[got], "日本");
}

#[test]
fn input_transform_replacements_map_atomically_including_same_length_and_utf8() {
    const SRC: &str = "First **@abc** and \\*";
    let transform = InputTransform::new(|s| {
        s.match_indices("@abc").map(|(at, m)| InputEdit::new(at..at + m.len(), "Name")).collect()
    });
    let (mut rt, root) = render_doc(SRC, Some(transform.clone()));
    let map = MarkdownSourceMap::new_with_transform(SRC, Dialect::new(), &transform);

    let (path, range) = select_drawn(&mut rt, &root, "am", None);
    assert_eq!(map.source_range(&path, range), Some(8..12));
    assert_eq!(&SRC[8..12], "@abc");

    let (path, range) = select_drawn(&mut rt, &root, "*", None);
    assert_eq!(map.source_range(&path, range), Some(20..21));
    assert_eq!(&SRC[20..21], "*");

    // Same-byte-length replacement with different UTF-8 char boundaries (`@é` = 3 B -> `abc` = 3 B),
    // plus shorter and longer replacements in plain text.
    const UTF8_SRC: &str = "Hi @é and @long and @x!";
    let utf8_tf = InputTransform::new(|s| {
        let mut edits = Vec::new();
        for (from, to) in [("@é", "abc"), ("@long", "Jo"), ("@x", "Zürich")] {
            for (at, m) in s.match_indices(from) {
                edits.push(InputEdit::new(at..at + m.len(), to));
            }
        }
        edits
    });
    let (mut rt, root) = render_doc(UTF8_SRC, Some(utf8_tf.clone()));
    let map = MarkdownSourceMap::new_with_transform(UTF8_SRC, Dialect::new(), &utf8_tf);

    let (path, range) = select_drawn(&mut rt, &root, "b", None);
    let got = map.source_range(&path, range).expect("middle of abc");
    assert_eq!(&UTF8_SRC[got], "@é");

    let (path, range) = select_drawn(&mut rt, &root, "i ab", None);
    let got = map.source_range(&path, range).expect("crossing into replacement");
    assert_eq!(&UTF8_SRC[got], "i @é");

    let (path, range) = select_drawn(&mut rt, &root, "J", None);
    assert_eq!(&UTF8_SRC[map.source_range(&path, range).expect("shorter")], "@long");

    let (path, range) = select_drawn(&mut rt, &root, "üri", None);
    assert_eq!(&UTF8_SRC[map.source_range(&path, range).expect("longer")], "@x");

    // Unaligned interior byte offsets in a linear multi-byte segment snap to valid char boundaries.
    const PLAIN: &str = "café";
    let plain_map = MarkdownSourceMap::new(PLAIN);
    let r = plain_map.source_range("b0", 4..5).expect("mid-char start");
    assert_eq!(&PLAIN[r], "é");
    let r = plain_map.source_range("b0", 3..4).expect("mid-char end");
    assert_eq!(&PLAIN[r], "é");
}

#[test]
fn copy_source_with_uses_source_map_for_inline_code_diff_and_transform() {
    const SRC: &str = "Hi @abc run `cargo test`\n\n```diff\n-old\n+new\n```";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let tf = InputTransform::new(|s| {
            s.match_indices("@abc").map(|(at, m)| InputEdit::new(at..at + m.len(), "Name")).collect()
        });
        col().size(600.0, 800.0).child(
            Markdown::new(SRC)
                .selectable(true)
                .input_transform(tf)
                .copy_source_with(|sel, smap| Some(SRC[smap.selection_range(sel)?].to_owned()))
                .build(&Kit::neutral(true))
                .key("md"),
        )
    }
    let mut rt = Runtime::new((), view, (600.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let cb = rune::clipboard::memory();
    rt.use_clipboard(&cb);

    let copy_needle = |rt: &mut Runtime<()>, needle: &str, filter: Option<&str>| -> String {
        let (path, at) = rt
            .elements()
            .into_iter()
            .filter(|e| filter.is_none_or(|sub| e.path.contains(sub)))
            .find_map(|e| Some((e.path, e.text.as_deref()?.find(needle)?)))
            .unwrap_or_else(|| panic!("missing {needle:?}"));
        let len = needle.len();
        rt.update(move |_, tx| tx.select_text(path, at..at + len));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(1.0 / 60.0);
        cb.text().map(|t| t.to_string()).unwrap_or_default()
    };

    assert_eq!(copy_needle(&mut rt, "am", None), "@abc");
    assert_eq!(copy_needle(&mut rt, "cargo", None), "cargo");
    assert_eq!(copy_needle(&mut rt, "new", Some("/l1")), "new");
}
