//! Regression tests verifying terminal grid accessibility keeps trailing spaces up to the caret
//! on rows with a `GridRow::reading_line` (#12768).

use std::rc::Rc;

use rune_a11y::{Node as AkNode, NodeId as AkId, Role, TextPosition};

use crate::el::{GridRow, grid};
use crate::{Color, Cx, El, Env, Runtime, TextStyle, col};

fn text_runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> (&'a AkNode, Vec<(AkId, &'a AkNode)>) {
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"));
    let runs = node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(id, n)| (*id, n)))
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    (node, runs)
}

fn mount_grid(cols: u16, rows: Vec<Rc<GridRow>>, caret: Option<(u16, u16)>) -> rune_a11y::TreeUpdate {
    struct State {
        cols: u16,
        rows: Vec<Rc<GridRow>>,
        caret: Option<(u16, u16)>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (w, h) = (f32::from(s.cols.max(1)) * 8.0, s.rows.len().max(1) as f32 * 16.0);
        let mut g = grid(s.cols, 8.0, 16.0, s.rows.clone()).size(w, h).key("term").role("terminal");
        if let Some((c, r)) = s.caret {
            g = g.grid_caret(c, r);
        }
        col().size(w, h).child(g)
    }
    let vp = (f32::from(cols.max(1)) * 8.0, rows.len().max(1) as f32 * 16.0);
    let mut rt = Runtime::new(State { cols, rows, caret }, view, vp, Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    rt.accessibility_tree()
}

#[test]
fn reading_line_keeps_spaces_leading_up_to_caret_and_trims_after() {
    let style = TextStyle::new(16.0, 400.0);
    let rows = vec![
        GridRow::new("", Vec::new(), style).reading_line("$         ").into(),
        GridRow::new("", Vec::new(), style).reading_line("out       ").into(),
    ];
    let tree = mount_grid(10, rows, Some((2, 0)));
    let (node, runs) = text_runs_for(&tree, "term");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].1.value(), Some("$ \n"));
    assert_eq!(runs[0].1.character_positions(), Some([0.0, 8.0, 16.0].as_slice()));
    assert_eq!(runs[0].1.character_widths(), Some([8.0, 8.0, 0.0].as_slice()));
    // Rows without the caret continue to drop all trailing spaces.
    assert_eq!(runs[1].1.value(), Some("out"));

    let sel = node.text_selection().expect("grid caret selection");
    assert_eq!(sel.anchor, TextPosition { node: runs[0].0, character_index: 2 });
    assert_eq!(sel.focus, sel.anchor);
}

#[test]
fn reading_line_caret_handles_blank_row_wide_cell_and_clamps_to_cols() {
    let style = TextStyle::new(16.0, 400.0);

    // Blank row with caret indented to column 3.
    let blank = mount_grid(
        6,
        vec![GridRow::new("", Vec::new(), style).reading_line("      ").into()],
        Some((3, 0)),
    );
    let (node_b, runs_b) = text_runs_for(&blank, "term");
    assert_eq!(runs_b[0].1.value(), Some("   "));
    assert_eq!(
        node_b.text_selection().unwrap().anchor,
        TextPosition { node: runs_b[0].0, character_index: 3 },
    );

    // Wide pinned cell followed by spaces before the caret at column 4.
    let wide = mount_grid(
        8,
        vec![
            GridRow::new("", Vec::new(), style)
                .reading_line("        ")
                .cell(0, 2, "漢", style, Color::WHITE)
                .into(),
        ],
        Some((4, 0)),
    );
    let (node_w, runs_w) = text_runs_for(&wide, "term");
    assert_eq!(runs_w[0].1.value(), Some("漢  "));
    assert_eq!(runs_w[0].1.character_positions(), Some([0.0, 16.0, 24.0].as_slice()));
    assert_eq!(runs_w[0].1.character_widths(), Some([16.0, 8.0, 8.0].as_slice()));
    assert_eq!(
        node_w.text_selection().unwrap().anchor,
        TextPosition { node: runs_w[0].0, character_index: 3 },
    );

    // Caret past `cols` clamps padding to `cols`.
    let clamped = mount_grid(
        5,
        vec![GridRow::new("", Vec::new(), style).reading_line("$    ").into()],
        Some((99, 0)),
    );
    let (node_c, runs_c) = text_runs_for(&clamped, "term");
    assert_eq!(runs_c[0].1.value(), Some("$    "));
    assert_eq!(
        node_c.text_selection().unwrap().anchor,
        TextPosition { node: runs_c[0].0, character_index: 5 },
    );
}

#[test]
fn reading_line_caret_updates_incrementally_and_matches_accessibility_json() {
    fn view(caret_col: &u16, _: &mut Cx<u16>) -> El {
        let row = GridRow::new("", Vec::new(), TextStyle::new(16.0, 400.0)).reading_line("$         ");
        grid(10, 8.0, 16.0, vec![row.into()])
            .size(80.0, 16.0)
            .key("terminal")
            .role("terminal")
            .grid_caret(*caret_col, 0)
    }
    let mut rt = Runtime::new(2, view, (80.0, 16.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let json = rt.accessibility_json().to_string();
    assert!(json.contains("\"selection\":[1,2,1,2]"), "{json}");

    rt.update(|c, _| *c = 4);
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree = rt.accessibility_tree();
    let (node, runs) = text_runs_for(&tree, "terminal");
    assert_eq!(runs[0].1.value(), Some("$   "));
    assert_eq!(
        node.text_selection().unwrap().anchor,
        TextPosition { node: runs[0].0, character_index: 4 },
    );
}
