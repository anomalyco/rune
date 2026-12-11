use super::*;
use crate::Color;
use crate::runtime::motion::props::{P_HOVER, P_HOVER_SCALE};

const DT: f64 = 1.0 / 120.0;

fn info<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverMode {
    None,
    Counter,
    AddCaption,
    ToggleChild,
    MakeInert,
}

struct TileApp {
    mode: HoverMode,
    count: usize,
    caption: bool,
    child_open: bool,
    inert: bool,
}

impl TileApp {
    fn new(mode: HoverMode) -> Self {
        Self { mode, count: 0, caption: false, child_open: false, inert: false }
    }
}

fn tile_view(s: &TileApp, _: &mut Cx<TileApp>) -> El {
    let mut tile = el()
        .key("tile")
        .size(100.0, 100.0)
        .fill(Color::BLACK)
        .hover_group()
        .hover_scale(1.1)
        .child(
            el().key("light")
                .size(20.0, 20.0)
                .fill(Color::WHITE)
                .group_opacity(0.0, 1.0),
        );
    if s.child_open {
        tile = tile.child(el().key("badge").size(12.0, 12.0).fill(Color::WHITE));
    }
    tile = match s.mode {
        HoverMode::None => tile,
        HoverMode::Counter => tile.on_hover(|s: &mut TileApp| s.count += 1),
        HoverMode::AddCaption => tile.on_hover(|s: &mut TileApp| s.caption = true),
        HoverMode::ToggleChild => tile.on_hover_change(|s: &mut TileApp, inside, _| s.child_open = inside),
        HoverMode::MakeInert => tile.on_hover(|s: &mut TileApp| {
            s.inert = true;
            s.caption = true;
        }),
    };
    if s.inert {
        tile = tile.inert();
    }
    let mut root = col().size(300.0, 200.0).child(tile);
    if s.caption {
        root = root.child(el().key("caption").size(100.0, 20.0).fill(Color::WHITE));
    }
    root
}

#[test]
fn hover_visuals_start_on_same_frame_when_on_hover_adds_element() {
    let mut rt_none = Runtime::new(TileApp::new(HoverMode::None), tile_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_count = Runtime::new(TileApp::new(HoverMode::Counter), tile_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_cap = Runtime::new(TileApp::new(HoverMode::AddCaption), tile_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_child = Runtime::new(TileApp::new(HoverMode::ToggleChild), tile_view, (300.0, 200.0), Env::new(true, 1.0));

    for rt in [&mut rt_none, &mut rt_count, &mut rt_cap, &mut rt_child] {
        rt.frame(0.0);
        rt.pointer_move(50.0, 50.0);
    }

    for f in 0..=8 {
        for rt in [&mut rt_none, &mut rt_count, &mut rt_cap, &mut rt_child] {
            rt.frame(DT);
        }
        let none_w = info(&rt_none, "tile").rect[2];
        let none_op = info(&rt_none, "light").opacity;
        if f == 0 {
            assert!(none_w > 100.5, "frame 0 baseline tile must already grow: {none_w}");
            assert!(none_op > 0.99, "frame 0 baseline light must already be lit: {none_op}");
            assert_eq!(rt_count.state.count, 1);
            assert!(rt_cap.elements().iter().any(|e| e.key.as_deref() == Some("caption")));
            assert!(rt_child.elements().iter().any(|e| e.key.as_deref() == Some("badge")));
        }
        for (label, rt) in [("counter", &rt_count), ("add_caption", &rt_cap), ("toggle_child", &rt_child)] {
            let w = info(rt, "tile").rect[2];
            let op = info(rt, "light").opacity;
            assert!(
                (w - none_w).abs() < 1e-4,
                "frame {f} ({label}): tile width {w} diverged from baseline {none_w}"
            );
            assert!(
                (op - none_op).abs() < 1e-4,
                "frame {f} ({label}): light opacity {op} diverged from baseline {none_op}"
            );
        }
    }

    // Leaving with a tree-mutating on_hover_change also starts shrinking on the same frame.
    for rt in [&mut rt_none, &mut rt_child] {
        rt.pointer_move(250.0, 50.0);
    }
    for f in 0..=8 {
        rt_none.frame(DT);
        rt_child.frame(DT);
        let none_w = info(&rt_none, "tile").rect[2];
        let child_w = info(&rt_child, "tile").rect[2];
        assert!(
            (child_w - none_w).abs() < 1e-4,
            "leave frame {f}: toggle_child width {child_w} diverged from baseline {none_w}"
        );
    }
}

#[test]
fn hover_handler_making_tile_inert_leaves_it_unlit_and_unscaled() {
    let mut rt = Runtime::new(TileApp::new(HoverMode::MakeInert), tile_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    for f in 0..10 {
        rt.frame(DT);
        let tile = info(&rt, "tile");
        let light = info(&rt, "light");
        let tile_id = id_of(&rt, "tile");
        assert!((tile.rect[2] - 100.0).abs() < 1e-4, "frame {f}: inert tile grew to {}", tile.rect[2]);
        assert!((tile.scale - 1.0).abs() < 1e-4, "frame {f}: inert tile scaled to {}", tile.scale);
        assert!(light.opacity < 1e-4, "frame {f}: inert tile light lit to {}", light.opacity);
        assert_eq!(rt.scene.store().target(tile_id, P_HOVER).unwrap_or(0.0), 0.0, "frame {f}: P_HOVER");
        assert_eq!(rt.scene.store().target(tile_id, P_HOVER_SCALE).unwrap_or(1.0), 1.0, "frame {f}: P_HOVER_SCALE");
    }
}

struct FlightApp {
    open: bool,
    src_rect: [f32; 4],
}

fn flight_view(s: &FlightApp, _: &mut Cx<FlightApp>) -> El {
    let mut root = el().key("root").size(400.0, 300.0);
    if s.open {
        root = root.child(
            el().key("viewer")
                .matched("photo")
                .absolute(s.src_rect[0], s.src_rect[1])
                .size(s.src_rect[2], s.src_rect[3])
                .fill(Color::BLACK),
        );
    } else {
        root = root.child(
            el().key("tile")
                .matched("photo")
                .absolute(40.0, 40.0)
                .size(100.0, 80.0)
                .fill(Color::BLACK)
                .hover_group()
                .hover_scale(1.05)
                .child(
                    el().key("light")
                        .size(16.0, 16.0)
                        .fill(Color::WHITE)
                        .group_opacity(0.0, 1.0),
                ),
        );
    }
    root
}

#[test]
fn matched_flight_landing_under_still_pointer_grows_in_flight() {
    let mut rt = Runtime::new(
        FlightApp { open: true, src_rect: [0.0, 0.0, 400.0, 300.0] },
        flight_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(90.0, 80.0);
    rt.frame(DT);
    rt.frame(DT);

    rt.update(|s, _| s.open = false);

    let mut flight_frames = 0usize;
    let mut saw_target_early = false;
    for f in 0..300 {
        rt.frame(DT);
        let tile_id = id_of(&rt, "tile");
        if f < 4 && rt.scene.store().target(tile_id, P_HOVER_SCALE) == Some(1.05) {
            saw_target_early = true;
        }
        if !rt.motion.flying.is_empty() {
            flight_frames += 1;
            assert!(!rt.pointer.hover_hold().held(), "frame {f}: flight landing under pointer must not hold hover");
        } else {
            break;
        }
    }
    assert!(flight_frames > 10, "flight must run more than 10 frames, ran {flight_frames}");
    assert!(saw_target_early, "P_HOVER_SCALE must target 1.05 in the flight's first frames");

    let landed = info(&rt, "tile").rect;
    assert!(
        (landed[2] - 105.0).abs() < 0.5 && (landed[3] - 84.0).abs() < 0.5,
        "tile must land already grown at 105x84, got {landed:?}"
    );
    assert!(info(&rt, "light").opacity > 0.99, "group light must already be lit on landing");

    let mut prev_w = landed[2];
    for f in 0..30 {
        rt.frame(DT);
        let w = info(&rt, "tile").rect[2];
        assert!(
            (w - prev_w).abs() < 0.5,
            "post-landing frame {f}: width changed by {} ({prev_w} -> {w})",
            (w - prev_w).abs()
        );
        prev_w = w;
    }
}

#[test]
fn matched_flight_crossing_still_pointer_still_holds_hover() {
    let mut rt = Runtime::new(
        FlightApp { open: true, src_rect: [250.0, 180.0, 150.0, 120.0] },
        flight_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(180.0, 130.0);
    rt.frame(DT);
    rt.frame(DT);

    rt.update(|s, _| s.open = false);

    let mut crossed = false;
    let mut held_while_crossing = false;
    for f in 0..300 {
        rt.frame(DT);
        let tile_id = id_of(&rt, "tile");
        let rect = info(&rt, "tile").rect;
        if rect[0] <= 180.0 && 180.0 < rect[0] + rect[2] && rect[1] <= 130.0 && 130.0 < rect[1] + rect[3] {
            crossed = true;
            held_while_crossing |= rt.pointer.hover_hold().held();
        }
        assert_eq!(
            rt.scene.store().target(tile_id, P_HOVER_SCALE).unwrap_or(1.0),
            1.0,
            "frame {f}: crossing flight must keep P_HOVER_SCALE at rest"
        );
        if rt.motion.flying.is_empty() && !rt.animating {
            break;
        }
    }
    assert!(crossed, "flight path must cross the pointer at (180, 130)");
    assert!(held_while_crossing, "crossing flight must hold hover while passing the pointer");
}

#[test]
fn el_node_tx_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
