use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, LinkHandler, LinkSecondaryHandler, Mods, Runtime, Tx, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn task_state_toggle_cycle_and_source_rewrite() {
    assert_eq!(MarkdownTaskState::Open.toggle(), MarkdownTaskState::Done);
    assert_eq!(MarkdownTaskState::Active.toggle(), MarkdownTaskState::Done);
    assert_eq!(MarkdownTaskState::Done.toggle(), MarkdownTaskState::Open);

    assert_eq!(MarkdownTaskState::Open.cycle(), MarkdownTaskState::Active);
    assert_eq!(MarkdownTaskState::Active.cycle(), MarkdownTaskState::Done);
    assert_eq!(MarkdownTaskState::Done.cycle(), MarkdownTaskState::Open);

    let src = "- [ ] ship primitives\n- [X] done\n";
    let toggled = apply_task_toggle(src, 2, MarkdownTaskState::Done).expect("rewrite");
    assert_eq!(toggled, "- [x] ship primitives\n- [X] done\n");
    let cycled = apply_task_toggle(src, 2, MarkdownTaskState::Active).expect("active");
    assert_eq!(cycled, "- [~] ship primitives\n- [X] done\n");
    let reopened = apply_task_toggle(src, 24, MarkdownTaskState::Open).expect("reopen");
    assert_eq!(reopened, "- [ ] ship primitives\n- [ ] done\n");

    // Rejects invalid offsets / non-markers safely.
    assert_eq!(apply_task_toggle(src, 0, MarkdownTaskState::Done), None);
    assert_eq!(apply_task_toggle(src, 999, MarkdownTaskState::Done), None);
}

#[test]
fn highlight_state_cycles_clips_blocks_and_requests_scroll_center() {
    let ranges = find_source_ranges("Hello **World** and world!", "world", false);
    assert_eq!(ranges, vec![8..13, 20..25]);
    assert_eq!(find_source_ranges("Hello World", "world", true), Vec::<Range<usize>>::new());
    assert_eq!(find_source_ranges("abc", "", false), Vec::<Range<usize>>::new());

    let mut hs = MarkdownHighlightState::new();
    hs.set_matches(ranges.into_iter().map(|r| vec![r]).collect());
    assert_eq!(hs.len(), 2);
    assert_eq!(hs.active_index(), Some(0));
    assert_eq!(hs.active_key("md"), Some("md-match-0".into()));

    let blk = hs.block_highlights("md", 0..16);
    assert_eq!(blk.len(), 1);
    assert_eq!(blk[0].key, "md-match-0");
    assert_eq!(blk[0].ranges, vec![8..13]);
    assert!(blk[0].active);

    assert_eq!(hs.next_match(), Some(1));
    assert_eq!(hs.next_match(), Some(0));
    assert_eq!(hs.prev_match(), Some(1));

    let mut tx = Tx::default();
    assert!(hs.scroll_active_into_view(&mut tx, "doc-scroll", "row-0", "md"));
    hs.clear();
    assert!(!hs.scroll_active_into_view(&mut tx, "doc-scroll", "row-0", "md"));
}

#[test]
fn markdown_slots_dispatches_pluggable_slots_and_interactive_tasks() {
    struct App {
        task_state: MarkdownTaskState,
        toggles: Vec<(usize, MarkdownTaskState)>,
        interactive: bool,
    }

    fn build_doc(task_state: MarkdownTaskState) -> MarkdownDocument {
        MarkdownDocument::new(vec![
            MarkdownBlock::Heading {
                level: 2,
                inlines: vec![MarkdownInline::Text { text: "Title".into(), source: 3..8 }],
                id: Some("title".into()),
                source: 0..8,
            },
            MarkdownBlock::CodeBlock {
                language: Some("rust".into()),
                code: "fn main() {}".into(),
                source: 10..30,
            },
            MarkdownBlock::DiagramBlock {
                kind: "mermaid".into(),
                code: "graph TD; A-->B;".into(),
                source: 32..60,
            },
            MarkdownBlock::MathBlock { tex: "E = mc^2".into(), source: 62..78 },
            MarkdownBlock::Paragraph {
                inlines: vec![MarkdownInline::Image {
                    url: "https://example.com/a.png".into(),
                    alt: "Diagram".into(),
                    title: None,
                    source: 80..110,
                }],
                source: 80..110,
            },
            MarkdownBlock::List {
                ordered_start: None,
                items: vec![MarkdownListItem {
                    task: Some((task_state, 114)),
                    blocks: vec![MarkdownBlock::Paragraph {
                        inlines: vec![MarkdownInline::Text {
                            text: "Ship it".into(),
                            source: 118..125,
                        }],
                        source: 118..125,
                    }],
                    source: 112..125,
                }],
                source: 112..125,
            },
        ])
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut slots = MarkdownSlots::new("doc")
            .label("Release notes")
            .code_slot(|c| row().key("custom-code").child(text(format!("code:{:?}", c.language))))
            .diagram_slot(|d| row().key("custom-diag").child(text(d.kind.to_owned())))
            .math_slot(|m| row().key("custom-math").child(text(m.tex.to_owned())))
            .image_slot(|i| row().key("custom-img").size(20.0, 20.0).role("image").label(i.alt.to_owned()))
            .on_link_handler(LinkHandler::any(|_, _| {}))
            .on_link_secondary_handler(LinkSecondaryHandler::any(|_, _, _| {}));
        if s.interactive {
            slots = slots.on_task_toggle_handler(Rc::new(|st, off, next, _| {
                let app = st.downcast::<App>();
                app.task_state = next;
                app.toggles.push((off, next));
            }));
        }
        assert!(slots.link_handler().is_some());
        assert!(slots.link_secondary_handler().is_some());
        slots.build(&build_doc(s.task_state))
    }

    let mut rt = Runtime::new(
        App { task_state: MarkdownTaskState::Active, toggles: Vec::new(), interactive: false },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    assert_eq!(find_a11y(&a11y, "doc").expect("doc")["role"], "document");
    let h = find_a11y(&a11y, "doc-b-0").expect("heading");
    assert_eq!(h["role"], "heading");
    assert_eq!(h["level"], 2);
    assert!(find_a11y(&a11y, "custom-code").is_some());
    assert!(find_a11y(&a11y, "custom-diag").is_some());
    assert!(find_a11y(&a11y, "custom-math").is_some());
    assert!(find_a11y(&a11y, "custom-img").is_some());

    let task = find_a11y(&a11y, "doc-task-114").expect("task checkbox");
    assert_eq!(task["role"], "check-box");
    assert!(has_state(task, "mixed"));
    assert!(has_state(task, "disabled"), "read-only task is aria-disabled");

    // Interactive mode: focus via Tab, press Space -> toggles Active -> Done.
    let mut rt_int = Runtime::new(
        App { task_state: MarkdownTaskState::Active, toggles: Vec::new(), interactive: true },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_int.frame(0.0);
    rt_int.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt_int.frame(0.016);
    rt_int.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt_int.frame(0.032);
    assert_eq!(rt_int.state.task_state, MarkdownTaskState::Done);
    assert_eq!(rt_int.state.toggles, vec![(114, MarkdownTaskState::Done)]);
    let a11y_after = rt_int.accessibility_json();
    let task_after = find_a11y(&a11y_after, "doc-task-114").expect("task done");
    assert!(has_state(task_after, "checked"));
    assert!(!has_state(task_after, "disabled"));
}

#[test]
fn markdown_slots_uses_unique_hierarchical_keys_and_caps_depth() {
    use std::collections::HashSet;

    fn collect_keys(v: &rune::rune_json::Value, seen: &mut HashSet<String>) {
        if let Some(k) = v["key"].as_str() {
            assert!(seen.insert(k.to_owned()), "duplicate element key: {k}");
        }
        if let Some(children) = v["children"].as_array() {
            for c in children {
                collect_keys(c, seen);
            }
        }
    }

    fn view(doc: &MarkdownDocument, _: &mut Cx<MarkdownDocument>) -> El {
        MarkdownSlots::new("doc").build(doc)
    }

    let sep = || MarkdownBlock::ThematicBreak { source: 0..0 };
    let doc = MarkdownDocument::new(vec![
        MarkdownBlock::BlockQuote { blocks: (0..1025).map(|_| sep()).collect(), source: 0..0 },
        MarkdownBlock::BlockQuote { blocks: vec![sep()], source: 0..0 },
        MarkdownBlock::List {
            ordered_start: None,
            items: vec![
                MarkdownListItem {
                    task: None,
                    blocks: (0..33).map(|_| sep()).collect(),
                    source: 0..0,
                },
                MarkdownListItem { task: None, blocks: vec![sep()], source: 0..0 },
            ],
            source: 0..0,
        },
    ]);

    let mut rt = Runtime::new(doc, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a11y = rt.accessibility_json();
    let mut seen = HashSet::new();
    collect_keys(&a11y, &mut seen);
    for expected in [
        "doc",
        "doc-b-0",
        "doc-b-0-q-0",
        "doc-b-0-q-1024",
        "doc-b-1",
        "doc-b-1-q-0",
        "doc-b-2",
        "doc-b-2-li-0",
        "doc-b-2-li-0-b-0",
        "doc-b-2-li-0-b-32",
        "doc-b-2-li-1",
        "doc-b-2-li-1-b-0",
    ] {
        assert!(seen.contains(expected), "missing key: {expected}");
    }

    // Empty root key leaves the root unkeyed while keeping list-item keys well-formed.
    let unkeyed = MarkdownSlots::new("").build(&MarkdownDocument::new(vec![sep()]));
    assert_eq!(unkeyed.key_ref(), None);

    // Recursion stops at `MAX_MARKDOWN_DEPTH` (depths `0..128` render; depth `>= 128` is empty),
    // and arbitrarily deep ASTs build and drop in `O(1)` call stack (verified on a 512 KiB stack).
    fn check_deep_nesting_and_drop() {
        use std::cell::Cell;

        fn wrap_quotes(depth: usize, mut inner: MarkdownBlock) -> MarkdownBlock {
            for _ in 0..depth {
                inner = MarkdownBlock::BlockQuote { blocks: vec![inner], source: 0..0 };
            }
            inner
        }

        fn wrap_lists(depth: usize, mut inner: MarkdownBlock) -> MarkdownBlock {
            for _ in 0..depth {
                inner = MarkdownBlock::List {
                    ordered_start: None,
                    items: vec![MarkdownListItem { task: None, blocks: vec![inner], source: 0..0 }],
                    source: 0..0,
                };
            }
            inner
        }

        let leaf = MarkdownBlock::CodeBlock { language: None, code: "ok".into(), source: 0..2 };
        let hits = Rc::new(Cell::new(0usize));
        let hits_c = hits.clone();
        let slots = MarkdownSlots::new("doc").code_slot(move |_| {
            hits_c.set(hits_c.get() + 1);
            row()
        });

        let _ = slots.build(&MarkdownDocument::new(vec![wrap_quotes(
            slots::MAX_MARKDOWN_DEPTH - 1,
            leaf.clone(),
        )]));
        assert_eq!(hits.get(), 1);

        hits.set(0);
        let _ = slots.build(&MarkdownDocument::new(vec![wrap_quotes(
            slots::MAX_MARKDOWN_DEPTH,
            leaf.clone(),
        )]));
        assert_eq!(hits.get(), 0);

        let _ = slots.build(&MarkdownDocument::new(vec![wrap_quotes(
            slots::MAX_MARKDOWN_DEPTH + 16,
            leaf.clone(),
        )]));
        assert_eq!(hits.get(), 0);

        let _ = slots.build(&MarkdownDocument::new(vec![wrap_lists(
            slots::MAX_MARKDOWN_DEPTH,
            leaf.clone(),
        )]));
        assert_eq!(hits.get(), 0);

        // 512-deep nested lists and blockquotes must build and drop cleanly without overflowing.
        let deep_lists = MarkdownDocument::new(vec![wrap_lists(512, leaf.clone())]);
        let _ = slots.build(&deep_lists);
        drop(deep_lists);
        let deep_quotes = MarkdownDocument::new(vec![wrap_quotes(512, leaf)]);
        let _ = slots.build(&deep_quotes);
        drop(deep_quotes);
        assert_eq!(hits.get(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("markdown-slots-depth".into())
        .stack_size(512 * 1024)
        .spawn(check_deep_nesting_and_drop)
        .expect("spawn markdown depth test thread")
        .join()
        .expect("markdown depth test panicked");
    #[cfg(target_arch = "wasm32")]
    check_deep_nesting_and_drop();
}

#[test]
fn markdown_task_box_slot_chains_caller_press_and_key() {
    struct App {
        task_state: MarkdownTaskState,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let doc = MarkdownDocument::new(vec![MarkdownBlock::List {
            ordered_start: None,
            items: vec![MarkdownListItem {
                task: Some((s.task_state, 114)),
                blocks: vec![MarkdownBlock::Paragraph {
                    inlines: vec![MarkdownInline::Text { text: "Ship".into(), source: 118..122 }],
                    source: 118..122,
                }],
                source: 112..122,
            }],
            source: 112..122,
        }]);
        MarkdownSlots::new("doc")
            .task_box_slot(|state, _| {
                row()
                    .size(24.0, 24.0)
                    .on_press(|a: &mut App| a.log.push("caller-press"))
                    .on_key(|a: &mut App, ev, _| {
                        if matches!(&ev.key, Key::Text(t) if t == " ") {
                            a.log.push("caller-key");
                        }
                        false
                    })
                    .child(text(state.marker()))
            })
            .on_task_toggle(|a: &mut App, _, next, _| {
                a.task_state = next;
                a.log.push("builder-toggle");
            })
            .build(&doc)
    }

    let mut rt = Runtime::new(
        App { task_state: MarkdownTaskState::Open, log: Vec::new() },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("doc-task-114"))
        .expect("task box")
        .rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert_eq!(rt.state.task_state, MarkdownTaskState::Done);
    assert_eq!(rt.state.log, ["caller-press", "builder-toggle"]);

    rt.state.log.clear();
    rt.update(|_, tx| tx.focus("doc-task-114", true));
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.016);
    assert_eq!(rt.state.task_state, MarkdownTaskState::Open);
    assert_eq!(rt.state.log, ["caller-key", "builder-toggle"]);

    // `logo` and `shift` modifiers suppress task keyboard activation for both Enter and Space.
    rt.state.log.clear();
    for mods in [
        Mods { logo: true, ..Mods::default() },
        Mods { shift: true, ..Mods::default() },
    ] {
        for key in [Key::Enter, Key::Text(" ".into())] {
            rt.key(KeyEvent { key, mods });
            rt.frame(0.016);
        }
    }
    assert_eq!(rt.state.task_state, MarkdownTaskState::Open);
    assert!(!rt.state.log.contains(&"builder-toggle"));
}

#[test]
fn markdown_inline_plain_text_and_drop_are_iterative() {
    // Branching order preservation across every `MarkdownInline` variant and empty containers.
    let mixed = vec![
        MarkdownInline::Text { text: "a".into(), source: 0..1 },
        MarkdownInline::Emphasis(vec![]),
        MarkdownInline::Emphasis(vec![
            MarkdownInline::Code { text: "b".into(), source: 1..2 },
            MarkdownInline::Strong(vec![
                MarkdownInline::Strikethrough(vec![MarkdownInline::Link {
                    url: "https://example.com".into(),
                    title: Some("t".into()),
                    children: vec![
                        MarkdownInline::Text { text: "c".into(), source: 2..3 },
                        MarkdownInline::SoftBreak,
                        MarkdownInline::Image {
                            url: "https://example.com/i.png".into(),
                            alt: "alt".into(),
                            title: None,
                            source: 3..4,
                        },
                    ],
                    source: 2..4,
                }]),
                MarkdownInline::HardBreak,
                MarkdownInline::InlineMath { tex: "x+1".into(), source: 4..7 },
            ]),
            MarkdownInline::Text { text: "d".into(), source: 7..8 },
        ]),
        MarkdownInline::Text { text: "e".into(), source: 8..9 },
    ];
    assert_eq!(MarkdownInline::plain_text(&mixed), "abc alt\nx+1de");
    assert_eq!(MarkdownInline::plain_text(&[]), "");

    fn wrap_inlines(depth: usize, mut inner: MarkdownInline) -> MarkdownInline {
        for i in 0..depth {
            inner = match i % 4 {
                0 => MarkdownInline::Emphasis(vec![inner]),
                1 => MarkdownInline::Strong(vec![inner]),
                2 => MarkdownInline::Strikethrough(vec![inner]),
                _ => MarkdownInline::Link {
                    url: String::new(),
                    title: None,
                    children: vec![inner],
                    source: 0..0,
                },
            };
        }
        inner
    }

    fn check_deep_inlines() {
        const DEPTH: usize = 25_000;

        // Standalone deep inline: both `plain_text` and `Drop` must run in O(1) call stack.
        let deep = wrap_inlines(DEPTH, MarkdownInline::Text { text: "leaf".into(), source: 0..4 });
        assert_eq!(MarkdownInline::plain_text(std::slice::from_ref(&deep)), "leaf");
        drop(deep);

        // Deep branching with leading and trailing siblings exercises the explicit slice stack in
        // `plain_text` and mixed leaf/container draining in `Drop`.
        const BRANCH_DEPTH: usize = 4_000;
        let mut branched = MarkdownInline::Text { text: "mid".into(), source: 0..3 };
        for _ in 0..BRANCH_DEPTH {
            branched = MarkdownInline::Emphasis(vec![
                MarkdownInline::Text { text: "[".into(), source: 0..1 },
                branched,
                MarkdownInline::Text { text: "]".into(), source: 0..1 },
            ]);
        }
        let expected = format!("{}mid{}", "[".repeat(BRANCH_DEPTH), "]".repeat(BRANCH_DEPTH));
        assert_eq!(MarkdownInline::plain_text(std::slice::from_ref(&branched)), expected);
        drop(branched);

        // Standalone drop without calling `plain_text`.
        let drop_only =
            wrap_inlines(DEPTH, MarkdownInline::Code { text: "code".into(), source: 0..4 });
        drop(drop_only);

        // Deeply nested inlines inside `Heading`, `Paragraph`, `Table` (head & body), and task
        // `ListItem` must build via `MarkdownSlots::build` and drop via `MarkdownDocument::drop`
        // without overflowing.
        let make = |label: &str| {
            vec![wrap_inlines(
                DEPTH,
                MarkdownInline::Text { text: label.into(), source: 0..label.len() },
            )]
        };
        let doc = MarkdownDocument::new(vec![
            MarkdownBlock::Heading { level: 1, inlines: make("h"), id: None, source: 0..1 },
            MarkdownBlock::Paragraph { inlines: make("p"), source: 0..1 },
            MarkdownBlock::Table {
                alignments: vec![MarkdownAlignment::None],
                head: vec![make("th")],
                rows: vec![vec![make("td")]],
                source: 0..2,
            },
            MarkdownBlock::List {
                ordered_start: None,
                items: vec![MarkdownListItem {
                    task: Some((MarkdownTaskState::Open, 0)),
                    blocks: vec![MarkdownBlock::Paragraph { inlines: make("task"), source: 0..4 }],
                    source: 0..4,
                }],
                source: 0..4,
            },
        ]);
        let _ = MarkdownSlots::new("doc").build(&doc);
        drop(doc);
    }

    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("markdown-inline-depth".into())
        .stack_size(512 * 1024)
        .spawn(check_deep_inlines)
        .expect("spawn markdown inline depth test thread")
        .join()
        .expect("markdown inline depth test panicked");
    #[cfg(target_arch = "wasm32")]
    check_deep_inlines();
}