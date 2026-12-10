//! GPU upload & readback tests for `Pixels::update_rects`.
use super::*;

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

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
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

/// Image shelf textures include `COPY_SRC` only on non-Apple targets (keeping Apple Silicon native
/// Metal in `MTLStorageMode::Shared` without blit encoders), and growing an existing shelf page
/// preserves previously uploaded slots pixel-exact while staging only the new slot on non-Apple.
#[test]
fn image_shelf_growth_copies_existing_rows_on_non_apple_and_omits_copy_src_on_apple() {
    use crate::pixels::{Backing, ImageAtlas, Pixels};

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let sample_tex = Renderer::image_texture(device, 64, 64);
    assert_eq!(
        sample_tex.usage().contains(wgpu::TextureUsages::COPY_SRC),
        !cfg!(target_vendor = "apple"),
        "image_texture COPY_SRC must be enabled only on non-Apple targets",
    );

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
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

    // Frame 2: placing a 256x256 image grows shelf page 0 from 64 -> 512 rows.
    assert_eq!(images.place(&red, [64.0, 64.0]), Some(p_red));
    assert_eq!(images.place(&green, [64.0, 64.0]), Some(p_green));
    let p_blue = images.place(&blue, [256.0, 256.0]).unwrap();
    images.end_frame();
    assert_eq!(p_blue.page, 0);
    assert_eq!(images.pages[0].height, 512);

    let before = renderer.uploads.stats();
    renderer.upload_images(device, queue, &mut images);
    let after = renderer.uploads.stats();
    if !cfg!(target_vendor = "apple") {
        assert_eq!(
            after.writes - before.writes,
            1,
            "non-Apple shelf growth must copy prior rows GPU-to-GPU and upload only the new slot",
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
