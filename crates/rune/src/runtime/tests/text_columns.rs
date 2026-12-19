//! Headless Runtime tests for multi-column text flow (`El::text_columns`, `El::text_columns_with`,
//! `El::set_text_columns`, `ColumnPolicy`, `TextColumns`; issue #3612).

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::{
    ColumnPolicy, Direction, Key, Link, LiveText, Mods, PhysicalInput, PhysicalKeyCode, Span,
    TextColumns, TextEdit, TextHighlight, TextStyle,
};

const ARTICLE: &str = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi \
omicron pi rho sigma tau upsilon phi chi psi omega alpha beta gamma delta epsilon zeta eta theta \
iota kappa lambda mu nu xi omicron pi.";

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
}

fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .expect("node index by key")
}

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

#[test]
fn size_invariants_and_zero_cold_alloc_when_single_column() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let default_one = text("plain").text_columns(1, 24.0);
    assert!(
        default_one.text.as_ref().unwrap().cold.is_empty(),
        "count == 1 must not allocate TextCold on plain text"
    );
    let default_zero = text("plain").text_columns(0, 24.0);
    assert!(
        default_zero.text.as_ref().unwrap().cold.is_empty(),
        "count == 0 must not allocate TextCold on plain text"
    );

    let mut active = text("plain").text_columns(2, 16.0);
    assert!(active.wraps());
    assert_eq!(active.text.as_ref().unwrap().cold.text_columns, TextColumns::new(2, 16.0));
    active.set_text_columns(TextColumns::SINGLE);
    assert!(!active.text.as_ref().unwrap().cold.text_columns.is_active());

    // Editable text_input ignores text_columns.
    let edit = TextEdit::new(ARTICLE);
    let field = text_input(&edit, style()).w(340.0).text_columns(2, 20.0);
    assert!(!field.text.as_ref().unwrap().cold.text_columns.is_active());
}

#[test]
fn balanced_columns_reduce_height_and_preserve_shrink_to_fit_fixed_point() {
    // Compare 1, 2, and 3 columns at a shared per-column track width (140pt) so gutters do not
    // reduce total horizontal text capacity below the single-column baseline.
    const COL_W: f32 = 140.0;
    const GAP2: f32 = 20.0;
    const GAP3: f32 = 16.0;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(500.0, 900.0)
            .items_start()
            .child(text(ARTICLE).key("single").font(style()).w(COL_W).wrap())
            .child(text(ARTICLE).key("cols2").font(style()).w(COL_W * 2.0 + GAP2).text_columns(2, GAP2))
            .child(text(ARTICLE).key("cols3").font(style()).w(COL_W * 3.0 + GAP3 * 2.0).text_columns(3, GAP3))
            .child(text(ARTICLE).key("shrink2").font(style()).text_columns(2, GAP2))
    }

    let mut rt = Runtime::new((), view, (500.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let h1 = rt.geom().h(node_by_key(&rt, "single"));
    let c2_node = node_by_key(&rt, "cols2");
    let c3_node = node_by_key(&rt, "cols3");
    let cl2 = c2_node.text_layout().unwrap().columns().expect("2-col layout");
    let cl3 = c3_node.text_layout().unwrap().columns().expect("3-col layout");

    assert_eq!(cl2.column_count(), 2);
    assert_eq!(cl3.column_count(), 3);
    let (c2_h, c3_h) = (rt.geom().h(c2_node), rt.geom().h(c3_node));
    assert!(c2_h < h1, "2-column height {} must be < single-column {h1}", c2_h);
    assert!(c2_h < cl2.layout.height(), "2-column height {} must be < unwrapped-stack {}", c2_h, cl2.layout.height());
    assert!(c3_h <= c2_h, "3-column height {} must be <= 2-column {}", c3_h, c2_h);

    // Shrink-to-fit element matches its laid-out column height (no re-wrap mismatch between measure and layout).
    let s2_node = node_by_key(&rt, "shrink2");
    let s2_laid = s2_node.text_layout().unwrap();
    let scl2 = s2_laid.columns().expect("shrink 2-col layout");
    assert_eq!(scl2.column_count(), 2);
    let s2_h = s2_laid.view().height();
    let s2_node_h = rt.geom().h(s2_node);
    assert!(
        (s2_node_h - s2_h).abs() <= 1.0,
        "shrink-to-fit measured h={} must match laid-out h={s2_h}",
        s2_node_h
    );
}

#[test]
fn sequential_columns_fill_to_explicit_height_and_stay_single_when_unconstrained() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(500.0, 600.0)
            .child(
                text(ARTICLE)
                    .key("seq_fixed")
                    .font(style())
                    .size(360.0, 60.0)
                    .text_columns_with(2, 20.0, ColumnPolicy::Sequential),
            )
            .child(
                text(ARTICLE)
                    .key("seq_tall")
                    .font(style())
                    .size(360.0, 400.0)
                    .text_columns_with(2, 20.0, ColumnPolicy::Sequential),
            )
            .child(
                text(ARTICLE)
                    .key("seq_auto")
                    .font(style())
                    .w(360.0)
                    .text_columns_with(2, 20.0, ColumnPolicy::Sequential),
            )
    }

    let mut rt = Runtime::new((), view, (500.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let fixed = node_by_key(&rt, "seq_fixed").text_layout().unwrap().columns().unwrap();
    assert_eq!(fixed.column_count(), 2);
    assert!(fixed.columns[0].height <= 60.5, "col 0 must stop at 60pt cap, got {}", fixed.columns[0].height);
    assert!(fixed.columns[1].lines.len() >= fixed.columns[0].lines.len());

    let tall = node_by_key(&rt, "seq_tall").text_layout().unwrap().columns().unwrap();
    assert_eq!(tall.column_count(), 1, "generous sequential height keeps all lines in col 0");

    let auto = node_by_key(&rt, "seq_auto").text_layout().unwrap().columns().unwrap();
    assert_eq!(auto.column_count(), 1, "unconstrained sequential height keeps all lines in col 0");
}

#[test]
fn drag_selection_across_columns_copies_exact_utf8_without_tab_and_never_bridges_gutter() {
    struct S {
        seen: std::rc::Rc<std::cell::RefCell<Vec<[f32; 4]>>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        *s.seen.borrow_mut() = cx.selection_rects();
        col().size(440.0, 300.0).padding(20.0).child(
            text(ARTICLE)
                .key("mc")
                .font(style())
                .w(372.0) // col_w = (372 - 12) / 2 = 180; gap=12 (< extend_run's 40pt reach!)
                .text_columns(2, 12.0)
                .selectable(true)
                .selection_color(Color { r: 0.1, g: 0.5, b: 0.9, a: 0.35 }),
        )
    }

    let seen_rects = std::rc::Rc::new(std::cell::RefCell::new(Vec::<[f32; 4]>::new()));
    let mut rt = Runtime::new(S { seen: seen_rects.clone() }, view, (440.0, 300.0), Env::new(true, 1.0));
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);

    let idx = node_index_by_key(&rt, "mc");
    let rect = rt.core().drawn_box(idx);
    let cl = rt.tree.nodes[idx].text_layout().unwrap().columns().unwrap().clone();
    assert_eq!(cl.column_count(), 2);
    let c0 = &cl.columns[0];
    let c1 = &cl.columns[1];
    let break_byte = c1.byte_range.start;

    // Drag from top-left of column 0 into column 1.
    let start_x = rect[0] + c0.x + 8.0;
    let start_y = rect[1] + 10.0;
    let end_x = rect[0] + c1.x + 60.0;
    let end_y = rect[1] + 30.0;

    rt.pointer_move(start_x, start_y);
    rt.pointer_down(start_x, start_y);
    rt.pointer_move(end_x, end_y);
    rt.pointer_up(end_x, end_y);
    rt.frame(1.0 / 60.0);

    let (_, sel_range) = rt.text_selection().expect("active selection across columns");
    assert!(sel_range.start < break_byte, "selection starts in col 0: {sel_range:?} (break={break_byte})");
    assert!(sel_range.end > break_byte, "selection extends into col 1: {sel_range:?} (break={break_byte})");

    let selected = rt.selected_text().expect("selected text string");
    assert_eq!(selected, &ARTICLE[sel_range.clone()], "copied text must be exact authored UTF-8 slice");
    assert!(!selected.contains('\t'), "must not inject synthetic tab between columns");

    // Copy via Cmd/Ctrl+C produces the same exact UTF-8 without '\t'.
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.physical_with_fallback(
        PhysicalInput::Key {
            key: PhysicalKeyCode::KeyC,
            mods: cmd,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        Some(KeyEvent { key: Key::Command('c'), mods: cmd }),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(selected.as_str()));

    // Selection rects AND painted instances must never bridge the 12pt gutter!
    rt.frame(1.0 / 60.0);
    let gutter_lo = rect[0] + c0.x + c0.col_width;
    let gutter_hi = rect[0] + c1.x;
    let sel_boxes = seen_rects.borrow().clone();
    assert!(sel_boxes.len() >= 2);
    for b in &sel_boxes {
        let x0 = b[0];
        let x1 = b[0] + b[2];
        assert!(!(x0 < gutter_lo - 0.5 && x1 > gutter_hi + 0.5), "selection rect bridged gutter: {b:?}");
    }
    let painted_sel: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Rect) && inst.fill[3] > 0.0 && inst.fill[2] > inst.fill[0])
        .map(|inst| inst.rect)
        .collect();
    assert!(painted_sel.len() >= 2, "expected multiple painted selection quads across columns");
    for r in &painted_sel {
        let x0 = r[0];
        let x1 = r[0] + r[2];
        assert!(
            !(x0 < gutter_lo - 0.5 && x1 > gutter_hi + 0.5),
            "painted selection quad bridged 12pt gutter ({gutter_lo}..{gutter_hi}): {r:?}"
        );
    }
}

#[test]
fn link_spanning_column_break_keeps_single_identity_and_ignores_gutter() {
    #[derive(Default)]
    struct S {
        link_range: std::ops::Range<usize>,
        hovered: Vec<Option<String>>,
        clicked: Vec<String>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut el = text(ARTICLE)
            .key("mc")
            .font(style())
            .w(344.0) // col_w = 160, gap = 24
            .text_columns(2, 24.0)
            .spans([Span::new(s.link_range.start, s.link_range.end).underline(Color::WHITE)])
            .text_highlight(TextHighlight::new(
                s.link_range.clone(),
                Color { r: 0.9, g: 0.8, b: 0.1, a: 0.35 },
            ));
        if !s.link_range.is_empty() {
            el = el
                .link(Link::new(s.link_range.clone(), "https://example.com/span"))
                .on_link(|s: &mut S, url, _| s.clicked.push(url.to_owned()))
                .on_link_hover(|s: &mut S, url, _, _| s.hovered.push(url.map(str::to_owned)));
        }
        col().size(400.0, 300.0).padding(16.0).child(el)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Pick a byte range strictly spanning the column 0 -> column 1 break.
    let idx = node_index_by_key(&rt, "mc");
    let cl = rt.tree.nodes[idx].text_layout().unwrap().columns().unwrap().clone();
    let break_byte = cl.columns[1].byte_range.start;
    let a = ARTICLE.floor_char_boundary(break_byte.saturating_sub(12));
    let b = ARTICLE.ceil_char_boundary((break_byte + 12).min(ARTICLE.len()));
    rt.update(|s, _| s.link_range = a..b);
    rt.frame(1.0 / 60.0);

    let idx = node_index_by_key(&rt, "mc");
    let rect = rt.core().drawn_box(idx);
    let cl = rt.tree.nodes[idx].text_layout().unwrap().columns().unwrap().clone();
    let gutter_lo = rect[0] + cl.columns[0].x + cl.columns[0].col_width;
    let gutter_hi = rect[0] + cl.columns[1].x;
    let gutter_mid = (gutter_lo + gutter_hi) * 0.5;

    let boxes = rt.core().link_boxes(idx, rect);
    assert!(boxes.len() >= 2, "spanning link must produce at least 2 line boxes: {boxes:?}");
    assert!(boxes.iter().all(|&(k, _)| k == 0), "all fragments share link index 0");

    let box_c0 = boxes.iter().find(|(_, r)| r[2] <= gutter_lo + 0.5).expect("fragment in col 0").1;
    let box_c1 = boxes.iter().find(|(_, r)| r[0] >= gutter_hi - 0.5).expect("fragment in col 1").1;

    // Hover & click col 0 fragment.
    let p0 = ((box_c0[0] + box_c0[2]) * 0.5, (box_c0[1] + box_c0[3]) * 0.5);
    assert_eq!(rt.core().link_at(idx, p0.0, p0.1), Some(0));
    rt.pointer_move(p0.0, p0.1);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered.last(), Some(&Some("https://example.com/span".to_owned())));
    rt.pointer_down(p0.0, p0.1);
    rt.pointer_up(p0.0, p0.1);
    rt.frame(0.0);

    // Gutter between columns must NOT hit the link at either fragment's vertical center.
    assert_eq!(rt.core().link_at(idx, gutter_mid, p0.1), None, "gutter at col 0 row must not hit link");
    let p1 = ((box_c1[0] + box_c1[2]) * 0.5, (box_c1[1] + box_c1[3]) * 0.5);
    assert_eq!(rt.core().link_at(idx, gutter_mid, p1.1), None, "gutter at col 1 row must not hit link");

    // Moving into gutter leaves the link hover.
    rt.pointer_move(gutter_mid, p1.1);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered.last(), Some(&None));

    // Hover & click col 1 fragment hits the exact same link URL.
    assert_eq!(rt.core().link_at(idx, p1.0, p1.1), Some(0));
    rt.pointer_move(p1.0, p1.1);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered.last(), Some(&Some("https://example.com/span".to_owned())));
    rt.pointer_down(p1.0, p1.1);
    rt.pointer_up(p1.0, p1.1);
    rt.frame(0.0);
    assert_eq!(rt.state.clicked, vec!["https://example.com/span", "https://example.com/span"]);

    // Highlight boxes also stay separate across columns.
    let hl_boxes = rt.core().highlight_boxes(idx, rect);
    assert!(hl_boxes.len() >= 2);
    for (_, r) in &hl_boxes {
        assert!(!(r[0] < gutter_lo - 0.5 && r[2] > gutter_hi + 0.5), "highlight box bridged gutter: {r:?}");
    }
}

#[test]
fn a11y_exposes_single_text_node_with_per_column_run_bounds() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 300.0).child(
            text(ARTICLE)
                .key("editorial")
                .font(style())
                .w(344.0)
                .text_columns(2, 24.0)
                .selectable(true),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.a11y_activate("Editorial");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());

    let tree = rt.accessibility_tree();
    let matches: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.author_id() == Some("editorial"))
        .collect();
    assert_eq!(matches.len(), 1, "multi-column text must be ONE accessibility node");
    let (_, node) = matches[0];
    assert_eq!(node.value(), Some(ARTICLE));

    let runs: Vec<_> = node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.role() == rune_a11y::Role::TextRun)
        .collect();
    let cl = node_by_key(&rt, "editorial").text_layout().unwrap().columns().unwrap();
    assert_eq!(runs.len(), cl.layout.len(), "one TextRun per visual line across columns");

    let first_bounds = runs[0].bounds().expect("col 0 run bounds");
    let col1_run = runs[cl.columns[1].lines.start].bounds().expect("col 1 run bounds");
    assert!(
        col1_run.x0 >= f64::from(cl.columns[1].x) - 1.0,
        "col 1 TextRun x0={} must sit in column 1 (x={})",
        col1_run.x0,
        cl.columns[1].x
    );
    assert!(
        (col1_run.y0 - first_bounds.y0).abs() <= 1.0,
        "col 1 top TextRun y0={} must align with col 0 top y0={}",
        col1_run.y0,
        first_bounds.y0
    );

    // Concatenated spoken run text equals the authored string with no synthetic tabs.
    let joined: String = runs.iter().filter_map(|r| r.value()).collect();
    assert_eq!(joined, ARTICLE);
}

#[test]
fn live_text_conflict_drops_live_binding_and_resize_rebreaks_without_reshaping() {
    struct S {
        w: f32,
        live: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(600.0, 400.0)
            .child(
                text(ARTICLE)
                    .key("resizable")
                    .font(style())
                    .w(s.w)
                    .text_columns(2, 20.0),
            )
            .child(
                text("placeholder")
                    .key("conflict")
                    .font(style())
                    .w(240.0)
                    .text_columns(2, 16.0)
                    .live_text(&s.live),
            )
            .child(
                text(ARTICLE)
                    .key("rtl_cols")
                    .font(style())
                    .w(344.0)
                    .dir(Direction::Rtl)
                    .text_columns(2, 24.0),
            )
            .child(
                text(ARTICLE)
                    .key("clamped")
                    .font(style())
                    .w(344.0)
                    .max_lines(4)
                    .text_columns(2, 24.0),
            )
    }

    let mut rt = Runtime::new(S { w: 340.0, live: LiveText::new(ARTICLE) }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // live_text conflict strips `live` cleanly so multi-column text renders statically.
    assert!(node_by_key(&rt, "conflict").text().unwrap().cold.live.is_none());

    // RTL places column 0 on the right.
    let rtl = node_by_key(&rt, "rtl_cols").text_layout().unwrap().columns().unwrap();
    assert!(rtl.columns[0].x > rtl.columns[1].x);

    // max_lines(4) clamps across columns (2 lines in col 0, 2 lines in col 1).
    let clamped = node_by_key(&rt, "clamped").text_layout().unwrap().columns().unwrap();
    assert_eq!(clamped.layout.len(), 4);
    assert_eq!(clamped.column_count(), 2);
    assert_eq!(clamped.columns[0].lines, 0..2);
    assert_eq!(clamped.columns[1].lines, 2..4);

    // Resizing width re-breaks in place without re-shaping.
    let shaped_before = rt.text.shaped;
    rt.update(|s, _| s.w = 460.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.text.shaped, shaped_before, "width resize must re-break cached layout, not reshape");
}

#[test]
fn live_check_and_keep_epoch_detect_text_columns_change() {
    fn view(cols: &usize, _: &mut Cx<usize>) -> El {
        col().size(400.0, 300.0).child(
            text(ARTICLE)
                .key("mc")
                .font(style())
                .w(340.0)
                .text_columns(*cols, 20.0),
        )
    }

    let mut rt = Runtime::new(2usize, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let epoch_before = node_by_key(&rt, "mc").epoch;
    #[cfg(debug_assertions)]
    let print_before = rt.core().view_print();

    rt.update(|cols, _| *cols = 3);
    rt.frame(1.0 / 60.0);
    assert_ne!(node_by_key(&rt, "mc").epoch, epoch_before, "changing column count must bump node epoch");
    #[cfg(debug_assertions)]
    {
        let diff = print_before.first_difference(&rt.core().view_print());
        assert!(diff.is_some(), "live_check must detect text_columns change");
    }
}

#[test]
fn toggling_orphans_and_widows_updates_intrinsic_height_in_taffy_cache() {
    fn view(cols: &TextColumns, _: &mut Cx<TextColumns>) -> El {
        let mut el = text(ARTICLE)
            .key("mc")
            .font(style())
            .w(340.0)
            .max_lines(3);
        el.set_text_columns(*cols);
        col().size(400.0, 300.0).child(el)
    }

    let unconstrained = TextColumns::new(2, 20.0);
    let constrained = unconstrained.orphans(2).widows(2);

    let mut rt = Runtime::new(unconstrained, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let node0 = node_by_key(&rt, "mc");
    let h0 = rt.geom().h(node0);
    let cl0 = node0.text_layout().unwrap().columns().expect("unconstrained 2-col layout");
    assert_eq!(cl0.column_count(), 2);
    assert_eq!(cl0.columns[0].lines, 0..2);
    assert_eq!(cl0.columns[1].lines, 2..3);

    // Toggling only orphans/widows on unchanged text must invalidate Taffy's measure cache and
    // grow intrinsic height from 2 lines (~40px) to 3 lines (~60px) as the 3-line paragraph stays whole.
    rt.update(|cols, _| *cols = constrained);
    rt.frame(1.0 / 60.0);

    let node1 = node_by_key(&rt, "mc");
    let h1 = rt.geom().h(node1);
    let cl1 = node1.text_layout().unwrap().columns().expect("constrained layout");
    assert_eq!(cl1.column_count(), 1);
    assert_eq!(cl1.columns[0].lines, 0..3);
    assert!(
        h1 > h0 + 15.0,
        "enabling orphans(2).widows(2) must increase measured height ({h0} -> {h1})"
    );

    // Toggling back restores the 2-column balanced split and original intrinsic height.
    rt.update(|cols, _| *cols = unconstrained);
    rt.frame(2.0 / 60.0);

    let node2 = node_by_key(&rt, "mc");
    let cl2 = node2.text_layout().unwrap().columns().expect("restored 2-col layout");
    assert_eq!(cl2.column_count(), 2);
    assert_eq!(cl2.columns[0].lines, 0..2);
    let node2_h = rt.geom().h(node2);
    assert!(
        (node2_h - h0).abs() <= 1.0,
        "restoring unconstrained columns must restore measured height ({h0} vs {})",
        node2_h
    );
}
