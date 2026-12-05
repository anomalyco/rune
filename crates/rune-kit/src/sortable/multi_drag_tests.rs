//! Unit and headless runtime tests for multi-item drag awareness, `on_drag_start` /
//! `on_drag_start_tx`, `SortableState::dragging_ids`, and `SortableLabel` localization.

use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::labels::{LabelsFn, resolve as resolve_label};
use super::layout::{is_multi_move_noop, multi_gap_to_destination_index};
use super::*;
use crate::Kit;

#[derive(Clone, Debug)]
struct Row {
    id: String,
    label: String,
    height: f32,
    selected: bool,
}

impl Row {
    fn new(id: &str, label: &str, selected: bool) -> Self {
        Self { id: id.into(), label: label.into(), height: 32.0, selected }
    }
}

struct FlatMultiApp {
    items: Vec<Row>,
    sortable: SortableState,
    presentation: SortableDragPresentation,
    single_moves: Vec<SortableMove>,
    multi_moves: Vec<SortableMultiMove>,
    use_multi_handler: bool,
    drag_starts: Vec<Vec<String>>,
    popover_open: bool,
}

impl FlatMultiApp {
    fn new(items: Vec<Row>, presentation: SortableDragPresentation) -> Self {
        Self {
            items,
            sortable: SortableState::new(),
            presentation,
            single_moves: Vec::new(),
            multi_moves: Vec::new(),
            use_multi_handler: true,
            drag_starts: Vec::new(),
            popover_open: true,
        }
    }

    fn apply_multi(&mut self, mv: SortableMultiMove) {
        self.multi_moves.push(mv.clone());
        let mut pulled = Vec::with_capacity(mv.item_ids.len());
        for id in &mv.item_ids {
            if let Some(pos) = self.items.iter().position(|r| &r.id == id) {
                pulled.push(self.items.remove(pos));
            }
        }
        let at = mv.to_index.min(self.items.len());
        for (offset, row) in pulled.into_iter().enumerate() {
            self.items.insert(at + offset, row);
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.items.iter().map(|r| r.id.as_str()).collect()
    }
}

fn flat_multi_view(s: &FlatMultiApp, _: &mut Cx<FlatMultiApp>) -> El {
    let k = Kit::neutral(true);
    let mut list = SortableList::new("layers")
        .items(s.items.iter().map(|r| {
            SortableItem::new(&r.id, &r.label, el().w_full().h(r.height).child(text(&r.label)))
                .selected(r.selected)
        }))
        .gap(4.0)
        .drag_presentation(s.presentation)
        .state(&s.sortable, |s: &mut FlatMultiApp| &mut s.sortable)
        .on_move(|s: &mut FlatMultiApp, mv| {
            s.single_moves.push(mv.clone());
            let item = s.items.remove(mv.from_index);
            s.items.insert(mv.to_index, item);
        })
        .on_drag_start(|s: &mut FlatMultiApp| {
            s.popover_open = false;
            s.drag_starts.push(s.sortable.dragging_ids().to_vec());
        });
    if s.use_multi_handler {
        list = list.on_move_multi_tx(|s: &mut FlatMultiApp, mv, tx| {
            s.apply_multi(mv);
            tx.instant();
        });
    }
    let mut root = col().size(240.0, 360.0).child(list.build(&k));
    if s.popover_open {
        root = root.child(el().key("open-popover").size(40.0, 20.0));
    }
    root
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key)
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn inner_info_of<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> rune::ElementInfo {
    let suffix = format!("{}/inner", item_key(list_key, item_id));
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix))
        .unwrap_or_else(|| panic!("inner element ending with {suffix:?} should exist"))
}

fn badge_text<S: 'static>(rt: &Runtime<S>, list_key: &str) -> Option<String> {
    let key = drag_count_badge_key(list_key);
    rt.elements()
        .into_iter()
        .find(|e| e.path.contains(&key) && e.text.is_some())
        .and_then(|e| e.text)
}

fn item_center<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> (f32, f32) {
    let r = rect_of(rt, &item_key(list_key, item_id));
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn make_layout(groups: Vec<(Option<&str>, &str, Vec<&str>)>) -> SortableLayout {
    let mut y = 0.0f32;
    let built = groups
        .into_iter()
        .map(|(id, label, items)| {
            let body_top = y;
            let built_items: Vec<SortableItemLayout> = items
                .into_iter()
                .map(|it| {
                    let rect = [0.0, y, 200.0, 32.0];
                    y += 36.0;
                    SortableItemLayout { id: it.into(), label: it.into(), rect }
                })
                .collect();
            let body_h = (y - body_top).max(32.0);
            SortableGroupLayout {
                id: id.map(str::to_owned),
                label: label.into(),
                header_rect: None,
                body_rect: Some([0.0, body_top, 200.0, body_h]),
                collapsed: false,
                items: built_items,
            }
        })
        .collect();
    SortableLayout { groups: built, viewport_rect: None, scroll_offset: 0.0, max_scroll: 0.0 }
}

#[test]
fn multi_drag_math_contiguous_non_contiguous_all_selected_and_large_selection() {
    let flat = make_layout(vec![(None, "", vec!["a", "b", "c", "d"])]);

    // Contiguous [b, c]: gaps 1, 2, 3 are no-ops; gap 0 -> 0, gap 4 -> 2.
    let bc = vec!["b".into(), "c".into()];
    assert_eq!(multi_gap_to_destination_index(&flat, None, 0, &bc), 0);
    assert!(!is_multi_move_noop(&flat, None, 0, &bc));
    for gap in [1, 2, 3] {
        let idx = multi_gap_to_destination_index(&flat, None, gap, &bc);
        assert_eq!(idx, 1, "gap {gap} maps to post-removal index 1");
        assert!(is_multi_move_noop(&flat, None, idx, &bc), "gap {gap} must be a no-op");
    }
    assert_eq!(multi_gap_to_destination_index(&flat, None, 4, &bc), 2);
    assert!(!is_multi_move_noop(&flat, None, 2, &bc));

    // Non-contiguous [a, c]: every gap coalesces and is NOT a no-op.
    let ac = vec!["a".into(), "c".into()];
    let expected = [(0, 0), (1, 0), (2, 1), (3, 1), (4, 2)];
    for (gap, to_idx) in expected {
        let idx = multi_gap_to_destination_index(&flat, None, gap, &ac);
        assert_eq!(idx, to_idx, "gap {gap}");
        assert!(!is_multi_move_noop(&flat, None, idx, &ac), "non-contiguous gap {gap} coalesces");
    }

    // All selected [a, b, c, d]: every gap is a no-op.
    let all: Vec<String> = ["a", "b", "c", "d"].into_iter().map(str::to_owned).collect();
    for gap in 0..=4 {
        let idx = multi_gap_to_destination_index(&flat, None, gap, &all);
        assert_eq!(idx, 0);
        assert!(is_multi_move_noop(&flat, None, idx, &all));
    }

    // Large selection (> 16 items) exercises the HashSet fast path.
    let labels: Vec<String> = (0..25).map(|i| format!("i{i}")).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let large = make_layout(vec![(None, "", refs)]);
    let selected: Vec<String> = labels[2..20].to_vec(); // 18 contiguous items
    assert_eq!(multi_gap_to_destination_index(&large, None, 10, &selected), 2);
    assert!(is_multi_move_noop(&large, None, 2, &selected));
    assert_eq!(multi_gap_to_destination_index(&large, None, 0, &selected), 0);
    assert!(!is_multi_move_noop(&large, None, 0, &selected));
    assert_eq!(multi_gap_to_destination_index(&large, None, 25, &selected), 7);
    assert!(!is_multi_move_noop(&large, None, 7, &selected));
}

#[test]
fn contiguous_multi_drag_noop_gaps_and_commits_preserve_list_order() {
    let app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", false),
            Row::new("b", "Beta", true),
            Row::new("c", "Gamma", true),
            Row::new("d", "Delta", false),
        ],
        SortableDragPresentation::Indicator,
    );
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Grab c (second selected row) and hover gap 2 (between b and c): must be a no-op with no bar.
    let (cx, cy) = item_center(&rt, "layers", "c");
    let (_, by) = item_center(&rt, "layers", "b");
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    assert_eq!(rt.state.sortable.dragging_ids(), &[] as &[String]);
    rt.pointer_move(cx, by + 4.0); // past b's midpoint -> gap 2 (between b and c)
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_ids(), &["b".to_owned(), "c".to_owned()]);
    assert!(find_el(&rt, "layers-drop-bar").is_none(), "no drop bar inside contiguous selection");
    // Indicator dims both b and c, leaves a and d opaque, and mounts no count badge.
    assert!((inner_info_of(&rt, "layers", "a").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&rt, "layers", "b").opacity - 0.45).abs() < 1e-3);
    assert!((inner_info_of(&rt, "layers", "c").opacity - 0.45).abs() < 1e-3);
    assert!((inner_info_of(&rt, "layers", "d").opacity - 1.0).abs() < 1e-3);
    assert!(find_el(&rt, &drag_count_badge_key("layers")).is_none());

    // Hover gap 1 (just above b) -> still no-op.
    let r_b = rect_of(&rt, &item_key("layers", "b"));
    rt.pointer_move(cx, r_b[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "layers-drop-bar").is_none(), "no drop bar right before contiguous block");

    // Hover gap 3 (just below c) -> still no-op.
    let r_d = rect_of(&rt, &item_key("layers", "d"));
    rt.pointer_move(cx, r_d[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "layers-drop-bar").is_none(), "no drop bar right after contiguous block");

    // Release on gap 3 -> no commit!
    rt.pointer_up(cx, r_d[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.multi_moves.is_empty());
    assert!(rt.state.single_moves.is_empty());
    assert_eq!(rt.state.ids(), ["a", "b", "c", "d"]);
    assert_eq!(rt.state.sortable.dragging_ids(), &[] as &[String]);

    // Drag c past d's midpoint (gap 4) -> commits [b, c] (in list order!) at post-removal index 2.
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx, r_d[1] + r_d[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "layers-drop-bar").is_some(), "drop bar shown outside contiguous block");
    rt.pointer_up(cx, r_d[1] + r_d[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids(), ["a", "d", "b", "c"]);
    assert_eq!(rt.state.multi_moves.len(), 1);
    assert_eq!(rt.state.multi_moves[0].item_ids, vec!["b", "c"]);
    assert_eq!(rt.state.multi_moves[0].to_group, None);
    assert_eq!(rt.state.multi_moves[0].to_index, 2);
    assert!(rt.state.single_moves.is_empty(), "on_move_multi supersedes on_move");

    // Drag [b, c] back to the very top (gap 0) -> post-removal index 0.
    let (bx, by) = item_center(&rt, "layers", "b");
    let r_a = rect_of(&rt, &item_key("layers", "a"));
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_move(bx, r_a[1] + 2.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, r_a[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids(), ["b", "c", "a", "d"]);
    assert_eq!(rt.state.multi_moves[1].to_index, 0);
}

#[test]
fn non_contiguous_selection_coalesces_even_at_grabbed_items_own_index() {
    let app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", false),
            Row::new("c", "Gamma", true),
            Row::new("d", "Delta", false),
        ],
        SortableDragPresentation::Indicator,
    );
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Grab a (index 0) and cross slop while staying in gap 0 (above a's midpoint):
    // single-item is_noop() would have been true, but [a, c] MUST coalesce to [a, c, b, d].
    let r_a = rect_of(&rt, &item_key("layers", "a"));
    rt.pointer_move(20.0, r_a[1] + 2.0);
    rt.pointer_down(20.0, r_a[1] + 2.0);
    rt.pointer_move(20.0, r_a[1] + 10.0); // dy=8 > SLOP=4, still < midpoint 16 -> gap 0, to_index 0
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "layers-drop-bar").is_some(), "coalescing drop shows indicator bar");
    rt.pointer_up(20.0, r_a[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids(), ["a", "c", "b", "d"]);
    assert_eq!(rt.state.multi_moves.len(), 1);
    assert_eq!(rt.state.multi_moves[0].item_ids, vec!["a", "c"]);
    assert_eq!(rt.state.multi_moves[0].to_index, 0);
}

#[test]
fn dragging_unselected_row_moves_only_that_row_without_dimming_selection() {
    let app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", true),
            Row::new("c", "Gamma", false),
        ],
        SortableDragPresentation::ghost(),
    );
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let (cx, cy) = item_center(&rt, "layers", "c");
    let r_a = rect_of(&rt, &item_key("layers", "a"));
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx, r_a[1] + 2.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.dragging_ids(), &["c".to_owned()]);
    assert!((inner_info_of(&rt, "layers", "a").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&rt, "layers", "b").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&rt, "layers", "c").opacity - DEFAULT_GHOST_SOURCE_OPACITY).abs() < 1e-3);
    assert!(find_el(&rt, &drag_count_badge_key("layers")).is_none(), "single drag has no count badge");

    rt.pointer_up(cx, r_a[1] + 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids(), ["c", "a", "b"]);
    assert_eq!(rt.state.multi_moves.len(), 1);
    assert_eq!(rt.state.multi_moves[0].item_ids, vec!["c"]);
    assert_eq!(rt.state.multi_moves[0].to_index, 0);
    assert!(rt.state.single_moves.is_empty(), "on_move_multi handles single-item moves too");
}

#[test]
fn ghost_and_lift_multi_drag_presentations_show_count_badge_and_dim_secondary_rows() {
    // 1. Ghost with custom source_opacity.
    let ghost_app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", false),
            Row::new("c", "Gamma", true),
            Row::new("d", "Delta", true),
        ],
        SortableDragPresentation::ghost_with(0.9, 0.3),
    );
    let mut grt = Runtime::new(ghost_app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    grt.frame(0.0);
    grt.frame(1.0 / 60.0);

    let (ax, ay) = item_center(&grt, "layers", "a");
    let (_, cy) = item_center(&grt, "layers", "c");
    grt.pointer_move(ax, ay);
    grt.pointer_down(ax, ay);
    grt.pointer_move(ax, cy);
    grt.frame(1.0 / 60.0);

    assert!(find_el(&grt, &drag_ghost_key("layers")).is_some());
    assert_eq!(badge_text(&grt, "layers").as_deref(), Some("3"));
    assert!((inner_info_of(&grt, "layers", "a").opacity - 0.3).abs() < 1e-3);
    assert!((inner_info_of(&grt, "layers", "b").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&grt, "layers", "c").opacity - 0.3).abs() < 1e-3);
    assert!((inner_info_of(&grt, "layers", "d").opacity - 0.3).abs() < 1e-3);

    // Cancel restores opacities and unmounts ghost + badge without committing.
    grt.cancel_pointer();
    grt.frame(1.0 / 60.0);
    assert!(find_el(&grt, &drag_ghost_key("layers")).is_none());
    assert!(find_el(&grt, &drag_count_badge_key("layers")).is_none());
    assert!((inner_info_of(&grt, "layers", "c").opacity - 1.0).abs() < 1e-3);
    assert!(grt.state.multi_moves.is_empty());

    // 2. Lift: only the grabbed row lifts (with count badge); secondary selected rows dim in place.
    let lift_app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", false),
            Row::new("c", "Gamma", true),
            Row::new("d", "Delta", false),
        ],
        SortableDragPresentation::Lift,
    );
    let mut lrt = Runtime::new(lift_app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    lrt.frame(1.0 / 60.0);

    let y_a0 = inner_info_of(&lrt, "layers", "a").rect[1];
    let y_b0 = inner_info_of(&lrt, "layers", "b").rect[1];
    let y_c0 = inner_info_of(&lrt, "layers", "c").rect[1];
    let y_d0 = inner_info_of(&lrt, "layers", "d").rect[1];

    let (ax, ay) = item_center(&lrt, "layers", "a");
    lrt.pointer_move(ax, ay);
    lrt.pointer_down(ax, ay);
    lrt.pointer_move(ax, ay + 80.0);
    lrt.frame(1.0 / 60.0);

    assert!((inner_info_of(&lrt, "layers", "a").rect[1] - (y_a0 + 80.0)).abs() < 0.5);
    assert!((inner_info_of(&lrt, "layers", "a").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&lrt, "layers", "b").rect[1] - y_b0).abs() < 0.5, "siblings stay in place");
    assert!((inner_info_of(&lrt, "layers", "b").opacity - 1.0).abs() < 1e-3);
    assert!((inner_info_of(&lrt, "layers", "c").rect[1] - y_c0).abs() < 0.5, "secondary stays in place");
    assert!((inner_info_of(&lrt, "layers", "c").opacity - 0.45).abs() < 1e-3, "secondary dims in place");
    assert!((inner_info_of(&lrt, "layers", "d").rect[1] - y_d0).abs() < 0.5);
    assert_eq!(badge_text(&lrt, "layers").as_deref(), Some("2"));
    assert!(find_el(&lrt, "layers-drop-bar").is_some(), "multi-drag Lift shows drop bar");

    lrt.pointer_up(ax, ay + 80.0);
    lrt.frame(1.0 / 60.0);
    assert!(find_el(&lrt, &drag_count_badge_key("layers")).is_none());
    assert!((inner_info_of(&lrt, "layers", "c").opacity - 1.0).abs() < 1e-3);
    assert_eq!(lrt.state.multi_moves.len(), 1);
    assert_eq!(lrt.state.multi_moves[0].item_ids, vec!["a", "c"]);
}

#[test]
fn on_drag_start_fires_once_past_slop_and_not_on_click_or_keyboard_lift() {
    let app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", true),
            Row::new("c", "Gamma", false),
        ],
        SortableDragPresentation::Indicator,
    );
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "open-popover").is_some());

    // Normal click (move within SLOP < 4pt): on_drag_start must NOT fire.
    let (ax, ay) = item_center(&rt, "layers", "a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax, ay + 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag_starts.is_empty());
    assert!(rt.state.popover_open);
    rt.pointer_up(ax, ay + 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag_starts.is_empty());

    // Keyboard lift: clear click focus on "a" so Tab focuses "a" cleanly; on_drag_start must NOT
    // fire, and on_move_multi receives single-item commit.
    rt.update(|_, tx| tx.blur());
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_ids(), &["a".to_owned()]);
    assert!(rt.state.drag_starts.is_empty());
    rt.key(KeyEvent::from(Key::Down));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi_moves.len(), 1);
    assert_eq!(rt.state.multi_moves[0].item_ids, vec!["a"]);
    assert_eq!(rt.state.multi_moves[0].to_index, 1);

    // Direct Alt+ArrowUp also routes through on_move_multi without firing on_drag_start.
    rt.key(KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi_moves.len(), 2);
    assert_eq!(rt.state.multi_moves[1].item_ids, vec!["a"]);
    assert_eq!(rt.state.multi_moves[1].to_index, 0);
    assert!(rt.state.drag_starts.is_empty());

    // Pointer drag crossing SLOP: fires ONCE with dragging_ids populated, closes popover immediately.
    let (ax, ay) = item_center(&rt, "layers", "a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax, ay + 6.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag_starts, vec![vec!["a".to_owned(), "b".to_owned()]]);
    assert!(!rt.state.popover_open);
    assert!(find_el(&rt, "open-popover").is_none(), "popover unmounted on drag start frame");

    // Further moves during the same drag do NOT re-fire on_drag_start.
    rt.pointer_move(ax, ay + 40.0);
    rt.pointer_move(ax, ay + 80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag_starts.len(), 1);
    rt.pointer_up(ax, ay + 80.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn cross_group_multi_drag_moves_into_group_empty_group_and_header() {
    struct Group {
        id: String,
        label: String,
        items: Vec<Row>,
    }
    struct App {
        groups: Vec<Group>,
        sortable: SortableState,
        moves: Vec<SortableMultiMove>,
    }
    impl App {
        fn apply(&mut self, mv: SortableMultiMove) {
            self.moves.push(mv.clone());
            let mut pulled = Vec::new();
            for id in &mv.item_ids {
                for g in &mut self.groups {
                    if let Some(pos) = g.items.iter().position(|r| &r.id == id) {
                        pulled.push(g.items.remove(pos));
                        break;
                    }
                }
            }
            let target = self
                .groups
                .iter_mut()
                .find(|g| Some(g.id.as_str()) == mv.to_group.as_deref())
                .expect("target group exists");
            let at = mv.to_index.min(target.items.len());
            for (i, row) in pulled.into_iter().enumerate() {
                target.items.insert(at + i, row);
            }
        }
        fn ids(&self, gid: &str) -> Vec<&str> {
            self.groups
                .iter()
                .find(|g| g.id == gid)
                .map(|g| g.items.iter().map(|r| r.id.as_str()).collect())
                .unwrap_or_default()
        }
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("gboard")
            .groups(s.groups.iter().map(|g| {
                SortableGroup::new(&g.id, &g.label).items(g.items.iter().map(|r| {
                    SortableItem::new(&r.id, &r.label, el().w_full().h(32.0).child(text(&r.label)))
                        .selected(r.selected)
                }))
            }))
            .gap(4.0)
            .group_gap(12.0)
            .drag_presentation(SortableDragPresentation::Indicator)
            .state(&s.sortable, |s: &mut App| &mut s.sortable)
            .on_move_multi(|s: &mut App, mv| s.apply(mv))
            .build(&k);
        col().size(240.0, 420.0).child(list)
    }

    let app = App {
        groups: vec![
            Group {
                id: "todo".into(),
                label: "To Do".into(),
                items: vec![Row::new("t1", "T1", true), Row::new("t2", "T2", false)],
            },
            Group { id: "empty".into(), label: "Empty".into(), items: vec![] },
            Group {
                id: "done".into(),
                label: "Done".into(),
                items: vec![Row::new("d1", "D1", true), Row::new("d2", "D2", false)],
            },
        ],
        sortable: SortableState::new(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Drag cross-group selection [t1, d1] onto "done" header -> appends after remaining d2 (to_index = 1).
    let (tx, ty) = item_center(&rt, "gboard", "t1");
    let hdr_done = rect_of(&rt, &group_header_key("gboard", "done"));
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx, hdr_done[1] + hdr_done[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!((inner_info_of(&rt, "gboard", "t1").opacity - 0.45).abs() < 1e-3);
    assert!((inner_info_of(&rt, "gboard", "d1").opacity - 0.45).abs() < 1e-3);
    assert!((inner_info_of(&rt, "gboard", "t2").opacity - 1.0).abs() < 1e-3);
    rt.pointer_up(tx, hdr_done[1] + hdr_done[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("todo"), ["t2"]);
    assert_eq!(rt.state.ids("done"), ["d2", "t1", "d1"]);
    assert_eq!(rt.state.moves[0].item_ids, vec!["t1", "d1"]);
    assert_eq!(rt.state.moves[0].to_group.as_deref(), Some("done"));
    assert_eq!(rt.state.moves[0].to_index, 1);

    // Drag contiguous [t1, d1] into empty group -> to_index = 0.
    let (tx, ty) = item_center(&rt, "gboard", "t1");
    let empty_r = rect_of(&rt, "gboard-empty-empty");
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx, empty_r[1] + empty_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(tx, empty_r[1] + empty_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("empty"), ["t1", "d1"]);
    assert_eq!(rt.state.ids("done"), ["d2"]);
    assert_eq!(rt.state.moves[1].to_group.as_deref(), Some("empty"));
    assert_eq!(rt.state.moves[1].to_index, 0);
}

#[test]
fn sortable_label_defaults_custom_overrides_and_blank_fallback() {
    // 1. Default English matches legacy strings byte-for-byte.
    assert_eq!(resolve_label(None, SortableLabel::DropItemsHere), "Drop items here");
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceLift { item: "Alpha", group: None, position: 1, total: 3 }
        ),
        "Picked up Alpha, position 1 of 3. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
    );
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceLift {
                item: "Alpha",
                group: Some("To Do"),
                position: 1,
                total: 2,
            }
        ),
        "Picked up Alpha in To Do, position 1 of 2. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
    );
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceMovePreview {
                item: "Alpha",
                group: Some("To Do"),
                position: 2,
                total: 2,
            }
        ),
        "Alpha, To Do, position 2 of 2"
    );
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceDrop { item: "Alpha", group: None, position: 2, total: 3 }
        ),
        "Dropped Alpha at position 2 of 3"
    );
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceKept { item: "Alpha", group: Some("G"), position: 1, total: 2 }
        ),
        "Alpha kept in G, position 1 of 2"
    );
    assert_eq!(
        resolve_label(
            None,
            SortableLabel::AnnounceDirectMove {
                item: "Alpha",
                group: Some("Done"),
                position: 1,
                total: 1,
            }
        ),
        "Moved Alpha to Done, position 1 of 1"
    );
    assert_eq!(
        resolve_label(None, SortableLabel::AnnounceCancelled { item: "Alpha" }),
        "Reorder cancelled. Alpha returned to original position."
    );

    // 2. Blank / whitespace returns fall back cleanly to defaults.
    let blank_fn: LabelsFn = Rc::new(|l| match l {
        SortableLabel::DropItemsHere => Some("   ".into()),
        SortableLabel::AnnounceCancelled { .. } => Some(String::new()),
        _ => None,
    });
    assert_eq!(resolve_label(Some(&blank_fn), SortableLabel::DropItemsHere), "Drop items here");
    assert_eq!(
        resolve_label(Some(&blank_fn), SortableLabel::AnnounceCancelled { item: "Alpha" }),
        "Reorder cancelled. Alpha returned to original position."
    );

    // 3. End-to-end runtime localization for placeholder, AccessKit actions, and all 6 announcements.
    struct LocApp {
        items: Vec<Row>,
        sortable: SortableState,
    }
    fn loc_view(s: &LocApp, _: &mut Cx<LocApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("loc")
            .groups([
                SortableGroup::new("g1", "Liste").items(s.items.iter().map(|r| {
                    SortableItem::new(&r.id, &r.label, el().w_full().h(32.0).child(text(&r.label)))
                })),
                SortableGroup::new("empty", "Leer"),
            ])
            .state(&s.sortable, |s: &mut LocApp| &mut s.sortable)
            .on_move(|s: &mut LocApp, mv| {
                let it = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, it);
            })
            .labels(|label| match label {
                SortableLabel::MoveUp => Some("Hoch".into()),
                SortableLabel::MoveDown => Some("Runter".into()),
                SortableLabel::DropItemsHere => Some("Hier ablegen".into()),
                SortableLabel::AnnounceLift { item, group, position, total } => {
                    Some(format!("Aufgehoben:{item}:{group:?}:{position}/{total}"))
                }
                SortableLabel::AnnounceMovePreview { item, group, position, total } => {
                    Some(format!("Vorschau:{item}:{group:?}:{position}/{total}"))
                }
                SortableLabel::AnnounceDrop { item, group, position, total } => {
                    Some(format!("Abgelegt:{item}:{group:?}:{position}/{total}"))
                }
                SortableLabel::AnnounceKept { item, group, position, total } => {
                    Some(format!("Geblieben:{item}:{group:?}:{position}/{total}"))
                }
                SortableLabel::AnnounceDirectMove { item, group, position, total } => {
                    Some(format!("Verschoben:{item}:{group:?}:{position}/{total}"))
                }
                SortableLabel::AnnounceCancelled { item } => Some(format!("Abgebrochen:{item}")),
            })
            .build(&k);
        col().size(240.0, 260.0).child(list)
    }

    let app = LocApp {
        items: vec![Row::new("a", "Eins", false), Row::new("b", "Zwei", false)],
        sortable: SortableState::new(),
    };
    let mut rt = Runtime::new(app, loc_view, (240.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Empty-group placeholder text is localized.
    assert!(
        rt.elements().iter().any(|e| e.text.as_deref() == Some("Hier ablegen")),
        "empty placeholder uses SortableLabel::DropItemsHere"
    );

    // AccessKit custom actions are localized.
    let tree = rt.accessibility_tree();
    let actions = |name: &str| -> Vec<String> {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(name))
            .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
            .unwrap_or_default()
    };
    assert_eq!(actions("Eins"), vec!["Runter"]);
    assert_eq!(actions("Zwei"), vec!["Hoch", "Runter"]);

    // Lift -> Kept.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Aufgehoben:Eins:Some(\"Liste\"):1/2"));

    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Geblieben:Eins:Some(\"Liste\"):1/2"));

    // Lift -> MovePreview -> Drop.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Vorschau:Eins:Some(\"Liste\"):2/2"));

    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Abgelegt:Eins:Some(\"Liste\"):2/2"));

    // Lift -> Cancel.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Abgebrochen:Eins"));

    // Direct Alt+ArrowUp.
    rt.key(KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.announcement(), Some("Verschoben:Eins:Some(\"Liste\"):1/2"));
}

#[test]
fn single_item_on_move_still_works_when_on_move_multi_is_unset() {
    let mut app = FlatMultiApp::new(
        vec![Row::new("a", "Alpha", false), Row::new("b", "Beta", false)],
        SortableDragPresentation::Lift,
    );
    app.use_multi_handler = false;
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let (ax, ay) = item_center(&rt, "layers", "a");
    let r_b = rect_of(&rt, &item_key("layers", "b"));
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax, r_b[1] + r_b[3] - 2.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ax, r_b[1] + r_b[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids(), ["b", "a"]);
    assert_eq!(rt.state.single_moves.len(), 1);
    assert_eq!(rt.state.single_moves[0].item_id, "a");
    assert_eq!(rt.state.single_moves[0].to_index, 1);
}

#[test]
fn multi_drag_does_not_invoke_single_item_on_move() {
    let mut app = FlatMultiApp::new(
        vec![
            Row::new("a", "Alpha", true),
            Row::new("b", "Beta", true),
            Row::new("c", "Gamma", false),
        ],
        SortableDragPresentation::Indicator,
    );
    app.use_multi_handler = false;
    let mut rt = Runtime::new(app, flat_multi_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let (ax, ay) = item_center(&rt, "layers", "a");
    let r_c = rect_of(&rt, &item_key("layers", "c"));
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax, r_c[1] + r_c[3] - 2.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ax, r_c[1] + r_c[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.single_moves.is_empty(), "single-item on_move must not fire for multi-item drop");
    assert_eq!(rt.state.ids(), ["a", "b", "c"]);
}

#[test]
fn on_drag_start_tx_receives_tx_when_crossing_slop() {
    struct App {
        sortable: SortableState,
        started: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("txstart")
            .items([
                SortableItem::new("a", "A", el().w_full().h(32.0)),
                SortableItem::new("b", "B", el().w_full().h(32.0)),
            ])
            .state(&s.sortable, |s: &mut App| &mut s.sortable)
            .on_drag_start_tx(|s: &mut App, tx| {
                s.started += 1;
                tx.instant();
            })
            .build(&k);
        col().size(200.0, 120.0).child(list)
    }
    let mut rt = Runtime::new(
        App { sortable: SortableState::new(), started: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let (ax, ay) = item_center(&rt, "txstart", "a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax, ay + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.started, 1);
    rt.pointer_up(ax, ay + 10.0);
    rt.frame(1.0 / 60.0);
}
