//! Unit and headless runtime tests covering:
//! - Per-item custom ghost content (`SortableItem::ghost`, `SortableItem::ghost_with`),
//! - Opt-in ghost horizontal axis lock (`SortableList::ghost_lock_x`) and viewport clamping
//!   (`SortableList::ghost_clamp_to_viewport`),
//! - Split ghost mounting (`SortableList::build_with_ghost`, `build_layered`, `inline_ghost`,
//!   `build_ghost`, and `watch_ghost_host`) for external scroll containers,
//! - Container-bounds horizontal cancel policy (`SortableState::cancel_outside_bounds_x`,
//!   `cancel_outside_x_policy`, `SortableCancelXPolicy`).

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, ScrollSpec, col, el, row, text};

use super::ghost::{GhostOptions, clamp_ghost_window_pos};
use super::*;
use crate::{Kit, root};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key)
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn flat_layout_at(x: f32, width: f32) -> SortableLayout {
    SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([x, 0.0, width, 116.0]),
            collapsed: false,
            items: vec![
                SortableItemLayout { id: "a".into(), label: "Alpha".into(), rect: [x, 0.0, width, 36.0] },
                SortableItemLayout { id: "b".into(), label: "Beta".into(), rect: [x, 40.0, width, 36.0] },
                SortableItemLayout { id: "c".into(), label: "Gamma".into(), rect: [x, 80.0, width, 36.0] },
            ],
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}

#[test]
fn custom_ghost_and_ghost_with_render_compact_size_without_forcing_source_height() {
    struct Card {
        id: String,
        label: String,
        height: f32,
        mode: u8, // 0 = default clone, 1 = .ghost(El), 2 = .ghost_with(...)
    }
    struct App {
        items: Vec<Card>,
        sortable: SortableState,
        lazy_builds: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("cg")
            .items(s.items.iter().map(|c| {
                let mut item = SortableItem::new(&c.id, &c.label, el().w_full().h(c.height).child(text(&c.label)));
                if c.mode == 1 {
                    item = item.ghost(el().key("compact-chip").size(120.0, 28.0).child(text("Compact")));
                } else if c.mode == 2 {
                    let counter = s.lazy_builds.clone();
                    item = item.ghost_with(move || {
                        counter.set(counter.get() + 1);
                        el().key("lazy-chip").size(110.0, 32.0).child(text("Lazy"))
                    });
                }
                item
            }))
            .gap(4.0)
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut App| &mut s.sortable)
            .on_move(|s: &mut App, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        col().size(240.0, 500.0).child(list)
    }

    let lazy_builds = Rc::new(Cell::new(0));
    let app = App {
        items: vec![
            Card { id: "e1".into(), label: "Expanded 1".into(), height: 180.0, mode: 1 },
            Card { id: "e2".into(), label: "Expanded 2".into(), height: 160.0, mode: 2 },
            Card { id: "def".into(), label: "Default".into(), height: 80.0, mode: 0 },
        ],
        sortable: SortableState::new(),
        lazy_builds: lazy_builds.clone(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 500.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(lazy_builds.get(), 0, "ghost_with closure must not run while idle");

    // 1. Drag item with `.ghost(El)`: ghost renders compact 120x28 chip, not 240x180 card.
    let r0 = rect_of(&rt, &item_key("cg", "e1"));
    rt.pointer_move(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_down(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_move(r0[0] + 35.0, r0[1] + 290.0);
    settle(&mut rt);

    let ghost = find_el(&rt, &drag_ghost_key("cg")).expect("custom ghost mounted");
    assert!(find_el(&rt, "compact-chip").is_some(), "custom ghost child must mount");
    assert!(
        (ghost.rect[2] - 120.0).abs() < 1.0 && (ghost.rect[3] - 28.0).abs() < 1.0,
        "custom ghost must keep compact dimensions instead of source 240x180: {:?}",
        ghost.rect
    );
    assert_eq!(lazy_builds.get(), 0, "dragging another item must not invoke e2's ghost_with");

    rt.pointer_up(r0[0] + 35.0, r0[1] + 290.0);
    settle(&mut rt);
    assert!(find_el(&rt, &drag_ghost_key("cg")).is_none());
    let ids: Vec<_> = rt.state.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["e2", "e1", "def"], "custom ghost drag must commit reorder");

    // 2. Drag item with `.ghost_with(...)`: invokes closure lazily and keeps compact 110x32 size.
    let r_e2 = rect_of(&rt, &item_key("cg", "e2"));
    rt.pointer_move(r_e2[0] + 20.0, r_e2[1] + 10.0);
    rt.pointer_down(r_e2[0] + 20.0, r_e2[1] + 10.0);
    rt.pointer_move(r_e2[0] + 25.0, r_e2[1] + 40.0);
    settle(&mut rt);

    assert!(lazy_builds.get() > 0, "ghost_with closure must run when dragged");
    let lazy_ghost = find_el(&rt, &drag_ghost_key("cg")).expect("lazy custom ghost mounted");
    assert!(find_el(&rt, "lazy-chip").is_some(), "lazy ghost child must mount");
    assert!(
        (lazy_ghost.rect[2] - 110.0).abs() < 1.0 && (lazy_ghost.rect[3] - 32.0).abs() < 1.0,
        "lazy ghost must size to 110x32 instead of source 240x160: {:?}",
        lazy_ghost.rect
    );
    rt.pointer_up(r_e2[0] + 25.0, r_e2[1] + 40.0);
    settle(&mut rt);

    // 3. Item without custom ghost preserves exact cloned-content sizing to dragged_rect().
    let r_def = rect_of(&rt, &item_key("cg", "def"));
    rt.pointer_move(r_def[0] + 20.0, r_def[1] + 12.0);
    rt.pointer_down(r_def[0] + 20.0, r_def[1] + 12.0);
    rt.pointer_move(r_def[0] + 20.0, r_def[1] - 30.0);
    settle(&mut rt);

    let def_ghost = find_el(&rt, &drag_ghost_key("cg")).expect("default cloned ghost mounted");
    assert!(
        (def_ghost.rect[2] - r_def[2]).abs() < 1.0 && (def_ghost.rect[3] - r_def[3]).abs() < 1.0,
        "default ghost must match dragged_rect() dimensions: ghost={:?}, source={:?}",
        def_ghost.rect,
        r_def
    );
    rt.pointer_up(r_def[0] + 20.0, r_def[1] - 30.0);
    settle(&mut rt);
}

#[test]
fn virtual_rows_custom_ghost_renders_compact_size_and_persists_offscreen() {
    struct VApp {
        rows: Vec<String>,
        sortable: SortableState,
    }
    fn view(s: &VApp, _: &mut Cx<VApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("vcg")
            .virtual_rows(
                s.rows.len(),
                100.0,
                |s: &VApp, i| Cow::Borrowed(s.rows[i].as_str()),
                |s: &VApp, i| {
                    let id = s.rows[i].clone();
                    let label = id.clone();
                    SortableItem::new(id, label.clone(), el().w_full().h(100.0).child(text(&label)))
                        .ghost_with(move || el().key("v-chip").size(96.0, 26.0).child(text(label)))
                },
            )
            .gap(4.0)
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut VApp| &mut s.sortable)
            .on_move(|s: &mut VApp, mv| {
                let item = s.rows.remove(mv.from_index);
                s.rows.insert(mv.to_index, item);
            })
            .build(&k);
        col().size(240.0, 240.0).child(list)
    }

    let app = VApp {
        rows: (0..20).map(|i| format!("r{i}")).collect(),
        sortable: SortableState::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    let r0 = rect_of(&rt, &item_key("vcg", "r0"));
    rt.pointer_move(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_down(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_move(r0[0] + 20.0, r0[1] + 80.0);
    settle(&mut rt);

    let ghost = find_el(&rt, &drag_ghost_key("vcg")).expect("virtual custom ghost mounted");
    assert!(find_el(&rt, "v-chip").is_some());
    assert!(
        (ghost.rect[2] - 96.0).abs() < 1.0 && (ghost.rect[3] - 26.0).abs() < 1.0,
        "virtual custom ghost must keep compact 96x26 size: {:?}",
        ghost.rect
    );
    // Scroll source row r0 far offscreen: cached compact custom ghost must remain mounted at 96x26.
    rt.wheel(r0[0] + 20.0, r0[1] + 80.0, -500.0);
    settle(&mut rt);
    let ghost_offscreen = find_el(&rt, &drag_ghost_key("vcg")).expect("virtual custom ghost persists offscreen");
    assert!(
        (ghost_offscreen.rect[2] - 96.0).abs() < 1.0 && (ghost_offscreen.rect[3] - 26.0).abs() < 1.0,
        "offscreen virtual custom ghost must keep 96x26 size: {:?}",
        ghost_offscreen.rect
    );
    rt.pointer_up(r0[0] + 20.0, r0[1] + 80.0);
    settle(&mut rt);
    assert!(find_el(&rt, &drag_ghost_key("vcg")).is_none());
}

#[test]
fn clamp_ghost_window_pos_unit_axis_lock_and_bounds_edge_cases() {
    let bounds = Some([40.0, 30.0, 180.0, 140.0]);
    let size = [180.0, 32.0];

    // Default unconstrained 2D passes raw coordinates straight through.
    assert_eq!(
        clamp_ghost_window_pos([300.0, -50.0], Some(40.0), bounds, size, GhostOptions::default()),
        [300.0, -50.0]
    );

    // Axis lock only pins X to locked_x while leaving Y unconstrained.
    assert_eq!(
        clamp_ghost_window_pos(
            [300.0, -50.0],
            Some(40.0),
            bounds,
            size,
            GhostOptions { lock_x: true, clamp_to_viewport: false },
        ),
        [40.0, -50.0]
    );

    // Clamp only constrains both axes inside [bx..=bx+bw-gw] and [by..=by+bh-gh].
    assert_eq!(
        clamp_ghost_window_pos(
            [300.0, 500.0],
            Some(40.0),
            bounds,
            [100.0, 32.0],
            GhostOptions { lock_x: false, clamp_to_viewport: true },
        ),
        [120.0, 138.0]
    );
    assert_eq!(
        clamp_ghost_window_pos(
            [-20.0, -10.0],
            Some(40.0),
            bounds,
            [100.0, 32.0],
            GhostOptions { lock_x: false, clamp_to_viewport: true },
        ),
        [40.0, 30.0]
    );

    // Both axis lock and clamp together: X stays at locked_x (inside bounds) and Y clamps cleanly.
    assert_eq!(
        clamp_ghost_window_pos(
            [320.0, 500.0],
            Some(48.0),
            bounds,
            [120.0, 32.0],
            GhostOptions { lock_x: true, clamp_to_viewport: true },
        ),
        [48.0, 138.0]
    );

    // Ghost larger than viewport clamps cleanly to viewport origin without panicking.
    assert_eq!(
        clamp_ghost_window_pos(
            [500.0, 500.0],
            None,
            bounds,
            [400.0, 300.0],
            GhostOptions { lock_x: false, clamp_to_viewport: true },
        ),
        [40.0, 30.0]
    );
}

#[test]
fn runtime_ghost_lock_x_and_clamp_to_viewport_constrain_floating_ghost() {
    struct SidebarApp {
        items: Vec<String>,
        sortable: SortableState,
        lock_x: bool,
        clamp: bool,
        scrollable: bool,
    }

    fn view(s: &SidebarApp, _: &mut Cx<SidebarApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("sb")
            .items(
                s.items
                    .iter()
                    .map(|id| SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))),
            )
            .gap(4.0)
            .scrollable(s.scrollable)
            .drag_presentation(SortableDragPresentation::ghost())
            .ghost_lock_x(s.lock_x)
            .ghost_clamp_to_viewport(s.clamp)
            .state(&s.sortable, |s: &mut SidebarApp| &mut s.sortable)
            .on_move(|s: &mut SidebarApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        // Place the 180x140 sidebar at window offset (40, 30) inside a 400x300 window.
        el().size(400.0, 300.0)
            .child(el().absolute(40.0, 30.0).size(180.0, 140.0).child(list))
    }

    // 1. Scrollable list with both lock_x and clamp_to_viewport enabled.
    let app = SidebarApp {
        items: (0..8).map(|i| format!("s{i}")).collect(),
        sortable: SortableState::new().auto_scroll(AutoScrollConfig::disabled()),
        lock_x: true,
        clamp: true,
        scrollable: true,
    };
    let mut rt = Runtime::new(app, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    let r0 = rect_of(&rt, &item_key("sb", "s0"));
    assert!((r0[0] - 40.0).abs() < 0.5 && (r0[1] - 30.0).abs() < 0.5);

    rt.pointer_move(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_down(r0[0] + 20.0, r0[1] + 10.0);
    // Drag far right (x=350) and far below the 140pt viewport (y=280).
    rt.pointer_move(350.0, 280.0);
    settle(&mut rt);

    let g_bottom = find_el(&rt, &drag_ghost_key("sb")).expect("ghost mounted");
    assert!(
        (g_bottom.rect[0] - 40.0).abs() < 0.5,
        "ghost_lock_x must hold x at column origin 40.0 despite x=350 drag: {:?}",
        g_bottom.rect
    );
    assert!(
        g_bottom.rect[1] + g_bottom.rect[3] <= 170.5 && g_bottom.rect[1] >= 137.0,
        "ghost_clamp_to_viewport must clamp bottom edge at viewport bottom 170.0: {:?}",
        g_bottom.rect
    );

    // Drag far left (x=2) and above viewport top (y=5).
    rt.pointer_move(2.0, 5.0);
    settle(&mut rt);
    let g_top = find_el(&rt, &drag_ghost_key("sb")).expect("ghost mounted");
    assert!((g_top.rect[0] - 40.0).abs() < 0.5, "x stays locked at 40.0: {:?}", g_top.rect);
    assert!(
        (g_top.rect[1] - 30.0).abs() < 0.5,
        "y clamps to viewport top 30.0: {:?}",
        g_top.rect
    );
    rt.pointer_up(2.0, 5.0);
    settle(&mut rt);

    // 2. Non-scrollable list with clamp_to_viewport (without lock_x) falls back to list container rect.
    let app2 = SidebarApp {
        items: vec!["a".into(), "b".into(), "c".into()],
        sortable: SortableState::new(),
        lock_x: false,
        clamp: true,
        scrollable: false,
    };
    let mut rt2 = Runtime::new(app2, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt2);

    let list_r = rect_of(&rt2, "sb");
    let ra = rect_of(&rt2, &item_key("sb", "a"));
    rt2.pointer_move(ra[0] + 15.0, ra[1] + 10.0);
    rt2.pointer_down(ra[0] + 15.0, ra[1] + 10.0);
    rt2.pointer_move(360.0, 290.0);
    settle(&mut rt2);

    let g2 = find_el(&rt2, &drag_ghost_key("sb")).expect("non-scroll clamped ghost mounted");
    assert!(
        g2.rect[0] >= list_r[0] - 0.5 && g2.rect[0] + g2.rect[2] <= list_r[0] + list_r[2] + 0.5,
        "clamped ghost x stays inside list bounds {:?}: ghost={:?}",
        list_r,
        g2.rect
    );
    assert!(
        g2.rect[1] >= list_r[1] - 0.5 && g2.rect[1] + g2.rect[3] <= list_r[1] + list_r[3] + 0.5,
        "clamped ghost y stays inside list bounds {:?}: ghost={:?}",
        list_r,
        g2.rect
    );
    rt2.pointer_up(360.0, 290.0);
    settle(&mut rt2);
}

#[test]
fn split_build_with_ghost_and_watch_ghost_host_escape_external_scroll_clip() {
    struct ExtHostApp {
        items: Vec<String>,
        sortable: SortableState,
        moves: Vec<SortableMove>,
    }

    fn view(s: &ExtHostApp, _: &mut Cx<ExtHostApp>) -> El {
        let k = Kit::neutral(true);
        let (list, ghost) = SortableList::new("split")
            .items(
                s.items
                    .iter()
                    .map(|id| SortableItem::new(id, id, el().w_full().h(36.0).child(text(id)))),
            )
            .gap(4.0)
            .scroll_viewport_key("ext-vp")
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut ExtHostApp| &mut s.sortable)
            .on_move_tx(|s: &mut ExtHostApp, mv, tx| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
                s.moves.push(mv);
                tx.instant();
            })
            .build_with_ghost(&k);
        let vp = watch_scroll_viewport(
            col().key("ext-vp").size(200.0, 140.0).scroll(ScrollSpec::default()).child(list),
            "split",
        );
        // Outer host placed at non-zero window origin (80, 40) outside the scroll viewport clip.
        let panel = watch_ghost_host(
            el().key("outer-panel").absolute(80.0, 40.0).size(200.0, 140.0).child(vp).children(ghost),
            "split",
        );
        el().size(400.0, 300.0).child(panel)
    }

    let app = ExtHostApp {
        items: (0..14).map(|i| format!("i{i}")).collect(),
        sortable: SortableState::new(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(find_el(&rt, &drag_ghost_key("split")).is_none());

    let r0 = rect_of(&rt, &item_key("split", "i0"));
    let sx = r0[0] + 25.0;
    let sy = r0[1] + 12.0;
    let drag_x = sx + 15.0;
    let drag_y = r0[1] + 76.0;

    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(drag_x, drag_y);
    settle(&mut rt);

    let ghost = find_el(&rt, &drag_ghost_key("split")).expect("split ghost mounted on outer host");
    assert!(
        !ghost.path.contains("ext-vp") && ghost.path.contains("outer-panel"),
        "ghost must mount on outer host outside scroll viewport clip, got path: {}",
        ghost.path
    );
    // Expected window position = pointer - grab_offset = [drag_x - 25, drag_y - 12].
    assert!(
        (ghost.rect[0] - (drag_x - 25.0)).abs() < 1.0 && (ghost.rect[1] - (drag_y - 12.0)).abs() < 1.0,
        "watch_ghost_host must align ghost despite (80, 40) panel offset: ghost={:?}",
        ghost.rect
    );

    // Wheel-scrolling external viewport resyncs target while detached ghost stays fixed at pointer.
    rt.wheel(drag_x, drag_y, -160.0);
    settle(&mut rt);
    let ghost_after_scroll = find_el(&rt, &drag_ghost_key("split")).expect("ghost remains mounted");
    assert!(
        (ghost_after_scroll.rect[0] - ghost.rect[0]).abs() < 1.0
            && (ghost_after_scroll.rect[1] - ghost.rect[1]).abs() < 1.0,
        "detached ghost outside scroll clip must not jump when external viewport scrolls: before={:?}, after={:?}",
        ghost.rect,
        ghost_after_scroll.rect
    );

    rt.pointer_up(drag_x, drag_y);
    settle(&mut rt);
    assert!(find_el(&rt, &drag_ghost_key("split")).is_none(), "ghost unmounts on drop");
    assert_eq!(rt.state.moves.len(), 1);
    assert!(rt.state.moves[0].to_index > 1, "post-scroll drop should commit at scrolled index");
}

#[test]
fn split_inline_ghost_false_with_build_ghost_and_build_layered_work_at_root() {
    struct RootGhostApp {
        items: Vec<String>,
        sortable: SortableState,
        use_layered: bool,
    }

    fn view(s: &RootGhostApp, _: &mut Cx<RootGhostApp>) -> El {
        let k = Kit::neutral(true);
        let builder = SortableList::new("rg")
            .items(
                s.items
                    .iter()
                    .map(|id| SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))),
            )
            .gap(4.0)
            .scroll_viewport_key("rg-vp")
            .drag_presentation(SortableDragPresentation::ghost_with(0.85, 0.4))
            .state(&s.sortable, |s: &mut RootGhostApp| &mut s.sortable)
            .on_move(|s: &mut RootGhostApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            });

        let mut overlays = Vec::new();
        let list = if s.use_layered {
            builder.build_layered(&k, &mut overlays)
        } else {
            let list = builder.inline_ghost(false).build(&k);
            if let Some(g) = SortableList::new("rg")
                .state(&s.sortable, |s: &mut RootGhostApp| &mut s.sortable)
                .build_ghost(&k)
            {
                overlays.push(g);
            }
            list
        };
        let vp = watch_scroll_viewport(
            col().key("rg-vp").absolute(30.0, 20.0).size(200.0, 120.0).scroll(ScrollSpec::default()).child(list),
            "rg",
        );
        root(el().size(320.0, 240.0).child(vp), overlays)
    }

    for use_layered in [false, true] {
        let app = RootGhostApp {
            items: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            sortable: SortableState::new(),
            use_layered,
        };
        let mut rt = Runtime::new(app, view, (320.0, 240.0), Env::new(true, 1.0));
        settle(&mut rt);
        assert!(find_el(&rt, &drag_ghost_key("rg")).is_none());

        let ra = rect_of(&rt, &item_key("rg", "a"));
        rt.pointer_move(ra[0] + 15.0, ra[1] + 10.0);
        rt.pointer_down(ra[0] + 15.0, ra[1] + 10.0);
        rt.pointer_move(ra[0] + 50.0, ra[1] + 65.0);
        settle(&mut rt);

        let ghost = find_el(&rt, &drag_ghost_key("rg")).expect("root-mounted ghost exists");
        assert!(!ghost.path.contains("rg-vp"), "ghost mounts outside scroll viewport: {}", ghost.path);
        assert!(
            (ghost.rect[0] - (ra[0] + 35.0)).abs() < 1.0 && (ghost.rect[1] - (ra[1] + 55.0)).abs() < 1.0,
            "use_layered={use_layered}: root-mounted ghost tracks window position accurately: {:?}",
            ghost.rect
        );
        assert!((ghost.layer_opacity - 0.85).abs() < 1e-3, "custom ghost opacity preserved");

        rt.pointer_up(ra[0] + 50.0, ra[1] + 65.0);
        settle(&mut rt);
        assert!(find_el(&rt, &drag_ghost_key("rg")).is_none());
    }
}

#[test]
fn cancel_outside_bounds_x_unit_checks_symmetric_container_edges_and_policy_api() {
    let mut state = SortableState::new();
    assert_eq!(state.cancel_x_policy(), None);

    // Sanitization & policy builder parity.
    state = state.cancel_outside_x(-5.0);
    assert_eq!(state.cancel_x_policy(), Some(SortableCancelXPolicy::StartDelta(0.0)));
    state = state.cancel_outside_bounds_x(f32::NAN);
    assert_eq!(state.cancel_x_policy(), Some(SortableCancelXPolicy::ContainerBounds(0.0)));
    state = state.cancel_outside_x_policy(None);
    assert_eq!(state.cancel_x_policy(), None);

    // Horizontal bounds intersection handles narrow list in wide viewport and wide list in narrow viewport.
    let mut narrow_in_wide = flat_layout_at(20.0, 200.0);
    narrow_in_wide.viewport_rect = Some([0.0, 0.0, 800.0, 400.0]);
    assert_eq!(narrow_in_wide.horizontal_bounds(), Some([20.0, 220.0]));

    let mut wide_in_narrow = flat_layout_at(0.0, 500.0);
    wide_in_narrow.viewport_rect = Some([10.0, 0.0, 200.0, 400.0]);
    assert_eq!(wide_in_narrow.horizontal_bounds(), Some([10.0, 210.0]));

    // Right-edge grab on a [10, 210] container with margin 25 -> allowed x range is [-15, 235].
    let mut layout = flat_layout_at(10.0, 200.0);
    layout.viewport_rect = Some([10.0, 0.0, 200.0, 120.0]);
    layout.max_scroll = 200.0;
    let mut st = SortableState::new()
        .auto_scroll(AutoScrollConfig::new().edge_zone(30.0))
        .cancel_outside_bounds_x(25.0);
    assert_eq!(st.cancel_x_policy(), Some(SortableCancelXPolicy::ContainerBounds(25.0)));

    st.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Alpha".into(),
            group: None,
            index: 0,
            point: [200.0, 18.0],
            grab_offset: [190.0, 18.0],
        },
        &layout,
    );

    // Dragging 185pt LEFT across the entire list body (x = 15) stays active!
    st.step(SortableEvent::PointerMove { point: [15.0, 70.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(st.target(), Some(&SortableTarget { group: None, index: 1, gap: 2, on_header: false }));

    // Exact left boundary (10 - 25 = -15) stays active; 1pt past (-16) cancels target & auto-scroll.
    st.step(SortableEvent::PointerMove { point: [-15.0, 70.0], dt_secs: 0.0, repeat: false }, &layout);
    assert!(st.target().is_some());
    let left_fx: Vec<_> = st
        .step(SortableEvent::PointerMove { point: [-16.0, 115.0], dt_secs: 0.016, repeat: false }, &layout)
        .into_iter()
        .collect();
    assert_eq!(st.target(), None);
    assert!(left_fx.is_empty(), "auto-scroll must stop outside left container bound");

    // Moving back inside restores target; moving past right bound (210 + 25 = 235 -> 236) cancels.
    st.step(SortableEvent::PointerMove { point: [180.0, 105.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(st.target(), Some(&SortableTarget { group: None, index: 2, gap: 3, on_header: false }));
    let right_fx: Vec<_> = st
        .step(SortableEvent::PointerMove { point: [236.0, 115.0], dt_secs: 0.016, repeat: false }, &layout)
        .into_iter()
        .collect();
    assert_eq!(st.target(), None);
    assert!(right_fx.is_empty(), "auto-scroll must stop outside right container bound");

    let up_fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert!(up_fx.is_empty(), "releasing outside container bounds must cancel without committing");
    assert_eq!(st.phase(), &SortablePhase::Idle);
}

#[test]
fn runtime_right_edge_handle_with_cancel_outside_bounds_x_allows_full_width_and_cancels_outside() {
    struct HandleBoundsApp {
        items: Vec<String>,
        sortable: SortableState,
    }

    fn view(s: &HandleBoundsApp, _: &mut Cx<HandleBoundsApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("rh")
            .items(s.items.iter().map(|id| {
                let id_owned = id.clone();
                SortableItem::with_handle(id, id, move |handle| {
                    row()
                        .w_full()
                        .h(36.0)
                        .child(el().grow(1.0).h(36.0).child(text(&id_owned)))
                        .child(handle.bind(el().size(24.0, 36.0).child(text("::"))))
                })
            }))
            .gap(4.0)
            .state(&s.sortable, |s: &mut HandleBoundsApp| &mut s.sortable)
            .on_move(|s: &mut HandleBoundsApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        // 200pt-wide list at x = 20..220 inside a 320pt window.
        el().size(320.0, 200.0).child(el().absolute(20.0, 10.0).w(200.0).child(list))
    }

    let app = HandleBoundsApp {
        items: vec!["a".into(), "b".into(), "c".into()],
        sortable: SortableState::new().cancel_outside_bounds_x(20.0),
    };
    let mut rt = Runtime::new(app, view, (320.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    // 1. Grab right-edge handle of "a" (x ~ 208) and drag far left inside list (x = 30, dx = -178) -> commits!
    let h_a = rect_of(&rt, &item_handle_key("rh", "a"));
    let r_c = rect_of(&rt, &item_key("rh", "c"));
    let hx = h_a[0] + h_a[2] * 0.5;
    let hy = h_a[1] + h_a[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_move(30.0, r_c[1] + r_c[3] * 0.75);
    settle(&mut rt);
    assert!(rt.state.sortable.target().is_some(), "dragging left across list must stay active");
    rt.pointer_up(30.0, r_c[1] + r_c[3] * 0.75);
    settle(&mut rt);
    assert_eq!(rt.state.items, ["b", "c", "a"]);

    // 2. Grab right-edge handle of "b" and drag > 20pt past right edge (220 + 20 = 240 -> x = 250) -> cancels!
    let h_b = rect_of(&rt, &item_handle_key("rh", "b"));
    let r_last = rect_of(&rt, &item_key("rh", "a"));
    let bx = h_b[0] + h_b[2] * 0.5;
    let by = h_b[1] + h_b[3] * 0.5;
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_move(250.0, r_last[1] + r_last[3] * 0.75);
    settle(&mut rt);
    assert_eq!(rt.state.sortable.target(), None, "dragging past right container margin must clear target");
    rt.pointer_up(250.0, r_last[1] + r_last[3] * 0.75);
    settle(&mut rt);
    assert_eq!(rt.state.items, ["b", "c", "a"], "release past right container margin must cancel");
}

#[test]
fn disjoint_list_and_viewport_horizontal_bounds_cancels_cleanly() {
    let mut right_disjoint = flat_layout_at(300.0, 200.0);
    right_disjoint.viewport_rect = Some([0.0, 0.0, 200.0, 120.0]);
    right_disjoint.max_scroll = 200.0;
    assert_eq!(right_disjoint.horizontal_bounds(), Some([300.0, 200.0]));

    let mut left_disjoint = flat_layout_at(-250.0, 200.0);
    left_disjoint.viewport_rect = Some([0.0, 0.0, 200.0, 120.0]);
    assert_eq!(left_disjoint.horizontal_bounds(), Some([0.0, -50.0]));

    let mut touching = flat_layout_at(200.0, 200.0);
    touching.viewport_rect = Some([0.0, 0.0, 200.0, 120.0]);
    assert_eq!(touching.horizontal_bounds(), Some([200.0, 200.0]));

    let mut overlapping = flat_layout_at(10.0, 200.0);
    overlapping.viewport_rect = Some([10.0, 0.0, 200.0, 120.0]);
    let mut st = SortableState::new()
        .auto_scroll(AutoScrollConfig::new().edge_zone(30.0))
        .cancel_outside_bounds_x(50.0);
    st.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Alpha".into(),
            group: None,
            index: 0,
            point: [40.0, 18.0],
            grab_offset: [30.0, 18.0],
        },
        &overlapping,
    );
    st.step(SortableEvent::PointerMove { point: [40.0, 70.0], dt_secs: 0.0, repeat: false }, &overlapping);
    assert!(st.target().is_some());

    // Once list and viewport no longer overlap horizontally, even a pointer inside the viewport
    // or at a touching edge cancels target and auto-scroll rather than inheriting viewport bounds.
    let fx: Vec<_> = st
        .step(SortableEvent::PointerMove { point: [100.0, 115.0], dt_secs: 0.016, repeat: false }, &right_disjoint)
        .into_iter()
        .collect();
    assert_eq!(st.target(), None);
    assert!(fx.is_empty(), "auto-scroll must stop when list and viewport are horizontally disjoint");
    st.step(SortableEvent::PointerMove { point: [200.0, 70.0], dt_secs: 0.0, repeat: false }, &touching);
    assert_eq!(st.target(), None, "touching zero-width overlap must also cancel cleanly");
    let up_fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }, &right_disjoint).into_iter().collect();
    assert!(up_fx.is_empty());
    assert_eq!(st.phase(), &SortablePhase::Idle);
}
