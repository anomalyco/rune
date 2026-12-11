//! Unit and headless runtime tests for [`SortableList`] drop indicator placement at list edges
//! and interior gaps.

use std::borrow::Cow;

use rune::{Cx, El, Env, Runtime, col, el, text};

use super::items::{DROP_INDICATOR_HEIGHT, drop_indicator_pin_offset};
use super::*;
use crate::Kit;

struct IndicatorApp {
    items: Vec<(&'static str, &'static str)>,
    gap: f32,
    scrollable: bool,
    use_virtual: bool,
    sortable: SortableState,
}

impl IndicatorApp {
    fn new(gap: f32, scrollable: bool, use_virtual: bool) -> Self {
        Self {
            items: vec![("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")],
            gap,
            scrollable,
            use_virtual,
            sortable: SortableState::new(),
        }
    }
}

fn indicator_view(s: &IndicatorApp, _: &mut Cx<IndicatorApp>) -> El {
    let k = Kit::neutral(true);
    let list = SortableList::new("ind")
        .gap(s.gap)
        .scrollable(s.scrollable)
        .drag_presentation(SortableDragPresentation::Indicator)
        .state(&s.sortable, |s: &mut IndicatorApp| &mut s.sortable)
        .on_move(|s: &mut IndicatorApp, mv| {
            let item = s.items.remove(mv.from_index);
            s.items.insert(mv.to_index, item);
        });
    let list = if s.use_virtual {
        list.virtual_rows(
            s.items.len(),
            32.0,
            |s: &IndicatorApp, i| Cow::Borrowed(s.items[i].0),
            |s: &IndicatorApp, i| {
                let (id, label) = s.items[i];
                SortableItem::new(id, label, el().w_full().h(32.0).child(text(label)))
            },
        )
    } else {
        list.items(s.items.iter().map(|&(id, label)| {
            SortableItem::new(id, label, el().w_full().h(32.0).child(text(label)))
        }))
    };
    col()
        .w_full()
        .h_full()
        .pt(16.0)
        .child(col().w_full().grow(1.0).min_h(0.0).child(list.build(&k)))
}

fn start_runtime(gap: f32, scrollable: bool, use_virtual: bool) -> Runtime<IndicatorApp> {
    let app = IndicatorApp::new(gap, scrollable, use_virtual);
    let mut rt = Runtime::new(app, indicator_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn assert_close(actual: f32, expected: f32, msg: &str) {
    assert!((actual - expected).abs() < 1e-3, "{msg}: expected {expected}, got {actual}");
}

#[test]
fn pin_offset_clamps_small_gap_edges_and_preserves_interior_and_large_gaps() {
    // Leading and trailing edges clamp to 0.0 whenever half_gap < 1.0 (gap < 2.0).
    assert_eq!(drop_indicator_pin_offset(0.0, true), 0.0);
    assert_eq!(drop_indicator_pin_offset(1.0, true), 0.0);
    assert_eq!(drop_indicator_pin_offset(1.9, true), 0.0);

    // At half_gap >= 1.0 (gap >= 2.0), edges keep centered -1.0 - half_gap.
    assert_eq!(drop_indicator_pin_offset(2.0, true), -2.0);
    assert_eq!(drop_indicator_pin_offset(4.0, true), -3.0);
    assert_eq!(drop_indicator_pin_offset(8.0, true), -5.0);

    // Interior gaps always keep centered -1.0 - half_gap, even at gap == 0.0.
    assert_eq!(drop_indicator_pin_offset(0.0, false), -1.0);
    assert_eq!(drop_indicator_pin_offset(1.0, false), -1.5);
    assert_eq!(drop_indicator_pin_offset(8.0, false), -5.0);
}

#[test]
fn gap_zero_pins_edge_indicators_inside_slot_bounds_and_centers_interior_gap() {
    for use_virtual in [false, true] {
        // Drag last item ("c") to top edge (gap 0) and interior gap (gap 1).
        let mut rt = start_runtime(0.0, true, use_virtual);
        let vp = rect_of(&rt, &scroll_viewport_key("ind"));
        let r0 = rect_of(&rt, &item_key("ind", "a"));
        let r1 = rect_of(&rt, &item_key("ind", "b"));
        let r2 = rect_of(&rt, &item_key("ind", "c"));

        let sx = r2[0] + 20.0;
        let sy = r2[1] + r2[3] * 0.5;
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_move(sx, r0[1] + 4.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(0));
        let top_bar = rect_of(&rt, "ind-drop-bar");
        assert_close(top_bar[1], r0[1], "gap 0.0 top indicator must align with slot 0 top");
        assert_close(top_bar[3], DROP_INDICATOR_HEIGHT, "gap 0.0 top indicator height");
        assert!(
            top_bar[1] >= vp[1] && top_bar[1] + top_bar[3] <= r0[1] + r0[3],
            "gap 0.0 top indicator must stay inside slot 0 and viewport: bar={top_bar:?}, r0={r0:?}, vp={vp:?}"
        );

        rt.pointer_move(sx, r1[1] - 4.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(1));
        let mid_bar = rect_of(&rt, "ind-drop-bar");
        assert_close(mid_bar[1], r1[1] - 1.0, "gap 0.0 interior indicator stays centered on seam");
        assert_close(mid_bar[3], DROP_INDICATOR_HEIGHT, "gap 0.0 interior indicator height");

        // Drag first item ("a") to bottom edge (gap 3 == count).
        let mut rt = start_runtime(0.0, true, use_virtual);
        let vp = rect_of(&rt, &scroll_viewport_key("ind"));
        let r0 = rect_of(&rt, &item_key("ind", "a"));
        let r2 = rect_of(&rt, &item_key("ind", "c"));

        let sx = r0[0] + 20.0;
        let sy = r0[1] + r0[3] * 0.5;
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_move(sx, r2[1] + r2[3] - 4.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(3));
        let bottom_bar = rect_of(&rt, "ind-drop-bar");
        assert_close(
            bottom_bar[1] + bottom_bar[3],
            r2[1] + r2[3],
            "gap 0.0 bottom indicator must align with last slot bottom",
        );
        assert_close(
            bottom_bar[1],
            r2[1] + r2[3] - DROP_INDICATOR_HEIGHT,
            "gap 0.0 bottom indicator top sits 2pt inside last slot",
        );
        assert_close(bottom_bar[3], DROP_INDICATOR_HEIGHT, "gap 0.0 bottom indicator height");
        assert!(
            bottom_bar[1] >= r2[1]
                && bottom_bar[1] + bottom_bar[3] <= r2[1] + r2[3]
                && bottom_bar[1] + bottom_bar[3] <= vp[1] + vp[3],
            "gap 0.0 bottom indicator must stay inside last slot and viewport: bar={bottom_bar:?}, r2={r2:?}, vp={vp:?}"
        );
    }
}

#[test]
fn small_nonzero_gap_clamps_edges_while_centering_interior_gap() {
    // gap = 1.0 => half_gap = 0.5 < 1.0: edges clamp to 0.0, interior keeps -1.5.
    let mut rt = start_runtime(1.0, true, false);
    let r0 = rect_of(&rt, &item_key("ind", "a"));
    let r1 = rect_of(&rt, &item_key("ind", "b"));
    let r2 = rect_of(&rt, &item_key("ind", "c"));

    let sx = r2[0] + 20.0;
    let sy = r2[1] + r2[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, r0[1] + 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(0));
    let top_bar = rect_of(&rt, "ind-drop-bar");
    assert_close(top_bar[1], r0[1], "gap 1.0 top indicator clamps to slot 0 top");

    rt.pointer_move(sx, r1[1] - 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(1));
    let mid_bar = rect_of(&rt, "ind-drop-bar");
    assert_close(mid_bar[1], r1[1] - 1.5, "gap 1.0 interior indicator stays centered at -1.5");

    let mut rt = start_runtime(1.0, true, false);
    let r0 = rect_of(&rt, &item_key("ind", "a"));
    let r2 = rect_of(&rt, &item_key("ind", "c"));

    let sx = r0[0] + 20.0;
    let sy = r0[1] + r0[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, r2[1] + r2[3] - 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(3));
    let bottom_bar = rect_of(&rt, "ind-drop-bar");
    assert_close(
        bottom_bar[1] + bottom_bar[3],
        r2[1] + r2[3],
        "gap 1.0 bottom indicator clamps to last slot bottom",
    );
}

#[test]
fn large_gap_preserves_centered_placement_at_edges_and_interior_gaps() {
    // gap = 8.0 => half_gap = 4.0 >= 1.0: both edges and interior gaps keep -1.0 - half_gap = -5.0.
    let mut rt = start_runtime(8.0, false, false);
    let r0 = rect_of(&rt, &item_key("ind", "a"));
    let r1 = rect_of(&rt, &item_key("ind", "b"));
    let r2 = rect_of(&rt, &item_key("ind", "c"));

    let sx = r2[0] + 20.0;
    let sy = r2[1] + r2[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, r0[1] + 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(0));
    let top_bar = rect_of(&rt, "ind-drop-bar");
    assert_close(top_bar[1], r0[1] - 5.0, "gap 8.0 top indicator keeps -5.0 offset");
    assert_close(top_bar[3], DROP_INDICATOR_HEIGHT, "gap 8.0 top indicator height");

    rt.pointer_move(sx, r1[1] - 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(1));
    let mid_bar = rect_of(&rt, "ind-drop-bar");
    let gap_center = (r0[1] + r0[3] + r1[1]) * 0.5;
    assert_close(mid_bar[1], r1[1] - 5.0, "gap 8.0 interior indicator keeps -5.0 offset");
    assert_close(mid_bar[1] + mid_bar[3] * 0.5, gap_center, "gap 8.0 interior indicator is centered in gap");

    let mut rt = start_runtime(8.0, false, false);
    let r0 = rect_of(&rt, &item_key("ind", "a"));
    let r2 = rect_of(&rt, &item_key("ind", "c"));

    let sx = r0[0] + 20.0;
    let sy = r0[1] + r0[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, r2[1] + r2[3] - 4.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(3));
    let bottom_bar = rect_of(&rt, "ind-drop-bar");
    assert_close(bottom_bar[1], r2[1] + r2[3] + 3.0, "gap 8.0 bottom indicator keeps -5.0 bottom pin");
    assert_close(
        bottom_bar[1] + bottom_bar[3],
        r2[1] + r2[3] + 5.0,
        "gap 8.0 bottom indicator bottom edge",
    );
}
