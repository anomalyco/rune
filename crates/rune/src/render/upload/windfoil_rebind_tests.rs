//! Windfoil lazy-adoption single binding sweep and glyph atlas rebind tests.
//!
//! Verifies output correctness and `Layers::binding_generation` transitions across:
//! - direct `Renderer::select` vs lazy `prepare` Windfoil adoption (one binding sweep, plus
//!   independent later `upload_outlines` growth),
//! - refused adoption (`Uber::Unavailable`),
//! - multiple glyph atlas pages (existing secondary pages upgraded in place and truncated pages),
//! - page-0 growth-only (Classic and already-Windfoil),
//! - first draw with grown page 0 and overflow page 1,
//! - already-armed GPU pose (`arm_pose_ui`, `prepare_inner_for_pose_arm`, and `prepare_ui`), and
//! - device-loss / staging-loss recovery.

use super::*;
#[cfg(feature = "icons")]
use crate::Icon;
#[cfg(feature = "icons")]
use crate::pixels::Pixels;
use crate::text::outline::{OutlineStore, Support, WIDTH};
#[cfg(feature = "icons")]
use crate::text::{GlyphQuad, TextSystem};
use rune_present::{
    FrameId, LayerContentKey, POSE_MAX_CHROME_QUADS, PoseChromeQuad, PosePlan, RetainedLayerId,
};

const SIZE: (u32, u32) = (64, 64);

#[cfg(feature = "icons")]
const ICON: Icon = Icon {
    name: "box",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

fn outlines(rows: usize) -> OutlineStore {
    OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize * rows])
}

fn solid_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn isolated_group(bounds: [f32; 4], children: &[Instance]) -> Vec<Instance> {
    let mut out = Vec::with_capacity(children.len() + 2);
    out.push(Instance::begin_layer(
        bounds,
        NO_CLIP,
        LayerSpec {
            opacity: 0.5,
            ..Default::default()
        },
    ));
    out.extend_from_slice(children);
    out.push(Instance::end_layer());
    out
}

#[cfg(feature = "icons")]
fn glyph_from_quad(q: &GlyphQuad, fill: [f32; 4]) -> Instance {
    let [ux, uy] = q.atlas_uv();
    Instance {
        rect: q.rect,
        radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, q.atlas_page() as f32, 1.0],
        uv: [ux, uy, 0.0, 0.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[cfg(feature = "icons")]
fn image_inst(rect: [f32; 4], page: usize, uv: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [page as f32, KIND_IMAGE, 0.0, 1.0],
        uv,
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[cfg(feature = "icons")]
fn read_page(device: &rune_gpu::Device, queue: &rune_gpu::Queue, texture: &rune_gpu::Texture) -> Vec<u8> {
    let rows = texture.height();
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("atlas readback"),
        size: u64::from(ATLAS_SIZE) * u64::from(rows),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_SIZE),
                rows_per_image: Some(rows),
            },
        },
        rune_gpu::Extent3d {
            width: ATLAS_SIZE,
            height: rows,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("poll");
    let out = slice.get_mapped_range().expect("mapped").to_vec();
    buffer.unmap();
    out
}

#[cfg(feature = "icons")]
fn assert_page_matches(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    texture: &rune_gpu::Texture,
    atlas: &Atlas,
    page: usize,
    what: &str,
) {
    let rows = atlas.page_rows(page) as usize * ATLAS_SIZE as usize;
    let gpu = read_page(device, queue, texture);
    let cpu = atlas.read_page_alpha(page);
    assert!(
        gpu[..rows] == cpu[..rows],
        "{what}: page {page}'s texels differ from its reconstructed page",
    );
}

fn render_offscreen(
    gpu: &Gpu,
    renderer: &Renderer,
    target: &Offscreen,
    clear: [f32; 4],
) -> Option<Vec<u8>> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    let readback = gpu.backend() != rune_gpu::Backend::Noop;
    if readback {
        target.copy(&mut enc);
    }
    renderer.submit(&gpu.queue, enc);
    readback.then(|| target.read(&gpu.device))
}

fn pixel_at(px: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * width + x) * 4) as usize;
    px[off..off + 4].try_into().unwrap()
}

fn test_pose_plan(projection: [f32; 4]) -> PosePlan {
    PosePlan {
        encoded_frame_id: FrameId(1),
        layer_id: RetainedLayerId(1),
        content_key: LayerContentKey(1),
        prefix_end: 1,
        retained_start: 1,
        retained_end: 2,
        total_instances: 3,
        projection,
        scissor_px: [0, 12, SIZE.0, 40],
        chrome_count: 0,
        chrome: [PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS],
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        fade_count: 0,
        fade_quads: PosePlan::ZERO_FADE_QUADS,
        rows_scissor_top_px: 0,
    }
}

/// Direct `Renderer::select` keeps its immediate-rebind contract, while lazy Windfoil adoption in
/// `prepare` runs exactly one binding sweep (even when zero glyph rows upload) and a subsequent
/// independent outline texture growth may rebind again.
#[test]
fn windfoil_lazy_adoption_runs_single_binding_sweep_and_preserves_direct_select() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let layer = isolated_group(
        [4.0, 4.0, 40.0, 40.0],
        &[solid_rect([8.0, 8.0, 24.0, 24.0], [1.0, 0.25, 0.25, 1.0])],
    );

    // 1. Direct `Renderer::select` still adopts and rebinds once immediately.
    let mut direct = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut direct_atlas = Atlas::new();
    direct.prepare(device, queue, &mut direct_atlas, &layer, SIZE);
    assert_eq!(direct.layers.binding_generation(), 0);
    let binds_before = direct.layers_fx().binds;
    assert!(direct.select(device, variant::Event::OutlinesWanted));
    assert!(direct.uber.outlines().is_some());
    assert_eq!(
        direct.layers.binding_generation(),
        1,
        "direct Renderer::select must rebind once",
    );
    assert_eq!(
        direct.layers_fx().binds,
        binds_before + 1,
        "direct Renderer::select must rebind live target once",
    );
    assert!(
        !direct.select(device, variant::Event::OutlinesWanted),
        "second direct select on Windfoil is a no-op",
    );
    assert_eq!(direct.layers.binding_generation(), 1);
    assert_eq!(direct.layers_fx().binds, binds_before + 1);

    // 2. Lazy adoption inside `prepare` replaces pages first and runs one binding sweep,
    //    preserving invalidation (`atlas_content_gen`) even when zero glyph rows upload.
    let mut renderer = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    renderer.prepare(device, queue, &mut atlas, &layer, SIZE);
    assert!(renderer.uber.outlines().is_none());
    assert!(
        !renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
    );
    let gen_before = renderer.layers.binding_generation();
    let binds_before = renderer.layers_fx().binds;
    let atlas_gen_before = renderer.layers.atlas_content_gen;

    atlas.outlines = outlines(1);
    renderer.prepare(device, queue, &mut atlas, &layer, SIZE);
    assert!(renderer.uber.outlines().is_some());
    assert_eq!(
        renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        !renderer.core.uses_cpu_atlas_fills(),
    );
    assert_eq!(atlas.outlines.support(), Support::Drawn);
    assert_eq!(
        renderer.layers.binding_generation(),
        gen_before + 1,
        "lazy Windfoil adoption must run one binding sweep, not two",
    );
    assert_eq!(
        renderer.layers_fx().binds,
        binds_before + 1,
        "live layer target must rebind once during Windfoil adoption",
    );
    assert!(
        renderer.layers.atlas_content_gen > atlas_gen_before,
        "adoption must bump atlas_content_gen even when zero glyph rows upload",
    );

    let target = Offscreen::new(device, SIZE.0, SIZE.1);
    if let Some(px) = render_offscreen(&gpu, &renderer, &target, [0.0, 0.0, 0.0, 1.0]) {
        let mid = pixel_at(&px, SIZE.0, 16, 16);
        assert!(
            mid[0] > 100 && mid[3] == 255,
            "layer drew cleanly after adoption: {mid:?}"
        );
    }

    // 3. An independent later `upload_outlines` growth legitimately rebinds once more.
    let gen_after_adopt = renderer.layers.binding_generation();
    let binds_after_adopt = renderer.layers_fx().binds;
    atlas.outlines = outlines(outlines::MIN_ROWS as usize * 2);
    renderer.prepare(device, queue, &mut atlas, &layer, SIZE);
    assert_eq!(
        renderer.layers.binding_generation(),
        gen_after_adopt + 1,
        "subsequent outline texture growth legitimately rebinds once",
    );
    assert_eq!(renderer.layers_fx().binds, binds_after_adopt + 1);
    let grown_rows = renderer
        .uber
        .outlines()
        .expect("windfoil outlines")
        .height();
    assert!(grown_rows >= outlines::MIN_ROWS * 2);
    assert_eq!(
        renderer.layers_fx().targets[0]
            .as_ref()
            .expect("live target")
            .outline_rows,
        grown_rows,
    );
}

/// Refused Windfoil adoption leaves the renderer Classic (`Unavailable`), skips rebinding and page
/// replacement, keeps Classic glyph output intact, and stays idle on subsequent frames.
#[cfg(feature = "icons")]
#[test]
fn windfoil_refused_adoption_skips_rebind_and_keeps_classic_output() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    text.begin_frame();
    let quad = text.icon_quad(&ICON, 24, [8.0, 8.0]).expect("icon quad");
    let glyph = glyph_from_quad(&quad, [1.0, 1.0, 1.0, 1.0]);
    let scene = isolated_group([0.0, 0.0, 48.0, 48.0], &[glyph]);

    renderer.prepare(device, queue, &mut text.atlas, &scene, SIZE);
    let gen_before = renderer.layers.binding_generation();
    let binds_before = renderer.layers_fx().binds;

    text.atlas.outlines = outlines(1);
    shader_check::with_windfoil_shader_refused(true, || {
        renderer.prepare(device, queue, &mut text.atlas, &scene, SIZE);
    });
    assert_eq!(renderer.uber_shader(), "unavailable");
    assert!(renderer.uber.outlines().is_none());
    assert_eq!(text.atlas.outlines.support(), Support::Unavailable);
    assert!(
        !renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
    );
    assert_eq!(
        renderer.layers.binding_generation(),
        gen_before,
        "refused adoption must not bump binding_generation",
    );
    assert_eq!(
        renderer.layers_fx().binds, binds_before,
        "refused adoption must not rebind targets",
    );

    let target = Offscreen::new(device, SIZE.0, SIZE.1);
    if let Some(px) = render_offscreen(&gpu, &renderer, &target, [0.0, 0.0, 0.0, 1.0]) {
        let ink = pixel_at(&px, SIZE.0, 20, 20);
        assert!(
            ink[0] > 80 && ink[1] > 80 && ink[2] > 80,
            "Classic icon still rendered: {ink:?}"
        );
    }

    // Subsequent frame with outlines still present stays Unavailable with zero rebinds.
    renderer.prepare(device, queue, &mut text.atlas, &scene, SIZE);
    assert_eq!(renderer.uber_shader(), "unavailable");
    assert_eq!(renderer.layers.binding_generation(), gen_before);
    assert_eq!(renderer.layers_fx().binds, binds_before);
}

/// Multi-page Windfoil adoption replaces existing pages (and prunes any shrunk overflow pages)
/// before running a single binding sweep, bumps secondary glyph versions, preserves exact GPU
/// texels across all pages, and drops stale glyph bindings on parked spares.
#[cfg(feature = "icons")]
#[test]
fn windfoil_adoption_with_multiple_pages_rebinds_once_and_preserves_texels() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    let mut images = ImageAtlas::default();

    let img = Pixels::from_rgba(16, 16, [40, 200, 90, 255].repeat(16 * 16));
    let placed = images.place(&img, [16.0, 16.0]).expect("place image");
    images.end_frame();
    renderer.upload_images(device, queue, &mut images);

    text.begin_frame();
    let q0 = text
        .icon_quad(&ICON, 1000, [0.0, 0.0])
        .expect("page 0 icon");
    let q1 = text
        .icon_quad(&ICON, 1042, [0.0, 0.0])
        .expect("page 1 icon");
    assert_eq!(q0.atlas_page(), 0);
    assert_eq!(q1.atlas_page(), 1);
    assert_eq!(text.atlas.page_count(), 2);

    let scene = isolated_group(
        [0.0, 0.0, 64.0, 64.0],
        &[
            image_inst(
                [0.0, 0.0, 16.0, 16.0],
                placed.page,
                placed.rect.map(|v| v as f32),
            ),
            glyph_from_quad(
                &GlyphQuad {
                    rect: [16.0, 0.0, 16.0, 16.0],
                    ..q0
                },
                [1.0, 1.0, 1.0, 1.0],
            ),
            glyph_from_quad(
                &GlyphQuad {
                    rect: [32.0, 0.0, 16.0, 16.0],
                    ..q1
                },
                [1.0, 1.0, 1.0, 1.0],
            ),
        ],
    );
    renderer.prepare(device, queue, &mut text.atlas, &scene, SIZE);
    assert_eq!(renderer.atlas_pages.len(), 1);
    assert!(
        !renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
    );
    assert!(
        !renderer.atlas_pages[0]
            .0
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
    );
    let gen_before = renderer.layers.binding_generation();
    let binds_before = renderer.layers_fx().binds;
    let ver1_before = renderer
        .layers
        .page_bindings
        .glyph_version(0)
        .expect("page 1 version");

    text.atlas.outlines = outlines(1);
    renderer.prepare(device, queue, &mut text.atlas, &scene, SIZE);
    assert_eq!(
        renderer.layers.binding_generation(),
        gen_before + 1,
        "multi-page adoption must run one binding sweep",
    );
    assert_eq!(renderer.layers_fx().binds, binds_before + 1);
    assert_eq!(
        renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        !renderer.core.uses_cpu_atlas_fills(),
    );
    assert_eq!(
        renderer.atlas_pages[0]
            .0
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        !renderer.core.uses_cpu_atlas_fills(),
    );
    let ver1_after = renderer
        .layers
        .page_bindings
        .glyph_version(0)
        .expect("bumped page 1 version");
    assert!(
        ver1_after > ver1_before,
        "secondary glyph page version must bump on upgrade"
    );

    let target = Offscreen::new(device, SIZE.0, SIZE.1);
    if let Some(px) = render_offscreen(&gpu, &renderer, &target, [0.0, 0.0, 0.0, 1.0]) {
        assert_page_matches(
            device,
            queue,
            &renderer.atlas,
            &text.atlas,
            0,
            "multi-page adoption page 0",
        );
        assert_page_matches(
            device,
            queue,
            &renderer.atlas_pages[0].0,
            &text.atlas,
            1,
            "multi-page adoption page 1",
        );
        let img_px = pixel_at(&px, SIZE.0, 8, 8);
        assert!(
            img_px[1] > 60,
            "image page stayed valid inside layer after adoption: {img_px:?}"
        );
    }

    // Shrinking overflow pages on the same frame as Windfoil adoption truncates dead pages before
    // binding, runs one binding sweep, and prunes stale glyph slots on parked spare targets.
    let mut shrink_r = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut shrink_text = TextSystem::default();
    shrink_text.begin_frame();
    let sq0 = shrink_text.icon_quad(&ICON, 1030, [0.0, 0.0]).expect("p0");
    let sq1 = shrink_text.icon_quad(&ICON, 1042, [0.0, 0.0]).expect("p1");
    let shrink_layer = isolated_group(
        [0.0, 0.0, 64.0, 64.0],
        &[
            glyph_from_quad(&sq0, [1.0; 4]),
            glyph_from_quad(&sq1, [1.0; 4]),
        ],
    );
    shrink_r.prepare(device, queue, &mut shrink_text.atlas, &shrink_layer, SIZE);
    assert_eq!(shrink_r.atlas_pages.len(), 1);
    // Park the layer target in spares while it still holds a page-1 binding.
    shrink_r.prepare(device, queue, &mut shrink_text.atlas, &[], SIZE);
    assert_eq!(shrink_r.layers_fx().spare.len(), 1);
    let shrink_gen_before = shrink_r.layers.binding_generation();

    shrink_text.release_masks_keeping_backing();
    assert_eq!(shrink_text.atlas.page_count(), 1);
    shrink_text.atlas.outlines = outlines(1);
    shrink_r.prepare(device, queue, &mut shrink_text.atlas, &[], SIZE);
    assert_eq!(
        shrink_r.atlas.height(),
        ATLAS_PAGE0_START_ROWS,
        "emptied page 0 shrinks directly to ATLAS_PAGE0_START_ROWS during adoption",
    );
    assert!(
        shrink_r.atlas_pages.is_empty(),
        "shrunk overflow page dropped before rebinding"
    );
    assert_eq!(
        shrink_r.layers.binding_generation(),
        shrink_gen_before + 1,
        "shrink + Windfoil adoption must still run one binding sweep",
    );
    assert!(
        shrink_r.layers_fx().spare[0].glyphs.is_empty()
            && shrink_r.layers_fx().spare[0].bound_glyphs.is_empty(),
        "stale secondary glyph bindings on parked spare target must be pruned",
    );
}

/// Page-0 growth without Windfoil adoption (both Classic and already-Windfoil) rebinds once and
/// resends page 0's texels cleanly without touching secondary pages.
#[cfg(feature = "icons")]
#[test]
fn page_zero_growth_only_rebinds_once_for_classic_and_windfoil() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);

    // 1. Classic growth-only (ATLAS_PAGE0_START_ROWS -> *2, no outlines).
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    let mut classic = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    classic.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(classic.atlas.height(), ATLAS_PAGE0_START_ROWS);
    let gen_before = classic.layers.binding_generation();

    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    classic.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(classic.uber.outlines().is_none());
    assert!(
        !classic
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
    );
    assert_eq!(classic.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    assert_eq!(
        classic.layers.binding_generation(),
        gen_before + 1,
        "Classic page-0 growth must rebind once",
    );

    // 2. Already-Windfoil growth-only (1024 -> 2048 rows, page 1 untouched).
    let mut wf = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut wf_text = TextSystem::default();
    wf_text.atlas.outlines = outlines(1);
    wf_text.begin_frame();
    assert!(wf_text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    assert!(wf_text.icon_quad(&ICON, 1042, [0.0, 0.0]).is_some());
    wf.prepare(device, queue, &mut wf_text.atlas, &[], SIZE);
    assert_eq!(wf.atlas.height(), 1024);
    assert_eq!(wf.atlas_pages.len(), 1);
    let wf_gen_before = wf.layers.binding_generation();

    wf_text.begin_frame();
    assert!(wf_text.icon_quad(&ICON, 1044, [0.0, 0.0]).is_some());
    wf.prepare(device, queue, &mut wf_text.atlas, &[], SIZE);
    assert_eq!(wf.atlas.height(), 2048);
    assert_eq!(
        wf.layers.binding_generation(),
        wf_gen_before + 1,
        "Windfoil page-0 growth must rebind once",
    );
    wf.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(
            device,
            queue,
            &wf.atlas,
            &wf_text.atlas,
            0,
            "Windfoil page-0 growth",
        );
        assert_page_matches(
            device,
            queue,
            &wf.atlas_pages[0].0,
            &wf_text.atlas,
            1,
            "Windfoil page 1 untouched",
        );
    }
}

/// First draw on a fresh Classic renderer with outlines, page 0 past `ATLAS_START_ROWS`, and an
/// overflow page 1 allocates final page sizes and runs a single binding sweep (`0 -> 1`).
#[cfg(feature = "icons")]
#[test]
fn first_draw_windfoil_adoption_with_grown_page_zero_and_overflow_rebinds_once() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = TextSystem::default();
    text.atlas.outlines = outlines(1);
    text.begin_frame();
    let q_small = text
        .icon_quad(&ICON, 24, [4.0, 4.0])
        .expect("small page 0 icon");
    assert!(text.icon_quad(&ICON, 1030, [0.0, 0.0]).is_some());
    let q_overflow = text
        .icon_quad(&ICON, 1042, [0.0, 0.0])
        .expect("overflow page 1 icon");
    assert_eq!(q_small.atlas_page(), 0);
    assert_eq!(q_overflow.atlas_page(), 1);
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    assert_eq!(text.atlas.page_count(), 2);

    let mut renderer = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let instances = [glyph_from_quad(&q_small, [1.0, 1.0, 1.0, 1.0])];
    renderer.prepare(device, queue, &mut text.atlas, &instances, SIZE);
    assert_eq!(
        renderer.layers.binding_generation(),
        1,
        "first draw Windfoil adoption with grown page 0 + overflow must transition 0 -> 1",
    );
    assert!(renderer.atlas.height() >= text.atlas.page_rows(0));
    assert_eq!(
        renderer
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        !renderer.core.uses_cpu_atlas_fills(),
    );
    assert_eq!(renderer.atlas_pages.len(), 1);
    assert_eq!(
        renderer.atlas_pages[0]
            .0
            .usage()
            .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        !renderer.core.uses_cpu_atlas_fills(),
    );

    let target = Offscreen::new(device, SIZE.0, SIZE.1);
    if let Some(px) = render_offscreen(&gpu, &renderer, &target, [0.0, 0.0, 0.0, 1.0]) {
        assert_page_matches(
            device,
            queue,
            &renderer.atlas,
            &text.atlas,
            0,
            "first draw page 0",
        );
        assert_page_matches(
            device,
            queue,
            &renderer.atlas_pages[0].0,
            &text.atlas,
            1,
            "first draw page 1",
        );
        let ink = pixel_at(&px, SIZE.0, 16, 16);
        assert!(
            ink[0] > 200 && ink[1] > 200 && ink[2] > 200,
            "first draw glyph rendered: {ink:?}"
        );
    }
}

/// An already-armed GPU pose disarms cleanly, discards any stale CPU shadow (`forget_instances`)
/// before diffing, transitions `binding_generation` once during Windfoil adoption, and produces
/// valid output for both pose re-arm and full-frame `prepare_ui` fallback.
#[test]
fn already_armed_pose_disarms_forgets_shadow_and_rearms_cleanly_on_windfoil_adoption() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let prefix = [solid_rect([0.0, 0.0, 64.0, 12.0], [0.1, 0.2, 0.3, 1.0])];
    let retained = [solid_rect([8.0, 16.0, 24.0, 20.0], [0.9, 0.2, 0.1, 1.0])];
    let suffix = [solid_rect([40.0, 44.0, 16.0, 12.0], [0.2, 0.8, 0.3, 1.0])];
    let plan = test_pose_plan([0.0, -4.0, 0.0, 0.0]);
    let all = [prefix[0], retained[0], suffix[0]];

    // 1. Re-arming via `arm_pose_ui` when outlines arrive upgrades to Windfoil with one binding
    //    sweep, updates pose epochs, and draws the translated retained quad cleanly.
    let mut renderer = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    assert!(renderer.arm_pose_ui(
        device, queue, &mut atlas, &prefix, &retained, &suffix, SIZE, plan
    ));
    assert!(renderer.is_pose_armed());
    let (atlas_ep_before, bind_ep_before) = renderer.pose_epochs();

    atlas.outlines = outlines(1);
    assert!(renderer.arm_pose_ui(
        device, queue, &mut atlas, &prefix, &retained, &suffix, SIZE, plan
    ));
    assert!(renderer.uber.outlines().is_some());
    assert!(renderer.is_pose_armed());
    let (atlas_ep_after, bind_ep_after) = renderer.pose_epochs();
    assert!(atlas_ep_after > atlas_ep_before);
    assert_eq!(
        bind_ep_after,
        bind_ep_before + 1,
        "Windfoil adoption during arm_pose_ui must bump binding_generation once",
    );
    let target = Offscreen::new(device, SIZE.0, SIZE.1);
    let mut enc = device.create_command_encoder(&Default::default());
    assert!(renderer.draw_pose_only(
        device,
        queue,
        &mut enc,
        &target.view,
        [0.0, 0.0, 0.0, 1.0],
        plan
    ));
    let readback = gpu.backend() != rune_gpu::Backend::Noop;
    if readback {
        target.copy(&mut enc);
    }
    renderer.submit(queue, enc);
    if readback {
        let px = target.read(device);
        // Retained rect y=16..36 shifted by -projection.y = +4 -> y=20..40.
        let hit = pixel_at(&px, SIZE.0, 20, 28);
        let miss = pixel_at(&px, SIZE.0, 20, 17);
        assert!(
            hit[0] > 180 && hit[2] < 60,
            "translated retained quad drew cleanly: {hit:?}"
        );
        assert!(
            miss[0] < 10 && miss[1] < 10 && miss[2] < 10,
            "pre-shift strip stayed clear: {miss:?}"
        );
    }

    // 2. Direct `prepare_inner_for_pose_arm` while pose is armed must disarm via `rebind_all` and
    //    bump `buffer_gen` (`forget_instances`) before diffing, with one binding sweep.
    let mut direct_arm = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut direct_atlas = Atlas::new();
    assert!(direct_arm.arm_pose_ui(
        device,
        queue,
        &mut direct_atlas,
        &prefix,
        &retained,
        &suffix,
        SIZE,
        plan
    ));
    assert!(direct_arm.is_pose_armed());
    let gen_before = direct_arm.layers.binding_generation();
    let buf_gen_before = direct_arm.uploads.buffer_gen;

    direct_atlas.outlines = outlines(1);
    let _ =
        direct_arm.prepare_inner_for_pose_arm(device, queue, &mut direct_atlas, &all, SIZE, false);
    assert!(direct_arm.uber.outlines().is_some());
    assert!(
        !direct_arm.is_pose_armed(),
        "rebind_all inside adoption must disarm stale Classic pose"
    );
    assert!(!direct_arm.can_execute_pose_plan(&plan));
    assert!(
        direct_arm.uploads.buffer_gen > buf_gen_before,
        "disarm_pose during adoption must forget stale instance baseline before diffing",
    );
    assert_eq!(direct_arm.layers.binding_generation(), gen_before + 1);

    // 3. Standard `prepare_ui` while Classic pose is armed disarms pose, upgrades with one binding
    //    sweep, and renders valid full-frame output.
    let mut ui_r = Renderer::new_classic(device, OFFSCREEN_FORMAT);
    let mut ui_atlas = Atlas::new();
    assert!(ui_r.arm_pose_ui(
        device,
        queue,
        &mut ui_atlas,
        &prefix,
        &retained,
        &suffix,
        SIZE,
        plan
    ));
    let ui_gen_before = ui_r.layers.binding_generation();

    ui_atlas.outlines = outlines(1);
    ui_r.prepare_ui(device, queue, &mut ui_atlas, &all, SIZE);
    assert!(ui_r.uber.outlines().is_some());
    assert!(!ui_r.is_pose_armed());
    assert!(!ui_r.can_execute_pose_plan(&plan));
    assert_eq!(ui_r.layers.binding_generation(), ui_gen_before + 1);
    if let Some(px_ui) = render_offscreen(&gpu, &ui_r, &target, [0.0, 0.0, 0.0, 1.0]) {
        let hit = pixel_at(&px_ui, SIZE.0, 20, 20);
        assert!(
            hit[0] > 180 && hit[2] < 60,
            "full-frame prepare_ui rendered cleanly: {hit:?}"
        );
    }
}

/// Dropped-staging `resend_uploads` and host device-loss recovery preserve a single Windfoil
/// binding sweep and restore exact atlas texels and rendered output.
#[cfg(feature = "icons")]
#[test]
fn device_loss_and_staging_loss_recovery_preserve_single_windfoil_rebind() {
    let Some(gpu1) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut text = TextSystem::default();
    text.begin_frame();
    let quad = text.icon_quad(&ICON, 24, [8.0, 8.0]).expect("icon");
    let glyph = glyph_from_quad(&quad, [1.0, 1.0, 1.0, 1.0]);

    // 1. Classic renderer loses staged writes (`resend_uploads`) and adopts Windfoil on the same
    //    frame: one binding sweep, icon texels survive intact.
    let mut renderer1 = Renderer::new_classic(&gpu1.device, OFFSCREEN_FORMAT);
    renderer1.attach_gpu(&gpu1);
    renderer1.prepare(&gpu1.device, &gpu1.queue, &mut text.atlas, &[glyph], SIZE);
    let gen_before = renderer1.layers.binding_generation();

    renderer1.resend_uploads(&mut text.atlas);
    text.atlas.outlines = outlines(1);
    renderer1.prepare(&gpu1.device, &gpu1.queue, &mut text.atlas, &[glyph], SIZE);
    assert!(renderer1.uber.outlines().is_some());
    assert_eq!(
        renderer1.layers.binding_generation(),
        gen_before + 1,
        "resend_uploads + Windfoil adoption must run one binding sweep",
    );
    renderer1.submit_uploads();
    if gpu1.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(
            &gpu1.device,
            &gpu1.queue,
            &renderer1.atlas,
            &text.atlas,
            0,
            "after resend_uploads + adoption",
        );
    }

    // 2. Host device loss marks the renderer lost; a lost Classic renderer still handles adoption
    //    cleanly (single binding sweep, no cache pollution, no panic), and a recovered fresh device
    //    + renderer after `atlas.invalidate()` restores byte-exact texels in one sweep.
    let mut lost_classic = Renderer::new_classic(&gpu1.device, OFFSCREEN_FORMAT);
    lost_classic.attach_gpu(&gpu1);
    gpu1.mark_lost();
    assert!(renderer1.device_lost());
    assert!(lost_classic.device_lost());

    let mut lost_atlas = Atlas::new();
    lost_atlas.outlines = outlines(1);
    lost_classic.prepare(&gpu1.device, &gpu1.queue, &mut lost_atlas, &[], SIZE);
    assert!(lost_classic.uber.outlines().is_some());
    assert_eq!(lost_classic.layers.binding_generation(), 1);
    drop(lost_classic);
    drop(renderer1);
    drop(gpu1);

    let Some(gpu2) = Gpu::test_headless_or_noop() else {
        return;
    };
    text.atlas.invalidate();
    if !text.atlas.outlines.has_records() {
        text.atlas.outlines = outlines(1);
    }
    let mut recovered = Renderer::new_classic(&gpu2.device, OFFSCREEN_FORMAT);
    recovered.attach_gpu(&gpu2);
    recovered.prepare(&gpu2.device, &gpu2.queue, &mut text.atlas, &[glyph], SIZE);
    assert!(recovered.uber.outlines().is_some());
    assert_eq!(
        recovered.layers.binding_generation(),
        1,
        "recovered Classic renderer adopts Windfoil in one binding sweep",
    );
    let target = Offscreen::new(&gpu2.device, SIZE.0, SIZE.1);
    if let Some(px) = render_offscreen(&gpu2, &recovered, &target, [0.0, 0.0, 0.0, 1.0]) {
        assert_page_matches(
            &gpu2.device,
            &gpu2.queue,
            &recovered.atlas,
            &text.atlas,
            0,
            "recovered page 0",
        );
        let ink = pixel_at(&px, SIZE.0, 20, 20);
        assert!(
            ink[0] > 200 && ink[1] > 200 && ink[2] > 200,
            "recovered glyph rendered: {ink:?}"
        );
    }
}
