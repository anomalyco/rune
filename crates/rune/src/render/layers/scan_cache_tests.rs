use super::*;
use crate::{Color, Cx, El, Env, Runtime, TextStyle, el, text};

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

fn solid_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn cached_begin(rect: [f32; 4], clip: [f32; 4], node_id: u64, sig: u64) -> Instance {
    let mut layer = Instance::begin_layer(rect, clip, LayerSpec::default());
    layer.params[3] = 1.0;
    layer.radii = pack_u64_f32(node_id);
    layer.uv = pack_u64_f32(sig);
    layer
}

#[test]
fn cached_layer_under_turned_ancestor_keeps_clipped_turned_child_planned() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();

    // Outer turned layer -> cached layer clipped to x=0..24 -> turned child at x=120..152.
    // The cached raster outlives its outer clip, so the turned child must still render into it.
    let instances = vec![
        Instance::begin_layer([0.0, 0.0, 200.0, 64.0], NO_CLIP, LayerSpec::default())
            .turned(0.05, [100.0, 32.0]),
        cached_begin([0.0, 0.0, 180.0, 64.0], [0.0, 0.0, 24.0, 64.0], 101, 1),
        solid_rect([4.0, 16.0, 16.0, 16.0], WHITE),
        Instance::begin_layer([120.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default())
            .turned(0.15, [136.0, 32.0]),
        solid_rect([120.0, 16.0, 32.0, 32.0], WHITE),
        Instance::end_layer(),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (200, 64));
    let fx = renderer.layers_fx();
    assert_eq!(fx.plan.len(), 3);
    assert_eq!(fx.plan[1].planned, Planned::Inline, "partially visible cache stays planned");
    assert_eq!(fx.plan[2].planned, Planned::Inline, "turned child outside outer clip must stay planned");
    assert!(matches!(fx.planner.dispositions[1], Disposition::Render { cache: Some((101, 1)), .. }));
    assert!(matches!(fx.planner.dispositions[2], Disposition::Render { .. }));

    // A clip on the turned ancestor itself (and a turned child nested inside an unturned group
    // inside the cache, or past the viewport) must likewise not cull the cached child.
    let nested = vec![
        Instance::begin_layer([0.0, 0.0, 200.0, 64.0], [0.0, 0.0, 24.0, 64.0], LayerSpec::default())
            .turned(0.05, [100.0, 32.0]),
        cached_begin([0.0, 0.0, 260.0, 64.0], NO_CLIP, 102, 1),
        Instance::begin_layer([0.0, 0.0, 260.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.8, ..LayerSpec::default() }),
        Instance::begin_layer([210.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default())
            .turned(0.1, [226.0, 32.0]),
        solid_rect([210.0, 16.0, 32.0, 32.0], WHITE),
        Instance::end_layer(),
        Instance::end_layer(),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &nested, (200, 64));
    let fx = renderer.layers_fx();
    assert_eq!(fx.plan.len(), 4);
    assert_eq!(fx.plan[2].planned, Planned::Inline);
    assert_eq!(fx.plan[3].planned, Planned::Inline);
    assert!(matches!(fx.planner.dispositions[3], Disposition::Render { .. }));

    // When the cached layer's outer clip is completely disjoint from its sealed bounds, the cache
    // itself stays hidden and both it and its turned child are skipped.
    let disjoint = vec![
        Instance::begin_layer([0.0, 0.0, 200.0, 64.0], NO_CLIP, LayerSpec::default())
            .turned(0.05, [100.0, 32.0]),
        cached_begin([100.0, 0.0, 80.0, 64.0], [0.0, 0.0, 24.0, 64.0], 103, 1),
        Instance::begin_layer([120.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default())
            .turned(0.15, [136.0, 32.0]),
        solid_rect([120.0, 16.0, 32.0, 32.0], WHITE),
        Instance::end_layer(),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &disjoint, (200, 64));
    let fx = renderer.layers_fx();
    assert_eq!(fx.plan[1].planned, Planned::Hidden);
    assert_eq!(fx.planner.dispositions[1], Disposition::Skip);
    assert_eq!(fx.planner.dispositions[2], Disposition::Skip);
}

#[test]
fn cached_layer_under_turned_ancestor_reveals_initially_clipped_turned_children() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 180;
    const H: u32 = 56;

    #[derive(Clone, Copy)]
    struct State {
        clip_w: f32,
        cached: bool,
        outer_clip: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let red = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
        let green = Color { r: 0.2, g: 0.9, b: 0.3, a: 1.0 };
        let blue = Color { r: 0.2, g: 0.6, b: 1.0, a: 1.0 };
        // Two-child rotated container and rotated text both open turned child layers.
        let badge = el()
            .absolute(72.0, 12.0)
            .size(32.0, 32.0)
            .rotate(0.18)
            .child(el().absolute(0.0, 0.0).size(32.0, 16.0).fill(green))
            .child(el().absolute(0.0, 16.0).size(32.0, 16.0).fill(blue));
        let label = el()
            .absolute(120.0, 14.0)
            .size(44.0, 28.0)
            .rotate(-0.12)
            .child(text("OK").font(TextStyle::new(20.0, 700.0)).color(Color::WHITE));
        let mut group = el()
            .key("cached-group")
            .absolute(0.0, 0.0)
            .size(W as f32, H as f32)
            .child(el().absolute(8.0, 16.0).size(20.0, 24.0).fill(red))
            .child(badge)
            .child(label);
        if s.cached {
            group = group.cache();
        }
        let body = if s.outer_clip {
            let turned = el()
                .absolute(0.0, 0.0)
                .size(W as f32, H as f32)
                .rotate(0.04)
                .instant_changes()
                .child(group);
            el()
                .absolute(0.0, 0.0)
                .size(s.clip_w, H as f32)
                .clip_rounded(0.0)
                .instant_changes()
                .child(turned)
        } else {
            let wipe = el()
                .absolute(0.0, 0.0)
                .size(s.clip_w, H as f32)
                .clip_rounded(0.0)
                .instant_changes()
                .child(group);
            el()
                .absolute(0.0, 0.0)
                .size(W as f32, H as f32)
                .rotate(0.04)
                .instant_changes()
                .child(wipe)
        };
        el().size(W as f32, H as f32).fill(Color::BLACK).child(body)
    }

    let run = |cached: bool, outer_clip: bool, widths: &[f32]| -> (Vec<u8>, bool) {
        let target = Offscreen::new(&gpu.device, W, H);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut rt = Runtime::new(
            State { clip_w: widths[0], cached, outer_clip },
            view,
            (W as f32, H as f32),
            Env::new(true, 1.0),
        );
        let mut saw_resident = false;
        for (idx, &w) in widths.iter().enumerate() {
            if idx > 0 {
                rt.update(|s, tx| {
                    s.clip_w = w;
                    tx.instant();
                });
            }
            rt.frame(if idx == 0 { 0.0 } else { 1.0 / 60.0 });
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            saw_resident |= !rt.text.atlas.resident_caches.is_empty();
        }
        (target.read(&gpu.device), saw_resident)
    };

    let count_diff = |a: &[u8], b: &[u8], tol: u8| -> usize {
        a.chunks_exact(4)
            .zip(b.chunks_exact(4))
            .filter(|(pa, pb)| pa.iter().zip(*pb).any(|(x, y)| x.abs_diff(*y) > tol))
            .count()
    };

    for outer_clip in [false, true] {
        // First draw reveals only the left red bar so the cache is populated while both rotated
        // children are hidden behind the clip; then open the clip completely.
        let (revealed, was_resident) = run(true, outer_clip, &[32.0, 32.0, W as f32, W as f32]);
        assert!(was_resident, "outer_clip={outer_clip}: expected .cache() layer to become resident");
        let (fresh_cached, _) = run(true, outer_clip, &[W as f32, W as f32]);
        let (uncached, _) = run(false, outer_clip, &[W as f32, W as f32]);

        // Sanity-check that the rotated badge and label are actually drawn in the open frame.
        let lit_right = fresh_cached
            .chunks_exact(4)
            .enumerate()
            .filter(|(i, px)| (*i as u32 % W) >= 64 && (px[0] > 100 || px[1] > 100 || px[2] > 100))
            .count();
        assert!(lit_right > 400, "outer_clip={outer_clip}: expected rotated children drawn (lit={lit_right})");

        let vs_fresh = count_diff(&revealed, &fresh_cached, 0);
        assert_eq!(
            vs_fresh, 0,
            "outer_clip={outer_clip}: revealed cached frame must match always-open cached frame",
        );
        let vs_uncached = count_diff(&revealed, &uncached, 2);
        assert_eq!(
            vs_uncached, 0,
            "outer_clip={outer_clip}: revealed cached frame must match uncached frame within 2 LSB",
        );
    }
}
