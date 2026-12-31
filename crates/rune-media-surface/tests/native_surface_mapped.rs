//! Verifies `MappedByteFrame` validation, `stride_bytes`, and `MappedBytes` drop lifetime.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{
    ColorInfo, Format, MappedByteFrame, MappedBytes, MappedPlane, NativeSurface, Orient,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TrackedBacking {
    data: Vec<u8>,
    drops: Arc<AtomicUsize>,
}

impl MappedBytes for TrackedBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for TrackedBacking {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn backing(len: usize, drops: &Arc<AtomicUsize>) -> Arc<dyn MappedBytes> {
    Arc::new(TrackedBacking {
        data: vec![0x42; len],
        drops: Arc::clone(drops),
    })
}

#[test]
fn mapped_nv12_lifetime_and_stride_follow_surface_and_frame_handles() {
    let surface = NativeSurface::new();
    let drops1 = Arc::new(AtomicUsize::new(0));
    let drops2 = Arc::new(AtomicUsize::new(0));

    // 8x4 NV12 with padded strides (Y stride 16 at offset 4, UV stride 16 at offset 80).
    let planes = [
        MappedPlane { offset: 4, stride: 16 },
        MappedPlane { offset: 80, stride: 16 },
    ];
    let f1 = MappedByteFrame::new(
        8,
        4,
        Format::Nv12Video,
        ColorInfo::default(),
        planes,
        backing(128, &drops1),
    )
    .expect("valid strided NV12");
    surface.push_mapped_bytes(f1, 1).expect("push f1");
    assert_eq!(drops1.load(Ordering::SeqCst), 0);

    let pinned = surface.latest_video_frame().expect("latest frame");
    assert_eq!(pinned.stride_bytes(), Some(16));
    assert!(pinned.as_bytes().is_none());

    let f2 = MappedByteFrame::new(
        4,
        2,
        Format::Bgrx,
        ColorInfo::default(),
        [MappedPlane { offset: 0, stride: 24 }, MappedPlane::default()],
        backing(40, &drops2),
    )
    .expect("valid strided BGRX");
    surface.push_mapped_bytes(f2, 2).expect("push f2");
    // Still held by `pinned`.
    assert_eq!(drops1.load(Ordering::SeqCst), 0);
    drop(pinned);
    assert_eq!(drops1.load(Ordering::SeqCst), 1);

    assert_eq!(surface.latest_video_frame().unwrap().stride_bytes(), Some(24));
    assert_eq!(drops2.load(Ordering::SeqCst), 0);
    surface.clear();
    assert_eq!(drops2.load(Ordering::SeqCst), 1);
}

#[test]
fn mapped_frame_rejects_invalid_layouts_and_drops_backing_immediately() {
    let drops = Arc::new(AtomicUsize::new(0));
    let p_ok = [
        MappedPlane { offset: 0, stride: 8 },
        MappedPlane { offset: 32, stride: 8 },
    ];

    // Zero dimension.
    assert!(MappedByteFrame::new(0, 4, Format::Bgra, ColorInfo::default(), p_ok, backing(64, &drops)).is_err());
    // Odd NV12 / P010 dimensions.
    assert!(MappedByteFrame::new(7, 4, Format::Nv12Full, ColorInfo::default(), p_ok, backing(64, &drops)).is_err());
    assert!(MappedByteFrame::new(4, 3, Format::P010Video, ColorInfo::default(), p_ok, backing(128, &drops)).is_err());
    // Undersized stride.
    assert!(
        MappedByteFrame::new(
            8,
            4,
            Format::Nv12Video,
            ColorInfo::default(),
            [MappedPlane { offset: 0, stride: 7 }, MappedPlane { offset: 32, stride: 8 }],
            backing(64, &drops),
        )
        .is_err()
    );
    // Short backing on UV plane.
    assert!(MappedByteFrame::new(8, 4, Format::Nv12Video, ColorInfo::default(), p_ok, backing(47, &drops)).is_err());
    // Offset overflow.
    assert!(
        MappedByteFrame::new(
            4,
            2,
            Format::Rgbx,
            ColorInfo::default(),
            [MappedPlane { offset: usize::MAX, stride: 16 }, MappedPlane::default()],
            backing(64, &drops),
        )
        .is_err()
    );
    assert_eq!(drops.load(Ordering::SeqCst), 6);

    // Valid P010 (4x2 -> Y row 8 bytes * 2, UV row 8 bytes * 1).
    let p010 = MappedByteFrame::new(
        4,
        2,
        Format::P010Full,
        ColorInfo::default(),
        [MappedPlane { offset: 0, stride: 16 }, MappedPlane { offset: 32, stride: 16 }],
        backing(40, &drops),
    );
    assert!(p010.is_ok());
}

#[test]
fn push_mapped_bytes_oriented_records_orient_and_rejects_invalid() {
    let surface = NativeSurface::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let make = || {
        MappedByteFrame::new(
            8,
            4,
            Format::Bgra,
            ColorInfo::default(),
            [MappedPlane { offset: 0, stride: 32 }, MappedPlane::default()],
            backing(128, &drops),
        )
        .expect("valid BGRA")
    };

    surface
        .push_mapped_bytes_oriented(make(), 1, Orient::ROTATE_270_CW)
        .expect("push oriented");
    let frame = surface.latest_video_frame().expect("latest frame");
    assert_eq!(frame.orient(), Orient::ROTATE_270_CW);
    assert_eq!(frame.coded_size(), [8, 4]);
    drop(frame);

    assert!(surface.push_mapped_bytes_oriented(make(), 2, Orient([0, 0, 0, 0])).is_err());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(surface.latest_video_frame().unwrap().orient(), Orient::ROTATE_270_CW);
}
