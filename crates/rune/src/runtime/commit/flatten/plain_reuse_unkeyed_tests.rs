//! Parity and shift-diagnostic tests for unkeyed positional plain same-slot reuse.

use super::*;
use crate::{Color, Cx, El, Env, Runtime, TextStyle, col, row, text};

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            ia.rect.map(f32::to_bits),
            ib.rect.map(f32::to_bits),
            "{label}[{idx}].rect"
        );
        assert_eq!(
            ia.radii.map(f32::to_bits),
            ib.radii.map(f32::to_bits),
            "{label}[{idx}].radii"
        );
        assert_eq!(
            ia.fill.map(f32::to_bits),
            ib.fill.map(f32::to_bits),
            "{label}[{idx}].fill"
        );
        assert_eq!(
            ia.border.map(f32::to_bits),
            ib.border.map(f32::to_bits),
            "{label}[{idx}].border"
        );
        assert_eq!(
            ia.params.map(f32::to_bits),
            ib.params.map(f32::to_bits),
            "{label}[{idx}].params"
        );
        assert_eq!(
            ia.uv.map(f32::to_bits),
            ib.uv.map(f32::to_bits),
            "{label}[{idx}].uv"
        );
        assert_eq!(
            ia.clip.map(f32::to_bits),
            ib.clip.map(f32::to_bits),
            "{label}[{idx}].clip"
        );
        assert_eq!(ia.kind, ib.kind, "{label}[{idx}].kind");
    }
}

#[test]
fn unkeyed_path_matches_handles_single_and_multi_digit_and_rejects_malformed() {
    assert!(unkeyed_path_matches("#0", "", 0));
    assert!(unkeyed_path_matches("#9", "", 9));
    assert!(unkeyed_path_matches("#10", "", 10));
    assert!(unkeyed_path_matches("root/row-0/#0", "root/row-0", 0));
    assert!(unkeyed_path_matches("root/row-0/#42", "root/row-0", 42));
    assert!(!unkeyed_path_matches("root/row-0/#00", "root/row-0", 0));
    assert!(!unkeyed_path_matches("root/row-0/#01", "root/row-0", 1));
    assert!(!unkeyed_path_matches("root/row-0/#010", "root/row-0", 10));
    assert!(!unkeyed_path_matches("root/row-0/#", "root/row-0", 0));
    assert!(!unkeyed_path_matches("root/row-0/#1a", "root/row-0", 1));
    assert!(!unkeyed_path_matches(
        "root/row-0/#1/child",
        "root/row-0",
        1
    ));
    assert!(!unkeyed_path_matches("root/row-0/key", "root/row-0", 0));
    assert!(!unkeyed_path_matches("", "root", 0));
}

#[test]
fn unkeyed_positional_children_reuse_while_sibling_mutates_without_coalescing() {
    struct State {
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ts = TextStyle::new(13.0, 400.0).lh(18.0);
        col().key("root").size(320.0, 120.0).child(
            row()
                .key("card")
                .w_full()
                .h(40.0)
                .gap(8.0)
                .child(El::style(text("Steady Title"), ts).color(Color::WHITE))
                .child(
                    El::style(text(format!("tick {}", s.tick)), ts)
                        .color(Color::rgb(0.6, 0.6, 0.6)),
                )
                .child(
                    row()
                        .size(48.0, 20.0)
                        .fill(Color::rgb(0.2, 0.4, 0.8))
                        .child(El::style(text("OK"), ts).color(Color::WHITE)),
                ),
        )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (320.0, 120.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let title_e0 = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#0")
        .unwrap()
        .epoch();
    let meta_e0 = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#1")
        .unwrap()
        .epoch();
    let badge_e0 = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#2")
        .unwrap()
        .epoch();

    reset_plain_slot_reuse_hits();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        plain_slot_reuse_hits() >= 2,
        "unchanged unkeyed title leaf and 1-level badge wrapper must reuse (hits={})",
        plain_slot_reuse_hits()
    );
    assert_eq!(
        plain_slot_coalesced_merges(),
        0,
        "unkeyed siblings must never coalesce across ReusedSpans"
    );

    let title = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#0")
        .unwrap();
    let meta = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#1")
        .unwrap();
    let badge = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/card/#2")
        .unwrap();
    assert_eq!(
        title.epoch(),
        title_e0,
        "unchanged unkeyed title must preserve epoch"
    );
    assert!(
        title.rebuilt() && !title.repainted(),
        "reused unkeyed title keeps damage semantics"
    );
    assert_ne!(
        meta.epoch(),
        meta_e0,
        "mutated unkeyed meta must rebuild with a fresh epoch"
    );
    assert_eq!(
        badge.epoch(),
        badge_e0,
        "unchanged unkeyed wrapper badge must preserve epoch"
    );
    assert!(
        badge.rebuilt() && !badge.repainted(),
        "reused unkeyed badge keeps damage semantics"
    );

    let mut fresh = Runtime::new(State { tick: 1 }, view, (320.0, 120.0), env);
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "unkeyed plain reuse");
}

#[test]
fn unkeyed_plain_reuse_preserves_shift_diagnostics_and_absolute_snap() {
    struct State {
        inserted: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut c = col().key("root").size(240.0, 200.0);
        // Unchanged unkeyed leading plain sibling reuses at #0 even when later siblings shift.
        c = c.child(crate::el().size(40.0, 20.0).fill(Color::rgb(0.2, 0.4, 0.8)));
        if s.inserted {
            c = c.child(crate::el().size(40.0, 24.0).fill(Color::rgb(0.2, 0.7, 0.3)));
        }
        // Interactive unkeyed sibling shifts when `inserted` toggles -> triggers key_warnings.
        c = c.child(
            crate::el()
                .size(60.0, 24.0)
                .fill(Color::rgb(0.8, 0.2, 0.2))
                .on_press(|_: &mut State| {}),
        );
        // Unkeyed Position::Absolute sibling jumps from x=10 to x=120 -> must snap, not slide.
        let abs_x = if s.inserted { 120.0 } else { 10.0 };
        c = c.child(
            crate::el()
                .absolute(abs_x, 40.0)
                .size(30.0, 20.0)
                .fill(Color::WHITE),
        );
        c
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { inserted: false }, view, (240.0, 200.0), env);
    rt.set_system_reduced_motion(false);
    rt.commit.enable_key_warnings();
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.inserted = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    assert!(
        plain_slot_reuse_hits() >= 1,
        "unchanged leading unkeyed plain sibling should reuse at #0"
    );
    assert_eq!(plain_slot_coalesced_merges(), 0);
    assert!(
        !rt.commit.key_warnings().unwrap().is_empty(),
        "unkeyed insertion ahead of interactive sibling must still emit key warning"
    );
    let abs_node = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path.as_str() == "root/#3")
        .unwrap();
    let frame = rt.scene.get(abs_node.id, rune_motion::prop::FRAME).unwrap();
    assert!(
        (frame.x - 120.0).abs() < 0.01,
        "reused/shifted unkeyed Position::Absolute sibling must land at x=120, got {frame:?}"
    );
}
