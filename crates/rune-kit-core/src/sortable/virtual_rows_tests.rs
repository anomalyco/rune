//! Deterministic unit and headless runtime tests for virtualized flat rows on [`SortableList`].

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, ScrollSpec, col, el,
    text,
};

use super::*;
use crate::Kit;

#[derive(Clone, Debug)]
struct VRow {
    id: String,
    label: String,
    height: f32,
    folder: bool,
}

impl VRow {
    fn fixed(i: usize, h: f32) -> Self {
        Self { id: format!("r{i}"), label: format!("Row {i}"), height: h, folder: i % 10 == 0 }
    }
}

struct VApp {
    rows: Vec<VRow>,
    version: u64,
    selected: HashSet<String>,
    use_selected_pred: bool,
    use_heights: bool,
    use_multi: bool,
    use_drop_onto: bool,
    inline_button: bool,
    outside_button: bool,
    overscan: Option<(f32, f32)>,
    scroll_mode: TestScrollMode,
    presentation: SortableDragPresentation,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    multi_moves: Vec<SortableMultiMove>,
    drops_onto: Vec<SortableDropOnto>,
    drag_starts: Vec<Vec<String>>,
    builds: Rc<Cell<usize>>,
    built_ids: Rc<std::cell::RefCell<HashSet<String>>>,
}

#[derive(Clone, Copy)]
enum TestScrollMode {
    Auto,
    External,
    DisabledInsideOuter,
    CustomSpec,
}

impl VApp {
    fn new(count: usize, height: f32) -> Self {
        Self {
            rows: (0..count).map(|i| VRow::fixed(i, height)).collect(),
            version: 0,
            selected: HashSet::new(),
            use_selected_pred: false,
            use_heights: false,
            use_multi: false,
            use_drop_onto: false,
            inline_button: false,
            outside_button: false,
            overscan: Some((0.25, 0.1)),
            scroll_mode: TestScrollMode::Auto,
            presentation: SortableDragPresentation::Lift,
            sortable: SortableState::new(),
            moves: Vec::new(),
            multi_moves: Vec::new(),
            drops_onto: Vec::new(),
            drag_starts: Vec::new(),
            builds: Rc::new(Cell::new(0)),
            built_ids: Rc::new(std::cell::RefCell::new(HashSet::new())),
        }
    }

    fn apply_single(&mut self, mv: SortableMove) {
        self.moves.push(mv.clone());
        let item = self.rows.remove(mv.from_index);
        self.rows.insert(mv.to_index, item);
        self.version += 1;
    }

    fn apply_multi(&mut self, mv: SortableMultiMove) {
        self.multi_moves.push(mv.clone());
        let mut pulled = Vec::with_capacity(mv.item_ids.len());
        for id in &mv.item_ids {
            if let Some(pos) = self.rows.iter().position(|r| &r.id == id) {
                pulled.push(self.rows.remove(pos));
            }
        }
        let at = mv.to_index.min(self.rows.len());
        for (offset, row) in pulled.into_iter().enumerate() {
            self.rows.insert(at + offset, row);
        }
        self.version += 1;
    }
}

fn v_view(s: &VApp, _: &mut Cx<VApp>) -> El {
    let k = Kit::neutral(true);
    let builds = s.builds.clone();
    let built_ids = s.built_ids.clone();
    let use_drop_onto = s.use_drop_onto;
    let inline_button = s.inline_button;
    let use_selected_pred = s.use_selected_pred;

    let mut list = SortableList::new("vlist")
        .label("Virtual list")
        .gap(4.0)
        .drag_presentation(s.presentation)
        .virtual_rows(
            s.rows.len(),
            32.0,
            |s: &VApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
            move |s: &VApp, i| {
                let r = &s.rows[i];
                builds.set(builds.get() + 1);
                built_ids.borrow_mut().insert(r.id.clone());
                let mut content = el().w_full().h(r.height).child(text(&r.label));
                if inline_button {
                    content = content.child(
                        el().key(format!("btn-{}", r.id))
                            .size(20.0, 20.0)
                            .focusable(true)
                            .on_press(|_: &mut VApp| {}),
                    );
                }
                let mut item = SortableItem::new(&r.id, &r.label, content);
                if use_drop_onto && r.folder {
                    item = item.allow_drop_onto(true);
                }
                if !use_selected_pred && s.selected.contains(&r.id) {
                    item = item.selected(true);
                }
                item
            },
        )
        .virtual_rows_version(s.version)
        .state(&s.sortable, |s: &mut VApp| &mut s.sortable)
        .on_drag_start(|s: &mut VApp| {
            s.drag_starts.push(s.sortable.dragging_ids().to_vec());
        });

    if s.use_heights {
        list = list.virtual_row_heights(|s: &VApp, i| s.rows[i].height);
    }
    if let Some((ov, edge)) = s.overscan {
        list = list.virtual_overscan(ov, edge);
    }
    if s.use_selected_pred {
        list = list.virtual_selected(|s: &VApp, i| s.selected.contains(&s.rows[i].id));
    }
    if s.use_multi {
        list = list.on_move_multi_tx(|s: &mut VApp, mv, tx| {
            s.apply_multi(mv);
            tx.instant();
        });
    } else {
        list = list.on_move_tx(|s: &mut VApp, mv, tx| {
            s.apply_single(mv);
            tx.instant();
        });
    }
    if s.use_drop_onto {
        list = list.on_drop_onto(|s: &mut VApp, onto| {
            s.drops_onto.push(onto);
        });
    }

    let built = match s.scroll_mode {
        TestScrollMode::Auto => list.build(&k),
        TestScrollMode::CustomSpec => list.scroll(ScrollSpec { stick_bottom: false }).build(&k),
        TestScrollMode::External => {
            let inner = list.scroll_viewport_key("ext-scroll").build(&k);
            watch_scroll_viewport(
                col().key("ext-scroll").w_full().h_full().scroll(ScrollSpec::default()).child(inner),
                "vlist",
            )
        }
        TestScrollMode::DisabledInsideOuter => {
            let inner = list.scrollable(false).build(&k);
            col().key("outer-scroll").w_full().h_full().scroll(ScrollSpec::default()).child(inner)
        }
    };

    let mut root = col().w_full().h_full();
    if s.outside_button {
        root = root.child(
            el().key("outside-btn")
                .size(60.0, 24.0)
                .focusable(true)
                .on_press(|_: &mut VApp| {}),
        );
    }
    root.child(col().w_full().grow(1.0).min_h(0.0).child(built))
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_rect(rt, key).unwrap_or_else(|| panic!("element {key:?} should exist"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.presented_focus_key().map(str::to_owned)
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::accesskit::Live::Polite))
                .then(|| n.label().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn virtual_rows_mounts_only_visible_window() {
    let app = VApp::new(500, 32.0);
    let mut rt = Runtime::new(app, v_view, (260.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let total_builds = rt.state.builds.get();
    let unique_built = rt.state.built_ids.borrow().len();
    assert!(
        total_builds < 60 && unique_built < 30,
        "only the mounted window should build (got total_builds={total_builds}, unique={unique_built} for 500 rows)"
    );
    assert!(find_rect(&rt, &item_key("vlist", "r0")).is_some());
    assert!(find_rect(&rt, &item_key("vlist", "r450")).is_none());
}

#[test]
fn virtual_rows_auto_enables_scroll_viewport_and_allows_overrides() {
    // Default Auto mode creates the built-in vertical scroll viewport.
    let mut rt_auto = Runtime::new(VApp::new(100, 32.0), v_view, (240.0, 180.0), Env::new(true, 1.0));
    rt_auto.frame(0.0);
    assert!(find_rect(&rt_auto, &scroll_viewport_key("vlist")).is_some());

    // Custom ScrollSpec keeps built-in viewport.
    let mut app_spec = VApp::new(100, 32.0);
    app_spec.scroll_mode = TestScrollMode::CustomSpec;
    let mut rt_spec = Runtime::new(app_spec, v_view, (240.0, 180.0), Env::new(true, 1.0));
    rt_spec.frame(0.0);
    assert!(find_rect(&rt_spec, &scroll_viewport_key("vlist")).is_some());

    // External scroll_viewport_key skips the built-in viewport.
    let mut app_ext = VApp::new(100, 32.0);
    app_ext.scroll_mode = TestScrollMode::External;
    let mut rt_ext = Runtime::new(app_ext, v_view, (240.0, 180.0), Env::new(true, 1.0));
    rt_ext.frame(0.0);
    assert!(find_rect(&rt_ext, "ext-scroll").is_some());
    assert!(find_rect(&rt_ext, &scroll_viewport_key("vlist")).is_none());

    // Explicit scrollable(false) omits built-in viewport inside an outer scroller.
    let mut app_off = VApp::new(100, 32.0);
    app_off.scroll_mode = TestScrollMode::DisabledInsideOuter;
    let mut rt_off = Runtime::new(app_off, v_view, (240.0, 180.0), Env::new(true, 1.0));
    rt_off.frame(0.0);
    assert!(find_rect(&rt_off, "outer-scroll").is_some());
    assert!(find_rect(&rt_off, &scroll_viewport_key("vlist")).is_none());
}

#[test]
fn virtual_row_heights_and_version_support_variable_rows() {
    let mut app = VApp::new(300, 32.0);
    app.use_heights = true;
    for (i, row) in app.rows.iter_mut().enumerate() {
        row.height = match i % 3 {
            0 => 24.0,
            1 => 48.0,
            _ => 72.0,
        };
    }
    let mut rt = Runtime::new(app, v_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert!((rect_of(&rt, &item_key("vlist", "r0"))[3] - 24.0).abs() < 0.5);
    assert!((rect_of(&rt, &item_key("vlist", "r1"))[3] - 48.0).abs() < 0.5);
    assert!((rect_of(&rt, &item_key("vlist", "r2"))[3] - 72.0).abs() < 0.5);
    assert!(rt.state.built_ids.borrow().len() < 30);

    // Jump straight to the last row via scroll_into_view using exact variable heights.
    rt.update(|_, tx| tx.scroll_into_view(item_key("vlist", "r299")));
    step_frames(&mut rt, 3);
    let r299 = rect_of(&rt, &item_key("vlist", "r299"));
    assert!((r299[3] - 72.0).abs() < 0.5);
    assert!(r299[1] >= -1.0 && r299[1] + r299[3] <= 201.0);
    assert!(
        rt.state.built_ids.borrow().len() < 60,
        "jumping to end must not build middle rows (built={})",
        rt.state.built_ids.borrow().len()
    );
}

#[test]
fn partial_layout_gap_from_midpoints_starts_at_first_measured_row() {
    let mut items = Vec::new();
    for i in 0..60 {
        let rect = if (40..50).contains(&i) {
            [0.0, (i - 40) as f32 * 36.0, 240.0, 32.0]
        } else {
            [0.0; 4]
        };
        items.push(SortableItemLayout { id: format!("r{i}"), label: format!("R{i}"), rect });
    }
    let layout = SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([0.0, 0.0, 240.0, 2160.0]),
            collapsed: false,
            items,
        }],
        viewport_rect: Some([0.0, 0.0, 240.0, 200.0]),
        scroll_offset: 1440.0,
        max_scroll: 1960.0,
    };

    // Above row 40's midpoint (16.0) must resolve to gap 40, never jump to gap 0.
    let target = resolve_pointer_target(&layout, Some("other"), 0, 4.0)
        .or_else(|| resolve_pointer_target(&layout, None, 0, 4.0))
        .expect("target");
    assert_eq!(target.gap, 40);

    let target_mid = resolve_pointer_target(&layout, None, 0, 20.0).expect("target");
    assert_eq!(target_mid.gap, 41);
    assert_eq!(target_mid.index, 40);
}

#[test]
fn virtual_pointer_drag_survives_offscreen_scroll_in_ghost_and_lift_modes() {
    for presentation in [SortableDragPresentation::ghost(), SortableDragPresentation::Lift] {
        let mut app = VApp::new(200, 32.0);
        app.presentation = presentation;
        let mut rt = Runtime::new(app, v_view, (260.0, 200.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let r0 = rect_of(&rt, &item_key("vlist", "r0"));
        let sx = r0[0] + 24.0;
        let sy = r0[1] + 16.0;
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_move(sx, sy + 12.0);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.dragging_id(), Some("r0"));
        assert_eq!(rt.state.drag_starts.len(), 1);

        // Scroll far down so r0 leaves the mounted virtual window completely.
        rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 100.0 * 36.0));
        step_frames(&mut rt, 3);
        assert!(
            find_rect(&rt, &item_key("vlist", "r0")).is_none(),
            "r0 should be unmounted after scrolling 100 rows down ({presentation:?})"
        );
        assert_eq!(
            rt.state.sortable.dragging_id(),
            Some("r0"),
            "pointer drag must survive unmounting of dragged virtual row ({presentation:?})"
        );
        // Move pointer slightly so view rebuilds with offscreen floating ghost/lift copy.
        let r100 = rect_of(&rt, &item_key("vlist", "r100"));
        rt.pointer_move(sx, r100[1] + 4.0);
        step_frames(&mut rt, 2);
        assert!(
            find_rect(&rt, &drag_ghost_key("vlist")).is_some(),
            "floating copy must remain visible while dragged row is offscreen ({presentation:?})"
        );
        // Upper half of the first visible row (r100) must target gap 100, NOT gap 0!
        let target_top = rt.state.sortable.target().expect("active target").clone();
        assert_eq!(target_top.gap, 100, "must not jump to gap 0 ({presentation:?})");
        assert_eq!(target_top.index, 99);

        // Drop below lower half of r102 -> gap 103 -> post-removal index 102.
        let r102 = rect_of(&rt, &item_key("vlist", "r102"));
        let drop_y = r102[1] + r102[3] * 0.8;
        rt.pointer_move(sx, drop_y);
        step_frames(&mut rt, 1);
        rt.pointer_up(sx, drop_y);
        step_frames(&mut rt, 2);

        assert!(!rt.state.sortable.is_active());
        assert_eq!(rt.state.moves.len(), 1, "expected 1 move for {presentation:?}");
        assert_eq!(rt.state.moves[0].item_id, "r0");
        assert_eq!(rt.state.moves[0].from_index, 0);
        assert_eq!(rt.state.moves[0].to_index, 102);
        assert_eq!(rt.state.rows[102].id, "r0");
    }
}

#[test]
fn virtual_edge_auto_scroll_survives_source_unmount_and_drops_accurately() {
    let mut app = VApp::new(200, 32.0);
    app.overscan = Some((0.1, 0.05));
    app.presentation = SortableDragPresentation::ghost();
    let mut rt = Runtime::new(app, v_view, (240.0, 160.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    let r0 = rect_of(&rt, &item_key("vlist", "r0"));
    let sx = r0[0] + 20.0;
    let sy = r0[1] + 16.0;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, 158.0);
    step_frames(&mut rt, 60);

    assert!(
        find_rect(&rt, &item_key("vlist", "r0")).is_none(),
        "edge auto-scroll should have moved past r0's mounted window"
    );
    assert_eq!(
        rt.state.sortable.dragging_id(),
        Some("r0"),
        "held drag and drag_repeat auto-scroll must survive r0 unmounting"
    );

    // Pick a currently visible row near the middle of the viewport and drop below its midpoint.
    let visible_row = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key?;
            let id = key.strip_prefix("vlist-item-")?;
            (e.rect[1] >= 20.0 && e.rect[1] + e.rect[3] <= 140.0 && id != "r0")
                .then(|| (id.to_owned(), e.rect))
        })
        .next()
        .expect("a visible row should be mounted inside viewport after auto-scroll");
    let expected_idx: usize = visible_row.0.strip_prefix('r').unwrap().parse().unwrap();
    assert!(expected_idx >= 6, "should have scrolled well down the list (got r{expected_idx})");

    let drop_y = visible_row.1[1] + visible_row.1[3] * 0.75;
    rt.pointer_move(sx, drop_y);
    step_frames(&mut rt, 1);
    rt.pointer_up(sx, drop_y);
    step_frames(&mut rt, 2);

    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].item_id, "r0");
    assert_eq!(rt.state.moves[0].from_index, 0);
    assert_eq!(rt.state.moves[0].to_index, expected_idx);
    assert_eq!(rt.state.rows[expected_idx].id, "r0");

    // Verify auto-scroll stopped after release.
    let landed_y = rect_of(&rt, &item_key("vlist", "r0"))[1];
    step_frames(&mut rt, 15);
    assert!((rect_of(&rt, &item_key("vlist", "r0"))[1] - landed_y).abs() < 0.5);
}

#[test]
fn virtual_multi_drag_includes_offscreen_selected_rows_via_predicate() {
    let mut app = VApp::new(300, 32.0);
    app.use_selected_pred = true;
    app.use_multi = true;
    app.presentation = SortableDragPresentation::ghost();
    app.selected.insert("r1".into());
    app.selected.insert("r3".into());
    app.selected.insert("r250".into());

    let mut rt = Runtime::new(app, v_view, (260.0, 200.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);
    assert!(!rt.state.built_ids.borrow().contains("r250"), "offscreen selected row must not build");

    let r1 = rect_of(&rt, &item_key("vlist", "r1"));
    let sx = r1[0] + 20.0;
    let sy = r1[1] + 16.0;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, sy + 12.0);
    step_frames(&mut rt, 2);

    assert_eq!(rt.state.sortable.dragging_ids(), &["r1", "r3", "r250"]);
    assert_eq!(rt.state.drag_starts, vec![vec!["r1", "r3", "r250"]]);
    assert!(
        !rt.state.built_ids.borrow().contains("r250"),
        "offscreen selected row must still never be constructed by build_row"
    );

    // Scroll down to row 100 (r1 and r3 above, r250 still below) and drop above r102 (gap 102).
    rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 100.0 * 36.0));
    step_frames(&mut rt, 3);
    assert!(find_rect(&rt, &item_key("vlist", "r1")).is_none());

    let r102 = rect_of(&rt, &item_key("vlist", "r102"));
    let drop_y = r102[1] + 4.0;
    rt.pointer_move(sx, drop_y);
    step_frames(&mut rt, 1);
    rt.pointer_up(sx, drop_y);
    step_frames(&mut rt, 2);

    // r1 and r3 were before gap 102 (removed_before = 2), r250 was after -> to_index = 100.
    assert_eq!(rt.state.multi_moves.len(), 1);
    assert_eq!(rt.state.multi_moves[0].item_ids, vec!["r1", "r3", "r250"]);
    assert_eq!(rt.state.multi_moves[0].to_index, 100);
    assert_eq!(rt.state.rows[100].id, "r1");
    assert_eq!(rt.state.rows[101].id, "r3");
    assert_eq!(rt.state.rows[102].id, "r250");

    // Dragging an unselected row carries only that row.
    rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 102.0 * 36.0));
    step_frames(&mut rt, 3);
    let r104 = rect_of(&rt, &item_key("vlist", "r104"));
    let r103 = rect_of(&rt, &item_key("vlist", "r103"));
    rt.pointer_move(sx, r104[1] + 16.0);
    rt.pointer_down(sx, r104[1] + 16.0);
    rt.pointer_move(sx, r103[1] + 4.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.dragging_ids(), &["r104"]);
    rt.pointer_up(sx, r103[1] + 4.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.multi_moves.len(), 2);
    assert_eq!(rt.state.multi_moves[1].item_ids, vec!["r104"]);
    assert_eq!(rt.state.multi_moves[1].to_index, 104);
}

#[test]
fn virtual_drop_onto_respects_per_row_override_after_offscreen_scroll() {
    let mut app = VApp::new(200, 32.0);
    app.use_drop_onto = true;
    app.presentation = SortableDragPresentation::Indicator;
    let mut rt = Runtime::new(app, v_view, (260.0, 200.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    let r1 = rect_of(&rt, &item_key("vlist", "r1"));
    let sx = r1[0] + 20.0;
    rt.pointer_move(sx, r1[1] + 16.0);
    rt.pointer_down(sx, r1[1] + 16.0);
    rt.pointer_move(sx, r1[1] + 28.0);
    step_frames(&mut rt, 1);

    // Scroll down to folder r80 (index 80, i % 10 == 0 => allow_drop_onto = true).
    rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 79.0 * 36.0));
    step_frames(&mut rt, 3);
    assert!(find_rect(&rt, &item_key("vlist", "r1")).is_none());

    // Middle of non-folder r81 falls back to gap reordering.
    let r81 = rect_of(&rt, &item_key("vlist", "r81"));
    rt.pointer_move(sx, r81[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert!(rt.state.sortable.target().is_some());

    // Middle 50% band of folder r80 targets drop-onto.
    let r80 = rect_of(&rt, &item_key("vlist", "r80"));
    rt.pointer_move(sx, r80[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("r80"));
    assert_eq!(rt.state.sortable.target(), None);

    rt.pointer_up(sx, r80[1] + 16.0);
    step_frames(&mut rt, 1);
    assert!(rt.state.moves.is_empty());
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].item_ids, vec!["r1"]);
    assert_eq!(rt.state.drops_onto[0].target_id, "r80");
    assert_eq!(rt.state.drops_onto[0].target_group, None);
}

#[test]
fn virtual_pointer_drag_cancels_on_escape_and_row_deletion_while_offscreen() {
    // 1. Escape cancels an offscreen virtual drag.
    let mut rt = Runtime::new(VApp::new(200, 32.0), v_view, (240.0, 180.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);
    let r0 = rect_of(&rt, &item_key("vlist", "r0"));
    rt.pointer_move(r0[0] + 20.0, r0[1] + 16.0);
    rt.pointer_down(r0[0] + 20.0, r0[1] + 16.0);
    rt.pointer_move(r0[0] + 20.0, r0[1] + 30.0);
    step_frames(&mut rt, 1);
    rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 80.0 * 36.0));
    step_frames(&mut rt, 3);
    assert!(find_rect(&rt, &item_key("vlist", "r0")).is_none());
    assert!(rt.state.sortable.is_active());

    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::Escape,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        KeyEvent::from(Key::Escape),
        None,
    );
    step_frames(&mut rt, 2);
    assert!(!rt.state.sortable.is_active());
    assert!(rt.state.moves.is_empty());

    // 2. Deleting the dragged row while scrolled offscreen cancels the drag cleanly.
    let mut rt2 = Runtime::new(VApp::new(200, 32.0), v_view, (240.0, 180.0), Env::new(true, 1.0));
    step_frames(&mut rt2, 2);
    let r0 = rect_of(&rt2, &item_key("vlist", "r0"));
    rt2.pointer_move(r0[0] + 20.0, r0[1] + 16.0);
    rt2.pointer_down(r0[0] + 20.0, r0[1] + 16.0);
    rt2.pointer_move(r0[0] + 20.0, r0[1] + 30.0);
    step_frames(&mut rt2, 1);
    rt2.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vlist"), 80.0 * 36.0));
    step_frames(&mut rt2, 3);
    assert!(rt2.state.sortable.is_active());

    rt2.update(|s: &mut VApp, _| {
        s.rows.remove(0);
        s.version += 1;
    });
    step_frames(&mut rt2, 2);
    assert!(!rt2.state.sortable.is_active(), "deleting the dragged virtual row must cancel drag");
    assert!(rt2.state.moves.is_empty());
}

#[test]
fn virtual_keyboard_idle_inline_focus_and_offscreen_lift_commit_cancel() {
    let mut app = VApp::new(200, 32.0);
    app.inline_button = true;
    app.outside_button = true;
    let mut rt = Runtime::new(app, v_view, (260.0, 224.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Tab stops while idle: outside button -> row r0 -> inline btn-r0 (list container is NOT a stop).
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-btn"));

    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("vlist", "r0").as_str()));

    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn-r0"));

    // Focus r0 and lift via Space -> focus transfers to persistent list container "vlist".
    rt.update(|_, tx| tx.focus(item_key("vlist", "r0"), true));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("vlist", "r0").as_str()));

    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r0"));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("vlist"),
        "focus must move to the persistent list container while keyboard-lifted"
    );
    assert!(polite_announcements(&rt).iter().any(|m| m.contains("Row 0") && m.contains("200")));

    // PageDown steps forward by a visible page.
    rt.key(KeyEvent::from(Key::PageDown));
    step_frames(&mut rt, 2);
    let after_page = rt.state.sortable.target().expect("target").index;
    assert!(after_page >= 2, "PageDown should jump by visible page (got {after_page})");

    // End jumps to index 199, unmounting r0 while keeping focus and lift alive on "vlist".
    rt.key(KeyEvent::from(Key::End));
    step_frames(&mut rt, 3);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r0"));
    assert_eq!(rt.state.sortable.target().expect("target").index, 199);
    assert_eq!(focused_key(&rt).as_deref(), Some("vlist"));
    assert!(find_rect(&rt, &item_key("vlist", "r0")).is_none(), "r0 should unmount on End jump");

    // ArrowUp steps to index 198, Enter commits and restores focus to landed row r0.
    rt.key(KeyEvent::from(Key::Up));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.target().expect("target").index, 198);

    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 3);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), None);
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].item_id, "r0");
    assert_eq!(rt.state.moves[0].to_index, 198);
    assert_eq!(rt.state.rows[198].id, "r0");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(item_key("vlist", "r0").as_str()),
        "commit must restore focus to the landed virtual row"
    );

    // Jump back to top, lift r1 (now at index 0), press End so r1 unmounts, then Escape to cancel.
    rt.update(|_, tx| {
        tx.scroll_into_view(item_key("vlist", "r1"));
        tx.focus_when_shown(item_key("vlist", "r1"), true);
    });
    step_frames(&mut rt, 3);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("vlist", "r1").as_str()));

    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(focused_key(&rt).as_deref(), Some("vlist"));

    rt.key(KeyEvent::from(Key::End));
    step_frames(&mut rt, 3);
    assert!(find_rect(&rt, &item_key("vlist", "r1")).is_none(), "r1 should unmount on End jump");

    rt.key(KeyEvent::from(Key::Escape));
    step_frames(&mut rt, 3);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), None);
    assert_eq!(rt.state.moves.len(), 1, "cancel must not commit a move");
    assert_eq!(rt.state.rows[0].id, "r1");
    assert!(
        find_rect(&rt, &item_key("vlist", "r1")).is_some(),
        "cancel must scroll original row r1 back into view"
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(item_key("vlist", "r1").as_str()),
        "cancel must restore focus to original virtual row r1"
    );

    // Direct Alt+ArrowDown moves r1 down one slot without entering container lift.
    let alt = Mods { alt: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Down, mods: alt });
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.moves.len(), 2);
    assert_eq!(rt.state.rows[1].id, "r1");
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("vlist", "r1").as_str()));

    // Blur while lifted cancels cleanly without stealing focus from the clicked control.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r1"));
    rt.update(|_, tx| tx.focus("outside-btn", true));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), None);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-btn"));
}
