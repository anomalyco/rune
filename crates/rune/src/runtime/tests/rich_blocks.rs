//! Layout, painting, and AccessKit accessibility tests for `Block::Heading` and `Block::Rule`.

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

use super::*;
use crate::el::{col, text_input};
use crate::{Block, Color, RichStyle, TextEdit, TextStyle};

struct RichApp {
    edit: TextEdit,
}

fn rich_view(s: &RichApp, _: &mut Cx<RichApp>) -> El {
    let body = TextStyle::new(14.0, 400.0);
    col()
        .size(320.0, 240.0)
        .child(
            text_input(&s.edit, body)
                .key("editor")
                .label("Editor")
                .size(280.0, 200.0)
                .color(Color::WHITE)
                .rich_style(RichStyle {
                    quote_bar: Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 },
                    ..RichStyle::default()
                })
                .on_edit(|s: &mut RichApp| &mut s.edit),
        )
}

#[test]
fn rich_headings_scale_layout_and_rule_paints_divider_rect() {
    let edit = TextEdit::from_html("<h1>Title</h1><h2>Subtitle</h2><hr><p>Body text</p>");
    let mut rt = Runtime::new(RichApp { edit }, rich_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("editor")).unwrap();
    let spec = node.text().unwrap();
    let layout = node.text_layout().unwrap().view();

    // Headings carry larger scaled sizes and bold weight in their flattened spans.
    let h1_span = spec.spans.iter().find(|s| s.start == 0).expect("h1 span");
    let h2_span = spec.spans.iter().find(|s| s.start == 6).expect("h2 span");
    assert_eq!(h1_span.size, Block::Heading(1).heading_size(14.0));
    assert_eq!(h2_span.size, Block::Heading(2).heading_size(14.0));
    assert_eq!(h1_span.weight, Some(650.0));
    assert_eq!(h2_span.weight, Some(650.0));
    assert!(h1_span.size.unwrap() > h2_span.size.unwrap());

    // Line metrics reflect the taller heading lines compared to body text.
    let line_heights: Vec<f32> = layout
        .block_lines(spec.style.line_px())
        .into_iter()
        .map(|l| l.bottom - l.top)
        .collect();
    assert_eq!(line_heights.len(), 4, "h1, h2, rule, body");
    assert!(line_heights[0] > line_heights[1], "h1 taller than h2: {line_heights:?}");
    assert!(line_heights[1] > line_heights[3], "h2 taller than body: {line_heights:?}");

    // Glyphs and a full-width 1px horizontal rule rect are emitted in the painted instances.
    assert!(rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)));
    let has_rule_rect = rt.instances.iter().any(|q| {
        q.kind() == Some(crate::render::Kind::Rect)
            && (q.rect[3] - 1.0).abs() < 0.5
            && q.rect[2] >= 200.0
            && q.fill[2] > q.fill[0] + 0.3
    });
    assert!(has_rule_rect, "expected full-width horizontal rule rect in painted instances");

    // Standalone empty-text rule also paints a horizontal rule rect.
    let solo = TextEdit::from_html("<hr>");
    let mut solo_rt = Runtime::new(RichApp { edit: solo }, rich_view, (320.0, 240.0), Env::new(true, 1.0));
    solo_rt.frame(0.0);
    let has_solo_rule = solo_rt.instances.iter().any(|q| {
        q.kind() == Some(crate::render::Kind::Rect) && (q.rect[3] - 1.0).abs() < 0.5 && q.rect[2] >= 200.0
    });
    assert!(has_solo_rule, "expected standalone <hr> to paint horizontal rule rect");
}

#[test]
fn rich_headings_expose_heading_role_level_and_selection_in_accesskit() {
    let mut edit = TextEdit::new("Main Title\nSubheading\nParagraph body").rich();
    edit.focused = true;
    edit.set_caret(0);
    edit.toggle_block(Block::Heading(1));
    edit.set_caret(11);
    edit.toggle_block(Block::Heading(3));
    edit.set_selection(0, 4);

    let mut rt = Runtime::new(RichApp { edit }, rich_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Test");

    let tree = rt.accessibility_tree();
    let (editor_id, editor) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("editor"))
        .expect("editor node");
    assert_eq!(editor.role(), Role::MultilineTextInput);

    // Headings appear as Role::Heading nodes with 0-based AccessKit levels (0 = H1, 2 = H3),
    // holding their Role::TextRun children.
    let headings: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Heading)
        .collect();
    assert_eq!(headings.len(), 2, "expected two heading nodes");
    assert_eq!(headings[0].1.level(), Some(0));
    assert_eq!(headings[0].1.label(), Some("Main Title"));
    assert_eq!(headings[0].1.children().len(), 1);
    assert_eq!(headings[1].1.level(), Some(2));
    assert_eq!(headings[1].1.label(), Some("Subheading"));
    assert_eq!(headings[1].1.children().len(), 1);

    // JSON dump reports 1-based levels matching El::role("heading").level(n).
    let json = rt.accessibility_json();
    let dump_str = json.to_string();
    assert!(dump_str.contains(r#""role":"heading""#), "{dump_str}");
    assert!(dump_str.contains(r#""level":1"#), "{dump_str}");
    assert!(dump_str.contains(r#""level":3"#), "{dump_str}");

    // Caret selection points into the Role::TextRun child of the H1 heading, and SetTextSelection works.
    let sel = editor.text_selection().expect("selection on editor");
    let h1_run_id = headings[0].1.children()[0];
    assert_eq!(sel.anchor.node, h1_run_id);
    assert_eq!((sel.anchor.character_index, sel.focus.character_index), (0, 4));

    let h3_run_id = headings[1].1.children()[0];
    let req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *editor_id,
        data: Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: h3_run_id, character_index: 3 },
            focus: TextPosition { node: h3_run_id, character_index: 3 },
        })),
    };
    assert!(rt.a11y_action(&req));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.range(), (14, 14), "byte offset inside 'Subheading'");

    // Incremental updates (including unchanged frame and toggling heading levels) stay exact
    // under a11y_check_sent.
    let _ = rt.a11y_update();
    rt.frame(0.0);
    let _ = rt.a11y_update();

    rt.state.edit.set_caret(0);
    rt.state.edit.toggle_block(Block::Heading(2));
    rt.commit.dirty = true;
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let updated = rt.accessibility_tree();
    let h_levels: Vec<Option<usize>> = updated
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Heading)
        .map(|(_, n)| n.level())
        .collect();
    assert_eq!(h_levels, vec![Some(1), Some(2)]);

    // Toggling Heading(2) off restores flat Paragraph line without leaving stale Heading nodes.
    rt.state.edit.set_caret(0);
    rt.state.edit.toggle_block(Block::Heading(2));
    rt.commit.dirty = true;
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let after = rt.accessibility_tree();
    let remaining: Vec<_> = after
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Heading)
        .collect();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].1.level(), Some(2));
}

#[test]
fn rich_wrapped_heading_groups_all_visual_runs_under_one_heading_node() {
    let mut edit = TextEdit::new("A very long heading title that wraps across multiple visual lines in this narrow field\nBody").rich();
    edit.set_caret(0);
    edit.toggle_block(Block::Heading(2));
    let mut rt = Runtime::new(RichApp { edit }, rich_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let headings: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Heading)
        .collect();
    assert_eq!(headings.len(), 1, "one heading paragraph -> one Role::Heading node");
    assert_eq!(headings[0].1.level(), Some(1));
    assert!(
        headings[0].1.children().len() >= 2,
        "wrapped heading groups its multiple TextRun visual lines: {:?}",
        headings[0].1.children()
    );
}

#[test]
fn rich_indent_with_tab_false_moves_focus_across_code_list_and_paragraph() {
    use crate::{Key, KeyEvent, Mods};

    struct App {
        prev: TextEdit,
        ed: TextEdit,
        next: TextEdit,
        indent_tab: Option<bool>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut mid = text_input(&s.ed, st)
            .key("ed")
            .size(280.0, 100.0)
            .on_edit(|s: &mut App| &mut s.ed);
        if let Some(on) = s.indent_tab {
            mid = mid.indent_with_tab(on);
        }
        col()
            .size(300.0, 200.0)
            .child(
                text_input(&s.prev, st)
                    .key("prev")
                    .size(280.0, 40.0)
                    .on_edit(|s: &mut App| &mut s.prev),
            )
            .child(mid)
            .child(
                text_input(&s.next, st)
                    .key("next")
                    .size(280.0, 40.0)
                    .on_edit(|s: &mut App| &mut s.next),
            )
    }

    let tab = || KeyEvent { key: Key::Tab, mods: Mods::default() };
    let shift_tab = || KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };
    let cases: &[(&str, &str, &[Block], bool, (usize, usize))] = &[
        ("code start", "let x = 1;", &[Block::Code], true, (0, 0)),
        ("code mid", "let x = 1;", &[Block::Code], true, (4, 4)),
        ("bullet depth 0", "item", &[Block::Bullet(0)], true, (2, 2)),
        ("numbered depth 0", "item", &[Block::Numbered(0)], true, (2, 2)),
        ("bullet depth 1", "nested", &[Block::Bullet(1)], true, (3, 3)),
        ("numbered depth 2", "deep", &[Block::Numbered(2)], true, (1, 1)),
        ("mixed list selection", "a\nb", &[Block::Bullet(0), Block::Bullet(1)], true, (0, 3)),
        ("rich paragraph", "para\nitem", &[Block::Paragraph, Block::Bullet(1)], true, (2, 2)),
        ("plain paragraph", "plain", &[], false, (2, 2)),
    ];

    let mut rt = Runtime::new(
        App {
            prev: TextEdit::new("p"),
            ed: TextEdit::new(""),
            next: TextEdit::new("n"),
            indent_tab: Some(false),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for &(label, text, blocks, rich, (anchor, focus)) in cases {
        for (shift, expect_prev, expect_next) in [(false, false, true), (true, true, false)] {
            rt.update(|s, tx| {
                let mut ed = if rich {
                    TextEdit::from_parts(text, vec![], blocks.to_vec()).rich()
                } else {
                    TextEdit::new(text)
                };
                ed.set_selection(anchor, focus);
                s.ed = ed;
                tx.blur();
            });
            rt.frame(0.0);
            rt.update(|_, tx| tx.focus("ed", true));
            rt.frame(0.0);
            assert!(rt.state.ed.focused, "{label} shift={shift}: editor should start focused");
            let before_text = rt.state.ed.text.clone();
            let before_blocks = rt.state.ed.blocks().to_vec();
            let before_rev = rt.state.ed.content_revision();

            rt.key(if shift { shift_tab() } else { tab() });
            rt.frame(0.0);

            assert!(!rt.state.ed.focused, "{label} shift={shift}: editor must release focus");
            assert_eq!(rt.state.prev.focused, expect_prev, "{label} shift={shift}: prev focus");
            assert_eq!(rt.state.next.focused, expect_next, "{label} shift={shift}: next focus");
            assert_eq!(rt.state.ed.text, before_text, "{label} shift={shift}: text unchanged");
            assert_eq!(
                rt.state.ed.blocks(),
                before_blocks.as_slice(),
                "{label} shift={shift}: blocks unchanged"
            );
            assert_eq!(
                rt.state.ed.content_revision(),
                before_rev,
                "{label} shift={shift}: revision unchanged"
            );
        }
    }

    // Default (None -> true) preserves Tab indentation and Shift+Tab exit at depth 0, and
    // toggling back to Some(false) on the same mounted field restores Tab traversal.
    rt.update(|s, tx| {
        s.indent_tab = None;
        let mut ed = TextEdit::from_parts("let x = 1;", vec![], vec![Block::Code]).rich();
        ed.set_caret(0);
        s.ed = ed;
        tx.focus("ed", true);
    });
    rt.frame(0.0);
    rt.key(tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.text, "\tlet x = 1;");
    assert!(rt.state.ed.focused && !rt.state.next.focused);
    rt.key(shift_tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.text, "\tlet x = 1;");
    assert!(rt.state.prev.focused && !rt.state.ed.focused);

    rt.update(|s, tx| {
        let mut ed = TextEdit::from_parts("item", vec![], vec![Block::Bullet(0)]).rich();
        ed.set_caret(0);
        s.ed = ed;
        tx.focus("ed", true);
    });
    rt.frame(0.0);
    rt.key(tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.blocks(), &[Block::Bullet(1)]);
    assert!(rt.state.ed.focused);
    rt.key(shift_tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.blocks(), &[Block::Bullet(0)]);
    assert!(rt.state.ed.focused);
    rt.key(shift_tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.blocks(), &[Block::Bullet(0)]);
    assert!(rt.state.prev.focused && !rt.state.ed.focused);

    rt.update(|s, tx| {
        s.indent_tab = Some(false);
        let mut ed = TextEdit::from_parts("item", vec![], vec![Block::Bullet(1)]).rich();
        ed.set_caret(0);
        s.ed = ed;
        tx.focus("ed", true);
    });
    rt.frame(0.0);
    rt.key(shift_tab());
    rt.frame(0.0);
    assert_eq!(rt.state.ed.blocks(), &[Block::Bullet(1)]);
    assert!(rt.state.prev.focused && !rt.state.ed.focused);
}

#[test]
fn rich_default_tab_can_blur_with_escape_or_be_intercepted_by_on_key_preview() {
    use crate::{Key, KeyEvent, Mods};

    struct App {
        ed: TextEdit,
        intercept: bool,
        previews: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        text_input(&s.ed, TextStyle::new(14.0, 400.0))
            .key("ed")
            .size(280.0, 100.0)
            .on_edit(|s: &mut App| &mut s.ed)
            .on_key_preview(|s: &mut App, ev, _| {
                if s.intercept && ev.key == Key::Tab {
                    s.previews += 1;
                    return true;
                }
                false
            })
    }

    let mut ed = TextEdit::from_parts("let x = 1;", vec![], vec![Block::Code]).rich();
    ed.focused = true;
    let mut rt = Runtime::new(
        App { ed, intercept: true, previews: 0 },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.previews, 1);
    assert_eq!(rt.state.ed.text, "let x = 1;");

    rt.update(|s, _| s.intercept = false);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.ed.focused);
}
