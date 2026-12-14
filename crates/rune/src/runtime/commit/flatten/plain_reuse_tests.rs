use super::*;
use crate::{Color, Env, Runtime, col, row, text};

fn assert_instances_bit_identical(a: &[rune_render::Instance], b: &[rune_render::Instance], ctx: &str) {
    assert_eq!(a.len(), b.len(), "{ctx}: instance count mismatch");
    for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
        assert_eq!(bytemuck::bytes_of(x), bytemuck::bytes_of(y), "{ctx}: instance {i} differs");
    }
}

#[test]
fn plain_same_slot_reuse_tracks_whole_rows_inheritance_toggles_and_mixed_siblings() {
    #[derive(Clone)]
    struct WholeRowsState {
        whole: bool,
        revs: Vec<u32>,
    }

    fn list_view(s: &WholeRowsState, _: &mut crate::Cx<WholeRowsState>) -> El {
        let mut list = col().key("list").w_full();
        if s.whole {
            list = list.whole_rows();
        }
        list.children(s.revs.iter().enumerate().map(|(i, &rev)| {
            row()
                .key(format!("r-{i}"))
                .w_full()
                .h(24.0)
                .child(text(format!("Row {i}")).color(Color::WHITE))
                .child(text(format!("v{rev}")).color(Color::WHITE))
        }))
    }

    // 1. Steady-state `.whole_rows()` column: updating 1 of 32 rows hits 31/31 plain reuse slots.
    let mut rt = Runtime::new(WholeRowsState { whole: true, revs: vec![0; 32] }, list_view, (400.0, 800.0), Env::new(true, 2.0));
    rt.frame(0.0);
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| { tx.instant(); s.revs[5] = 1; });
    rt.frame(1.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 31, "31/31 untouched rows under .whole_rows() must reuse");
    let mut fresh = Runtime::new(rt.state.clone(), list_view, (400.0, 800.0), Env::new(true, 2.0));
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "whole-rows-steady");

    // 2. Ancestor `.whole_rows()` toggle false -> true -> false invalidates on transition, reuses after.
    let mut tog = Runtime::new(WholeRowsState { whole: false, revs: vec![0; 32] }, list_view, (400.0, 800.0), Env::new(true, 2.0));
    tog.frame(0.0);
    assert!(tog.tree.nodes.iter().filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-"))).all(|n| !n.in_whole_rows()));

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| { tx.instant(); s.whole = true; });
    tog.frame(1.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 0, "toggling ancestor whole_rows false -> true must miss reuse");
    assert!(tog.tree.nodes.iter().filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-"))).all(|n| n.in_whole_rows()));

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| { tx.instant(); s.revs[3] = 1; });
    tog.frame(2.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 31, "steady state after whole_rows = true must hit 31/31");

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| { tx.instant(); s.whole = false; });
    tog.frame(3.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 0, "toggling ancestor whole_rows true -> false must miss reuse");
    assert!(tog.tree.nodes.iter().filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-"))).all(|n| !n.in_whole_rows()));

    // 3. Mixed child sibling flags: child 0 sets `.whole_rows()`, child 1 does not; child 1 must not inherit child 0's flag.
    #[derive(Clone)]
    struct SibState {
        tick: u32,
        second_whole: bool,
    }
    fn sib_view(s: &SibState, _: &mut crate::Cx<SibState>) -> El {
        let mut c1 = col().key("c1").size(40.0, 20.0);
        if s.second_whole {
            c1 = c1.whole_rows();
        }
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(
                row()
                    .key("pair")
                    .size(120.0, 30.0)
                    .child(col().key("c0").size(40.0, 20.0).whole_rows())
                    .child(c1),
            )
            .child(text(format!("t{}", s.tick)).key("tick").color(Color::WHITE))
    }

    let mut srt = Runtime::new(SibState { tick: 0, second_whole: false }, sib_view, (200.0, 100.0), Env::new(true, 1.0));
    srt.frame(0.0);
    reset_plain_slot_reuse_hits();
    srt.update(|s, tx| { tx.instant(); s.tick = 1; });
    srt.frame(1.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 1, "untouched pair with mixed whole_rows children must reuse");
    let c0 = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c0")).unwrap();
    let c1 = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c1")).unwrap();
    assert!(c0.in_whole_rows() && !c1.in_whole_rows(), "child 1 must not inherit child 0's IN_WHOLE_ROWS flag");

    let pair_steady = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("pair")).unwrap();
    assert!(
        pair_steady.rebuilt() && !pair_steady.repainted(),
        "steady-state plain-reused pair is marked rebuilt without repaint"
    );

    reset_plain_slot_reuse_hits();
    srt.update(|s, tx| { tx.instant(); s.second_whole = true; });
    srt.frame(2.0 / 60.0);
    let pair_after = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("pair")).unwrap();
    let c0_after = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c0")).unwrap();
    let c1_after = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c1")).unwrap();
    let tick_after = srt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("tick")).unwrap();
    assert!(pair_after.rebuilt(), "toggling child 1's whole_rows must invalidate wrapper plain reuse");
    assert!(c1_after.rebuilt() && c1_after.in_whole_rows(), "child 1 must rebuild with IN_WHOLE_ROWS = true");
    assert!(
        c0_after.rebuilt() && !c0_after.repainted() && c0_after.in_whole_rows(),
        "unchanged keyed c0 plain-reuses independently without repaint"
    );
    assert!(
        tick_after.rebuilt() && !tick_after.repainted(),
        "unchanged keyed tick plain-reuses independently without repaint"
    );
    assert_eq!(plain_slot_reuse_hits(), 2, "c0 and tick must independently reuse after pair misses");
}

#[test]
fn plain_reuse_marks_frame_damage_rebuilt_without_repaint_or_memo_reuse_count() {
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        let _ = s.tick;
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(
                row()
                    .key("plain-row")
                    .size(160.0, 28.0)
                    .child(text("Static").key("plain-leaf").color(Color::WHITE)),
            )
            .child(text("Other").key("plain-solo").color(Color::WHITE))
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let row_epoch_before = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("plain-row"))
        .unwrap()
        .epoch();

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(plain_slot_reuse_hits(), 2, "plain-row and plain-solo must both hit plain slot reuse");
    let row_epoch_after = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("plain-row"))
        .unwrap()
        .epoch();
    assert_eq!(row_epoch_after, row_epoch_before, "plain reuse must keep epoch intact for PaintKeep");
    assert_eq!(
        rt.core().commit.memo.last_reused_nodes,
        0,
        "plain reuse without memo(...) must not count toward MemoCache::last_reused_nodes"
    );
    let dmg = rt.frame_damage();
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-row")),
        "FrameDamage::rebuilt must include plain-reused wrapper (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-leaf")),
        "FrameDamage::rebuilt must include plain-reused child (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-solo")),
        "FrameDamage::rebuilt must include plain-reused leaf (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.repainted.is_empty(),
        "FrameDamage::repainted must stay empty when no node changes paint state (got {:?})",
        dmg.repainted
    );
}
