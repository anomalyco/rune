use super::*;

#[test]
fn empty_and_single_constructors_and_basic_queries() {
    let mut layout: DockLayout<&str> = DockLayout::empty();
    assert!(layout.is_empty());
    assert_eq!(layout.pane_count(), 0);
    assert!(layout.panes().is_empty());
    assert!(layout.root().is_none());
    assert!(layout.maximized().is_none());
    assert!(!layout.contains(&"a"));
    assert_eq!(layout.find_pane(&"a"), None);
    assert_eq!(layout.split_ratio(&[]), None);
    assert!(!layout.remove(&"a"));

    layout.set_root("a");
    assert!(!layout.is_empty());
    assert_eq!(layout.pane_count(), 1);
    assert_eq!(layout.panes(), vec![&"a"]);
    assert!(layout.contains(&"a"));
    assert_eq!(layout.find_pane(&"a"), Some(DockPath::root()));
    assert_eq!(DockPath::root().key_suffix(), "root");

    layout.clear();
    assert!(layout.is_empty());
}

#[test]
fn dock_at_leaf_splits_all_four_edges_with_expected_order_and_ratio() {
    let mut layout = DockLayout::single("main");
    assert_eq!(layout.dock_at_leaf("left", &"main", DockEdge::Left, 0.25), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"left", &"main"]);
    assert_eq!(layout.split_ratio(&[]), Some(0.25));

    assert_eq!(layout.dock_at_leaf("right", &"main", DockEdge::Right, 0.30), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"left", &"main", &"right"]);
    let right_ratio = layout.split_ratio(&[DockBranch::Second]).unwrap();
    assert!((right_ratio - 0.70).abs() < 1e-6);

    assert_eq!(layout.dock_at_leaf("top", &"main", DockEdge::Top, 0.20), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"left", &"top", &"main", &"right"]);
    let top_path = [DockBranch::Second, DockBranch::First];
    assert_eq!(layout.split_ratio(&top_path), Some(0.20));

    assert_eq!(
        layout.dock_at_leaf("bottom", &"main", DockEdge::Bottom, 0.40),
        DockOutcome::Inserted
    );
    assert_eq!(layout.panes(), vec![&"left", &"top", &"main", &"bottom", &"right"]);
    let bot_path = [DockBranch::Second, DockBranch::First, DockBranch::Second];
    assert!((layout.split_ratio(&bot_path).unwrap() - 0.60).abs() < 1e-6);
    assert_eq!(
        layout.find_pane(&"bottom"),
        Some(DockPath::from_branches([
            DockBranch::Second,
            DockBranch::First,
            DockBranch::Second,
            DockBranch::Second,
        ]))
    );
    assert_eq!(layout.find_pane(&"bottom").unwrap().key_suffix(), "1-0-1-1");
}

#[test]
fn dock_at_leaf_center_swaps_existing_and_replaces_external() {
    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.dock_at_leaf("c", &"b", DockEdge::Bottom, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"a", &"b", &"c"]);

    // Internal Center drop swaps two existing leaves without altering structure or ratios.
    assert!(layout.set_ratio(&[], 0.33));
    assert_eq!(layout.dock_at_leaf("c", &"a", DockEdge::Center, 0.5), DockOutcome::Swapped);
    assert_eq!(layout.panes(), vec![&"c", &"b", &"a"]);
    assert_eq!(layout.split_ratio(&[]), Some(0.33));

    // External Center drop replaces in place and returns the displaced Id (for tab-group merge/close).
    assert_eq!(
        layout.dock_at_leaf("d", &"b", DockEdge::Center, 0.5),
        DockOutcome::Replaced { previous: "b" }
    );
    assert_eq!(layout.panes(), vec![&"c", &"d", &"a"]);
    assert!(!layout.contains(&"b"));
    assert!(layout.contains(&"d"));

    // Replacing with an already-present pane via replace() fails cleanly (preserves uniqueness).
    assert_eq!(layout.replace(&"c", "a"), None);
    assert_eq!(layout.replace(&"missing", "x"), None);
    assert_eq!(layout.replace(&"c", "c"), None);
}

#[test]
fn self_drop_is_noop_and_preserves_ratios_and_maximize() {
    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert!(layout.set_ratio(&[], 0.3));
    assert!(layout.maximize("a"));

    for edge in [DockEdge::Left, DockEdge::Right, DockEdge::Top, DockEdge::Bottom, DockEdge::Center] {
        let target = DockDropTarget::Leaf { pane: "a", edge };
        assert!(layout.would_drop_be_noop(&"a", &target));
        assert_eq!(layout.apply_drop("a", &target, 0.5), DockOutcome::NoOp);
        assert_eq!(layout.split_ratio(&[]), Some(0.3));
        assert_eq!(layout.maximized(), Some(&"a"));
    }

    // Single-pane layout: outer edges and center are also no-ops when dropping the sole pane.
    let mut single = DockLayout::single("only");
    for edge in [DockEdge::Left, DockEdge::Right, DockEdge::Top, DockEdge::Bottom, DockEdge::Center] {
        let target = DockDropTarget::Outer(edge);
        assert!(single.would_drop_be_noop(&"only", &target));
        assert_eq!(single.apply_drop("only", &target, 0.25), DockOutcome::NoOp);
    }
    assert_eq!(single.panes(), vec![&"only"]);
}

#[test]
fn target_not_found_returns_unplaced_pane_without_mutation() {
    let mut layout = DockLayout::single("a");
    assert_eq!(
        layout.dock_at_leaf("b", &"missing", DockEdge::Left, 0.5),
        DockOutcome::TargetNotFound("b")
    );
    assert_eq!(layout.panes(), vec![&"a"]);
}

#[test]
fn move_within_layout_collapses_old_split_and_preserves_uniqueness() {
    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.dock_at_leaf("c", &"b", DockEdge::Bottom, 0.5), DockOutcome::Inserted);

    // Move "c" to left of "a": the (b / c) split must collapse back to Leaf("b").
    assert_eq!(layout.dock_at_leaf("c", &"a", DockEdge::Left, 0.4), DockOutcome::Moved);
    assert_eq!(layout.pane_count(), 3);
    assert_eq!(layout.panes(), vec![&"c", &"a", &"b"]);
    assert_eq!(layout.node_at(&[DockBranch::Second]), Some(&DockNode::Leaf("b")));
    assert_eq!(layout.split_ratio(&[DockBranch::First]), Some(0.4));
}

#[test]
fn remove_and_retain_collapse_splits_and_empty_root() {
    let mut layout = DockLayout::single(1u32);
    assert_eq!(layout.dock_at_leaf(2, &1, DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.dock_at_leaf(3, &2, DockEdge::Bottom, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.dock_at_leaf(4, &3, DockEdge::Left, 0.5), DockOutcome::Inserted);
    assert!(layout.maximize(3));

    // Removing maximized leaf clears maximized and collapses (4 | 3) -> 4.
    assert!(layout.remove(&3));
    assert_eq!(layout.maximized(), None);
    assert_eq!(layout.panes(), vec![&1, &2, &4]);
    assert_eq!(layout.node_at(&[DockBranch::Second, DockBranch::Second]), Some(&DockNode::Leaf(4)));

    // Retaining only even panes drops 1 and collapses root to (2 / 4).
    assert!(layout.maximize(2));
    assert_eq!(layout.retain(|id| id % 2 == 0), 1);
    assert_eq!(layout.panes(), vec![&2, &4]);
    assert_eq!(layout.maximized(), Some(&2));

    // Removing 2 then 4 leaves an empty root.
    assert!(layout.remove(&2));
    assert_eq!(layout.maximized(), None);
    assert_eq!(layout.root(), Some(&DockNode::Leaf(4)));
    assert!(layout.remove(&4));
    assert!(layout.is_empty());
    assert_eq!(layout.pane_count(), 0);
}

#[test]
fn dock_at_root_and_apply_drop_empty_and_outer_edges() {
    let mut layout: DockLayout<&str> = DockLayout::empty();
    assert!(!layout.would_drop_be_noop(&"a", &DockDropTarget::Empty));
    assert_eq!(layout.apply_drop("a", &DockDropTarget::Empty, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"a"]);
    // Empty target on non-empty layout is a no-op.
    assert!(layout.would_drop_be_noop(&"b", &DockDropTarget::Empty));
    assert_eq!(layout.apply_drop("b", &DockDropTarget::Empty, 0.5), DockOutcome::NoOp);

    // Outer Center on single leaf replaces external pane.
    assert_eq!(
        layout.dock_at_root("b", DockEdge::Center, 0.5),
        DockOutcome::Replaced { previous: "a" }
    );
    assert_eq!(layout.panes(), vec![&"b"]);

    // Add second pane, then dock third full-width at bottom outer edge.
    assert_eq!(layout.dock_at_leaf("c", &"b", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.dock_at_root("terminal", DockEdge::Bottom, 0.25), DockOutcome::Inserted);
    assert_eq!(layout.panes(), vec![&"b", &"c", &"terminal"]);
    assert!((layout.split_ratio(&[]).unwrap() - 0.75).abs() < 1e-6);
    assert_eq!(layout.node_at(&[DockBranch::Second]), Some(&DockNode::Leaf("terminal")));

    // Move "c" to full-height left outer edge.
    assert_eq!(layout.dock_at_root("c", DockEdge::Left, 0.2), DockOutcome::Moved);
    assert_eq!(layout.panes(), vec![&"c", &"b", &"terminal"]);
    assert_eq!(layout.split_ratio(&[]), Some(0.2));

    // Outer Center on multi-pane layout is a no-op.
    assert!(layout.would_drop_be_noop(&"x", &DockDropTarget::Outer(DockEdge::Center)));
    assert_eq!(layout.dock_at_root("x", DockEdge::Center, 0.5), DockOutcome::NoOp);
}

#[test]
fn maximize_restore_toggle_preserves_split_tree_and_rects() {
    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert!(layout.set_ratio(&[], 0.4));
    let snapshot = layout.root().cloned();

    assert!(!layout.maximize("missing"));
    assert!(layout.toggle_maximize("b"));
    assert!(layout.is_maximized(&"b"));
    assert_eq!(layout.root(), snapshot.as_ref());

    // leaf_rects returns only the maximized pane filling bounds; all_leaf_rects returns full split.
    assert_eq!(layout.leaf_rects([0.0, 0.0, 1000.0, 500.0]), vec![(&"b", [0.0, 0.0, 1000.0, 500.0])]);
    assert_eq!(
        layout.all_leaf_rects([0.0, 0.0, 1000.0, 500.0]),
        vec![(&"a", [0.0, 0.0, 400.0, 500.0]), (&"b", [400.0, 0.0, 600.0, 500.0])]
    );

    // Toggle off restores full tree unchanged.
    assert!(!layout.toggle_maximize("b"));
    assert_eq!(layout.maximized(), None);
    assert_eq!(layout.leaf_rects([0.0, 0.0, 1000.0, 500.0]).len(), 2);

    // Splitting while maximized clears maximize so the new pane is immediately visible.
    assert!(layout.maximize("a"));
    assert_eq!(layout.dock_at_leaf("c", &"a", DockEdge::Bottom, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.maximized(), None);
    assert_eq!(layout.restore(), None);
}

#[test]
fn ratio_clamping_and_sanitize_handle_extremes_and_duplicates() {
    assert_eq!(clamp_dock_ratio(f32::NAN, 0.05, 0.95), 0.5);
    assert_eq!(clamp_dock_ratio(f32::INFINITY, 0.05, 0.95), 0.5);
    assert_eq!(clamp_dock_ratio(f32::NEG_INFINITY, 0.1, 0.9), 0.5);
    assert_eq!(clamp_dock_ratio(-2.0, 0.05, 0.95), 0.05);
    assert_eq!(clamp_dock_ratio(4.0, 0.05, 0.95), 0.95);
    assert_eq!(clamp_dock_ratio(0.2, 0.6, 0.4), 0.6); // inverted bounds collapse to lo

    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert!(layout.set_ratio(&[], 0.0));
    assert_eq!(layout.split_ratio(&[]), Some(DEFAULT_MIN_RATIO));
    assert!(layout.set_ratio(&[], 1.0));
    assert_eq!(layout.split_ratio(&[]), Some(DEFAULT_MAX_RATIO));
    assert!(layout.set_ratio(&[], f32::NAN));
    assert_eq!(layout.split_ratio(&[]), Some(DEFAULT_SPLIT_RATIO));
    assert!(layout.set_ratio_in(&[], 0.02, 0.0, 1.0));
    assert_eq!(layout.split_ratio(&[]), Some(0.02));
    assert!(layout.reset_ratio(&[]));
    assert_eq!(layout.split_ratio(&[]), Some(0.5));
    assert!(!layout.set_ratio(&[DockBranch::First], 0.4));

    // Hand-constructed tree with out-of-range ratio, duplicate leaf "a", and stale maximized.
    let mut dirty = DockLayout {
        root: Some(DockNode::Split {
            axis: DockAxis::Horizontal,
            ratio: f32::NAN,
            first: Box::new(DockNode::Leaf("a")),
            second: Box::new(DockNode::Split {
                axis: DockAxis::Vertical,
                ratio: 9.0,
                first: Box::new(DockNode::Leaf("a")),
                second: Box::new(DockNode::Leaf("b")),
            }),
        }),
        maximized: Some("ghost"),
    };
    dirty.sanitize();
    assert_eq!(dirty.panes(), vec![&"a", &"b"]);
    assert_eq!(dirty.split_ratio(&[]), Some(0.5));
    assert_eq!(dirty.maximized(), None);
}

#[test]
fn hit_test_leaf_zones_corners_and_invalid_inputs() {
    let (w, h, f) = (400.0, 200.0, 0.25);
    assert_eq!(hit_test_leaf(20.0, 100.0, w, h, f), Some(DockEdge::Left));
    assert_eq!(hit_test_leaf(380.0, 100.0, w, h, f), Some(DockEdge::Right));
    assert_eq!(hit_test_leaf(200.0, 20.0, w, h, f), Some(DockEdge::Top));
    assert_eq!(hit_test_leaf(200.0, 180.0, w, h, f), Some(DockEdge::Bottom));
    assert_eq!(hit_test_leaf(200.0, 100.0, w, h, f), Some(DockEdge::Center));

    // Diagonal corner splits resolve to the closest normalized edge.
    assert_eq!(hit_test_leaf(10.0, 40.0, 200.0, 200.0, f), Some(DockEdge::Left));
    assert_eq!(hit_test_leaf(40.0, 10.0, 200.0, 200.0, f), Some(DockEdge::Top));
    assert_eq!(hit_test_leaf(190.0, 40.0, 200.0, 200.0, f), Some(DockEdge::Right));
    assert_eq!(hit_test_leaf(160.0, 190.0, 200.0, 200.0, f), Some(DockEdge::Bottom));
    // Exact corner tie breaks deterministically to Left.
    assert_eq!(hit_test_leaf(0.0, 0.0, 200.0, 200.0, f), Some(DockEdge::Left));

    // allow_center = false (edge_fraction = 0.5) never returns Center.
    assert_ne!(hit_test_leaf(100.0, 100.0, 200.0, 200.0, 0.5), Some(DockEdge::Center));
    // edge_fraction = 0.0 always returns Center.
    assert_eq!(hit_test_leaf(1.0, 1.0, 200.0, 200.0, 0.0), Some(DockEdge::Center));

    // Out-of-bounds and non-finite inputs return None.
    assert_eq!(hit_test_leaf(-1.0, 50.0, w, h, f), None);
    assert_eq!(hit_test_leaf(401.0, 50.0, w, h, f), None);
    assert_eq!(hit_test_leaf(50.0, f32::NAN, w, h, f), None);
    assert_eq!(hit_test_leaf(0.0, 0.0, 0.0, h, f), None);
    assert_eq!(hit_test_leaf(0.0, 0.0, w, -10.0, f), None);
}

#[test]
fn hit_test_outer_edge_and_resolve_drop_target() {
    assert_eq!(hit_test_outer_edge(2.0, 100.0, 400.0, 300.0, 0.0), None);
    assert_eq!(hit_test_outer_edge(10.0, 150.0, 400.0, 300.0, 20.0), Some(DockEdge::Left));
    assert_eq!(hit_test_outer_edge(390.0, 150.0, 400.0, 300.0, 20.0), Some(DockEdge::Right));
    assert_eq!(hit_test_outer_edge(200.0, 10.0, 400.0, 300.0, 20.0), Some(DockEdge::Top));
    assert_eq!(hit_test_outer_edge(200.0, 290.0, 400.0, 300.0, 20.0), Some(DockEdge::Bottom));
    assert_eq!(hit_test_outer_edge(200.0, 150.0, 400.0, 300.0, 20.0), None);

    // Tiny window clamps outer band to half the smaller dimension.
    assert_eq!(hit_test_outer_edge(5.0, 10.0, 20.0, 20.0, 100.0), Some(DockEdge::Left));

    let root = [10.0, 20.0, 400.0, 200.0];
    let cfg = DockZoneConfig::new().outer_edge_band(16.0);

    let empty: DockLayout<&str> = DockLayout::empty();
    assert_eq!(resolve_drop_target(&empty, root, [100.0, 100.0], cfg), Some(DockDropTarget::Empty));
    assert_eq!(resolve_drop_target(&empty, root, [5.0, 100.0], cfg), None);

    let mut layout = DockLayout::single("a");
    assert_eq!(layout.dock_at_leaf("b", &"a", DockEdge::Right, 0.5), DockOutcome::Inserted);
    // Outer band beats leaf edges when enabled.
    assert_eq!(
        resolve_drop_target(&layout, root, [14.0, 120.0], cfg),
        Some(DockDropTarget::Outer(DockEdge::Left))
    );
    // Interior of "a" hits Left leaf edge past the 16pt outer band.
    assert_eq!(
        resolve_drop_target(&layout, root, [35.0, 120.0], cfg),
        Some(DockDropTarget::Leaf { pane: "a", edge: DockEdge::Left })
    );
    // Center of "b" (x in [210, 410], center = 310).
    assert_eq!(
        resolve_drop_target(&layout, root, [310.0, 120.0], cfg),
        Some(DockDropTarget::Leaf { pane: "b", edge: DockEdge::Center })
    );
    // Maximized pane fills full root rect for hit resolution.
    assert!(layout.maximize("a"));
    assert_eq!(
        resolve_drop_target(&layout, root, [310.0, 120.0], DockZoneConfig::new()),
        Some(DockDropTarget::Leaf { pane: "a", edge: DockEdge::Center })
    );
}

#[test]
fn preview_rect_covers_expected_fractions() {
    let b = [10.0, 20.0, 200.0, 100.0];
    assert_eq!(preview_rect(b, DockEdge::Left, 0.5), [10.0, 20.0, 100.0, 100.0]);
    assert_eq!(preview_rect(b, DockEdge::Right, 0.25), [160.0, 20.0, 50.0, 100.0]);
    assert_eq!(preview_rect(b, DockEdge::Top, 0.4), [10.0, 20.0, 200.0, 40.0]);
    assert_eq!(preview_rect(b, DockEdge::Bottom, 0.5), [10.0, 70.0, 200.0, 50.0]);
    assert_eq!(preview_rect(b, DockEdge::Center, 0.25), b);
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trip_and_missing_optional_fields() {
    // Non-Default Id type confirms #[serde(default)] on Option fields imposes no Id: Default bound.
    #[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    struct PaneKey(u64);

    let mut layout = DockLayout::single(PaneKey(1));
    assert_eq!(
        layout.dock_at_leaf(PaneKey(2), &PaneKey(1), DockEdge::Right, 0.35),
        DockOutcome::Inserted
    );
    assert_eq!(
        layout.dock_at_leaf(PaneKey(3), &PaneKey(2), DockEdge::Bottom, 0.5),
        DockOutcome::Inserted
    );
    assert!(layout.maximize(PaneKey(2)));

    let json = serde_json::to_string(&layout).unwrap();
    let decoded: DockLayout<PaneKey> = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, layout);

    // Empty JSON object deserializes to an empty layout cleanly.
    let empty: DockLayout<PaneKey> = serde_json::from_str("{}").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.maximized(), None);

    // Out-of-range ratio & stale maximized recover cleanly via sanitize().
    let mut dirty: DockLayout<PaneKey> = serde_json::from_str(
        r#"{"root":{"Split":{"axis":"Horizontal","ratio":5.0,"first":{"Leaf":1},"second":{"Leaf":2}}},"maximized":99}"#,
    )
    .unwrap();
    dirty.sanitize();
    assert_eq!(dirty.split_ratio(&[]), Some(DEFAULT_MAX_RATIO));
    assert_eq!(dirty.maximized(), None);
}

#[test]
fn deep_dock_layout_operations_and_drop_are_iterative() {
    const DEPTH: usize = 20_000;

    let mut node = DockNode::Leaf(DEPTH);
    for i in (0..DEPTH).rev() {
        node = DockNode::Split {
            axis: if i % 2 == 0 { DockAxis::Horizontal } else { DockAxis::Vertical },
            ratio: if i % 2 == 0 { 0.5 } else { 2.0 },
            first: Box::new(DockNode::Leaf(i)),
            second: Box::new(node),
        };
    }

    let mut layout = DockLayout::from_root(Some(node));
    assert_eq!(layout.pane_count(), DEPTH + 1);
    assert_eq!(layout.split_ratio(&[DockBranch::Second]), Some(DEFAULT_MAX_RATIO));

    let panes = layout.panes();
    assert_eq!(panes.len(), DEPTH + 1);
    assert_eq!(panes[0], &0);
    assert_eq!(panes[DEPTH], &DEPTH);

    assert!(layout.contains(&DEPTH));
    assert!(!layout.contains(&(DEPTH + 1)));

    let path = layout.find_pane(&DEPTH).expect("deep leaf path");
    assert_eq!(path.depth(), DEPTH);
    assert_eq!(layout.all_leaf_rects([0.0, 0.0, 1000.0, 1000.0]).len(), DEPTH + 1);

    let mut cloned = layout.clone();
    assert_eq!(cloned, layout);

    assert!(layout.swap(&0, &DEPTH));
    assert_ne!(layout, cloned);
    assert_eq!(layout.panes()[0], &DEPTH);
    assert_eq!(layout.panes()[DEPTH], &0);
    assert!(layout.swap(&0, &DEPTH));
    assert_eq!(layout, cloned);

    assert_eq!(layout.replace(&DEPTH, DEPTH + 10), Some(DEPTH));
    assert_eq!(layout.replace(&(DEPTH + 10), DEPTH), Some(DEPTH + 10));

    assert_eq!(layout.dock_at_leaf(DEPTH + 1, &DEPTH, DockEdge::Right, 0.5), DockOutcome::Inserted);
    assert_eq!(layout.pane_count(), DEPTH + 2);
    assert!(layout.remove(&(DEPTH + 1)));
    assert_eq!(layout.pane_count(), DEPTH + 1);

    let mut visited = Vec::with_capacity(DEPTH + 1);
    let dropped = layout.retain(|id| {
        visited.push(*id);
        *id % 2 == 0
    });
    assert_eq!(visited, (0..=DEPTH).collect::<Vec<usize>>());
    assert_eq!(dropped, DEPTH / 2);
    assert_eq!(layout.pane_count(), DEPTH / 2 + 1);

    cloned.set_root(999);
    assert_eq!(cloned.pane_count(), 1);
    cloned.clear();
    assert!(cloned.is_empty());
    drop(layout);
}

#[test]
fn sanitize_deduplicates_large_tree_keeping_first_occurrence() {
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct UniqueId(u32);

    const UNIQUE: u32 = 10_000;
    let mut ids: Vec<u32> = (0..UNIQUE).chain((0..UNIQUE).rev()).collect();
    let mut node = DockNode::Leaf(UniqueId(ids.pop().unwrap()));
    for (step, id) in ids.into_iter().rev().enumerate() {
        node = DockNode::Split {
            axis: if step % 2 == 0 { DockAxis::Horizontal } else { DockAxis::Vertical },
            ratio: if step % 2 == 0 { f32::NAN } else { 0.5 },
            first: Box::new(DockNode::Leaf(UniqueId(id))),
            second: Box::new(node),
        };
    }

    let mut layout = DockLayout { root: Some(node), maximized: Some(UniqueId(UNIQUE + 1)) };
    layout.sanitize();
    assert_eq!(layout.pane_count(), UNIQUE as usize);
    let panes: Vec<u32> = layout.panes().into_iter().map(|id| id.0).collect();
    assert_eq!(panes, (0..UNIQUE).collect::<Vec<u32>>());
    assert_eq!(layout.split_ratio(&[]), Some(DEFAULT_SPLIT_RATIO));
    assert_eq!(layout.maximized(), None);
}

#[cfg(feature = "serde")]
#[test]
fn serde_enforces_max_dock_depth_and_supports_map_and_seq_variants() {
    fn decode_unbounded<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, serde_json::Error> {
        let mut de = serde_json::Deserializer::from_str(json);
        de.disable_recursion_limit();
        let value = serde::Deserialize::deserialize(&mut de)?;
        de.end()?;
        Ok(value)
    }

    fn nested_split_node_json(splits: usize, seq: bool) -> String {
        let mut s = String::from(r#"{"Leaf":0}"#);
        for i in 1..=splits {
            s = if seq {
                format!(r#"{{"Split":["Horizontal",0.5,{{"Leaf":{i}}},{s}]}}"#)
            } else {
                format!(r#"{{"Split":{{"axis":"Horizontal","ratio":0.5,"first":{{"Leaf":{i}}},"second":{s}}}}}"#)
            };
        }
        s
    }

    for seq in [false, true] {
        let ok_node_json = nested_split_node_json(MAX_DOCK_DEPTH, seq);
        let ok_layout: DockLayout<u32> =
            decode_unbounded(&format!(r#"{{"root":{ok_node_json}}}"#)).expect("MAX_DOCK_DEPTH allowed");
        assert_eq!(ok_layout.pane_count(), MAX_DOCK_DEPTH + 1);

        let too_deep_node_json = nested_split_node_json(MAX_DOCK_DEPTH + 1, seq);
        let err = decode_unbounded::<DockLayout<u32>>(&format!(r#"{{"root":{too_deep_node_json}}}"#))
            .unwrap_err();
        assert!(err.to_string().contains("maximum nesting depth"), "seq={seq}: {err}");

        let node_err = decode_unbounded::<DockNode<u32>>(&too_deep_node_json).unwrap_err();
        assert!(node_err.to_string().contains("maximum nesting depth"), "bare seq={seq}: {node_err}");
    }

    let seq_layout: DockLayout<u32> =
        serde_json::from_str(r#"{"root":{"Split":["Vertical",0.25,{"Leaf":1},{"Leaf":2}]}}"#).unwrap();
    assert_eq!(seq_layout.panes(), vec![&1, &2]);
    assert_eq!(seq_layout.split_ratio(&[]), Some(0.25));
    assert!(matches!(seq_layout.root(), Some(DockNode::Split { axis: DockAxis::Vertical, .. })));

    let with_extra: DockLayout<u32> = serde_json::from_str(
        r#"{"root":{"Split":{"axis":"Horizontal","ratio":0.5,"extra":123,"first":{"Leaf":1},"second":{"Leaf":2}}}}"#,
    )
    .unwrap();
    assert_eq!(with_extra.pane_count(), 2);

    assert!(serde_json::from_str::<DockLayout<u32>>(
        r#"{"root":{"Split":{"axis":"Horizontal","axis":"Vertical","ratio":0.5,"first":{"Leaf":1},"second":{"Leaf":2}}}}"#,
    ).is_err());
    assert!(serde_json::from_str::<DockLayout<u32>>(
        r#"{"root":{"Split":{"axis":"Horizontal","ratio":0.5,"first":{"Leaf":1}}}}"#,
    ).is_err());
}

#[test]
fn dock_layout_drops_panes_in_left_to_right_order() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Tracked(u32, Rc<RefCell<Vec<u32>>>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let t = |id| Tracked(id, Rc::clone(&log));
    let layout = DockLayout::from_root(Some(DockNode::Split {
        axis: DockAxis::Horizontal,
        ratio: 0.5,
        first: Box::new(DockNode::Split {
            axis: DockAxis::Vertical,
            ratio: 0.5,
            first: Box::new(DockNode::Leaf(t(1))),
            second: Box::new(DockNode::Leaf(t(2))),
        }),
        second: Box::new(DockNode::Split {
            axis: DockAxis::Vertical,
            ratio: 0.5,
            first: Box::new(DockNode::Leaf(t(3))),
            second: Box::new(DockNode::Leaf(t(4))),
        }),
    }));
    drop(layout);
    assert_eq!(*log.borrow(), vec![1, 2, 3, 4]);
}

#[test]
fn retain_and_leaf_drop_panics_unwind_deep_layout_iteratively() {
    const DEPTH: usize = 20_000;

    for left_skewed in [false, true] {
        let node = if left_skewed {
            let mut cur = DockNode::Leaf(0usize);
            for i in 1..=DEPTH {
                cur = DockNode::Split {
                    axis: DockAxis::Horizontal,
                    ratio: 0.5,
                    first: Box::new(cur),
                    second: Box::new(DockNode::Leaf(i)),
                };
            }
            cur
        } else {
            let mut cur = DockNode::Leaf(DEPTH);
            for i in (0..DEPTH).rev() {
                cur = DockNode::Split {
                    axis: DockAxis::Horizontal,
                    ratio: 0.5,
                    first: Box::new(DockNode::Leaf(i)),
                    second: Box::new(cur),
                };
            }
            cur
        };
        let mut layout = DockLayout::from_root(Some(node));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            layout.retain(|id| {
                assert_ne!(*id, DEPTH / 2, "simulated retain panic");
                true
            });
        }));
        assert!(res.is_err(), "left_skewed={left_skewed}");
        assert!(layout.is_empty(), "left_skewed={left_skewed}");
    }

    struct PanicAt {
        id: usize,
        target: usize,
    }
    impl Drop for PanicAt {
        fn drop(&mut self) {
            assert_ne!(self.id, self.target, "simulated drop panic");
        }
    }
    let mut drop_node = DockNode::Leaf(PanicAt { id: DEPTH, target: DEPTH / 2 });
    for i in (0..DEPTH).rev() {
        drop_node = DockNode::Split {
            axis: DockAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(DockNode::Leaf(PanicAt { id: i, target: DEPTH / 2 })),
            second: Box::new(drop_node),
        };
    }
    let drop_layout = DockLayout::from_root(Some(drop_node));
    let drop_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(drop_layout)));
    assert!(drop_res.is_err());
}