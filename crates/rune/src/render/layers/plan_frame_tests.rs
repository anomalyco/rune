//! What a frame costs the plan: a frame with no layers plans nothing at all, a frame reads no spare
//! target dev didn't, the plan's scratch stays warm without keeping a burst's size, and the scratch
//! a layer stops needing goes before a later layer makes a texture, so the frame's peak is dev's.
use super::tests::rect;
use super::*;

/// A group that needs a target of its own: half-opaque, and blurred when `sigma` is not zero.
fn group(bounds: [f32; 4], sigma: f32) -> Vec<Instance> {
    vec![Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity: 0.5, blur: sigma, ..Default::default() }),
        rect(bounds, [1.0; 4]), Instance::end_layer()]
}

/// 1,024 small groups, each with a target of its own.
fn burst() -> Vec<Instance> {
    (0..1024).flat_map(|index| group([(index % 32) as f32 * 8.0, (index / 32) as f32 * 8.0, 8.0, 8.0], 0.0)).collect()
}

/// Whether every one of the plan's scratch buffers holds no more than an ordinary frame keeps.
fn warm_sized(renderer: &Renderer) -> bool {
    renderer.layers_fx().planner.capacities().iter().all(|&capacity| capacity <= 64)
}

/// A frame with no layers draws nothing, so it must plan nothing: dev walked no target and no layer
/// there, and neither may the plan, however many layers closed on the frame before.
#[test]
fn a_layerless_frame_plans_nothing() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &burst(), (256, 256));
    assert_eq!(renderer.layer_stats().targets, 1024, "a frame's worth of layers, every one with a target");

    // They close: their targets stay parked for the next layer of their size, and the plan's own
    // buffers must not be left behind at a burst's size for every frame after them.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (256, 256));
    let stats = renderer.layer_stats();
    assert_eq!((stats.targets, stats.bytes, stats.extra_passes), (0, 0, 0), "nothing is drawn");
    assert!(renderer.layers_fx().planner.dispositions.is_empty());
    assert!(renderer.layers_fx().planner.moves.is_empty());
    assert!(warm_sized(&renderer), "a burst's planning buffers go with it");
}

/// One layer left of a burst keeps its own target, which still fits: dev never looked at the spare
/// pool again, and neither may the plan, frame after frame.
#[test]
fn one_layer_left_of_a_burst_reads_no_spare() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.layers.spare_policy = SparePolicy::STANDARD;
    let mut atlas = crate::text::TextSystem::default().atlas;
    let burst = burst();
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &burst, (256, 256));
    let visits = renderer.layers_fx().planner.parked.visits;
    let bpp = u64::from(renderer.layer_format().block_copy_size(None).unwrap());
    let spare_cap = ((spare_bytes_for_bpp(bpp) / (64 * 64 * bpp)) as usize).min(MAX_SPARE_TARGETS);
    assert_eq!(spare_cap, MAX_SPARE_TARGETS, "scaled spare cap preserves 512 64x64 targets");
    for frame in 0..4 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &burst[..3], (256, 256));
        assert_eq!(renderer.layers_fx().spare.len(), spare_cap, "the burst's other targets park up to spare_bytes_for_bpp");
        assert_eq!(renderer.layers_fx().planner.parked.visits, visits, "frame {frame} read a spare");
        assert!(warm_sized(&renderer), "a burst's planning buffers go once it ends");
    }
}

/// A menu that opens and closes again and again: once warm, neither the plan's scratch nor a
/// target is made again, as dev reused its vectors and the target it parked.
#[test]
fn a_warm_menu_opens_and_closes_without_allocating() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let menu = group([4.0, 4.0, 40.0, 24.0], 0.0);
    // The first opening makes the target; the second takes it back from the spares.
    for instances in [&menu[..], &[], &menu[..]] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (64, 64));
    }
    let (warm, allocations) = (renderer.layers_fx().planner.capacities(), renderer.layer_stats().allocations);
    for toggle in 0..4 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "closing {toggle}");
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &menu, (64, 64));
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "opening {toggle}");
        assert_eq!(renderer.layer_stats().allocations, allocations, "opening {toggle} made a target");
    }
}

/// A list's cached rows (`El::cache`, one node a row), 64×16 each, the first `count` of them.
fn rows(count: u64) -> Vec<Instance> {
    (0..count).flat_map(|row| {
        let bounds = [0.0, row as f32 * 16.0, 64.0, 16.0];
        let mut scope = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
        scope.params[3] = 1.0;
        scope.radii = pack_u64_f32(row);
        scope.uv = pack_u64_f32(1);
        [scope, rect(bounds, [1.0; 4]), Instance::end_layer()]
    }).collect()
}

/// A list of 160 cached rows, 13 and then 12 of them showing by turns: the pool keeps every row,
/// so the plan's copy of the pool's order stays at the pool's size, as dev reused its pool.
#[test]
fn a_list_showing_twelve_and_thirteen_cached_rows_by_turns_allocates_nothing() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let (all, twelve, thirteen) = (rows(160), rows(12), rows(13));
    for instances in [&all, &thirteen, &twelve, &thirteen, &twelve] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (64, 2560));
    }
    assert_eq!(renderer.layers_fx().retained.len(), 148, "every row the list doesn't show is kept");
    let (warm, allocations) = (renderer.layers_fx().planner.capacities(), renderer.layer_stats().allocations);
    for turn in 0..4 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &thirteen, (64, 2560));
        assert!(matches!(renderer.layers_fx().planner.dispositions[12], Disposition::Cached { .. }), "the thirteenth row is a hit");
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "thirteen rows, turn {turn}");
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &twelve, (64, 2560));
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "twelve rows, turn {turn}");
        assert_eq!(renderer.layer_stats().allocations, allocations, "turn {turn} made a target");
    }
}

/// After a burst parks 1,024 targets, a menu that opens takes one back and copies the spare pool's
/// order to do it: closing again must not give that copy back while the pool is still that large.
#[test]
fn a_menu_after_a_burst_opens_and_closes_without_allocating() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.layers.spare_policy = SparePolicy::STANDARD;
    let mut atlas = crate::text::TextSystem::default().atlas;
    let burst = burst();
    let menu = &burst[..3];
    for instances in [&burst[..], &[], menu, &[], menu] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (256, 256));
    }
    let (warm, allocations) = (renderer.layers_fx().planner.capacities(), renderer.layer_stats().allocations);
    let bpp = u64::from(renderer.layer_format().block_copy_size(None).unwrap());
    let spare_cap = ((spare_bytes_for_bpp(bpp) / (64 * 64 * bpp)) as usize).min(MAX_SPARE_TARGETS);
    assert_eq!(spare_cap, MAX_SPARE_TARGETS, "scaled spare cap preserves 512 64x64 targets");
    for toggle in 0..4 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (256, 256));
        assert_eq!(renderer.layers_fx().spare.len(), spare_cap, "the burst's targets park up to spare_bytes_for_bpp");
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "closing {toggle}");
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, menu, (256, 256));
        assert_eq!(renderer.layers_fx().planner.capacities(), warm, "opening {toggle}");
        assert_eq!(renderer.layer_stats().allocations, allocations, "opening {toggle} made a target");
    }
}

/// The frame a menu closes on forgets its plan; the empty frames after it have nothing to forget.
#[test]
fn an_empty_frame_after_an_empty_frame_does_nothing() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &group([4.0, 4.0, 40.0, 24.0], 0.0), (64, 64));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.layers_fx().planner.settles, 1, "the frame the menu closed on");
    for frame in 0..3 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
        assert_eq!(renderer.layers_fx().planner.settles, 1, "empty frame {frame} tidied the plan");
    }
}

/// Two viewport-sized half-opaque siblings each fill a 2,048 bucket: 16 MiB per SDR target. The
/// first blurs at sigma 2, whose scratch is one more target at the same size, and dev dropped that
/// scratch before the sibling's target existed: at most 32 MiB (`two_targets`) is live at once.
#[test]
fn a_frame_never_holds_more_layer_textures_than_dev() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let (one, two) = ([4.0, 4.0, 2000.0, 2000.0], [8.0, 8.0, 2000.0, 2000.0]);
    let bpp = u64::from(renderer.layer_format().block_copy_size(None).unwrap());
    let two_targets = 2 * 2048 * 2048 * bpp;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &group(one, 2.0), (2048, 2048));
    assert_eq!(renderer.layers_fx().peak_bytes(), two_targets, "the layer's texture and its blur scratch");

    // It stops blurring while a sibling appears: its scratch is released before the sibling's
    // texture is made, as dev released it in the same layer's own step.
    let mut instances = group(one, 0.0);
    instances.extend(group(two, 0.0));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (2048, 2048));
    assert_eq!(renderer.layers_fx().peak_bytes(), two_targets, "two textures, with the scratch already gone");
}

/// A growing isolated layer parks replaced targets within the format's bounded spare cap so
/// oscillating back across prior buckets reuses them with zero new allocations. Closing the
/// settled layer still parks its target so reopening it allocates nothing.
#[test]
fn a_growing_layer_parks_bounded_targets_and_reuses_on_oscillation() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.layers.spare_policy = SparePolicy::STANDARD;
    let mut atlas = crate::text::TextSystem::default().atlas;
    let width = 400.0;
    let bpp = u64::from(renderer.layer_format().block_copy_size(None).unwrap());
    let spare_cap = spare_bytes_for_bpp(bpp);
    for height in (60..=700).step_by(64) {
        let bucket_h = ((height + 1) as u32).div_ceil(64) * 64;
        let instances = group([0.0, 0.0, width, height as f32], 0.0);
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (512, 768));
        assert_eq!(renderer.layer_stats().targets, 1, "only the active target stays live at height {height}");
        let spare_bytes: u64 = renderer.layers_fx().spare.iter().map(Renderer::target_bytes).sum();
        assert!(spare_bytes <= spare_cap, "parked spares stay within spare_cap at height {height}");
        assert!(
            renderer.layers_fx().peak_bytes() <= 448 * u64::from(bucket_h) * bpp + spare_cap,
            "peak bytes stay bounded by active target plus spare_cap at height {height}",
        );
    }

    // Oscillating back between settled and small heights reuses parked spares with zero allocations.
    let small = group([0.0, 0.0, width, 60.0], 0.0);
    let settled = group([0.0, 0.0, width, 700.0], 0.0);
    let allocations = renderer.layer_stats().allocations;
    for _ in 0..4 {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &small, (512, 768));
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &settled, (512, 768));
        assert_eq!(renderer.layer_stats().allocations, allocations, "oscillation must reuse parked spares");
    }

    // Closing the layer still parks its settled target for the next opening.
    let spares_before_close = renderer.spare_layers();
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (512, 768));
    assert_eq!(renderer.spare_layers(), spares_before_close + 1, "closing the layer parks its final target");
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &settled, (512, 768));
    assert_eq!(renderer.layer_stats().allocations, allocations, "reopening reuses the parked target");
    assert_eq!(renderer.spare_layers(), spares_before_close);
}

/// When a smaller layer is inserted before a larger one in the same frame, the displaced target
/// hands off to the later layer instead of being dropped or parked.
#[test]
fn a_shifted_layer_hands_its_target_to_a_later_layer() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let large = group([0.0, 64.0, 400.0, 300.0], 0.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &large, (512, 512));
    let large_id = renderer.layers_fx().targets[0].as_ref().unwrap().identity;
    let allocations = renderer.layer_stats().allocations;
    let spare_visits = renderer.layers_fx().planner.parked.visits;

    let mut both = group([0.0, 0.0, 40.0, 40.0], 0.0);
    both.extend(&large);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &both, (512, 512));
    assert!(renderer.layers_fx().planner.moves.contains(&Move::Swap(0, 1)), "displaced target hands off directly: {:?}", renderer.layers_fx().planner.moves);
    assert!(!renderer.layers_fx().planner.moves.iter().any(|m| matches!(m, Move::Park(_) | Move::DropSlot(_))), "handoff neither parks nor drops: {:?}", renderer.layers_fx().planner.moves);
    assert_eq!(renderer.layers_fx().planner.parked.visits, spare_visits, "handoff does not route through the spare pool");
    assert_eq!(renderer.spare_layers(), 0, "handoff leaves no spare behind");
    assert_eq!(renderer.layer_stats().allocations, allocations + 1, "only the new small layer allocates");
    assert_eq!(renderer.layers_fx().targets[1].as_ref().unwrap().identity, large_id, "the shifted layer kept its target");
}

/// Draws `instances` into a fresh 64×32 target and returns the pixels at (4, 4) and (40, 20).
fn drawn(gpu: &Gpu, renderer: &mut Renderer, instances: &[Instance]) -> [[u8; 4]; 2] {
    let mut atlas = crate::text::TextSystem::default().atlas;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (64, 32));
    let target = crate::render::Offscreen::with_format(&gpu.device, 64, 32, OFFSCREEN_FORMAT);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let pixels = target.read(&gpu.device);
    let at = |x: usize, y: usize| { let i = (y * 64 + x) * 4; [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]] };
    [at(4, 4), at(40, 20)]
}

/// A frame whose layer scopes don't balance still draws: a stray end closes nothing, a scope left
/// open draws nothing, nor does any layer inside it, and what lies outside them draws as it would
/// without them. The next balanced frame plans as ever.
#[test]
fn unbalanced_layer_scopes_draw_what_is_outside_them() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (red, blue) = (rect([0.0, 0.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]), rect([32.0, 16.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0]));
    let half = || Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let (shown, black) = ([255, 0, 0, 255], [0, 0, 0, 255]);
    assert_eq!(drawn(&gpu, &mut renderer, &[red, half(), blue]), [shown, black], "an unclosed scope after the first instance");
    assert_eq!(renderer.layers_fx().plan[0].end, 2, "it runs to the frame's end");
    assert_eq!(drawn(&gpu, &mut renderer, &[red, half(), half(), blue, Instance::end_layer()]), [shown, black], "an open scope around a closed one");
    assert_eq!(renderer.layers_fx().planner.dispositions, [Disposition::Skip; 2], "neither draws");
    assert_eq!(drawn(&gpu, &mut renderer, &[Instance::end_layer(), red, Instance::end_layer(), blue]), [shown, [0, 0, 255, 255]], "stray ends");
    assert!(renderer.layers_fx().plan.is_empty());
    let [_, right] = drawn(&gpu, &mut renderer, &[red, half(), blue, Instance::end_layer()]);
    assert!(matches!(renderer.layers_fx().planner.dispositions[..], [Disposition::Render { .. }]), "a balanced frame after them isolates");
    assert!(right[2] > 0 && right[2] < 255 && right[3] == 255, "at half opacity: {right:?}");
}

/// Layers whose 64-pixel bucket exceeds twice their drawn area must reclaim their own parked target
/// on reopen instead of allocating a fresh target every cycle and piling up spares.
#[test]
fn reopened_layers_whose_bucket_exceeds_double_area_reuse_parked_target() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut atlas = crate::text::TextSystem::default().atlas;
    for (w, h) in [(130.0, 130.0), (70.0, 70.0), (200.0, 70.0), (66.0, 600.0)] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let layer = group([0.0, 0.0, w, h], 0.0);
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer, (512, 768));
        let initial = renderer.layer_stats().allocations;
        for cycle in 0..8 {
            renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (512, 768));
            assert_eq!(renderer.spare_layers(), 1, "{w}x{h} cycle {cycle}: closed layer parks one target");
            renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer, (512, 768));
            assert_eq!(renderer.spare_layers(), 0, "{w}x{h} cycle {cycle}: reopened layer takes its target back");
            assert_eq!(renderer.layer_stats().allocations, initial, "{w}x{h} cycle {cycle}: no new target allocated");
        }
    }
}

/// A tiny layer reopened beside a wider sibling may claim the wider spare and must keep it on the
/// next frame, so repeated open/redraw/close cycles settle without allocating.
#[test]
fn tiny_and_wider_sibling_layers_settle_without_allocating() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let mut pair = group([0.0, 0.0, 10.0, 10.0], 0.0);
    pair.extend(group([0.0, 20.0, 120.0, 40.0], 0.0));

    let mut per_cycle = Vec::new();
    for _ in 0..6 {
        let before = renderer.layer_stats().allocations;
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &pair, (256, 256));
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &pair, (256, 256));
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (256, 256));
        per_cycle.push(renderer.layer_stats().allocations - before);
    }
    assert_eq!(&per_cycle[2..], &[0; 4], "allocations per open/redraw/close cycle: {per_cycle:?}");
}

#[test]
fn spec_isolates_cached_hit_shader_search_and_dependent_formats_stay_in_lockstep() {
    use crate::el::ShaderSpec;
    use crate::render::element_shader::{ElementShaderDraw, LAYER_SHADER_PARAM};

    let bounds = [0.0, 0.0, 32.0, 32.0];
    assert!(!spec_isolates(false, false, 1.0, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(true, false, 1.0, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, true, 1.0, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 0.8, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::PlusLighter, false, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, true, 0.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, false, 2.0, [0; 4], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, false, 0.0, [0, 0, 0, 1], NO_CLIP, false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, false, 0.0, [0; 4], [0.0, 0.0, 8.0, 8.0], false, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, true, [0.0; 4]));
    assert!(spec_isolates(false, false, 1.0, Blend::SourceOver, false, 0.0, [0; 4], NO_CLIP, false, [8.0, 8.0, 2.0, 4.0]));

    let mut shader_layer = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
    shader_layer.params[3] = LAYER_SHADER_PARAM;
    assert_eq!(
        needed_layer_features(&[shader_layer, rect(bounds, [1.0; 4]), Instance::end_layer()]),
        (true, false, false),
    );

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render_core::element_shader::register_element_shader_render();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    assert!(!renderer.layers_fx().has_targets());

    // Inline-only layer populates `layers.targets` with `[None]`: `has_targets()` stays false so
    // `add_format` does not compile an unused layer composite pipeline.
    let inline_only = [
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default()),
        rect(bounds, [1.0; 4]),
        Instance::end_layer(),
    ];
    renderer.prepare_layers(&gpu.device, &gpu.queue, &inline_only, (64, 64));
    assert_eq!(renderer.layer_stats().targets, 0);
    assert!(!renderer.layers_fx().has_targets());
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert!(!renderer.layers_fx().pipelines.iter().any(|(f, _)| *f == rune_gpu::TextureFormat::Bgra8Unorm));

    // Cached parent hit marks nested child layers `Covered` in O(1), and `has_targets()` turns
    // true so `try_set_format` registers the dependent layer format.
    let mut cached_open = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
    cached_open.params[3] = 1.0;
    cached_open.radii = pack_u64_f32(101);
    cached_open.uv = pack_u64_f32(202);
    let child_open = Instance::begin_layer([4.0, 4.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let cached_scene = [
        cached_open,
        child_open,
        rect([4.0, 4.0, 16.0, 16.0], [1.0; 4]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.prepare_layers(&gpu.device, &gpu.queue, &cached_scene, (64, 64));
    assert!(renderer.layers_fx().has_targets());
    renderer.prepare_layers(&gpu.device, &gpu.queue, &cached_scene, (64, 64));
    assert!(renderer.layers_fx().plan[0].cached_hit);
    assert_eq!(renderer.layers_fx().plan[1].planned, Planned::Covered);

    // Switching Rgba8Unorm -> Bgra8Unorm aligns layer_format to Bgra8Unorm and drops stale Rgba8Unorm targets.
    renderer.try_set_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm).expect("set bgra sdr format");
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Bgra8Unorm);
    assert!(!renderer.layers_fx().has_targets(), "stale Rgba8Unorm targets must drop when layer_format moves to Bgra8Unorm");
    renderer.prepare_layers(&gpu.device, &gpu.queue, &cached_scene, (64, 64));
    assert!(renderer.layers_fx().has_targets());
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().texture.format(), rune_gpu::TextureFormat::Bgra8Unorm);

    // Switching across formats that keep the same layer_format (secondary HDR Rgba16Float) preserves targets
    // and registers the dependent composite pipeline.
    let mut shared_hdr = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    shared_hdr.add_format(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    shared_hdr.prepare_layers(&gpu.device, &gpu.queue, &cached_scene, (64, 64));
    assert!(shared_hdr.layers_fx().has_targets());
    shared_hdr.try_set_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm).expect("set same-layer-format");
    assert_eq!(shared_hdr.layer_format(), rune_gpu::TextureFormat::Rgba16Float);
    assert!(shared_hdr.layers_fx().has_targets());
    assert!(shared_hdr.layers_fx().pipelines.iter().any(|(f, _)| *f == rune_gpu::TextureFormat::Bgra8Unorm));

    // Switching to linear-light SDR changes layer_format (Bgra8Unorm -> Rgba8UnormSrgb) and invalidates old targets.
    renderer.try_set_format(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb).expect("set format");
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Rgba8UnormSrgb);
    assert!(!renderer.layers_fx().has_targets(), "stale Bgra8Unorm layer targets must drop on layer_format switch");

    // Unsorted `set_element_shaders` sorts once and resolves `layer_instance` via binary search.
    let wgsl = "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }";
    let d_late = ElementShaderDraw::new(3, ShaderSpec::new(wgsl), [16.0, 16.0], [0.0, 0.0, 16.0, 16.0], 1.0, 0.0, [[0.0; 4]; 16], 0);
    let d_early = ElementShaderDraw::new(0, ShaderSpec::new(wgsl), [16.0, 16.0], [16.0, 0.0, 16.0, 16.0], 1.0, 0.0, [[0.0; 4]; 16], 0);
    renderer.set_element_shaders(&[d_late, d_early]);
    let shader_scene = [
        shader_layer,
        rect([16.0, 0.0, 16.0, 16.0], [1.0; 4]),
        Instance::end_layer(),
        shader_layer,
        rect([0.0, 0.0, 16.0, 16.0], [1.0; 4]),
        Instance::end_layer(),
    ];
    renderer.prepare_layers(&gpu.device, &gpu.queue, &shader_scene, (64, 64));
    assert_eq!(renderer.layers_fx().plan[0].shader, Some(0));
    assert_eq!(renderer.layers_fx().plan[1].shader, Some(1));
    assert!(!renderer.layers_fx().in_place(), "prepared element shader layer must disable in-place partial damage");
    assert_eq!(renderer.redraws_in_place(false), Err("layer"));

    // Plain isolated layers stay in-place once no shader layer is active.
    renderer.set_element_shaders(&[]);
    renderer.prepare_layers(&gpu.device, &gpu.queue, &cached_scene, (64, 64));
    assert!(renderer.layers_fx().in_place());
    assert!(renderer.redraws_in_place(false).is_ok());
}

#[test]
fn in_place_rejects_active_element_shader_layers() {
    let base_layer = |shader: Option<usize>| Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: [0.0, 0.0, 32.0, 32.0],
        vis: [0.0, 0.0, 32.0, 32.0],
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false, filter: crate::render::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader,
        mask: None,
        motion_blur: None, motion_blur_reach: [0.0; 2],
        drop_shadow: None, drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        scroll_fade_blur: None, fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false, hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: cutout::InlineCutout::None, dither: Default::default(),
    };
    let rect = [0.0, 0.0, 32.0, 32.0];
    let cases = [
        (None, Disposition::Render { rect, cache: None }, true, "plain isolated layer is in-place"),
        (Some(0), Disposition::Render { rect, cache: None }, false, "rendered shader layer is not in-place"),
        (Some(0), Disposition::Cached { rect, cache: None }, false, "cached shader layer is not in-place"),
        (Some(0), Disposition::Inline, true, "inline disposition stays in-place"),
        (Some(0), Disposition::Skip, true, "skipped/hidden shader layer stays in-place"),
    ];
    for (shader, disposition, expected, label) in cases {
        let mut layers = Layers::default();
        layers.plan.push(base_layer(shader));
        layers.planner.dispositions.push(disposition);
        assert_eq!(layers.in_place(), expected, "{label}");
    }
}

/// High-layer-count headroom regression test: a 1,280-layer burst (25% above the 1,024-layer
/// burst; 20,480 slots on Windfoil / 17,920 on Classic, 14–16 slots/target with DX12's
/// `sampler_index_buffer` SRV) prepares, draws, and submits cleanly under `MAX_VIEWS` (`32_768`).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn high_layer_count_burst_fits_within_32768_descriptor_limit_with_headroom() {
    const LAYERS: usize = 1_280;
    let Some(gpu) = Gpu::test_headless() else { return };
    let limit = gpu.device.limits().max_non_sampler_bindings;
    assert!(
        limit <= super::super::device::MAX_VIEWS,
        "device must enforce MAX_VIEWS (32_768), got {limit}",
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let target = Offscreen::new(&gpu.device, 320, 256);
    let scene: Vec<Instance> = (0..LAYERS)
        .flat_map(|index| {
            let x = (index % 40) as f32 * 8.0;
            let y = (index / 40) as f32 * 8.0;
            group([x, y, 8.0, 8.0], 0.0)
        })
        .collect();

    let (poll_res, errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, (320, 256));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        renderer.submit(&gpu.queue, encoder);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely())
    });
    assert!(poll_res.is_ok(), "device poll failed after 1,280-layer burst: {poll_res:?}");

    assert_eq!(renderer.layer_stats().targets, LAYERS);
    assert!(errors.validation.is_none(), "unexpected validation error: {:?}", errors.validation);
    assert!(errors.memory.is_none(), "unexpected OOM error: {:?}", errors.memory);
    assert!(errors.internal.is_none(), "unexpected internal error: {:?}", errors.internal);
    assert!(!gpu.is_lost(), "high-layer-count burst must not trigger D3D12 device loss");
}

#[test]
fn layer_format_matrix_and_viewport_bucket_budget() {
    use rune_gpu::TextureFormat as F;
    // HDR, wide-color, and 10-bit (non-8-bit) surfaces keep Rgba16Float (8 B/px) regardless of srgb_blend.
    for hdr in [F::Rgba16Float, F::Rgba32Float, F::Rgb10a2Unorm, F::Rg11b10Ufloat] {
        assert_eq!(super::format_for(hdr, false), F::Rgba16Float);
        assert_eq!(super::format_for(hdr, true), F::Rgba16Float);
    }
    // Aligned 8-bit SDR surfaces reuse surface_format directly (4 B/px, zero extra uber pipeline).
    for (surface, srgb_blend, want) in [
        (F::Bgra8Unorm, true, F::Bgra8Unorm),
        (F::Rgba8Unorm, true, F::Rgba8Unorm),
        (F::Bgra8UnormSrgb, false, F::Bgra8UnormSrgb),
        (F::Rgba8UnormSrgb, false, F::Rgba8UnormSrgb),
        // Mismatched SDR overrides keep transfer aligned with srgb_blend (4 B/px).
        (F::Bgra8UnormSrgb, true, F::Rgba8Unorm),
        (F::Rgba8UnormSrgb, true, F::Rgba8Unorm),
        (F::Bgra8Unorm, false, F::Rgba8UnormSrgb),
        (F::Rgba8Unorm, false, F::Rgba8UnormSrgb),
    ] {
        let got = super::format_for(surface, srgb_blend);
        assert_eq!(got, want, "surface={surface:?} srgb_blend={srgb_blend}");
        assert_eq!(got.block_copy_size(None), Some(4));
    }
    assert_eq!(F::Rgba16Float.block_copy_size(None), Some(8));
    // A 2048x2048 cached layer uses 16 MiB at 4 B/px vs 32 MiB at 8 B/px (desktop DEFAULT_CACHE_BUDGET).
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(2048u64 * 2048 * 4 * 2, DEFAULT_CACHE_BUDGET);
    assert_eq!(default_cache_budget_for_bpp(4) * 2, default_cache_budget_for_bpp(8));
    // Full-viewport 2780x1439 rounds to 2816x1472 bucket: 15.8125 MiB @ 4 B/px fits within 16 MiB.
    let (w, h) = (2780u32.next_multiple_of(64), 1439u32.next_multiple_of(64));
    assert_eq!((w, h), (2816, 1472));
    let sdr_bytes = u64::from(w) * u64::from(h) * 4;
    let hdr_bytes = u64::from(w) * u64::from(h) * 8;
    assert_eq!(sdr_bytes, 16_580_608);
    assert_eq!(hdr_bytes - sdr_bytes, 16_580_608);
    assert!(sdr_bytes <= 16 * 1024 * 1024, "SDR full-viewport layer fits inside 16 MiB block cap");
}

#[test]
fn sdr_layer_opacity_gamma_and_sdr_hdr_format_switch() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut atlas = crate::text::TextSystem::default().atlas;
    let (w, h) = (32u32, 16u32);

    // 1. srgb_blend = true (Bgra8Unorm surface -> Bgra8Unorm layer, 0 extra uber pipelines):
    //    shader writes sRGB-encoded grey (~0.5), composited at opacity 0.5 over black -> ~0.25 (64/255), NOT double-gamma.
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert!(renderer.srgb_blend());
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Bgra8Unorm);
    let bgra_target = crate::render::Offscreen::with_format(&gpu.device, w, h, rune_gpu::TextureFormat::Bgra8Unorm);
    let srgb_scene = vec![
        rect([0.0, 0.0, 32.0, 16.0], [0.0, 0.0, 0.0, 1.0]),
        Instance::begin_layer([4.0, 4.0, 24.0, 8.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        rect([4.0, 4.0, 24.0, 8.0], [0.5, 0.5, 0.5, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &srgb_scene, (w, h));
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().texture.format(), rune_gpu::TextureFormat::Bgra8Unorm);
    assert!(renderer.extra.is_empty(), "aligned Bgra8Unorm must reuse main uber pipeline");
    assert_eq!(renderer.layer_stats().bytes, 64 * 64 * 4);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &bgra_target.view, [0.0, 0.0, 0.0, 1.0]);
    bgra_target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let px = bgra_target.read(&gpu.device);
    let mid = ((8 * w + 16) * 4) as usize;
    assert!(
        px[mid].abs_diff(64) <= 1 && px[mid + 1].abs_diff(64) <= 1 && px[mid + 2].abs_diff(64) <= 1,
        "srgb_blend Bgra8Unorm layer must not double-gamma-encode: got {:?}",
        &px[mid..mid + 4],
    );

    // 2. Switch live renderer Bgra8Unorm -> Bgra8UnormSrgb -> Rgba8UnormSrgb -> Rgba16Float -> Bgra8Unorm
    //    with isolated blur + backdrop blur active; zero validation errors on every transition.
    let blur_scene = vec![
        rect([0.0, 0.0, 32.0, 16.0], [0.2, 0.4, 0.6, 1.0]),
        Instance::begin_layer([4.0, 4.0, 24.0, 8.0], NO_CLIP, LayerSpec { opacity: 0.5, blur: 2.0, ..Default::default() }),
        rect([6.0, 6.0, 20.0, 4.0], [1.0, 1.0, 1.0, 1.0]),
        Instance::end_layer(),
        Instance {
            rect: [0.0, 0.0, 32.0, 16.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            clip: NO_CLIP,
            params: [4.0, crate::render::KIND_BACKDROP_BLUR, 0.0, 1.0],
            ..Instance::zeroed()
        },
    ];
    for (surface_fmt, want_layer_fmt, want_bpp) in [
        (rune_gpu::TextureFormat::Bgra8UnormSrgb, rune_gpu::TextureFormat::Bgra8UnormSrgb, 4u64),
        (rune_gpu::TextureFormat::Rgba8UnormSrgb, rune_gpu::TextureFormat::Rgba8UnormSrgb, 4u64),
        (rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgba16Float, 8u64),
        (rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm, 4u64),
    ] {
        let (_, errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
            renderer.set_format(&gpu.device, surface_fmt);
            assert_eq!(renderer.layer_format(), want_layer_fmt);
            assert!(!renderer.layers_fx().has_targets(), "old-format targets invalidated on switch to {surface_fmt:?}");
            renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &blur_scene, (w, h));
            if let Some(page) = renderer.layers_fx().blur_atlas.active_pages().first() {
                assert_eq!(page.texture.format(), want_layer_fmt);
                assert_eq!(renderer.layer_stats().bytes, 2 * 64 * 64 * want_bpp);
            } else {
                assert!(rune_gpu::present_policy::is_dx12_warp(&gpu.device.adapter_info()));
                assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().texture.format(), want_layer_fmt);
            }
            let out = crate::render::Offscreen::with_format(&gpu.device, w, h, surface_fmt);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &out.view, [0.0; 4]);
            renderer.submit(&gpu.queue, enc);
        });
        assert!(errors.validation.is_none(), "validation error after switch to {surface_fmt:?}: {:?}", errors.validation);
    }

    // 3. Toggling set_srgb_blend on an SDR surface also flips and invalidates layer_format.
    renderer.set_srgb_blend(false);
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Rgba8UnormSrgb);
    assert!(!renderer.layers_fx().has_targets());
    renderer.set_srgb_blend(true);
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Bgra8Unorm);

    // 4. Registering a secondary non-8-bit (HDR / 10-bit) target via add_format promotes
    //    layer_format() to Rgba16Float and invalidates prior SDR layer targets.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &srgb_scene, (w, h));
    assert!(renderer.layers_fx().has_targets());
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Rgb10a2Unorm);
    assert_eq!(renderer.layer_format(), rune_gpu::TextureFormat::Rgba16Float);
    assert!(!renderer.layers_fx().has_targets(), "HDR/10-bit secondary add_format must invalidate SDR targets");
}

#[test]
fn cached_target_count_cap_prevents_descriptor_exhaustion() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // Raise byte budget above 32 MiB so MAX_RETAINED_TARGETS = 1,024 is the active limiter on SDR.
    renderer.set_cache_budget(64 * 1024 * 1024);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let target = crate::render::Offscreen::new(&gpu.device, 256, 256);

    // 2,048 distinct 32x32 El::cache scopes (64x64 bucket = 16 KiB @ 4 B/px = 32 MiB raw total).
    // Without MAX_RETAINED_TARGETS = 1,024 this would allocate 2,048 targets and blow past
    // D3D12's MAX_VIEWS = 32,768 descriptor heap limit (14–16 slots/target).
    let count = 2048u64;
    let scene: Vec<Instance> = (0..count)
        .flat_map(|id| {
            let x = (id % 64) as f32 * 4.0;
            let y = (id / 64) as f32 * 4.0;
            let bounds = [x, y, 32.0, 32.0];
            let mut scope = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
            scope.params[3] = 1.0;
            scope.radii = pack_u64_f32(id + 1);
            scope.uv = pack_u64_f32(1);
            [scope, rect(bounds, [0.2, 0.6, 0.9, 1.0]), Instance::end_layer()]
        })
        .collect();

    let (poll_res, errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, (256, 256));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        renderer.submit(&gpu.queue, enc);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely())
    });
    assert!(poll_res.is_ok(), "device poll failed under 2,048 cached scopes: {poll_res:?}");
    assert!(
        renderer.layer_stats().targets <= MAX_RETAINED_TARGETS,
        "cached targets must stay capped at {MAX_RETAINED_TARGETS}, got {}",
        renderer.layer_stats().targets,
    );
    assert!(errors.validation.is_none(), "validation error: {:?}", errors.validation);
    assert!(errors.memory.is_none(), "OOM error: {:?}", errors.memory);
    assert!(errors.internal.is_none(), "internal error: {:?}", errors.internal);
    assert!(!gpu.is_lost(), "2,048 small El::cache scopes must not cause D3D12 device loss");
}

#[test]
fn linear_sdr_hdr_format_switch_recovers_cached_subtree_without_blanking() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().size(32.0, 32.0).child(
            crate::el().size(32.0, 32.0).cache().fill(crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        )
    }
    let (w, h) = (32u32, 32u32);
    let mut rt = crate::Runtime::new((), view, (32.0, 32.0), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let hdr_out = crate::render::Offscreen::with_format(&gpu.device, w, h, rune_gpu::TextureFormat::Rgba16Float);
    let sdr_out = crate::render::Offscreen::with_format(&gpu.device, w, h, rune_gpu::TextureFormat::Rgba8UnormSrgb);

    // Frame 1 on HDR Rgba16Float populates the GPU cache and `rt.text.atlas.resident_caches`.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &hdr_out, &mut rt);
    assert!(!rt.text.atlas.resident_caches.is_empty(), "cache should be resident on HDR");

    // 1. Standalone set_format(Rgba8UnormSrgb) without clearing resident_caches: an elided
    //    empty marker-only cache scope must NOT be cached as a transparent hit; next frame recovers.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.set_format(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &sdr_out, &mut rt);
    assert!(
        rt.text.atlas.resident_caches.is_empty(),
        "empty elided miss scope must not re-publish into resident_caches",
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &sdr_out, &mut rt);
    let px = sdr_out.read(&gpu.device);
    let mid = ((16 * w + 16) * 4) as usize;
    assert_eq!(&px[mid..mid + 4], &[255, 0, 0, 255], "recovered cached subtree must be red, not blank");

    // 2. rebuild_renderer_core (window path) switches Rgba8UnormSrgb -> Rgba16Float -> Rgba8UnormSrgb
    //    and clears resident_caches + invalidates runtime for zero blank frames.
    crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, rune_gpu::TextureFormat::Rgba16Float, rt.core_mut());
    assert!(rt.text.atlas.resident_caches.is_empty());
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &hdr_out, &mut rt);
    assert!(!rt.text.atlas.resident_caches.is_empty());

    crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, rune_gpu::TextureFormat::Rgba8UnormSrgb, rt.core_mut());
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &sdr_out, &mut rt);
    let px2 = sdr_out.read(&gpu.device);
    assert_eq!(&px2[mid..mid + 4], &[255, 0, 0, 255], "rebuild_renderer_core must have zero blank frames");
}

#[test]
fn el_cache_reuses_aligned_sdr_surface_format_with_zero_extra_pipeline_and_pixel_parity() {
    use rune_gpu::TextureFormat as F;
    const W: u32 = 48;
    const H: u32 = 48;
    fn view(s: &(bool, f32), _: &mut crate::Cx<(bool, f32)>) -> crate::El {
        let bg = crate::Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
        let warm = crate::Color { r: 0.8, g: 0.35, b: 0.15, a: 1.0 };
        let cool = crate::Color { r: 0.2, g: 0.6, b: 0.9, a: 0.5 };
        let mut inner = crate::el()
            .absolute(4.0, 4.0)
            .size(40.0, 40.0)
            .opacity(s.1)
            .child(crate::el().absolute(0.0, 0.0).size(24.0, 40.0).fill(warm))
            .child(crate::el().absolute(12.0, 0.0).size(28.0, 40.0).fill(cool));
        if s.0 {
            inner = inner.cache();
        }
        crate::el().size(W as f32, H as f32).fill(bg).child(inner)
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (W, H);

    let render = |fmt: F, srgb_blend: bool, cached: bool, promote_hdr: bool, group_opacity: f32| -> (Vec<u8>, u64) {
        let mut rt = crate::Runtime::new((cached, group_opacity), view, (w as f32, h as f32), crate::Env::new(true, 1.0));
        rt.set_srgb_blend(srgb_blend);
        let mut renderer = Renderer::new(&gpu.device, fmt);
        assert_eq!(renderer.srgb_blend(), srgb_blend);
        if promote_hdr {
            renderer.add_format(&gpu.device, F::Rgba16Float);
            assert_eq!(renderer.layer_format(), F::Rgba16Float);
        } else {
            assert_eq!(renderer.layer_format(), fmt);
        }
        let target = crate::render::Offscreen::with_format(&gpu.device, w, h, fmt);
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let stats = renderer.layer_stats();
        if cached {
            let want_fmt = if promote_hdr { F::Rgba16Float } else { fmt };
            let want_bpp = if promote_hdr { 8u64 } else { 4u64 };
            assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().texture.format(), want_fmt);
            assert_eq!(stats.bytes, 64 * 64 * want_bpp);
            assert_eq!(stats.extra_passes, 1, "cold cache renders once for {fmt:?}");
            if !promote_hdr {
                assert!(renderer.extra.is_empty(), "{fmt:?} must compile zero extra uber pipelines");
                assert_eq!(renderer.layers_fx().pipelines.len(), 1);
                assert_eq!(renderer.layers_fx().pipelines[0].0, fmt);
            }
            // Frame 2 hits the retained target with zero re-rasterization and identical pixels.
            rt.invalidate();
            rt.frame(1.0 / 60.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            assert_eq!(renderer.layer_stats().extra_passes, 0, "warm cache hit for {fmt:?}");
        }
        (target.read(&gpu.device), stats.bytes)
    };

    for (fmt, srgb_blend, is_bgra) in [
        (F::Bgra8Unorm, true, true),
        (F::Rgba8Unorm, true, false),
        (F::Bgra8UnormSrgb, false, true),
        (F::Rgba8UnormSrgb, false, false),
    ] {
        let (cached_px, sdr_bytes) = render(fmt, srgb_blend, true, false, 1.0);
        let (uncached_px, _) = render(fmt, srgb_blend, false, false, 1.0);
        let (hdr_px, hdr_bytes) = render(fmt, srgb_blend, true, true, 1.0);
        assert_eq!(sdr_bytes * 2, hdr_bytes, "{fmt:?} cache budget must be half of Rgba16Float");

        // Verify hardware R/B swizzle on asymmetric opaque warm patch (R=0.8 > G=0.35 > B=0.15).
        let warm_at = ((24 * w + 10) * 4) as usize;
        let (r_ch, b_ch) = if is_bgra { (cached_px[warm_at + 2], cached_px[warm_at]) } else { (cached_px[warm_at], cached_px[warm_at + 2]) };
        let g_ch = cached_px[warm_at + 1];
        assert!(r_ch > g_ch && g_ch > b_ch, "{fmt:?} R/B swizzle check failed: r={r_ch} g={g_ch} b={b_ch}");

        // Sample opaque, translucent-over-opaque, and translucent-over-transparent regions.
        for x in [10u32, 22, 36] {
            let at = ((24 * w + x) * 4) as usize;
            for c in 0..4 {
                assert!(
                    cached_px[at + c].abs_diff(uncached_px[at + c]) <= 2,
                    "{fmt:?} x={x} ch={c}: cached={} uncached={}",
                    cached_px[at + c],
                    uncached_px[at + c],
                );
                assert!(
                    cached_px[at + c].abs_diff(hdr_px[at + c]) <= 2,
                    "{fmt:?} x={x} ch={c}: sdr={} hdr={}",
                    cached_px[at + c],
                    hdr_px[at + c],
                );
            }
        }
    }

    // Translucent cached group (opacity 0.75) on Bgra8Unorm matches Rgba16Float within 2 LSB.
    let (sdr_fade, sdr_b) = render(F::Bgra8Unorm, true, true, false, 0.75);
    let (hdr_fade, hdr_b) = render(F::Bgra8Unorm, true, true, true, 0.75);
    assert_eq!(sdr_b * 2, hdr_b);
    let worst = sdr_fade.iter().zip(&hdr_fade).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(worst <= 2, "Bgra8Unorm opacity(0.75) cache vs Rgba16Float max diff = {worst}");
}

#[test]
fn rebuild_renderer_core_clears_resident_caches_on_transient_layer_format_change() {
    use rune_gpu::TextureFormat as F;
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().size(32.0, 32.0).child(
            crate::el().size(32.0, 32.0).cache().fill(crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        )
    }
    let (w, h) = (32u32, 32u32);
    let mut rt = crate::Runtime::new((), view, (32.0, 32.0), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    let mut renderer = Renderer::new(&gpu.device, F::Rgba8Unorm);
    renderer.set_srgb_blend(false);
    assert_eq!(renderer.layer_format(), F::Rgba8UnormSrgb);

    let rgba_out = crate::render::Offscreen::with_format(&gpu.device, w, h, F::Rgba8Unorm);
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &rgba_out, &mut rt);
    assert!(!rt.text.atlas.resident_caches.is_empty());

    // set_format(Bgra8Unorm) transiently flips layer_format to Bgra8Unorm (dropping retained
    // targets) before set_srgb_blend(false) restores Rgba8UnormSrgb; resident_caches must clear.
    crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, F::Bgra8Unorm, rt.core_mut());
    assert_eq!(renderer.layer_format(), F::Rgba8UnormSrgb);
    assert!(rt.text.atlas.resident_caches.is_empty(), "transient invalidation must clear resident_caches");

    let bgra_out = crate::render::Offscreen::with_format(&gpu.device, w, h, F::Bgra8Unorm);
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &bgra_out, &mut rt);
    let px = bgra_out.read(&gpu.device);
    let mid = ((16 * w + 16) * 4) as usize;
    assert_eq!(&px[mid..mid + 4], &[0, 0, 255, 255], "red pixel in BGRA byte order with zero blank frame");
}

#[test]
fn sdr_and_hdr_default_layer_budgets_scale_with_bpp_and_preserve_override() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut atlas = crate::text::TextSystem::default().atlas;
    let cached_512 = |count: u64| -> Vec<Instance> {
        (0..count)
            .flat_map(|id| {
                let bounds = [0.0, 0.0, 512.0, 512.0];
                let mut scope = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
                scope.params[3] = 1.0;
                scope.radii = pack_u64_f32(id + 1);
                scope.uv = pack_u64_f32(1);
                [scope, rect(bounds, [0.5; 4]), Instance::end_layer()]
            })
            .collect()
    };
    let opacity_512 = |count: usize| -> Vec<Instance> {
        (0..count).flat_map(|_| group([0.0, 0.0, 512.0, 512.0], 0.0)).collect()
    };

    // 1. SDR Bgra8Unorm (4 B/px): scales cache and spare caps proportionally to 4 B/px.
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let sdr_budget = default_cache_budget_for_bpp(4);
    let hdr_budget = default_cache_budget_for_bpp(8);
    let sdr_spare = renderer.layers.spare_policy.max_bytes_for_bpp(4);
    let hdr_spare = renderer.layers.spare_policy.max_bytes_for_bpp(8);
    assert_eq!(hdr_spare, sdr_spare * 2);
    let max_cached_512 = (sdr_budget / (512 * 512 * 4)) as usize;
    let max_spare_512 = (sdr_spare / (512 * 512 * 4)) as usize;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_512(max_cached_512 as u64 + 2), (512, 512));
    assert_eq!(renderer.cache_budget(), sdr_budget);
    assert_eq!(renderer.layer_stats().targets, max_cached_512);
    assert_eq!(renderer.layer_stats().bytes, sdr_budget);

    // Tail-shrink spare parking on SDR caps at sdr_spare (max_spare_512 x 512x512 @ 1 MiB).
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &opacity_512(max_spare_512 + 2), (512, 512));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (512, 512));
    assert_eq!(renderer.layers_fx().spare.len(), max_spare_512);
    let sdr_spare_bytes: u64 = renderer.layers_fx().spare.iter().map(Renderer::target_bytes).sum();
    assert_eq!(sdr_spare_bytes, sdr_spare);

    // Oversized 2780x1439 (2816x1472 bucket = 15.8125 MiB @ 4 B/px > sdr_spare) drops on close
    // without evicting smaller warm spares.
    renderer.layers_fx_mut().spare.clear();
    let warm_small = group([0.0, 0.0, 64.0, 64.0], 0.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &warm_small, (64, 64));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.layers_fx().spare.len(), 1);
    let full_vp = group([0.0, 0.0, 2780.0, 1439.0], 0.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &full_vp, (2780, 1439));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (2780, 1439));
    assert_eq!(renderer.layers_fx().spare.len(), 1, "15.81 MiB SDR target must drop instead of evicting small warm spare");
    assert_eq!(Renderer::target_bytes(&renderer.layers_fx().spare[0]), 64 * 64 * 4);

    // Toggling srgb_blend on SDR keeps 4 B/px -> sdr_budget.
    renderer.set_srgb_blend(false);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.cache_budget(), sdr_budget);

    // 2. Switching to HDR Rgba16Float (8 B/px): hdr_budget cache and hdr_spare spare pool.
    renderer.set_format(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_512(max_cached_512 as u64 + 2), (512, 512));
    assert_eq!(renderer.cache_budget(), hdr_budget);
    assert_eq!(renderer.layer_stats().targets, max_cached_512);
    assert_eq!(renderer.layer_stats().bytes, hdr_budget);

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &opacity_512(max_spare_512 + 2), (512, 512));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (512, 512));
    assert_eq!(renderer.layers_fx().spare.len(), max_spare_512);
    let hdr_spare_bytes: u64 = renderer.layers_fx().spare.iter().map(Renderer::target_bytes).sum();
    assert_eq!(hdr_spare_bytes, hdr_spare);

    // 3. Switching back to SDR drops budget to sdr_budget; promoting via secondary HDR add_format restores hdr_budget.
    renderer.set_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.cache_budget(), sdr_budget);
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Rgb10a2Unorm);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.cache_budget(), hdr_budget);

    // 4. Default budget is accurate immediately on construction and format switches before prepare().
    let mut custom = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(custom.cache_budget(), sdr_budget);
    // Explicit override equal to DEFAULT_CACHE_BUDGET before first SDR prepare must stick.
    custom.set_cache_budget(DEFAULT_CACHE_BUDGET);
    custom.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(custom.cache_budget(), DEFAULT_CACHE_BUDGET);
    // Explicit override equal to SDR default must stick across SDR -> HDR switch.
    let mut pinned = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    pinned.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    pinned.set_cache_budget(sdr_budget);
    pinned.set_format(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    assert_eq!(pinned.cache_budget(), sdr_budget);
    pinned.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(pinned.cache_budget(), sdr_budget);
}
