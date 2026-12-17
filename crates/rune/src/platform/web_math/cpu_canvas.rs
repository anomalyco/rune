//! Pure upload-slice and `NeedsGpu` policy for the web CPU 2D canvas (`platform/web/cpu_canvas.rs`).
//! Kept under `platform/web_math` so every decision compiles and runs in native unit tests off
//! `wasm32`.

use crate::render::cpu_boot::NeedsGpu;
use crate::window::WebStart;

use super::draw_mode::{CpuReason, WebDrawMode};

/// Maximum height (in device pixels) of the reusable JS-heap `ImageData` strip held by
/// `CpuCanvas`. At `1290 px` width (3x phone viewport), `1290 * 256 * 4 = 1.26 MiB` instead of
/// `13.76 MiB` for a full `1290 x 2796` viewport `ImageData`.
pub(crate) const CPU_IMAGE_STRIP_MAX_ROWS: u32 = 256;

/// Maximum device-pixel ratio used for a temporary `CpuReason::PendingGpu` boot canvas backing
/// buffer. High-DPR displays (such as `2x`/`3x` phones, tablets, or Retina screens) keep CSS
/// dimensions at `100% x 100%` while painting temporary ~50 ms boot frames at `<= 1.25x` DPR
/// (and within [`CPU_BOOT_MAX_PIXELS`]), cutting permanent non-shrinking Wasm linear-memory
/// growth before WebGPU hands over.
pub(crate) const CPU_BOOT_MAX_DPR: f32 = 1.25;

/// Maximum physical pixel area for a temporary `CpuReason::PendingGpu` boot canvas backing
/// buffer (`2,000,000` px => `<= 7.63 MiB` BGRA framebuffer in Wasm linear memory), preventing
/// permanent `22–59 MiB` Safari Wasm memory spikes on iPad Pro, 4K, and 5K displays until WebGPU
/// hands over or permanent CPU fallback upgrades to its steady-state backing cap.
pub(crate) const CPU_BOOT_MAX_PIXELS: u64 = 2_000_000;

/// Maximum device-pixel ratio used for permanent or recovery CPU canvas backing buffers. Caps
/// `3x` mobile viewports at `2.0x` (~56% fewer pixels per frame) while keeping `1x` and `2x`
/// Retina displays crisp.
pub(crate) const CPU_PERMANENT_MAX_DPR: f32 = 2.0;

/// Soft physical pixel area target for permanent or recovery CPU canvas backing buffers
/// (`8,300,000` px, matching [`CPU_PERMANENT_HARD_MAX_PIXELS`]; covers `4K` = `8,294,400` px at
/// `1x`–`2x` DPR and `3456 x 2234` 16" MacBook Pro at `2.0x`). High-DPR displays above this area
/// scale down toward `min(native_scale, 1.0)` before applying the hard ceiling.
pub(crate) const CPU_PERMANENT_SOFT_MAX_PIXELS: u64 = 8_300_000;

/// Hard physical pixel area ceiling for permanent or recovery CPU canvas backing buffers
/// (`8,300,000` px, covering full `4K` = `8,294,400` px) so `5K`/`8K` viewports never blow up
/// Wasm linear memory or software frame upload latency.
pub(crate) const CPU_PERMANENT_HARD_MAX_PIXELS: u64 = 8_300_000;

/// Backing resolution capping tier for `CpuCanvas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CpuBackingCap {
    /// Temporary `CpuReason::PendingGpu` boot surface (`<= 1.25x` DPR, `<= 2.0M` px).
    Boot,
    /// Permanent or recovery CPU surface (`<= 2.0x` DPR, `<= 8.3M` soft px floored at
    /// `min(native_scale, 1.0)`, `<= 8.3M` hard px).
    Permanent,
    /// Uncapped native physical resolution (used when a CPU compositor or visible in-canvas
    /// window requires 1:1 native pixels).
    Native,
}

impl CpuBackingCap {
    /// Selects the backing resolution cap for `reason`: [`Self::Boot`] for temporary
    /// `PendingGpu`, and [`Self::Permanent`] for `CpuOnly` and all permanent fallback or recovery
    /// modes.
    pub(crate) const fn for_reason(reason: CpuReason) -> Self {
        if reason.awaits_initial_gpu() {
            Self::Boot
        } else {
            Self::Permanent
        }
    }

    /// Resolves the effective cap given whether scaled backing is allowed (`allow_scaled`).
    /// Returns [`Self::Native`] when `allow_scaled` is `false`.
    pub(crate) const fn effective(self, allow_scaled: bool) -> Self {
        if allow_scaled {
            self
        } else {
            Self::Native
        }
    }
}

/// Effective device-pixel ratio for `CpuCanvas` given `native_scale` and `cap` (before pixel-area
/// clamping).
pub(crate) fn cpu_backing_scale(native_scale: f32, cap: CpuBackingCap) -> f32 {
    if !native_scale.is_finite() {
        return native_scale;
    }
    match cap {
        CpuBackingCap::Boot => native_scale.min(CPU_BOOT_MAX_DPR),
        CpuBackingCap::Permanent => native_scale.min(CPU_PERMANENT_MAX_DPR),
        CpuBackingCap::Native => native_scale,
    }
}

fn fit_scale_to_max_pixels(
    native_size: (u32, u32),
    native_scale: f32,
    max_scale: f32,
    max_pixels: u64,
) -> f32 {
    let nw_u32 = native_size.0.max(1);
    let nh_u32 = native_size.1.max(1);
    let view_w = nw_u32 as f32 / native_scale;
    let view_h = nh_u32 as f32 / native_scale;
    // Check both `cpu_backing_size` and `RuntimeCore::paint_at_scale`'s `(viewport * scale).round()`
    // so rounding never pushes either computed target above `max_pixels`.
    let fits = |s: f32| {
        let (rw, rh) = cpu_backing_size(native_size, native_scale, s);
        if u64::from(rw) * u64::from(rh) > max_pixels {
            return false;
        }
        let pw = (view_w * s).round().max(1.0) as u32;
        let ph = (view_h * s).round().max(1.0) as u32;
        u64::from(pw) * u64::from(ph) <= max_pixels
    };
    if fits(max_scale) {
        return max_scale;
    }
    let est = (f64::from(native_scale)
        * (max_pixels as f64 / (f64::from(nw_u32) * f64::from(nh_u32))).sqrt()) as f32;
    let mut hi = (est * 1.01).min(max_scale);
    if !hi.is_finite() || hi <= 0.0 || fits(hi) {
        hi = max_scale;
    }
    let mut lo = (est * 0.99).min(hi);
    if !lo.is_finite() || lo <= 0.0 {
        lo = max_scale * 0.5;
    }
    while lo > f32::MIN_POSITIVE && !fits(lo) {
        lo *= 0.5;
    }
    let mut best = if lo > 0.0 && fits(lo) { lo } else { f32::MIN_POSITIVE };
    for _ in 0..28 {
        let mid = lo + (hi - lo) * 0.5;
        if mid <= lo || mid >= hi {
            break;
        }
        if fits(mid) {
            best = mid;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

/// Effective device-pixel ratio for `CpuCanvas` given physical `native_size`, `native_scale`, and
/// backing resolution cap `cap`.
///
/// - [`CpuBackingCap::Boot`]: enforces `<= 1.25x` DPR and `<= 2.0M` physical pixels so Frame 0
///   never permanently inflates `WebAssembly.Memory` before WebGPU hand-over.
/// - [`CpuBackingCap::Permanent`]: enforces `<= 2.0x` DPR and `<= 8.3M` soft pixels (floored at
///   `min(native_scale, 1.0)`, matching the `8.3M` hard ceiling so full `4K` at `1x`–`2x` and
///   16" MacBook Pro stay native 1:1), then caps `5K`/`8K` viewports at `<= 8.3M` hard pixels.
/// - [`CpuBackingCap::Native`]: returns `native_scale` unchanged.
pub(crate) fn cpu_backing_scale_for_size(
    native_size: (u32, u32),
    native_scale: f32,
    cap: CpuBackingCap,
) -> f32 {
    let dpr_scale = cpu_backing_scale(native_scale, cap);
    if !native_scale.is_finite() || native_scale <= 0.0 {
        return dpr_scale;
    }
    match cap {
        CpuBackingCap::Native => dpr_scale,
        CpuBackingCap::Boot => {
            fit_scale_to_max_pixels(native_size, native_scale, dpr_scale, CPU_BOOT_MAX_PIXELS)
        }
        CpuBackingCap::Permanent => {
            let soft = fit_scale_to_max_pixels(
                native_size,
                native_scale,
                dpr_scale,
                CPU_PERMANENT_SOFT_MAX_PIXELS,
            );
            let floored = soft.max(native_scale.min(1.0)).min(dpr_scale);
            fit_scale_to_max_pixels(
                native_size,
                native_scale,
                floored,
                CPU_PERMANENT_HARD_MAX_PIXELS,
            )
        }
    }
}

/// Computes the effective native pixel dimensions to feed into backing-scale caps by taking the
/// component-wise max of the host's reported backing `size` and the runtime's unclamped
/// `(viewport * native_scale).round()` paint dimensions.
///
/// Prevents tall or wide islands whose host `size` was clamped (for example to a texture limit)
/// from bypassing pixel caps when `RuntimeCore::paint_at_scale` renders against unclamped
/// `rt.viewport`.
pub(crate) fn cpu_effective_native_size(
    size: (u32, u32),
    viewport: (f32, f32),
    native_scale: f32,
) -> (u32, u32) {
    let mut w = size.0.max(1);
    let mut h = size.1.max(1);
    if native_scale.is_finite() && native_scale > 0.0 {
        if viewport.0.is_finite() && viewport.0 > 0.0 {
            w = w.max((viewport.0 * native_scale).round().max(1.0) as u32);
        }
        if viewport.1.is_finite() && viewport.1 > 0.0 {
            h = h.max((viewport.1 * native_scale).round().max(1.0) as u32);
        }
    }
    (w, h)
}

/// Physical pixel backing dimensions for `CpuCanvas` when scaling `native_size` from
/// `native_scale` to `backing_scale`, matching `RuntimeCore::paint_at_scale`'s
/// `((native / native_scale) * backing_scale).round()` rounding.
pub(crate) fn cpu_backing_size(
    native_size: (u32, u32),
    native_scale: f32,
    backing_scale: f32,
) -> (u32, u32) {
    let w = native_size.0.max(1);
    let h = native_size.1.max(1);
    if !native_scale.is_finite()
        || native_scale <= 0.0
        || !backing_scale.is_finite()
        || backing_scale <= 0.0
        || backing_scale >= native_scale
    {
        return (w, h);
    }
    let view_w = (w as f32) / native_scale;
    let view_h = (h as f32) / native_scale;
    (
        (view_w * backing_scale).round().max(1.0) as u32,
        (view_h * backing_scale).round().max(1.0) as u32,
    )
}

/// Whether transitioning `CpuCanvas` to `cap` needs an immediate redraw to resize its backing
/// buffer (`cpu_size`) to the target dimensions for `(native_size, native_scale, cap)`.
pub(crate) fn cpu_needs_backing_resize(
    cpu_size: (u32, u32),
    native_size: (u32, u32),
    native_scale: f32,
    cap: CpuBackingCap,
) -> bool {
    if cpu_size.0 == 0 || cpu_size.1 == 0 {
        return false;
    }
    let target_scale = cpu_backing_scale_for_size(native_size, native_scale, cap);
    let target_size = cpu_backing_size(native_size, native_scale, target_scale);
    cpu_size != target_size
}

/// Reusable strip `ImageData` height for a canvas of height `canvas_h`: `min(canvas_h, 256)`.
pub(crate) const fn cpu_strip_height(canvas_h: u32) -> u32 {
    if canvas_h < CPU_IMAGE_STRIP_MAX_ROWS {
        canvas_h
    } else {
        CPU_IMAGE_STRIP_MAX_ROWS
    }
}

/// Backing-store preparation step for `CpuCanvas::paint` given the previously committed size,
/// the target physical pixel size, and whether a JS `ImageData` strip is currently allocated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CpuBackingPrep {
    /// Existing canvas, BGRA framebuffer, and JS `ImageData` strip match the target size.
    Keep,
    /// Dimensions changed (initial paint, resize, or resume after `give_back(true)`): resize
    /// the DOM `<canvas>`, restore 2D context defaults, allocate strip + BGRA buffer, and forget
    /// prior tile hashes.
    ResizeAndReset,
    /// Dimensions matched, but the JS `ImageData` strip was missing: reallocate the strip and
    /// forget prior tile hashes so unchanged tiles are never skipped onto an un-uploaded canvas.
    ReallocStripAndForget,
}

/// Resolves how a web canvas or island starts from its configured [`crate::CpuFirst`],
/// optional `globalThis.RUNE_CPU_FIRST` override, layout flags, [`crate::GpuLossPolicy`], and
/// whether an explicit `App::with_gpu` device was supplied.
///
/// `GpuLossPolicy::Terminal` and an explicit caller GPU always start on the GPU
/// (`WebStart::GpuFirst`). Otherwise follows
/// `configured.resolve(env_override).web_start(document, embedded)`.
pub(crate) fn resolve_web_start(
    configured: crate::CpuFirst,
    env_override: Option<&str>,
    document: bool,
    embedded: bool,
    gpu_loss_policy: crate::GpuLossPolicy,
    has_explicit_gpu: bool,
) -> WebStart {
    if gpu_loss_policy == crate::GpuLossPolicy::Terminal || has_explicit_gpu {
        WebStart::GpuFirst
    } else {
        configured.resolve(env_override).web_start(document, embedded)
    }
}

/// Resolves the configured [`crate::CpuFirst`] for a shared-state `WebIsland`, preferring an
/// explicit per-island override over the owning app's inherited default.
pub(crate) const fn resolve_island_cpu_first(
    island_override: Option<crate::CpuFirst>,
    parent_default: crate::CpuFirst,
) -> crate::CpuFirst {
    match island_override {
        Some(mode) => mode,
        None => parent_default,
    }
}

/// Whether a web CPU canvas paints directly onto the host's own `<canvas>` (`CpuCanvas::on`)
/// instead of inserting a sibling underlay `<canvas>` (`CpuCanvas::under`).
///
/// Inline embedded canvases and islands sit in normal document flow (`display: block`), where an
/// underlay sibling would occupy its own flow box above the island. Under `WebStart::CpuOnly`,
/// they never request WebGPU or WebGL2 and instead take the 2D context directly on their own
/// `<canvas>`.
pub(crate) const fn cpu_canvas_in_place(start: WebStart, embedded: bool) -> bool {
    embedded && matches!(start, WebStart::CpuOnly)
}

/// Whether the host `<canvas>` must start at `opacity: 0` so a sibling underlay `CpuCanvas`
/// shows through until GPU hand-over completes.
///
/// False for `WebStart::GpuFirst` and for in-place inline `WebStart::CpuOnly` canvases (where
/// the host canvas itself is the visible 2D surface).
pub(crate) const fn hide_host_canvas_for_underlay(start: WebStart, embedded: bool) -> bool {
    !matches!(start, WebStart::GpuFirst) && !cpu_canvas_in_place(start, embedded)
}

/// Selects the backing-store preparation action for `CpuCanvas::paint`.
pub(crate) const fn plan_cpu_backing_prep(
    current_size: (u32, u32),
    target_size: (u32, u32),
    has_strip: bool,
) -> CpuBackingPrep {
    if current_size.0 != target_size.0 || current_size.1 != target_size.1 {
        CpuBackingPrep::ResizeAndReset
    } else if !has_strip {
        CpuBackingPrep::ReallocStripAndForget
    } else {
        CpuBackingPrep::Keep
    }
}

/// Like [`plan_cpu_backing_prep`], also checking the DOM `<canvas>`'s current backing
/// dimensions (`dom_size`).
///
/// For an in-place inline CPU canvas (`CpuCanvas::on`), winit or the host DOM may mutate
/// `canvas.width`/`canvas.height` on resize (which clears the 2D backing store and resets 2D
/// context defaults per the HTML Canvas spec). Whenever `dom_size != target_size`, forces
/// [`CpuBackingPrep::ResizeAndReset`] so context state and 100% of tiles are restored cleanly.
pub(crate) const fn plan_cpu_backing_prep_with_dom(
    current_size: (u32, u32),
    dom_size: (u32, u32),
    target_size: (u32, u32),
    has_strip: bool,
) -> CpuBackingPrep {
    if dom_size.0 != target_size.0 || dom_size.1 != target_size.1 {
        CpuBackingPrep::ResizeAndReset
    } else {
        plan_cpu_backing_prep(current_size, target_size, has_strip)
    }
}

/// Result of releasing `CpuCanvas` caches and (when `all == true`) its 2D backing store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuGiveBackOutcome {
    /// True when an active cached layer entry was evicted from `resident_caches`, requiring
    /// `RuntimeCore::invalidate()`.
    pub(crate) evicted_caches: bool,
    /// True when `all == true` cleared the 2D backing store to `0x0`, so revealing the canvas
    /// must trigger a full repaint even when no cached layer was evicted.
    pub(crate) cleared_backing: bool,
}

/// Computes the [`CpuGiveBackOutcome`] for a `CpuCanvas::give_back` call.
pub(crate) const fn plan_cpu_give_back(all: bool, evicted_caches: bool) -> CpuGiveBackOutcome {
    CpuGiveBackOutcome {
        evicted_caches,
        cleared_backing: all,
    }
}

/// Whether revealing a `CpuCanvas` after `WindowEvent::Occluded(false)` needs a catch-up redraw
/// in addition to `step_web_occluded`'s `reveal_redraw`.
///
/// `CpuCanvas::give_back(true)` releases its BGRA buffer, JS `ImageData` strip, and zeroes the
/// DOM `<canvas>` (`size == (0, 0)`), so revealing a cleared CPU canvas must always trigger a
/// full repaint even if `Rest` was already `Unseen` or no cached layers were evicted.
pub(crate) const fn cpu_reveal_needs_redraw(
    base_reveal_redraw: bool,
    cpu_backing_size: (u32, u32),
    hidden: bool,
    suspended: bool,
) -> bool {
    base_reveal_redraw || (!hidden && !suspended && (cpu_backing_size.0 == 0 || cpu_backing_size.1 == 0))
}

/// Validates an in-place 2D canvas context acquired for an inline `CpuFirst::Only` canvas against
/// the requested `transparent` (`alpha`) mode, returning an actionable diagnostic when the
/// `<canvas>` is already permanently locked to an incompatible context type or alpha mode.
pub(crate) fn check_in_place_2d_context(
    has_2d_context: bool,
    actual_alpha: Option<bool>,
    requested_transparent: bool,
) -> Result<(), &'static str> {
    if !has_2d_context {
        return Err(
            "This canvas could not acquire a 2D context for CpuFirst::Only (it may already be locked to WebGPU or WebGL2); remount on a fresh <canvas> element.",
        );
    }
    if let Some(actual) = actual_alpha
        && actual != requested_transparent
    {
        return Err(if requested_transparent {
            "This canvas is already locked to an opaque 2D context (alpha: false) and cannot remount transparently; use a fresh <canvas> element."
        } else {
            "This canvas is already locked to a transparent 2D context (alpha: true) and cannot remount opaquely; use a fresh <canvas> element."
        });
    }
    Ok(())
}

/// Clamped dirty rectangle (or horizontal strip of one) and its tight row-aligned byte slice inside
/// the `canvas_w x canvas_h` BGRA framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirtyRectUpload {
    pub x0: u32,
    pub y0: u32,
    pub rw: u32,
    pub rh: u32,
    /// Start byte offset in the BGRA framebuffer (`y0 * canvas_w * 4`).
    pub byte_start: usize,
    /// Exclusive end byte offset in the BGRA framebuffer (`(y0 + rh) * canvas_w * 4`).
    pub byte_end: usize,
}

/// Clamps `rect` (`[x0, y0, x1, y1)`) to `(canvas_w, canvas_h)` and computes the tight row-aligned
/// byte range passed to `swizzle_bgra_strip_to_rgba`. Returns `None` when the clamped rectangle is
/// empty or overflows `usize`.
pub(crate) fn dirty_rect_row_slice(
    canvas_w: u32,
    canvas_h: u32,
    rect: [u32; 4],
) -> Option<DirtyRectUpload> {
    let x0 = rect[0].min(canvas_w);
    let y0 = rect[1].min(canvas_h);
    let x1 = rect[2].min(canvas_w);
    let y1 = rect[3].min(canvas_h);
    let rw = x1.saturating_sub(x0);
    let rh = y1.saturating_sub(y0);
    if rw == 0 || rh == 0 {
        return None;
    }
    let row_bytes = (canvas_w as usize).checked_mul(4)?;
    let byte_start = (y0 as usize).checked_mul(row_bytes)?;
    let byte_end = (y1 as usize).checked_mul(row_bytes)?;
    Some(DirtyRectUpload { x0, y0, rw, rh, byte_start, byte_end })
}

/// Zero-allocation iterator yielding consecutive horizontal strips of height `<= max_strip_rows`
/// covering a clamped dirty rectangle.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DirtyRectStrips {
    x0: u32,
    y_cur: u32,
    y_end: u32,
    rw: u32,
    row_bytes: usize,
    max_strip_rows: u32,
}

impl Iterator for DirtyRectStrips {
    type Item = DirtyRectUpload;

    fn next(&mut self) -> Option<Self::Item> {
        if self.y_cur >= self.y_end {
            return None;
        }
        let rh = (self.y_end - self.y_cur).min(self.max_strip_rows);
        let y0 = self.y_cur;
        let next_y = y0 + rh;
        self.y_cur = next_y;
        Some(DirtyRectUpload {
            x0: self.x0,
            y0,
            rw: self.rw,
            rh,
            byte_start: (y0 as usize) * self.row_bytes,
            byte_end: (next_y as usize) * self.row_bytes,
        })
    }
}

/// Clamps `rect` (`[x0, y0, x1, y1)`) to `(canvas_w, canvas_h)` and splits it into horizontal
/// strips of at most `max_strip_rows` rows so uploads fit inside the bounded reusable `ImageData`.
pub(crate) fn dirty_rect_strip_slices(
    canvas_w: u32,
    canvas_h: u32,
    rect: [u32; 4],
    max_strip_rows: u32,
) -> DirtyRectStrips {
    if max_strip_rows == 0 {
        return DirtyRectStrips { x0: 0, y_cur: 0, y_end: 0, rw: 0, row_bytes: 0, max_strip_rows: 0 };
    }
    let Some(upload) = dirty_rect_row_slice(canvas_w, canvas_h, rect) else {
        return DirtyRectStrips { x0: 0, y_cur: 0, y_end: 0, rw: 0, row_bytes: 0, max_strip_rows };
    };
    DirtyRectStrips {
        x0: upload.x0,
        y_cur: upload.y0,
        y_end: upload.y0 + upload.rh,
        rw: upload.rw,
        row_bytes: (canvas_w as usize) * 4,
        max_strip_rows,
    }
}

fn swizzle_opaque_row(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (src, dst) = {
        use core::arch::wasm32::{u8x16, u8x16_swizzle, v128, v128_load, v128_store};
        let mask = u8x16(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
        let simd_bytes = src.len() & !15;
        let (s_head, s_tail) = src.split_at(simd_bytes);
        let (d_head, d_tail) = dst.split_at_mut(simd_bytes);
        for (sc, dc) in s_head.chunks_exact(16).zip(d_head.chunks_exact_mut(16)) {
            #[allow(unsafe_code)]
            // SAFETY: `chunks_exact(16)` and `chunks_exact_mut(16)` guarantee 16 readable/writable
            // bytes; `v128_load`/`v128_store` perform unaligned loads/stores on wasm32.
            unsafe {
                let v = v128_load(sc.as_ptr().cast::<v128>());
                v128_store(dc.as_mut_ptr().cast::<v128>(), u8x16_swizzle(v, mask));
            }
        }
        (s_tail, d_tail)
    };
    let swar_bytes = src.len() & !7;
    let (s_head, s_tail) = src.split_at(swar_bytes);
    let (d_head, d_tail) = dst.split_at_mut(swar_bytes);
    for (sc, dc) in s_head.chunks_exact(8).zip(d_head.chunks_exact_mut(8)) {
        let w = u64::from_le_bytes([sc[0], sc[1], sc[2], sc[3], sc[4], sc[5], sc[6], sc[7]]);
        let swapped = (w & 0xff00_ff00_ff00_ff00)
            | ((w >> 16) & 0x0000_00ff_0000_00ff)
            | ((w & 0x0000_00ff_0000_00ff) << 16);
        dc.copy_from_slice(&swapped.to_le_bytes());
    }
    for (sc, dc) in s_tail.chunks_exact(4).zip(d_tail.chunks_exact_mut(4)) {
        dc[0] = sc[2];
        dc[1] = sc[1];
        dc[2] = sc[0];
        dc[3] = sc[3];
    }
}

#[inline]
fn swizzle_premul_pixel(sc: &[u8], dc: &mut [u8]) {
    let a = sc[3];
    if a == 255 {
        dc[0] = sc[2];
        dc[1] = sc[1];
        dc[2] = sc[0];
        dc[3] = 255;
    } else if a == 0 {
        dc[0] = 0;
        dc[1] = 0;
        dc[2] = 0;
        dc[3] = 0;
    } else {
        let a32 = u32::from(a);
        let half = a32 >> 1;
        dc[0] = ((u32::from(sc[2]) * 255 + half) / a32).min(255) as u8;
        dc[1] = ((u32::from(sc[1]) * 255 + half) / a32).min(255) as u8;
        dc[2] = ((u32::from(sc[0]) * 255 + half) / a32).min(255) as u8;
        dc[3] = a;
    }
}

fn swizzle_transparent_row(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    let swar_bytes = src.len() & !7;
    let (s_head, s_tail) = src.split_at(swar_bytes);
    let (d_head, d_tail) = dst.split_at_mut(swar_bytes);
    for (sc, dc) in s_head.chunks_exact(8).zip(d_head.chunks_exact_mut(8)) {
        let w = u64::from_le_bytes([sc[0], sc[1], sc[2], sc[3], sc[4], sc[5], sc[6], sc[7]]);
        let alphas = w & 0xff00_0000_ff00_0000;
        if alphas == 0xff00_0000_ff00_0000 {
            let swapped = (w & 0xff00_ff00_ff00_ff00)
                | ((w >> 16) & 0x0000_00ff_0000_00ff)
                | ((w & 0x0000_00ff_0000_00ff) << 16);
            dc.copy_from_slice(&swapped.to_le_bytes());
        } else if alphas == 0 {
            dc.fill(0);
        } else {
            swizzle_premul_pixel(&sc[0..4], &mut dc[0..4]);
            swizzle_premul_pixel(&sc[4..8], &mut dc[4..8]);
        }
    }
    for (sc, dc) in s_tail.chunks_exact(4).zip(d_tail.chunks_exact_mut(4)) {
        swizzle_premul_pixel(sc, dc);
    }
}

/// Swizzles dirty strip `[x0, x0 + rw) x [0, rh)` from row-aligned BGRA bytes (`bgra_rows`,
/// covering `rh` rows at `canvas_w` pixels per row) into tightly packed RGBA bytes in `out_rgba`
/// (`rw * rh * 4` bytes).
///
/// When `transparent` is `true`, unpremultiplies translucent pixels (`0 < a < 255`) from
/// `CpuPainter`'s premultiplied sRGB BGRA into HTML Canvas 2D `ImageData`'s straight sRGB RGBA.
/// Returns `false` (leaving `out_rgba` empty) when bounds or slice lengths are invalid.
pub(crate) fn swizzle_bgra_strip_to_rgba(
    bgra_rows: &[u8],
    canvas_w: u32,
    x0: u32,
    rw: u32,
    rh: u32,
    transparent: bool,
    out_rgba: &mut Vec<u8>,
) -> bool {
    let Some(x1) = x0.checked_add(rw) else {
        out_rgba.clear();
        return false;
    };
    if canvas_w == 0 || rw == 0 || rh == 0 || x1 > canvas_w {
        out_rgba.clear();
        return false;
    }
    let Some(src_row_bytes) = (canvas_w as usize).checked_mul(4) else {
        out_rgba.clear();
        return false;
    };
    let Some(need_src) = (rh as usize).checked_mul(src_row_bytes) else {
        out_rgba.clear();
        return false;
    };
    let Some(dst_row_bytes) = (rw as usize).checked_mul(4) else {
        out_rgba.clear();
        return false;
    };
    let Some(out_len) = (rh as usize).checked_mul(dst_row_bytes) else {
        out_rgba.clear();
        return false;
    };
    if bgra_rows.len() < need_src {
        out_rgba.clear();
        return false;
    }
    out_rgba.resize(out_len, 0);
    if x0 == 0 && rw == canvas_w {
        if transparent {
            swizzle_transparent_row(&bgra_rows[..out_len], &mut out_rgba[..out_len]);
        } else {
            swizzle_opaque_row(&bgra_rows[..out_len], &mut out_rgba[..out_len]);
        }
    } else {
        let x0_bytes = (x0 as usize) * 4;
        for row in 0..rh as usize {
            let s0 = row * src_row_bytes + x0_bytes;
            let d0 = row * dst_row_bytes;
            if transparent {
                swizzle_transparent_row(
                    &bgra_rows[s0..s0 + dst_row_bytes],
                    &mut out_rgba[d0..d0 + dst_row_bytes],
                );
            } else {
                swizzle_opaque_row(
                    &bgra_rows[s0..s0 + dst_row_bytes],
                    &mut out_rgba[d0..d0 + dst_row_bytes],
                );
            }
        }
    }
    true
}

/// How the web CPU 2D canvas responds when an exact `CpuPainter::paint` fails with `NeedsGpu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebCpuNeedsGpuAction {
    /// Retry with `Scene::degraded(true)` so the page keeps painting live frames without the
    /// GPU-only modifier during CPU-first startup, hand-over, `CpuFirst::Only`, or fallback.
    PaintDegraded(NeedsGpu),
    /// Non-degradable reason (`SlugText`, `OutlineGlyph`, `UnknownKind`, `Target`): keep the
    /// previously uploaded canvas pixels and request urgent GPU startup if available.
    HoldPreviousFrame(NeedsGpu),
}

/// Classifies an exact-paint `NeedsGpu` error for `CpuCanvas`.
pub(crate) const fn classify_cpu_needs_gpu(reason: NeedsGpu) -> WebCpuNeedsGpuAction {
    if reason.is_degradable() {
        WebCpuNeedsGpuAction::PaintDegraded(reason)
    } else {
        WebCpuNeedsGpuAction::HoldPreviousFrame(reason)
    }
}

/// Bitmask tracking once-per-reason console warnings for `NeedsGpu` on `CpuCanvas`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NeedsGpuLogMask(u16);

impl NeedsGpuLogMask {
    const fn bit(reason: NeedsGpu) -> u16 {
        match reason {
            NeedsGpu::LinearBlend => 1 << 0,
            NeedsGpu::NativeSurface => 1 << 1,
            NeedsGpu::SlugText => 1 << 2,
            NeedsGpu::LayerBlur => 1 << 3,
            NeedsGpu::ElementShader => 1 << 10,
            NeedsGpu::LayerMask => 1 << 11,
            NeedsGpu::LayerMotionBlur => 1 << 12,
            NeedsGpu::ScrollFadeBlur => 1 << 13,
            NeedsGpu::LayerDropShadow => 1 << 14,
            NeedsGpu::TurnedLayer => 1 << 4,
            NeedsGpu::BackdropBlur => 1 << 5,
            NeedsGpu::Effect => 1 << 6,
            NeedsGpu::OutlineGlyph => 1 << 7,
            NeedsGpu::UnknownKind => 1 << 8,
            NeedsGpu::Target => 1 << 9,
        }
    }

    /// Returns `true` the first time `reason` is recorded, and `false` on subsequent frames.
    pub(crate) fn note(&mut self, reason: NeedsGpu) -> bool {
        let mask = Self::bit(reason);
        if (self.0 & mask) != 0 {
            return false;
        }
        self.0 |= mask;
        true
    }
}

/// Whether the web CPU-to-GPU hand-over should run `Readback::count` against `CpuCanvas::pixels`.
///
/// Skipped when the CPU did not paint the hand-over frame (non-degradable `NeedsGpu`) or painted
/// it in degraded fallback mode (different visual output from the GPU by design).
pub(crate) const fn should_count_handover_drift(cpu_drawn: bool, cpu_degraded: bool) -> bool {
    cpu_drawn && !cpu_degraded
}

/// Like [`should_count_handover_drift`], and also skips drift comparison when the temporary boot
/// `CpuCanvas` painted at a capped DPR (`cpu_size != gpu_size`), preventing out-of-bounds slices
/// against the full-DPR GPU readback buffer.
pub(crate) const fn should_count_handover_drift_for_size(
    cpu_drawn: bool,
    cpu_degraded: bool,
    cpu_size: (u32, u32),
    gpu_size: (u32, u32),
) -> bool {
    should_count_handover_drift(cpu_drawn, cpu_degraded)
        && cpu_size.0 == gpu_size.0
        && cpu_size.1 == gpu_size.1
}

/// Whether `Browser::gpu_came` may accept a resolved GPU device on a CPU-first or restoring page.
///
/// Normally waits until the first CPU frame has presented (`presented`) so first-paint latency is
/// never delayed by GPU setup. When a non-degradable `NeedsGpu` scene blocked CPU painting before
/// frame 1 (`cpu_blocked_on_gpu`), allows the GPU to take over immediately instead of deadlocking
/// on a blank canvas.
pub(crate) const fn can_take_pending_gpu(
    presented: bool,
    cpu_blocked_on_gpu: bool,
    start: WebStart,
    mode: WebDrawMode,
    webgl_restoring: bool,
) -> bool {
    mode.can_take_pending_gpu(presented, cpu_blocked_on_gpu, start, webgl_restoring)
}

#[cfg(test)]
#[path = "cpu_canvas_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "cpu_canvas_inline_tests.rs"]
mod inline_tests;
