use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use crate::pixels::{Backing, ImageAtlas};
use crate::place::ImageFilter;
use crate::{ColorGamut, Image, ImageCache, ImageLimits, Pixels, State};

fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    crate::test_fixtures::encode_png_solid(w, h, rgba)
}

fn encode_two_frame_gif() -> Vec<u8> {
    crate::test_fixtures::encode_gif_solid_frames(
        8,
        8,
        &[([220, 40, 20, 255], 100), ([20, 40, 220, 255], 100)],
        true,
    )
}

fn wait_for_wake(rx: &mpsc::Receiver<()>, label: &str) {
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "timed out waiting for wake: {label}"
    );
    while rx.try_recv().is_ok() {}
}

#[test]
fn with_mips_false_skips_sub_mips_above_lazy_threshold_and_clamps_atlas_to_level_zero() {
    let cache = ImageCache::new(Arc::new(|| {}));

    // > 512x512: both default and with_mips(false) decode mip 0 only; default keeps full mip_count() lazily, while with_mips(false) clamps to 1.
    let big_png = encode_solid_png(1025, 1025, [12, 34, 56, 255]);
    let mip0_bytes = 1025 * 1025 * 4;
    let no_mips = cache.load_with_limits(big_png.clone(), ImageLimits::new().with_mips(false));
    let with_mips = cache.load(big_png);
    assert_ne!(no_mips.id(), with_mips.id());
    assert_eq!(no_mips.wait(), Ok([1025, 1025]));
    assert_eq!(with_mips.wait(), Ok([1025, 1025]));

    assert_eq!(no_mips.mip_count(), 1);
    assert_eq!(no_mips.decoded_bytes(), mip0_bytes);
    assert!(!no_mips.decoded().unwrap().unwrap().mips.has_sub_mips());
    assert_eq!(no_mips.mip_level_for([64.0, 64.0]), Some(0));
    assert_eq!(no_mips.with_mip(0, |w, h, b| (w, h, b.len())), Some((1025, 1025, mip0_bytes)));
    assert_eq!(no_mips.with_mip(1, |w, h, _| (w, h)), None);
    assert_eq!(no_mips.mip_to_rgba(1), None);
    assert_eq!(with_mips.mip_count(), crate::mips::mip_count_for(1025, 1025));
    assert_eq!(with_mips.decoded_bytes(), mip0_bytes, "default >512x512 keeps opaque sub-mips lazy");
    assert!(!with_mips.decoded().unwrap().unwrap().mips.has_sub_mips());
    drop(with_mips);
    drop(no_mips);

    // Translucent image with with_mips(false) skips straight-alpha mip 1 as well.
    let trans_png = encode_solid_png(64, 64, [255, 255, 255, 128]);
    let trans_no_mips = cache.load_with_limits(trans_png, ImageLimits::new().with_mips(false));
    assert_eq!(trans_no_mips.wait(), Ok([64, 64]));
    assert_eq!(trans_no_mips.mip_count(), 1);
    assert_eq!(trans_no_mips.decoded_bytes(), 64 * 64 * 4);
    assert_eq!(trans_no_mips.with_mip(1, |w, h, _| (w, h)), None);

    // Atlas sampling clamps to level 0 even when drawn much smaller than mip 0.
    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(trans_no_mips.pixels(), [16.0, 16.0]).unwrap();
    assert_eq!([placed.rect[2], placed.rect[3]], [64, 64]);

    #[cfg(feature = "svg")]
    {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><rect width="32" height="16" fill="#336699"/></svg>"##;
        let svg_img = cache.load_with_limits(&svg[..], ImageLimits::new().with_mips(false));
        assert_eq!(svg_img.wait(), Ok([64, 32]));
        assert_eq!(svg_img.intrinsic_size(), Some([32.0, 16.0]));
        assert_eq!(svg_img.mip_count(), 1);
        assert_eq!(svg_img.decoded_bytes(), 64 * 32 * 4);
        assert_eq!(svg_img.with_mip(1, |w, h, _| (w, h)), None);
    }
}

#[test]
fn file_with_limits_shares_default_key_and_isolates_custom_limits() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_solid_png(32, 16, [80, 120, 160, 255]);
    let path = std::env::temp_dir().join(format!("rune-5934-file-limits-{}.png", std::process::id()));
    std::fs::write(&path, &png).unwrap();

    let plain = cache.file(&path, 32.0, 1.0);
    let def_limited = cache.file_with_limits(&path, 32.0, 1.0, ImageLimits::default());
    assert_eq!(plain.id(), def_limited.id(), "default limits share cache key with file()");

    let no_mips = cache.file_with_limits(&path, 32.0, 1.0, ImageLimits::new().with_mips(false));
    let gpu_only = cache.file_with_limits(&path, 32.0, 1.0, ImageLimits::new().with_gpu_only(true));
    let rejected = cache.file_with_limits(&path, 32.0, 1.0, ImageLimits::new().with_max_side(16));
    assert_ne!(plain.id(), no_mips.id());
    assert_ne!(plain.id(), gpu_only.id());
    assert_ne!(no_mips.id(), gpu_only.id());

    assert_eq!(plain.wait(), Ok([32, 16]));
    assert_eq!(no_mips.wait(), Ok([32, 16]));
    assert_eq!(no_mips.mip_count(), 1);
    assert_eq!(gpu_only.wait(), Ok([32, 16]));
    assert!(rejected.wait().is_err());

    let _removed = std::fs::remove_file(&path);
}

#[test]
fn gpu_only_releases_cpu_pixels_after_upload_and_preserves_metadata_and_steady_hold() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let color = [40, 130, 210, 255];
    let png = encode_solid_png(64, 32, color);
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([64, 32]));
    while rx.try_recv().is_ok() {}

    // Before GPU upload: CPU pixels and readbacks are present.
    assert_eq!(img.decoded_bytes(), 64 * 32 * 4);
    assert_eq!(img.mip_count(), 1);
    assert_eq!(img.frame_count(), 1);
    assert!(!img.is_animated());
    assert_eq!(img.gamut(), ColorGamut::Srgb);
    assert!(img.to_rgba().is_some());
    assert!(img.with_mip(0, |w, h, _| (w, h)).is_some());
    assert!(img.mip_to_rgba(0).is_some());
    assert!(img.frame_rgba(0).is_some());
    assert!(img.pixels().to_rgba().is_some());

    // Upload in GPU-backed atlas mode: CPU decoded buffer drops to 0 bytes immediately.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let (placed, next, held) = atlas
        .place_at_filtered_held(img.pixels(), [64.0, 32.0], None, ImageFilter::Linear)
        .expect("initial place succeeds");
    assert!(next.is_none());
    let held = held.expect("still image produces Held token");
    assert_eq!([placed.rect[2], placed.rect[3]], [64, 32]);

    let mut uploaded_bytes: Vec<u8> = Vec::new();
    atlas.drain_page_uploads(placed.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (64, 32));
        uploaded_bytes.extend_from_slice(bytes);
    });
    assert_eq!(&uploaded_bytes[0..4], &color);
    assert_eq!(atlas.cpu_bytes(), 0);
    assert_eq!(img.decoded_bytes(), 0, "CPU decoded buffer and mip chain must drop to 0 after GPU upload");

    // Metadata remains intact after release.
    assert!(img.is_ready());
    assert_eq!(img.wait(), Ok([64, 32]));
    assert_eq!(img.size(), Some([64, 32]));
    assert_eq!(img.intrinsic_size(), Some([64.0, 32.0]));
    assert_eq!(img.gamut(), ColorGamut::Srgb);
    assert_eq!(img.frame_count(), 1);
    assert!(!img.is_animated());
    assert_eq!(img.pixels().size(), (64, 32));
    assert_eq!(img.pixels().gamut(), ColorGamut::Srgb);

    // Every CPU readback returns None once released.
    assert_eq!(img.mip_count(), 0);
    assert_eq!(img.mip_level_for([64.0, 32.0]), None);
    assert_eq!(img.with_mip(0, |w, h, _| (w, h)), None);
    assert_eq!(img.mip_to_rgba(0), None);
    assert_eq!(img.to_rgba(), None);
    assert_eq!(img.frame_rgba(0), None);
    assert_eq!(img.pixels().to_rgba(), None);

    // Steady-state frames keep hitting the existing GPU slot without re-decoding.
    atlas.end_frame();
    assert!(atlas.all_shown_current());
    assert!(atlas.can_hold(&held));
    assert!(atlas.hold(&held));
    let (placed2, _, held2) = atlas
        .place_at_filtered_held(img.pixels(), [64.0, 32.0], None, ImageFilter::Linear)
        .expect("steady-state place hits uploaded slot with 0 CPU bytes");
    assert_eq!(placed2, placed);
    assert_eq!(held2, Some(held));
    assert_eq!(img.decoded_bytes(), 0);
    assert!(rx.try_recv().is_err(), "steady-state draw must not trigger async reload");
}

#[test]
fn cpu_painter_and_handover_retain_cpu_pixels_until_release_cpu_pages() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [180, 70, 90, 255];
    let png = encode_solid_png(32, 32, color);
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([32, 32]));

    // Default atlas starts in Backing::Cpu (CpuPainter / Windows CPU-to-GPU handover path).
    let mut atlas = ImageAtlas::default();
    assert_eq!(atlas.backing(), Backing::Cpu);
    let placed = atlas.place(img.pixels(), [32.0, 32.0]).unwrap();
    assert!(atlas.cpu_bytes() > 0);
    assert_eq!(img.decoded_bytes(), 32 * 32 * 4);

    // Handover upload (upload_images_retaining_cpu): drains to GPU while Backing::Cpu stays active.
    let mut uploads = 0usize;
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {
        uploads += 1;
    });
    assert_eq!(uploads, 1);
    assert!(atlas.cpu_bytes() > 0, "CpuPainter shadow stays intact during handover");
    assert_eq!(img.decoded_bytes(), 32 * 32 * 4, "CPU pixels stay intact while retain_cpu is active");
    let page_rgba = atlas.read_page_rgba(placed.page);
    let off = (placed.rect[1] as usize * atlas.pages[placed.page].width as usize + placed.rect[0] as usize) * 4;
    assert_eq!(&page_rgba[off..off + 4], &color);

    // Once handover commits, Renderer::upload_images calls release_cpu_pages() -> drops both.
    atlas.release_cpu_pages();
    assert_eq!(atlas.backing(), Backing::Gpu);
    assert_eq!(atlas.cpu_bytes(), 0);
    assert_eq!(img.decoded_bytes(), 0, "release_cpu_pages drops already-uploaded gpu_only pixels");

    // Switching to Backing::Gpu BEFORE draining a dirty page must NOT drop CPU pixels early.
    let img2 = cache.load_with_limits(encode_solid_png(16, 16, [10, 200, 30, 255]), limits);
    assert_eq!(img2.wait(), Ok([16, 16]));
    let mut atlas2 = ImageAtlas::default();
    let placed2 = atlas2.place(img2.pixels(), [16.0, 16.0]).unwrap();
    atlas2.release_cpu_pages();
    assert_eq!(img2.decoded_bytes(), 16 * 16 * 4, "unuploaded dirty page must retain CPU pixels");
    let mut got_pixel = None;
    atlas2.drain_page_uploads(placed2.page, false, |_, _, _, _, bytes| {
        got_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(got_pixel, Some([10, 200, 30, 255]));
    assert_eq!(img2.decoded_bytes(), 0);
}

#[test]
fn gpu_only_recovers_after_device_loss_and_serves_second_atlas_without_ping_pong() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let color = [25, 190, 115, 255];
    let png = encode_solid_png(48, 24, color);
    let path = std::env::temp_dir().join(format!("rune-5934-reload-{}.png", std::process::id()));
    std::fs::write(&path, &png).unwrap();

    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let img = cache.file_scaled_with_limits(&path, 48.0, 1.0, limits);
    assert_eq!(img.wait(), Ok([48, 24]));
    while rx.try_recv().is_ok() {}

    // Window 1 uploads and releases CPU pixels.
    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let (p1, _, held1) = atlas1
        .place_at_filtered_held(img.pixels(), [48.0, 24.0], None, ImageFilter::Linear)
        .unwrap();
    let held1 = held1.unwrap();
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    atlas1.end_frame();
    assert_eq!(img.decoded_bytes(), 0);
    assert!(atlas1.all_shown_current());
    assert!(atlas1.can_hold(&held1));

    // Window 2 opens after Window 1 already released CPU pixels -> async reload without disturbing Window 1.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(img.pixels(), [48.0, 24.0]).is_none(), "draws empty while re-decoding");
    wait_for_wake(&rx, "second atlas reload");
    assert_eq!(img.decoded_bytes(), 48 * 24 * 4);

    // Window 1's slot stayed completely valid across Window 2's reload (no ping-pong!).
    assert!(atlas1.all_shown_current());
    assert!(atlas1.can_hold(&held1));

    let p2 = atlas2.place(img.pixels(), [48.0, 24.0]).expect("second atlas places after reload");
    let mut w2_pixel = None;
    atlas2.drain_page_uploads(p2.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (48, 24));
        w2_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(w2_pixel, Some(color));
    assert_eq!(img.decoded_bytes(), 0, "second atlas upload releases CPU pixels again");
    assert!(atlas1.all_shown_current());
    assert!(atlas1.can_hold(&held1));

    // GPU device loss / hide-wake on Window 1: invalidate() + force_full drain triggers async re-decode.
    atlas1.invalidate();
    let mut lost_uploads = 0usize;
    atlas1.drain_page_uploads(p1.page, true, |_, _, _, _, _| {
        lost_uploads += 1;
    });
    assert_eq!(lost_uploads, 0, "missing CPU pixels trigger async reload instead of uploading empty bytes");
    assert!(!atlas1.all_shown_current(), "invalidated gpu_only slot forces rebuild once reload lands");
    assert!(!atlas1.can_hold(&held1));

    wait_for_wake(&rx, "device loss reload");
    assert_eq!(img.decoded_bytes(), 48 * 24 * 4);

    let (p1_recovered, _, held1_recovered) = atlas1
        .place_at_filtered_held(img.pixels(), [48.0, 24.0], None, ImageFilter::Linear)
        .expect("recovered place succeeds");
    let mut recovered_pixel = None;
    atlas1.drain_page_uploads(p1_recovered.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (48, 24));
        recovered_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(recovered_pixel, Some(color));
    assert_eq!(img.decoded_bytes(), 0, "CPU pixels release again after device-loss recovery");
    atlas1.end_frame();
    assert!(atlas1.all_shown_current());
    assert!(atlas1.can_hold(&held1_recovered.unwrap()));

    let _removed = std::fs::remove_file(&path);
}

#[test]
fn gpu_only_ignores_animations_honors_first_frame_only_and_keeps_default_readbacks_intact() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = encode_two_frame_gif();

    // Multi-frame animation ignores with_gpu_only(true).
    let anim = cache.load_with_limits(gif.clone(), ImageLimits::new().with_gpu_only(true));
    assert_eq!(anim.wait(), Ok([8, 8]));
    assert!(anim.is_animated());
    let anim_bytes_before = anim.decoded_bytes();
    assert!(anim_bytes_before > 0);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let p_anim = atlas.place(anim.pixels(), [8.0, 8.0]).unwrap();
    atlas.drain_page_uploads(p_anim.page, false, |_, _, _, _, _| {});
    assert_eq!(anim.decoded_bytes(), anim_bytes_before, "multi-frame animation ignores gpu_only");
    assert!(anim.to_rgba().is_some());

    // Combining with_first_frame_only(true) + with_gpu_only(true) decodes a still and releases CPU pixels.
    let still_gif = cache.load_with_limits(
        gif,
        ImageLimits::new().with_first_frame_only(true).with_mips(false).with_gpu_only(true),
    );
    assert_eq!(still_gif.wait(), Ok([8, 8]));
    assert!(!still_gif.is_animated());
    assert_eq!(still_gif.decoded_bytes(), 8 * 8 * 4);
    let p_still = atlas.place(still_gif.pixels(), [8.0, 8.0]).unwrap();
    atlas.drain_page_uploads(p_still.page, false, |_, _, _, _, _| {});
    assert_eq!(still_gif.decoded_bytes(), 0);
    assert_eq!(still_gif.to_rgba(), None);

    // Default (non-gpu_only) still image keeps CPU pixels and all readbacks intact after GPU upload.
    let regular = cache.load(encode_solid_png(16, 16, [250, 100, 50, 255]));
    assert_eq!(regular.wait(), Ok([16, 16]));
    let p_reg = atlas.place(regular.pixels(), [16.0, 16.0]).unwrap();
    atlas.drain_page_uploads(p_reg.page, false, |_, _, _, _, _| {});
    atlas.release_cpu_pages();
    assert_eq!(regular.decoded_bytes(), 16 * 16 * 4);
    assert!(regular.to_rgba().is_some());
    assert!(regular.mip_to_rgba(0).is_some());
    assert!(regular.with_mip(0, |w, h, _| (w, h)) == Some((16, 16)));
    assert!(regular.frame_rgba(0).is_some());
    assert!(regular.pixels().to_rgba().is_some());
}

#[test]
fn gpu_only_already_uploaded_atlas_does_not_release_reload_for_waiting_atlas() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let color = [90, 175, 230, 255];
    let png = encode_solid_png(32, 16, color);
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([32, 16]));
    while rx.try_recv().is_ok() {}

    // Handover window (atlas3) uploads initial decode while retaining CPU pixels.
    let mut atlas3 = ImageAtlas::default();
    let p3 = atlas3.place(img.pixels(), [32.0, 16.0]).unwrap();
    atlas3.drain_page_uploads(p3.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 32 * 16 * 4);

    // Window 1 (atlas1, Backing::Gpu) uploads initial decode and releases CPU pixels.
    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let (p1, _, held1) = atlas1
        .place_at_filtered_held(img.pixels(), [32.0, 16.0], None, ImageFilter::Linear)
        .unwrap();
    let held1 = held1.unwrap();
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    atlas1.release_cpu_pages();
    atlas1.end_frame();
    assert_eq!(img.decoded_bytes(), 0);

    // Window 2 (atlas2, Backing::Gpu) opens and triggers an async reload.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(img.pixels(), [32.0, 16.0]).is_none());
    wait_for_wake(&rx, "waiting atlas2 reload");
    assert_eq!(img.decoded_bytes(), 32 * 16 * 4);

    // Window 1 paints a steady-state GPU frame (including release_cpu_pages) BEFORE Window 2
    // places or uploads: Window 1 must NOT prematurely release Window 2's freshly reloaded pixels.
    let (p1_again, _, _) = atlas1
        .place_at_filtered_held(img.pixels(), [32.0, 16.0], None, ImageFilter::Linear)
        .unwrap();
    assert_eq!(p1_again, p1);
    let mut w1_uploads = 0usize;
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {
        w1_uploads += 1;
    });
    assert_eq!(w1_uploads, 0);
    atlas1.release_cpu_pages();
    assert_eq!(
        img.decoded_bytes(),
        32 * 16 * 4,
        "already-uploaded atlas1 must leave reloaded pixels for waiting atlas2"
    );

    // Handover window (atlas3) places and uploads a neighboring slot on the SAME shelf row band
    // before committing release_cpu_pages: uploading the neighbor's band must NOT capture or
    // release `img`'s freshly reloaded decode (which only atlas2 is waiting to upload), while
    // still releasing the neighbor's decode that atlas3 actually wrote and uploaded.
    let neighbor_color = [15, 220, 110, 255];
    let neighbor_png = encode_solid_png(32, 16, neighbor_color);
    let neighbor = cache.load_with_limits(neighbor_png, limits);
    assert_eq!(neighbor.wait(), Ok([32, 16]));
    while rx.try_recv().is_ok() {}
    let p3_neighbor = atlas3.place(neighbor.pixels(), [32.0, 16.0]).unwrap();
    assert_eq!(p3_neighbor.page, p3.page);
    assert_eq!(p3_neighbor.rect[1], p3.rect[1], "neighbor shares the same shelf row band");
    assert_ne!(p3_neighbor.rect[0], p3.rect[0]);
    atlas3.drain_page_uploads(p3.page, false, |_, _, _, _, _| {});
    atlas3.release_cpu_pages();
    assert_eq!(
        img.decoded_bytes(),
        32 * 16 * 4,
        "neighboring-slot upload on same row band must not release waiting atlas2's fresh reload"
    );
    assert_eq!(
        neighbor.decoded_bytes(),
        0,
        "neighboring slot actually written and uploaded by atlas3 must release its CPU pixels"
    );

    // Window 2 places and uploads immediately using the preserved reload, then releases CPU pixels.
    let p2 = atlas2.place(img.pixels(), [32.0, 16.0]).expect("atlas2 places preserved reload");
    let mut w2_pixel = None;
    atlas2.drain_page_uploads(p2.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (32, 16));
        w2_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(w2_pixel, Some(color));
    assert_eq!(img.decoded_bytes(), 0);
    assert!(atlas1.can_hold(&held1));
}

#[test]
fn read_page_rgba_triggers_reload_for_released_gpu_only_slot() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let color = [210, 60, 95, 255];
    let png = encode_solid_png(16, 16, color);
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([16, 16]));
    while rx.try_recv().is_ok() {}

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(img.pixels(), [16.0, 16.0]).unwrap();
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);

    // First CPU readback on the GPU-only released slot returns transparent zeros AND triggers reload.
    let off = (placed.rect[1] as usize * atlas.pages[placed.page].width as usize + placed.rect[0] as usize) * 4;
    let first = atlas.read_page_rgba(placed.page);
    assert_eq!(&first[off..off + 4], &[0, 0, 0, 0]);
    wait_for_wake(&rx, "read_page_rgba reload");
    assert_eq!(img.decoded_bytes(), 16 * 16 * 4);

    // Subsequent CPU readback sees the reloaded pixels without switching backing.
    let second = atlas.read_page_rgba(placed.page);
    assert_eq!(&second[off..off + 4], &color);
}

#[test]
fn finish_reload_restores_pixels_before_exposing_decoded_bytes() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [180, 70, 220, 255];
    let png = encode_solid_png(16, 16, color);
    let img = cache.load_with_limits(png, ImageLimits::new().with_mips(false).with_gpu_only(true));
    assert_eq!(img.wait(), Ok([16, 16]));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(img.pixels(), [16.0, 16.0]).unwrap();
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);

    let Some(Ok(crate::DecodedSlot::GpuOnly(handle))) = img.decoded_slot() else {
        panic!("expected gpu_only decoded slot");
    };
    let handle = Arc::clone(handle);
    let reloaded = Arc::new(
        crate::mips::mip_chain_with_options(
            16,
            16,
            &color.repeat(16 * 16),
            None,
            ColorGamut::Srgb,
            false,
        )
        .expect("build reloaded mip0"),
    );
    let expected_bytes = 16 * 16 * 4;

    // Hold the frame lock on this thread and probe `decoded_bytes()` from a separate thread so we
    // observe any early publish without breaking the `current -> frame` lock order.
    let frame_guard = img.pixels().hold_frame();
    let (started_tx, started_rx) = mpsc::channel();
    let reload_thread = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        handle.finish_reload(reloaded);
    });
    let started = started_rx.recv_timeout(Duration::from_secs(5));

    let stop = Arc::new(AtomicBool::new(false));
    let probe_stop = Arc::clone(&stop);
    let probe = img.clone();
    let (bytes_tx, bytes_rx) = mpsc::channel();
    let probe_thread = std::thread::spawn(move || {
        while !probe_stop.load(Ordering::Acquire) {
            let bytes = probe.decoded_bytes();
            if bytes > 0 {
                bytes_tx.send(bytes).unwrap();
                return;
            }
            std::thread::yield_now();
        }
    });

    let early = if started.is_ok() {
        bytes_rx.recv_timeout(Duration::from_millis(50))
    } else {
        Err(mpsc::RecvTimeoutError::Timeout)
    };
    drop(frame_guard);
    let reload_res = reload_thread.join();
    let observed = if early.is_ok() {
        early
    } else {
        bytes_rx.recv_timeout(Duration::from_secs(5))
    };
    stop.store(true, Ordering::Release);
    probe_thread.join().unwrap();
    drop(bytes_rx);

    started.expect("reload thread started");
    reload_res.expect("reload thread finished");
    assert!(
        matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
        "decoded_bytes() became {early:?} before Pixels::frame was restored"
    );
    assert_eq!(observed, Ok(expected_bytes));
    let off = (placed.rect[1] as usize * atlas.pages[placed.page].width as usize
        + placed.rect[0] as usize)
        * 4;
    assert_eq!(&atlas.read_page_rgba(placed.page)[off..off + 4], &color);
}

struct TestSignal {
    flag: AtomicBool,
    lock: Mutex<()>,
    cv: Condvar,
}

impl TestSignal {
    fn new() -> Self {
        Self { flag: AtomicBool::new(false), lock: Mutex::new(()), cv: Condvar::new() }
    }

    fn set(&self) {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.flag.store(true, Ordering::Release);
        drop(guard);
        self.cv.notify_all();
    }

    fn wait_for(&self, timeout: Duration) -> bool {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _timeout) = self
            .cv
            .wait_timeout_while(guard, timeout, |_| !self.flag.load(Ordering::Acquire))
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
        self.flag.load(Ordering::Acquire)
    }
}

struct PauseOutcome {
    held: bool,
    started: bool,
    early: bool,
    first: std::thread::Result<()>,
    second: std::thread::Result<()>,
}

struct SetOnDrop(Arc<TestSignal>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

fn wait_for_current_held(handle: &crate::GpuOnlyImage, expected_extras: usize) -> bool {
    let gate = Mutex::new(());
    let cv = Condvar::new();
    for _ in 0..5_000 {
        if handle.is_current_locked() && handle.try_extra_states_len() == Some(expected_extras) {
            return true;
        }
        let guard = gate.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _timeout) =
            cv.wait_timeout(guard, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner());
        drop(guard);
    }
    handle.is_current_locked() && handle.try_extra_states_len() == Some(expected_extras)
}

fn run_while_frame_paused(
    label: &str,
    handle: &crate::GpuOnlyImage,
    expected_extras: usize,
    paused_pixels: &Pixels,
    first: impl FnOnce() + Send + 'static,
    second: impl FnOnce() + Send + 'static,
) -> PauseOutcome {
    let frame_guard = paused_pixels.hold_frame();
    let first_done_sig = Arc::new(TestSignal::new());
    let first_done_bg = Arc::clone(&first_done_sig);
    let first_thread = std::thread::spawn(move || {
        let _done = SetOnDrop(first_done_bg);
        first();
    });
    let held = wait_for_current_held(handle, expected_extras);
    let (started, early, second) = if held {
        let started_sig = Arc::new(TestSignal::new());
        let done_sig = Arc::new(TestSignal::new());
        let started_bg = Arc::clone(&started_sig);
        let done_bg = Arc::clone(&done_sig);
        let second_thread = std::thread::spawn(move || {
            let _done = SetOnDrop(done_bg);
            started_bg.set();
            second();
        });
        let started_ok = started_sig.wait_for(Duration::from_secs(5));
        let early_ok = done_sig.wait_for(Duration::from_millis(20));
        drop(frame_guard);
        let first_done = first_done_sig.wait_for(Duration::from_secs(5));
        assert!(first_done, "{label}: first worker timed out after releasing frame lock");
        let second_done = done_sig.wait_for(Duration::from_secs(5));
        assert!(second_done, "{label}: second worker timed out after releasing frame lock");
        (started_ok, early_ok, second_thread.join())
    } else {
        drop(frame_guard);
        let first_done = first_done_sig.wait_for(Duration::from_secs(5));
        assert!(first_done, "{label}: first worker timed out after releasing frame lock");
        (false, false, Ok(()))
    };
    let first = first_thread.join();
    PauseOutcome { held, started, early, first, second }
}

fn solid_decoded(color: [u8; 4]) -> Arc<crate::Decoded> {
    Arc::new(
        crate::mips::mip_chain_with_options(16, 16, &color.repeat(16 * 16), None, ColorGamut::Srgb, false)
            .expect("build solid 16x16 mip0"),
    )
}

#[test]
fn follower_attach_syncs_atomically_with_finish_reload_and_release_cpu() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [180, 70, 220, 255];
    let img = cache.load_with_limits(
        encode_solid_png(16, 16, color),
        ImageLimits::new().with_mips(false).with_gpu_only(true),
    );
    assert_eq!(img.wait(), Ok([16, 16]));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(img.pixels(), [16.0, 16.0]).unwrap();
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);

    let Some(Ok(crate::DecodedSlot::GpuOnly(handle))) = img.decoded_slot() else {
        panic!("expected gpu_only decoded slot");
    };
    let handle = Arc::clone(handle);
    let canonical = Arc::clone(img.state());
    let expected_bytes = 16 * 16 * 4;

    // 1. Follower attach paused on follower.frame while current is None: concurrent finish_reload
    // must serialize behind `current` and leave follower pixels restored (never stale None).
    let follower1 = Image::new(Arc::new(State::new([0xF1; 32], Pixels::new())));
    let reloaded = solid_decoded(color);
    let (f1_bg, c1_bg, h1_bg, r1_bg) =
        (follower1.clone(), Arc::clone(&canonical), Arc::clone(&handle), Arc::clone(&reloaded));
    let out1 = run_while_frame_paused(
        "attach-vs-reload",
        &handle,
        1,
        follower1.pixels(),
        move || f1_bg.finish_from_canonical(&c1_bg, None),
        move || h1_bg.finish_reload(r1_bg),
    );
    assert!(out1.held, "attach must hold current and release extra_states before locking frame");
    assert!(out1.started, "finish_reload thread did not start");
    assert!(!out1.early, "finish_reload bypassed current while attach held frame lock");
    out1.first.expect("attach thread panicked");
    out1.second.expect("finish_reload thread panicked");
    let expected_rgba = img.pixels().to_rgba().expect("primary pixels restored");
    assert_eq!((expected_rgba.0, expected_rgba.1), (16, 16));
    assert_eq!(follower1.pixels().to_rgba(), Some(expected_rgba));
    assert_eq!(follower1.decoded_bytes(), expected_bytes);
    assert!(handle.snapshot().as_ref().is_some_and(|d| Arc::ptr_eq(d, &reloaded)));

    // 2. Follower attach paused on follower.frame while current holds `reloaded`: concurrent
    // release_cpu must serialize behind `current` and clear follower2 too (never stale Some).
    let follower2 = Image::new(Arc::new(State::new([0xF2; 32], Pixels::new())));
    let (f2_bg, c2_bg, h2_bg, r2_bg) =
        (follower2.clone(), Arc::clone(&canonical), Arc::clone(&handle), Arc::clone(&reloaded));
    let out2 = run_while_frame_paused(
        "attach-vs-release",
        &handle,
        2,
        follower2.pixels(),
        move || f2_bg.finish_from_canonical(&c2_bg, None),
        move || h2_bg.release_cpu(&r2_bg),
    );
    assert!(out2.held, "attach must hold current and release extra_states before locking frame");
    assert!(out2.started, "release_cpu thread did not start");
    assert!(!out2.early, "release_cpu bypassed current while attach held frame lock");
    out2.first.expect("attach thread panicked");
    out2.second.expect("release_cpu thread panicked");
    assert!(handle.snapshot().is_none());
    assert_eq!(img.decoded_bytes(), 0);
    assert_eq!(follower2.decoded_bytes(), 0);
    assert_eq!(follower1.pixels().to_rgba(), None);
    assert_eq!(follower2.pixels().to_rgba(), None);
    assert_eq!(follower2.pixels().size(), (16, 16));
    assert_eq!(Arc::strong_count(&reloaded), 1, "follower frame must not retain released decoded");

    // 3. Symmetric: finish_reload paused on primary.frame while current is None: concurrent
    // follower attach must serialize behind `current` and observe the newly reloaded pixels.
    let follower3 = Image::new(Arc::new(State::new([0xF3; 32], Pixels::new())));
    let reloaded2 = solid_decoded([30, 210, 120, 255]);
    let (h3_bg, r3_bg, f3_bg, c3_bg) =
        (Arc::clone(&handle), Arc::clone(&reloaded2), follower3.clone(), Arc::clone(&canonical));
    let out3 = run_while_frame_paused(
        "reload-vs-attach",
        &handle,
        2,
        img.pixels(),
        move || h3_bg.finish_reload(r3_bg),
        move || f3_bg.finish_from_canonical(&c3_bg, None),
    );
    assert!(out3.held, "finish_reload must hold current and release extra_states before frame lock");
    assert!(out3.started, "follower attach thread did not start");
    assert!(!out3.early, "follower attach bypassed current while finish_reload held frame lock");
    out3.first.expect("finish_reload thread panicked");
    out3.second.expect("attach thread panicked");
    let expected_rgba2 = img.pixels().to_rgba().expect("primary pixels restored on second reload");
    assert_eq!(follower3.pixels().to_rgba(), Some(expected_rgba2));
    assert_eq!(follower3.decoded_bytes(), expected_bytes);
    assert!(handle.snapshot().as_ref().is_some_and(|d| Arc::ptr_eq(d, &reloaded2)));
    assert_eq!(handle.try_extra_states_len(), Some(3));
}
