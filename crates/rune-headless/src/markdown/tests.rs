use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, LinkHandler, LinkSecondaryHandler, Mods, Runtime, Tx, row, text};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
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