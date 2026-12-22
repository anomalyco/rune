//! Read admission, shadow detection, and root-solve parity when entering rows change a projection.

use super::*;
use crate::runtime::commit::remount::boundary_parity_tests::{DT, assert_bit_exact_parity};
use crate::{Cx, El, Env, GrowthSpec, ScrollSpec, col, el};

const VIEWPORT: (f32, f32) = (400.0, 300.0);

fn view(_: &(), cx: &mut Cx<()>) -> El {
    let width = cx.layout_with("rows", |rect| rect[2]).unwrap_or_default();
    let list = col()
        .key("rows")
        .self_start()
        .growth(GrowthSpec::default())
        .virtual_rows(
            300,
            28.0,
            |_: &(), i| format!("row-{i}").into(),
            |_: &(), i| el().size(80.0 + i as f32, 28.0),
        );
    col()
        .size(VIEWPORT.0, VIEWPORT.1)
        .child(el().key("indicator").size(width, 32.0))
        .child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
}

fn make() -> Runtime<()> {
    Runtime::new((), view, VIEWPORT, Env::new(true, 1.0))
}

#[test]
fn changed_width_falls_back_and_updates_the_subscriber() {
    let (mut candidate, mut reference) = (make(), make());
    reference.set_remount_layout_boundary(false);
    candidate.frame(0.0);
    reference.frame(0.0);
    while candidate.frame(DT) | reference.frame(DT) {}

    let width = |rt: &Runtime<()>, key: &str| {
        let tree = &rt.core().tree;
        rt.core().node_local(key_index::scan_first_tree(tree, key).unwrap()).w
    };
    let initial = width(&candidate, "rows");
    let before = candidate.stats.remount_cross_boundary_reasons.layout_read;
    for _ in 0..16 {
        for rt in [&mut candidate, &mut reference] {
            rt.wheel(190.0, 150.0, -110.0);
            rt.frame(DT);
        }
        assert_bit_exact_parity(&candidate, &reference, VIEWPORT, 1.0, "changing list width");
        assert_eq!(
            width(&candidate, "indicator").to_bits(),
            width(&candidate, "rows").to_bits()
        );
    }
    assert!(width(&candidate, "rows") > initial);
    if candidate.core().commit.layout.supports_subtree_layout() {
        assert!(candidate.stats.remount_cross_boundary_reasons.layout_read > before);
    }
}

#[test]
fn projected_read_requires_a_recorded_rect_and_the_same_resolved_list() {
    let mut rt = make();
    rt.frame(0.0);
    let vp = key_index::scan_first_tree(&rt.core().tree, "vp").unwrap();
    let list = key_index::scan_first_tree(&rt.core().tree, "rows").unwrap();
    let mut seen = layout_read::LayoutRects::default();
    let mut reads = Vec::new();
    layout_read::note_read(&mut reads, "rows", Some(layout_read::Same::new(|r| r[2])));
    seen.insert("rows".into(), None);
    let (base_rect, proof) = {
        let core = rt.core();
        let tree = &core.tree;
        assert_eq!(
            validate_layout_reads(tree, &reads, &seen, vp, &[list]).unwrap_err(),
            LAYOUT_READ
        );

        for key in [
            "vp".to_owned(),
            "row-0".to_owned(),
            layout_read::window_key("rows"),
            layout_read::anchor_key("rows"),
            layout_read::SELECTION.to_owned(),
            layout_read::TOUCH_SELECTION.to_owned(),
        ] {
            let mut guarded = Vec::new();
            layout_read::note_read(&mut guarded, &key, Some(layout_read::Same::new(|r| r[2])));
            seen.insert(key, Some([0.0; 4]));
            assert_eq!(
                validate_layout_reads(tree, &guarded, &seen, vp, &[list]).unwrap_err(),
                LAYOUT_READ
            );
        }

        let base_geom = core.geom();
        let base_rect = base_geom.local_tree(tree, list);
        // The view observes width alone. Its previously seen height need not match.
        seen.insert("rows".into(), Some([0.0, 0.0, base_rect.w, 1.0]));
        let proof = validate_layout_reads(tree, &reads, &seen, vp, &[list]).unwrap();
        assert_eq!(
            proof.check_list_projections(tree, base_geom, &[list], &reads, &seen),
            Ok(())
        );
        // A second projection shares the selector but still observes a changed height.
        let mut both_reads = reads.clone();
        layout_read::note_read(
            &mut both_reads,
            "rows",
            Some(layout_read::Same::new(|r| r[3])),
        );
        let both = validate_layout_reads(tree, &both_reads, &seen, vp, &[list]).unwrap();
        assert_eq!(
            both.check_list_projections(tree, base_geom, &[list], &both_reads, &seen),
            Err(LAYOUT_READ)
        );
        (base_rect, proof)
    };
    let width = base_rect.w;
    let mut wide_ov = crate::runtime::HashMap::default();
    let saved_ov = crate::runtime::types::save_and_override_local(
        &mut wide_ov,
        rt.core_mut().tree.node_mut(list),
        crate::runtime::MRect::new(base_rect.x, base_rect.y, width + 1.0, base_rect.h),
    );
    {
        let core = rt.core();
        let wide_geom = crate::runtime::types::NodeGeom::with_overrides(&core.commit.layout, &wide_ov);
        assert_eq!(
            proof.check_list_projections(&core.tree, wide_geom, &[list], &reads, &seen),
            Err(LAYOUT_READ)
        );
    }
    crate::runtime::types::restore_local_override(
        &mut wide_ov,
        rt.core_mut().tree.node_mut(list),
        saved_ov,
    );
    let list_key = rt.core().tree.node(list).key.clone();
    rt.core_mut().tree.node_mut(vp).key = list_key;
    let core = rt.core();
    assert_eq!(
        proof.check_list_projections(&core.tree, core.geom(), &[list], &reads, &seen),
        Err(SHADOW_CHECK)
    );
}
