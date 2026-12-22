//! Parity and shift-diagnostic tests for unkeyed positional plain same-slot reuse.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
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
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            // Independent `TextSystem` glyph atlases can pack subpixel glyphs at different shelf
            // origins (`uv[0..2]`) across frames; compare the glyph mask extent (`uv[2..4]`).
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]"
            );
        } else {
            assert_eq!(
                ia.uv.map(f32::to_bits),
                ib.uv.map(f32::to_bits),
                "{label}[{idx}].uv"
            );
        }
        assert_eq!(
            ia.clip.map(f32::to_bits),
            ib.clip.map(f32::to_bits),
            "{label}[{idx}].clip"
        );
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
        assert_eq!(ia.kind(), ib.kind(), "{label}[{idx}].kind");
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
    const GRAY: Color = Color {
        r: 0.6,
        g: 0.6,
        b: 0.6,
        a: 1.0,
    };
    const BLUE: Color = Color {
        r: 0.2,
        g: 0.4,
        b: 0.8,
        a: 1.0,
    };

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ts = TextStyle::new(13.0, 400.0).lh(18.0);
        col().key("root").size(320.0, 120.0).child(
            row()
                .key("card")
                .w_full()
                .h(40.0)
                .gap(8.0)
                .child(text("Steady Title").font(ts).color(Color::WHITE))
                .child(text(format!("tick {}", s.tick)).font(ts).color(GRAY))
                .child(
                    row()
                        .size(48.0, 20.0)
                        .fill(BLUE)
                        .child(text("OK").font(ts).color(Color::WHITE)),
                ),
        )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (320.0, 120.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let title_e0 = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/card/#0")
        .unwrap()
        .epoch();
    let meta_e0 = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/card/#1")
        .unwrap()
        .epoch();
    let badge_e0 = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/card/#2")
        .unwrap()
        .epoch();

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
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
        "unkeyed siblings must never coalesce in sparse-slot mode"
    );

    let title = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/card/#0")
        .unwrap();
    let meta = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/card/#1")
        .unwrap();
    let badge = rt
        .tree
        .iter_nodes()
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
    const BLUE: Color = Color {
        r: 0.2,
        g: 0.4,
        b: 0.8,
        a: 1.0,
    };
    const GREEN: Color = Color {
        r: 0.2,
        g: 0.7,
        b: 0.3,
        a: 1.0,
    };
    const RED: Color = Color {
        r: 0.8,
        g: 0.2,
        b: 0.2,
        a: 1.0,
    };

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut c = col().key("root").size(240.0, 200.0);
        // Unchanged unkeyed leading plain sibling reuses at #0 even when later siblings shift.
        c = c.child(crate::el().size(40.0, 20.0).fill(BLUE));
        if s.inserted {
            // Inserted ahead of the interactive & absolute siblings, shifting their positional IDs.
            c = c.child(crate::el().size(40.0, 24.0).fill(GREEN));
        }
        // Interactive unkeyed sibling shifts (#1 -> #2) -> triggers key_warnings.
        c = c.child(
            crate::el()
                .size(60.0, 24.0)
                .fill(RED)
                .on_press(|_: &mut State| {}),
        );
        // Two unkeyed Position::Absolute siblings so positional ID root/#3 SURVIVES insertion:
        // before insert: root/#2 is at x=10, root/#3 is at x=160.
        // after insert:  root/#3 now holds the x=10 box (same NodeId, rect jumps 160 -> 10)
        // and must snap instantaneously instead of springing from x=160.
        c = c.child(
            crate::el()
                .absolute(10.0, 60.0)
                .size(30.0, 20.0)
                .fill(Color::WHITE),
        );
        c = c.child(
            crate::el()
                .absolute(160.0, 60.0)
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
    rt.frame(1.0 / 60.0);

    let abs3_before = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/#3")
        .unwrap();
    let surviving_id = abs3_before.id;
    let frame_before = rt
        .core()
        .scene_get(surviving_id, rune_motion::prop::FRAME)
        .unwrap();
    assert!(
        (frame_before.x - 160.0).abs() < 0.01,
        "initial root/#3 starts at x=160, got {frame_before:?}"
    );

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
    let abs3_after = rt
        .tree
        .iter_nodes()
        .find(|n| n.path.as_str() == "root/#3")
        .unwrap();
    assert_eq!(
        abs3_after.id, surviving_id,
        "root/#3 must reuse the surviving positional NodeId so snap detection is exercised"
    );
    let frame_after = rt
        .scene
        .get(surviving_id, rune_motion::prop::FRAME)
        .unwrap();
    assert!(
        (frame_after.x - 10.0).abs() < 0.01,
        "surviving shifted unkeyed Position::Absolute sibling must snap immediately to x=10, got {frame_after:?}"
    );
    assert!(
        !rt.scene.store().is_node_animating(surviving_id),
        "snapped Position::Absolute sibling must not carry an in-flight frame spring"
    );
}

#[test]
fn eager_grid_nchild_plain_rows_reuse_coalesce_and_match_fresh_parity() {
    #[derive(Clone)]
    struct GridState {
        active: usize,
    }
    const CELL_BG: Color = Color {
        r: 0.05,
        g: 0.06,
        b: 0.08,
        a: 1.0,
    };
    const CELL_HI: Color = Color {
        r: 0.14,
        g: 0.24,
        b: 0.42,
        a: 1.0,
    };
    const ROWS: usize = 20;
    const COLS: usize = 12;

    fn view(s: &GridState, _: &mut Cx<GridState>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("grid-eager")
                    .gap(2.0)
                    .children((0..ROWS).map(|r| {
                        let base = r * COLS;
                        row()
                            .key(format!("gr-{r}"))
                            .gap(2.0)
                            .children((0..COLS).map(|c| {
                                let idx = base + c;
                                row()
                                    .key(format!("g-{idx}"))
                                    .size(48.0, 24.0)
                                    .px(4.0)
                                    .center_y()
                                    .radius(3.0)
                                    .fill(if idx == s.active { CELL_HI } else { CELL_BG })
                                    .child(
                                        text(format!("R{r}C{c}"))
                                            .font(font)
                                            .color(Color::WHITE)
                                            .truncate(),
                                    )
                            }))
                    })),
            )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(GridState { active: 0 }, view, (640.0, 540.0), env);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    let row5_e0 = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("gr-5"))
        .unwrap()
        .epoch();
    let cell_r5c3_e0 = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("g-63"))
        .unwrap()
        .epoch();

    let row5_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("gr-5")).unwrap();
    let cell_r5c3_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("g-63")).unwrap();
    let ptr_before = rt.tree.storage_ptr();

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.active = 10 * COLS + 4;
    });
    let mut tx = rt.transaction();
    tx.instant();
    let measured = rt.measure(&tx);
    assert!(
        plain_slot_reuse_hits() >= (ROWS - 2) as u64,
        "unchanged N-child rows must hit plain slot reuse (hits={})",
        plain_slot_reuse_hits()
    );
    assert_eq!(plain_slot_coalesced_merges(), 0);
    assert_eq!(rt.tree.storage_ptr(), ptr_before, "in-place reuse must keep slot storage pointer");
    assert!(measured.delta.inserted.is_empty() && measured.delta.removed.is_empty());
    assert!(!measured.delta.updated.contains(&row5_slot));
    assert!(!measured.delta.updated.contains(&cell_r5c3_slot));
    rt.core_mut().discard_measured(measured);

    reset_plain_slot_reuse_hits();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(plain_slot_reuse_hits() >= (ROWS - 2) as u64);
    assert_eq!(rt.tree.storage_ptr(), ptr_before);
    let row5_e1 = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("gr-5"))
        .unwrap()
        .epoch();
    let cell_r5c3_e1 = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("g-63"))
        .unwrap()
        .epoch();
    assert_eq!(
        row5_e0, row5_e1,
        "unchanged N-child plain row must reuse in place"
    );
    assert_eq!(
        cell_r5c3_e0, cell_r5c3_e1,
        "cells inside reused N-child row must preserve epoch"
    );

    let mut fresh = Runtime::new(rt.state.clone(), view, (640.0, 540.0), env);
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "eager-grid-nchild-reuse");
    assert_eq!(rt.tree.live_len(), fresh.tree.live_len());
    for (i, ((ia, a), (ib, b))) in rt.tree.walk_nodes().zip(fresh.tree.walk_nodes()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "node {i} path");
        assert_eq!(
            rt.node_target(ia).map(f32::to_bits),
            fresh.node_target(ib).map(f32::to_bits),
            "node {i} target"
        );
    }
}

#[test]
fn unkeyed_nchild_plain_containers_reuse_without_cross_sibling_coalescing() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        col()
            .key("root")
            .size(400.0, 200.0)
            .child(
                row()
                    .h(28.0)
                    .children((0..6).map(|c| text(format!("A{c}")).font(font).color(Color::WHITE))),
            )
            .child(
                row()
                    .h(28.0)
                    .children((0..6).map(|c| text(format!("B{c}")).font(font).color(Color::WHITE))),
            )
            .child(
                text(format!("tick {}", s.tick))
                    .key("tick")
                    .font(font)
                    .color(Color::WHITE),
            )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (400.0, 200.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        plain_slot_reuse_hits() >= 2,
        "unkeyed N-child plain rows must reuse"
    );
    assert_eq!(
        plain_slot_coalesced_merges(),
        0,
        "unkeyed N-child siblings must stay uncoalesced for shift diagnostics"
    );
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InputSlotKind {
    Text,
    Input,
    DemotedInput,
}

fn build_input_slot(
    kind: InputSlotKind,
    val: &str,
    edit: &crate::TextEdit,
    keyed: bool,
    font: TextStyle,
) -> El {
    let el = match kind {
        InputSlotKind::Text => text(val).font(font).color(Color::WHITE),
        InputSlotKind::Input => crate::text_input(edit, font).color(Color::WHITE),
        InputSlotKind::DemotedInput => crate::text_input(edit, font)
            .color(Color::WHITE)
            .read_only(true)
            .selectable(true),
    };
    if keyed { el.key("name") } else { el }
}

fn build_input_slot_list(
    keyed: bool,
    leaf_count: usize,
    kind: InputSlotKind,
    val: &str,
    edit: &crate::TextEdit,
    font: TextStyle,
) -> El {
    let steady = {
        let r = row().h(24.0).child(text("steady").font(font).color(Color::WHITE));
        if keyed { r.key("steady") } else { r }
    };
    let mut line = row().h(24.0);
    if keyed {
        line = line.key("line");
    }
    if leaf_count == 1 {
        line = line.child(build_input_slot(kind, val, edit, keyed, font));
    } else {
        let s0 = text("s0").font(font).color(Color::WHITE);
        line = line.child(if keyed { s0.key("s0") } else { s0 });
        line = line.child(build_input_slot(kind, val, edit, keyed, font));
        for i in 2..leaf_count {
            let si = text(format!("s{i}")).font(font).color(Color::WHITE);
            line = line.child(if keyed { si.key(format!("s{i}")) } else { si });
        }
    }
    let list = col().child(steady).child(line);
    if keyed { list.key("list") } else { list }
}

struct InputSlotState {
    keyed: bool,
    leaf_count: usize,
    use_memo: bool,
    kind: InputSlotKind,
    val: &'static str,
    edit: crate::TextEdit,
    ver: u32,
}

impl InputSlotState {
    fn new(keyed: bool, leaf_count: usize, use_memo: bool, kind: InputSlotKind, val: &'static str) -> Self {
        Self {
            keyed,
            leaf_count,
            use_memo,
            kind,
            val,
            edit: crate::TextEdit::new(val),
            ver: 0,
        }
    }

    fn set(&mut self, kind: InputSlotKind, val: &'static str) {
        self.kind = kind;
        self.val = val;
        self.edit.text.clear();
        self.edit.text.push_str(val);
        self.ver = self.ver.wrapping_add(1);
    }
}

fn input_slot_view(s: &InputSlotState, _: &mut Cx<InputSlotState>) -> El {
    let font = TextStyle::new(13.0, 400.0);
    let root = col().key("root").size(400.0, 200.0);
    if s.use_memo {
        let (keyed, leaf_count, kind, val) = (s.keyed, s.leaf_count, s.kind, s.val);
        root.child(crate::memo(
            "plain-input-memo",
            (s.ver, kind as u8, val),
            move || {
                let edit = crate::TextEdit::new(val);
                col().child(build_input_slot_list(keyed, leaf_count, kind, val, &edit, font))
            },
        ))
    } else {
        root.child(build_input_slot_list(s.keyed, s.leaf_count, s.kind, s.val, &s.edit, font))
    }
}

fn drawn_text_snapshot(rt: &Runtime<InputSlotState>) -> Vec<(Option<String>, String, bool)> {
    rt.tree
        .walk_nodes()
        .filter_map(|(_, n)| {
            let spec = n.text_spec()?;
            Some((
                n.key.as_deref().map(str::to_owned),
                spec.display_str(n.input.as_deref()).to_owned(),
                n.input.is_some(),
            ))
        })
        .collect()
}

fn run_input_slot_cycle(
    keyed: bool,
    leaf_count: usize,
    use_memo: bool,
    steps: &[(InputSlotKind, &'static str)],
) {
    let env = Env::new(true, 1.0);
    let (init_kind, init_val) = steps[0];
    let mut rt = Runtime::new(
        InputSlotState::new(keyed, leaf_count, use_memo, init_kind, init_val),
        input_slot_view,
        (400.0, 200.0),
        env,
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    // Steady frame before transitions so plain reuse populates `PlainContainerFrame` cursors.
    reset_plain_slot_reuse_hits();
    rt.update(|_, tx| tx.instant());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    if !use_memo {
        assert!(plain_slot_reuse_hits() >= 1);
    }

    for &(kind, val) in &steps[1..] {
        reset_plain_slot_reuse_hits();
        rt.update(|s, tx| {
            s.set(kind, val);
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.paint_keep_mismatches(),
            0,
            "keyed={keyed} leaves={leaf_count} memo={use_memo} kind={kind:?} val={val:?}"
        );
        assert!(
            plain_slot_reuse_hits() >= 1,
            "steady sibling row should reuse: keyed={keyed} leaves={leaf_count} memo={use_memo} kind={kind:?}"
        );

        let mut fresh = Runtime::new(
            InputSlotState::new(keyed, leaf_count, false, kind, val),
            input_slot_view,
            (400.0, 200.0),
            env,
        );
        fresh.frame(0.0);
        assert_eq!(
            drawn_text_snapshot(&rt),
            drawn_text_snapshot(&fresh),
            "drawn text parity: keyed={keyed} leaves={leaf_count} memo={use_memo} kind={kind:?} val={val:?}"
        );
    }
}

#[test]
fn plain_slot_reuse_toggles_text_and_text_input_keyed_and_unkeyed() {
    let steps = [
        (InputSlotKind::Text, "Return the parcel"),
        (InputSlotKind::Input, "Return the parcel"),
        (InputSlotKind::Input, "Updated parcel"),
        (InputSlotKind::Text, "Updated parcel"),
        (InputSlotKind::Input, ""),
        (InputSlotKind::Text, ""),
        (InputSlotKind::Input, "nonempty"),
        (InputSlotKind::Text, ""),
    ];
    for keyed in [true, false] {
        for leaf_count in 1..=4 {
            run_input_slot_cycle(keyed, leaf_count, false, &steps);
        }
    }
}

#[test]
fn plain_slot_reuse_demoted_and_editable_text_input_transitions() {
    let steps = [
        (InputSlotKind::Text, "alpha"),
        (InputSlotKind::DemotedInput, "alpha"),
        (InputSlotKind::Input, "alpha"),
        (InputSlotKind::DemotedInput, ""),
        (InputSlotKind::Input, "beta"),
        (InputSlotKind::Text, "beta"),
        (InputSlotKind::DemotedInput, "gamma"),
    ];
    for keyed in [true, false] {
        run_input_slot_cycle(keyed, 1, false, &steps);
        run_input_slot_cycle(keyed, 3, false, &steps);
    }

    // Confirm `read_only(true).selectable(true)` actually demotes `InputSpec` off the node.
    let mut rt = Runtime::new(
        InputSlotState::new(true, 1, false, InputSlotKind::DemotedInput, "alpha"),
        input_slot_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let snap = drawn_text_snapshot(&rt);
    assert!(
        snap.iter().any(|(k, t, has_inp)| k.as_deref() == Some("name") && t == "alpha" && !has_inp),
        "expected demoted text_input without InputSpec, got {snap:?}"
    );
}

#[test]
fn plain_slot_reuse_borrowed_memo_and_owned_text_input_parity() {
    let steps = [
        (InputSlotKind::Text, ""),
        (InputSlotKind::Input, "hello"),
        (InputSlotKind::Input, "world"),
        (InputSlotKind::DemotedInput, "world"),
        (InputSlotKind::Input, ""),
        (InputSlotKind::Text, "done"),
        (InputSlotKind::Input, "done"),
    ];
    for keyed in [true, false] {
        for leaf_count in [1, 3] {
            run_input_slot_cycle(keyed, leaf_count, true, &steps);
        }
    }
}
