use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Backing, IMAGE_ATLAS_SIZE, ImageAtlas, Pixels};
use crate::atlas::UNSHOWN_GRACE_FRAMES;
use crate::place::ImageFilter;
use crate::{ColorGamut, CopyPixels, IMAGE_CACHES_GAUGE};

fn filled_rgba(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    color.repeat((w as usize) * (h as usize))
}

#[test]
fn from_rgba_gpu_only_and_set_gpu_only_release_cpu_bytes_keep_metadata_and_track_gauge() {
    assert_eq!(IMAGE_CACHES_GAUGE.name(), "rune.image.caches");
    assert_eq!(IMAGE_CACHES_GAUGE.kind(), procwatch::GaugeKind::Heap);

    // Malformed or empty inputs return an empty handle without panicking.
    assert_eq!(Pixels::from_rgba_gpu_only(2, 2, vec![0; 4]).size(), (0, 0));
    assert_eq!(Pixels::from_rgba_gpu_only(0, 0, Vec::new()).size(), (0, 0));
    assert_eq!(Pixels::from_rgba_gpu_only(u32::MAX, u32::MAX, vec![0; 4]).size(), (0, 0));

    let (w, h) = (64u32, 32u32);
    let byte_len = (w as usize) * (h as usize) * 4;
    let color = [40u8, 130, 210, 255];
    let raw = filled_rgba(w, h, color);
    let orig_ptr = raw.as_ptr();
    let px = Pixels::from_rgba_gpu_only(w, h, raw);

    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    px.on_reload(move || {
        reloads_cb.fetch_add(1, Ordering::SeqCst);
    });

    // Before GPU upload: CPU bytes, zero-copy borrow, readbacks, and gauge lease are all live.
    assert_eq!(px.size(), (w, h));
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert!(!px.needs_reload());
    assert!(!px.take_reload_requested());
    assert_eq!(px.gpu_only_lease_bytes(), byte_len);
    if procwatch::gauges_enabled() {
        assert!(IMAGE_CACHES_GAUGE.get() >= byte_len as i64);
    }
    assert_eq!(px.with_rgba(|bw, bh, slice| (bw, bh, slice.as_ptr(), slice[0..4].to_vec())), Some((w, h, orig_ptr, color.to_vec())));
    assert_eq!(px.to_rgba().map(|(bw, bh, v)| (bw, bh, v[0..4].to_vec())), Some((w, h, color.to_vec())));
    assert_eq!(px.rgba().len(), byte_len);
    px.with_copy_pixels(|cp| match cp {
        CopyPixels::Straight { width, height, bytes } => {
            assert_eq!((width, height), (w, h));
            assert_eq!(bytes.as_ptr(), orig_ptr);
        }
        _ => panic!("expected straight RGBA"),
    }).expect("copy pixels present before upload");

    // GPU-backed upload streams zero-copy directly from orig_ptr, then drops CPU bytes and lease.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let (placed, next, held) = atlas
        .place_at_filtered_held(&px, [w as f32, h as f32], None, ImageFilter::Linear)
        .expect("initial GPU-only place succeeds");
    assert!(next.is_none());
    let held = held.expect("still GPU-only Pixels produces Held token");
    assert_eq!([placed.rect[2], placed.rect[3]], [w, h]);
    assert!(!placed.premultiplied);
    assert_eq!(placed.gamut, ColorGamut::Srgb);
    assert!(!placed.opaque);

    let mut uploaded_ptr = None;
    let mut uploaded_first_px = None;
    atlas.drain_page_uploads(placed.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (w, h));
        uploaded_ptr = Some(bytes.as_ptr());
        uploaded_first_px = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(uploaded_ptr, Some(orig_ptr), "GPU upload must stream zero-copy from caller Vec");
    assert_eq!(uploaded_first_px, Some(color));
    assert_eq!(atlas.cpu_bytes(), 0);

    // CPU bytes and procwatch lease dropped to 0; metadata and steady-state fast path stay intact.
    assert_eq!(px.gpu_only_lease_bytes(), 0, "CPU bytes and gauge lease must drop after GPU upload");
    assert!(px.with_rgba(|_, _, _| ()).is_none());
    assert!(px.to_rgba().is_none());
    assert!(px.with_copy_pixels(|_| ()).is_none());
    assert!(px.rgba().is_empty());
    assert_eq!(px.size(), (w, h), "dimensions remain resident after CPU release");
    assert_eq!(px.gamut(), ColorGamut::Srgb, "gamut remains resident after CPU release");
    assert!(!px.needs_reload(), "normal post-upload release must not latch needs_reload");
    assert_eq!(reloads.load(Ordering::SeqCst), 0, "normal post-upload release must not fire on_reload");

    // Steady-state frames hit the unlocked single-probe fast path with 0 extra frame locks.
    atlas.end_frame();
    assert!(atlas.all_shown_current());
    assert!(atlas.can_hold(&held));
    assert!(atlas.hold(&held));
    let locks_before = atlas.frame_locks;
    let (placed2, _, held2) = atlas
        .place_at_filtered_held(&px, [w as f32, h as f32], None, ImageFilter::Linear)
        .expect("steady-state place hits GPU slot with 0 CPU bytes");
    assert_eq!(atlas.frame_locks, locks_before, "steady-state GPU-only hit must skip frame mutex");
    assert_eq!(placed2, placed);
    assert_eq!(held2, Some(held));
    assert!(!px.needs_reload());
    assert_eq!(reloads.load(Ordering::SeqCst), 0);

    // Display P3 gamut and oversized standalone pages (> 1024 px) preserve metadata and drop CPU bytes.
    let p3_px = Pixels::new();
    p3_px.set_gpu_only_gamut(1170, 8, filled_rgba(1170, 8, [200, 50, 90, 255]), ColorGamut::DisplayP3);
    assert_eq!(p3_px.gpu_only_lease_bytes(), 1170 * 8 * 4);
    let p3_placed = atlas.place(&p3_px, [1170.0, 8.0]).expect("standalone GPU-only page places");
    assert_eq!(p3_placed.gamut, ColorGamut::DisplayP3);
    atlas.drain_page_uploads(p3_placed.page, false, |_, _, uw, uh, _| assert_eq!((uw, uh), (1170, 8)));
    assert_eq!(p3_px.gpu_only_lease_bytes(), 0);
    assert_eq!(p3_px.size(), (1170, 8));
    assert_eq!(p3_px.gamut(), ColorGamut::DisplayP3);
    assert!(p3_px.with_rgba(|_, _, _| ()).is_none());
    let p3_again = atlas.place(&p3_px, [1170.0, 8.0]).expect("steady standalone place");
    assert_eq!(p3_again.gamut, ColorGamut::DisplayP3);
    assert!(!p3_again.opaque);
}

#[test]
fn set_shared_gpu_only_uploads_zero_copy_and_releases_arc_reference() {
    let (w, h) = (32u32, 16u32);
    let byte_len = (w as usize) * (h as usize) * 4;
    let shared: Arc<[u8]> = Arc::from(filled_rgba(w, h, [15, 210, 95, 255]));
    let ptr = shared.as_ptr();

    let px = Pixels::new();
    px.set_shared_gpu_only(w, h, Arc::clone(&shared));
    assert_eq!(Arc::strong_count(&shared), 2, "caller + Pixels share one Arc<[u8]>");
    assert_eq!(px.gpu_only_lease_bytes(), byte_len);
    assert_eq!(px.with_rgba(|_, _, b| b.as_ptr()), Some(ptr));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&px, [w as f32, h as f32]).expect("shared GPU-only places");
    let mut upload_ptr = None;
    atlas.drain_page_uploads(placed.page, false, |_, _, uw, uh, bytes| {
        assert_eq!((uw, uh), (w, h));
        upload_ptr = Some(bytes.as_ptr());
    });
    assert_eq!(upload_ptr, Some(ptr), "shared GPU-only upload must stream zero-copy");
    assert_eq!(Arc::strong_count(&shared), 1, "Rune must release its Arc<[u8]> ref after GPU upload");
    assert_eq!(px.gpu_only_lease_bytes(), 0);
    assert_eq!(px.size(), (w, h));
    assert!(px.with_rgba(|_, _, _| ()).is_none());

    // Malformed set_shared_gpu_only is ignored without disturbing metadata or reload state.
    atlas.invalidate();
    assert!(px.needs_reload());
    let sig = px.signature();
    px.set_shared_gpu_only(w, h, Arc::from(vec![0u8; 4]));
    assert_eq!(px.signature(), sig);
    assert_eq!(px.size(), (w, h));
    assert!(px.needs_reload());

    // Empty buffer clears handle, resets gamut to Srgb, and clears reload latch.
    px.set_shared_gpu_only_gamut(w, h, Arc::clone(&shared), ColorGamut::DisplayP3);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert!(!px.needs_reload());
    px.set_shared_gpu_only(0, 0, Arc::from([]));
    assert_eq!(Arc::strong_count(&shared), 1);
    assert_eq!(px.size(), (0, 0));
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert_eq!(px.gpu_only_lease_bytes(), 0);
    assert!(!px.needs_reload());
}

#[test]
fn cpu_backing_and_handover_retain_cpu_bytes_until_release_cpu_pages_and_guard_waiting_atlas() {
    let color = [180u8, 70, 90, 255];
    let px = Pixels::from_rgba_gpu_only(32, 16, filled_rgba(32, 16, color));

    // Default atlas starts in Backing::Cpu (CpuPainter / CPU-to-GPU handover path).
    let mut atlas = ImageAtlas::default();
    assert_eq!(atlas.backing(), Backing::Cpu);
    let placed = atlas.place(&px, [32.0, 16.0]).expect("place in CPU backing");
    assert!(atlas.cpu_bytes() > 0);
    assert_eq!(px.gpu_only_lease_bytes(), 32 * 16 * 4);

    // Handover upload drains while Backing::Cpu stays active -> CPU bytes MUST remain intact.
    let mut uploads = 0usize;
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| uploads += 1);
    assert_eq!(uploads, 1);
    assert!(atlas.cpu_bytes() > 0);
    assert_eq!(px.gpu_only_lease_bytes(), 32 * 16 * 4, "CPU pixels stay intact while retain_cpu is active");
    assert!(px.with_rgba(|_, _, _| ()).is_some());
    let page_rgba = atlas.read_page_rgba(placed.page);
    let off = (placed.rect[1] as usize * atlas.pages[placed.page].width as usize + placed.rect[0] as usize) * 4;
    assert_eq!(&page_rgba[off..off + 4], &color);

    // Committing handover via release_cpu_pages() drops both page.data and Pixels CPU bytes.
    atlas.release_cpu_pages();
    assert_eq!(atlas.backing(), Backing::Gpu);
    assert_eq!(atlas.cpu_bytes(), 0);
    assert_eq!(px.gpu_only_lease_bytes(), 0, "release_cpu_pages drops already-uploaded GPU-only Pixels");
    assert!(px.with_rgba(|_, _, _| ()).is_none());
    assert!(!px.needs_reload());

    // Switching to Backing::Gpu BEFORE draining a dirty page must NOT drop CPU bytes early.
    let px2 = Pixels::from_rgba_gpu_only(16, 16, filled_rgba(16, 16, [10, 200, 30, 255]));
    let mut atlas2 = ImageAtlas::default();
    let placed2 = atlas2.place(&px2, [16.0, 16.0]).unwrap();
    atlas2.release_cpu_pages();
    assert_eq!(px2.gpu_only_lease_bytes(), 16 * 16 * 4, "unuploaded dirty page must retain CPU bytes");
    let mut got_pixel = None;
    atlas2.drain_page_uploads(placed2.page, false, |_, _, _, _, bytes| {
        got_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(got_pixel, Some([10, 200, 30, 255]));
    assert_eq!(px2.gpu_only_lease_bytes(), 0);

    // Neighboring-slot handover upload on the same shelf row band must NOT drop a freshly
    // re-supplied buffer waiting for another GPU atlas.
    let shared_px = Pixels::from_rgba_gpu_only(32, 16, filled_rgba(32, 16, [90, 175, 230, 255]));
    let mut handover = ImageAtlas::default();
    let ph = handover.place(&shared_px, [32.0, 16.0]).unwrap();
    handover.drain_page_uploads(ph.page, false, |_, _, _, _, _| {});

    let mut win1 = ImageAtlas::default();
    win1.set_backing(Backing::Gpu);
    let (p1, _, held1) = win1.place_at_filtered_held(&shared_px, [32.0, 16.0], None, ImageFilter::Linear).unwrap();
    let held1 = held1.unwrap();
    win1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    win1.end_frame();
    assert_eq!(shared_px.gpu_only_lease_bytes(), 0);

    // Window 2 misses and triggers reload; app re-supplies fresh bytes.
    let mut win2 = ImageAtlas::default();
    win2.set_backing(Backing::Gpu);
    assert!(win2.place(&shared_px, [32.0, 16.0]).is_none());
    assert!(shared_px.needs_reload());
    shared_px.set_gpu_only(32, 16, filled_rgba(32, 16, [90, 175, 230, 255]));
    assert!(!shared_px.needs_reload());
    assert_eq!(shared_px.gpu_only_lease_bytes(), 32 * 16 * 4);

    // Handover uploads a neighbor on the same shelf row band and commits release_cpu_pages.
    let neighbor = Pixels::from_rgba_gpu_only(32, 16, filled_rgba(32, 16, [15, 220, 110, 255]));
    let ph_n = handover.place(&neighbor, [32.0, 16.0]).unwrap();
    assert_eq!(ph_n.page, ph.page);
    assert_eq!(ph_n.rect[1], ph.rect[1]);
    handover.drain_page_uploads(ph.page, false, |_, _, _, _, _| {});
    handover.release_cpu_pages();
    assert_eq!(neighbor.gpu_only_lease_bytes(), 0, "neighbor written by handover releases");
    assert_eq!(shared_px.gpu_only_lease_bytes(), 32 * 16 * 4, "handover must not release waiting win2's fresh reload");

    // Window 2 uploads the preserved reload without invalidating Window 1 (zero ping-pong).
    let p2 = win2.place(&shared_px, [32.0, 16.0]).expect("win2 places preserved reload");
    win2.drain_page_uploads(p2.page, false, |_, _, _, _, _| {});
    assert_eq!(shared_px.gpu_only_lease_bytes(), 0);
    assert!(win1.all_shown_current());
    assert!(win1.can_hold(&held1));
}

#[test]
fn reload_callback_runs_outside_locks_once_per_episode_across_all_eviction_triggers() {
    let color = [25u8, 190, 115, 255];
    let px = Pixels::from_rgba_gpu_only(48, 24, filled_rgba(48, 24, color));
    let cb_count = Arc::new(AtomicUsize::new(0));
    let cb_count_ref = Arc::clone(&cb_count);
    let px_for_cb = px.clone();
    px.on_reload(move || {
        // Verify callback executes strictly outside frame lock and can call Pixels methods safely.
        drop(px_for_cb.inner.frame.try_lock().expect("on_reload must run outside Pixels frame lock"));
        assert_eq!(px_for_cb.size(), (48, 24));
        assert!(px_for_cb.needs_reload());
        cb_count_ref.fetch_add(1, Ordering::SeqCst);
    });

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::SeqCst);
    }));
    let _sub = px.source.subscribe(&wake);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let upload_and_release = |atlas: &mut ImageAtlas, px: &Pixels| {
        let (placed, _, held) = atlas
            .place_at_filtered_held(px, [48.0, 24.0], None, ImageFilter::Linear)
            .expect("place succeeds");
        let mut uploaded = None;
        atlas.drain_page_uploads(placed.page, false, |_, _, uw, uh, bytes| {
            assert_eq!((uw, uh), (48, 24));
            uploaded = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
        });
        assert_eq!(uploaded, Some(color));
        assert_eq!(px.gpu_only_lease_bytes(), 0);
        (placed, held.unwrap())
    };

    // 1. ImageAtlas::invalidate() (device loss): triggers once, suppresses duplicates until resupply.
    let (p1, held1) = upload_and_release(&mut atlas, &px);
    atlas.end_frame();
    atlas.invalidate();
    assert_eq!(cb_count.load(Ordering::SeqCst), 1, "invalidate must fire on_reload once");
    assert!(px.needs_reload());
    assert!(!atlas.all_shown_current());
    assert!(!atlas.can_hold(&held1));

    // Repeated force_full drain and place before resupply must NOT fire on_reload a second time.
    let mut lost_uploads = 0usize;
    atlas.drain_page_uploads(p1.page, true, |_, _, _, _, _| lost_uploads += 1);
    assert_eq!(lost_uploads, 0);
    assert!(atlas.place(&px, [48.0, 24.0]).is_none());
    assert_eq!(cb_count.load(Ordering::SeqCst), 1, "same episode must fire on_reload only once");
    assert!(px.take_reload_requested(), "take_reload_requested returns true once");
    assert!(!px.take_reload_requested(), "second take_reload_requested returns false");
    assert!(!px.needs_reload());
    // Further miss while async resupply is still pending does not re-fire callback.
    assert!(atlas.place(&px, [48.0, 24.0]).is_none());
    assert_eq!(cb_count.load(Ordering::SeqCst), 1);

    // Re-supply clears episode, wakes subscribers, and re-arms for next eviction.
    let wakes_before = wakes.load(Ordering::SeqCst);
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);
    assert!(!px.needs_reload());
    let _ = upload_and_release(&mut atlas, &px);
    atlas.end_frame();

    // 2. ImageAtlas::clear() (release_hidden / drop_images): fires once.
    assert!(atlas.clear());
    assert_eq!(cb_count.load(Ordering::SeqCst), 2, "clear/release_hidden must fire on_reload once");
    assert!(px.needs_reload());
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    assert!(!px.needs_reload(), "re-upload clears needs_reload");
    let _ = upload_and_release(&mut atlas, &px);
    atlas.end_frame();

    // 3. Unshown slot eviction in atlas/lifecycle.rs (rest, trim_unused, and end_frame grace expiry).
    // 3a. rest() evicts unshown slot.
    atlas.end_frame(); // not drawn this frame -> shown becomes false
    atlas.rest();
    assert_eq!(cb_count.load(Ordering::SeqCst), 3, "rest eviction must fire on_reload once");
    assert!(px.needs_reload());
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    let _ = upload_and_release(&mut atlas, &px);
    atlas.end_frame();

    // 3b. trim_unused() evicts unshown slot.
    atlas.end_frame();
    atlas.trim_unused();
    assert_eq!(cb_count.load(Ordering::SeqCst), 4, "trim_unused eviction must fire on_reload once");
    assert!(px.needs_reload());
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    let _ = upload_and_release(&mut atlas, &px);
    atlas.end_frame();

    // 3c. end_frame() past UNSHOWN_GRACE_FRAMES evicts unshown slot.
    for _ in 0..=UNSHOWN_GRACE_FRAMES {
        atlas.end_frame();
    }
    assert_eq!(cb_count.load(Ordering::SeqCst), 5, "grace-frame eviction must fire on_reload once");
    assert!(px.needs_reload());
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    let _ = upload_and_release(&mut atlas, &px);
    atlas.end_frame();

    // 4. Second window atlas cache miss: fires once, re-supply preserves atlas1 without ping-pong.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(&px, [48.0, 24.0]).is_none());
    assert_eq!(cb_count.load(Ordering::SeqCst), 6, "second atlas miss must fire on_reload once");
    assert!(px.needs_reload());
    px.set_gpu_only(48, 24, filled_rgba(48, 24, color));
    assert!(!px.needs_reload());
    assert!(atlas.all_shown_current(), "resupply for atlas2 must not invalidate atlas1");
    let _ = upload_and_release(&mut atlas2, &px);
    assert!(atlas.all_shown_current());

    // 5. Synchronous set_gpu_only inside on_reload callback (re-entrancy test).
    let px_sync = Pixels::from_rgba_gpu_only(16, 16, filled_rgba(16, 16, [7, 8, 9, 255]));
    let px_sync_cb = px_sync.clone();
    px_sync.on_reload(move || {
        assert!(px_sync_cb.take_reload_requested());
        px_sync_cb.set_gpu_only(16, 16, filled_rgba(16, 16, [7, 8, 9, 255]));
    });
    let mut atlas_sync = ImageAtlas::default();
    atlas_sync.set_backing(Backing::Gpu);
    let ps = atlas_sync.place(&px_sync, [16.0, 16.0]).unwrap();
    atlas_sync.drain_page_uploads(ps.page, false, |_, _, _, _, _| {});
    assert_eq!(px_sync.gpu_only_lease_bytes(), 0);
    atlas_sync.invalidate();
    assert!(!px_sync.needs_reload(), "synchronous resupply inside on_reload clears latch");
    assert_eq!(px_sync.gpu_only_lease_bytes(), 16 * 16 * 4);
    let mut restored = None;
    atlas_sync.drain_page_uploads(ps.page, true, |_, _, _, _, b| restored = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(restored, Some([7, 8, 9, 255]));
    assert_eq!(px_sync.gpu_only_lease_bytes(), 0);

    // 6. Shelf compaction at rest on a GPU-backed page triggers reload and recovers cleanly.
    let mut comp_atlas = ImageAtlas::default();
    comp_atlas.set_backing(Backing::Gpu);
    let spacer = Pixels::from_rgba(IMAGE_ATLAS_SIZE, 128, filled_rgba(IMAGE_ATLAS_SIZE, 128, [1, 2, 3, 255]));
    let survivor = Pixels::from_rgba_gpu_only(64, 32, filled_rgba(64, 32, [210, 60, 95, 255]));
    let comp_reloads = Arc::new(AtomicUsize::new(0));
    let comp_reloads_cb = Arc::clone(&comp_reloads);
    survivor.on_reload(move || {
        comp_reloads_cb.fetch_add(1, Ordering::SeqCst);
    });
    let p_sp = comp_atlas.place(&spacer, [IMAGE_ATLAS_SIZE as f32, 128.0]).unwrap();
    let p_su = comp_atlas.place(&survivor, [64.0, 32.0]).unwrap();
    assert_eq!(p_sp.page, p_su.page);
    assert_eq!(p_su.rect[1], 128);
    assert_eq!(comp_atlas.pages[p_su.page].height, 256);
    comp_atlas.drain_page_uploads(p_su.page, false, |_, _, _, _, _| {});
    assert_eq!(survivor.gpu_only_lease_bytes(), 0);
    comp_atlas.end_frame();

    // Drop spacer on the next frame, keep survivor shown, then rest_with_moves() compacts 256 -> 64.
    let _ = comp_atlas.place(&survivor, [64.0, 32.0]).unwrap();
    comp_atlas.end_frame();
    let moved = comp_atlas.rest_with_moves();
    assert!(!moved.is_empty(), "survivor band must compact downward");
    assert_eq!(comp_atlas.pages[0].height, 64);
    assert!(survivor.needs_reload(), "GPU-backed shelf compaction must trigger reload");
    assert_eq!(comp_reloads.load(Ordering::SeqCst), 1);
    assert!(!comp_atlas.all_shown_current());

    survivor.set_gpu_only(64, 32, filled_rgba(64, 32, [210, 60, 95, 255]));
    assert!(!survivor.needs_reload());
    let mut compacted_px = None;
    comp_atlas.drain_page_uploads(0, true, |x, y, uw, uh, b| {
        assert_eq!((x, y, uw, uh), (0, 0, 64, 32));
        compacted_px = Some([b[0], b[1], b[2], b[3]]);
    });
    assert_eq!(compacted_px, Some([210, 60, 95, 255]));
    assert_eq!(survivor.gpu_only_lease_bytes(), 0);

    // 7. In-place refresh (`try_refresh_shown_in_place`) supports set_gpu_only and releases bytes.
    let in_place = Pixels::from_rgba_gpu_only(16, 16, filled_rgba(16, 16, [10, 20, 30, 255]));
    let mut ip_atlas = ImageAtlas::default();
    ip_atlas.set_backing(Backing::Gpu);
    let pip = ip_atlas.place(&in_place, [16.0, 16.0]).unwrap();
    ip_atlas.drain_page_uploads(pip.page, false, |_, _, _, _, _| {});
    ip_atlas.end_frame();
    assert_eq!(in_place.gpu_only_lease_bytes(), 0);
    in_place.set_gpu_only(16, 16, filled_rgba(16, 16, [99, 88, 77, 255]));
    let refreshed = ip_atlas.try_refresh_shown_in_place().expect("in-place GPU-only refresh succeeds");
    assert_eq!(refreshed.len(), 1);
    let mut new_px = None;
    ip_atlas.drain_page_uploads(pip.page, false, |_, _, _, _, b| new_px = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(new_px, Some([99, 88, 77, 255]));
    assert_eq!(in_place.gpu_only_lease_bytes(), 0);
}