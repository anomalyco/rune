//! Layout, painting, and AccessKit accessibility tests for `Block::Heading` and `Block::Rule`.

use accesskit::{Action as Ak, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

use super::*;
use crate::el::{col, text_input};
use crate::render::{KIND_GLYPH, KIND_RECT};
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

    let node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("editor")).unwrap();
    let spec = node.text.as_ref().unwrap();
    let layout = node.text_layout.as_ref().unwrap().view();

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
    assert!(rt.instances.iter().any(|q| q.params[1] == KIND_GLYPH));
    let has_rule_rect = rt.instances.iter().any(|q| {
        q.params[1] == KIND_RECT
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
        q.params[1] == KIND_RECT && (q.rect[3] - 1.0).abs() < 0.5 && q.rect[2] >= 200.0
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
