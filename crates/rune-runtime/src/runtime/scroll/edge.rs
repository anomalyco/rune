//! Content-aware scroll edges: `El::scroll_edge_fade` fades an edge only while content is hidden
//! under it, and `El::scroll_margin` stops `Tx::scroll_into_view` clear of that fade.
use super::*;

#[doc(hidden)] pub mod beside;
#[doc(hidden)] pub use beside::{StickyBand, sticky_band_for, upsert_sticky_band};

/// Hidden extent (points) at which an edge's fade reaches full strength.
const FADE_IN: f64 = 15.0;

/// A fade at `strength` (0..=1) as a packed ramp `(width, offset)`: the shader's smoothstep ramp
/// starts `offset` of the way in, so the edge shows `1 - strength` and reaches full alpha
/// `width` in. Zero strength is a hard edge.
fn partial(width: f32, strength: f32) -> (f32, f32) {
    if strength <= 0.0 || width <= 0.0 { return (0.0, 0.0); }
    if strength >= 1.0 { return (width, 0.0); }
    // Inverse smoothstep: where the ramp already stands at alpha `1 - strength`.
    let offset = 0.5 - ((2.0 * strength - 1.0).clamp(-1.0, 1.0).asin() / 3.0).sin();
    let offset = offset.clamp(0.0, 0.995);
    (width / (1.0 - offset), offset)
}

/// Effective per-edge reveal insets `[top, right, bottom, left]` in points for viewport `n`:
/// explicit `El::scroll_padding` / `El::scroll_padding_sides` / `El::scroll_margin_sides` when
/// set, otherwise the uniform `El::scroll_margin`.
#[inline]
#[doc(hidden)] pub fn reveal_margins(n: &Node) -> [f64; 4] {
    let fallback = n.scroll_edges.margin.max(0.0);
    let sides = n.cold.get()
        .and_then(|c| c.scroll_snap.as_deref())
        .map_or([fallback; 4], |s| s.effective_padding(fallback));
    sides.map(f64::from)
}

/// Vertical `(top, bottom)` reveal insets in points for viewport `n`.
#[inline]
#[doc(hidden)] pub fn reveal_margins_y(n: &Node) -> (f64, f64) {
    let m = reveal_margins(n);
    (m[0], m[2])
}

/// Physical horizontal `(left, right)` reveal insets in points for viewport `n`.
#[inline]
#[doc(hidden)] pub fn reveal_margins_x_physical(n: &Node) -> (f64, f64) {
    let m = reveal_margins(n);
    (m[3], m[1])
}

/// Logical horizontal `(start, end)` reveal insets in points for viewport `n` (`Flow::Rtl` swaps
/// left and right because `scroll.x.offset` counts inward from the right edge).
#[inline]
#[doc(hidden)] pub fn reveal_margins_x(n: &Node) -> (f64, f64) {
    let m = reveal_margins(n);
    match n.flow() {
        crate::el::Flow::Ltr => (m[3], m[1]),
        crate::el::Flow::Rtl => (m[1], m[3]),
    }
}

/// Clamps `(start, end)` reveal margins so they fit in the spare room `viewport - height`,
/// shrinking proportionally when their sum exceeds it (and matching `margin.min(spare / 2.0)`
/// identically when both sides are equal).
#[inline]
#[doc(hidden)] pub fn clamp_reveal_margins(margins: (f64, f64), height: f64, viewport: f64) -> (f64, f64) {
    let (s, e) = (margins.0.max(0.0), margins.1.max(0.0));
    let spare = (viewport - height).max(0.0);
    if s == e {
        let m = s.min(spare / 2.0);
        return (m, m);
    }
    let sum = s + e;
    if sum <= spare || sum <= 0.0 {
        (s, e)
    } else {
        let k = spare / sum;
        (s * k, e * k)
    }
}

/// Like [`reveal`], with independent `(start, end)` margins (for example `(top, bottom)`).
#[doc(hidden)] pub fn reveal_sides(offset: f64, top: f64, height: f64, viewport: f64, margins: (f64, f64)) -> f64 {
    let (ms, me) = clamp_reveal_margins(margins, height, viewport);
    let (start, end) = (top - ms, top + height + me);
    if start <= offset && end >= offset + viewport { offset }
    else if start < offset { start }
    else if end > offset + viewport { end - viewport }
    else { offset }
}

/// Like [`reveal_sides`], for focus navigation (`Tab`, `Tx::focus_and_reveal`): when an element is
/// larger than `viewport`, aligns its nearest edge (matching `scrollIntoView({ block: "nearest" })`)
/// instead of jumping past its start to its end (or past its end to its start).
#[doc(hidden)] pub fn reveal_focus_sides(offset: f64, top: f64, height: f64, viewport: f64, margins: (f64, f64)) -> f64 {
    if height > viewport {
        let end = top + height;
        if top <= offset && end >= offset + viewport { offset }
        else if top > offset { top }
        else { end - viewport }
    } else {
        reveal_sides(offset, top, height, viewport, margins)
    }
}

/// The scroll offset that shows `[top, top + height)` with `margin` to spare, moving as little
/// as possible from `offset` (unclamped). A row taller than the viewport that already fills it
/// stays put, so placing it again doesn't flip it from its end to its start.
#[doc(hidden)] pub fn reveal(offset: f64, top: f64, height: f64, viewport: f64, margin: f64) -> f64 {
    reveal_sides(offset, top, height, viewport, (margin, margin))
}

impl requests::ScrollTables {
    /// Node `n`'s own soft-clip widths `f` (points) as a device-pixel fade and the rect its ramps
    /// start from, given its optional stuck-to-bottom offset.
    #[doc(hidden)] pub fn edge_fade(&self, n: &Node, f: [f32; 4], r: [f32; 4], k: f32, stuck: Option<f64>) -> ([f32; 4], [f32; 4]) {
        let mut own = f.map(|v| (v * k).clamp(-65504.0, 65504.0));
        let width = n.scroll_edges.fade;
        let Some(st) = self.scrolls.get(&n.id).filter(|_| width > 0.0 && n.scroll.is_some()) else { return (own, r) };
        let offset = stuck.unwrap_or(st.offset) + f64::from(st.slack.height());
        let below = if stuck.is_some() { f64::from((-st.slack.height()).max(0.0)) } else { (st.max - offset).max(0.0) };
        let mut origin = r;
        let (y, x) = (n.scroll_axes.y(), n.scroll_axes.x());
        let style = n.scroll_edges.fade_style;
        // What hides past the left and right edges: a right-to-left viewport starts at its right.
        let (left, right) = (st.x.offset, st.x.max - st.x.offset);
        let (left, right) = match st.x.flow { crate::el::Flow::Ltr => (left, right), crate::el::Flow::Rtl => (right, left) };
        let edges = [(y, 1, offset, -1.0), (y, 3, below, 1.0), (x, 0, left, -1.0), (x, 2, right, 1.0)];
        for (_, edge, hidden, out) in edges.into_iter().filter(|e| e.0 && !(style.end_only && e.3 < 0.0)) {
            let (style, width) = style.edge(width, out > 0.0);
            let (w, o) = edge_ramp(style, width * k, hidden, k);
            own[edge] = w;
            origin[edge] = r[edge] + out * o * paint::soft_edges::fade_extent(w);
        }
        (own, origin)
    }

    /// Like [`Self::edge_fade`], also resolving active progressive blur strips (`ScrollFade::blur`)
    /// when `allow_blur` is true (i.e. `!system_reduced_transparency`). For any edge with active
    /// blur, returns its strip parameters and moves that edge's alpha fade from the child `own`
    /// array into `blurred_fade`/`blurred_origin` so the GPU blurs sharp scrolled content BEFORE
    /// applying the alpha fade.
    #[doc(hidden)] pub fn edge_fade_with_blur(
        &self,
        n: &Node,
        f: [f32; 4],
        r: [f32; 4],
        k: f32,
        stuck: Option<f64>,
        allow_blur: bool,
        sticky_x_mask: u8,
    ) -> ([f32; 4], [f32; 4], Option<([crate::render::ScrollFadeBlurEdge; 4], [f32; 4], [f32; 4])>) {
        if !allow_blur || !n.scroll_edges.fade_style.has_blur() {
            let (own, origin) = self.edge_fade(n, f, r, k, stuck);
            return (own, origin, None);
        }
        let mut own = f.map(|v| (v * k).clamp(-65504.0, 65504.0));
        let width = n.scroll_edges.fade;
        let Some(st) = self.scrolls.get(&n.id).filter(|_| width > 0.0 && n.scroll.is_some()) else {
            return (own, r, None);
        };
        let offset = stuck.unwrap_or(st.offset) + f64::from(st.slack.height());
        let below = if stuck.is_some() { f64::from((-st.slack.height()).max(0.0)) } else { (st.max - offset).max(0.0) };
        let mut origin = r;
        let (y, x) = (n.scroll_axes.y(), n.scroll_axes.x());
        let style = n.scroll_edges.fade_style;
        let (left, right) = (st.x.offset, st.x.max - st.x.offset);
        let (left, right) = match st.x.flow { crate::el::Flow::Ltr => (left, right), crate::el::Flow::Rtl => (right, left) };
        let edges = [(y, 1, offset, -1.0), (y, 3, below, 1.0), (x, 0, left, -1.0), (x, 2, right, 1.0)];
        let mut blur_edges = [crate::render::ScrollFadeBlurEdge::default(); 4];
        let mut blur_fade = [0.0f32; 4];
        let mut blur_origin = r;
        let mut any_blur = false;
        for (_, edge, hidden, out) in edges.into_iter().filter(|e| e.0 && !(style.end_only && e.3 < 0.0)) {
            let (es, ew) = style.edge(width, out > 0.0);
            let (w, o) = edge_ramp(es, ew * k, hidden, k);
            let eff_origin = r[edge] + out * o * paint::soft_edges::fade_extent(w);
            // `below_sticky` defers progressive blur on the top edge and on horizontal edges that
            // have a frozen `sticky_left`/`sticky_right` column in this viewport; edges without
            // frozen columns keep their normal horizontal progressive blur.
            let blur_allowed = !(es.below_sticky && (edge == 1 || (sticky_x_mask & (1 << edge)) != 0));
            if blur_allowed && es.blur > 0.0 && w != 0.0 {
                let (strength, cur_w_pt) = edge_strength(es, ew, hidden);
                let sigma_px = (es.blur * k * strength).clamp(0.0, crate::render::layer_blur::MAX_SIGMA);
                let strip_w_px = (cur_w_pt * k).clamp(0.0, 65504.0);
                if sigma_px > crate::render::MIN_SCROLL_FADE_BLUR_PX && strip_w_px > 0.0 {
                    blur_edges[edge] = crate::render::ScrollFadeBlurEdge {
                        strip_width_px: strip_w_px,
                        sigma_edge_px: sigma_px,
                    };
                    blur_fade[edge] = w;
                    blur_origin[edge] = eff_origin;
                    own[edge] = 0.0;
                    origin[edge] = r[edge];
                    any_blur = true;
                    continue;
                }
            }
            own[edge] = w;
            origin[edge] = eff_origin;
        }
        let blur = any_blur.then_some((blur_edges, blur_fade, blur_origin));
        (own, origin, blur)
    }
}

impl RuntimeCore {
    /// Fade the clipped part of a growth card as its enclosing row folds.
    /// Other motion-gated masks follow descendant translation and presence.
    #[doc(hidden)] pub fn motion_fade(&self, i: usize, f: [f32; 4], r: [f32; 4], k: f32) -> [f32; 4] {
        let n = self.tree.node(i);
        if !n.vis.cold.get().is_some_and(|vc| vc.clip_fade_while_moving) {
            return f;
        }
        if let Some([inset, _]) = n.vis.growth_card {
            let hidden = self.node_h(n) * k - (r[3] - r[1]);
            // Independently rounded resting edges can lose a pixel. Keep
            // that last pixel of fade only at the enclosing fold's edge.
            let at_edge = || n.parent()
                .and_then(|p| self.paint.inh_cold_of(&self.paint.inh_scratch[p]).growth_bottom)
                .is_some_and(|bottom| (bottom - inset * k - r[3]).abs() < 0.5);
            let depth = if k > 0.0 && hidden > 0.0 && (hidden > 1.0 || at_edge()) { hidden / k } else { 0.0 };
            // Side fades still protect wide content at rest.
            return [f[0], f[1], f[2], f[3].clamp(-depth, depth)];
        }
        let store = self.scene.store();
        let mut animating = false;
        if store.active_len() > 0 {
            let root_present = self.tree.is_present(i);
            let mut cur = self.tree.walk_preorder_skip(i);
            cur.next();
            while let Some(j) = cur.next() {
                if root_present && self.tree.is_exiting(j) {
                    cur.skip_subtree(j);
                    continue;
                }
                let id = self.tree.node(j).id;
                if store.is_animating(id, prop::OFFSET) || store.is_animating(id, prop::PRESENCE) {
                    animating = true;
                    break;
                }
            }
        }
        if animating { f } else { [0.0; 4] }
    }

    /// Node `i`'s own soft-clip widths `f` (points) as a device-pixel fade and the rect its ramps
    /// start from. With `scroll_edge_fade`, top and bottom follow the content hidden under them:
    /// the ramp starts outside `r` so the edge itself only partly fades. `bottom` is the
    /// presented bottom edge (see `stuck_offset`).
    #[doc(hidden)] pub fn scroll_edge_fade(&self, i: usize, f: [f32; 4], r: [f32; 4], k: f32, bottom: f32) -> ([f32; 4], [f32; 4]) {
        let f = self.motion_fade(i, f, r, k);
        let n = self.tree.node(i);
        let stuck = if n.scroll_edges.fade > 0.0 && n.scroll.is_some() { self.stuck_offset(i, bottom) } else { None };
        self.scroll.edge_fade(n, f, r, k, stuck)
    }

    /// Like [`Self::scroll_edge_fade`], also returning active [`ScrollFade::blur`](crate::ScrollFade::blur)
    /// strip specs when blur is enabled and `system_reduced_transparency` is off.
    #[doc(hidden)] pub fn scroll_edge_fade_with_blur(
        &self,
        i: usize,
        f: [f32; 4],
        r: [f32; 4],
        k: f32,
        bottom: f32,
    ) -> ([f32; 4], [f32; 4], Option<([crate::render::ScrollFadeBlurEdge; 4], [f32; 4], [f32; 4])>) {
        let f = self.motion_fade(i, f, r, k);
        let n = self.tree.node(i);
        let stuck = if n.scroll_edges.fade > 0.0 && n.scroll.is_some() { self.stuck_offset(i, bottom) } else { None };
        let allow_blur = !self.host.system_reduced_transparency;
        let sticky_x_mask = if allow_blur
            && n.scroll_edges.fade_style.has_blur()
            && n.scroll_edges.fade_style.below_sticky
            && n.scroll_axes.x()
        {
            self.viewport_sticky_x_mask(i)
        } else {
            0
        };
        self.scroll.edge_fade_with_blur(n, f, r, k, stuck, allow_blur, sticky_x_mask)
    }

    /// Bitmask (`1 << 0` = physical Left, `1 << 2` = physical Right) of horizontal sticky edges
    /// owned by horizontal scroll viewport `vp` (excluding descendants inside nested horizontal
    /// scroll viewports).
    fn viewport_sticky_x_mask(&self, vp: usize) -> u8 {
        if !self.tree.has_sticky || !self.scroll.sticky_frame.is_ancestor(vp) {
            return 0;
        }
        let vp_present = self.tree.is_present(vp);
        let mut mask = 0u8;
        let mut cur = self.tree.walk_preorder_skip(vp);
        cur.next();
        while let Some(j) = cur.next() {
            let n = self.tree.node(j);
            if (vp_present && self.tree.is_exiting(j)) || (n.scroll.is_some() && n.scroll_axes.x()) {
                cur.skip_subtree(j);
                continue;
            }
            if !n.hidden()
                && n.above.is_none()
                && let Some((edge, _)) = self.scroll.sticky_x_of(&self.tree, j)
            {
                match edge {
                    crate::el::StickyEdge::Left => mask |= 1 << 0,
                    crate::el::StickyEdge::Right => mask |= 1 << 2,
                    _ => {}
                }
                if mask == ((1 << 0) | (1 << 2)) {
                    break;
                }
            }
        }
        mask
    }

    /// Under [`crate::ScrollFade::below_sticky`], the fade under the header heading `section`
    /// (its first child, `El::sticky_top`) while it's stuck at the top of its viewport, handed to
    /// the section's rows through its inherited paint state, from the section's own pass: the
    /// header paints above its siblings, so after them. The strength follows how far the section
    /// has scrolled past where the header sticks; while the next section's top pushes this header
    /// off (`next_top - band < height`) the fade ramp stops so rows are clear, while still
    /// clipping them at the pushed header's bottom so rows never bleed through a transparent
    /// header. The header keeps the clip it had (`sticky_bands`).
    #[doc(hidden)] pub fn fade_below_header(&mut self, section: usize, s: f32) {
        let h = section + 1;
        if self.tree.get_node(h).is_none_or(|c| c.parent() != Some(section)) { return; }
        let Some((crate::el::StickyEdge::Top, inset, false)) = self.sticky_y_of(h) else { return };
        let (frame, Some(viewport)) = self.sticky_frame_of(h, crate::el::StickyEdge::Top) else { return };
        let edges = self.tree.node(viewport).scroll_edges;
        if !edges.fade_style.below_sticky || edges.fade <= 0.0 { return; }
        let n = self.tree.node(h);
        let Some(p) = self.scene_presented_at(h, n.id) else { return };
        let own = self.scene_get_at(h, n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let inh = self.paint.inh_scratch[section];
        let top = p.rect.y - own.y + inh.dy + self.paint.row_dy_at(h);
        let left = p.rect.x - own.x + inh.dx;
        let row_h = self.paint.row_h_at(h);
        let height = if row_h >= 0.0 { row_h } else { p.rect.h };
        let shift = sticky::shift(crate::el::StickyEdge::Top, inset, [top, top + height, left, left + p.rect.w], frame);
        let (band, hidden) = (frame[0] + inset, frame[0] + inset - top);
        let pad_bottom = if self.tree.node(section).virtual_list() { 0.0 } else { self.node_inset(self.tree.node(section))[3] };
        let next_top = frame[3] + pad_bottom;
        if shift <= 0.0 { return; }
        let pushed = next_top - band < height;
        let im = *self.paint.inh_mod_of(&inh);
        let k = im.scale * s;
        let (w, o) = if pushed { (0.0, 0.0) } else { edge_ramp(edges.fade_style, edges.fade * k, f64::from(hidden), k) };
        if !pushed && w == 0.0 { return; }
        let mut cold = *self.paint.inh_cold_of(&inh);
        let raw_top = cold.anchor_to[1] + (top + shift - cold.anchor[1]) * im.scale;
        let raw_bottom = cold.anchor_to[1] + (top + shift + height - cold.anchor[1]) * im.scale;
        let bottom = if !inh.snap_off() && !n.vis_flags.no_pixel_snap() && im.turn == 0 && p.transform.rotate == 0.0 && !has_presented_3d(&self.scene, n) && !n.vis.has_layer_affine() && presented_press_scale_xy(&self.scene, n, self.node_target(h)).is_none() && (im.scale - 1.0).abs() <= 1e-5 {
            // Snap to the same device-pixel edge the stuck header box itself draws at (`pixel_snap::snap`),
            // rebasing `rigid[1]` to the viewport's pre-scroll rigid offset while pinned to the edge
            // so `round(edge + h)` matches `apply_sticky_inh_active` even for non-flush headers.
            let mut rigid = inh.rigid;
            if pushed {
                rigid[1] += shift;
            } else {
                rigid[1] = self.sticky_pinned_base_y(viewport).0;
            }
            let exact = [0.0, grid(raw_top, s) * s, 0.0, grid(raw_bottom, s) * s];
            paint::state::pixel_snap::snap(exact, [0.0; 4], rigid.map(|v| v * s), None, |_, c| c).0[3]
        } else {
            raw_bottom * s
        };
        let (inh_clip, mut inh_paint_clip) = self.paint.inh_clips_of(&inh);
        if pushed && bottom <= inh_paint_clip[1].max(inh_clip[1]) { return; }
        cold.paint_fade[1] = w;
        cold.paint_fade_origin[1] = if w == 0.0 { NO_CLIP[1] } else { bottom - o * paint::soft_edges::fade_extent(w) };
        upsert_sticky_band(&mut self.scroll.sticky_bands, StickyBand { parent: section, top: Some(inh_paint_clip[1]), left: None, right: None });
        inh_paint_clip[1] = inh_paint_clip[1].max(bottom);
        let new_clip_id = self.paint.store_inh_clips(inh.clip_id, inh_clip, inh_paint_clip, &mut cold);
        let new_cold = self.paint.store_inh_cold(inh.cold, cold);
        let inh = &mut self.paint.inh_scratch[section];
        inh.clip_id = new_clip_id;
        inh.cold = new_cold;
    }
}

/// Effective edge fade strength `s` (`0..=1`) and active strip width (points) for `ScrollFade::blur`:
/// `hidden / full_at` for `strength`, `min(hidden, max) / max` for `feather`.
fn edge_strength(style: crate::el::FadeStyle, width_pt: f32, hidden: f64) -> (f32, f32) {
    let hidden = hidden.max(0.0);
    if width_pt <= 0.0 || hidden <= 0.0 {
        return (0.0, 0.0);
    }
    if style.feather {
        let cur_w = width_pt.min(hidden as f32);
        ((cur_w / width_pt).clamp(0.0, 1.0), cur_w)
    } else {
        let full = if style.full_at > 0.0 { f64::from(style.full_at) } else { FADE_IN };
        ((hidden / full).clamp(0.0, 1.0) as f32, width_pt)
    }
}

/// The packed ramp `(width, offset)` (see [`partial`]) for an edge with `hidden` points under
/// it, `width` device pixels wide at `k` device pixels a point; a negative width ramps linearly,
/// and a width above [`crate::render::instance::STOP_FADE_BIAS`] uses explicit piecewise-linear stops.
#[doc(hidden)] pub fn edge_ramp(style: crate::el::FadeStyle, width: f32, hidden: f64, k: f32) -> (f32, f32) {
    let width = width.clamp(0.0, 65504.0);
    if style.feather {
        let w = width.min(hidden.max(0.0) as f32 * k).min(65504.0);
        if w <= 0.0 { return (0.0, 0.0); }
        if style.stops.is_some() { return (crate::render::STOP_FADE_BIAS + w, 0.0); }
        return (if style.linear { -w } else { w }, 0.0);
    }
    let full = if style.full_at > 0.0 { f64::from(style.full_at) } else { FADE_IN };
    let strength = (hidden / full).clamp(0.0, 1.0) as f32;
    if let Some(stops) = style.stops {
        let (w, o) = partial_stops(width, strength, stops);
        return (if w > 0.0 { crate::render::STOP_FADE_BIAS + w.min(65504.0) } else { 0.0 }, o);
    }
    if !style.linear {
        let (w, o) = partial(width, strength);
        return (w.min(65504.0), o);
    }
    let (w, o) = partial_linear(width, strength);
    (-w.min(65504.0), o)
}

/// [`partial`] on a piecewise-linear ramp through `stops`: finds the exact normalized `offset`
/// whose curve value equals `1 - strength` so the edge shows `1 - strength` and reaches full
/// alpha `width` pixels in.
fn partial_stops(width: f32, strength: f32, stops: [(f32, f32); 3]) -> (f32, f32) {
    if strength <= 0.0 || width <= 0.0 { return (0.0, 0.0); }
    if strength >= 1.0 { return (width, 0.0); }
    let target = 1.0 - strength;
    let pts = [stops[0], stops[1], stops[2], (1.0, 1.0)];
    let (mut px, mut py) = (0.0f32, 0.0f32);
    let mut offset = target;
    for (nx, ny) in pts {
        if target <= ny {
            let dy = ny - py;
            offset = if dy > 1e-6 { px + (nx - px) * ((target - py) / dy) } else { nx };
            break;
        }
        px = nx;
        py = ny;
    }
    let offset = offset.clamp(0.0, 0.995);
    (width / (1.0 - offset), offset)
}

/// [`partial`] on a linear ramp: it starts `1 - strength` of the way in, so the edge shows
/// `1 - strength` and the ramp reaches full alpha `width` in.
fn partial_linear(width: f32, strength: f32) -> (f32, f32) {
    if strength <= 0.0 || width <= 0.0 { return (0.0, 0.0); }
    if strength >= 1.0 { return (width, 0.0); }
    let offset = (1.0 - strength).min(0.995);
    (width / (1.0 - offset), offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_ramp_starts_at_one_minus_strength_and_ends_at_the_full_width() {
        let smooth = |x: f32| { let x = x.clamp(0.0, 1.0); x * x * (3.0 - 2.0 * x) };
        assert_eq!(partial(24.0, 0.0), (0.0, 0.0), "nothing hidden: a hard edge");
        assert_eq!(partial(24.0, 1.0), (24.0, 0.0), "fully hidden: the plain ramp");
        for s in [0.1, 0.25, 0.5, 0.75, 0.9] {
            let (w, o) = partial(24.0, s);
            assert!((smooth(o) - (1.0 - s)).abs() < 1e-4, "edge alpha {} at strength {s}", smooth(o));
            assert!(((1.0 - o) * w - 24.0).abs() < 1e-3, "full alpha 24 in at strength {s}");
        }
    }

    #[test]
    fn reveal_leaves_the_margin_unless_the_row_cannot_fit_it() {
        assert_eq!(reveal(100.0, 300.0, 20.0, 200.0, 0.0), 120.0, "flush below");
        assert_eq!(reveal(100.0, 300.0, 20.0, 200.0, 24.0), 144.0, "clear of a 24pt fade below");
        assert_eq!(reveal(100.0, 90.0, 20.0, 200.0, 24.0), 66.0, "and above");
        assert_eq!(reveal(100.0, 150.0, 20.0, 200.0, 24.0), 100.0, "already clear: no move");
        assert_eq!(reveal(100.0, 300.0, 180.0, 200.0, 24.0), 290.0, "a tall row splits what space is left");
        assert_eq!(reveal(100.0, 300.0, 500.0, 200.0, 24.0), 600.0, "a row taller than the viewport, below: its end");
        assert_eq!(reveal(600.0, 300.0, 500.0, 200.0, 24.0), 600.0, "and placing it again leaves it there");
        assert_eq!(reveal(400.0, 300.0, 500.0, 200.0, 24.0), 400.0, "a row filling the viewport: no move");
        assert_eq!(reveal(700.0, 300.0, 500.0, 200.0, 24.0), 300.0, "its end in view: its start");
    }

    #[test]
    fn reveal_sides_applies_independent_start_and_end_margins() {
        assert_eq!(reveal_sides(100.0, 300.0, 20.0, 200.0, (0.0, 48.0)), 168.0, "clear of bottom bar");
        assert_eq!(reveal_sides(100.0, 90.0, 20.0, 200.0, (0.0, 48.0)), 90.0, "flush at top");
        assert_eq!(reveal_sides(100.0, 100.0, 20.0, 200.0, (0.0, 48.0)), 100.0, "already flush at top");
        assert_eq!(reveal_sides(100.0, 240.0, 20.0, 200.0, (0.0, 48.0)), 108.0, "inside bottom inset moves up");
        assert_eq!(reveal_sides(100.0, 300.0, 180.0, 200.0, (0.0, 48.0)), 300.0, "tall row gives all spare room to bottom");
        assert_eq!(reveal_sides(100.0, 300.0, 180.0, 200.0, (10.0, 30.0)), 295.0, "tall row splits spare room proportionally");
    }

    #[test]
    fn reveal_focus_sides_aligns_nearest_edge_when_larger_than_viewport() {
        assert_eq!(reveal_focus_sides(0.0, 20.0, 1500.0, 300.0, (0.0, 0.0)), 20.0, "start in view: align start");
        assert_eq!(reveal_focus_sides(100.0, 300.0, 500.0, 200.0, (24.0, 24.0)), 300.0, "below viewport: align start");
        assert_eq!(reveal_focus_sides(300.0, 300.0, 500.0, 200.0, (24.0, 24.0)), 300.0, "aligned at start: no move");
        assert_eq!(reveal_focus_sides(400.0, 300.0, 500.0, 200.0, (24.0, 24.0)), 400.0, "covering viewport: no move");
        assert_eq!(reveal_focus_sides(700.0, 300.0, 500.0, 200.0, (24.0, 24.0)), 600.0, "end in view: align end");
        assert_eq!(reveal_focus_sides(900.0, 300.0, 500.0, 200.0, (24.0, 24.0)), 600.0, "above viewport: align end");
        assert_eq!(reveal_focus_sides(100.0, 300.0, 20.0, 200.0, (24.0, 24.0)), 144.0, "fitting element: matches reveal_sides");
    }

}
