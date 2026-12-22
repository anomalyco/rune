//! GPU upload & readback tests for `Pixels::update_rects`.
use super::*;

#[cfg(not(target_arch = "wasm32"))]
fn lock_image_budget_shared() -> std::sync::RwLockReadGuard<'static, ()> {
    crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared()
}

#[cfg(target_arch = "wasm32")]
fn lock_image_budget_shared() {}

fn filled(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    rgba.repeat((w * h) as usize)
}

fn paint_rect(buf: &mut [u8], width: u32, [rx, ry, rw, rh]: [u32; 4], rgba: [u8; 4]) {
    for y in ry..ry + rh {
        for x in rx..rx + rw {
            let off = ((y * width + x) * 4) as usize;
            buf[off..off + 4].copy_from_slice(&rgba);
        }
    }
}

fn assert_near(out: &[u8], w: u32, x: u32, y: u32, want: [u8; 4], label: &str) {
    let off = ((y * w + x) * 4) as usize;
    let got: [u8; 4] = out[off..off + 4].try_into().unwrap();
    assert!(
        got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2),
        "{label} at ({x}, {y}): got {got:?}, want {want:?}",
    );
}

/// `Pixels::update_rects` uploads only the changed sub-rectangle(s) on GPU (both on a shared
/// shelf page alongside a neighbor and on a standalone >1024-wide framebuffer), preserves
/// untouched regions and neighbors, falls back cleanly on resize and device-loss recovery, and
/// renders identically through `cpu_boot::Scene`.
#[test]
fn pixels_update_rects_uploads_only_dirty_subrects_on_gpu() {
    use crate::pixels::{Backing, ImageAtlas, Pixels};
    use crate::render::cpu_boot::{Scene, Target, paint};

    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut atlas = crate::text::Atlas::new();

    // 1. Shelf-placed 256x256 framebuffer beside a 32x32 neighbor on the same shelf row, plus a
    // standalone 1280x64 framebuffer (the remote-desktop path).
    let neighbor = Pixels::from_rgba(32, 32, filled(32, 32, [30, 210, 60, 255]));
    let mut shelf_fb = filled(256, 256, [20, 40, 200, 255]);
    let shelf_px = Pixels::from_rgba(256, 256, shelf_fb.clone());
    let mut big_fb = filled(1280, 64, [60, 30, 140, 255]);
    let big_px = Pixels::from_rgba(1280, 64, big_fb.clone());

    let mut images = ImageAtlas::default();
    let p_neighbor = images.place(&neighbor, [32.0, 32.0]).unwrap();
    let p_shelf = images.place(&shelf_px, [256.0, 256.0]).unwrap();
    let p_big = images.place(&big_px, [1280.0, 64.0]).unwrap();
    assert_eq!(p_neighbor.page, p_shelf.page);
    assert_ne!(p_big.page, p_shelf.page);
    images.end_frame();

    // Draw shelf_px 1:1 in [0..256, 0..256], neighbor in [256..288, 0..32], and the right half
    // [1024..1280, 0..64] of big_px in [256..512, 32..96] so we sample every region cleanly.
    let target_w = 512u32;
    let target_h = 256u32;
    let target = Offscreen::new(device, target_w, target_h);
    let mk_inst = |rect: [f32; 4], placed: crate::pixels::Placed, uv: [f32; 4]| Instance {
        rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv,
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let insts_for = |ps: crate::pixels::Placed, pn: crate::pixels::Placed, pb: crate::pixels::Placed| {
        [
            mk_inst([0.0, 0.0, 256.0, 256.0], ps, ps.rect.map(|v| v as f32)),
            mk_inst([256.0, 0.0, 32.0, 32.0], pn, pn.rect.map(|v| v as f32)),
            mk_inst(
                [256.0, 32.0, 256.0, 64.0],
                pb,
                [1024.0, 0.0, 256.0, 64.0],
            ),
        ]
    };
    let draw = |r: &mut Renderer, imgs: &mut ImageAtlas, ta: &mut crate::text::Atlas, insts: &[Instance]| -> Vec<u8> {
        r.upload_images(device, queue, imgs);
        r.prepare(device, queue, ta, insts, (target_w, target_h));
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        r.submit(queue, enc);
        target.read(device)
    };

    // Frame 0: initial full upload, switching atlas to Backing::Gpu (0 CPU page bytes).
    let insts = insts_for(p_shelf, p_neighbor, p_big);
    let out0 = draw(&mut renderer, &mut images, &mut atlas, &insts);
    assert_eq!(images.backing(), Backing::Gpu);
    assert_eq!(images.cpu_bytes(), 0);
    assert_near(&out0, target_w, 16, 16, [20, 40, 200, 255], "initial shelf");
    assert_near(&out0, target_w, 272, 16, [30, 210, 60, 255], "initial neighbor");
    assert_near(&out0, target_w, 356, 56, [60, 30, 140, 255], "initial standalone");

    // Frame 1: update two small 16x16 rects on shelf_px and one 16x16 rect on big_px.
    paint_rect(&mut shelf_fb, 256, [32, 48, 16, 16], [230, 40, 30, 255]);
    paint_rect(&mut shelf_fb, 256, [180, 200, 16, 16], [240, 210, 20, 255]);
    shelf_px.update_rects(256, 256, &shelf_fb, &[[32, 48, 16, 16], [180, 200, 16, 16]]);

    paint_rect(&mut big_fb, 1280, [1120, 16, 16, 16], [20, 230, 220, 255]);
    big_px.update_rects(1280, 64, &big_fb, &[[1120, 16, 16, 16]]);

    assert_eq!(images.place(&neighbor, [32.0, 32.0]), Some(p_neighbor));
    assert_eq!(images.place(&shelf_px, [256.0, 256.0]), Some(p_shelf));
    assert_eq!(images.place(&big_px, [1280.0, 64.0]), Some(p_big));
    images.end_frame();

    let stats_before = renderer.uploads.stats();
    renderer.upload_images(device, queue, &mut images);
    let stats_after = renderer.uploads.stats();
    let uploaded_bytes = stats_after.bytes - stats_before.bytes;
    let uploaded_writes = stats_after.writes - stats_before.writes;
    let full_bytes = (256u64 * 256 + 1280 * 64) * 4;
    assert_eq!(uploaded_writes, 3, "expected exactly 3 sub-rect GPU writes");
    assert!(
        uploaded_bytes > 0 && uploaded_bytes <= 3 * 256 * 16,
        "sub-rect uploads should stage <= {} B (not full {} B), got {} B",
        3 * 256 * 16,
        full_bytes,
        uploaded_bytes,
    );
    assert_eq!(images.cpu_bytes(), 0);

    let out1 = draw(&mut renderer, &mut images, &mut atlas, &insts);
    assert_near(&out1, target_w, 40, 56, [230, 40, 30, 255], "shelf dirty rect 1");
    assert_near(&out1, target_w, 188, 208, [240, 210, 20, 255], "shelf dirty rect 2");
    assert_near(&out1, target_w, 16, 16, [20, 40, 200, 255], "shelf untouched pixel");
    assert_near(&out1, target_w, 272, 16, [30, 210, 60, 255], "neighbor untouched");
    assert_near(&out1, target_w, 256 + (1120 - 1024) + 8, 32 + 24, [20, 230, 220, 255], "standalone dirty rect");
    assert_near(&out1, target_w, 256 + 8, 32 + 8, [60, 30, 140, 255], "standalone untouched pixel");

    // Frame 2: simulated device loss / new renderer + invalidate() re-uploads exact patched pixels.
    drop(renderer);
    images.invalidate();
    let mut recovered = Renderer::new(device, OFFSCREEN_FORMAT);
    recovered.attach_gpu(&gpu);
    let out2 = draw(&mut recovered, &mut images, &mut atlas, &insts);
    assert_near(&out2, target_w, 40, 56, [230, 40, 30, 255], "recovered shelf dirty rect 1");
    assert_near(&out2, target_w, 188, 208, [240, 210, 20, 255], "recovered shelf dirty rect 2");
    assert_near(&out2, target_w, 256 + (1120 - 1024) + 8, 32 + 24, [20, 230, 220, 255], "recovered standalone dirty rect");

    // Frame 3: CPU painter (`cpu_boot::Scene`) paints the exact patched pixels on demand.
    let mut cpu_buf = vec![0u8; (target_w * target_h * 4) as usize];
    let scene = Scene::new(&insts, &atlas, &images, (target_w, target_h), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    paint(&scene, &mut Target::new(&mut cpu_buf, target_w, target_h), 1).expect("cpu paint");
    let cpu_at = |x: u32, y: u32| -> [u8; 4] {
        let off = ((y * target_w + x) * 4) as usize;
        [cpu_buf[off + 2], cpu_buf[off + 1], cpu_buf[off], cpu_buf[off + 3]]
    };
    assert_eq!(cpu_at(40, 56), [230, 40, 30, 255]);
    assert_eq!(cpu_at(188, 208), [240, 210, 20, 255]);
    assert_eq!(cpu_at(16, 16), [20, 40, 200, 255]);
    assert_eq!(cpu_at(256 + (1120 - 1024) + 8, 32 + 24), [20, 230, 220, 255]);

    // Frame 4: resize via `update_rects` falls back to full upload and renders exact new frame.
    let resized_fb = filled(128, 128, [180, 90, 220, 255]);
    shelf_px.update_rects(128, 128, &resized_fb, &[[0, 0, 8, 8]]);
    let p_resized = images.place(&shelf_px, [128.0, 128.0]).unwrap();
    images.place(&neighbor, [32.0, 32.0]).unwrap();
    images.place(&big_px, [1280.0, 64.0]).unwrap();
    images.end_frame();
    let insts_resized = insts_for(p_resized, p_neighbor, p_big);
    let out3 = draw(&mut recovered, &mut images, &mut atlas, &insts_resized);
    assert_near(&out3, target_w, 16, 16, [180, 90, 220, 255], "resized full fallback");
    assert_near(&out3, target_w, 200, 200, [180, 90, 220, 255], "resized far corner");
}

/// Image shelf textures include `COPY_SRC` whenever `!rune_gpu::uses_shared_textures(device)`
/// (keeping physical Apple Silicon native Metal in `MTLStorageMode::Shared` without blit encoders,
/// while enabling `COPY_SRC` on Private backends including headless macOS Paravirtual Metal), and
/// growing an existing shelf page preserves previously uploaded slots pixel-exact while staging
/// only the new slot on non-Shared backends.
#[test]
fn image_shelf_growth_copies_existing_rows_on_non_apple_and_omits_copy_src_on_apple() {
    use crate::pixels::{Backing, ImageAtlas, Pixels};
    let _image_lock = lock_image_budget_shared();

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let sample_tex = Renderer::image_texture(device, 64, 64);
    assert_eq!(
        sample_tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
        !rune_gpu::uses_shared_textures(device),
        "image_texture COPY_SRC must match !rune_gpu::uses_shared_textures(device)",
    );

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut atlas = crate::text::Atlas::new();
    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);

    let red = Pixels::from_rgba(64, 64, filled(64, 64, [220, 30, 40, 255]));
    let green = Pixels::from_rgba(64, 64, filled(64, 64, [30, 210, 60, 255]));
    let blue = Pixels::from_rgba(256, 256, filled(256, 256, [40, 90, 230, 255]));

    let p_red = images.place(&red, [64.0, 64.0]).unwrap();
    let p_green = images.place(&green, [64.0, 64.0]).unwrap();
    images.end_frame();
    assert_eq!(images.pages[0].height, crate::pixels::IMAGE_PAGE_START_ROWS);

    let (target_w, target_h) = (256u32, 128u32);
    let target = Offscreen::new(device, target_w, target_h);
    let make_inst = |p: crate::pixels::Placed, rect: [f32; 4]| Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [p.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: p.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let draw = |renderer: &mut Renderer, images: &mut ImageAtlas, atlas: &mut crate::text::Atlas, insts: &[Instance]| {
        renderer.upload_images(device, queue, images);
        renderer.prepare(device, queue, atlas, insts, (target_w, target_h));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        target.read(device)
    };

    let insts0 = [
        make_inst(p_red, [0.0, 0.0, 64.0, 64.0]),
        make_inst(p_green, [64.0, 0.0, 64.0, 64.0]),
    ];
    let out0 = draw(&mut renderer, &mut images, &mut atlas, &insts0);
    assert_near(&out0, target_w, 16, 16, [220, 30, 40, 255], "initial red slot");
    assert_near(&out0, target_w, 80, 16, [30, 210, 60, 255], "initial green slot");

    // Frame 2: placing a 256x256 image grows shelf page 0 from 64 -> 384 rows (128-row step).
    assert_eq!(images.place(&red, [64.0, 64.0]), Some(p_red));
    assert_eq!(images.place(&green, [64.0, 64.0]), Some(p_green));
    let p_blue = images.place(&blue, [256.0, 256.0]).unwrap();
    images.end_frame();
    assert_eq!(p_blue.page, 0);
    assert_eq!(images.pages[0].height, 384);

    let before = renderer.uploads.stats();
    renderer.upload_images(device, queue, &mut images);
    let after = renderer.uploads.stats();
    if !rune_gpu::uses_shared_textures(device) {
        assert_eq!(
            after.writes - before.writes,
            1,
            "non-Shared shelf growth must copy prior rows GPU-to-GPU and upload only the new slot",
        );
    }

    let insts1 = [
        make_inst(p_red, [0.0, 0.0, 64.0, 64.0]),
        make_inst(p_green, [64.0, 0.0, 64.0, 64.0]),
        make_inst(p_blue, [128.0, 0.0, 128.0, 128.0]),
    ];
    renderer.prepare(device, queue, &mut atlas, &insts1, (target_w, target_h));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut enc);
    renderer.submit(queue, enc);
    let out1 = target.read(device);
    assert_near(&out1, target_w, 16, 16, [220, 30, 40, 255], "preserved red slot after grow");
    assert_near(&out1, target_w, 80, 16, [30, 210, 60, 255], "preserved green slot after grow");
    assert_near(&out1, target_w, 160, 32, [40, 90, 230, 255], "new blue slot after grow");
}

/// Crossfading two 640x360 images puts the second on shelf 1 and doubles shelf page 0 to
/// 1024x1024; once the fade ends and the window rests (`Runtime::rest` + `Renderer::give_back`),
/// the atlas compacts the surviving image to shelf 0, shrinks page 0 back to 1024x512, drops the
/// oversized 1024x1024 GPU texture, and renders valid pixels both on an immediate wake redraw
/// (without `rt.frame`) and on subsequent frames.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_crossfade_rest_compacts_later_shelf_shrinks_page_and_renders_valid_uvs() {
    use crate::el::{El, el};
    use crate::pixels::Pixels;
    use crate::runtime::{Cx, Env, Runtime};

    struct State {
        img_a: Pixels,
        img_b: Pixels,
        show_a: bool,
        show_b: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(128.0, 64.0);
        if s.show_a {
            root = root.child(el().size(64.0, 64.0).pixels(&s.img_a));
        }
        if s.show_b {
            root = root.child(el().size(64.0, 64.0).pixels(&s.img_b));
        }
        root
    }

    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::new(&gpu.device, 128, 64);
    let img_a = Pixels::from_rgba(640, 360, filled(640, 360, [220, 30, 40, 255]));
    let img_b = Pixels::from_rgba(640, 360, filled(640, 360, [30, 210, 60, 255]));
    let mut rt = Runtime::new(
        State { img_a, img_b, show_a: true, show_b: false },
        view,
        (128.0, 64.0),
        Env::new(true, 1.0),
    );

    let draw_read = |rt: &mut Runtime<State>, renderer: &mut Renderer| -> Vec<u8> {
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (128, 64));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };

    // Frame 1: A alone sits on shelf 0 of a 1024x384 (1.5 MiB) page.
    let bytes_384 = 1024u64 * 384 * 4;
    let bytes_768 = 1024u64 * 768 * 4;
    rt.frame(0.0);
    let out1 = draw_read(&mut rt, &mut renderer);
    assert_eq!(rt.images.pages[0].height, 384);
    assert_eq!(renderer.image_texture_bytes(), bytes_384);
    assert_near(&out1, 128, 32, 32, [220, 30, 40, 255], "initial red A");

    // Frame 2 (crossfade): A and B both draw; B lands on shelf 1 (y = 360), growing to 1024x768.
    rt.update(|s, tx| {
        s.show_b = true;
        tx.instant();
    });
    rt.frame(0.0);
    let out2 = draw_read(&mut rt, &mut renderer);
    assert_eq!(
        rt.images.pages[0].height,
        768,
        "pages={} page0={}x{} used_rows={} insts={}",
        rt.images.pages.len(),
        rt.images.pages[0].width,
        rt.images.pages[0].height,
        rt.images.page_used_rows(0),
        rt.instances.len(),
    );
    assert_eq!(renderer.image_texture_bytes(), bytes_768);
    assert_near(&out2, 128, 32, 32, [220, 30, 40, 255], "crossfade red A");
    assert_near(&out2, 128, 96, 32, [30, 210, 60, 255], "crossfade green B");

    // Frame 3 (crossfade done): only B shows, still sitting on shelf 1 (y = 360).
    rt.update(|s, tx| {
        s.show_a = false;
        tx.instant();
    });
    rt.frame(0.0);
    let out3 = draw_read(&mut rt, &mut renderer);
    assert_near(&out3, 128, 32, 32, [30, 210, 60, 255], "settled green B before rest");
    let uv_before = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Image))
        .expect("image instance before rest")
        .uv;
    assert_eq!(uv_before[1], 360.0, "B sits on shelf 1 before rest");

    // Visible idle rest compacts B -> y = 0, shrinks page 0 to 384 rows, remaps instance UVs,
    // and prunes the oversized 1024x768 GPU texture.
    rt.rest();
    assert_eq!(rt.images.pages[0].height, 384, "page 0 must shrink back to 384 rows at rest");
    let uv_after = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Image))
        .expect("image instance after rest")
        .uv;
    assert_eq!(uv_after[1], 0.0, "rest must remap existing image instance UVs to compacted shelf 0");
    renderer.give_back(false, &mut rt.text.atlas.resident_caches, &rt.images);
    assert_eq!(renderer.image_texture_count(), 0, "oversized 1024x768 GPU texture pruned at rest");

    // Wake without rt.frame(): recreates a 1024x384 GPU texture and draws exact green pixels.
    let out_wake = draw_read(&mut rt, &mut renderer);
    assert_eq!(renderer.image_texture_count(), 1);
    assert_eq!(renderer.image_texture_bytes(), bytes_384, "wake must allocate 1024x384, not 1024x768");
    assert_near(&out_wake, 128, 32, 32, [30, 210, 60, 255], "wake without rt.frame draws exact green B");

    // Subsequent ordinary frame keeps the 1024x384 texture, valid UVs, and exact green pixels.
    rt.frame(0.0);
    let out_next = draw_read(&mut rt, &mut renderer);
    assert_eq!(rt.images.pages[0].height, 384);
    assert_eq!(renderer.image_texture_bytes(), bytes_384);
    assert_near(&out_next, 128, 32, 32, [30, 210, 60, 255], "next frame after rest draws exact green B");
}

/// When a window with an active `El::retained_layer` rests after a shelf crossfade, at-rest atlas
/// compaction remaps `PresentBridge`'s saved base stream and retained-layer instances in place so a
/// presenter-only recomposition (`sync_retained_present_for_upload` -> `recomposite_from_base`)
/// before the next `build()` never restores stale shelf-1 UVs.
#[cfg(not(target_arch = "wasm32"))]
#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_layer_recomposite_after_atlas_compaction_renders_compacted_uvs() {
    use crate::el::{El, el};
    use crate::pixels::Pixels;
    use crate::present::{PropertyUpdate, RetainedLayerId, RetainedLayerSpec};
    use crate::render::cpu_boot::{Scene, Target, paint};
    use crate::runtime::{Cx, Env, Runtime};
    use rune_motion::Vec2;

    const LAYER_ID: RetainedLayerId = RetainedLayerId(701);

    struct State {
        img_a: Pixels,
        img_b: Pixels,
        img_c: Pixels,
        show_a: bool,
        show_bc: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(192.0, 64.0);
        if s.show_a {
            root = root.child(
                el().key("a")
                    .absolute(0.0, 0.0)
                    .size(64.0, 64.0)
                    .pixels(&s.img_a),
            );
        }
        if s.show_bc {
            root = root
                .child(
                    el().key("b")
                        .absolute(0.0, 0.0)
                        .size(64.0, 64.0)
                        .pixels(&s.img_b),
                )
                .child(
                    el().key("c")
                        .absolute(0.0, 0.0)
                        .size(64.0, 64.0)
                        .pixels(&s.img_c)
                        .retained_layer(
                            RetainedLayerSpec::new(LAYER_ID)
                                .with_translation(Vec2::new(64.0, 0.0)),
                        ),
                );
        }
        root
    }

    let img_a = Pixels::from_rgba(640, 360, filled(640, 360, [220, 30, 40, 255]));
    let img_b = Pixels::from_rgba(400, 360, filled(400, 360, [30, 210, 60, 255]));
    let img_c = Pixels::from_rgba(400, 360, filled(400, 360, [40, 90, 230, 255]));
    let mut rt = Runtime::new(
        State {
            img_a,
            img_b,
            img_c,
            show_a: true,
            show_bc: false,
        },
        view,
        (192.0, 64.0),
        Env::new(true, 1.0),
    );
    let _image_lock = lock_image_budget_shared();
    let mut gpu_ctx = Gpu::test_headless().map(|gpu| {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let target = Offscreen::new(&gpu.device, 192, 64);
        (gpu, renderer, target)
    });

    let draw_gpu = |gpu_ctx: &mut Option<(Gpu, Renderer, Offscreen)>,
                    rt: &mut Runtime<State>|
     -> Option<Vec<u8>> {
        let (gpu, renderer, target) = gpu_ctx.as_mut()?;
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        renderer.prepare(
            &gpu.device,
            &gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            (192, 64),
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        Some(target.read(&gpu.device))
    };

    let draw_cpu = |rt: &Runtime<State>| -> Vec<u8> {
        let mut buf = vec![0u8; 192 * 64 * 4];
        let scene = Scene::new(
            &rt.instances,
            &rt.text.atlas,
            &rt.images,
            (192, 64),
            [0.0, 0.0, 0.0, 1.0],
        )
        .srgb_blend(true);
        paint(&scene, &mut Target::new(&mut buf, 192, 64), 1).expect("cpu paint");
        buf
    };
    let cpu_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let off = ((y * 192 + x) * 4) as usize;
        [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
    };

    // Frame 1: A occupies shelf 0 (640x360), leaving 384 px width (< 400 px).
    rt.frame(0.0);
    let _ = draw_gpu(&mut gpu_ctx, &mut rt);
    assert_eq!(rt.images.pages[0].height, 384);

    // Frame 2: B (base stream) and C (inside retained layer) both land on shelf 1 (y = 360).
    rt.update(|s, tx| {
        s.show_bc = true;
        tx.instant();
    });
    rt.frame(0.0);
    let _ = draw_gpu(&mut gpu_ctx, &mut rt);
    assert_eq!(
        rt.images.pages[0].height,
        768,
        "pages={} page0={}x{} used_rows={} insts={}",
        rt.images.pages.len(),
        rt.images.pages[0].width,
        rt.images.pages[0].height,
        rt.images.page_used_rows(0),
        rt.instances.len(),
    );
    assert!(
        rt.core().has_active_retained_layers(),
        "retained image layer must be active",
    );

    // Frame 3: crossfade finishes; only B and C remain on shelf 1 (y = 360).
    rt.update(|s, tx| {
        s.show_a = false;
        tx.instant();
    });
    rt.frame(0.0);
    let _ = draw_gpu(&mut gpu_ctx, &mut rt);
    let imgs_before: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Image))
        .collect();
    assert_eq!(imgs_before.len(), 2);
    assert!(
        imgs_before.iter().all(|i| i.uv[1] == 360.0),
        "both base and retained images sit on shelf 1 before rest",
    );

    // Idle rest compacts shelf 1 -> shelf 0 (y = 0) and shrinks page 0 back to 384 rows.
    rt.rest();
    assert_eq!(rt.images.pages[0].height, 384);
    assert!(
        !rt.core().has_busy_retained_layers(),
        "remapping saved retained streams at rest must keep the layer idle",
    );
    if let Some((_, renderer, _)) = gpu_ctx.as_mut() {
        renderer.give_back(false, &mut rt.text.atlas.resident_caches, &rt.images);
        assert_eq!(renderer.image_texture_count(), 0);
    }

    // Trigger presenter-only recomposition (`sync_retained_present_for_upload` ->
    // `recomposite_from_base`) BEFORE any `rt.frame()` / `build()`.
    let recomposited = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: LAYER_ID,
        target: Vec2::new(128.0, 0.0),
        spring: None,
    });
    assert!(
        recomposited.is_some(),
        "presenter must emit a recomposited frame",
    );

    let base_img = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Image) && (i.rect[0] - 0.0).abs() < 1e-2)
        .expect("recomposited base KIND_IMAGE");
    let ret_img = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Image) && (i.rect[0] - 128.0).abs() < 1e-2)
        .expect("recomposited retained KIND_IMAGE at translated x=128");
    assert_eq!(
        base_img.uv[1], 0.0,
        "recomposite_from_base must preserve compacted UV on base image",
    );
    assert_eq!(
        ret_img.uv[1], 0.0,
        "recomposite_from_base must preserve compacted UV on retained layer image",
    );

    let cpu_recomp = draw_cpu(&rt);
    assert_eq!(
        cpu_at(&cpu_recomp, 32, 32),
        [30, 210, 60, 255],
        "CPU raster after retained recomposition must render exact green B",
    );
    assert_eq!(
        cpu_at(&cpu_recomp, 160, 32),
        [40, 90, 230, 255],
        "CPU raster after retained recomposition must render exact blue C at x=128",
    );

    if let Some(gpu_recomp) = draw_gpu(&mut gpu_ctx, &mut rt) {
        assert_near(
            &gpu_recomp,
            192,
            32,
            32,
            [30, 210, 60, 255],
            "GPU draw after retained recomposition renders exact green B",
        );
        assert_near(
            &gpu_recomp,
            192,
            160,
            32,
            [40, 90, 230, 255],
            "GPU draw after retained recomposition renders exact blue C at x=128",
        );
    }

    // Subsequent full frame stays consistent at 384 rows with valid compacted UVs.
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.images.pages[0].height, 384);
    let cpu_next = draw_cpu(&rt);
    assert_eq!(cpu_at(&cpu_next, 32, 32), [30, 210, 60, 255]);
    assert_eq!(cpu_at(&cpu_next, 160, 32), [40, 90, 230, 255]);
    if let Some(gpu_next) = draw_gpu(&mut gpu_ctx, &mut rt) {
        assert_near(&gpu_next, 192, 32, 32, [30, 210, 60, 255], "GPU next frame green B");
        assert_near(&gpu_next, 192, 160, 32, [40, 90, 230, 255], "GPU next frame blue C");
    }
}

/// Streaming full-slot `Pixels::set` across 600 back-to-back GPU frames rotates through the
/// shelf `PageTextureRing` (capped at 4 slots) with 0 `wait_idle` GPU stalls, 0 texture
/// creations on frames 4..600, 0 catch-up bytes for full-slot overwrites, and trims idle ring
/// spares cleanly on `prune_images`.
#[test]
fn streaming_pixels_ring_rotates_with_zero_gpu_waits_and_zero_steady_allocations() {
    use crate::pixels::{ImageAtlas, Pixels};
    let _image_lock = lock_image_budget_shared();

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut atlas = crate::text::Atlas::new();
    let target = Offscreen::new(device, 128, 128);
    let px = Pixels::from_rgba(128, 128, filled(128, 128, [10, 20, 30, 255]));
    let mut images = ImageAtlas::default();

    let waits_before = rune_gpu::metal_shared_texture_waits();
    let blits_before = rune_gpu::metal_device_blit_encoders_created(device);
    let mut steady_textures_created = 0u64;
    let mut steady_catchup_bytes = 0u64;
    let mut final_color = [0u8; 4];

    // Pace headless offscreen submissions to `IN_FLIGHT = 3` (matching CAMetalLayer swapchain
    // pacing): frames N-2 and N-1 stay actively in flight while frame N-3 retires cleanly.
    let mut in_flight: std::collections::VecDeque<std::sync::Arc<std::sync::atomic::AtomicBool>> =
        std::collections::VecDeque::new();
    for frame in 0..600u32 {
        if in_flight.len() >= 3 {
            let oldest = in_flight.pop_front().unwrap();
            while !oldest.load(std::sync::atomic::Ordering::Acquire) {
                device.poll(rune_gpu::PollType::Poll).ok();
                std::thread::yield_now();
            }
        }
        let color = [
            ((frame * 3) & 0xFF) as u8,
            ((frame * 7 + 40) & 0xFF) as u8,
            ((frame * 11 + 80) & 0xFF) as u8,
            255,
        ];
        final_color = color;
        px.set(128, 128, filled(128, 128, color));
        let placed = images.place(&px, [128.0, 128.0]).unwrap();
        images.end_frame();
        let inst = Instance {
            rect: [0.0, 0.0, 128.0, 128.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let _reset = rune_render_core::take_image_upload_thread_counters();
        renderer.upload_images(device, queue, &mut images);
        let counters = rune_render_core::take_image_upload_thread_counters();
        if frame >= 4 {
            steady_textures_created += counters.textures_created;
            steady_catchup_bytes += counters.ring_catchup_bytes;
        }
        renderer.prepare(device, queue, &mut atlas, &[inst], (128, 128));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        if frame == 599 {
            target.copy(&mut enc);
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_cb = std::sync::Arc::clone(&done);
        renderer.submit(queue, enc);
        queue.on_submitted_work_done(move || {
            done_cb.store(true, std::sync::atomic::Ordering::Release);
        });
        in_flight.push_back(done);
        assert!(
            renderer.image_texture_count() <= 4,
            "page ring must never grow past 4 slots (frame {frame}, count={})",
            renderer.image_texture_count(),
        );
    }

    let out = target.read(device);
    assert_near(&out, 128, 64, 64, final_color, "frame 599 streamed pixel");

    if rune_gpu::uses_shared_textures(device) {
        assert_eq!(
            rune_gpu::metal_shared_texture_waits() - waits_before,
            0,
            "600 streaming Pixels frames must incur 0 wait_idle GPU stalls"
        );
        assert_eq!(
            steady_textures_created, 0,
            "frames 4..600 must create 0 new textures once the ring warms"
        );
        assert_eq!(
            steady_catchup_bytes, 0,
            "full-slot Pixels::set must copy 0 extra catch-up bytes across ring rotations"
        );
        assert_eq!(
            rune_gpu::metal_device_blit_encoders_created(device) - blits_before,
            1,
            "only the single final Offscreen::copy readback may open an MTLBlitCommandEncoder"
        );
    }

    // Once idle, prune_images drops all spare ring textures down to the 1 active page texture.
    device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    renderer.prune_images(&images);
    assert_eq!(
        renderer.image_texture_count(),
        1,
        "prune_images must trim idle ring spares down to the single active page texture"
    );
}

/// Sub-rectangle `Pixels::update_rects` across back-to-back in-flight frames catches up missed
/// rects directly in unified RAM across ring rotations with 0 GPU waits and exact pixels.
#[test]
fn streaming_pixels_subrect_update_rects_catches_up_across_ring_rotations() {
    use crate::pixels::{ImageAtlas, Pixels};
    let _image_lock = lock_image_budget_shared();

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut atlas = crate::text::Atlas::new();
    let target = Offscreen::new(device, 128, 128);

    let mut fb = filled(128, 128, [20, 20, 20, 255]);
    let px = Pixels::from_rgba(128, 128, fb.clone());
    let mut images = ImageAtlas::default();

    let quadrants: [([u32; 4], [u8; 4]); 4] = [
        ([0, 0, 64, 64], [220, 40, 40, 255]),
        ([64, 0, 64, 64], [40, 210, 60, 255]),
        ([0, 64, 64, 64], [50, 90, 230, 255]),
        ([64, 64, 64, 64], [230, 200, 40, 255]),
    ];

    let waits_before = rune_gpu::metal_shared_texture_waits();
    // Submit initial frame + 4 back-to-back quadrant update_rects frames without polling between.
    for step in 0..=4usize {
        if step > 0 {
            let (rect, color) = quadrants[step - 1];
            paint_rect(&mut fb, 128, rect, color);
            px.update_rects(128, 128, &fb, &[rect]);
        }
        let placed = images.place(&px, [128.0, 128.0]).unwrap();
        images.end_frame();
        let inst = Instance {
            rect: [0.0, 0.0, 128.0, 128.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            fade: [0; 4],
        };
        renderer.upload_images(device, queue, &mut images);
        renderer.prepare(device, queue, &mut atlas, &[inst], (128, 128));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        if step == 4 {
            target.copy(&mut enc);
        }
        renderer.submit(queue, enc);
    }

    let out = target.read(device);
    for (i, ([rx, ry, _, _], color)) in quadrants.iter().enumerate() {
        assert_near(&out, 128, rx + 32, ry + 32, *color, &format!("quadrant {i}"));
    }
    if rune_gpu::uses_shared_textures(device) {
        assert_eq!(
            rune_gpu::metal_shared_texture_waits() - waits_before,
            0,
            "sub-rect update_rects across ring rotations must incur 0 GPU waits"
        );
    }
}

/// Dropping an unsubmitted encoder increments `staging.lost()`; the subsequent `upload_images`
/// call with the same `images.pages.len()` (`old_len == new_len`) must clear `self.images` and
/// `mip_levels` alongside `keys`/`page_kinds`/`page_rings`, resize all parallel slots cleanly,
/// and re-upload exact pixels without panicking out-of-bounds at `keys[index]`.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn upload_images_recovers_after_staging_loss_without_oob_panic() {
    use crate::pixels::{Backing, ImageAtlas, Pixels};
    let _image_lock = lock_image_budget_shared();

    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut atlas = crate::text::Atlas::new();
    let target = Offscreen::new(device, 64, 64);

    let red = [220u8, 40, 50, 255];
    let px = Pixels::from_rgba(64, 64, filled(64, 64, red));
    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let placed = images.place(&px, [64.0, 64.0]).expect("places red image");
    images.end_frame();
    let inst = Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };

    // Frame 1: upload and flush into an encoder, then drop the encoder unsubmitted so staging.lost() increments.
    renderer.upload_images(device, queue, &mut images);
    renderer.prepare(device, queue, &mut atlas, &[inst], (64, 64));
    let mut enc_dropped = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_dropped, &target.view, [0.0, 0.0, 0.0, 1.0]);
    let lost_before = renderer.uploads.staging(device, queue).lost();
    drop(enc_dropped);
    assert!(
        renderer.uploads.staging(device, queue).lost() > lost_before,
        "dropping unsubmitted encoder must increment staging.lost()"
    );

    // Frame 2: same page count (old_len == new_len == 1) must recover without OOB panic at keys[0].
    renderer.upload_images(device, queue, &mut images);
    renderer.prepare(device, queue, &mut atlas, &[inst], (64, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut enc);
    renderer.submit(queue, enc);
    let out = target.read(device);
    assert_near(&out, 64, 32, 32, red, "recovered image after staging loss");
}
