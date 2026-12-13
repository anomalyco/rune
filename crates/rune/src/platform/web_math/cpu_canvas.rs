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
/// hands over or permanent CPU fallback upgrades to full native DPR.
pub(crate) const CPU_BOOT_MAX_PIXELS: u64 = 2_000_000;

/// Whether `reason` permits capping `CpuCanvas`'s physical backing buffer at [`CPU_BOOT_MAX_DPR`]
/// and [`CPU_BOOT_MAX_PIXELS`]. Only the temporary initial boot state (`CpuReason::PendingGpu`)
/// caps backing resolution; `CpuOnly` and permanent fallback or recovery modes render at full
/// native DPR.
pub(crate) const fn cpu_reason_caps_boot_dpr(reason: CpuReason) -> bool {
    reason.awaits_initial_gpu()
}

/// Effective device-pixel ratio for `CpuCanvas` given `native_scale` and whether the temporary
/// boot DPR cap is active.
pub(crate) fn cpu_backing_scale(native_scale: f32, cap_boot_dpr: bool) -> f32 {
    if cap_boot_dpr && native_scale.is_finite() && native_scale > CPU_BOOT_MAX_DPR {
        CPU_BOOT_MAX_DPR
    } else {
        native_scale
    }
}

/// Effective device-pixel ratio for `CpuCanvas` given physical `native_size`, `native_scale`, and
/// whether the temporary `CpuReason::PendingGpu` boot cap is active.
///
/// While `cap_boot_dpr` is true, enforces both [`CPU_BOOT_MAX_DPR`] (`<= 1.25x`) and
/// [`CPU_BOOT_MAX_PIXELS`] (`<= 2.0M` physical pixels) so Frame 0 never permanently inflates
/// `WebAssembly.Memory` on iPad Pro, 4K, or 5K screens. When `cap_boot_dpr` is false (permanent
/// CPU fallback or `CpuOnly`), returns `native_scale` unchanged so the canvas upgrades cleanly
/// to full target DPR.
pub(crate) fn cpu_backing_scale_for_size(
    native_size: (u32, u32),
    native_scale: f32,
    cap_boot_dpr: bool,
) -> f32 {
    let dpr_scale = cpu_backing_scale(native_scale, cap_boot_dpr);
    if !cap_boot_dpr || !native_scale.is_finite() || native_scale <= 0.0 {
        return dpr_scale;
    }
    let nw_u32 = native_size.0.max(1);
    let nh_u32 = native_size.1.max(1);
    let view_w = nw_u32 as f32 / native_scale;
    let view_h = nh_u32 as f32 / native_scale;
    // Check both `cpu_backing_size` and `RuntimeCore::paint_at_scale`'s `(viewport * scale).round()`
    // so rounding never pushes either computed target above `CPU_BOOT_MAX_PIXELS`.
    let fits = |s: f32| {
        let (rw, rh) = cpu_backing_size(native_size, native_scale, s);
        if u64::from(rw) * u64::from(rh) > CPU_BOOT_MAX_PIXELS {
            return false;
        }
        let pw = (view_w * s).round().max(1.0) as u32;
        let ph = (view_h * s).round().max(1.0) as u32;
        u64::from(pw) * u64::from(ph) <= CPU_BOOT_MAX_PIXELS
    };
    if fits(dpr_scale) {
        return dpr_scale;
    }
    let est = (f64::from(native_scale)
        * (CPU_BOOT_MAX_PIXELS as f64 / (f64::from(nw_u32) * f64::from(nh_u32))).sqrt()) as f32;
    let mut hi = (est * 1.01).min(dpr_scale);
    if !hi.is_finite() || hi <= 0.0 || fits(hi) {
        hi = dpr_scale;
    }
    let mut lo = (est * 0.99).min(hi);
    if !lo.is_finite() || lo <= 0.0 {
        lo = dpr_scale * 0.5;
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

/// Physical pixel backing dimensions for `CpuCanvas` when scaling `native_size` from
/// `native_scale` to `backing_scale`.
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
    let ratio = backing_scale / native_scale;
    (
        ((w as f32) * ratio).round().max(1.0) as u32,
        ((h as f32) * ratio).round().max(1.0) as u32,
    )
}

/// Whether leaving `CpuReason::PendingGpu` for permanent CPU rendering needs an immediate redraw
/// to upgrade a boot-capped `CpuCanvas` backing buffer (`cpu_size`) to full `native_size`.
pub(crate) const fn cpu_needs_dpr_upgrade_redraw(
    cpu_size: (u32, u32),
    native_size: (u32, u32),
) -> bool {
    let nw = if native_size.0 > 0 { native_size.0 } else { 1 };
    let nh = if native_size.1 > 0 { native_size.1 } else { 1 };
    cpu_size.0 > 0 && cpu_size.1 > 0 && (cpu_size.0 != nw || cpu_size.1 != nh)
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
/// byte range passed to `cpu_canvas.js::putCpuRect`. Returns `None` when the clamped rectangle is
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
