//! A window's CPU frame buffer: a top-down 32-bit DIB section the CPU renderer
//! (`render::cpu_boot`) paints in place, and the window's GDI redirection surface it's copied to,
//! one `BitBlt` a frame (`Blit`). Measured against every other way of getting CPU bytes
//! composed on Windows (layered windows, a WARP swap chain on the window or on a DirectComposition
//! visual, a DirectComposition surface), this is the cheapest correct one: no DLL beyond user32
//! and gdi32, about 90 µs to set up, one copy of what changed per frame, and nothing per frame that
//! allocates. The buffer keeps the last frame, which the renderer's damage tracking relies on, and
//! it's made once at the largest size the window is likely to reach (its display's), with one row
//! length: a resize then repaints only what moved and touches no new memory.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[path = "dib/damage.rs"]
pub(crate) mod damage;

#[cfg(target_os = "windows")]
use super::layered;
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_layered as layered;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
    CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, HRGN,
    RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, RestoreDC, SRCCOPY, SaveDC, SelectClipRgn, SelectObject,
    SetRectRgn,
};

/// Validates requested DIB dimensions against `MAX_LAYERED_DIM` and computes the mapped BGRA8
/// byte length matching `DibHeaderSpec::top_down_bgra`.
///
/// Returns `None` if either dimension exceeds `MAX_LAYERED_DIM` or the byte size overflows, so
/// `Dib` never stores an unclamped size larger than the section GDI actually mapped.
pub(crate) fn validated_dib_spec(
    width: u32,
    height: u32,
) -> Option<(layered::DibHeaderSpec, usize)> {
    let (width, height) = (width.max(1), height.max(1));
    if width > layered::MAX_LAYERED_DIM || height > layered::MAX_LAYERED_DIM {
        return None;
    }
    let header = layered::DibHeaderSpec::top_down_bgra(width, height);
    let (width, height) = header.dimensions();
    let byte_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))?;
    Some((header, byte_len))
}

/// Computes the initial CPU frame-buffer capacity `(width, height)` for a window of `size` on a
/// monitor of `display` physical pixels, clamping `display` to `MAX_LAYERED_DIM` so normal windows
/// on >8192 px Surround monitors still get fast CPU boot while >8192 px windows exceed the DIB cap.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const fn cpu_dib_capacity(size: (u32, u32), display: (u32, u32)) -> (u32, u32) {
    let max = layered::MAX_LAYERED_DIM;
    let display = (
        if display.0 < max { display.0 } else { max },
        if display.1 < max { display.1 } else { max },
    );
    (
        if size.0 > display.0 { size.0 } else { display.0 },
        if size.1 > display.1 { size.1 } else { display.1 },
    )
}

/// Whether `size` exceeds the maximum supported CPU DIB dimension (`MAX_LAYERED_DIM`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const fn exceeds_dib_limit(size: (u32, u32)) -> bool {
    size.0 > layered::MAX_LAYERED_DIM || size.1 > layered::MAX_LAYERED_DIM
}

/// RAII guard for a window client DC acquired via `GetDC`, released via `ReleaseDC` on drop.
#[cfg(target_os = "windows")]
struct WindowDc {
    hwnd: HWND,
    dc: HDC,
}

#[cfg(target_os = "windows")]
impl WindowDc {
    /// # Safety
    /// `hwnd` must be a live window handle owned by the calling thread.
    unsafe fn get(hwnd: HWND) -> Option<Self> {
        // SAFETY: caller guarantees `hwnd` is a valid window owned by this thread.
        let dc = unsafe { GetDC(hwnd) };
        (!dc.is_null()).then_some(Self { hwnd, dc })
    }

    fn dc(&self) -> HDC {
        self.dc
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: `self.dc` was acquired from `GetDC(self.hwnd)` and not yet released.
        unsafe {
            ReleaseDC(self.hwnd, self.dc);
        }
    }
}

/// RAII guard for `SaveDC`, restoring the DC's prior state (including clipping) via `RestoreDC`.
#[cfg(target_os = "windows")]
struct SavedDc {
    dc: HDC,
    saved: i32,
}

#[cfg(target_os = "windows")]
impl SavedDc {
    /// # Safety
    /// `dc` must remain valid until the returned `SavedDc` is dropped.
    unsafe fn save(dc: HDC) -> Option<Self> {
        // SAFETY: caller guarantees `dc` is a valid live DC.
        let saved = unsafe { SaveDC(dc) };
        (saved != 0).then_some(Self { dc, saved })
    }
}

#[cfg(target_os = "windows")]
impl Drop for SavedDc {
    fn drop(&mut self) {
        // SAFETY: `self.dc` is live and `self.saved` is the nonzero state ID from `SaveDC`.
        unsafe {
            RestoreDC(self.dc, self.saved);
        }
    }
}

/// RAII guard for an owned GDI `HRGN`, freed via `DeleteObject` on drop.
#[cfg(target_os = "windows")]
struct OwnedRgn(HRGN);

#[cfg(target_os = "windows")]
impl OwnedRgn {
    fn from_rect(rect: damage::PixelRect) -> Option<Self> {
        // SAFETY: `CreateRectRgn` accepts `i32` bounds and returns a fresh `HRGN` or null.
        let rgn = unsafe { CreateRectRgn(rect.x0 as i32, rect.y0 as i32, rect.x1 as i32, rect.y1 as i32) };
        (!rgn.is_null()).then_some(Self(rgn))
    }

    /// Builds a single GDI region equal to the union of `rects`, allocating at most two `HRGN`
    /// handles (an accumulator plus one reused scratch rect region). Returns `None` if `rects` is
    /// empty or any GDI call fails, releasing all handles on drop.
    fn from_rects(rects: &[damage::PixelRect]) -> Option<Self> {
        let (&first, rest) = rects.split_first()?;
        let acc = Self::from_rect(first)?;
        let Some((&second, tail)) = rest.split_first() else {
            return Some(acc);
        };
        let scratch = Self::from_rect(second)?;
        // SAFETY: `acc.0` and `scratch.0` are owned non-null `HRGN`s.
        if unsafe { CombineRgn(acc.0, acc.0, scratch.0, RGN_OR) } == RGN_ERROR {
            return None;
        }
        for &rect in tail {
            // SAFETY: `scratch.0` is an owned non-null `HRGN`; `SetRectRgn` updates it in place.
            let updated = unsafe {
                SetRectRgn(scratch.0, rect.x0 as i32, rect.y0 as i32, rect.x1 as i32, rect.y1 as i32)
            };
            if updated == 0 {
                return None;
            }
            // SAFETY: `acc.0` and `scratch.0` are owned non-null `HRGN`s.
            if unsafe { CombineRgn(acc.0, acc.0, scratch.0, RGN_OR) } == RGN_ERROR {
                return None;
            }
        }
        Some(acc)
    }

    fn raw(&self) -> HRGN {
        self.0
    }
}

#[cfg(target_os = "windows")]
impl Drop for OwnedRgn {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `HRGN` created by `CreateRectRgn`.
        unsafe {
            DeleteObject(self.0);
        }
    }
}

/// Copies `bounds` from `src` to `dst` at matching coordinates in one `SRCCOPY` `BitBlt`.
///
/// # Safety
/// `dst` and `src` must be valid DCs and `bounds` must lie within `src`'s backing bitmap.
#[cfg(target_os = "windows")]
unsafe fn blit_rect(dst: HDC, src: HDC, bounds: damage::PixelRect) -> i32 {
    // SAFETY: caller guarantees valid DCs and clamped coordinates within `src`.
    unsafe {
        BitBlt(
            dst,
            bounds.x0 as i32,
            bounds.y0 as i32,
            bounds.width() as i32,
            bounds.height() as i32,
            src,
            bounds.x0 as i32,
            bounds.y0 as i32,
            SRCCOPY,
        )
    }
}

/// Outcome of attempting one atomic clipped `BitBlt` (`try_clipped_blit`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipOutcome {
    /// Clipped `BitBlt` ran and succeeded.
    Blitted,
    /// Clip-region setup (`SaveDC`, region construction, or `SelectClipRgn`) failed before
    /// `BitBlt` was invoked; `dst` is restored so the caller can fall back to one unclipped
    /// bounding-box `BitBlt`.
    Fallback,
    /// Clip setup succeeded and `BitBlt` ran, but `BitBlt` itself returned failure; `dst` is
    /// restored and the caller must not issue a second `BitBlt`.
    Failed,
}

/// Executes one atomic clipped `BitBlt` over `bounds` constrained to the disjoint `rects` region
/// on `dst` (`SaveDC` / `SelectClipRgn` / one `BitBlt` / `RestoreDC`).
///
/// Distinguishes pre-`BitBlt` clip-region setup failure (`ClipOutcome::Fallback`, allowing one
/// unclipped bounding-box `BitBlt`) from a failed `BitBlt` itself (`ClipOutcome::Failed`, so the
/// caller never issues a second `BitBlt` in the same frame). In all outcomes `dst` is restored and
/// all temporary `HRGN`s are freed.
///
/// # Safety
/// `dst` and `src` must be valid DCs and `bounds` (as well as every rect in `rects`) must lie
/// within `src`'s backing bitmap.
#[cfg(target_os = "windows")]
unsafe fn try_clipped_blit(
    dst: HDC,
    src: HDC,
    bounds: damage::PixelRect,
    rects: &[damage::PixelRect],
) -> ClipOutcome {
    // SAFETY: caller guarantees `dst` is a valid DC; `SavedDc` restores it on drop.
    let Some(saved) = (unsafe { SavedDc::save(dst) }) else {
        return ClipOutcome::Fallback;
    };
    let Some(region) = OwnedRgn::from_rects(rects) else {
        return ClipOutcome::Fallback;
    };
    // SAFETY: `dst` is a valid DC and `region` is a live non-null `HRGN`. `SelectClipRgn` copies
    // the region internally, so `region` stays owned here and is freed via `DeleteObject` on drop.
    if unsafe { SelectClipRgn(dst, region.raw()) } == RGN_ERROR {
        return ClipOutcome::Fallback;
    }
    drop(region);
    // SAFETY: caller guarantees valid DCs and `bounds` clamped to `src`.
    let ok = unsafe { blit_rect(dst, src, bounds) } != 0;
    drop(saved);
    if ok { ClipOutcome::Blitted } else { ClipOutcome::Failed }
}

/// A DIB section and the memory DC it's selected into.
#[cfg(target_os = "windows")]
pub(crate) struct Dib {
    bitmap: HBITMAP,
    dc: HDC,
    old: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

#[cfg(target_os = "windows")]
impl Dib {
    /// A `width` x `height` buffer: B, G, R, A bytes, `width * 4` per row (`stride`), top row
    /// first; the window's client area is its top-left part. Its pages are untouched until
    /// something writes them. None when dimensions exceed `MAX_LAYERED_DIM` or GDI refuses.
    pub(crate) fn new(width: u32, height: u32) -> Option<Dib> {
        let (header, byte_len) = validated_dib_spec(width, height)?;
        let (width, height) = header.dimensions();
        debug_assert_eq!(byte_len, width as usize * height as usize * 4);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: header.width,
                biHeight: header.height,
                biPlanes: header.planes,
                biBitCount: header.bit_count,
                biCompression: header.compression,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: `info` describes a 32 bpp top-down DIB; GDI writes the bits pointer.
        unsafe {
            let bitmap = CreateDIBSection(std::ptr::null_mut(), &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() {
                return None;
            }
            if bits.is_null() {
                DeleteObject(bitmap);
                return None;
            }
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                DeleteObject(bitmap);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            Some(Dib { bitmap, dc, old, bits: bits.cast(), width, height })
        }
    }

    /// Whether a client area of `size` fits in it.
    pub(crate) fn fits(&self, size: (u32, u32)) -> bool { size.0 <= self.width && size.1 <= self.height }

    /// Bytes from one row to the next.
    pub(crate) fn stride(&self) -> usize { self.width as usize * 4 }

    /// Memory DC with this DIB selected, for `UpdateLayeredWindowIndirect`.
    pub(crate) fn dc(&self) -> HDC { self.dc }

    /// Allocated dimensions `(width, height)` in pixels.
    pub(crate) fn size(&self) -> (u32, u32) { (self.width, self.height) }

    /// The pixels, for the renderer to paint into.
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the section holds width * height * 4 bytes for as long as `self` lives, and
        // `&mut self` keeps any other access out.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4) }
    }

    /// Writes every page of the first `rows` rows once, so the first frame's paint doesn't take a
    /// fault per 4 KiB. Meant for a worker while the frame is laid out (`Prefault`).
    fn touch(&self, rows: u32) {
        let len = self.stride() * rows.min(self.height) as usize;
        let mut at = 0;
        while at < len {
            // SAFETY: inside the section; a volatile write of the byte already there.
            unsafe { std::ptr::write_volatile(self.bits.add(at), std::ptr::read_volatile(self.bits.add(at))) };
            at += 4096;
        }
    }

    /// Copies what `blit` says of the buffer to the window's client area of `client` pixels, at
    /// the same place, in at most one visible `BitBlt`. Returns [`PresentOutcome::Blitted`] when
    /// `GetDC` and a non-empty `BitBlt` succeeded, [`PresentOutcome::Empty`] when a dirty-rect
    /// blit had no in-bounds pixels to copy, and [`PresentOutcome::Failed`] when acquiring the
    /// window DC or `BitBlt` failed or a `Blit::All` target had zero area.
    pub(crate) fn present(&self, hwnd: HWND, client: (u32, u32), blit: Blit<'_>) -> PresentOutcome {
        let size = (client.0.min(self.width), client.1.min(self.height));
        let plan = match blit {
            Blit::Rects(rects) => damage::plan_damage(rects, size),
            Blit::All => damage::plan_all(size),
        };
        let empty = match blit {
            Blit::Rects(_) => PresentOutcome::Empty,
            Blit::All => PresentOutcome::Failed,
        };
        if plan == damage::BlitPlan::Empty {
            return empty;
        }
        // SAFETY: `hwnd` is a window this thread owns; `WindowDc` releases it before returning.
        let Some(window) = (unsafe { WindowDc::get(hwnd) }) else {
            return PresentOutcome::Failed;
        };
        let blitted = match plan {
            damage::BlitPlan::Empty => return empty,
            damage::BlitPlan::Bounds(bounds) => {
                // SAFETY: `window` and `self.dc` are valid DCs and `bounds` fits inside `self`.
                unsafe { blit_rect(window.dc(), self.dc, bounds) != 0 }
            }
            damage::BlitPlan::Clipped { bounds, .. } => {
                // SAFETY: `window` and `self.dc` are valid DCs and `bounds` + `rects` fit inside `self`.
                match unsafe { try_clipped_blit(window.dc(), self.dc, bounds, plan.rects()) } {
                    ClipOutcome::Blitted => true,
                    ClipOutcome::Failed => false,
                    ClipOutcome::Fallback => {
                        // SAFETY: `try_clipped_blit` failed during clip setup before calling
                        // `BitBlt`, restored `window`, and freed temporary regions; fall back to
                        // one plain bounding-box `BitBlt`.
                        unsafe { blit_rect(window.dc(), self.dc, bounds) != 0 }
                    }
                }
            }
        };
        if blitted { PresentOutcome::Blitted } else { PresentOutcome::Failed }
    }
}

/// Outcome of presenting a CPU DIB frame to a window via GDI (`Dib::present`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentOutcome {
    /// A non-empty region was copied via `BitBlt`.
    Blitted,
    /// A dirty-rect blit had no in-bounds pixels to copy; not a failure.
    Empty,
    /// Acquiring the window DC or `BitBlt` failed, or a `Blit::All` target had zero area;
    /// caller must keep state uncopied and retry.
    Failed,
}

/// What a frame copies to the window (`Dib::present`).
#[cfg(target_os = "windows")]
pub(crate) enum Blit<'a> {
    /// Dirty rectangles copied in one atomic `BitBlt` (nothing when empty). Sparse disjoint sets
    /// clip the destination DC via `SaveDC` / `SelectClipRgn` / `RestoreDC` and fall back to one
    /// unclipped bounding-box `BitBlt` when dense, capped, or clipping fails. DWM can compose
    /// between separate `BitBlt`s: on the visible desktop one copy per rect showed 1-15 torn
    /// frames in 600, one per frame none.
    Rects(&'a [[u32; 4]]),
    /// The whole client area: the window changed size, was exposed, or shows its first frame.
    All,
}

#[cfg(target_os = "windows")]
impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: the DC and bitmap are ours; the bitmap leaves the DC before both go.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}

// SAFETY: a DIB section and a memory DC aren't tied to the thread that made them; the buffer moves
// to a worker to be touched (`Prefault`) or freed, never used from two threads at once.
#[cfg(target_os = "windows")]
unsafe impl Send for Dib {}

/// A new buffer's pages written on a worker while the first frame is laid out: painting into
/// never-touched memory costs a page fault per 4 KiB (20.7 MB at 2880 x 1800, about 8,000 µs on
/// one thread). `take` waits for the worker; None if no worker could start, when the caller makes
/// another buffer and the frame takes the faults.
#[cfg(target_os = "windows")]
pub(crate) struct Prefault(Option<std::thread::JoinHandle<Dib>>);

#[cfg(target_os = "windows")]
impl Prefault {
    /// Touches the first `rows` rows, the ones the first frame paints.
    pub(crate) fn start(dib: Dib, rows: u32) -> Prefault {
        let worker = std::thread::Builder::new().name("rune-dib-touch".into()).spawn(move || { dib.touch(rows); dib });
        if let Err(error) = &worker { eprintln!("rune: could not start the frame buffer's worker: {error}"); }
        Prefault(worker.ok())
    }

    pub(crate) fn take(self) -> Option<Dib> {
        self.0.and_then(|w| w.join().ok())
    }
}

/// Frees a buffer on a worker (`VirtualFree` of up to tens of MB), off the UI thread.
#[cfg(target_os = "windows")]
pub(crate) fn free_later(dib: Dib) {
    if let Err(error) = std::thread::Builder::new().name("rune-dib-free".into()).spawn(move || drop(dib)) {
        eprintln!("rune: could not free the frame buffer on a worker: {error}");
    }
}

#[cfg(test)]
#[path = "dib_tests.rs"]
mod tests;
