//! Which atlas and outline texture a pool target's base bind group is made against: a target
//! waiting in the spares binds the current one only when a layer takes it back.
use super::tests::rect;
use super::*;
use crate::text::outline::{OutlineStore, WIDTH};

/// A group that needs a target of its own: half-opaque, so it isolates.
fn group(bounds: [f32; 4]) -> Vec<Instance> {
    vec![Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        rect(bounds, [1.0; 4]), Instance::end_layer()]
}

/// `count` groups in a row, each with a target of its own.
fn groups(count: usize) -> Vec<Instance> {
    (0..count).flat_map(|index| group([index as f32 * 8.0, 4.0, 8.0, 8.0])).collect()
}

/// An outline store of `rows` rows holding a record, so text asks the renderer for Windfoil.
fn store(rows: usize) -> OutlineStore {
    OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize * rows])
}

/// A target is parked when its text leaves, and the outline store can grow while it waits. Taking
/// it back for text that needs the new rows must bind the taller texture before it draws.
///
/// differs from dev: dev's `rebind_layers` walked the slots and the retained caches only, so a
/// parked target kept binding the outline texture it was made against.
#[test]
fn a_parked_target_binds_the_outline_texture_when_it_is_taken_back() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let text = group([8.0, 8.0, 32.0, 16.0]);
    // Text has drawn from outlines: Windfoil and its minimum-height outline texture exist.
    atlas.outlines = store(1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &text, (64, 64));
    let short = renderer.uber.outlines().expect("text asked for Windfoil").height();
    assert_eq!(short, crate::render::outlines::MIN_ROWS, "the store starts at its minimum");
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().outline_rows, short);

    // The text leaves: its target waits in the spares.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    let parked = renderer.layers_fx().spare[0].identity;

    // The store grows past the texture while the target waits: nothing binds it yet.
    atlas.outlines = store(crate::render::outlines::MIN_ROWS as usize * 2);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    let tall = renderer.uber.outlines().expect("Windfoil stays built").height();
    assert!(tall > short, "the outline texture grew");
    assert_eq!(renderer.layers_fx().spare[0].outline_rows, short, "a parked target waits unbound");

    // Text needing the new rows takes that same target back, and it binds before it draws.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &text, (64, 64));
    let slot = renderer.layers_fx().targets[0].as_ref().expect("the layer has its target");
    assert_eq!(slot.identity, parked, "the layer took the parked target back");
    assert_eq!(slot.outline_rows, tall, "and draws through the taller outline store");
    assert_eq!(slot.binding, renderer.layers.bindings, "bound in this frame's generation");
}

/// Switching the outline on a layerless frame (text's first records build Windfoil) rebinds the
/// slots and retained caches, and must leave every parked target unbound: each one binds once, when
/// a layer takes it, and one no layer takes again costs nothing.
#[test]
fn a_texture_switch_binds_no_parked_target_until_one_returns() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    // Nothing has asked for outlines: the renderer is Classic, and four half-opaque groups make
    // four targets.
    let quad = groups(4);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &quad, (64, 64));
    assert!(renderer.uber.outlines().is_none(), "no outline store yet");
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert_eq!(renderer.layers_fx().spare.len(), 4, "the four targets are parked");
    let binds = renderer.layers_fx().binds;

    // A layerless frame whose atlas grew outline records: the renderer switches to Windfoil and
    // makes its atlas pages again, rebinding every live target once.
    atlas.outlines = store(1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (64, 64));
    assert!(renderer.uber.outlines().is_some(), "the frame switched to Windfoil");
    assert_eq!(renderer.layers_fx().binds, binds, "a parked target makes no bind group");
    let generation = renderer.layers.bindings;
    assert!(renderer.layers_fx().spare.iter().all(|t| t.binding < generation), "every spare waits stale");

    // One layer comes back and takes one of them: that target binds, once, and only it.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &quad[..3], (64, 64));
    assert_eq!(renderer.layers_fx().binds, binds + 1, "one target returned, so one bind group");
    let slot = renderer.layers_fx().targets[0].as_ref().expect("the layer has its target");
    assert_eq!(slot.binding, generation, "and it binds the frame's atlas and outline texture");
    assert!(renderer.layers_fx().spare.iter().all(|t| t.binding < generation), "the others still wait");
    assert_eq!(renderer.layers_fx().spare.len(), 3);

    // A frame that keeps that layer takes no new target and binds nothing.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &quad[..3], (64, 64));
    assert_eq!(renderer.layers_fx().binds, binds + 1, "a steady frame binds nothing");
}

/// Builds a minimal `Kind::Image` instance sampling `page`.
fn image_inst(bounds: [f32; 4], page: usize, uv: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        uv,
        fill: [1.0; 4],
        params: [page as f32, KIND_IMAGE, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

/// Builds a minimal `Kind::Glyph` instance sampling glyph atlas `page` (`0` = main atlas,
/// `1..` = secondary `atlas_pages[page - 1]`).
fn glyph_inst(bounds: [f32; 4], page: usize) -> Instance {
    Instance {
        rect: bounds,
        uv: [0.0, 0.0, 8.0, 8.0],
        fill: [1.0; 4],
        params: [0.0, KIND_GLYPH, page as f32, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

const TEST_ICON: crate::Icon = crate::Icon {
    name: "sq",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

/// A solid-colour `Pixels` handle sized large enough (`1024×1024`) to receive its own dedicated
/// image atlas page (matching `ImageAtlas` dedicated-page sizing).
fn solid_page(rgba: [u8; 4], side: u32) -> crate::pixels::Pixels {
    let p = crate::pixels::Pixels::new();
    p.set(side, side, rgba.repeat((side * side) as usize));
    p
}

/// A layer target binds only the image pages its own instances draw: a turned group over one
/// image doesn't bind the page of another image beside it, adding an unrelated image page creates
/// zero bind groups on that target, and both images still render their expected colours.
#[test]
fn a_layer_binds_only_the_image_pages_it_draws() {
    use crate::pixels::Pixels;
    use crate::render::{OFFSCREEN_FORMAT, Offscreen};
    use crate::{Cx, El, Env, Runtime, el};

    type State = [Pixels; 2];
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(16.0, 8.0)
            .child(el().size(8.0, 8.0).pin(Some(0.0), Some(0.0), None, None).pixels(&s[0]))
            .child(
                el().size(8.0, 8.0)
                    .pin(Some(8.0), Some(0.0), None, None)
                    .rotate(std::f32::consts::PI)
                    .child(el().size(8.0, 8.0).pixels(&s[1])),
            )
    }

    let pixels = [solid_page([255, 0, 0, 255], 1024), solid_page([0, 0, 255, 255], 1024)];
    let mut rt = Runtime::new(pixels, view, (16.0, 8.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.images.pages.len(), 2, "one page per image");
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (16, 8));

    let target = renderer.layers_fx().targets.iter().flatten().next().expect("the turned group has a target");
    let bound: Vec<bool> = target.images.iter().map(Option::is_some).collect();
    assert_eq!(bound.iter().filter(|b| **b).count(), 1, "the group binds one image page: {bound:?}");
    assert!(target.glyphs.iter().all(Option::is_none), "and no glyph page, having no text");
    assert_eq!(renderer.layers_fx().page_binds, 1, "only one image bind group was created");

    // Streaming in a third unrelated image page must not rebind the turned layer target.
    let extra = solid_page([0, 255, 0, 255], 1024);
    let placed_extra = rt.images.place(&extra, [1024.0, 1024.0]).expect("places unrelated page");
    assert_eq!(placed_extra.page, 2);
    let binds_before = renderer.layers_fx().page_binds;
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (16, 8));
    assert_eq!(renderer.layers_fx().page_binds, binds_before, "unrelated image page must not trigger target rebinds");

    let out_target = Offscreen::new(&gpu.device, 16, 8);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &out_target.view, [0.0, 0.0, 0.0, 1.0]);
    out_target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let out = out_target.read(&gpu.device);
    let at = |x: usize, y: usize| [out[(y * 16 + x) * 4], out[(y * 16 + x) * 4 + 1], out[(y * 16 + x) * 4 + 2]];
    assert_eq!(at(3, 3), [255, 0, 0], "the plain image draws");
    assert_eq!(at(12, 3), [0, 0, 255], "the turned group's image draws through its target");
}

/// Layer targets drawing rects or main-atlas glyphs (page 0) bind zero image/extra-glyph pages
/// (even when a prior root instance sets the batch's bind page), and layers drawing secondary
/// glyph pages (`> 0`) bind only the exact secondary page(s) they draw with zero steady-state
/// scratch growth.
#[test]
fn a_layer_binds_only_the_extra_glyph_pages_it_draws() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::default();
    text.begin_frame();
    assert!(text.icon_quad(&TEST_ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 1901, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 1902, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_count() >= 3, "expected at least 2 secondary glyph pages");

    let mut images = crate::pixels::ImageAtlas::default();
    let p0 = solid_page([255, 0, 0, 255], 1024);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("image page 0").page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let iso = |x: f32| Instance::begin_layer([x, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let instances = vec![
        // Root instances force outer batches to carry image page 0 and glyph page 1.
        image_inst([0.0, 0.0, 4.0, 4.0], 0, [0.0, 0.0, 4.0, 4.0]),
        // Layer 0: rect + main-atlas glyph (page 0) -> inherits Image(0) batch, binds nothing.
        iso(0.0),
        rect([0.0, 0.0, 16.0, 16.0], [1.0; 4]),
        glyph_inst([0.0, 0.0, 8.0, 8.0], 0),
        Instance::end_layer(),
        // Root glyph on secondary page 1 forces Glyph(0) batch before Layer 1.
        glyph_inst([0.0, 0.0, 4.0, 4.0], 1),
        // Layer 1: plain rect inheriting Glyph(0) batch -> must bind 0 extra glyph pages.
        iso(16.0),
        rect([16.0, 0.0, 16.0, 16.0], [1.0; 4]),
        Instance::end_layer(),
        // Layer 2: secondary glyph page 1 (index 0 in atlas_pages).
        iso(32.0),
        glyph_inst([32.0, 0.0, 8.0, 8.0], 1),
        Instance::end_layer(),
        // Layer 3: secondary glyph page 2 (index 1 in atlas_pages).
        iso(48.0),
        glyph_inst([48.0, 0.0, 8.0, 8.0], 2),
        Instance::end_layer(),
    ];

    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (64, 16));
    let t0 = renderer.layers_fx().targets[0].as_ref().expect("layer 0");
    let t1 = renderer.layers_fx().targets[1].as_ref().expect("layer 1");
    let t2 = renderer.layers_fx().targets[2].as_ref().expect("layer 2");
    let t3 = renderer.layers_fx().targets[3].as_ref().expect("layer 3");

    assert!(t0.images.is_empty() && t0.glyphs.is_empty(), "rect + main-atlas glyph layer binds 0 pages");
    assert!(t1.images.is_empty() && t1.glyphs.is_empty(), "rect inheriting secondary glyph batch binds 0 pages");
    assert!(t2.images.is_empty(), "layer 2 binds no image pages");
    assert_eq!(t2.glyphs.iter().map(Option::is_some).collect::<Vec<_>>(), vec![true]);
    assert!(t3.images.is_empty(), "layer 3 binds no image pages");
    assert_eq!(t3.glyphs.iter().map(Option::is_some).collect::<Vec<_>>(), vec![false, true]);
    assert_eq!(renderer.layers_fx().page_binds, 2, "only the two secondary glyph pages were bound");

    // Steady-state repeat frame must create zero bind groups and leave scratch capacities flat.
    let caps = renderer.layers.page_bindings.scratch_capacities();
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (64, 16));
    assert_eq!(renderer.layers_fx().page_binds, 2, "steady frame creates no page bind groups");
    assert_eq!(renderer.layers.page_bindings.scratch_capacities(), caps, "scratch capacities stay flat");
}

/// Recreating an image page (resized or dropped-and-reused at the same size) or growing a
/// secondary glyph atlas page refreshes only the targets that draw that page, with a new version
/// so no stale `BindGroup` can ever survive.
#[test]
fn updating_a_page_refreshes_only_targets_that_draw_it() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::default();
    let mut images = crate::pixels::ImageAtlas::default();

    let p0 = solid_page([255, 0, 0, 255], 1024);
    let p1 = solid_page([0, 255, 0, 255], 1024);
    let p2 = solid_page([0, 128, 255, 255], 1024);
    let s0 = images.place(&p0, [1024.0, 1024.0]).expect("page 0");
    let s1 = images.place(&p1, [1024.0, 1024.0]).expect("page 1");
    let s2 = images.place(&p2, [1024.0, 1024.0]).expect("page 2");
    assert_eq!((s0.page, s1.page, s2.page), (0, 1, 2));
    images.end_frame();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let instances = vec![
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([0.0, 0.0, 16.0, 16.0], 0, [0.0, 0.0, 16.0, 16.0]),
        Instance::end_layer(),
        Instance::begin_layer([16.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([16.0, 0.0, 16.0, 16.0], 1, [0.0, 0.0, 16.0, 16.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (32, 16));
    assert_eq!(renderer.layers_fx().page_binds, 2);
    let v0_init = renderer.layers_fx().targets[0].as_ref().unwrap().bound_images[0].1;
    let v1_init = renderer.layers_fx().targets[1].as_ref().unwrap().bound_images[0].1;

    // Resize middle page 1 in place (1024×1024 -> 1280×1280) while keeping pages 0 and 2 untouched.
    drop(p1);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("keep page 0").page, 0);
    assert_eq!(images.place(&p2, [1024.0, 1024.0]).expect("keep page 2").page, 2);
    images.end_frame();
    let p1_big = solid_page([0, 0, 255, 255], 1280);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("keep page 0").page, 0);
    let s1_big = images.place(&p1_big, [1280.0, 1280.0]).expect("reuse middle page 1 slot");
    assert_eq!(images.place(&p2, [1024.0, 1024.0]).expect("keep page 2").page, 2);
    images.end_frame();
    assert_eq!(s1_big.page, 1, "reused middle slot");
    let binds_before = renderer.layers_fx().page_binds;
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (32, 16));
    assert_eq!(renderer.layers_fx().page_binds, binds_before + 1, "only layer 1 rebinds after page 1 resize");
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().bound_images, vec![(0, v0_init)]);
    let v1_resized = renderer.layers_fx().targets[1].as_ref().unwrap().bound_images[0].1;
    assert_ne!(v1_resized, v1_init, "layer 1 received a fresh version for resized page 1");
    assert_eq!(Some(v1_resized), renderer.layers.page_bindings.image_version(1));

    // Drop middle page 1 (`None` with len == 3), upload, then recreate page 1 at the EXACT SAME
    // dimensions (1280×1280).
    drop(p1_big);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("keep page 0").page, 0);
    assert_eq!(images.place(&p2, [1024.0, 1024.0]).expect("keep page 2").page, 2);
    images.end_frame();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert!(renderer.images[1].is_none(), "middle page 1 texture dropped");
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().images.is_empty(), "dropped page clears layer 1 binding");
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().bound_images, vec![(0, v0_init)], "layer 0 untouched");

    let p1_same = solid_page([255, 255, 0, 255], 1280);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("keep page 0").page, 0);
    let s1_same = images.place(&p1_same, [1280.0, 1280.0]).expect("recreate page 1 at same dims");
    assert_eq!(images.place(&p2, [1024.0, 1024.0]).expect("keep page 2").page, 2);
    images.end_frame();
    assert_eq!(s1_same.page, 1);
    let binds_before = renderer.layers_fx().page_binds;
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(renderer.layers_fx().page_binds, binds_before + 1, "recreating same-size page 1 binds only layer 1");
    let v1_reused = renderer.layers_fx().targets[1].as_ref().unwrap().bound_images[0].1;
    assert!(v1_reused > v1_resized, "reused page slot version must strictly advance");
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().bound_images, vec![(0, v0_init)]);

    // Secondary glyph page growth: only the layer drawing the grown page refreshes.
    text.begin_frame();
    assert!(text.icon_quad(&TEST_ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 160, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2);

    let glyph_instances = vec![
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([0.0, 0.0, 16.0, 16.0], 0, [0.0, 0.0, 16.0, 16.0]),
        Instance::end_layer(),
        Instance::begin_layer([16.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        glyph_inst([16.0, 0.0, 8.0, 8.0], 1),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &glyph_instances, (32, 16));
    let vg_init = renderer.layers_fx().targets[1].as_ref().unwrap().bound_glyphs[0].1;
    let binds_before = renderer.layers_fx().page_binds;

    // Grow secondary glyph page 1 past ATLAS_START_ROWS (256 -> 512).
    text.begin_frame();
    assert!(text.icon_quad(&TEST_ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 300, [0.0, 0.0]).is_some());
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &glyph_instances, (32, 16));
    assert_eq!(renderer.layers_fx().page_binds, binds_before + 1, "only the glyph-page-1 layer refreshes on page 1 growth");
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().bound_images, vec![(0, v0_init)], "image layer untouched");
    let vg_grown = renderer.layers_fx().targets[1].as_ref().unwrap().bound_glyphs[0].1;
    assert!(vg_grown > vg_init, "grown glyph page gets a new monotonic version");
    assert_eq!(Some(vg_grown), renderer.layers.page_bindings.glyph_version(0));
}

/// Shrinking/pruning image pages, truncating secondary glyph pages, and parking/dropping a layer
/// target leave zero dangling bind group entries or stale version records.
#[test]
fn shrinking_removing_pages_and_dropping_layers_leave_no_dangling_entries() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::default();
    let mut images = crate::pixels::ImageAtlas::default();

    let p0 = solid_page([255, 0, 0, 255], 1024);
    let p1 = solid_page([0, 255, 0, 255], 1024);
    let p2 = solid_page([0, 0, 255, 255], 1024);
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("p0").page, 0);
    assert_eq!(images.place(&p1, [1024.0, 1024.0]).expect("p1").page, 1);
    assert_eq!(images.place(&p2, [1024.0, 1024.0]).expect("p2").page, 2);
    images.end_frame();
    assert_eq!(images.pages.len(), 3);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    text.begin_frame();
    assert!(text.icon_quad(&TEST_ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 160, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2);

    let instances = vec![
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([0.0, 0.0, 16.0, 16.0], 0, [0.0, 0.0, 16.0, 16.0]),
        Instance::end_layer(),
        Instance::begin_layer([16.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([16.0, 0.0, 16.0, 16.0], 2, [0.0, 0.0, 16.0, 16.0]),
        glyph_inst([16.0, 0.0, 8.0, 8.0], 1),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (32, 16));
    let v0 = renderer.layers_fx().targets[0].as_ref().unwrap().bound_images[0].1;
    let binds_before = renderer.layers_fx().page_binds;

    // Keep only p0; end_frame() + rest() drops p1 and truncates p2.
    assert_eq!(images.place(&p0, [1024.0, 1024.0]).expect("keep p0").page, 0);
    images.end_frame();
    images.rest();
    assert_eq!(images.pages.len(), 1);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(renderer.prune_images(&images));
    #[cfg(target_arch = "wasm32")]
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let t0 = renderer.layers_fx().targets[0].as_ref().unwrap();
    let t1 = renderer.layers_fx().targets[1].as_ref().unwrap();
    assert_eq!(t0.bound_images, vec![(0, v0)], "pruning trailing pages keeps live page 0 bound");
    assert!(t1.images.is_empty() && t1.bound_images.is_empty(), "truncated page 2 cleared with no dangling slot");
    assert_eq!(renderer.layers_fx().page_binds, binds_before, "pruning creates no bind groups");

    // Truncate secondary glyph pages: layer 1's glyph binding clears cleanly.
    text.atlas.pages.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (32, 16));
    let t1 = renderer.layers_fx().targets[1].as_ref().unwrap();
    assert!(t1.glyphs.is_empty() && t1.bound_glyphs.is_empty(), "truncated glyph page leaves no dangling entry");
    assert!(t1.images.len() <= renderer.images.len());

    // Dropping all layers parks their targets with empty page binding tables.
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &[], (32, 16));
    assert!(renderer.layers_fx().targets.is_empty());
    assert!(!renderer.layers_fx().spare.is_empty());
    for spare in &renderer.layers_fx().spare {
        assert!(spare.images.is_empty() && spare.bound_images.is_empty() && spare.needed_images.is_empty());
        assert!(spare.glyphs.is_empty() && spare.bound_glyphs.is_empty() && spare.needed_glyphs.is_empty());
    }
}

/// Nested layers: an outer isolated layer includes an inline child's pages, excludes a nested
/// isolated child's pages and a skipped child's pages, handles `prepare` before `upload_images`,
/// and ignores out-of-range page indices without panicking or allocating.
#[test]
fn nested_isolated_inline_and_skipped_layers_record_only_own_pages() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let mut images = crate::pixels::ImageAtlas::default();

    let ps: Vec<_> = (0..4).map(|k| solid_page([k * 60, 100, 200, 255], 1024)).collect();
    for (k, p) in ps.iter().enumerate() {
        assert_eq!(images.place(p, [1024.0, 1024.0]).expect("place").page, k);
    }

    let instances = vec![
        // Layer 0 (outer isolated): owns page 0 + inline child's page 1.
        Instance::begin_layer([0.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([0.0, 0.0, 8.0, 8.0], 0, [0.0, 0.0, 8.0, 8.0]),
        // Layer 1 (inline child — opacity 1.0, integer scissor clip): draws into Layer 0.
        Instance::begin_layer([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 32.0, 32.0], LayerSpec::default()),
        image_inst([8.0, 0.0, 8.0, 8.0], 1, [0.0, 0.0, 8.0, 8.0]),
        // Layer 2 (nested isolated inside inline): owns page 2 only.
        Instance::begin_layer([16.0, 0.0, 8.0, 8.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([16.0, 0.0, 8.0, 8.0], 2, [0.0, 0.0, 8.0, 8.0]),
        Instance::end_layer(),
        Instance::end_layer(),
        // Layer 3 (skipped — opacity 0.0): page 3 must not be bound by anyone.
        Instance::begin_layer([24.0, 0.0, 8.0, 8.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }),
        image_inst([24.0, 0.0, 8.0, 8.0], 3, [0.0, 0.0, 8.0, 8.0]),
        Instance::end_layer(),
        // Synthetic huge page index must be safely ignored without OOM.
        Instance {
            rect: [0.0, 0.0, 4.0, 4.0],
            params: [1e20, KIND_IMAGE, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        Instance::end_layer(),
    ];

    // Intentionally prepare BEFORE upload_images (valid API call order): no pages uploaded yet.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (32, 32));
    assert_eq!(renderer.layers_fx().page_binds, 0, "no textures uploaded yet");

    // Now upload_images runs and triggers refresh_layer_bindings using recorded needed pages.
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    let outer = renderer.layers_fx().targets[0].as_ref().expect("outer target");
    assert!(renderer.layers_fx().targets[1].is_none(), "inline child has no target");
    let inner = renderer.layers_fx().targets[2].as_ref().expect("inner isolated target");
    assert!(renderer.layers_fx().targets[3].is_none(), "skipped child has no target");

    assert_eq!(outer.images.iter().map(Option::is_some).collect::<Vec<_>>(), vec![true, true]);
    assert_eq!(inner.images.iter().map(Option::is_some).collect::<Vec<_>>(), vec![false, false, true]);
    assert_eq!(renderer.layers_fx().page_binds, 3, "outer binds pages 0,1 and inner binds page 2");

    // Growing outlines (rebind_all -> rebind_layers) invalidates and recreates ONLY those 3 pages.
    atlas.outlines = store(1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (32, 32));
    let after_first_outline = renderer.layers_fx().page_binds;
    atlas.outlines = store(crate::render::outlines::MIN_ROWS as usize * 2);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (32, 32));
    assert_eq!(renderer.layers_fx().page_binds, after_first_outline + 3, "rebind_all recreates only drawn page bindings");
}

/// An isolated `Disposition::Render` ancestor enclosing a `Disposition::ScrollFadeBlur` viewport
/// must record and bind the image, secondary glyph atlas, inline-child, and `InlineCutout` leaf
/// image pages drawn into the enclosing pass (for the unblurred interior and exempt sticky ranges),
/// while excluding pages owned strictly by nested isolated children.
#[test]
fn scroll_fade_blur_inside_isolated_layer_records_and_binds_interior_pages() {
    use super::layers::plan::Disposition;
    use super::layers::scroll_fade_blur::{
        LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, ScrollFadeBlurEdge,
    };

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::default();
    let mut images = crate::pixels::ImageAtlas::default();

    let ps: Vec<_> = (0..4).map(|k| solid_page([k * 60, 120, 200, 255], 1024)).collect();
    for (k, p) in ps.iter().enumerate() {
        assert_eq!(images.place(p, [1024.0, 1024.0]).expect("place").page, k);
    }
    images.end_frame();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    // Populate secondary glyph atlas page 1 (index 0 in `Target::glyphs`).
    text.begin_frame();
    assert!(text.icon_quad(&TEST_ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&TEST_ICON, 160, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2);

    const W: u32 = 200;
    const H: u32 = 200;
    let vp = [0.0, 0.0, W as f32, H as f32];
    let edge = ScrollFadeBlurEdge { strip_width_px: 24.0, sigma_edge_px: 4.0 };
    // Layer 1 starts at instance index 1 (inside outer translucent Layer 0 at index 0).
    let sfb = LayerScrollFadeBlurDraw::new(
        1,
        vp,
        [ScrollFadeBlurEdge::default(), edge, ScrollFadeBlurEdge::default(), edge],
    )
    .expect("active top and bottom scroll fade blur strips");

    let mut sfb_open = Instance::begin_layer(vp, vp, LayerSpec::default());
    sfb_open.params[3] = LAYER_SCROLL_FADE_BLUR_PARAM;
    sfb_open.uv = pack_u64_f32(sfb.state_hash);

    let mut cutout_open = Instance::begin_layer([60.0, 80.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    cutout_open.radii = [76.0, 96.0, 4.0, 6.0];

    let instances = vec![
        // Layer 0 (outer isolated): translucent ancestor enclosing the blurred scroll viewport.
        Instance::begin_layer(vp, NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        // Layer 1 (ScrollFadeBlur): blurred edge strips + sharp interior drawn into Layer 0.
        sfb_open,
        // Direct interior image (page 0) and secondary glyph atlas page (page 1 -> slot 0).
        image_inst([10.0, 80.0, 32.0, 32.0], 0, [0.0, 0.0, 32.0, 32.0]),
        glyph_inst([10.0, 120.0, 16.0, 16.0], 1),
        // Layer 2 (Inline child inside ScrollFadeBlur): image page 1 draws into Layer 0.
        Instance::begin_layer([40.0, 80.0, 16.0, 16.0], [40.0, 80.0, 56.0, 96.0], LayerSpec::default()),
        image_inst([40.0, 80.0, 16.0, 16.0], 1, [0.0, 0.0, 16.0, 16.0]),
        Instance::end_layer(),
        // Layer 3 (InlineCutout inside ScrollFadeBlur): leaf image page 2 draws into Layer 0.
        cutout_open,
        image_inst([60.0, 80.0, 32.0, 32.0], 2, [0.0, 0.0, 32.0, 32.0]),
        Instance::end_layer(),
        // Layer 4 (nested isolated Render inside ScrollFadeBlur): owns page 3 only.
        Instance::begin_layer([100.0, 80.0, 32.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        image_inst([100.0, 80.0, 32.0, 32.0], 3, [0.0, 0.0, 32.0, 32.0]),
        Instance::end_layer(),
        Instance::end_layer(),
        Instance::end_layer(),
    ];

    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&sfb));
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (W, H));

    let fx = renderer.layers_fx();
    assert!(matches!(fx.planner.dispositions[0], Disposition::Render { .. }), "outer: {:?}", fx.planner.dispositions);
    assert!(matches!(fx.planner.dispositions[1], Disposition::ScrollFadeBlur { .. }), "sfb: {:?}", fx.planner.dispositions);
    assert_eq!(fx.planner.dispositions[2], Disposition::Inline, "inline child: {:?}", fx.planner.dispositions);
    assert!(matches!(fx.planner.dispositions[3], Disposition::InlineCutout(_)), "cutout child: {:?}", fx.planner.dispositions);
    assert!(matches!(fx.planner.dispositions[4], Disposition::Render { .. }), "nested render: {:?}", fx.planner.dispositions);

    let outer = fx.targets[0].as_ref().expect("outer target");
    assert_eq!(outer.needed_images, vec![0, 1, 2], "outer target must record ScrollFadeBlur interior/inline/cutout pages only");
    assert_eq!(outer.images.iter().map(Option::is_some).collect::<Vec<_>>(), vec![true, true, true]);
    assert_eq!(outer.needed_glyphs, vec![0], "outer target must record secondary glyph page drawn inside ScrollFadeBlur");
    assert_eq!(outer.glyphs.iter().map(Option::is_some).collect::<Vec<_>>(), vec![true]);

    let inner = fx.targets[4].as_ref().expect("nested isolated target");
    assert_eq!(inner.needed_images, vec![3]);
    assert_eq!(inner.images.iter().map(Option::is_some).collect::<Vec<_>>(), vec![false, false, false, true]);
    assert!(inner.needed_glyphs.is_empty());

    // Encoding the frame must succeed without tripping `resolve_glyph_bind`'s debug_assert!.
    let target = Offscreen::new(&gpu.device, W, H);
    let mut encoder = gpu.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
    renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
    gpu.queue.submit([encoder.finish()]);
}
