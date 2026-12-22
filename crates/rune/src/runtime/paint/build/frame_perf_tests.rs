#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;

use crate::render::Instance;
use crate::{Color, Cx, El, Env, Runtime, TextStyle, col, effect, el, row};

#[test]
fn cross_runtime_scalar_measure_reuses_shared_cache_with_zero_shaping_allocs() {
    const LABELS: [&str; 32] = [
        "Layer 00", "Layer 01", "Layer 02", "Layer 03", "Layer 04", "Layer 05", "Layer 06", "Layer 07",
        "Layer 08", "Layer 09", "Layer 10", "Layer 11", "Layer 12", "Layer 13", "Layer 14", "Layer 15",
        "Layer 16", "Layer 17", "Layer 18", "Layer 19", "Layer 20", "Layer 21", "Layer 22", "Layer 23",
        "Layer 24", "Layer 25", "Layer 26", "Layer 27", "Layer 28", "Layer 29", "Layer 30", "Layer 31",
    ];

    struct State {
        style: TextStyle,
        measure_allocs: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut widths = [0.0f32; 32];
        let before = crate::tooling::test_alloc::allocs();
        for (slot, label) in widths.iter_mut().zip(LABELS) {
            *slot = crate::text::measure(label, &[], s.style, None).0;
        }
        s.measure_allocs.set(crate::tooling::test_alloc::allocs() - before);

        // 1,000+ node tree sized from the 32 measured label widths.
        let mut groups = Vec::with_capacity(32);
        for (g, &w) in widths.iter().enumerate() {
            let mut items = Vec::with_capacity(31);
            for k in 0..31 {
                items.push(
                    el().key(format!("n_{g}_{k}"))
                        .size(w.max(24.0), 8.0)
                        .fill(Color::srgb_u8(51, 77, 102)),
                );
            }
            groups.push(col().key(format!("g_{g}")).children(items));
        }
        col().key("root").w_full().h_full().children(groups)
    }

    let style = TextStyle::new(13.0, 500.0);
    // Warm lazy registration of bundled Inter-Medium (500.0) once on the shared default font store
    // so item 0 of `rt_warm` does not bump `shared.mutation_epoch()` mid-measure and discard its
    // `MeasureCache` admission (matching `#8309`).
    let mut probe = crate::text::TextSystem::default();
    probe.set_respect_user_font_smoothing(false);
    let _ = crate::text::lend(&mut probe, || crate::text::measure("warmup", &[], style, None));
    drop(probe);

    let mut rt_warm = Runtime::new(
        State { style, measure_allocs: Cell::new(usize::MAX) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_warm.frame(0.0);
    assert!(rt_warm.core().tree.live_len() >= 1000);

    let mut rt_second = Runtime::new(
        State { style, measure_allocs: Cell::new(usize::MAX) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_second.frame(0.0);
    assert_eq!(
        rt_second.stats.shaped, 0,
        "second Runtime on shared fonts must reuse MeasureCache without shaping",
    );
    assert_eq!(
        rt_second.state.measure_allocs.get(), 0,
        "32 warm rune::text::measure calls must perform 0 heap allocations",
    );
}

#[test]
fn unbounded_effect_layers_reuse_paint_keep_on_hover_and_drag() {
    #[derive(Clone, Copy)]
    struct State {
        hover_preview: bool,
        drag_pad: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut layers = Vec::with_capacity(33);
        for idx in 0..32usize {
            layers.push(
                effect((idx + 1) as u32)
                    .key(format!("fx_{idx}"))
                    .effect_backdrop(true)
                    .size(120.0, 14.0)
                    .fill(Color::srgba_u8(38, 64, 102, 128)),
            );
        }
        let preview_color = if s.hover_preview {
            Color::srgb_u8(242, 115, 51)
        } else {
            Color::srgb_u8(77, 77, 89)
        };
        layers.push(
            col()
                .key("drag_host")
                .padding(s.drag_pad)
                .child(el().key("preview").size(60.0, 18.0).fill(preview_color)),
        );
        col().key("canvas").w_full().h_full().gap(2.0).children(layers)
    }

    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            State { hover_preview: false, drag_pad: 0.0 },
            view,
            (400.0, 700.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        assert!(rt.core().paint.has_compositor_markers());

        // Step 1: hover preview changes while all 32 unbounded El::effect layers hold still.
        rt.update(|s, tx| {
            s.hover_preview = true;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let hits_hover = rt.core().cache_counts().paint_hits;
        assert!(
            hits_hover >= 31,
            "copies={copies_mode}: expected >= 31 kept effect layers on hover preview, got {hits_hover}",
        );
        assert!(rt.core().paint.has_compositor_markers(), "copies={copies_mode}: copied effects must restore has_compositor_markers");
        assert_eq!(rt.paint_keep_mismatches(), 0);

        let mut fresh_hover = Runtime::new(
            State { hover_preview: true, drag_pad: 0.0 },
            view,
            (400.0, 700.0),
            Env::new(true, 1.0),
        );
        fresh_hover.frame(0.0);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(rt.instances()),
            bytemuck::cast_slice::<Instance, u8>(fresh_hover.instances()),
            "copies={copies_mode}: hover frame instances must match fresh Runtime byte-for-byte",
        );

        // Step 2: consecutive drag update (copies a kept copy) keeps all 32 effect layers & flag.
        rt.update(|s, tx| {
            s.drag_pad = 12.0;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let hits_drag = rt.core().cache_counts().paint_hits;
        assert!(
            hits_drag >= 31,
            "copies={copies_mode}: expected >= 31 kept effect layers on drag, got {hits_drag}",
        );
        assert!(rt.core().paint.has_compositor_markers());
        assert_eq!(rt.paint_keep_mismatches(), 0);

        let mut fresh_drag = Runtime::new(
            State { hover_preview: true, drag_pad: 12.0 },
            view,
            (400.0, 700.0),
            Env::new(true, 1.0),
        );
        fresh_drag.frame(0.0);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(rt.instances()),
            bytemuck::cast_slice::<Instance, u8>(fresh_drag.instances()),
            "copies={copies_mode}: drag frame instances must match fresh Runtime byte-for-byte",
        );
    }
}

#[test]
fn multi_depth_thousand_node_resting_pose_and_inh_cold_fast_paths_match_fresh_paint() {
    #[derive(Clone, Copy)]
    struct State {
        tick: u32,
    }

    fn nested_frame(depth: usize, leaf: El) -> El {
        if depth == 0 {
            leaf
        } else {
            col()
                .key(format!("d_{depth}"))
                .padding(1.0)
                .child(nested_frame(depth - 1, leaf))
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Framed container with 600 leaf children (exercises `same_or_cleared_snap_parent` +
        // `cleared_snap_parent_cold`), plain unframed column with 350 leaf children (exercises
        // `keep_default_cold` + `InhMod::DEFAULT`), plus deep nested & cold-attributed subtrees.
        let mut framed_leaves = Vec::with_capacity(600);
        for i in 0..600usize {
            framed_leaves.push(
                el().key(format!("fl_{i}"))
                    .size(20.0, 4.0)
                    .fill(Color::srgb_u8(64, 89, 115)),
            );
        }
        let mut plain_leaves = Vec::with_capacity(350);
        for i in 0..350usize {
            plain_leaves.push(
                el().key(format!("pl_{i}"))
                    .size(20.0, 4.0)
                    .fill(Color::srgb_u8(115, 89, 64)),
            );
        }
        let deep = nested_frame(
            10,
            el().key("deep_leaf")
                .size(40.0, 12.0)
                .fill(if s.tick == 0 { Color::WHITE } else { Color::srgb_u8(230, 51, 51) }),
        );
        let styled_cold = col()
            .key("styled_cold")
            .size(120.0, 40.0)
            .clip_rounded(6.0)
            .opacity(0.85)
            .brightness(1.1)
            .child(
                row()
                    .key("cold_row")
                    .children((0..20).map(|k| {
                        el().key(format!("cl_{k}")).size(5.0, 10.0).fill(Color::srgb_u8(51, 178, 102))
                    })),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("framed_box")
                    .fill(Color::srgb_u8(26, 26, 31))
                    .padding(4.0)
                    .children(framed_leaves),
            )
            .child(col().key("plain_box").children(plain_leaves))
            .child(deep)
            .child(styled_cold)
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (640.0, 480.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert!(rt.core().tree.live_len() >= 980);
    assert!(
        rt.core().paint.cleared_snap_parent_cold.is_some(),
        "framed leaf children should populate cleared_snap_parent_cold",
    );
    assert!(
        rt.core().paint.inh_cold.len() < 32,
        "InhCold table should stay compact for 1,000 nodes, got {}",
        rt.core().paint.inh_cold.len(),
    );

    // Mutate only the deep leaf so PaintKeep copies ~980 nodes while repaints run around it.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Compare bit-for-bit against a brand-new fresh unkept Runtime in the same state.
    let mut fresh = Runtime::new(State { tick: 1 }, view, (640.0, 480.0), Env::new(true, 1.0));
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(0.0);

    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(rt.instances()),
        bytemuck::cast_slice::<Instance, u8>(fresh.instances()),
        "instances must match fresh unkept paint byte-for-byte",
    );

    let a_core = rt.core();
    let b_core = fresh.core();
    assert_eq!(a_core.tree.live_len(), b_core.tree.live_len());
    for (i, _) in a_core.tree.iter_slot_nodes() {
        assert_eq!(
            a_core.paint.drawn[i].map(f32::to_bits),
            b_core.paint.drawn[i].map(f32::to_bits),
            "drawn[{i}] mismatch",
        );
        let ha = &a_core.paint.inh_scratch[i];
        let hb = &b_core.paint.inh_scratch[i];
        assert_eq!(ha.opacity.to_bits(), hb.opacity.to_bits(), "inh[{i}].opacity mismatch");
        assert_eq!(ha.dx.to_bits(), hb.dx.to_bits(), "inh[{i}].dx mismatch");
        assert_eq!(ha.dy.to_bits(), hb.dy.to_bits(), "inh[{i}].dy mismatch");
        assert_eq!(ha.rigid.map(f32::to_bits), hb.rigid.map(f32::to_bits), "inh[{i}].rigid mismatch");
        assert_eq!(ha.scale_motion as u8, hb.scale_motion as u8, "inh[{i}].scale_motion mismatch");
        assert_eq!(ha.flags, hb.flags, "inh[{i}].flags mismatch");
        let ca = a_core.paint.inh_clips_of(ha);
        let cb = b_core.paint.inh_clips_of(hb);
        assert_eq!(
            (ca.0.map(f32::to_bits), ca.1.map(f32::to_bits)),
            (cb.0.map(f32::to_bits), cb.1.map(f32::to_bits)),
            "inh[{i}] clips mismatch",
        );
        assert!(
            a_core.paint.inh_cold_of(ha).eq_sans_clip_spill(b_core.paint.inh_cold_of(hb)),
            "inh[{i}] cold mismatch",
        );
        assert!(
            a_core.paint.inh_mod_of(ha).eq_bits(b_core.paint.inh_mod_of(hb)),
            "inh[{i}] mod mismatch",
        );
    }
}
