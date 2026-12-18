//! Verifies that `PlaneRecycler` and `NativeSurface::push_bytes_with_recycler` are publicly
//! accessible from outside `rune_media_surface` on every platform and return plane buffers once
//! the last frame handle drops.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{
    ByteFrame, ColorInfo, Format, NativeSurface, PlaneRecycler, synthetic,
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
