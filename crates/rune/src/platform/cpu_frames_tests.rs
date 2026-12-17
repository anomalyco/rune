#[cfg(target_os = "linux")]
use super::ScrollPut;
#[cfg(target_os = "linux")]
use super::wayland::{Fill, MISSED, Slots, StaleRects};
use super::{Put, bounds};
use crate::render::cpu_boot::{ScrollBlit, UploadPlan};

const A: [u32; 4] = [0, 0, 64, 32];
const B: [u32; 4] = [64, 32, 128, 64];

#[test]
fn bounds_is_the_rectangle_around_all_cut_to_the_frame() {
    assert_eq!(bounds(&[], (100, 100)), None);
    assert_eq!(bounds(&[A, B], (100, 100)), Some([0, 0, 100, 64]));
    assert_eq!(bounds(&[[120, 0, 160, 10]], (100, 100)), None);
}

#[test]
fn put_from_plan_carries_scroll_copy_and_conservative_present_rects_unless_owed() {
    let blit = ScrollBlit { src_x: 0, src_y: 48, dst_x: 0, dst_y: 32, width: 128, height: 64 };
    let uploads = [[0, 96, 128, 112]];
    let present = [[0, 32, 128, 112]];
    let scroll_plan = UploadPlan { blit: Some(blit), uploads: &uploads, present_rects: &present };

    let put = Put::from_plan(scroll_plan.clone(), false);
    assert_eq!(put.scroll_copy(), Some((blit, uploads.as_slice())));
    assert_eq!(put.present_rects(), Some(present.as_slice()));
    assert!(!put.is_empty());

    let owed = Put::from_plan(scroll_plan, true);
    assert_eq!(owed.scroll_copy(), None);
    assert_eq!(owed.present_rects(), None);
    assert!(!owed.is_empty());

    let plain = Put::from_plan(UploadPlan { blit: None, uploads: &present, present_rects: &present }, false);
    assert_eq!(plain.scroll_copy(), None);
    assert_eq!(plain.present_rects(), Some(present.as_slice()));

    let empty = Put::from_plan(UploadPlan { blit: None, uploads: &[], present_rects: &[] }, false);
    assert!(empty.is_empty());

    // Horizontal ScrollBlit (e.g. sidebar slide) flows cleanly through Put::Scroll too.
    let h_blit = ScrollBlit { src_x: 32, src_y: 0, dst_x: 48, dst_y: 0, width: 192, height: 128 };
    let h_uploads = [[0, 0, 48, 128]];
    let h_present = [[0, 0, 240, 128]];
    assert!(h_blit.is_valid_for((320, 128)));
    let h_put = Put::from_plan(UploadPlan { blit: Some(h_blit), uploads: &h_uploads, present_rects: &h_present }, false);
    assert_eq!(h_put.scroll_copy(), Some((h_blit, h_uploads.as_slice())));
    assert_eq!(h_put.present_rects(), Some(h_present.as_slice()));
}

#[cfg(target_os = "linux")]
mod linux {
use super::*;

#[test]
fn first_frame_paints_every_pixel_of_a_new_slot() {
    let mut slots = Slots::default();
    assert_eq!(slots.pick(), Some((0, Fill::Unknown)));
}

#[test]
fn compositor_that_releases_at_once_keeps_one_buffer_and_copies_nothing() {
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    slots.committed(at, Put::All);
    for _ in 0..4 {
        slots.released(0);
        assert_eq!(slots.pick(), Some((0, Fill::Kept)));
        slots.committed(0, Put::Rects(&[A]));
    }
}

#[test]
fn held_buffer_is_never_painted_and_the_next_takes_what_it_missed() {
    let mut slots = Slots::default();
    let (first, _) = slots.pick().unwrap();
    slots.committed(first, Put::All);
    // The compositor still reads the first: a second buffer takes the whole frame from it.
    assert_eq!(slots.pick(), Some((1, Fill::All { from: 0 })));
    slots.committed(1, Put::Rects(&[A]));
    // It let go of the first, which lacks only what the second frame changed.
    slots.released(0);
    assert_eq!(
        slots.pick(),
        Some((0, Fill::Rects { from: 1, rects: StaleRects::from_slice(&[A]) })),
    );
    slots.committed(0, Put::Rects(&[B]));
    slots.released(1);
    assert_eq!(
        slots.pick(),
        Some((1, Fill::Rects { from: 0, rects: StaleRects::from_slice(&[B]) })),
    );
}

#[test]
fn buffer_that_sat_out_two_frames_takes_both_frames_changes() {
    let mut slots = Slots::default();
    for at in 0..3 {
        assert_eq!(slots.pick().map(|p| p.0), Some(at));
        slots.committed(at, if at == 0 { Put::All } else { Put::Rects(&[A]) });
    }
    // Slot 1 was newest when slot 2 changed `A` again.
    slots.released(1);
    assert_eq!(
        slots.pick(),
        Some((1, Fill::Rects { from: 2, rects: StaleRects::from_slice(&[A]) })),
    );
    slots.committed(1, Put::Rects(&[B]));
    // Slot 0 missed the second and third frames' `A` and the fourth's `B`.
    slots.released(0);
    assert_eq!(
        slots.pick(),
        Some((0, Fill::Rects { from: 1, rects: StaleRects::from_slice(&[A, A, B]) })),
    );
}

#[test]
fn no_buffer_while_the_compositor_holds_all_three() {
    let mut slots = Slots::default();
    for _ in 0..3 {
        let (at, _) = slots.pick().unwrap();
        slots.committed(at, Put::All);
    }
    assert_eq!(slots.pick(), None);
    slots.released(1);
    assert_eq!(slots.pick(), Some((1, Fill::All { from: 2 })));
}

#[test]
fn frame_that_changed_nothing_leaves_its_buffer_free_and_newest() {
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    slots.committed(at, Put::All);
    let (second, fill) = slots.pick().unwrap();
    assert_eq!((second, fill), (1, Fill::All { from: 0 }));
    slots.painted(second);
    assert_eq!(slots.pick(), Some((1, Fill::Kept)));
}

#[test]
fn forgotten_buffers_hold_no_frame() {
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    slots.committed(at, Put::All);
    slots.released(at);
    slots.forget();
    assert_eq!(slots.pick(), Some((0, Fill::Unknown)));
}

#[test]
fn buffer_that_missed_too_many_rectangles_takes_the_whole_frame() {
    let mut slots = Slots::default();
    let (first, _) = slots.pick().unwrap();
    slots.committed(first, Put::All);
    let (second, _) = slots.pick().unwrap();
    slots.committed(second, Put::All);
    slots.released(first);
    let (third, _) = slots.pick().unwrap();
    assert_eq!(third, first);
    slots.committed(third, Put::Rects(&[A]));
    // The second now sits out forty frames of one rectangle each while the first is repainted.
    for _ in 0..40 {
        slots.released(first);
        assert_eq!(slots.pick(), Some((first, Fill::Kept)));
        slots.committed(first, Put::Rects(&[A]));
    }
    slots.released(second);
    // The newest is held, so the second is picked: past the limit it copies everything.
    assert_eq!(slots.pick(), Some((second, Fill::All { from: first })));
}

#[test]
fn wayland_slots_track_conservative_present_rects_for_scroll_put() {
    let mut slots = Slots::default();
    let (first, _) = slots.pick().unwrap();
    slots.committed(first, Put::All);
    let (second, _) = slots.pick().unwrap();
    let blit = ScrollBlit { src_x: 0, src_y: 48, dst_x: 0, dst_y: 32, width: 128, height: 64 };
    let strip = [0, 96, 128, 112];
    let moved_full = [0, 32, 128, 112];
    slots.committed(
        second,
        Put::Scroll(ScrollPut { blit, uploads: &[strip], present_rects: &[moved_full] }),
    );
    slots.released(first);
    assert_eq!(
        slots.pick(),
        Some((first, Fill::Rects { from: second, rects: StaleRects::from_slice(&[moved_full]) })),
    );
}

#[test]
fn wayland_stale_rects_stay_inline_up_to_cap_and_fall_back_to_all_past_cap() {
    assert_eq!(MISSED, 32);

    // Exactly MISSED (32) accumulated rectangles stay inline in Fill::Rects in commit order.
    let mut exact = Slots::default();
    let (first, _) = exact.pick().unwrap();
    exact.committed(first, Put::All);
    let (second, _) = exact.pick().unwrap();
    exact.committed(second, Put::All);
    exact.released(first);
    assert_eq!(exact.pick(), Some((first, Fill::All { from: second })));

    let mut expected = Vec::with_capacity(MISSED);
    for i in 0..MISSED {
        let rect = [i as u32 * 8, 0, (i as u32 + 1) * 8, 16];
        expected.push(rect);
        exact.committed(first, Put::Rects(&[rect]));
        if i + 1 < MISSED {
            exact.released(first);
            assert_eq!(exact.pick(), Some((first, Fill::Kept)));
        }
    }
    exact.released(second);
    assert_eq!(
        exact.pick(),
        Some((second, Fill::Rects { from: first, rects: StaleRects::from_slice(&expected) })),
    );

    // One rectangle past MISSED (33 total) promotes the stale slot to Fill::All.
    let mut overflow = Slots::default();
    let (s0, _) = overflow.pick().unwrap();
    overflow.committed(s0, Put::All);
    let (s1, _) = overflow.pick().unwrap();
    overflow.committed(s1, Put::All);
    overflow.released(s0);
    assert_eq!(overflow.pick(), Some((s0, Fill::All { from: s1 })));
    for i in 0..=MISSED {
        let rect = [i as u32 * 8, 0, (i as u32 + 1) * 8, 16];
        overflow.committed(s0, Put::Rects(&[rect]));
        if i < MISSED {
            overflow.released(s0);
            assert_eq!(overflow.pick(), Some((s0, Fill::Kept)));
        }
    }
    overflow.released(s1);
    assert_eq!(overflow.pick(), Some((s1, Fill::All { from: s0 })));
}

#[test]
fn wayland_shm_format_selects_argb8888_for_alpha_and_xrgb8888_for_opaque() {
    use rune_core::linux_wayland::protocol::wl_shm::Format;
    assert_eq!(super::super::wayland::shm_format(true), Format::Argb8888);
    assert_eq!(super::super::wayland::shm_format(false), Format::Xrgb8888);
}

#[test]
fn wayland_pool_layout_rejects_sizes_exceeding_i32_max_before_mmap() {
    use super::super::wayland::{PoolLayout, pool_layout};

    // Zero dimensions clamp to 1x1 (stride = 4, 3 slots = 12 bytes).
    assert_eq!(
        pool_layout((0, 0)),
        Some(PoolLayout { size: (1, 1), stride: 4, len: 12, pool_size: 12 }),
    );
    // Normal HD frame fits well inside i32::MAX.
    assert_eq!(
        pool_layout((1600, 1000)),
        Some(PoolLayout { size: (1600, 1000), stride: 6400, len: 19_200_000, pool_size: 19_200_000 }),
    );
    // Exact boundary: 12 bytes per pixel across 3 slots; floor(i32::MAX / 12) fits, +1 overflows i32::MAX.
    let max_pixels = (i32::MAX as u32) / 12;
    let at_limit = pool_layout((max_pixels, 1)).expect("max fitting width");
    assert!(at_limit.len <= i32::MAX as usize);
    assert_eq!(pool_layout((max_pixels + 1, 1)), None);
    // Oversized 16384x16384 (3 GiB across 3 slots) and u32::MAX overflow are rejected cleanly.
    assert_eq!(pool_layout((16_384, 16_384)), None);
    assert_eq!(pool_layout((u32::MAX, u32::MAX)), None);
}

#[test]
fn wayland_present_returns_false_on_fatal_flush_or_backend_error() {
    use std::io::{Error, ErrorKind};
    use rune_core::linux_wayland::backend::WaylandError;
    use rune_core::linux_wayland::backend::ProtocolError;
    use super::super::wayland::finish_present;

    let broken_pipe = WaylandError::Io(Error::new(ErrorKind::BrokenPipe, "compositor gone"));
    let would_block = WaylandError::Io(Error::new(ErrorKind::WouldBlock, "try again"));
    let interrupted = WaylandError::Io(Error::new(ErrorKind::Interrupted, "eintr"));
    let proto = WaylandError::Protocol(ProtocolError {
        code: 1,
        object_id: 7,
        object_interface: "wl_surface".into(),
        message: "invalid buffer".into(),
    });

    // Fatal I/O error on flush returns false and keeps the slot non-busy so it isn't leaked.
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    assert!(!finish_present(&mut slots, at, Put::All, Some(&broken_pipe), None));
    assert_eq!(slots.latest(), Some(0));
    assert_eq!(slots.pick(), Some((0, Fill::Kept)));

    // Fatal protocol error on backend `last_error` also returns false.
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    assert!(!finish_present(&mut slots, at, Put::Rects(&[A]), None, Some(&proto)));
    assert_eq!(slots.pick(), Some((0, Fill::Kept)));

    // Transient WouldBlock / Interrupted socket backpressure still counts as committed.
    let mut slots = Slots::default();
    let (at, _) = slots.pick().unwrap();
    assert!(finish_present(&mut slots, at, Put::All, Some(&would_block), None));
    assert_eq!(slots.pick(), Some((1, Fill::All { from: 0 })));
    assert!(finish_present(&mut slots, 1, Put::Rects(&[A]), Some(&interrupted), None));
    assert_eq!(slots.pick(), Some((2, Fill::All { from: 1 })));
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[test]
fn x11_visual_matching_supports_32bit_argb_and_24bit_opaque_fallback() {
    use super::super::x11::{PixmapFormat, VisualFormat, VisualInfo, match_visual};

    let formats = [
        PixmapFormat { depth: 24, bits_per_pixel: 32 },
        PixmapFormat { depth: 32, bits_per_pixel: 32 },
    ];
    let visuals = [
        VisualInfo { id: 0x21, depth: 24, true_color: true, rgb_masks: (0xff0000, 0xff00, 0xff) },
        VisualInfo { id: 0x42, depth: 32, true_color: true, rgb_masks: (0xff0000, 0xff00, 0xff) },
        VisualInfo { id: 0x50, depth: 32, true_color: false, rgb_masks: (0xff0000, 0xff00, 0xff) },
        VisualInfo { id: 0x60, depth: 32, true_color: true, rgb_masks: (0xff, 0xff00, 0xff0000) },
    ];

    // Transparent window on a server with a 32-bit ARGB TrueColor visual.
    assert_eq!(
        match_visual(true, &formats, &visuals, 0x42, true),
        Some(VisualFormat { depth: 32, has_alpha: true })
    );
    // Transparent window on a server with no 32-bit visual (winit fell back to 24-bit TrueColor):
    // falls back to 24-bit opaque presentation so the window paints its theme background cleanly.
    assert_eq!(
        match_visual(true, &formats, &visuals, 0x21, true),
        Some(VisualFormat { depth: 24, has_alpha: false })
    );
    // Opaque window keeps 24-bit matching only.
    assert_eq!(
        match_visual(true, &formats, &visuals, 0x21, false),
        Some(VisualFormat { depth: 24, has_alpha: false })
    );
    assert_eq!(match_visual(true, &formats, &visuals, 0x42, false), None);

    // Non-LSB byte order, non-TrueColor, wrong channel masks, or missing 32-bit pixmap format fail.
    assert_eq!(match_visual(false, &formats, &visuals, 0x42, true), None);
    assert_eq!(match_visual(true, &formats, &visuals, 0x50, true), None);
    assert_eq!(match_visual(true, &formats, &visuals, 0x60, true), None);
    assert_eq!(
        match_visual(true, &[PixmapFormat { depth: 24, bits_per_pixel: 32 }], &visuals, 0x42, true),
        None
    );
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[test]
fn x11_frame_buffer_length_is_checked_and_capped() {
    use super::super::x11::{MAX_FRAME_BYTES, frame_len};

    // B, G, R, X a pixel: width times four times height.
    assert_eq!(frame_len((1, 1)), Some(4));
    assert_eq!(frame_len((1600, 1000)), Some(6_400_000));
    // Exactly the cap (8192 x 8192) fits; one pixel more does not.
    assert_eq!(MAX_FRAME_BYTES, 256 * 1024 * 1024);
    assert_eq!(frame_len((8192, 8192)), Some(MAX_FRAME_BYTES));
    assert_eq!(frame_len((8192, 8193)), None);
    // The two clamped u16 sides (65535 x 65535: 17 GB) and u32::MAX are refused, not allocated.
    assert_eq!(frame_len((u32::from(u16::MAX), u32::from(u16::MAX))), None);
    assert_eq!(frame_len((u32::MAX, u32::MAX)), None);
    assert_eq!(frame_len((u32::MAX, 1)), None);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[test]
fn x11_strip_scratch_reuses_allocation_and_shrinks_oversized_spikes_after_quiet_frames() {
    use super::super::x11::{STRIP_RETAIN_BYTES, STRIP_SHRINK_QUIET_FRAMES, StripScratch};

    let mut scratch = StripScratch::default();

    // Steady partial-width frames within STRIP_RETAIN_BYTES reuse the exact same allocation.
    let steady = 32 * 1024;
    scratch.buf_mut().resize(steady, 1);
    let steady_ptr = scratch.buf_mut().as_ptr();
    let steady_cap = scratch.capacity();
    for _ in 0..16 {
        scratch.buf_mut().clear();
        scratch.buf_mut().resize(steady, 2);
        assert_eq!(scratch.buf_mut().as_ptr(), steady_ptr);
        scratch.end_frame(steady);
        assert_eq!(scratch.capacity(), steady_cap);
    }

    // A transient 1 MiB spike stays allocated across fewer than STRIP_SHRINK_QUIET_FRAMES quiet
    // frames so resize drags do not thrash, and resets when another large strip arrives.
    let spike = STRIP_RETAIN_BYTES * 4;
    scratch.buf_mut().clear();
    scratch.buf_mut().resize(spike, 3);
    assert!(scratch.capacity() >= spike);
    scratch.end_frame(spike);
    assert!(scratch.capacity() >= spike);

    for _ in 0..(STRIP_SHRINK_QUIET_FRAMES - 1) {
        scratch.end_frame(steady);
        assert!(scratch.capacity() >= spike);
    }
    // Another spike resets the quiet counter.
    scratch.end_frame(spike);
    for _ in 0..(STRIP_SHRINK_QUIET_FRAMES - 1) {
        scratch.end_frame(steady);
        assert!(scratch.capacity() >= spike);
    }
    // Reaching STRIP_SHRINK_QUIET_FRAMES consecutive quiet frames shrinks back to the warm cap.
    scratch.end_frame(steady);
    assert!(scratch.capacity() <= STRIP_RETAIN_BYTES);

    // Consecutive no-damage frames (end_frame(0)) also shrink an oversized spike cleanly.
    scratch.buf_mut().resize(spike, 5);
    assert!(scratch.capacity() >= spike);
    for _ in 0..STRIP_SHRINK_QUIET_FRAMES {
        scratch.end_frame(0);
    }
    assert!(scratch.capacity() <= STRIP_RETAIN_BYTES);

    // Explicit trim releases an oversized buffer immediately.
    scratch.buf_mut().resize(spike, 4);
    assert!(scratch.capacity() >= spike);
    scratch.trim();
    assert!(scratch.capacity() <= STRIP_RETAIN_BYTES);
}

}
