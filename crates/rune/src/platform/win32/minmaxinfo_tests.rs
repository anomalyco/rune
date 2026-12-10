use windows_sys::Win32::Foundation::{LPARAM, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::MINMAXINFO;

use super::MinMaxInfo;

fn point(x: i32, y: i32) -> POINT {
    POINT { x, y }
}

fn key(p: POINT) -> (i32, i32) {
    (p.x, p.y)
}

fn info(min: POINT, max: POINT) -> MINMAXINFO {
    MINMAXINFO {
        ptReserved: point(1, 2),
        ptMaxSize: point(3, 4),
        ptMaxPosition: point(5, 6),
        ptMinTrackSize: min,
        ptMaxTrackSize: max,
    }
}

/// What `DefSubclassProc` does to the buffer: the next procedure (winit) derives its own pointer
/// from `lParam` and sets track sizes sized for a standard title bar while the handler's handle
/// stays alive.
fn forward(lparam: LPARAM, min: POINT, max: POINT) {
    let theirs = std::ptr::with_exposed_provenance_mut::<MINMAXINFO>(lparam as usize);
    // SAFETY: `lparam` addresses the test's live stack `MINMAXINFO`; the handler holds no
    // reference to it, only a raw handle, so these writes do not invalidate any borrow.
    unsafe {
        (&raw mut (*theirs).ptMinTrackSize).write(min);
        (&raw mut (*theirs).ptMaxTrackSize).write(max);
    }
}

#[test]
fn reads_and_writes_track_heights_leaving_other_fields() {
    let mut m = info(point(10, 20), point(30, 40));
    let lparam = (&raw mut m).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `m`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { MinMaxInfo::from_lparam(lparam) };
    assert_eq!(handle.track_heights(), (20, 40));
    handle.set_track_heights(25, 45);
    assert_eq!(key(m.ptMinTrackSize), (10, 25), "only the height changes");
    assert_eq!(key(m.ptMaxTrackSize), (30, 45), "only the height changes");
    assert_eq!(key(m.ptReserved), (1, 2), "untouched fields stay");
    assert_eq!(key(m.ptMaxSize), (3, 4), "untouched fields stay");
    assert_eq!(key(m.ptMaxPosition), (5, 6), "untouched fields stay");
}

#[test]
fn custom_frame_flow_reads_before_and_after_a_forward() {
    // Windows proposes its defaults; winit then sets a 400 x 300 minimum client plus a standard
    // frame (8 px sides and bottom, 31 px caption) and a 1928 x 1080 maximum.
    let mut m = info(point(136, 39), point(1940, 1100));
    let lparam = (&raw mut m).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `m`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { MinMaxInfo::from_lparam(lparam) };
    let (min, max) = handle.track_heights();
    forward(lparam, point(416, 339), point(1928, 1080));
    let (set_min, set_max) = handle.track_heights();
    assert_eq!(
        (set_min, set_max),
        (339, 1080),
        "re-reads what the next procedure wrote"
    );
    // `frame::adjust_track_height`: a height winit changed loses the removed caption (31 px).
    let adjust = |before: i32, after: i32| {
        if after == before {
            after
        } else {
            (after - 31).max(1)
        }
    };
    handle.set_track_heights(adjust(min, set_min), adjust(max, set_max));
    assert_eq!(key(m.ptMinTrackSize), (416, 308));
    assert_eq!(key(m.ptMaxTrackSize), (1928, 1049));
    assert_eq!(key(m.ptMaxSize), (3, 4), "untouched fields stay");
}

#[test]
fn unchanged_heights_are_written_back_as_they_were() {
    let mut m = info(point(136, 39), point(1940, 1100));
    let lparam = (&raw mut m).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `m`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { MinMaxInfo::from_lparam(lparam) };
    let before = handle.track_heights();
    forward(lparam, point(136, 39), point(1940, 1100));
    let after = handle.track_heights();
    assert_eq!(before, after, "the next procedure set nothing new");
    handle.set_track_heights(after.0, after.1);
    assert_eq!(key(m.ptMinTrackSize), (136, 39));
    assert_eq!(key(m.ptMaxTrackSize), (1940, 1100));
}
