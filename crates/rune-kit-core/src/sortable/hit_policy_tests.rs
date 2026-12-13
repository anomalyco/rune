//! Pure-layout and headless runtime tests for [`SortableHitPolicy`] across eager and virtualized
//! mixed-height [`SortableList`]s.

use std::borrow::Cow;

use rune::{Cx, El, Env, Runtime, col, el, text};

use super::layout::{ResolvedDragTarget, resolve_drag_target_with_drop_onto};
use super::*;
use crate::Kit;

fn layout_item(id: &str, label: &str, y: f32, h: f32) -> SortableItemLayout {
    SortableItemLayout { id: id.into(), label: label.into(), rect: [0.0, y, 200.0, h] }
}

fn mixed_flat_layout() -> SortableLayout {
    // 0: short [0..24] (mid 12), 1: tall [28..328] (h=300, mid 178), 2: short [332..356] (mid 344).
    SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([0.0, 0.0, 200.0, 356.0]),
            collapsed: false,
            items: vec![
                layout_item("short_top", "Short Top", 0.0, 24.0),
                layout_item("tall_mid", "Tall Section", 28.0, 300.0),
                layout_item("short_bot", "Short Bottom", 332.0, 24.0),
            ],
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn drag_and_drop<S: 'static>(rt: &mut Runtime<S>, start_x: f32, start_y: f32, end_y: f32) {
    rt.pointer_move(start_x, start_y);
    rt.pointer_down(start_x, start_y);
    rt.pointer_move(start_x, end_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(start_x, end_y);
    rt.frame(1.0 / 60.0);
}

#[derive(Clone, Debug)]
struct MixedRow {
    id: String,
    label: String,
    height: f32,
    allow_drop_onto: bool,
}

impl MixedRow {
    fn new(id: &str, height: f32) -> Self {
        Self { id: id.into(), label: id.into(), height, allow_drop_onto: false }
    }

    fn drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = allow;
        self
    }
}

struct EagerMixedApp {
    rows: Vec<MixedRow>,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    drops_onto: Vec<SortableDropOnto>,
}

impl EagerMixedApp {
    fn new(rows: Vec<MixedRow>, policy: SortableHitPolicy) -> Self {
        Self {
            rows,
            sortable: SortableState::new()
                .auto_scroll(AutoScrollConfig { edge_zone: 0.0, ..AutoScrollConfig::default() })
                .hit_policy(policy),
            moves: Vec::new(),
            drops_onto: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.id.as_str()).collect()
    }
}

fn eager_mixed_view(s: &EagerMixedApp, _: &mut Cx<EagerMixedApp>) -> El {
    let k = Kit::neutral(true);
    let list = SortableList::new("mixed_eager")
        .gap(4.0)
        .items(s.rows.iter().map(|r| {
            SortableItem::new(&r.id, &r.label, el().w_full().h(r.height).child(text(&r.label)))
                .allow_drop_onto(r.allow_drop_onto)
        }))
        .state(&s.sortable, |s: &mut EagerMixedApp| &mut s.sortable)
        .on_move_tx(|s: &mut EagerMixedApp, mv, tx| {
            s.moves.push(mv.clone());
            let row = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, row);
            tx.instant();
        })
        .on_drop_onto(|s: &mut EagerMixedApp, onto| {
            s.drops_onto.push(onto);
        });
    col().size(240.0, 420.0).child(list.build(&k))
}

struct VirtualMixedApp {
    rows: Vec<MixedRow>,
    version: u64,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    drops_onto: Vec<SortableDropOnto>,
}

impl VirtualMixedApp {
    fn new(rows: Vec<MixedRow>, policy: SortableHitPolicy) -> Self {
        Self {
            rows,
            version: 0,
            sortable: SortableState::new()
                .auto_scroll(AutoScrollConfig { edge_zone: 0.0, ..AutoScrollConfig::default() })
                .hit_policy(policy),
            moves: Vec::new(),
            drops_onto: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.id.as_str()).collect()
    }
}

fn virtual_mixed_view(s: &VirtualMixedApp, _: &mut Cx<VirtualMixedApp>) -> El {
    let k = Kit::neutral(true);
    let list = SortableList::new("mixed_virtual")
        .gap(4.0)
        .virtual_rows(
            s.rows.len(),
            32.0,
            |s: &VirtualMixedApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
            |s: &VirtualMixedApp, i| {
                let r = &s.rows[i];
                SortableItem::new(&r.id, &r.label, el().w_full().h(r.height).child(text(&r.label)))
                    .allow_drop_onto(r.allow_drop_onto)
            },
        )
        .virtual_row_heights(|s: &VirtualMixedApp, i| s.rows[i].height)
        .virtual_rows_version(s.version)
        .state(&s.sortable, |s: &mut VirtualMixedApp| &mut s.sortable)
        .on_move_tx(|s: &mut VirtualMixedApp, mv, tx| {
            s.moves.push(mv.clone());
            let row = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, row);
            s.version = s.version.wrapping_add(1);
            tx.instant();
        })
        .on_drop_onto(|s: &mut VirtualMixedApp, onto| {
            s.drops_onto.push(onto);
        });
    col().w_full().h_full().child(col().w_full().grow(1.0).min_h(0.0).child(list.build(&k)))
}

#[test]
fn state_hit_policy_default_builder_setter_clone_and_sanitization() {
    assert_eq!(SortableHitPolicy::default(), SortableHitPolicy::Midpoint);

    let mut state = SortableState::new();
    assert_eq!(state.current_hit_policy(), SortableHitPolicy::Midpoint);

    state = state.hit_policy(SortableHitPolicy::EdgeBand(12.0));
    assert_eq!(state.current_hit_policy(), SortableHitPolicy::EdgeBand(12.0));

    let cloned = state.clone();
    assert_eq!(cloned.current_hit_policy(), SortableHitPolicy::EdgeBand(12.0));

    let mut target = SortableState::new();
    target.clone_from(&state);
    assert_eq!(target.current_hit_policy(), SortableHitPolicy::EdgeBand(12.0));

    for invalid in [-5.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let built = SortableState::new().hit_policy(SortableHitPolicy::EdgeBand(invalid));
        assert_eq!(built.current_hit_policy(), SortableHitPolicy::EdgeBand(0.0));
        state.set_hit_policy(SortableHitPolicy::EdgeBand(invalid));
        assert_eq!(state.current_hit_policy(), SortableHitPolicy::EdgeBand(0.0));
    }

    state.set_hit_policy(SortableHitPolicy::Midpoint);
    assert_eq!(state.current_hit_policy(), SortableHitPolicy::Midpoint);
}

#[test]
fn pure_layout_short_across_tall_and_tall_across_short() {
    let layout = mixed_flat_layout();

    // Short item 0 dragged DOWN across tall item 1 ([28..328], h=300, mid=178).
    let mp_early = resolve_pointer_target_with_policy(&layout, None, 0, 40.0, SortableHitPolicy::Midpoint)
        .expect("midpoint target");
    assert_eq!((mp_early.gap, mp_early.index), (1, 0));
    assert_eq!(resolve_pointer_target(&layout, None, 0, 40.0), Some(mp_early));

    let mp_cross = resolve_pointer_target_with_policy(&layout, None, 0, 178.0, SortableHitPolicy::Midpoint)
        .expect("midpoint cross");
    assert_eq!((mp_cross.gap, mp_cross.index), (2, 1));

    // EdgeBand(0.0): triggers immediately on tall item's top edge (28.0).
    let eb0_before = resolve_pointer_target_with_policy(&layout, None, 0, 27.9, SortableHitPolicy::EdgeBand(0.0))
        .expect("eb0 before");
    assert_eq!((eb0_before.gap, eb0_before.index), (1, 0));
    let eb0_edge = resolve_pointer_target_with_policy(&layout, None, 0, 28.0, SortableHitPolicy::EdgeBand(0.0))
        .expect("eb0 edge");
    assert_eq!((eb0_edge.gap, eb0_edge.index), (2, 1));

    // EdgeBand(12.0): triggers at top + 12.0 = 40.0.
    let eb12_before = resolve_pointer_target_with_policy(&layout, None, 0, 39.9, SortableHitPolicy::EdgeBand(12.0))
        .expect("eb12 before");
    assert_eq!((eb12_before.gap, eb12_before.index), (1, 0));
    let eb12_at = resolve_pointer_target_with_policy(&layout, None, 0, 40.0, SortableHitPolicy::EdgeBand(12.0))
        .expect("eb12 at");
    assert_eq!((eb12_at.gap, eb12_at.index), (2, 1));

    // EdgeBand(999.0): clamps to h * 0.5 = 150.0 (threshold = 178.0).
    let eb999_before = resolve_pointer_target_with_policy(&layout, None, 0, 177.9, SortableHitPolicy::EdgeBand(999.0))
        .expect("eb999 before");
    assert_eq!((eb999_before.gap, eb999_before.index), (1, 0));
    let eb999_at = resolve_pointer_target_with_policy(&layout, None, 0, 178.0, SortableHitPolicy::EdgeBand(999.0))
        .expect("eb999 at");
    assert_eq!((eb999_at.gap, eb999_at.index), (2, 1));

    // Negative / NaN / Infinity sanitize to 0.0 even when passed directly without SortableState.
    for raw in [-10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let t = resolve_pointer_target_with_policy(&layout, None, 0, 28.0, SortableHitPolicy::EdgeBand(raw))
            .expect("sanitized");
        assert_eq!((t.gap, t.index), (2, 1), "raw={raw:?} must sanitize to 0.0");
    }

    // Short item 2 dragged UP across tall item 1 ([28..328], bottom=328, mid=178).
    let up_mp = resolve_pointer_target_with_policy(&layout, None, 2, 316.0, SortableHitPolicy::Midpoint)
        .expect("up midpoint");
    assert_eq!((up_mp.gap, up_mp.index), (2, 2));

    let up_eb0_before = resolve_pointer_target_with_policy(&layout, None, 2, 328.1, SortableHitPolicy::EdgeBand(0.0))
        .expect("up eb0 before");
    assert_eq!((up_eb0_before.gap, up_eb0_before.index), (2, 2));
    let up_eb0_at = resolve_pointer_target_with_policy(&layout, None, 2, 328.0, SortableHitPolicy::EdgeBand(0.0))
        .expect("up eb0 at");
    assert_eq!((up_eb0_at.gap, up_eb0_at.index), (1, 1));

    let up_eb12_before =
        resolve_pointer_target_with_policy(&layout, None, 2, 316.1, SortableHitPolicy::EdgeBand(12.0))
            .expect("up eb12 before");
    assert_eq!((up_eb12_before.gap, up_eb12_before.index), (2, 2));
    let up_eb12_at = resolve_pointer_target_with_policy(&layout, None, 2, 316.0, SortableHitPolicy::EdgeBand(12.0))
        .expect("up eb12 at");
    assert_eq!((up_eb12_at.gap, up_eb12_at.index), (1, 1));

    let up_eb999_before =
        resolve_pointer_target_with_policy(&layout, None, 2, 178.1, SortableHitPolicy::EdgeBand(999.0))
            .expect("up eb999 before");
    assert_eq!((up_eb999_before.gap, up_eb999_before.index), (2, 2));
    let up_eb999_at = resolve_pointer_target_with_policy(&layout, None, 2, 178.0, SortableHitPolicy::EdgeBand(999.0))
        .expect("up eb999 at");
    assert_eq!((up_eb999_at.gap, up_eb999_at.index), (1, 1));

    // Tall item 1 dragged UP across short item 0 ([0..24], h=24, bottom=24, mid=12).
    let tall_up_eb0 = resolve_pointer_target_with_policy(&layout, None, 1, 24.0, SortableHitPolicy::EdgeBand(0.0))
        .expect("tall up eb0");
    assert_eq!((tall_up_eb0.gap, tall_up_eb0.index), (0, 0));

    let tall_up_eb4_before =
        resolve_pointer_target_with_policy(&layout, None, 1, 20.1, SortableHitPolicy::EdgeBand(4.0))
            .expect("tall up eb4 before");
    assert_eq!((tall_up_eb4_before.gap, tall_up_eb4_before.index), (1, 1));
    let tall_up_eb4_at = resolve_pointer_target_with_policy(&layout, None, 1, 20.0, SortableHitPolicy::EdgeBand(4.0))
        .expect("tall up eb4 at");
    assert_eq!((tall_up_eb4_at.gap, tall_up_eb4_at.index), (0, 0));

    // Clamping on short item (h=24 -> half=12): EdgeBand(12.0) and EdgeBand(999.0) both cap at 12.0.
    for band in [12.0, 999.0] {
        let before = resolve_pointer_target_with_policy(&layout, None, 1, 12.1, SortableHitPolicy::EdgeBand(band))
            .expect("clamped before");
        assert_eq!((before.gap, before.index), (1, 1));
        let at = resolve_pointer_target_with_policy(&layout, None, 1, 12.0, SortableHitPolicy::EdgeBand(band))
            .expect("clamped at");
        assert_eq!((at.gap, at.index), (0, 0));
    }

    // Tall item 1 dragged DOWN across short item 2 ([332..356], h=24, top=332, mid=344).
    let tall_dn_eb0 = resolve_pointer_target_with_policy(&layout, None, 1, 332.0, SortableHitPolicy::EdgeBand(0.0))
        .expect("tall down eb0");
    assert_eq!((tall_dn_eb0.gap, tall_dn_eb0.index), (3, 2));

    let tall_dn_eb4_before =
        resolve_pointer_target_with_policy(&layout, None, 1, 335.9, SortableHitPolicy::EdgeBand(4.0))
            .expect("tall down eb4 before");
    assert_eq!((tall_dn_eb4_before.gap, tall_dn_eb4_before.index), (2, 1));
    let tall_dn_eb4_at = resolve_pointer_target_with_policy(&layout, None, 1, 336.0, SortableHitPolicy::EdgeBand(4.0))
        .expect("tall down eb4 at");
    assert_eq!((tall_dn_eb4_at.gap, tall_dn_eb4_at.index), (3, 2));
}

#[test]
fn pure_layout_cross_group_edge_band_symmetry() {
    let layout = SortableLayout {
        groups: vec![
            SortableGroupLayout {
                id: Some("top".into()),
                label: "Top".into(),
                header_rect: None,
                body_rect: Some([0.0, 0.0, 200.0, 228.0]),
                collapsed: false,
                items: vec![
                    layout_item("a0", "A0", 0.0, 24.0),
                    layout_item("a1", "A1", 28.0, 200.0), // [28..228]
                ],
            },
            SortableGroupLayout {
                id: Some("bot".into()),
                label: "Bottom".into(),
                header_rect: None,
                body_rect: Some([0.0, 240.0, 200.0, 228.0]),
                collapsed: false,
                items: vec![
                    layout_item("b0", "B0", 240.0, 200.0), // [240..440]
                    layout_item("b1", "B1", 444.0, 24.0),
                ],
            },
        ],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    };

    // Drag from top group downward into bottom group: b0 approached from above (240 + 12 = 252).
    let before_b0 = resolve_pointer_target_with_policy(&layout, Some("top"), 0, 251.9, SortableHitPolicy::EdgeBand(12.0))
        .expect("before b0");
    assert_eq!((before_b0.group.as_deref(), before_b0.gap, before_b0.index), (Some("bot"), 0, 0));
    let after_b0 = resolve_pointer_target_with_policy(&layout, Some("top"), 0, 252.0, SortableHitPolicy::EdgeBand(12.0))
        .expect("after b0");
    assert_eq!((after_b0.group.as_deref(), after_b0.gap, after_b0.index), (Some("bot"), 1, 1));

    // Drag from bottom group upward into top group: a1 approached from below (228 - 12 = 216).
    let after_a1 = resolve_pointer_target_with_policy(&layout, Some("bot"), 1, 216.1, SortableHitPolicy::EdgeBand(12.0))
        .expect("after a1");
    assert_eq!((after_a1.group.as_deref(), after_a1.gap, after_a1.index), (Some("top"), 2, 2));
    let before_a1 = resolve_pointer_target_with_policy(&layout, Some("bot"), 1, 216.0, SortableHitPolicy::EdgeBand(12.0))
        .expect("before a1");
    assert_eq!((before_a1.group.as_deref(), before_a1.gap, before_a1.index), (Some("top"), 1, 1));
}

#[test]
fn eager_headless_runtime_mixed_height_policies() {
    let base_rows = || vec![MixedRow::new("short_top", 24.0), MixedRow::new("tall_mid", 200.0), MixedRow::new("short_bot", 24.0)];

    // Short dragged DOWN across tall (h=200): test Midpoint, EdgeBand(0.0), EdgeBand(12.0), EdgeBand(999.0), negative/NaN.
    for (policy, drop_offset_from_tall_top, should_reorder) in [
        (SortableHitPolicy::Midpoint, 20.0, false),
        (SortableHitPolicy::Midpoint, 105.0, true),
        (SortableHitPolicy::EdgeBand(0.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(12.0), 6.0, false),
        (SortableHitPolicy::EdgeBand(12.0), 14.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 60.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 105.0, true),
        (SortableHitPolicy::EdgeBand(-8.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(f32::NAN), 1.0, true),
    ] {
        let mut rt = Runtime::new(EagerMixedApp::new(base_rows(), policy), eager_mixed_view, (240.0, 420.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let r0 = rect_of(&rt, &item_key("mixed_eager", "short_top"));
        let r1 = rect_of(&rt, &item_key("mixed_eager", "tall_mid"));
        drag_and_drop(&mut rt, 40.0, r0[1] + r0[3] * 0.5, r1[1] + drop_offset_from_tall_top);
        let expected = if should_reorder { ["tall_mid", "short_top", "short_bot"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            rt.state.ids(),
            expected,
            "eager short->tall down failed for policy={policy:?} offset={drop_offset_from_tall_top}"
        );
    }

    // Short dragged UP across tall (h=200).
    for (policy, offset_above_tall_bottom, should_reorder) in [
        (SortableHitPolicy::Midpoint, 20.0, false),
        (SortableHitPolicy::Midpoint, 105.0, true),
        (SortableHitPolicy::EdgeBand(0.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(12.0), 6.0, false),
        (SortableHitPolicy::EdgeBand(12.0), 14.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 60.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 105.0, true),
    ] {
        let mut rt = Runtime::new(EagerMixedApp::new(base_rows(), policy), eager_mixed_view, (240.0, 420.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let r1 = rect_of(&rt, &item_key("mixed_eager", "tall_mid"));
        let r2 = rect_of(&rt, &item_key("mixed_eager", "short_bot"));
        drag_and_drop(&mut rt, 40.0, r2[1] + r2[3] * 0.5, (r1[1] + r1[3]) - offset_above_tall_bottom);
        let expected = if should_reorder { ["short_top", "short_bot", "tall_mid"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            rt.state.ids(),
            expected,
            "eager short->tall up failed for policy={policy:?} offset={offset_above_tall_bottom}"
        );
    }

    // Tall item dragged UP across short item 0 (h=24) and DOWN across short item 2 (h=24).
    for (policy, up_offset, should_reorder) in [
        (SortableHitPolicy::EdgeBand(4.0), 2.0, false),
        (SortableHitPolicy::EdgeBand(4.0), 5.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 5.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 15.0, true),
    ] {
        let mut rt = Runtime::new(EagerMixedApp::new(base_rows(), policy), eager_mixed_view, (240.0, 420.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let r0 = rect_of(&rt, &item_key("mixed_eager", "short_top"));
        let r1 = rect_of(&rt, &item_key("mixed_eager", "tall_mid"));
        drag_and_drop(&mut rt, 40.0, r1[1] + 24.0, (r0[1] + r0[3]) - up_offset);
        let expected = if should_reorder { ["tall_mid", "short_top", "short_bot"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            rt.state.ids(),
            expected,
            "eager tall->short up failed for policy={policy:?} offset={up_offset}"
        );
    }

    for (policy, down_offset, should_reorder) in [
        (SortableHitPolicy::EdgeBand(4.0), 2.0, false),
        (SortableHitPolicy::EdgeBand(4.0), 5.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 5.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 15.0, true),
    ] {
        let mut rt = Runtime::new(EagerMixedApp::new(base_rows(), policy), eager_mixed_view, (240.0, 420.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let r1 = rect_of(&rt, &item_key("mixed_eager", "tall_mid"));
        let r2 = rect_of(&rt, &item_key("mixed_eager", "short_bot"));
        drag_and_drop(&mut rt, 40.0, r1[1] + r1[3] - 24.0, r2[1] + down_offset);
        let expected = if should_reorder { ["short_top", "short_bot", "tall_mid"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            rt.state.ids(),
            expected,
            "eager tall->short down failed for policy={policy:?} offset={down_offset}"
        );
    }
}

#[test]
fn virtual_headless_runtime_mixed_height_policies() {
    let base_rows = || {
        let mut rows = vec![
            MixedRow::new("short_top", 24.0),
            MixedRow::new("tall_mid", 200.0),
            MixedRow::new("short_bot", 24.0),
        ];
        for i in 3..25 {
            rows.push(MixedRow::new(&format!("tail_{i}"), 24.0));
        }
        rows
    };

    // Short dragged DOWN across tall (h=200) in virtual_rows.
    for (policy, drop_offset, should_reorder) in [
        (SortableHitPolicy::Midpoint, 20.0, false),
        (SortableHitPolicy::Midpoint, 105.0, true),
        (SortableHitPolicy::EdgeBand(0.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(12.0), 6.0, false),
        (SortableHitPolicy::EdgeBand(12.0), 14.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 60.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 105.0, true),
        (SortableHitPolicy::EdgeBand(-6.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(f32::NAN), 1.0, true),
    ] {
        let mut rt = Runtime::new(
            VirtualMixedApp::new(base_rows(), policy),
            virtual_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);
        let r0 = rect_of(&rt, &item_key("mixed_virtual", "short_top"));
        let r1 = rect_of(&rt, &item_key("mixed_virtual", "tall_mid"));
        drag_and_drop(&mut rt, 40.0, r0[1] + r0[3] * 0.5, r1[1] + drop_offset);
        let expected = if should_reorder { ["tall_mid", "short_top", "short_bot"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            &rt.state.ids()[..3],
            &expected[..],
            "virtual short->tall down failed for policy={policy:?} offset={drop_offset}"
        );
    }

    // Short dragged UP across tall (h=200) in virtual_rows.
    for (policy, offset_above_bottom, should_reorder) in [
        (SortableHitPolicy::Midpoint, 20.0, false),
        (SortableHitPolicy::EdgeBand(0.0), 1.0, true),
        (SortableHitPolicy::EdgeBand(12.0), 6.0, false),
        (SortableHitPolicy::EdgeBand(12.0), 14.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 60.0, false),
    ] {
        let mut rt = Runtime::new(
            VirtualMixedApp::new(base_rows(), policy),
            virtual_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);
        let r1 = rect_of(&rt, &item_key("mixed_virtual", "tall_mid"));
        let r2 = rect_of(&rt, &item_key("mixed_virtual", "short_bot"));
        drag_and_drop(&mut rt, 40.0, r2[1] + r2[3] * 0.5, (r1[1] + r1[3]) - offset_above_bottom);
        let expected = if should_reorder { ["short_top", "short_bot", "tall_mid"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            &rt.state.ids()[..3],
            &expected[..],
            "virtual short->tall up failed for policy={policy:?} offset={offset_above_bottom}"
        );
    }

    // Tall dragged UP across short item 0 (h=24) and DOWN across short item 2 (h=24) in virtual_rows.
    for (policy, up_offset, should_reorder) in [
        (SortableHitPolicy::EdgeBand(4.0), 2.0, false),
        (SortableHitPolicy::EdgeBand(4.0), 5.0, true),
        (SortableHitPolicy::EdgeBand(999.0), 5.0, false),
        (SortableHitPolicy::EdgeBand(999.0), 15.0, true),
    ] {
        let mut rt = Runtime::new(
            VirtualMixedApp::new(base_rows(), policy),
            virtual_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);
        let r0 = rect_of(&rt, &item_key("mixed_virtual", "short_top"));
        let r1 = rect_of(&rt, &item_key("mixed_virtual", "tall_mid"));
        drag_and_drop(&mut rt, 40.0, r1[1] + 24.0, (r0[1] + r0[3]) - up_offset);
        let expected = if should_reorder { ["tall_mid", "short_top", "short_bot"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            &rt.state.ids()[..3],
            &expected[..],
            "virtual tall->short up failed for policy={policy:?} offset={up_offset}"
        );
    }

    for (policy, down_offset, should_reorder) in [
        (SortableHitPolicy::EdgeBand(4.0), 2.0, false),
        (SortableHitPolicy::EdgeBand(4.0), 5.0, true),
    ] {
        let mut rt = Runtime::new(
            VirtualMixedApp::new(base_rows(), policy),
            virtual_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);
        let r1 = rect_of(&rt, &item_key("mixed_virtual", "tall_mid"));
        let r2 = rect_of(&rt, &item_key("mixed_virtual", "short_bot"));
        drag_and_drop(&mut rt, 40.0, r1[1] + r1[3] - 24.0, r2[1] + down_offset);
        let expected = if should_reorder { ["short_top", "short_bot", "tall_mid"] } else { ["short_top", "tall_mid", "short_bot"] };
        assert_eq!(
            &rt.state.ids()[..3],
            &expected[..],
            "virtual tall->short down failed for policy={policy:?} offset={down_offset}"
        );
    }
}

#[test]
fn allow_drop_onto_bands_preserved_under_edge_band_eager_and_virtual() {
    // Pure layout check: tall drop-onto item [28..128] (h=100) has:
    // top 25% [28..53) -> before (gap=1), middle 50% [53..103) -> OntoItem, bottom 25% [103..128] -> after (gap=2).
    // A sibling tall non-drop-onto item [132..332] (h=200) still follows EdgeBand.
    let layout = SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([0.0, 0.0, 200.0, 360.0]),
            collapsed: false,
            items: vec![
                layout_item("a", "A", 0.0, 24.0),
                layout_item("folder", "Folder", 28.0, 100.0),
                layout_item("tall_plain", "Tall Plain", 132.0, 200.0),
                layout_item("c", "C", 336.0, 24.0),
            ],
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    };
    let flags = vec![vec![false, true, false, false]];
    let dragged_a = vec!["a".to_owned()];
    let dragged_c = vec!["c".to_owned()];

    for policy in [SortableHitPolicy::Midpoint, SortableHitPolicy::EdgeBand(0.0), SortableHitPolicy::EdgeBand(12.0)] {
        // Approaching folder from ABOVE (dragging "a", index 0):
        for top_y in [28.0, 40.0, 52.9] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 0, "a", &dragged_a, &flags, top_y, policy),
                ResolvedDragTarget::Gap {
                    target: Some(SortableTarget { group: None, index: 0, gap: 1, on_header: false }),
                    noop: true,
                },
                "from-above top 25% must stay before folder under policy={policy:?} at y={top_y}"
            );
        }
        for mid_y in [53.0, 78.0, 102.9] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 0, "a", &dragged_a, &flags, mid_y, policy),
                ResolvedDragTarget::OntoItem { target_id: "folder".into(), target_group: None },
                "from-above middle 50% must stay OntoItem under policy={policy:?} at y={mid_y}"
            );
        }
        for bot_y in [103.0, 116.0, 128.0] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 0, "a", &dragged_a, &flags, bot_y, policy),
                ResolvedDragTarget::Gap {
                    target: Some(SortableTarget { group: None, index: 1, gap: 2, on_header: false }),
                    noop: false,
                },
                "from-above bottom 25% must resolve after folder under policy={policy:?} at y={bot_y}"
            );
        }

        // Approaching folder from BELOW (dragging "c", index 3):
        for bot_y in [128.0, 116.0, 103.0] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 3, "c", &dragged_c, &flags, bot_y, policy),
                ResolvedDragTarget::Gap {
                    target: Some(SortableTarget { group: None, index: 2, gap: 2, on_header: false }),
                    noop: false,
                },
                "from-below bottom 25% must stay after folder under policy={policy:?} at y={bot_y}"
            );
        }
        for mid_y in [102.9, 78.0, 53.0] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 3, "c", &dragged_c, &flags, mid_y, policy),
                ResolvedDragTarget::OntoItem { target_id: "folder".into(), target_group: None },
                "from-below middle 50% must stay OntoItem under policy={policy:?} at y={mid_y}"
            );
        }
        for top_y in [52.9, 40.0, 28.0] {
            assert_eq!(
                resolve_drag_target_with_drop_onto(&layout, None, 3, "c", &dragged_c, &flags, top_y, policy),
                ResolvedDragTarget::Gap {
                    target: Some(SortableTarget { group: None, index: 1, gap: 1, on_header: false }),
                    noop: false,
                },
                "from-below top 25% must resolve before folder under policy={policy:?} at y={top_y}"
            );
        }
    }

    // Sibling non-drop-onto tall item [132..332] still uses EdgeBand(12.0) (threshold 144.0 from above).
    assert_eq!(
        resolve_drag_target_with_drop_onto(
            &layout,
            None,
            0,
            "a",
            &dragged_a,
            &flags,
            144.0,
            SortableHitPolicy::EdgeBand(12.0),
        ),
        ResolvedDragTarget::Gap {
            target: Some(SortableTarget { group: None, index: 2, gap: 3, on_header: false }),
            noop: false,
        }
    );

    // Eager and virtual headless Runtime checks: verify BOTH outer quarters (top 25% & bottom 25%)
    // and middle 50% from BOTH directions under EdgeBand(0.0) and EdgeBand(12.0).
    let drop_onto_rows = || {
        vec![
            MixedRow::new("a", 24.0),
            MixedRow::new("folder", 100.0).drop_onto(true),
            MixedRow::new("c", 24.0),
        ]
    };

    for policy in [SortableHitPolicy::EdgeBand(0.0), SortableHitPolicy::EdgeBand(12.0)] {
        for (drag_from, target_offset, expected_ids, expected_onto) in [
            // Drag "a" DOWN across folder: top 25% (18pt -> before/noop), mid 50% (50pt -> onto), bot 25% (85pt -> after).
            ("a", 18.0, ["a", "folder", "c"], None),
            ("a", 50.0, ["a", "folder", "c"], Some("folder")),
            ("a", 85.0, ["folder", "a", "c"], None),
            // Drag "c" UP across folder: bot 25% (82pt -> after/noop), mid 50% (50pt -> onto), top 25% (15pt -> before).
            ("c", 82.0, ["a", "folder", "c"], None),
            ("c", 50.0, ["a", "folder", "c"], Some("folder")),
            ("c", 15.0, ["a", "c", "folder"], None),
        ] {
            // Eager list
            let mut rt_eager = Runtime::new(
                EagerMixedApp::new(drop_onto_rows(), policy),
                eager_mixed_view,
                (240.0, 420.0),
                Env::new(true, 1.0),
            );
            rt_eager.frame(0.0);
            rt_eager.frame(1.0 / 60.0);
            let rs = rect_of(&rt_eager, &item_key("mixed_eager", drag_from));
            let rf = rect_of(&rt_eager, &item_key("mixed_eager", "folder"));
            drag_and_drop(&mut rt_eager, 40.0, rs[1] + rs[3] * 0.5, rf[1] + target_offset);
            assert_eq!(
                rt_eager.state.ids(),
                expected_ids,
                "eager drop-onto band mismatch: policy={policy:?} from={drag_from} offset={target_offset}"
            );
            assert_eq!(
                rt_eager.state.drops_onto.first().map(|d| d.target_id.as_str()),
                expected_onto,
                "eager drop-onto event mismatch: policy={policy:?} from={drag_from} offset={target_offset}"
            );

            // Virtual list
            let mut rt_virt = Runtime::new(
                VirtualMixedApp::new(drop_onto_rows(), policy),
                virtual_mixed_view,
                (240.0, 420.0),
                Env::new(true, 1.0),
            );
            step_frames(&mut rt_virt, 2);
            let vrs = rect_of(&rt_virt, &item_key("mixed_virtual", drag_from));
            let vrf = rect_of(&rt_virt, &item_key("mixed_virtual", "folder"));
            drag_and_drop(&mut rt_virt, 40.0, vrs[1] + vrs[3] * 0.5, vrf[1] + target_offset);
            assert_eq!(
                rt_virt.state.ids(),
                expected_ids,
                "virtual drop-onto band mismatch: policy={policy:?} from={drag_from} offset={target_offset}"
            );
            assert_eq!(
                rt_virt.state.drops_onto.first().map(|d| d.target_id.as_str()),
                expected_onto,
                "virtual drop-onto event mismatch: policy={policy:?} from={drag_from} offset={target_offset}"
            );
        }
    }
}

#[test]
fn stationary_pointer_repeated_calls_have_zero_oscillation() {
    let layout = mixed_flat_layout();
    for policy in [SortableHitPolicy::EdgeBand(0.0), SortableHitPolicy::EdgeBand(12.0)] {
        for (from_index, pointer_y) in [(0, 28.0), (0, 40.0), (2, 328.0), (2, 316.0)] {
            let first = resolve_pointer_target_with_policy(&layout, None, from_index, pointer_y, policy);
            for _ in 0..10 {
                assert_eq!(
                    resolve_pointer_target_with_policy(&layout, None, from_index, pointer_y, policy),
                    first,
                    "pure layout resolution must not oscillate for policy={policy:?} from={from_index} y={pointer_y}"
                );
            }
        }
    }

    let base_rows = || {
        vec![
            MixedRow::new("short_top", 24.0),
            MixedRow::new("tall_mid", 200.0),
            MixedRow::new("short_bot", 24.0),
        ]
    };

    // Eager and virtual headless Runtime: holding a stationary pointer across repeated move/frame
    // ticks under EdgeBand(12.0) (with Lift shifts active) keeps the resolved target rock-steady.
    for (drag_from, offset_from_top, expected_gap, expected_index) in [
        ("short_top", 14.0, 2, 1),
        ("short_bot", 186.0, 1, 1),
    ] {
        // Eager runtime
        let mut rt_eager = Runtime::new(
            EagerMixedApp::new(base_rows(), SortableHitPolicy::EdgeBand(12.0)),
            eager_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        rt_eager.frame(0.0);
        rt_eager.frame(1.0 / 60.0);
        let rs = rect_of(&rt_eager, &item_key("mixed_eager", drag_from));
        let rtall = rect_of(&rt_eager, &item_key("mixed_eager", "tall_mid"));
        let sy = rs[1] + rs[3] * 0.5;
        let hold_y = rtall[1] + offset_from_top;
        rt_eager.pointer_move(40.0, sy);
        rt_eager.pointer_down(40.0, sy);
        for tick in 0..8 {
            rt_eager.pointer_move(40.0, hold_y);
            rt_eager.frame(1.0 / 60.0);
            let target = rt_eager.state.sortable.target().expect("active target");
            assert_eq!(
                (target.gap, target.index),
                (expected_gap, expected_index),
                "eager stationary drag flickered on tick {tick} for from={drag_from}"
            );
        }
        rt_eager.pointer_up(40.0, hold_y);

        // Virtual runtime
        let mut rt_virt = Runtime::new(
            VirtualMixedApp::new(base_rows(), SortableHitPolicy::EdgeBand(12.0)),
            virtual_mixed_view,
            (240.0, 420.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt_virt, 2);
        let vrs = rect_of(&rt_virt, &item_key("mixed_virtual", drag_from));
        let vrtall = rect_of(&rt_virt, &item_key("mixed_virtual", "tall_mid"));
        let vsy = vrs[1] + vrs[3] * 0.5;
        let vhold_y = vrtall[1] + offset_from_top;
        rt_virt.pointer_move(40.0, vsy);
        rt_virt.pointer_down(40.0, vsy);
        for tick in 0..8 {
            rt_virt.pointer_move(40.0, vhold_y);
            rt_virt.frame(1.0 / 60.0);
            let target = rt_virt.state.sortable.target().expect("active virtual target");
            assert_eq!(
                (target.gap, target.index),
                (expected_gap, expected_index),
                "virtual stationary drag flickered on tick {tick} for from={drag_from}"
            );
        }
        rt_virt.pointer_up(40.0, vhold_y);
    }
}
