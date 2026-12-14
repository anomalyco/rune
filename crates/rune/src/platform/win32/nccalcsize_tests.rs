use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{NCCALCSIZE_PARAMS, WINDOWPOS};

use super::{NcCalcRect, NcCalcSize, valid_rects};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn key(r: RECT) -> [i32; 4] {
    [r.left, r.top, r.right, r.bottom]
}

fn params(rgrc: [RECT; 3]) -> NCCALCSIZE_PARAMS {
    NCCALCSIZE_PARAMS {
        rgrc,
        lppos: std::ptr::null_mut::<WINDOWPOS>(),
    }
}

/// What `DefSubclassProc` does to the buffer: the next procedure derives its own pointer from
/// `lParam` and writes the client rect in `rgrc[0]` while the handler's handle stays alive.
fn forward(lparam: LPARAM, client: RECT) {
    let theirs = std::ptr::with_exposed_provenance_mut::<NCCALCSIZE_PARAMS>(lparam as usize);
    // SAFETY: `lparam` addresses the test's live stack `NCCALCSIZE_PARAMS`; the handler holds no
    // reference to it, only a raw handle, so this write does not invalidate any borrow.
    unsafe { (&raw mut (*theirs).rgrc[0]).write(client) }
}

#[test]
fn reads_and_writes_one_rect_leaving_the_others() {
    let mut p = params([rect(1, 2, 3, 4), rect(5, 6, 7, 8), rect(9, 10, 11, 12)]);
    let lparam = (&raw mut p).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `p`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcSize::from_lparam(lparam) };
    assert_eq!(key(handle.rect(0)), [1, 2, 3, 4]);
    assert_eq!(key(handle.rect(2)), [9, 10, 11, 12]);
    handle.set_rect(0, rect(20, 30, 40, 50));
    assert_eq!(key(p.rgrc[0]), [20, 30, 40, 50]);
    assert_eq!(key(p.rgrc[1]), [5, 6, 7, 8], "untouched entries stay");
    assert_eq!(key(p.rgrc[2]), [9, 10, 11, 12], "untouched entries stay");
}

#[test]
fn custom_frame_flow_fits_locals_around_a_forward_and_writes_valid_rects() {
    // Restored custom frame dragged by its left edge: window rect 100..900 x 50..650, previous
    // client 150..900 x 50..642; the default procedure insets 8 px on the sides and bottom and a
    // 31 px caption at the top.
    let outer = rect(100, 50, 900, 650);
    let old_client = rect(150, 50, 892, 642);
    let mut p = params([outer, rect(100, 50, 900, 650), old_client]);
    let lparam = (&raw mut p).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `p`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcSize::from_lparam(lparam) };
    let (pre_outer, pre_old) = (handle.rect(0), handle.rect(2));
    forward(lparam, rect(108, 81, 892, 642));
    let def_client = handle.rect(0);
    assert_eq!(
        key(def_client),
        [108, 81, 892, 642],
        "re-reads what the next procedure wrote"
    );
    // `frame::nccalcsize_restored`: the side and bottom borders stay, the top inset goes.
    let client = RECT {
        top: pre_outer.top,
        ..def_client
    };
    handle.set_rect(0, client);
    handle.set_valid_rects(client, pre_old);
    assert_eq!(key(p.rgrc[0]), [108, 50, 892, 642]);
    assert_eq!(
        key(p.rgrc[1]),
        [150, 50, 892, 642],
        "destination is the kept overlap"
    );
    assert_eq!(
        key(p.rgrc[2]),
        [150, 50, 892, 642],
        "source equals destination: no bit shift"
    );
}

#[test]
fn standard_frame_flow_keeps_the_forwarded_client_rect() {
    let old_client = rect(10, 40, 410, 340);
    let mut p = params([rect(0, 0, 500, 400), rect(0, 0, 500, 400), old_client]);
    let lparam = (&raw mut p).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `p`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcSize::from_lparam(lparam) };
    let pre_old = handle.rect(2);
    forward(lparam, rect(8, 31, 492, 392));
    handle.set_valid_rects(handle.rect(0), pre_old);
    assert_eq!(
        key(p.rgrc[0]),
        [8, 31, 492, 392],
        "the default procedure's client rect stays"
    );
    assert_eq!(key(p.rgrc[1]), [10, 40, 410, 340]);
    assert_eq!(key(p.rgrc[2]), [10, 40, 410, 340]);
}

#[test]
fn maximized_fit_on_locals_is_what_gets_written() {
    // A maximized window hangs its 8 px frame off the display; `frame::fit_maximized` moves the
    // client top down by it and leaves a pixel for a bottom auto-hide taskbar, on a local rect.
    let outer = rect(-8, -8, 1928, 1048);
    let mut p = params([outer, outer, rect(0, 0, 1920, 1040)]);
    let lparam = (&raw mut p).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `p`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcSize::from_lparam(lparam) };
    let pre_outer = handle.rect(0);
    forward(lparam, rect(0, 23, 1920, 1040));
    let mut client = RECT {
        top: pre_outer.top,
        ..handle.rect(0)
    };
    client.top += 8;
    client.bottom -= 1;
    handle.set_rect(0, client);
    assert_eq!(key(p.rgrc[0]), [0, 0, 1920, 1039]);
    assert_eq!(
        key(p.rgrc[2]),
        [0, 0, 1920, 1040],
        "no valid rects: rgrc[2] untouched"
    );
}

#[test]
fn valid_rects_without_overlap_copy_nothing() {
    let (dest, src) = valid_rects(rect(500, 500, 600, 600), rect(0, 0, 100, 100));
    assert_eq!(key(dest), [500, 500, 500, 500]);
    assert_eq!(key(src), [500, 500, 500, 500]);
    let (dest, src) = valid_rects(rect(10, 10, 10, 50), rect(0, 0, 100, 100));
    assert_eq!(
        key(dest),
        [10, 10, 10, 10],
        "an empty new client copies nothing"
    );
    assert_eq!(key(src), [10, 10, 10, 10]);
}

/// What `DefSubclassProc` does to the `WM_NCCALCSIZE` (`wParam == 0`) buffer: the next procedure
/// derives its own pointer from `lParam` and writes the client rect while the handler's handle
/// stays alive.
fn forward_rect(lparam: LPARAM, client: RECT) {
    let theirs = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
    // SAFETY: `lparam` addresses the test's live stack `RECT`; the handler holds no reference to
    // it, only a raw handle, so this write does not invalidate any borrow.
    unsafe { theirs.write(client) }
}

#[test]
fn nc_calc_rect_restored_flow_re_reads_forwarded_rect_and_restores_top() {
    let mut r = rect(100, 50, 900, 650);
    let lparam = (&raw mut r).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `r`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcRect::from_lparam(lparam) };
    let pre_outer = handle.get();
    assert_eq!(key(pre_outer), [100, 50, 900, 650]);
    forward_rect(lparam, rect(108, 81, 892, 642));
    let def_client = handle.get();
    assert_eq!(
        key(def_client),
        [108, 81, 892, 642],
        "re-reads what the next procedure wrote"
    );
    let client = RECT {
        top: pre_outer.top,
        ..def_client
    };
    handle.set(client);
    assert_eq!(key(r), [108, 50, 892, 642]);
}

#[test]
fn nc_calc_rect_maximized_flow_fits_local_rect_around_forward() {
    let mut r = rect(-8, -8, 1928, 1048);
    let lparam = (&raw mut r).expose_provenance() as LPARAM;
    // SAFETY: `lparam` addresses `r`, live and aligned for the whole test, as an OS message would.
    let handle = unsafe { NcCalcRect::from_lparam(lparam) };
    let pre_outer = handle.get();
    forward_rect(lparam, rect(0, 23, 1920, 1040));
    let mut client = RECT {
        top: pre_outer.top,
        ..handle.get()
    };
    client.top += 8;
    client.bottom -= 1;
    handle.set(client);
    assert_eq!(key(r), [0, 0, 1920, 1039]);
}
