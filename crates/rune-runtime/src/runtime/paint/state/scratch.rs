//! Recycled per-frame paint range scratch (`PooledRanges`) and secondary `PaintState` accessors
//! split from `state.rs`.

use super::*;

const MAX_POOLED_RANGES: usize = 4;
const MAX_POOLED_RANGE_CAP: usize = 4096;

thread_local! {
    static RANGE_POOL: std::cell::RefCell<Vec<Vec<(usize, usize, usize)>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// RAII handle to a recycled per-frame `(node_index, start, end)` highlight range buffer
/// (active selection ranges and `Cx::mark_texts` ranges). Derefs to `&[(usize, usize, usize)]`
/// and returns its allocated `Vec` capacity to a bounded UI-thread pool on drop.
#[doc(hidden)] pub struct PooledRanges(Vec<(usize, usize, usize)>);

impl PooledRanges {
    #[inline]
    #[doc(hidden)] pub fn take() -> Self {
        let mut buf = RANGE_POOL.with(|pool| pool.borrow_mut().pop().unwrap_or_default());
        buf.clear();
        Self(buf)
    }

    #[inline]
    #[doc(hidden)] pub fn as_mut_vec(&mut self) -> &mut Vec<(usize, usize, usize)> {
        &mut self.0
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl std::ops::Deref for PooledRanges {
    type Target = [(usize, usize, usize)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for PooledRanges {
    #[inline]
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.0);
        buf.clear();
        if buf.capacity() > 0 && buf.capacity() <= MAX_POOLED_RANGE_CAP {
            RANGE_POOL.with(|pool| {
                let mut pool = pool.borrow_mut();
                if pool.len() < MAX_POOLED_RANGES {
                    pool.push(buf);
                }
            });
        }
    }
}

/// Releases cached `PooledRanges` buffers when a window enters idle rest.
#[inline]
#[doc(hidden)] pub fn clear_range_pool() {
    RANGE_POOL.with(|pool| pool.borrow_mut().clear());
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn clear_range_pool_for_test() {
    clear_range_pool();
}

impl PaintState {
    #[inline]
    #[doc(hidden)] pub fn animated_icons(&self) -> bool {
        self.animated_icons
    }

    #[inline]
    #[doc(hidden)] pub fn animated_icons_shown(&self) -> bool {
        self.animated_icons_shown
    }

    #[inline]
    #[doc(hidden)] pub fn icon_anim_wake(&self) -> Option<f64> {
        self.icon_anim_wake
    }

    #[inline]
    #[doc(hidden)] pub fn note_icon_anim_wake(&mut self, at: f64) {
        self.icon_anim_wake = Some(match self.icon_anim_wake {
            Some(prev) => prev.min(at),
            None => at,
        });
    }

    #[inline]
    #[doc(hidden)] pub fn icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> crate::PlaybackClock {
        self.icon_anim_clocks.get(&(id, scope_id, icon_key)).copied().unwrap_or_default()
    }

    #[inline]
    #[doc(hidden)] pub fn has_icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> bool {
        self.icon_anim_clocks.contains_key(&(id, scope_id, icon_key))
    }

    #[inline]
    #[doc(hidden)] pub fn icon_playback_clock_mut(&mut self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> &mut crate::PlaybackClock {
        self.icon_anim_clocks.entry((id, scope_id, icon_key)).or_default()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn icon_anim_clock_count(&self) -> usize {
        self.icon_anim_clocks.len()
    }

    #[inline]
    #[doc(hidden)] pub fn scale_settling(&self) -> bool {
        self.scale_frame.is_some() || self.pixel_snap.easing()
    }

    #[inline]
    #[doc(hidden)] pub fn seen(&self) -> &BitVec {
        &self.seen
    }

    #[inline]
    #[doc(hidden)] pub fn was_seen(&self, i: usize, default: bool) -> bool {
        self.seen.get(i).copied().unwrap_or(default)
    }

    #[inline]
    #[doc(hidden)] pub fn prune_static_scales(&mut self, scene: &Scene) {
        if !self.static_scales.is_empty() {
            self.static_scales.retain(|id, _| scene.contains(*id));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn record_static_scale_target(&mut self, id: NodeId, target: f32) {
        self.static_scales.insert(id, ScaleSettle::Still(target));
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn tracks_static_scale(&self, id: NodeId) -> bool {
        self.static_scales.contains_key(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn prune_caches(
        &mut self,
        has_cache: bool,
        scene: &Scene,
        resident_caches: &mut std::collections::HashMap<u64, u64>,
    ) {
        if !has_cache {
            if !self.node_caches.is_empty() { self.node_caches.clear(); }
            if !resident_caches.is_empty() { resident_caches.clear(); }
        } else {
            if !self.node_caches.is_empty() {
                self.node_caches.retain(|id, _| scene.contains(*id));
            }
            if !resident_caches.is_empty() {
                resident_caches.retain(|id, _| scene.contains(NodeId(*id)));
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn begin_frame(&mut self) {
        self.keep.frame += 1;
        self.drawn_rect_wrote = false;
    }

    #[inline]
    #[doc(hidden)] pub fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.keep.moved.extend(ids);
    }

    #[inline]
    #[doc(hidden)] pub fn note_cycle_other_deadline(&mut self) {
        self.keep.cycles.other_deadline();
    }

    #[inline]
    #[doc(hidden)] pub fn take_cycle_check_clock(&mut self) -> Option<f64> {
        self.keep.cycles.check_clock.take()
    }

    #[doc(hidden)] pub fn take_cycle_check_t(&mut self) -> Option<f64> {
        self.keep.cycles.check_t.take()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_row_lifts(&mut self) {
        self.row_lifts.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn push_row_lift(&mut self, ri: usize, lift: f32) {
        self.row_lifts.push((ri, lift));
    }

    #[inline]
    #[doc(hidden)] pub fn row_lifts(&self) -> &[(usize, f32)] {
        &self.row_lifts
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn dissolve_scratch(&self) -> &[bool] {
        &self.dissolve_scratch
    }

    #[inline]
    #[doc(hidden)] pub fn clear_materials(&mut self) {
        self.materials.clear();
        self.material_fallbacks.clear();
        self.has_materials = false;
        self.wayland_material_blurs.clear();
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        self.windows_material_draws.clear();
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn has_materials(&self) -> bool {
        self.has_materials
    }

    #[inline]
    #[doc(hidden)] pub fn materials(&self) -> &[crate::system_material::MaterialDraw] {
        &self.materials
    }

    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[inline]
    #[doc(hidden)] pub fn windows_material_draws(&self) -> &[crate::system_material::MaterialDraw] {
        &self.windows_material_draws
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn wayland_material_blurs(&self) -> &[crate::system_material::WaylandMaterialBlur] {
        &self.wayland_material_blurs
    }

    #[inline]
    #[doc(hidden)] pub fn max_native_materials(&self) -> usize {
        self.max_native_materials
    }

    #[inline]
    #[doc(hidden)] pub fn set_max_native_materials(&mut self, max: usize) -> bool {
        let clamped = crate::system_material::clamp_max_native_materials(max);
        let changed = self.max_native_materials != clamped;
        if changed {
            self.max_native_materials = clamped;
            self.material_fallback_warned = false;
        }
        changed
    }

    #[inline]
    #[doc(hidden)] pub fn material_fallback(&self, id: NodeId) -> bool {
        self.material_fallbacks.contains(&id)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn material_fallback_warned(&self) -> bool {
        self.material_fallback_warned
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn enable_paint_rank(&mut self) {
        self.paint_rank = Some(Vec::new());
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn paint_rank(&self, i: usize) -> u32 {
        self.paint_rank.as_ref().and_then(|r| r.get(i)).copied().unwrap_or(i as u32)
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn icon_aprons(&self) -> &[[u32; 3]] {
        &self.icon_aprons
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn quads_copied(&self) -> u64 {
        self.quads_copied
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn text_quad_count(&self) -> usize {
        self.text_quads.len()
    }
}
// When `retained-paint` is disabled, `paint/keep/stub.rs` (outside this file fence) still owns
// its own `EPOCH` counter; callers stay on `paint_keep::{next_epoch, current_epoch}` until the
// paint crate extraction unifies them.
static EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// A new commit epoch for a node built from its element.
#[inline]
#[doc(hidden)]
pub fn next_epoch() -> u32 {
    EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[inline]
#[doc(hidden)]
pub fn current_epoch() -> u32 {
    EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

const LARGE_ALLOC_BYTES: usize = 128 * 1024;

#[inline]
fn headroom_1_125(len: usize, floor: usize) -> usize {
    if len == 0 {
        return floor;
    }
    let margin = (len >> 3).max((floor >> 2).min(16));
    let raw = len.saturating_add(margin);
    if raw <= floor {
        floor
    } else {
        (raw.saturating_add(63) & !63).max(floor)
    }
}

#[inline]
fn headroom_for<T>(len: usize, floor: usize) -> usize {
    let tight = headroom_1_125(len, floor);
    let elem_bytes = std::mem::size_of::<T>();
    if elem_bytes == 0 {
        return tight;
    }
    let max_cap = (isize::MAX as usize) / elem_bytes;
    let tight = tight.min(max_cap);
    if len > 0 && tight.saturating_mul(elem_bytes) >= LARGE_ALLOC_BYTES {
        let min_large = LARGE_ALLOC_BYTES.div_ceil(elem_bytes);
        let margin = (len >> 4).max((floor >> 2).min(16));
        let raw = len.saturating_add(margin).max(min_large).min(max_cap);
        let msb = (usize::BITS - 1 - raw.leading_zeros()) as usize;
        let step = 1usize << msb.saturating_sub(2);
        let page_elems = 1usize << 12usize.saturating_sub(elem_bytes.trailing_zeros() as usize);
        let align = step.max(page_elems);
        let bucket = raw
            .checked_add(align - 1)
            .map(|v| v & !(align - 1))
            .filter(|&b| b <= max_cap)
            .unwrap_or(max_cap);
        bucket.max(floor.min(max_cap))
    } else {
        tight
    }
}

/// Shrinks a live vector symmetrically: `headroom_for::<T>(v.len(), floor)` on periodic active
/// `trim_unused` (`idle_rest = false`) and exact `1.0×` (with `floor`) on idle `rest`
/// (`idle_rest = true`).
#[inline]
#[doc(hidden)]
pub fn shrink_live_vec<T>(v: &mut Vec<T>, floor: usize, idle_rest: bool) {
    let target = if idle_rest {
        v.len().max(floor)
    } else {
        headroom_for::<T>(v.len(), floor)
    };
    if v.capacity() > target {
        v.shrink_to(target);
    }
}

/// Converts a collapsed [`TextHighlight`](crate::TextHighlight) caret marker into a sanitized
/// non-pulsing [`CaretStyle`](crate::CaretStyle) so paint and layout queries share exact bar
/// width, vertical inset, centering, and corner radius.
#[inline]
#[doc(hidden)]
pub fn highlight_caret_style(h: &crate::text::TextHighlight) -> crate::CaretStyle {
    crate::CaretStyle {
        width: h.caret_width,
        inset: h.caret_inset,
        radius: h.radius,
        pulse: None,
    }
    .sanitized()
}

/// Painted caret bar width in device pixels for `style` at element scale `scale` and display
/// scale `s`, applying integer pixel snapping at `scale == 1` and a `1 px` floor.
#[inline]
#[doc(hidden)]
pub fn caret_width_px(style: Option<crate::CaretStyle>, scale: f32, s: f32) -> f32 {
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    if (scale - 1.0).abs() <= 1e-5 {
        (width_pt * s).round().max(1.0)
    } else {
        (width_pt * s * scale).max(1.0)
    }
}

/// Horizontal centering shift (in device px or logical points matching `caret_w`'s units) for a
/// custom-width caret. Returns `0.0` at the default 1.5 pt width so existing carets stay exact.
#[inline]
#[doc(hidden)]
pub fn caret_center_offset_px(style: Option<crate::CaretStyle>, caret_w: f32) -> f32 {
    if style.is_some_and(|st| (st.width - crate::CaretStyle::DEFAULT_WIDTH).abs() > 1e-6) {
        caret_w * 0.5
    } else {
        0.0
    }
}

/// Applies the built-in 10% top/bottom line-box trim plus any extra [`crate::CaretStyle::inset`],
/// clamping so the caret stays vertically centered with height at least `min(base_h, 1.0)` px.
#[inline]
#[doc(hidden)]
pub fn caret_vertical_span(
    cy: f32,
    h: f32,
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> (f32, f32) {
    let base_inset = h * 0.1;
    let base_h = h * 0.8;
    let extra_pt = style.map_or(0.0, |st| st.inset);
    if extra_pt <= 0.0 {
        return (cy + base_inset, base_h);
    }
    let max_extra = (base_h - 1.0).max(0.0) * 0.5;
    let extra = (extra_pt * s * scale).clamp(0.0, max_extra);
    (
        cy + base_inset + extra,
        (base_h - 2.0 * extra).max(base_h.min(1.0)),
    )
}

/// Computes the painted caret rectangle `[x, y, w, h]` in device pixels from layout origin
/// `(origin_x, origin_y)` (device px), unscaled layout-space caret top-left `(bb_x0, bb_y0)` and
/// `line_h`, element scale `scale`, display scale `s`, optional glide `glide_x`, and `style`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)]
pub fn caret_pixel_rect(
    origin_x: f32,
    origin_y: f32,
    bb_x0: f32,
    bb_y0: f32,
    line_h: f32,
    scale: f32,
    s: f32,
    glide_x: Option<f32>,
    style: Option<crate::CaretStyle>,
) -> [f32; 4] {
    let caret_w = caret_width_px(style, scale, s);
    let half = caret_center_offset_px(style, caret_w);
    let unshifted_x = bb_x0 * scale;
    let local_x = if half > 0.0 {
        (unshifted_x - half).max(0.0)
    } else {
        unshifted_x
    };
    let cx = origin_x + local_x;
    let caret_x = if (scale - 1.0).abs() <= 1e-5 {
        let gx = glide_x.unwrap_or(0.0);
        (cx - gx).round() + gx
    } else {
        cx
    };
    let cy = origin_y + bb_y0 * scale;
    let (caret_y, caret_h) = caret_vertical_span(cy, line_h * scale, scale, s, style);
    [caret_x, caret_y, caret_w, caret_h]
}

/// Corner radius in device pixels for a painted caret rect, capped at half the shorter edge so
/// radii `>= width * 0.5` yield pill caps.
#[inline]
#[doc(hidden)]
pub fn caret_radius_px(
    rect: [f32; 4],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> f32 {
    let radius_pt = style.map_or(0.0, |st| st.radius);
    if radius_pt <= 0.0 {
        return 0.0;
    }
    (radius_pt * s * scale).clamp(0.0, rect[2].min(rect[3]).max(0.0) * 0.5)
}

/// Expands horizontal bounds `r_px` (`[x0, y0, x1, y1]`, device px) for a text leaf whose
/// per-line [`LineLayout`](crate::LineLayout) overflows horizontally (`nowrap: true`) or outdents
/// past its content origin (negative `first_line_x` / `wrap_x`). Returns `r_px` unchanged for all
/// other nodes.
#[inline]
#[doc(hidden)]
pub fn expand_text_line_layout_x(
    n: &crate::runtime::Node,
    inset: [f32; 4],
    r_px: [f32; 4],
    sc: f32,
    s: f32,
) -> [f32; 4] {
    let Some(spec) = n.text_spec() else {
        return r_px;
    };
    if spec.cold.line_layouts.is_empty() {
        return r_px;
    }
    let has_nowrap = spec.cold.has_nowrap_line_layout();
    let has_neg = spec.cold.has_negative_line_layout();
    if !has_nowrap && !has_neg {
        return r_px;
    }
    let Some(laid) = n.text_layout() else {
        return r_px;
    };
    let flow = laid.view();
    let ins_l = inset[0] * sc * s;
    let ins_r = inset[2] * sc * s;
    let x0_base = r_px[0] + ins_l;
    let mut out = r_px;
    if has_nowrap {
        let caret_pad = if n.input.is_some() { 2.0 * sc * s } else { 0.0 };
        out[2] = out[2].max(x0_base + flow.full_width() * sc + ins_r.max(caret_pad));
    }
    if let Some((lo, hi)) = flow.extent() {
        out[0] = out[0].min(x0_base + lo * sc);
        out[2] = out[2].max(x0_base + hi * sc);
    }
    out
}
