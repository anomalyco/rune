//! The forced focus ring under `Cx::force_focus_rings`: which control owns it, how cheaply a
//! paint finds out, and what makes the cached owners stale.

use super::query::count_ring_scans;
use super::*;
use crate::{col, el, Color};

fn view(_: &(), cx: &mut Cx<()>) -> El {
    cx.force_focus_rings();
    col().key("root").size(200.0, 120.0)
        .child(el().key("plain").size(80.0, 28.0).focusable(true).role("button").fill(Color::WHITE))
        .child(col().key("wrapped").size(80.0, 28.0).focusable(true).role("button").fill(Color::WHITE)
            .child(el().key("part").size(20.0, 20.0).focus_ring(2.0, 0.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })))
}

#[test]
fn forced_rings_skip_a_control_whose_part_draws_its_own() {
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let core = rt.core();
    let at = |key: &str| core.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect(key);
    let plain = at("plain");
    let wrapped = at("wrapped");
    assert!(core.forced_default_ring(plain), "a plain control draws the default ring");
    assert!(!core.forced_default_ring(wrapped), "the part's own ring belongs to the control");
}

/// A window of 64 plain buttons, each drawing the forced default ring.
fn button_row() -> Runtime<()> {
    Runtime::new((), |_: &(), cx: &mut Cx<()>| {
        cx.force_focus_rings();
        col().key("root").size(400.0, 400.0).children((0..64).map(|i| {
            el().key(format!("b{i}")).size(40.0, 20.0).focusable(true).role("button").fill(Color::WHITE)
        }))
    }, (400.0, 400.0), Env::new(true, 2.0))
}

/// The tree indices of [`button_row`]'s buttons, in key order.
fn button_indices(core: &RuntimeCore) -> Vec<usize> {
    let mut at: Vec<(u32, usize)> = core.tree.nodes.iter().enumerate().filter_map(|(i, n)| {
        let k = n.key.as_deref()?.strip_prefix('b')?;
        Some((k.parse().ok()?, i))
    }).collect();
    at.sort();
    at.into_iter().map(|(_, i)| i).collect()
}

#[test]
fn forced_ring_owners_are_built_once_for_the_whole_paint() {
    let mut rt = button_row();
    rt.frame(0.0);
    let core = rt.core();
    let buttons = button_indices(core);
    assert_eq!(buttons.len(), 64);
    // A cold table: the paint before this may have filled it, and the count must be the build's.
    *core.commit.ring_owners.borrow_mut() = Default::default();
    let (rings, scans) = count_ring_scans(|| buttons.iter().filter(|&&i| core.forced_default_ring(i)).count());
    assert_eq!(rings, 64);
    assert!(scans <= 130, "the ring-owner table was rebuilt per control: {scans} node visits");
}

#[test]
fn a_paint_frame_keeps_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]), "a plain control draws the default ring");
    // `paint/build/finish.rs` bumps the build generation at the end of every painted frame while
    // the tree stays put. A 120 Hz scroll must not make the table be rebuilt.
    core.tree.build_gen = core.tree.build_gen.wrapping_add(1);
    let (rings, scans) = count_ring_scans(|| buttons.iter().filter(|&&i| core.forced_default_ring(i)).count());
    assert_eq!(rings, buttons.len());
    assert_eq!(scans, 0, "a paint frame rescanned the tree: {scans} node visits");
}

#[test]
fn pruning_exited_nodes_forgets_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]));
    // Pruning compacts `tree.nodes` and renumbers node indices between commits.
    core.prune_exited();
    let (rings, scans) = count_ring_scans(|| core.forced_default_ring(buttons[0]));
    assert!(rings, "the control still draws the default ring after pruning");
    assert!(scans > 0, "the ring owners kept indices from before the nodes were compacted");
}

#[test]
fn replacing_the_nodes_forgets_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]));
    // `prune_exited` (commit/prune.rs) and the mid-commit node swap both call this: node indices
    // may have shifted, so the table's indices are stale even though no commit happened.
    core.nodes_replaced();
    let (rings, scans) = count_ring_scans(|| core.forced_default_ring(buttons[0]));
    assert!(rings, "the control still draws the default ring after its node moved");
    assert!(scans > 0, "the ring owners kept indices from the nodes they were built for");
}
