//! Headless AccessKit tests for `rune::positioned_text`: `Role::TextRun` geometry,
//! `character_lengths`/`positions`/`widths`, `word_starts`, bounded word-start cache, >255-char
//! line chunk chaining, `caret_browsing` selection publication, `Action::SetTextSelection`,
//! `live_scale`/`view_box`/scroll updates, inline links, and empty/oversized/secure safety.

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Role, TextDirection, TextPosition, TextSelection as AkSel, TreeId};

use super::{WordStartCache, cache_builds_for_test, reset_cache_for_test};
use crate::{
    Cx, Env, Key, KeyEvent, Link, Live, Mods, PositionedText, Runtime, ScrollSpec, col, el,
    positioned_text, text,
};

fn build_lines_page(lines: &[(&str, f32, f32, f32, f32)], trailing_nl_last: bool) -> PositionedText {
    let mut s = String::new();
    let mut rects = Vec::new();
    for (idx, &(line, x0, y, cw, ch)) in lines.iter().enumerate() {
        let mut cx = x0;
        for c in line.chars() {
            s.push(c);
            rects.push([cx, y, cw, ch]);
            cx += cw;
        }
        if idx + 1 < lines.len() || trailing_nl_last {
            s.push('\n');
            rects.push([0.0; 4]);
        }
    }
    PositionedText::new(s, rects).view_box(600.0, 400.0)
}

fn plain_key(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn shift_key(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }
}

fn cmd_key(c: char) -> KeyEvent {
    let mods = if cfg!(target_os = "macos") {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    };
    KeyEvent { key: Key::Command(c), mods }
}

fn assert_selections_on_text_runs(tree: &rune_a11y::TreeUpdate) {
    let role = |id| tree.nodes.iter().find(|(nid, _)| *nid == id).map(|(_, n)| n.role());
    for (_, n) in &tree.nodes {
        if let Some(sel) = n.text_selection() {
            assert_eq!(
                (role(sel.anchor.node), role(sel.focus.node)),
                (Some(Role::TextRun), Some(Role::TextRun)),
                "selection endpoints must reference live Role::TextRun nodes: {sel:?}",
            );
        }
    }
}

#[test]
fn positioned_text_emits_accesskit_text_runs_with_exact_geometry_word_starts_and_links() {
    let page = build_lines_page(
        &[
            ("Alpha beta", 10.0, 20.0, 8.0, 14.0),
            ("caf\u{00e9} \u{1f980}", 10.0, 40.0, 9.0, 14.0),
            ("", 10.0, 60.0, 8.0, 14.0),
            ("See docs", 10.0, 80.0, 8.0, 14.0),
        ],
        false,
    );
    let link_start = page.text().find("docs").unwrap();
    let link_end = link_start + 4;

    let mut rt = Runtime::new(
        (page.clone(), link_start..link_end),
        |s: &(PositionedText, std::ops::Range<usize>), _: &mut Cx<(PositionedText, std::ops::Range<usize>)>| {
            col().size(600.0, 400.0).child(
                positioned_text(&s.0)
                    .key("pdf")
                    .size(600.0, 400.0)
                    .link(Link::new(s.1.clone(), "https://example.com/docs"))
                    .on_link(|_: &mut (PositionedText, std::ops::Range<usize>), _, _| {}),
            )
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("PDF");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial a11y tree");

    let tree = rt.accessibility_tree();
    let (_, pdf) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("pdf")).expect("pdf node");
    assert_eq!(pdf.role(), Role::Label);
    assert_eq!(pdf.value(), Some(page.text()));

    let runs: Vec<_> = pdf
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.role() == Role::TextRun)
        .collect();
    assert_eq!(runs.len(), 4, "4 lines including blank line");

    // Line 0: "Alpha beta\n" at x=10, y=20, w=80, h=14.
    assert_eq!(runs[0].value(), Some("Alpha beta\n"));
    assert_eq!(runs[0].text_direction(), Some(TextDirection::LeftToRight));
    assert_eq!(runs[0].character_lengths(), &[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
    assert_eq!(runs[0].character_positions(), Some(&[0.0, 8.0, 16.0, 24.0, 32.0, 40.0, 48.0, 56.0, 64.0, 72.0, 80.0][..]));
    assert_eq!(runs[0].character_widths(), Some(&[8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 0.0][..]));
    assert!(runs[0].word_starts().contains(&6), "word start at 'beta': {:?}", runs[0].word_starts());
    assert!(!runs[0].word_starts().contains(&10), "trailing newline is not a word start: {:?}", runs[0].word_starts());
    let b0 = runs[0].bounds().expect("line 0 bounds");
    assert_eq!((b0.x0, b0.y0, b0.x1, b0.y1), (10.0, 20.0, 90.0, 34.0));

    // Line 1: multi-byte UTF-8 "café 🦀\n" (c=1, a=1, f=1, é=2, ' '=1, 🦀=4, \n=1).
    assert_eq!(runs[1].value(), Some("caf\u{00e9} \u{1f980}\n"));
    assert_eq!(runs[1].character_lengths(), &[1, 1, 1, 2, 1, 4, 1]);
    assert_eq!(runs[1].character_lengths().iter().map(|&n| n as usize).sum::<usize>(), runs[1].value().unwrap().len());
    assert_eq!(runs[1].word_starts().first().copied(), Some(0), "non-first line starts a word");

    // Line 2: blank line "\n".
    assert_eq!(runs[2].value(), Some("\n"));
    assert_eq!(runs[2].character_lengths(), &[1]);
    assert!(runs[2].word_starts().is_empty());

    // Line 3: "See docs" (no trailing newline).
    assert_eq!(runs[3].value(), Some("See docs"));
    assert_eq!(runs[3].character_lengths(), &[1, 1, 1, 1, 1, 1, 1, 1]);
    assert!(runs[3].word_starts().contains(&0));
    assert!(runs[3].word_starts().contains(&4));

    // Inline link child has spoken label "docs" and exact bounds at x = 10 + 4*8 = 42..74, y = 80..94.
    let links: Vec<_> = pdf
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.role() == Role::Link)
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].label(), Some("docs"));
    assert_eq!(links[0].url(), Some("https://example.com/docs"));
    let lb = links[0].bounds().expect("link bounds");
    assert_eq!((lb.x0, lb.y0, lb.x1, lb.y1), (42.0, 80.0, 74.0, 94.0));
}

#[test]
fn long_line_over_255_chars_splits_into_linked_text_runs_with_exact_word_starts() {
    // 253 'a's + " " (idx 253) + "hello" (starts at idx 254, spans across the 255-char chunk split!).
    // Chunk 0 has chars 0..255 ("aaa...a h"), Chunk 1 has chars 255..259 ("ello") -> mid-word!
    let mut line_mid = "a".repeat(253);
    line_mid.push_str(" hello");
    // Second line: 254 'b's + " " (idx 254) + "world" (starts at idx 255 -> exact word boundary!).
    let mut line_word = "b".repeat(254);
    line_word.push_str(" world");

    let page = build_lines_page(
        &[
            (&line_mid, 0.0, 0.0, 4.0, 12.0),
            (&line_word, 0.0, 20.0, 4.0, 12.0),
        ],
        false,
    );
    let mut rt = Runtime::new(
        page.clone(),
        |p: &PositionedText, _: &mut Cx<PositionedText>| {
            col().size(600.0, 400.0).child(positioned_text(p).key("long").size(600.0, 400.0))
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, long) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("long")).unwrap();
    let runs: Vec<_> = long
        .children()
        .iter()
        .map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).unwrap())
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    assert_eq!(runs.len(), 4, "two >255-char lines split into 2 chunks each");
    for (_, r) in &runs {
        assert!(r.character_lengths().len() <= 255);
        assert_eq!(
            r.character_lengths().iter().map(|&n| n as usize).sum::<usize>(),
            r.value().unwrap().len(),
        );
    }
    // Line 0 chunks are linked via previous_on_line / next_on_line, and chunk 1 ("ello\n") is mid-word.
    assert_eq!(runs[0].1.next_on_line(), Some(runs[1].0));
    assert_eq!(runs[1].1.previous_on_line(), Some(runs[0].0));
    assert_eq!(runs[1].1.next_on_line(), None);
    assert!(!runs[1].1.word_starts().contains(&0), "mid-word chunk split must not add word start at 0: {:?}", runs[1].1.word_starts());

    // Line 1 chunks are linked, and chunk 3 ("world") starts right on a word boundary.
    assert_eq!(runs[2].1.previous_on_line(), None);
    assert_eq!(runs[2].1.next_on_line(), Some(runs[3].0));
    assert_eq!(runs[3].1.previous_on_line(), Some(runs[2].0));
    assert_eq!(runs[3].1.word_starts().first().copied(), Some(0), "word-boundary chunk split adds word start at 0: {:?}", runs[3].1.word_starts());

    // Concatenated run values equal the original text byte-for-byte.
    let joined: String = runs.iter().map(|(_, n)| n.value().unwrap()).collect();
    assert_eq!(joined, page.text());
}

#[test]
fn caret_browsing_selection_publication_and_set_text_selection_across_pages_and_normal_text() {
    struct Doc {
        p1: PositionedText,
        p2: PositionedText,
    }
    let p1 = build_lines_page(&[("Page one", 10.0, 10.0, 10.0, 16.0), ("Second line", 10.0, 32.0, 10.0, 16.0)], false);
    let p2 = build_lines_page(&[("Page two", 10.0, 10.0, 10.0, 16.0)], false);

    let mut rt = Runtime::new(
        Doc { p1, p2 },
        |d: &Doc, _: &mut Cx<Doc>| {
            col()
                .key("doc")
                .label("Document")
                .size(600.0, 300.0)
                .selection_group(true)
                .caret_browsing(true)
                .child(positioned_text(&d.p1).key("p1").size(600.0, 80.0))
                .child(text("Middle note").key("mid").selectable(true))
                .child(positioned_text(&d.p2).key("p2").size(600.0, 80.0))
        },
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    let board = crate::clipboard::memory();
    rt.use_clipboard(&board);
    rt.a11y_activate("Doc");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial tree");

    // Tab focuses doc -> collapsed caret at p1 line 0 char 0.
    rt.key(plain_key(Key::Tab));
    rt.frame(0.0);
    let upd = rt.a11y_update().expect("focus publishes caret");
    let tree = rt.accessibility_tree();
    assert_selections_on_text_runs(&tree);
    let (doc_id, doc_node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    assert_eq!(upd.focus, *doc_id);
    assert!(doc_node.is_read_only());
    assert!(doc_node.supports_action(Ak::SetTextSelection));
    let sel0 = doc_node.text_selection().expect("collapsed caret published");
    assert_eq!(sel0.anchor, sel0.focus);
    assert_eq!(sel0.anchor.character_index, 0);

    // Shift+Right 4 times selects "Page" with 0 commits -> incremental AccessKit update fires.
    let commits_before = rt.core().commit.commits;
    for _ in 0..4 {
        rt.key(shift_key(Key::Right));
        rt.frame(0.0);
    }
    assert_eq!(rt.core().commit.commits, commits_before);
    assert!(rt.a11y_update().is_some(), "selection change triggers AccessKit update");
    let tree1 = rt.accessibility_tree();
    assert_selections_on_text_runs(&tree1);
    let (_, doc1) = tree1.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    let sel1 = doc1.text_selection().expect("extended selection");
    assert_eq!((sel1.anchor.character_index, sel1.focus.character_index), (0, 4));

    // Assistive technology SetTextSelection spans from p1's first TextRun to p2's TextRun.
    let p1_run = tree1.nodes.iter().find(|(_, n)| n.role() == Role::TextRun && n.value() == Some("Page one\n")).unwrap().0;
    let p2_run = tree1.nodes.iter().find(|(_, n)| n.role() == Role::TextRun && n.value() == Some("Page two")).unwrap().0;
    assert!(rt.a11y_action(&ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *doc_id,
        data: Some(ActionData::SetTextSelection(AkSel {
            anchor: TextPosition { node: p1_run, character_index: 5 },
            focus: TextPosition { node: p2_run, character_index: 4 },
        })),
    }));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("one\nSecond line\nMiddle note\nPage"));
    let _ = rt.a11y_update().expect("SetTextSelection updates AccessKit selection");
    let tree2 = rt.accessibility_tree();
    assert_selections_on_text_runs(&tree2);
    let (_, doc2) = tree2.nodes.iter().find(|(_, n)| n.author_id() == Some("doc")).unwrap();
    let sel2 = doc2.text_selection().unwrap();
    assert_eq!(sel2.anchor, TextPosition { node: p1_run, character_index: 5 });
    assert_eq!(sel2.focus, TextPosition { node: p2_run, character_index: 4 });

    // Cmd/Ctrl+C copies the exact reading-order text across positioned and normal nodes.
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    assert_eq!(board.content().unwrap().text(), "one\nSecond line\nMiddle note\nPage");

    // Also verify standalone positioned_text(&p).caret_browsing(true) without selection_group.
    let single_page = build_lines_page(&[("Solo line", 10.0, 10.0, 10.0, 16.0)], false);
    let mut rt_single = Runtime::new(
        single_page,
        |p: &PositionedText, _: &mut Cx<PositionedText>| {
            col().size(400.0, 200.0).child(positioned_text(p).key("solo").size(400.0, 100.0).caret_browsing(true))
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_single.a11y_activate("Solo");
    rt_single.frame(0.0);
    let _ = rt_single.a11y_update();
    // Pointer drag focuses the caret_browsing positioned_text and publishes selection.
    rt_single.pointer_move(25.0, 18.0);
    rt_single.pointer_down(25.0, 18.0);
    rt_single.frame(0.01);
    rt_single.pointer_move(55.0, 18.0);
    rt_single.pointer_up(55.0, 18.0);
    rt_single.frame(0.02);
    let _ = rt_single.a11y_update().expect("drag updates solo selection");
    let stree = rt_single.accessibility_tree();
    assert_selections_on_text_runs(&stree);
    let (_, solo) = stree.nodes.iter().find(|(_, n)| n.author_id() == Some("solo")).unwrap();
    assert!(solo.text_selection().is_some(), "standalone caret_browsing positioned_text publishes selection");
}

#[test]
fn live_scale_view_box_padding_and_scroll_update_text_run_bounds_and_reuse_word_start_cache() {
    reset_cache_for_test();
    struct State {
        page: PositionedText,
        zoom: Live<f32>,
        pad: f32,
        scroll: ScrollSpec,
    }
    let page = build_lines_page(&[("Zoom test", 20.0, 30.0, 10.0, 14.0)], false);
    let zoom = Live::new(1.0);
    let mut rt = Runtime::new(
        State { page, zoom: zoom.clone(), pad: 0.0, scroll: ScrollSpec::default() },
        |s: &State, _: &mut Cx<State>| {
            col().key("sc").size(400.0, 100.0).scroll(s.scroll).child(
                el().size(600.0, 400.0).origin(0.0, 0.0).live_scale(&s.zoom).child(
                    positioned_text(&s.page).key("pdf").w_full().h_full().padding(s.pad),
                ),
            )
        },
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Zoom");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial tree");
    let builds_after_init = cache_builds_for_test();
    assert_eq!(builds_after_init, 1, "first a11y build populates word-start cache once");

    let run_of = |rt: &Runtime<State>| {
        let tree = rt.accessibility_tree();
        tree.nodes.into_iter().find(|(_, n)| n.role() == Role::TextRun).unwrap().1
    };
    let r1 = run_of(&rt);
    let b1 = r1.bounds().unwrap();
    assert_eq!((b1.x0, b1.y0, b1.x1, b1.y1), (20.0, 30.0, 110.0, 44.0));
    assert_eq!(r1.character_widths().unwrap()[0], 10.0);

    // Zero-commit live_scale zoom to 1.5x updates TextRun bounds & widths without rebuilding word starts!
    let commits_before = rt.core().commit.commits;
    zoom.set(1.5);
    rt.frame(0.0);
    assert_eq!(rt.core().commit.commits, commits_before, "live_scale causes 0 commits");
    assert!(rt.a11y_update().is_some(), "live_scale invalidates AccessKit stamp");
    let r2 = run_of(&rt);
    let b2 = r2.bounds().unwrap();
    assert!((b2.x0 - 30.0).abs() < 0.1 && (b2.y0 - 45.0).abs() < 0.1, "scaled origin: {b2:?}");
    assert!((b2.x1 - 165.0).abs() < 0.1 && (b2.y1 - 66.0).abs() < 0.1, "scaled end: {b2:?}");
    assert!((r2.character_widths().unwrap()[0] - 15.0).abs() < 0.1);
    assert_eq!(cache_builds_for_test(), builds_after_init, "live_scale zoom hits word-start cache");

    // Changing padding invalidates a11y_print and updates TextRun bounds cleanly (a11y_check_sent passes).
    zoom.set(1.0);
    rt.update(|s, tx| {
        s.pad = 10.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some(), "padding change emits AccessKit update");
    assert_eq!(cache_builds_for_test(), builds_after_init, "padding change still hits word-start cache");

    // Scrolling updates only the ScrollView transform while TextRun bounds remain in scroll-content space.
    rt.pointer_move(50.0, 50.0);
    rt.wheel(50.0, 50.0, -40.0);
    rt.frame(0.0);
    let _ = rt.a11y_update();
    assert_eq!(cache_builds_for_test(), builds_after_init, "scroll still hits word-start cache");
}

#[test]
fn word_start_cache_bounds_entries_and_bytes_and_skips_oversized() {
    let make = |n_words: usize| {
        let line: String = (0..n_words).map(|i| format!("w{i} ")).collect();
        let rects = vec![[0.0, 0.0, 6.0, 12.0]; line.chars().count()];
        PositionedText::new(line, rects)
    };
    let mut cache = WordStartCache::new(2, 1024);
    let a = make(5);
    let b = make(5);
    let c = make(5);
    let ca: Vec<_> = a.a11y_lines().collect();
    let cb: Vec<_> = b.a11y_lines().collect();
    let cc: Vec<_> = c.a11y_lines().collect();

    let _ = cache.get_or_build(a.id(), a.text(), &ca);
    let _ = cache.get_or_build(a.id(), a.text(), &ca);
    assert_eq!(cache.builds, 1, "second lookup hits cache");
    let _ = cache.get_or_build(b.id(), b.text(), &cb);
    assert_eq!(cache.len(), 2);
    // Third entry evicts oldest (a).
    let _ = cache.get_or_build(c.id(), c.text(), &cc);
    assert_eq!(cache.len(), 2);
    assert!(cache.get(a.id()).is_none(), "oldest evicted by entry cap");
    assert!(cache.get(b.id()).is_some());
    assert!(cache.get(c.id()).is_some());

    // Byte cap: an entry larger than max_bytes is computed but never retained.
    let mut tight = WordStartCache::new(16, 40);
    let big = make(60);
    let cbig: Vec<_> = big.a11y_lines().collect();
    let _ = tight.get_or_build(big.id(), big.text(), &cbig);
    assert_eq!(tight.len(), 0, "oversized entry not retained");
    assert_eq!(tight.bytes(), 0);
}

#[test]
fn empty_oversized_unselectable_and_secure_positioned_text_safety() {
    struct Safety {
        empty: PositionedText,
        plain: PositionedText,
        secret: PositionedText,
        huge: PositionedText,
    }
    let empty = PositionedText::new("", Vec::new());
    let plain = build_lines_page(&[("Unselectable", 0.0, 0.0, 8.0, 12.0)], false);
    let secret = build_lines_page(&[("TOP-SECRET-TOKEN", 0.0, 0.0, 8.0, 12.0)], false);
    let huge_text = "x".repeat(70 * 1024);
    let huge = PositionedText::new(huge_text, vec![[0.0, 0.0, 5.0, 10.0]; 70 * 1024]);

    let mut rt = Runtime::new(
        Safety { empty, plain, secret, huge },
        |s: &Safety, _: &mut Cx<Safety>| {
            col()
                .size(600.0, 400.0)
                .child(positioned_text(&s.empty).key("empty").size(200.0, 40.0).caret_browsing(true))
                .child(positioned_text(&s.plain).key("plain").size(200.0, 40.0).selectable(false))
                .child(positioned_text(&s.secret).key("secret").size(200.0, 40.0).secure())
                .child(positioned_text(&s.huge).key("huge").size(200.0, 40.0))
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Safety");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    // Tabbing into empty caret_browsing positioned_text must not panic or emit dangling TextSelection.
    rt.key(plain_key(Key::Tab));
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let tree = rt.accessibility_tree();
    assert_selections_on_text_runs(&tree);
    let json = rt.accessibility_json().to_string();
    assert!(!json.contains("TOP-SECRET-TOKEN"), "secure positioned_text must never leak: {json}");
    let text_runs = tree.nodes.iter().filter(|(_, n)| n.role() == Role::TextRun).count();
    assert_eq!(text_runs, 0, "empty, unselectable, secure, and >64KB positioned_text emit zero TextRuns");

    let (_, plain_node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("plain")).unwrap();
    assert_eq!(plain_node.value(), Some("Unselectable"), "unselectable positioned_text still exposes its label value");
}

#[test]
fn rtl_positioned_text_publishes_rtl_direction_right_relative_positions_and_clipped_bounds() {
    let rects = vec![
        [130.0, 20.0, 10.0, 14.0], // ש (0..2)
        [120.0, 20.0, 10.0, 14.0], // ל (2..4)
        [110.0, 20.0, 10.0, 14.0], // ו (4..6)
        [100.0, 20.0, 10.0, 14.0], // ם (6..8)
        [0.0; 4],                  // \n (8..9)
        [130.0, 44.0, 10.0, 14.0], // ש (9..11)
    ];
    let page = PositionedText::new("שלום\nש", rects).view_box(200.0, 100.0);

    let mut rt = Runtime::new(
        page,
        |p: &PositionedText, _: &mut Cx<PositionedText>| {
            el().size(200.0, 100.0)
                .child(positioned_text(p).key("rtl-full").absolute(0.0, 0.0).size(200.0, 100.0))
                .child(
                    el().absolute(0.0, 0.0).size(125.0, 100.0).a11y_clip().child(
                        positioned_text(p).key("rtl-clipped").absolute(0.0, 0.0).size(200.0, 100.0),
                    ),
                )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("RTL PDF");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial rtl a11y tree");

    let tree = rt.accessibility_tree();
    let runs_for = |key: &str| {
        let (_, owner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
        owner
            .children()
            .iter()
            .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
            .filter(|n| n.role() == Role::TextRun)
            .collect::<Vec<_>>()
    };

    let full = runs_for("rtl-full");
    assert_eq!(full.len(), 2);
    assert_eq!(full[0].value(), Some("שלום\n"));
    assert_eq!(full[0].text_direction(), Some(TextDirection::RightToLeft));
    let fb0 = full[0].bounds().expect("full line 0 bounds");
    assert_eq!((fb0.x0, fb0.y0, fb0.x1, fb0.y1), (100.0, 20.0, 140.0, 34.0));
    let full_pos = full[0].character_positions().expect("full line 0 positions");
    assert_eq!(full_pos, &[0.0, 10.0, 20.0, 30.0, 40.0]);
    assert!(full_pos.windows(2).all(|w| w[0] <= w[1]), "right-relative positions must be monotonic");
    assert_eq!(full[0].character_widths(), Some(&[10.0, 10.0, 10.0, 10.0, 0.0][..]));

    assert_eq!(full[1].value(), Some("ש"));
    assert_eq!(full[1].text_direction(), Some(TextDirection::RightToLeft));
    assert_eq!(full[1].character_positions(), Some(&[0.0][..]));
    assert_eq!(full[1].character_widths(), Some(&[10.0][..]));

    // Clipped at x=125: right leading edge shifts inward by 15pt, preserving world x for every char.
    let clipped = runs_for("rtl-clipped");
    assert_eq!(clipped.len(), 2);
    assert_eq!(clipped[0].text_direction(), Some(TextDirection::RightToLeft));
    let cb0 = clipped[0].bounds().expect("clipped line 0 bounds");
    assert_eq!((cb0.x0, cb0.y0, cb0.x1, cb0.y1), (100.0, 20.0, 125.0, 34.0));
    let clip_pos = clipped[0].character_positions().expect("clipped line 0 positions");
    assert_eq!(clip_pos, &[-15.0, -5.0, 5.0, 15.0, 25.0]);
    for (&fp, &cp) in full_pos.iter().zip(clip_pos.iter()) {
        assert!(((fb0.x1 - f64::from(fp)) - (cb0.x1 - f64::from(cp))).abs() < 1e-4);
    }
    // Single-char line at x=130..140 is completely outside the x<=125 clip and omits bounds.
    assert_eq!(clipped[1].bounds(), None);
}

#[test]
fn shaped_waiting_indented_pill_and_uncopied_skip_whitespace_word_starts() {
    use super::super::runs;
    use crate::{InlineImage, Pixels, TextStyle};

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    fn runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> Vec<&'a rune_a11y::Node> {
        let (_, owner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
        owner
            .children()
            .iter()
            .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
            .filter(|n| n.role() == Role::TextRun)
            .collect()
    }

    // 1. Shaped indented, blank, and multi-space lines (plus waiting Exact/Fast parity).
    const SAMPLE: &str = "  alpha   beta\n    gamma\n\ndelta";
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(600.0, 200.0)
                .child(text(SAMPLE).key("shaped").selectable(true).font(TextStyle::new(14.0, 400.0).mono()))
                .child(
                    text("a  b")
                        .key("pill")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(1..2, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("icon")),
                )
                .child(
                    text("a  b")
                        .key("pill-ws")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(1..2, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("   ")),
                )
                .child(
                    text("a  b")
                        .key("pill-lead")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(1..2, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label(" icon")),
                )
                .child(text("foo bar baz").key("unc").selectable(true).uncopied(4..7))
        },
        (600.0, 200.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree = rt.accessibility_tree();

    let shaped = runs_for(&tree, "shaped");
    assert_eq!(shaped.len(), 4);
    assert_eq!(shaped[0].word_starts(), &[2, 10], "line 0: {:?}", shaped[0].value());
    assert_eq!(shaped[1].word_starts(), &[4], "indented line 1: {:?}", shaped[1].value());
    assert!(shaped[2].word_starts().is_empty(), "blank line 2: {:?}", shaped[2].value());
    assert!(shaped[3].word_starts().is_empty() || shaped[3].word_starts() == [0]);

    // Labelled pill replaces byte 1 ("aicon b"): preserves image start at 1, skips space at 5, keeps "b" at 6.
    let pill = runs_for(&tree, "pill");
    assert_eq!(pill.len(), 1);
    assert_eq!(pill[0].value(), Some("aicon b"));
    assert_eq!(pill[0].word_starts(), &[1, 6]);

    let pill_ws = runs_for(&tree, "pill-ws");
    assert_eq!(pill_ws[0].value(), Some("a    b"));
    assert_eq!(pill_ws[0].word_starts(), &[5]);

    let pill_lead = runs_for(&tree, "pill-lead");
    assert_eq!(pill_lead[0].value(), Some("a icon b"));
    assert_eq!(pill_lead[0].word_starts(), &[2, 7]);

    // Stripping "bar" leaves "foo  baz": remapped word start at 4 lands on space and is dropped.
    let unc = runs_for(&tree, "unc");
    assert_eq!(unc.len(), 1);
    assert_eq!(unc[0].value(), Some("foo  baz"));
    assert_eq!(unc[0].word_starts(), &[5]);

    // 2. Waiting (deferred by_line) Exact and Fast parity on indented and multi-space lines.
    let doc: String = (0..220).map(|i| format!("  {i:03}   word")).collect::<Vec<_>>().join("\n");
    let mut rt_w = Runtime::with_text(
        doc.clone(),
        |s: &String, _: &mut Cx<String>| {
            col().size(400.0, 120.0).child(
                text(s.as_str()).key("log").selectable(true).font(TextStyle::new(14.0, 400.0).mono()).w(360.0).by_line(),
            )
        },
        (400.0, 120.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt_w.frame(0.0);
    let pl = {
        let n = rt_w.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("log")).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().unwrap() else { panic!() };
        pl.clone()
    };
    assert!(pl.waiting());
    let flow = crate::text::TextFlow::Paragraphs(&pl);
    let exact = runs::lines_with_waiting(flow, &doc, &[], 1.0, [0.0, 0.0], runs::WaitingShape::Exact);
    let fast = runs::lines_with_waiting(flow, &doc, &[], 1.0, [0.0, 0.0], runs::WaitingShape::Fast);
    for (a, b) in exact.iter().zip(&fast) {
        assert_eq!(a.word_starts, b.word_starts);
        assert_eq!(a.word_starts, vec![2, 8]);
    }
}

#[test]
fn chunked_labelled_pills_and_unicode_leading_lines_preserve_word_starts() {
    use super::super::runs;
    use crate::{InlineImage, Pixels, TextStyle};

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    fn runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> Vec<&'a rune_a11y::Node> {
        let (_, owner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
        owner
            .children()
            .iter()
            .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
            .filter(|n| n.role() == Role::TextRun)
            .collect()
    }

    // 1. >255-char line with labelled inline images before and after char 255, plus one at the split.
    struct State {
        two_pills: String,
        split_pill: String,
        page: PositionedText,
    }
    let two_pills = format!("a  {}d  e", "x".repeat(260));
    let split_pill = format!("{}a b", "x".repeat(253));
    let page = build_lines_page(
        &[
            ("ab", 0.0, 0.0, 8.0, 14.0),
            ("\u{2066} cd", 0.0, 20.0, 8.0, 14.0),
            ("\u{202F}ls", 0.0, 40.0, 8.0, 14.0),
            ("\u{2066}cd", 0.0, 60.0, 8.0, 14.0),
        ],
        false,
    );
    let mut rt = Runtime::with_text(
        State { two_pills, split_pill, page },
        |s: &State, _: &mut Cx<State>| {
            col()
                .size(8000.0, 300.0)
                .child(
                    text(s.two_pills.as_str())
                        .key("two")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(1..2, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("icon"))
                        .inline_image(264..265, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("tag")),
                )
                .child(
                    text(s.split_pill.as_str())
                        .key("split")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(254..255, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("tag")),
                )
                .child(
                    text("ab\n\u{2066} cd\n\u{202F}ls\n\u{2066}cd")
                        .key("uni")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0)),
                )
                .child(positioned_text(&s.page).key("pos").size(400.0, 120.0))
        },
        (8000.0, 300.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree = rt.accessibility_tree();

    // "aicon " + "x"*260 + "dtag e": chunk 0 (0..255) keeps 1 and 6; chunk 1 (255..272) keeps 12 and 16.
    let two = runs_for(&tree, "two");
    assert_eq!(two.len(), 2);
    assert_eq!(two[0].word_starts(), &[1, 6]);
    assert_eq!(two[1].word_starts(), &[12, 16]);

    // "x"*253 + "a" + "tag" + "b": split backs up to 254, so chunk 1 starts at "tag" with word_start 0.
    let split = runs_for(&tree, "split");
    assert_eq!(split.len(), 2);
    assert!(split[0].word_starts().is_empty());
    assert_eq!(split[1].value(), Some("tagb"));
    assert_eq!(split[1].word_starts(), &[0]);

    // PositionedText producer omits 0 on U+2066 leading lines and includes 0 on U+202F-joined "ls".
    let pos = runs_for(&tree, "pos");
    assert_eq!(pos.len(), 4);
    assert!(pos[0].word_starts().is_empty());
    assert_eq!(pos[1].word_starts(), &[2]);
    assert_eq!(pos[2].word_starts(), &[0]);
    assert_eq!(pos[3].word_starts(), &[1]);

    // Shaped producer omits 0 on U+2066 leading lines and keeps U+202F-joined "ls" reachable.
    let uni = runs_for(&tree, "uni");
    assert_eq!(uni.len(), 4);
    assert!(!uni[1].word_starts().contains(&0), "U+2066 + space: {:?}", uni[1].word_starts());
    assert_eq!(uni[1].word_starts(), &[2]);
    assert!(uni[2].word_starts() == [0] || uni[2].word_starts().is_empty());
    assert_eq!(uni[3].word_starts(), &[1]);

    // runs::geometry_lines producer matches positioned_text on multi-line U+2066 / U+202F inputs.
    let raw = "ab\n\u{2066} cd\n\u{202F}ls\n\u{2066}cd";
    let mut geo = Vec::new();
    let mut off = 0usize;
    for (idx, part) in raw.split_inclusive('\n').enumerate() {
        let chars = part.chars().count();
        geo.push(crate::el::TextGeometryLine {
            range: off..off + part.len(),
            rect: [0.0, idx as f32 * 16.0, chars as f32 * 8.0, 16.0],
            carets: (0..=chars).map(|k| k as f32 * 8.0).collect(),
        });
        off += part.len();
    }
    let gl = runs::geometry_lines(&geo, raw, [0.0, 0.0], 1.0);
    assert_eq!(gl.len(), 4);
    assert!(gl[0].word_starts.is_empty());
    assert_eq!(gl[1].word_starts, vec![2]);
    assert_eq!(gl[2].word_starts, vec![0]);
    assert_eq!(gl[3].word_starts, vec![1]);
}

#[test]
fn lang_split_of_over_255_char_line_preserves_labelled_pill_word_starts() {
    use crate::{InlineImage, Pixels, TextStyle};

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    fn runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> Vec<&'a rune_a11y::Node> {
        let (_, owner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
        owner
            .children()
            .iter()
            .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
            .filter(|n| n.role() == Role::TextRun)
            .collect()
    }

    struct State {
        adj: String,
        edge: String,
    }
    let adj = format!("{} a  b {}", "x".repeat(199), "y".repeat(66));
    let edge = format!("{}   b {}", "x".repeat(199), "y".repeat(66));
    let mut rt = Runtime::with_text(
        State { adj, edge },
        |s: &State, _: &mut Cx<State>| {
            col()
                .size(8000.0, 200.0)
                .child(
                    text(s.adj.as_str())
                        .key("adj")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .span_lang(0..200, "fr")
                        .inline_image(201..202, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("icon")),
                )
                .child(
                    text(s.edge.as_str())
                        .key("edge")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .span_lang(0..200, "fr")
                        .inline_image(200..201, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("icon")),
                )
        },
        (8000.0, 200.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree = rt.accessibility_tree();

    // >255-char spoken line split at 200 into two <=255-char runs; run 1 ("aicon b yyyy...") keeps 1.
    let adj_runs = runs_for(&tree, "adj");
    assert_eq!(adj_runs.len(), 2);
    assert!(adj_runs[0].character_lengths().len() <= 255);
    assert!(adj_runs[1].character_lengths().len() <= 255);
    assert_eq!(adj_runs[1].word_starts(), &[0, 1, 6, 8]);

    // Split landing right on the labelled pill: run 1 ("icon b yyyy...") starts at 0.
    let edge_runs = runs_for(&tree, "edge");
    assert_eq!(edge_runs.len(), 2);
    assert!(edge_runs[0].character_lengths().len() <= 255);
    assert!(edge_runs[1].character_lengths().len() <= 255);
    assert_eq!(edge_runs[1].word_starts(), &[0, 5, 7]);
}

#[test]
fn producers_skip_punctuation_word_starts_and_leading_punctuation_lines() {
    use super::super::runs;
    use crate::{InlineImage, Pixels, TextStyle};

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    fn runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> Vec<&'a rune_a11y::Node> {
        let (_, owner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
        owner
            .children()
            .iter()
            .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
            .filter(|n| n.role() == Role::TextRun)
            .collect()
    }

    const SAMPLE: &str = "hello, world!\n(alpha)\n---\n, beta";
    let page = build_lines_page(
        &[
            ("hello, world!", 0.0, 0.0, 8.0, 14.0),
            ("(alpha)", 0.0, 20.0, 8.0, 14.0),
            ("---", 0.0, 40.0, 8.0, 14.0),
            (", beta", 0.0, 60.0, 8.0, 14.0),
        ],
        false,
    );
    let mut rt = Runtime::with_text(
        page,
        |p: &PositionedText, _: &mut Cx<PositionedText>| {
            col()
                .size(600.0, 200.0)
                .child(text(SAMPLE).key("shaped").selectable(true).font(TextStyle::new(14.0, 400.0).mono()))
                .child(
                    text("a  b")
                        .key("pill-punct")
                        .selectable(true)
                        .font(TextStyle::new(14.0, 400.0))
                        .inline_image(1..2, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("...")),
                )
                .child(text("foo bar, baz").key("unc-punct").selectable(true).uncopied(4..7))
                .child(positioned_text(p).key("pos").size(400.0, 120.0))
        },
        (600.0, 200.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree = rt.accessibility_tree();

    // Shaped runs skip punctuation stops and omit index 0 on leading-punctuation lines.
    let shaped = runs_for(&tree, "shaped");
    assert_eq!(shaped.len(), 4);
    assert_eq!(shaped[0].word_starts(), &[7], "line 0: {:?}", shaped[0].value());
    assert_eq!(shaped[1].word_starts(), &[1], "line 1: {:?}", shaped[1].value());
    assert!(shaped[2].word_starts().is_empty(), "line 2: {:?}", shaped[2].value());
    assert_eq!(shaped[3].word_starts(), &[2], "line 3: {:?}", shaped[3].value());

    // Punctuation-only inline-image label ("a... b") does not add a stop on "...".
    let pill = runs_for(&tree, "pill-punct");
    assert_eq!(pill[0].value(), Some("a... b"));
    assert_eq!(pill[0].word_starts(), &[5]);

    // Stripping "bar" from "foo bar, baz" leaves "foo , baz": shifted start on "," is dropped.
    let unc = runs_for(&tree, "unc-punct");
    assert_eq!(unc[0].value(), Some("foo , baz"));
    assert_eq!(unc[0].word_starts(), &[6]);

    // PositionedText producer matches shaped on leading and interior punctuation.
    let pos = runs_for(&tree, "pos");
    assert_eq!(pos.len(), 4);
    assert_eq!(pos[0].word_starts(), &[7]);
    assert_eq!(pos[1].word_starts(), &[1]);
    assert!(pos[2].word_starts().is_empty());
    assert_eq!(pos[3].word_starts(), &[2]);

    // Waiting (deferred by_line) Exact and Fast parity on leading/interior punctuation.
    let doc: String = (0..220).map(|i| format!("({i:03}), word!")).collect::<Vec<_>>().join("\n");
    let mut rt_w = Runtime::with_text(
        doc.clone(),
        |s: &String, _: &mut Cx<String>| {
            col().size(400.0, 120.0).child(
                text(s.as_str()).key("log").selectable(true).font(TextStyle::new(14.0, 400.0).mono()).w(360.0).by_line(),
            )
        },
        (400.0, 120.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt_w.frame(0.0);
    let pl = {
        let n = rt_w.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("log")).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().unwrap() else { panic!() };
        pl.clone()
    };
    assert!(pl.waiting());
    let flow = crate::text::TextFlow::Paragraphs(&pl);
    let exact = runs::lines_with_waiting(flow, &doc, &[], 1.0, [0.0, 0.0], runs::WaitingShape::Exact);
    let fast = runs::lines_with_waiting(flow, &doc, &[], 1.0, [0.0, 0.0], runs::WaitingShape::Fast);
    for (a, b) in exact.iter().zip(&fast) {
        assert_eq!(a.word_starts, b.word_starts);
        assert_eq!(a.word_starts, vec![1, 7]);
    }
}
