//! Verifies that `PlaneRecycler` and `NativeSurface::push_bytes_with_recycler` are publicly
//! accessible from outside `rune_media_surface` on every platform and return plane buffers once
//! the last frame handle drops.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{
    ByteFrame, ColorGamut, ColorInfo, DEFAULT_HDR_PEAK_NITS, Format, Matrix, NativeSurface, Orient,
    PQ_PEAK_NITS, PlaneRecycler, SDR_REFERENCE_WHITE_NITS, StridedByteFrame, Transfer, synthetic,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct RecordingRecycler {
    returned: Mutex<Vec<[Vec<u8>; 2]>>,
}

impl RecordingRecycler {
    fn take_all(&self) -> Vec<[Vec<u8>; 2]> {
        std::mem::take(&mut *self.returned.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl PlaneRecycler for RecordingRecycler {
    fn recycle(&self, planes: [Vec<u8>; 2]) {
        self.returned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(planes);
    }
}

#[test]
fn push_bytes_with_recycler_returns_planes_on_replace_and_clear() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());

    let first = synthetic(8, 4, 1);
    let first_ptr = first.planes[0].as_ptr();
    let first_cap = first.planes[0].capacity();
    surface
        .push_bytes_with_recycler(first, 1, Arc::clone(&recycler) as Arc<dyn PlaneRecycler>)
        .expect("push first frame");
    assert!(recycler.take_all().is_empty());

    surface
        .push_bytes_with_recycler(
            synthetic(8, 4, 2),
            2,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
        )
        .expect("push second frame");
    let recycled = recycler.take_all();
    assert_eq!(recycled.len(), 1);
    assert_eq!(recycled[0][0].as_ptr(), first_ptr);
    assert_eq!(recycled[0][0].capacity(), first_cap);

    surface.clear();
    assert_eq!(recycler.take_all().len(), 1);
}

#[test]
fn push_bytes_with_recycler_waits_for_last_frame_handle_drop() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());

    surface
        .push_bytes_with_recycler(
            synthetic(4, 4, 1),
            1,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
        )
        .expect("push first frame");
    let held = surface.latest().expect("frame published");

    surface
        .push_bytes(synthetic(4, 4, 2), 2)
        .expect("replace with unrecycled frame");
    assert!(
        recycler.take_all().is_empty(),
        "planes must stay owned while a consumer still holds the frame handle"
    );

    surface.clear();
    assert!(recycler.take_all().is_empty());

    drop(held);
    assert_eq!(recycler.take_all().len(), 1);
}

#[test]
fn push_bytes_with_recycler_returns_planes_on_surface_drop() {
    let recycler = Arc::new(RecordingRecycler::default());
    {
        let surface = NativeSurface::new();
        surface
            .push_bytes_with_recycler(
                synthetic(4, 4, 3),
                1,
                Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
            )
            .expect("push frame");
    }
    assert_eq!(recycler.take_all().len(), 1);
}

#[test]
fn push_bytes_with_recycler_returns_planes_immediately_on_validation_error() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());
    let buf = vec![0_u8; 4];
    let ptr = buf.as_ptr();
    let bad = ByteFrame {
        width: 8,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [buf, Vec::new()],
    };

    assert!(
        surface
            .push_bytes_with_recycler(bad, 9, Arc::clone(&recycler) as Arc<dyn PlaneRecycler>)
            .is_err()
    );
    let recycled = recycler.take_all();
    assert_eq!(recycled.len(), 1);
    assert_eq!(recycled[0][0].as_ptr(), ptr);
}

#[test]
fn recycle_runs_outside_surface_mailbox_lock() {
    struct Reentrant {
        surface: NativeSurface,
        seen: Mutex<usize>,
    }

    impl PlaneRecycler for Reentrant {
        fn recycle(&self, _planes: [Vec<u8>; 2]) {
            let _rev = self.surface.revision();
            *self.seen.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        }
    }

    let surface = NativeSurface::new();
    let recycler = Arc::new(Reentrant {
        surface: surface.clone(),
        seen: Mutex::new(0),
    });
    surface
        .push_bytes_with_recycler(
            synthetic(4, 4, 1),
            1,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
        )
        .expect("push first");
    surface
        .push_bytes(synthetic(4, 4, 2), 2)
        .expect("replace without deadlocking");
    assert_eq!(*recycler.seen.lock().unwrap_or_else(|e| e.into_inner()), 1);
}

#[cfg(panic = "unwind")]
#[test]
fn panicking_recycler_does_not_unwind_through_drop() {
    struct PanickingRecycler;

    impl PlaneRecycler for PanickingRecycler {
        fn recycle(&self, _planes: [Vec<u8>; 2]) {
            panic!("recycler panic must be caught on drop");
        }
    }

    let surface = NativeSurface::new();
    surface
        .push_bytes_with_recycler(synthetic(4, 4, 1), 1, Arc::new(PanickingRecycler))
        .expect("push frame");
    surface.clear();
}

#[cfg(panic = "unwind")]
#[test]
fn panicking_recycler_does_not_unwind_on_validation_error() {
    struct PanickingRecycler;

    impl PlaneRecycler for PanickingRecycler {
        fn recycle(&self, _planes: [Vec<u8>; 2]) {
            panic!("recycler panic must be caught on validation rejection");
        }
    }

    let surface = NativeSurface::new();
    let bad = ByteFrame {
        width: 8,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0_u8; 4], Vec::new()],
    };
    assert!(
        surface
            .push_bytes_with_recycler(bad, 10, Arc::new(PanickingRecycler))
            .is_err()
    );
}

#[test]
fn push_strided_bytes_with_recycler_returns_untouched_storage_on_replace_and_rejection() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());

    let mut padded = vec![0xDE, 0xAD, 0xBE, 0xEF].repeat(8);
    padded[0..4].copy_from_slice(&[255, 0, 0, 0x00]);
    padded[16..20].copy_from_slice(&[0, 0, 255, 0x42]);
    let snapshot = padded.clone();
    let ptr = padded.as_ptr();
    let cap = padded.capacity();

    let first = ByteFrame::new(3, 2, Format::Rgbx, ColorInfo::default(), [padded, Vec::new()])
        .with_stride_bytes(16);
    surface
        .push_strided_bytes_with_recycler(first, 1, Arc::clone(&recycler) as Arc<dyn PlaneRecycler>)
        .expect("push strided rgbx");
    assert!(recycler.take_all().is_empty());

    let second = StridedByteFrame::new(
        ByteFrame::new(3, 2, Format::Bgrx, ColorInfo::default(), [vec![0u8; 28], Vec::new()]),
        16,
    );
    surface
        .push_strided_bytes_with_recycler(second, 2, Arc::clone(&recycler) as Arc<dyn PlaneRecycler>)
        .expect("replace with exact-boundary bgrx");
    let recycled = recycler.take_all();
    assert_eq!(recycled.len(), 1);
    assert_eq!(recycled[0][0].as_ptr(), ptr);
    assert_eq!(recycled[0][0].capacity(), cap);
    assert_eq!(recycled[0][0], snapshot, "source bytes and sentinel padding must stay untouched");

    // Rejections (short buffer, undersized stride, overflow, non-empty plane 1, bad orient) recycle immediately.
    let bad_cases = [
        (3, 2, Format::Rgbx, 27, 0, 16, Orient::UP),
        (3, 2, Format::Bgrx, 32, 0, 11, Orient::UP),
        (3, 2, Format::Rgbx, 32, 0, 0, Orient::UP),
        (1, 2, Format::Rgbx, 16, 0, usize::MAX, Orient::UP),
        (1, 3, Format::Bgrx, 16, 0, (usize::MAX / 2) + 1, Orient::UP),
        (3, 0, Format::Rgbx, 32, 0, 16, Orient::UP),
        (3, 2, Format::Rgbx, 32, 4, 16, Orient::UP),
        (2, 2, Format::Nv12Video, 4, 2, 2, Orient::UP),
        (3, 2, Format::Rgbx, 32, 0, 16, Orient([0, 0, 0, 0])),
    ];
    for (idx, (w, h, fmt, p0, p1, stride, orient)) in bad_cases.into_iter().enumerate() {
        let buf = vec![0x55u8; p0];
        let bad_ptr = buf.as_ptr();
        let bad = ByteFrame::new(w, h, fmt, ColorInfo::default(), [buf, vec![0u8; p1]])
            .with_stride_bytes(stride);
        assert!(
            surface
                .push_strided_bytes_oriented_with_recycler(
                    bad,
                    10 + idx as u64,
                    orient,
                    Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
                )
                .is_err(),
            "case {idx} must fail"
        );
        let returned = recycler.take_all();
        assert_eq!(returned.len(), 1, "case {idx} must recycle immediately");
        assert_eq!(returned[0][0].as_ptr(), bad_ptr, "case {idx} pointer mismatch");
    }

    surface.clear();
    assert_eq!(recycler.take_all().len(), 1);
}

#[test]
fn push_bytes_with_recycler_and_peak_nits_recycles_planes_and_sanitizes_peak() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());

    // Default `push_bytes_with_recycler` continues to leave `hdr_peak_nits` unset.
    surface
        .push_bytes_with_recycler(
            synthetic(4, 4, 0),
            1,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
        )
        .expect("push default recycled frame");
    assert_eq!(surface.latest_video_frame().unwrap().hdr_peak_nits(), None);

    // Biplanar 10-bit P010 HDR frame with explicit peak nits preserves both planes and peak.
    let p010_color = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let y_plane = vec![0x40_u8; 4 * 4 * 2];
    let uv_plane = vec![0x80_u8; 4 * 2 * 2];
    let y_ptr = y_plane.as_ptr();
    let y_cap = y_plane.capacity();
    let uv_ptr = uv_plane.as_ptr();
    let uv_cap = uv_plane.capacity();
    let hdr_frame = ByteFrame::new(4, 4, Format::P010Video, p010_color, [y_plane, uv_plane]);

    surface
        .push_bytes_with_recycler_and_peak_nits(
            hdr_frame,
            2,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
            4000.0,
        )
        .expect("push p010 hdr frame with recycler and peak nits");
    // Replacing frame 1 returned frame 1's planes immediately.
    assert_eq!(recycler.take_all().len(), 1);

    let held = surface.latest_video_frame().expect("published hdr frame");
    assert_eq!(held.hdr_peak_nits(), Some(4000.0));
    assert_eq!(held.format(), Format::P010Video);

    // Replacing while `held` is alive must defer recycling until `held` drops, and sanitize peak.
    for (idx, (input, expected)) in [
        (f32::NAN, DEFAULT_HDR_PEAK_NITS),
        (0.0, DEFAULT_HDR_PEAK_NITS),
        (-500.0, DEFAULT_HDR_PEAK_NITS),
        (100.0, SDR_REFERENCE_WHITE_NITS),
        (50_000.0, PQ_PEAK_NITS),
    ]
    .into_iter()
    .enumerate()
    {
        surface
            .push_bytes_with_recycler_and_peak_nits(
                synthetic(4, 4, idx as u64 + 10),
                10 + idx as u64,
                Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
                input,
            )
            .expect("push sanitized peak frame");
        assert_eq!(
            surface.latest_video_frame().unwrap().hdr_peak_nits(),
            Some(expected),
            "peak_nits={input:?}"
        );
    }
    // The 4 replaced sanitized frames returned, while `held` still owns the P010 planes.
    let returned_before_drop = recycler.take_all();
    assert_eq!(returned_before_drop.len(), 4);
    assert!(returned_before_drop.iter().all(|p| p[0].as_ptr() != y_ptr));

    drop(held);
    let returned_p010 = recycler.take_all();
    assert_eq!(returned_p010.len(), 1);
    assert_eq!(returned_p010[0][0].as_ptr(), y_ptr);
    assert_eq!(returned_p010[0][0].capacity(), y_cap);
    assert_eq!(returned_p010[0][1].as_ptr(), uv_ptr);
    assert_eq!(returned_p010[0][1].capacity(), uv_cap);

    // Validation rejection recycles planes immediately without disturbing the latched frame.
    let bad_y = vec![0_u8; 6];
    let bad_y_ptr = bad_y.as_ptr();
    let bad = ByteFrame::new(3, 3, Format::P010Video, p010_color, [bad_y, vec![0_u8; 4]]);
    assert!(
        surface
            .push_bytes_with_recycler_and_peak_nits(
                bad,
                99,
                Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
                2000.0,
            )
            .is_err()
    );
    let rejected = recycler.take_all();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0][0].as_ptr(), bad_y_ptr);
    assert_eq!(
        surface.latest_video_frame().unwrap().hdr_peak_nits(),
        Some(PQ_PEAK_NITS)
    );

    surface.clear();
    assert_eq!(recycler.take_all().len(), 1);
}
