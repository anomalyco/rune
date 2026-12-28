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
fn push_bytes_with_recycler_and_peak_nits_preserves_peak_and_recycles() {
    let surface = NativeSurface::new();
    let recycler = Arc::new(RecordingRecycler::default());
    let pq_color = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let make_p010 = |w: u32, h: u32| {
        let y_len = (w as usize) * (h as usize) * 2;
        let uv_len = (w as usize) * (h as usize);
        ByteFrame::new(w, h, Format::P010Video, pq_color, [vec![0u8; y_len], vec![0u8; uv_len]])
    };

    let first = make_p010(8, 4);
    let y_ptr = first.planes[0].as_ptr();
    let y_cap = first.planes[0].capacity();
    let uv_ptr = first.planes[1].as_ptr();
    let uv_cap = first.planes[1].capacity();
    surface
        .push_bytes_with_recycler_and_peak_nits(
            first,
            1,
            Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
            4000.0,
        )
        .expect("push P010 PQ frame with recycler and peak nits");
    let vf = surface.latest_video_frame().expect("published frame");
    assert_eq!(vf.hdr_peak_nits(), Some(4000.0));
    assert!(recycler.take_all().is_empty());

    // Replacing keeps the old buffers alive while `vf` is held, then recycles once `vf` drops.
    for (idx, (raw_peak, expected)) in [
        (f32::NAN, DEFAULT_HDR_PEAK_NITS),
        (0.0, DEFAULT_HDR_PEAK_NITS),
        (50.0, SDR_REFERENCE_WHITE_NITS),
        (50_000.0, PQ_PEAK_NITS),
    ]
    .into_iter()
    .enumerate()
    {
        surface
            .push_bytes_with_recycler_and_peak_nits(
                make_p010(8, 4),
                2 + idx as u64,
                Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
                raw_peak,
            )
            .expect("push sanitized peak");
        assert_eq!(
            surface.latest_video_frame().expect("latest").hdr_peak_nits(),
            Some(expected),
            "peak {raw_peak} should sanitize to {expected}",
        );
    }
    // The 3 intermediate frames recycled when replaced; `first` still waits on `vf`.
    assert_eq!(recycler.take_all().len(), 3);
    drop(vf);
    let first_recycled = recycler.take_all();
    assert_eq!(first_recycled.len(), 1);
    assert_eq!((first_recycled[0][0].as_ptr(), first_recycled[0][0].capacity()), (y_ptr, y_cap));
    assert_eq!((first_recycled[0][1].as_ptr(), first_recycled[0][1].capacity()), (uv_ptr, uv_cap));

    // Validation rejection (odd P010 width) recycles planes immediately without overwriting latest.
    let bad = make_p010(3, 4);
    let bad_ptr = bad.planes[0].as_ptr();
    assert!(
        surface
            .push_bytes_with_recycler_and_peak_nits(
                bad,
                99,
                Arc::clone(&recycler) as Arc<dyn PlaneRecycler>,
                1000.0,
            )
            .is_err()
    );
    let rejected = recycler.take_all();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0][0].as_ptr(), bad_ptr);
    assert_eq!(surface.latest_video_frame().expect("unchanged").hdr_peak_nits(), Some(PQ_PEAK_NITS));

    surface.clear();
    assert_eq!(recycler.take_all().len(), 1);
}
