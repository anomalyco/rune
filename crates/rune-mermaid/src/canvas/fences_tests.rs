//! Unit tests for streaming Mermaid fence state retention and LRU eviction.

use super::*;
use crate::canvas::scenes::{BUILDS, Cache, inject_failure, scenes_slot};

fn reset() {
    *fences_slot().borrow_mut() = Fences::default();
    *scenes_slot().borrow_mut() = Cache::default();
    BUILDS.set(0);
}

fn id() -> FenceId {
    FenceId {
        document: 1,
        index: 0,
        offset: 0,
    }
}

#[test]
fn a_repeated_frontier_costs_no_build_and_a_new_line_builds_once() {
    reset();
    let style = DiagramStyle::neutral(true);
    let head = "flowchart TD\n  A[Start] --> B[Next]\n";
    let (first, held) = growing_fence(id(), head, &style, None);
    let scene = first.expect("first drawing");
    assert!(!held);
    assert_eq!(
        scenes_slot().borrow().len(),
        2,
        "cold 2-line fence caches header prefix and built scene"
    );
    {
        let slot = fences_slot();
        let fences = slot.borrow();
        let s = &fences.slots[0];
        let want = std::mem::size_of::<Slot>()
            + s.src.len()
            + s.good_src.as_ref().map_or(0, |g| g.len())
            + scene_bytes(&scene)
            + s.memory.as_ref().map_or(0, |m| m.heap_bytes());
        assert_eq!(s.bytes, want, "slot bytes walk scene_bytes once");
    }
    let first_builds = BUILDS.get();
    assert!(first_builds > 0, "a new fence lays its first lines out");
    let (again, held) = growing_fence(id(), head, &style, None);
    assert!(again.is_ok() && !held);
    assert_eq!(
        BUILDS.get(),
        first_builds,
        "the same complete lines rebuild nothing"
    );
    let next = format!("{head}  B --> C[Done]\n");
    let (grown, held) = growing_fence(id(), &next, &style, None);
    assert!(grown.is_ok() && !held);
    assert_eq!(BUILDS.get(), first_builds + 1, "one new line builds once");
}

#[test]
fn a_one_line_open_fence_after_empty_partial_line_draws_when_completed() {
    reset();
    let style = DiagramStyle::neutral(true);
    let (empty, held) = growing_fence(id(), "", &style, None);
    assert_eq!(empty.err(), Some(MermaidError::Empty));
    assert!(!held);

    let (drawn, held) = growing_fence(id(), "flowchart TD; A --> B", &style, None);
    let scene = drawn.expect("completed 1-line diagram must render instead of freezing on Empty");
    assert!(!held);
    assert!(scene.pieces.iter().any(|p| p.key == "n:A"));
    assert!(scene.pieces.iter().any(|p| p.key == "n:B"));
}

#[test]
fn crlf_and_trailing_newline_frontiers_reuse_without_rebuilding() {
    reset();
    let style = DiagramStyle::neutral(true);
    let base = "flowchart TD\r\n  A --> B";
    let (first, held) = growing_fence(id(), base, &style, None);
    assert!(first.is_ok() && !held);
    let builds = BUILDS.get();

    for same in [
        "flowchart TD\r\n  A --> B\r",
        "flowchart TD\r\n  A --> B\r\n",
        "flowchart TD\r\n  A --> B\n",
    ] {
        let (again, held) = growing_fence(id(), same, &style, None);
        assert!(again.is_ok() && !held);
    }
    assert_eq!(
        BUILDS.get(),
        builds,
        "CRLF trailing \\r / \\r\\n frontier variations reuse without rebuilding"
    );

    let grown = "flowchart TD\r\n  A --> B\r\n  B --> C\r\n";
    let (next, held) = growing_fence(id(), grown, &style, None);
    assert!(next.is_ok() && !held);
    assert_eq!(BUILDS.get(), builds + 1, "next CRLF line builds once");
}

#[test]
fn a_mid_line_rewrite_rebuilds_cleanly_and_never_holds_stale_prefix_drawing() {
    reset();
    let style = DiagramStyle::neutral(true);
    let (first, held) = growing_fence(id(), "flowchart TD\n  A --> B", &style, None);
    let first = first.expect("initial A --> B");
    assert!(!held && first.pieces.iter().any(|p| p.key == "n:B"));

    let (rewritten, held) = growing_fence(id(), "flowchart TD\n  A --> B_other", &style, None);
    let rewritten = rewritten.expect("rewritten A --> B_other");
    assert!(!held);
    assert!(rewritten.pieces.iter().any(|p| p.key == "n:B_other"));
    assert!(!rewritten.pieces.iter().any(|p| p.key == "n:B"));

    // Reset to A --> B, then rewrite B -> B_other AND fail on a trailing line in one step:
    // "flowchart TD\n  A --> B" is a byte prefix of "flowchart TD\n  A --> B_other\n...",
    // NOT a line-boundary prefix, so the stale A --> B drawing must NOT be held.
    reset();
    let style = DiagramStyle::neutral(true).max_items(3);
    let (ab, held) = growing_fence(id(), "flowchart TD\n  A --> B", &style, None);
    assert!(ab.is_ok() && !held);
    let (failed_rewrite, held) = growing_fence(
        id(),
        "flowchart TD\n  A --> B_other\n  B_other --> C",
        &style,
        None,
    );
    assert!(
        failed_rewrite.is_err() && !held,
        "mid-line rewrite followed by a failing line must not hold stale A --> B"
    );
}

#[test]
fn a_recoverable_failure_holds_the_last_good_drawing_and_the_next_line_recovers() {
    reset();
    let style = DiagramStyle::neutral(true);
    let head = "flowchart TD\n  A[Start] --> B[Next]\n";
    let first = growing_fence(id(), head, &style, None)
        .0
        .expect("first drawing");
    let failing = format!("{head}  B --> C[Done]\n");
    inject_failure();
    let (held_scene, held) = growing_fence(id(), &failing, &style, None);
    assert!(
        held,
        "a complete line that draws nothing holds the last drawing"
    );
    assert!(Rc::ptr_eq(
        &held_scene.expect("the last good drawing"),
        &first
    ));
    let (again, held) = growing_fence(id(), &failing, &style, None);
    assert!(held && Rc::ptr_eq(&again.expect("held again"), &first));
    let recovered = format!("{failing}  C --> D[Last]\n");
    let (next, held) = growing_fence(id(), &recovered, &style, None);
    let next = next.expect("recovered drawing");
    assert!(!held);
    assert!(!Rc::ptr_eq(&next, &first));
    assert!(
        next.pieces.len() > first.pieces.len(),
        "the recovered line drew"
    );
    assert_eq!(fences_slot().borrow().count(), 1);
}

#[test]
fn a_rewrite_never_holds_the_old_drawing() {
    reset();
    let style = DiagramStyle::neutral(true);
    drop(growing_fence(
        id(),
        "flowchart TD\n  A --> B\n",
        &style,
        None,
    ));
    inject_failure();
    let (result, held) = growing_fence(id(), "sequenceDiagram\n  X->>Y: hi\n", &style, None);
    assert!(
        result.is_err() && !held,
        "a replaced source shows its own failure"
    );
    assert_eq!(fences_slot().borrow().count(), 1);
}

#[test]
fn a_configuration_change_starts_a_new_slot() {
    reset();
    let style = DiagramStyle::neutral(true);
    drop(growing_fence(
        id(),
        "flowchart TD\n  A --> B\n",
        &style,
        None,
    ));
    let wide = DiagramStyle {
        max_width: 320.0,
        ..style
    };
    let (result, held) = growing_fence(id(), "flowchart TD\n  A --> B\n  B --> C\n", &wide, None);
    assert!(result.is_ok() && !held);
    assert_eq!(
        fences_slot().borrow().count(),
        1,
        "the old configuration does not serve the new one"
    );
}

#[test]
fn insertion_bounds_slots_by_lru_and_rest_sweeps_stale_slots() {
    reset();
    let style = DiagramStyle::neutral(true);
    let fence = |index: usize| FenceId {
        document: 1,
        index,
        offset: 0,
    };
    for i in 0..FENCE_LEN {
        drop(growing_fence(
            fence(i),
            "flowchart TD\n  A --> B\n",
            &style,
            None,
        ));
    }
    assert_eq!(fences_slot().borrow().count(), FENCE_LEN);

    // Touch fence(0) so fence(1) becomes the LRU slot, then insert 4 more distinct fences.
    drop(growing_fence(
        fence(0),
        "flowchart TD\n  A --> B\n",
        &style,
        None,
    ));
    for i in FENCE_LEN..(FENCE_LEN + 4) {
        drop(growing_fence(
            fence(i),
            "flowchart TD\n  A --> B\n",
            &style,
            None,
        ));
        assert!(
            fences_slot().borrow().count() <= FENCE_LEN,
            "insertion must stay bounded at <= FENCE_LEN"
        );
    }
    {
        let slot = fences_slot();
        let fences = slot.borrow();
        assert_eq!(fences.count(), FENCE_LEN);
        assert!(
            fences.slots.iter().any(|s| s.id == fence(0)),
            "recently touched fence(0) stays resident"
        );
        for evicted in 1..=4 {
            assert!(
                fences.slots.iter().all(|s| s.id != fence(evicted)),
                "LRU fence({evicted}) must be evicted on insertion"
            );
        }
    }

    // Idle rest / trim keeps fresh paused fences intact, sweeps > FENCE_STALE slots, and shrinks.
    {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        for s in &mut fences.slots {
            s.commit = if s.id == fence(0) { 100 } else { 1 };
        }
        fences.trim_unused_at(1 + FENCE_STALE + 1);
        assert_eq!(
            fences.count(),
            1,
            "fresh paused fence stays intact while stale ones sweep"
        );
        assert_eq!(fences.slots[0].id, fence(0));
        assert!(fences.slots.capacity() <= 2);
    }

    forget_fence(fence(0));
    {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        assert_eq!(fences.count(), 0);
        fences.trim_unused_at(1 + FENCE_STALE + 1);
        assert_eq!(fences.slots.capacity(), 0);
    }
}
