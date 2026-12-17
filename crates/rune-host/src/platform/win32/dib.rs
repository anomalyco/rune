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

#[cfg(target_os = "windows")]
#[path = "dib/async_present.rs"]
mod async_present;
#[path = "dib/damage.rs"]
#[doc(hidden)] pub mod damage;
#[path = "dib/sync.rs"]
#[doc(hidden)] pub mod sync;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use async_present::AsyncPresenter;

#[cfg(target_os = "windows")]
use super::layered;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
use crate::platform::win32_layered as layered;

#[cfg(target_os = "windows")]
use rune_win32::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use rune_win32::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
    CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
    HRGN, RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, SRCCOPY, SelectClipRgn, SelectObject, SetRectRgn,
};

/// Validates requested DIB dimensions against `MAX_LAYERED_DIM` and computes the mapped BGRA8
/// byte length matching `DibHeaderSpec::top_down_bgra`.
///
/// Returns `None` if either dimension exceeds `MAX_LAYERED_DIM` or the byte size overflows, so
/// `Dib` never stores an unclamped size larger than the section GDI actually mapped.
#[doc(hidden)] pub fn validated_dib_spec(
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
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn cpu_dib_capacity(size: (u32, u32), display: (u32, u32)) -> (u32, u32) {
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
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn exceeds_dib_limit(size: (u32, u32)) -> bool {
    size.0 > layered::MAX_LAYERED_DIM || size.1 > layered::MAX_LAYERED_DIM
}

/// Visits one byte offset on each 4 KiB page intersecting the top-left `row_bytes` × `rows`
/// region of a top-down buffer starting at `base_addr` with row pitch `stride`, in strictly
/// ascending order and at most once per page.
///
/// Clamps `row_bytes` to `stride`, skips zero-area regions and unused trailing padding pages
/// outside the visible width, and stops cleanly if arithmetic would overflow `usize`. Every
/// yielded offset `at` satisfies `at / stride < rows` and `at % stride < row_bytes.min(stride)`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn for_each_visible_page(
    base_addr: usize,
    stride: usize,
    row_bytes: usize,
    rows: usize,
    mut visit: impl FnMut(usize),
) {
    let width = row_bytes.min(stride);
    if width == 0 || rows == 0 {
        return;
    }
    let base_mod = base_addr & 4095;
    if width == stride {
        let Some(total) = rows.checked_mul(stride) else {
            return;
        };
        let Some(end) = base_mod.checked_add(total - 1) else {
            return;
        };
        visit(0);
        for page in 1..=(end >> 12) {
            visit((page << 12) - base_mod);
        }
        return;
    }
    let mut next_page: usize = 0;
    for y in 0..rows {
        let Some(row_start) = y.checked_mul(stride) else {
            return;
        };
        let Some(first_virt) = base_mod.checked_add(row_start) else {
            return;
        };
        let Some(last_virt) = first_virt.checked_add(width - 1) else {
            return;
        };
        let last_page = last_virt >> 12;
        for page in (first_virt >> 12).max(next_page)..=last_page {
            visit(row_start.max((page << 12).saturating_sub(base_mod)));
        }
        next_page = last_page.saturating_add(1);
    }
}

/// RAII guard for a window client DC acquired via `GetDC`, released via `ReleaseDC` on drop.
#[cfg(target_os = "windows")]
struct WindowDc {
    hwnd: HWND,
    #[doc(hidden)] pub dc: HDC,
}

#[cfg(target_os = "windows")]
impl WindowDc {
    /// # Safety
    /// `hwnd` must remain a live window handle until the returned `WindowDc` is dropped, and the
    /// returned `WindowDc` must be dropped on the same thread that called `get`.
    unsafe fn get(hwnd: HWND) -> Option<Self> {
        // SAFETY: caller guarantees `hwnd` remains live while `WindowDc` is held and `Drop` runs
        // on this thread; `GetDC` acquires a common DC without sending window messages.
        let dc = unsafe { GetDC(hwnd) };
        (!dc.is_null()).then_some(Self { hwnd, dc })
    }

    #[doc(hidden)] pub fn dc(&self) -> HDC {
        self.dc
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: `self.dc` was acquired from `GetDC(self.hwnd)` on this thread and not yet
        // released, and `self.hwnd` is still live.
        unsafe {
            ReleaseDC(self.hwnd, self.dc);
        }
    }
}

/// RAII guard that clears any application-defined clipping region on `dc` via
/// `SelectClipRgn(dc, null)` on drop without `SaveDC`/`RestoreDC` kernel stack churn.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct ClipGuard {
    #[doc(hidden)] pub dc: HDC,
}

#[cfg(target_os = "windows")]
impl Drop for ClipGuard {
    fn drop(&mut self) {
        // SAFETY: `self.dc` remains live for the guard's scope; passing a null `HRGN` removes the
        // DC's application clipping region cleanly.
        unsafe {
            SelectClipRgn(self.dc, std::ptr::null_mut());
        }
    }
}

/// Two lazily created, persistent GDI `HRGN` handles (`acc` + `scratch`) owned by a [`Dib`].
///
/// After the first clipped frame allocates them once via `CreateRectRgn`, subsequent frames rewrite
/// them in place with `SetRectRgn` + `CombineRgn`, eliminating per-frame kernel GDI handle
/// create/delete churn. Destroyed in [`Drop`].
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct ClipRgnCache {
    #[doc(hidden)] pub acc: HRGN,
    #[doc(hidden)] pub scratch: HRGN,
}

#[cfg(target_os = "windows")]
impl Default for ClipRgnCache {
    fn default() -> Self {
        Self { acc: std::ptr::null_mut(), scratch: std::ptr::null_mut() }
    }
}

#[cfg(target_os = "windows")]
impl ClipRgnCache {
    /// Sets `slot` to `rect`, creating its `HRGN` once on first use and updating in place with
    /// `SetRectRgn` thereafter.
    fn set_rect(slot: &mut HRGN, rect: damage::PixelRect) -> Option<HRGN> {
        let (x0, y0, x1, y1) = (rect.x0 as i32, rect.y0 as i32, rect.x1 as i32, rect.y1 as i32);
        if slot.is_null() {
            // SAFETY: `CreateRectRgn` accepts `i32` bounds and returns a fresh `HRGN` or null.
            let rgn = unsafe { CreateRectRgn(x0, y0, x1, y1) };
            if rgn.is_null() {
                return None;
            }
            *slot = rgn;
        } else {
            // SAFETY: `*slot` is an owned non-null `HRGN`; `SetRectRgn` resets it in place.
            if unsafe { SetRectRgn(*slot, x0, y0, x1, y1) } == 0 {
                return None;
            }
        }
        Some(*slot)
    }

    /// Updates `self.acc` in place to the union of `rects`, lazily creating at most two persistent
    /// `HRGN`s (`acc` and `scratch`). Returns `None` if `rects` is empty or any GDI region call
    /// fails.
    fn union_rects(&mut self, rects: &[damage::PixelRect]) -> Option<HRGN> {
        let (&first, rest) = rects.split_first()?;
        let acc = Self::set_rect(&mut self.acc, first)?;
        for &rect in rest {
            let scratch = Self::set_rect(&mut self.scratch, rect)?;
            // SAFETY: `acc` and `scratch` are distinct owned non-null `HRGN`s.
            if unsafe { CombineRgn(acc, acc, scratch, RGN_OR) } == RGN_ERROR {
                return None;
            }
        }
        Some(acc)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn handles(&self) -> (HRGN, HRGN) {
        (self.acc, self.scratch)
    }
}

#[cfg(target_os = "windows")]
impl Drop for ClipRgnCache {
    fn drop(&mut self) {
        // SAFETY: any non-null handle was created by `CreateRectRgn` and belongs exclusively to
        // `self` (`SelectClipRgn` keeps an internal copy inside the target DC).
        unsafe {
            if !self.scratch.is_null() {
                DeleteObject(self.scratch);
            }
            if !self.acc.is_null() {
                DeleteObject(self.acc);
            }
        }
    }
}

/// Copies `bounds` from `src` to `dst` at matching coordinates in one `SRCCOPY` `BitBlt`.
///
/// # Safety
/// `dst` and `src` must be valid DCs and `bounds` must lie within `src`'s backing bitmap.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub unsafe fn blit_rect(dst: HDC, src: HDC, bounds: damage::PixelRect) -> i32 {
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
#[doc(hidden)] pub enum ClipOutcome {
    /// Clipped `BitBlt` ran and succeeded.
    Blitted,
    /// Clip-region setup (region construction or `SelectClipRgn`) failed before `BitBlt` was
    /// invoked; `dst` has no leftover clip region so the caller can fall back to one unclipped
    /// bounding-box `BitBlt`.
    Fallback,
    /// Clip setup succeeded and `BitBlt` ran, but `BitBlt` itself returned failure; `dst`'s clip
    /// region is cleared and the caller must not issue a second `BitBlt`.
    Failed,
}

/// Executes one atomic clipped `BitBlt` over `bounds` constrained to the disjoint `rects` region
/// on `dst` (`SetRectRgn` / `CombineRgn` on persistent `clip_rgns` -> `SelectClipRgn` -> one
/// `BitBlt` -> `SelectClipRgn(dst, null)`).
///
/// Distinguishes pre-`BitBlt` clip-region setup failure (`ClipOutcome::Fallback`, allowing one
/// unclipped bounding-box `BitBlt`) from a failed `BitBlt` itself (`ClipOutcome::Failed`, so the
/// caller never issues a second `BitBlt` in the same frame). In all outcomes `dst`'s application
/// clip region is cleared before returning.
///
/// # Safety
/// `dst` and `src` must be valid DCs and `bounds` (as well as every rect in `rects`) must lie
/// within `src`'s backing bitmap.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub unsafe fn try_clipped_blit(
    dst: HDC,
    src: HDC,
    bounds: damage::PixelRect,
    rects: &[damage::PixelRect],
    clip_rgns: &mut ClipRgnCache,
) -> ClipOutcome {
    let Some(region) = clip_rgns.union_rects(rects) else {
        return ClipOutcome::Fallback;
    };
    // SAFETY: `dst` is a valid DC and `region` is a live non-null `HRGN`. `SelectClipRgn` copies
    // `region` internally, so `clip_rgns` retains ownership for reuse on future frames.
    if unsafe { SelectClipRgn(dst, region) } == RGN_ERROR {
        return ClipOutcome::Fallback;
    }
    let _clip = ClipGuard { dc: dst };
    // SAFETY: caller guarantees valid DCs and `bounds` clamped to `src`.
    let ok = unsafe { blit_rect(dst, src, bounds) } != 0;
    drop(_clip);
    if ok { ClipOutcome::Blitted } else { ClipOutcome::Failed }
}

/// A DIB section, the memory DC it's selected into (lazily bound for worker-owned front DIBs),
/// and its two persistent clip-region `HRGN`s.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct Dib {
    #[doc(hidden)] pub bitmap: HBITMAP,
    #[doc(hidden)] pub dc: HDC,
    #[doc(hidden)] pub old: HGDIOBJ,
    #[doc(hidden)] pub bits: *mut u8,
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub clip_rgns: ClipRgnCache,
}

#[cfg(target_os = "windows")]
impl Dib {
    /// Allocates the underlying top-down 32-bpp BGRA `HBITMAP` and mapped pixel pointer without
    /// yet creating a memory DC.
    fn create_section(width: u32, height: u32) -> Option<(HBITMAP, *mut u8, u32, u32)> {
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
        // SAFETY: `info` describes a 32 bpp top-down DIB; GDI writes the mapped bits pointer.
        unsafe {
            let bitmap = CreateDIBSection(
                std::ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() {
                return None;
            }
            if bits.is_null() {
                DeleteObject(bitmap);
                return None;
            }
            Some((bitmap, bits.cast(), width, height))
        }
    }

    /// A `width` x `height` buffer: B, G, R, A bytes, `width * 4` per row (`stride`), top row
    /// first; the window's client area is its top-left part. Its pages are untouched until
    /// something writes them. None when dimensions exceed `MAX_LAYERED_DIM` or GDI refuses.
    #[doc(hidden)] pub fn new(width: u32, height: u32) -> Option<Dib> {
        let (bitmap, bits, width, height) = Self::create_section(width, height)?;
        // SAFETY: `bitmap` is a freshly created owned `HBITMAP`; `dc` is created for it and
        // `bitmap` is deleted if DC creation or selection fails.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                DeleteObject(bitmap);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            if old.is_null() {
                DeleteDC(dc);
                DeleteObject(bitmap);
                return None;
            }
            Some(Dib {
                bitmap,
                dc,
                old,
                bits,
                width,
                height,
                clip_rgns: ClipRgnCache::default(),
            })
        }
    }

    /// Creates a DIB section without selecting its `HBITMAP` into a memory DC yet.
    ///
    /// Used for the double-DIB front buffer so its memory DC (`ensure_dc`) and persistent clip
    /// regions are created and used exclusively on the `PresentWorker` thread, never selected into
    /// two DCs at once.
    #[doc(hidden)] pub fn new_detached(width: u32, height: u32) -> Option<Dib> {
        let (bitmap, bits, width, height) = Self::create_section(width, height)?;
        Some(Dib {
            bitmap,
            dc: std::ptr::null_mut(),
            old: std::ptr::null_mut(),
            bits,
            width,
            height,
            clip_rgns: ClipRgnCache::default(),
        })
    }

    /// Lazily creates this DIB's memory DC and selects `self.bitmap` into it once.
    #[doc(hidden)] pub fn ensure_dc(&mut self) -> Option<HDC> {
        if !self.dc.is_null() {
            return Some(self.dc);
        }
        // SAFETY: `self.bitmap` is owned exclusively by `self` and is not selected into any other
        // DC (`self.dc` is null).
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let old = SelectObject(dc, self.bitmap);
            if old.is_null() {
                DeleteDC(dc);
                return None;
            }
            self.dc = dc;
            self.old = old;
            Some(dc)
        }
    }

    /// Deselects `self.bitmap` and deletes `self.dc` on the calling thread while leaving the
    /// process-owned `HBITMAP` and persistent `HRGN`s intact for safe cross-thread drop or
    /// `free_later`.
    #[doc(hidden)] pub fn detach_dc(&mut self) {
        if !self.dc.is_null() {
            // SAFETY: `self.dc` and `self.old` belong exclusively to `self`; deselecting
            // `self.bitmap` before `DeleteDC` releases the memory DC on its owning thread.
            unsafe {
                SelectObject(self.dc, self.old);
                DeleteDC(self.dc);
            }
            self.dc = std::ptr::null_mut();
            self.old = std::ptr::null_mut();
        }
    }

    /// Whether a client area of `size` fits in it.
    #[doc(hidden)] pub fn fits(&self, size: (u32, u32)) -> bool {
        size.0 <= self.width && size.1 <= self.height
    }

    /// Bytes from one row to the next.
    #[doc(hidden)] pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    /// Memory DC with this DIB selected, for `UpdateLayeredWindowIndirect`.
    #[doc(hidden)] pub fn dc(&self) -> HDC {
        self.dc
    }

    /// Allocated dimensions `(width, height)` in pixels.
    #[doc(hidden)] pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The pixels, for the renderer to paint into.
    #[doc(hidden)] pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the section holds width * height * 4 bytes for as long as `self` lives, and
        // `&mut self` keeps any other access out.
        unsafe {
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    /// Read-only view of the mapped pixels (for copying dirty regions from `back` into `front`).
    #[doc(hidden)] pub fn bytes_ref(&self) -> &[u8] {
        // SAFETY: the section holds width * height * 4 bytes for as long as `self` lives, and
        // `&self` keeps mutable access out.
        unsafe {
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    /// Writes every 4 KiB page intersecting the top-left `size` pixels once, skipping unused
    /// trailing padding pages outside the visible width, so the first frame's paint doesn't take a
    /// fault per 4 KiB. Meant for a worker while the frame is laid out (`Prefault`).
    fn touch(&self, size: (u32, u32)) {
        let row_bytes = size.0.min(self.width) as usize * 4;
        let rows = size.1.min(self.height) as usize;
        for_each_visible_page(self.bits.addr(), self.stride(), row_bytes, rows, |at| {
            // SAFETY: `for_each_visible_page` yields `at` inside `rows` × `row_bytes`, clamped to
            // `self.height` × `self.width * 4` (the mapped section); a volatile write of the byte
            // already there faults in the page without altering its value.
            unsafe {
                std::ptr::write_volatile(
                    self.bits.add(at),
                    std::ptr::read_volatile(self.bits.add(at)),
                )
            };
        });
    }

    /// Executes a precomputed [`damage::BlitPlan`] onto `hwnd` in at most one atomic `BitBlt`.
    ///
    /// When `flush_gdi` is `true` (off-thread `PresentWorker`), calls `GdiFlush` before releasing
    /// `WindowDc` so GDI finishes reading `self`'s DIB pages before `self` returns to the UI
    /// thread for the next RAM sync.
    ///
    /// # Safety
    /// `hwnd` must remain live for the duration of this call.
    #[doc(hidden)] pub unsafe fn present_plan(
        &mut self,
        hwnd: HWND,
        plan: damage::BlitPlan,
        empty_is_failed: bool,
        flush_gdi: bool,
    ) -> PresentOutcome {
        let empty = if empty_is_failed { PresentOutcome::Failed } else { PresentOutcome::Empty };
        if plan == damage::BlitPlan::Empty {
            return empty;
        }
        let Some(src_dc) = self.ensure_dc() else {
            return PresentOutcome::Failed;
        };
        // SAFETY: caller guarantees `hwnd` remains live until `WindowDc` drops on this thread.
        let Some(window) = (unsafe { WindowDc::get(hwnd) }) else {
            return PresentOutcome::Failed;
        };
        let mut blitted = match plan {
            damage::BlitPlan::Empty => return empty,
            damage::BlitPlan::Bounds(bounds) => {
                // SAFETY: `window` and `src_dc` are valid DCs and `bounds` fits inside `self`.
                unsafe { blit_rect(window.dc(), src_dc, bounds) != 0 }
            }
            damage::BlitPlan::Clipped { bounds, .. } => {
                // SAFETY: `window` and `src_dc` are valid DCs and `bounds` + `rects` fit inside `self`.
                match unsafe {
                    try_clipped_blit(window.dc(), src_dc, bounds, plan.rects(), &mut self.clip_rgns)
                } {
                    ClipOutcome::Blitted => true,
                    ClipOutcome::Failed => false,
                    ClipOutcome::Fallback => {
                        // SAFETY: `try_clipped_blit` failed during clip setup before calling
                        // `BitBlt`; fall back to one plain bounding-box `BitBlt`.
                        unsafe { blit_rect(window.dc(), src_dc, bounds) != 0 }
                    }
                }
            }
        };
        if flush_gdi {
            // SAFETY: flushes this thread's GDI batch before releasing `WindowDc` so the kernel
            // finishes reading `self`'s DIB section before the UI thread mutates `front`. A zero
            // return signals a batched GDI error and triggers full synchronous recovery.
            if unsafe { GdiFlush() } == 0 {
                blitted = false;
            }
        }
        if blitted { PresentOutcome::Blitted } else { PresentOutcome::Failed }
    }

    /// Copies what `blit` says of the buffer to the window's client area of `client` pixels, at
    /// the same place, in at most one visible `BitBlt`. Returns [`PresentOutcome::Blitted`] when
    /// `GetDC` and a non-empty `BitBlt` succeeded, [`PresentOutcome::Empty`] when a dirty-rect
    /// blit had no in-bounds pixels to copy, and [`PresentOutcome::Failed`] when acquiring the
    /// window DC or `BitBlt` failed or a `Blit::All` target had zero area.
    #[doc(hidden)] pub fn present(
        &mut self,
        hwnd: HWND,
        client: (u32, u32),
        blit: Blit<'_>,
    ) -> PresentOutcome {
        let size = (client.0.min(self.width), client.1.min(self.height));
        let (plan, empty_is_failed) = match blit {
            Blit::Rects(rects) => (damage::plan_damage(rects, size), false),
            Blit::All => (damage::plan_all(size), true),
        };
        // SAFETY: `hwnd` is a live window owned by the calling thread for this synchronous call.
        unsafe { self.present_plan(hwnd, plan, empty_is_failed, false) }
    }
}

/// Outcome of presenting a CPU DIB frame to a window via GDI (`Dib::present`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresentOutcome {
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
#[doc(hidden)] pub enum Blit<'a> {
    /// Dirty rectangles copied in one atomic `BitBlt` (nothing when empty). Sparse disjoint sets
    /// clip the destination DC via persistent `HRGN`s and `SelectClipRgn` and fall back to one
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
        self.detach_dc();
        // SAFETY: `self.bitmap` is deselected from any DC and belongs exclusively to `self`;
        // `self.clip_rgns` drops next and deletes any lazily created `HRGN`s.
        unsafe {
            DeleteObject(self.bitmap);
        }
    }
}

// SAFETY: a DIB section, its memory DC, and its persistent `HRGN`s aren't tied to the thread that
// made them; the buffer moves to a worker to be touched (`Prefault`), blitted (`AsyncPresenter`),
// or freed, never used from two threads at once.
#[cfg(target_os = "windows")]
unsafe impl Send for Dib {}

/// A new buffer's pages written on a worker while the first frame is laid out: painting into
/// never-touched memory costs a page fault per 4 KiB (20.7 MB at 2880 x 1800, about 8,000 µs on
/// one thread). `take` waits for the worker; None if no worker could start, when the caller makes
/// another buffer and the frame takes the faults.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct Prefault(#[doc(hidden)] pub Option<std::thread::JoinHandle<Dib>>);

#[cfg(target_os = "windows")]
impl Prefault {
    /// Touches the pages covering the top-left `size` pixels, the ones the first frame paints.
    #[doc(hidden)] pub fn start(dib: Dib, size: (u32, u32)) -> Prefault {
        let worker = std::thread::Builder::new().name("rune-dib-touch".into()).spawn(move || {
            dib.touch(size);
            dib
        });
        if let Err(error) = &worker {
            eprintln!("rune: could not start the frame buffer's worker: {error}");
        }
        Prefault(worker.ok())
    }

    #[doc(hidden)] pub fn take(self) -> Option<Dib> {
        self.0.and_then(|w| w.join().ok())
    }
}

/// Frees a buffer on a worker (`VirtualFree` of up to tens of MB), off the UI thread.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn free_later(dib: Dib) {
    if let Err(error) =
        std::thread::Builder::new().name("rune-dib-free".into()).spawn(move || drop(dib))
    {
        eprintln!("rune: could not free the frame buffer on a worker: {error}");
    }
}
