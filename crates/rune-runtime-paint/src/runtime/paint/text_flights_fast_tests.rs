//! Unit tests for single-walk text-flight target resolution and retention parity.

#![forbid(unsafe_code)]

use std::cell::Cell;

use rune_motion::{Mount, NodeId, NodeSpec, Rect, Scene};

use crate::flight::TextFlight;
use crate::runtime::RuntimeCore;
use crate::runtime::element_path::node_path;
use crate::runtime::motion::scene_access;
use crate::runtime::types::{Node, NodeKey, NodePath, TreeState};
use crate::{Cx, El, Env, Runtime, col, el};

use super::{
    FlightTarget, INLINE_FLIGHTS, PaintStateTextFlightsExt, resolve_flight_targets,
    resolve_flight_targets_in,
};

const BOUNDARY_COUNTS: [usize; 9] = [0, 1, 2, 15, 16, 17, 32, 33, 200];
const KEY_POOL: [&str; 21] = [
    "body", "title", "k0", "k1", "k2", "k3", "a", "b", "a/b", "/", "/b", "a/", "", "#!", "#0",
    "#p", "#p2", "%2F", "row%2F0", "café", "日本語",
];

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn pick_key(rng: &mut u64) -> &'static str {
    KEY_POOL[(next_u64(rng) as usize) % KEY_POOL.len()]
}

fn make_flight(target: &str, outlines_gen: u64) -> TextFlight {
    TextFlight::new(
        String::from("src"),
        String::from(target),
        Rect::new(0.0, 0.0, 40.0, 16.0),
        [0.0, 0.0, 40.0, 16.0],
        Vec::new(),
        1.0,
        0.0,
    )
    .with_outline_generation(outlines_gen)
}

fn make_node(id: u64, path: &str, key: Option<&str>, parent: Option<usize>) -> Node {
    let mut node = Node::tombstone();
    node.id = NodeId(id);
    node.path = NodePath::from(path);
    node.key = match key {
        Some(k) => NodeKey::from_str(k),
        None => NodeKey::NONE,
    };
    node.set_parent(parent);
    node
}

fn make_scene_with_exiting(exiting_ids: &[NodeId]) -> Scene {
    let mut scene = Scene::new();
    let rect = Rect::new(0.0, 0.0, 20.0, 20.0);
    for &id in exiting_ids { scene.insert(id, NodeSpec::new(rect), Mount::Initial); }
    scene.frame_at(0.0);
    for &id in exiting_ids { scene.remove(id); }
    scene.frame_at(0.01);
    for &id in exiting_ids {
        assert!(scene_access::is_exiting_phase(&scene, id), "NodeId({}) must be Exiting", id.0);
    }
    scene
}

fn reference_targets(flights: &[TextFlight], tree: &TreeState, scene: &Scene) -> Vec<Option<usize>> {
    flights
        .iter()
        .map(|f| {
            let alive = tree.walk_nodes().any(|(_, n)| {
                f.lands(&n.path, n.key.as_deref()) && !scene_access::is_exiting_phase(scene, n.id)
            });
            if !alive { return None; }
            tree.walk_nodes().find(|(_, n)| f.lands(&n.path, n.key.as_deref())).map(|(i, _)| i)
        })
        .collect()
}

fn actual_targets(flights: &[TextFlight], tree: &TreeState, scene: &Scene) -> Vec<Option<usize>> {
    let resolved = resolve_flight_targets(flights, tree, scene);
    (0..flights.len())
        .map(|i| match resolved.get(i) {
            FlightTarget::Live(slot) => Some(slot),
            FlightTarget::Missing | FlightTarget::ExitingOnly(_) => None,
        })
        .collect()
}

fn assert_parity(label: &str, flights: &[TextFlight], tree: &TreeState, scene: &Scene) {
    assert_eq!(
        actual_targets(flights, tree, scene),
        reference_targets(flights, tree, scene),
        "mismatch in {label} (F={}, live_N={})",
        flights.len(),
        tree.live_len(),
    );
}

#[test]
fn resolves_empty_tree_and_boundary_flight_counts() {
    assert_eq!(INLINE_FLIGHTS, 16);
    let empty_tree = TreeState::new();
    let empty_scene = Scene::new();
    for count in BOUNDARY_COUNTS {
        let flights: Vec<TextFlight> = (0..count).map(|i| make_flight(&format!("k-{i}"), 0)).collect();
        assert_parity("empty-tree", &flights, &empty_tree, &empty_scene);
    }

    let mut tree = TreeState::new();
    tree.push_node_for_test(make_node(1, "root", Some("root"), None));
    let mut exiting_ids = Vec::new();
    for i in 0..1_200usize {
        let id = (i as u64) + 2;
        let key_owned = (i % 5 != 0).then(|| format!("k-{i}"));
        let path = node_path("root", key_owned.as_deref(), i);
        tree.push_node_for_test(make_node(id, &path, key_owned.as_deref(), Some(0)));
        if i % 7 == 0 { exiting_ids.push(NodeId(id)); }
    }
    let scene = make_scene_with_exiting(&exiting_ids);
    for count in BOUNDARY_COUNTS {
        let all_alive: Vec<TextFlight> = (0..count).map(|i| make_flight(&format!("k-{}", i * 3 + 1), 0)).collect();
        let all_dead: Vec<TextFlight> = (0..count).map(|i| make_flight(&format!("missing-{i}"), 0)).collect();
        let mixed: Vec<TextFlight> = (0..count).map(|i| make_flight(&format!("k-{}", i * 3), 0)).collect();
        assert_parity("large-all-alive", &all_alive, &tree, &scene);
        assert_parity("large-all-dead", &all_dead, &tree, &scene);
        assert_parity("large-mixed", &mixed, &tree, &scene);
    }

    tree.sync_topo();
    let flights: Vec<TextFlight> = (0..200usize).map(|i| make_flight(&format!("k-{}", i * 4 + 1), 0)).collect();
    assert_parity("large-synced", &flights, &tree, &scene);
    let removed = tree.free_slot(2);
    assert_eq!(removed.id, NodeId(3));
    assert_parity("large-after-tombstone", &flights, &tree, &scene);
}

#[test]
fn preserves_first_slot_when_exiting_precedes_live_and_handles_duplicates() {
    let mut tree = TreeState::new();
    tree.push_node_for_test(make_node(10, "#0/body", Some("body"), None));
    tree.push_node_for_test(make_node(11, "#1/other", Some("other"), None));
    tree.push_node_for_test(make_node(12, "#2/body", Some("body"), None));
    tree.push_node_for_test(make_node(13, "#3/only-exit", Some("only-exit"), None));
    tree.set_slot_exiting_for_test(0, true);
    tree.set_slot_exiting_for_test(3, true);
    let scene = make_scene_with_exiting(&[NodeId(10), NodeId(13)]);

    // Unsynced topo yields slot 0 (exiting) before slot 2 (live): original `find()` picks slot 0.
    for count in [1, 2, 16, 17, 33, 200] {
        let dup_body: Vec<TextFlight> = (0..count).map(|_| make_flight("body", 0)).collect();
        assert_eq!(actual_targets(&dup_body, &tree, &scene), vec![Some(0); count], "count={count}");
        assert_parity("dup-body-unsynced", &dup_body, &tree, &scene);
        let only_exit: Vec<TextFlight> = (0..count).map(|_| make_flight("only-exit", 0)).collect();
        assert_eq!(actual_targets(&only_exit, &tree, &scene), vec![None; count]);
        assert_parity("only-exit", &only_exit, &tree, &scene);
    }

    // Synced topo visits present nodes before exiting nodes.
    let mut synced = TreeState::new();
    synced.push_node_for_test(make_node(1, "root", Some("root"), None));
    synced.push_node_for_test(make_node(2, "root/#0/body", Some("body"), Some(0)));
    synced.push_node_for_test(make_node(3, "root/#1/body", Some("body"), Some(0)));
    synced.set_slot_exiting_for_test(1, true);
    synced.sync_topo();
    let synced_scene = make_scene_with_exiting(&[NodeId(2)]);
    for count in [1, 16, 17, 64] {
        let flights: Vec<TextFlight> = (0..count).map(|_| make_flight("body", 0)).collect();
        assert_eq!(actual_targets(&flights, &synced, &synced_scene), vec![Some(2); count]);
        assert_parity("dup-body-synced", &flights, &synced, &synced_scene);
    }
}

#[test]
fn handles_scoped_escaped_and_edge_case_selectors() {
    let mut tree = TreeState::new();
    let specs: &[(&str, Option<&str>, bool)] = &[
        ("#0/scroll/#0/msg-1/#1/body", Some("body"), false),
        ("#0/scroll/#0/msg-2/#1/body", Some("body"), false),
        ("#0/rows/#!row%2F0/field", Some("field"), false),
        ("#0/a/#!b%2Fc", Some("b/c"), false),
        ("#0/x/#!%252F/leaf", Some("leaf"), false),
        ("#0/a/#!/body", Some("body"), false),
        ("#!/#!/body", Some("body"), false),
        ("#!/#!/#!", Some(""), false),
        ("body", Some("body"), false),
        ("/body", Some("body"), false),
        ("#0/mismatched", Some("body"), false),
        ("#0/#p/body", Some("body"), false),
        ("#0/#p2/row/body", Some("body"), false),
        ("#0/#!a%2Fb", Some("a/b"), true),
        ("#0/a/b", Some("b"), false),
        ("#0/café/日本語", Some("日本語"), false),
        ("#0/leading-slash", Some("/lead"), false),
    ];
    let mut exiting_ids = Vec::new();
    for (idx, spec) in specs.iter().enumerate() {
        let id = (idx as u64) + 1;
        tree.push_node_for_test(make_node(id, spec.0, spec.1, None));
        if spec.2 { exiting_ids.push(NodeId(id)); }
    }
    let scene = make_scene_with_exiting(&exiting_ids);
    let selectors = [
        "body", "msg-1/body", "msg-2/body", "scroll/msg-2/body", "scroll/body", "msg-9/body",
        "row/0/field", "a/b/c", "b/c", "%2F/leaf", "a//body", "//body", "/body", "/", "//", "",
        "row/body", "a/b", "café/日本語", "/lead", "missing/body", "msg-2/",
    ];
    let flights: Vec<TextFlight> = selectors.iter().map(|s| make_flight(s, 0)).collect();
    assert!(flights.len() > INLINE_FLIGHTS);
    assert_parity("edge-selectors-indexed", &flights, &tree, &scene);
    for sel in selectors { assert_parity(sel, &[make_flight(sel, 0)], &tree, &scene); }
}

#[test]
fn stops_walking_early_and_caches_exiting_checks_per_node() {
    let mut tree = TreeState::new();
    for i in 0..1_200usize {
        if i < 600 {
            let key = format!("k-{i}");
            tree.push_node_for_test(make_node((i as u64) + 1, &key, Some(&key), None));
        } else {
            let path = format!("#0/msg-{i}/body");
            tree.push_node_for_test(make_node((i as u64) + 1, &path, Some("body"), None));
        }
    }

    let run = |flights: &[TextFlight], exiting_slot: Option<usize>| -> (Vec<FlightTarget>, usize, usize) {
        let visits = Cell::new(0usize);
        let checks = Cell::new(0usize);
        let iter = tree.walk_nodes().inspect(|_| visits.set(visits.get() + 1));
        let resolved = resolve_flight_targets_in(flights, iter, |node| {
            checks.set(checks.get() + 1);
            exiting_slot == Some((node.id.0 - 1) as usize)
        });
        ((0..flights.len()).map(|i| resolved.get(i)).collect(), visits.get(), checks.get())
    };

    assert_eq!(run(&[], None), (Vec::new(), 0, 0));
    assert_eq!(run(&[make_flight("k-0", 0)], None), (vec![FlightTarget::Live(0)], 1, 1));
    let f16: Vec<TextFlight> = (0..16usize).map(|i| make_flight(&format!("k-{i}"), 0)).collect();
    assert_eq!(run(&f16, None), ((0..16).map(FlightTarget::Live).collect::<Vec<_>>(), 16, 16));
    let f16_dup: Vec<TextFlight> = (0..16).map(|_| make_flight("k-3", 0)).collect();
    assert_eq!(run(&f16_dup, None), (vec![FlightTarget::Live(3); 16], 4, 1));
    let f17: Vec<TextFlight> = (0..17usize).map(|i| make_flight(&format!("k-{i}"), 0)).collect();
    assert_eq!(run(&f17, None), ((0..17).map(FlightTarget::Live).collect::<Vec<_>>(), 17, 17));
    let f200_dup: Vec<TextFlight> = (0..200).map(|_| make_flight("k-3", 0)).collect();
    assert_eq!(run(&f200_dup, None), (vec![FlightTarget::Live(3); 200], 4, 1));
    let f200_dead: Vec<TextFlight> = (0..200usize).map(|i| make_flight(&format!("nope-{i}"), 0)).collect();
    assert_eq!(run(&f200_dead, None), (vec![FlightTarget::Missing; 200], 1_200, 0));
    let f200_scoped: Vec<TextFlight> = (600..800).map(|i| make_flight(&format!("msg-{i}/body"), 0)).collect();
    assert_eq!(run(&f200_scoped, None), ((600..800).map(FlightTarget::Live).collect::<Vec<_>>(), 800, 200));

    // Exiting slot 600 ("body") keeps scanning until live slot 601 and preserves slot 600.
    assert_eq!(run(&[make_flight("body", 0)], Some(600)), (vec![FlightTarget::Live(600)], 602, 2));
    let f17_body: Vec<TextFlight> = (0..17).map(|_| make_flight("body", 0)).collect();
    assert_eq!(run(&f17_body, Some(600)), (vec![FlightTarget::Live(600); 17], 602, 2));
}

#[test]
fn randomized_differential_parity_matches_nested_scan() {
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    for case in 0..120usize {
        let mut tree = TreeState::new();
        let node_count = (next_u64(&mut rng) % 48) as usize;
        let synced = case % 3 == 0 && node_count > 0;
        let mut exiting_ids = Vec::new();
        let mut present_slots: Vec<usize> = Vec::new();
        let mut paths: Vec<String> = Vec::with_capacity(node_count);

        for i in 0..node_count {
            let parent = if i == 0 {
                None
            } else if synced {
                Some(present_slots[(next_u64(&mut rng) as usize) % present_slots.len()])
            } else {
                Some((next_u64(&mut rng) % (i as u64)) as usize)
            };
            let key = (next_u64(&mut rng) % 4 != 0).then(|| pick_key(&mut rng));
            let path = if next_u64(&mut rng) % 8 == 0 {
                format!("#0/{}", pick_key(&mut rng))
            } else {
                node_path(parent.map_or("", |p| paths[p].as_str()), key, i)
            };
            let id = (i as u64) + 1;
            let slot = tree.push_node_for_test(make_node(id, &path, key, parent));
            if next_u64(&mut rng) % 4 == 0 && (!synced || i > 0) {
                exiting_ids.push(NodeId(id));
                if synced && next_u64(&mut rng) % 2 == 0 {
                    tree.set_slot_exiting_for_test(slot, true);
                } else {
                    present_slots.push(slot);
                }
            } else {
                present_slots.push(slot);
            }
            paths.push(path);
        }
        if synced { tree.sync_topo(); }
        let scene = make_scene_with_exiting(&exiting_ids);
        let flight_count = match case % 7 {
            0 => 0, 1 => 1, 2 => 2, 3 => 16, 4 => 17, 5 => 33,
            _ => (next_u64(&mut rng) % 50) as usize,
        };
        let mut flights: Vec<TextFlight> = Vec::with_capacity(flight_count);
        for _ in 0..flight_count {
            let sel = match next_u64(&mut rng) % 5 {
                0 if !flights.is_empty() => flights[(next_u64(&mut rng) as usize) % flights.len()].target_key.clone(),
                0..=2 => String::from(pick_key(&mut rng)),
                3 => format!("{}/{}", pick_key(&mut rng), pick_key(&mut rng)),
                _ => format!("{}/{}/{}", pick_key(&mut rng), pick_key(&mut rng), pick_key(&mut rng)),
            };
            flights.push(make_flight(&sel, 0));
        }
        assert_parity("randomized", &flights, &tree, &scene);
    }
}

fn empty_boxes_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(240.0, 160.0).child(el().key("box-a").size(40.0, 20.0)).child(el().key("box-b").size(40.0, 20.0))
}

fn run_draw(core: &mut RuntimeCore, flights: &mut Vec<TextFlight>, use_empty_tree: bool) -> bool {
    let empty_tree = TreeState::new();
    let tree = if use_empty_tree { &empty_tree } else { &core.tree };
    let geom = core.tree.geom(&core.commit.layout);
    core.paint.draw_text_flights(
        flights, tree, geom, &core.scene, &mut core.text, &mut core.images, &mut core.instances,
        1.0, 0.0, false, (240.0, 160.0),
    )
}

#[test]
fn draw_text_flights_filters_empty_stale_gen_empty_tree_and_non_text() {
    crate::register_paint_hooks();
    let mut rt = Runtime::new((), empty_boxes_view, (240.0, 160.0), Env::new(true, 1.0));
    let tx = rt.transaction();
    rt.commit(&tx);
    let core = rt.core_mut();
    let outlines_gen = core.text.atlas.outlines.generation();
    let stale_gen = outlines_gen.wrapping_add(1);

    assert!(!run_draw(core, &mut Vec::new(), false));
    let mut stale: Vec<TextFlight> = (0..24).map(|_| make_flight("box-a", stale_gen)).collect();
    assert!(!run_draw(core, &mut stale, false));
    assert!(stale.is_empty());

    let mut on_empty: Vec<TextFlight> = (0..24usize).map(|i| make_flight(&format!("k-{i}"), outlines_gen)).collect();
    assert!(!run_draw(core, &mut on_empty, true));
    assert!(on_empty.is_empty());

    for count in [1usize, 16, 17, 40] {
        let mut mixed: Vec<TextFlight> = (0..count)
            .map(|i| match i % 3 {
                0 => make_flight("box-a", outlines_gen),
                1 => make_flight("missing", outlines_gen),
                _ => make_flight("box-b", stale_gen),
            })
            .collect();
        assert!(!run_draw(core, &mut mixed, false));
        assert!(mixed.is_empty());
    }
    assert!(core.instances.is_empty());
}
