//! Pure-Rust web (`wasm32`) DOM overlay frame planning, CSS `clip-path` occlusion mask
//! generation, flat diffed update encoding, and focus JSON helpers shared between Rust and
//! `platform/web/bridge.js`.
//!
//! Kept platform-independent so every coordinate conversion, scroll-clip split, rounded-corner
//! occlusion SVG path, z-index assignment, and focus event parser runs under deterministic unit
//! tests on native targets.

#![cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]

use rune_json::{Value, json};

use super::super::cutout::{
    ClipCutout, MaskPlan, any_cutouts_overlap, clip_cutouts_from_draw, plan_mask,
    rounded_clip_from_draw, subtract_rects,
};
use super::super::focus::{FocusDir, PlatformFocusEvent, ResponderCommand};
use super::super::{
    NativeViewDraw, NativeViewId, NativeViewPlacement, clip_and_inner_frames, dedup_last_indices,
};

/// Planned CSS-pixel state for one visible hosted [`NativeView`](super::super::NativeView) slot on web.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct WebSlotPlan {
    #[doc(hidden)] pub view_id: NativeViewId,
    /// Outer clip wrapper `[left, top, width, height]` in CSS pixels relative to the overlay layer.
    #[doc(hidden)] pub clip_frame: [f64; 4],
    /// Inner host container `[left, top, width, height]` in CSS pixels relative to `clip_frame`.
    #[doc(hidden)] pub inner_frame: [f64; 4],
    /// Clamped corner radius in CSS pixels (`0.0` when square).
    #[doc(hidden)] pub radius: f64,
    /// Effective opacity in `0.0..=1.0`, rounded to 3 decimal places.
    #[doc(hidden)] pub opacity: f64,
    /// True inside an `El::inert` subtree: visible, non-interactive, skipped in Tab order.
    #[doc(hidden)] pub inert: bool,
    /// True when non-modal overlays completely cover `clip_frame`.
    #[doc(hidden)] pub fully_occluded: bool,
    /// Optional CSS `clip-path` value for non-modal overlay occlusion cutouts.
    #[doc(hidden)] pub clip_path: Option<String>,
    /// 1-based CSS `z-index` matching back-to-front painter's order.
    #[doc(hidden)] pub z_index: u32,
    /// True when hosted beneath Rune's canvas in `[data-rune-native-views-under]`.
    #[doc(hidden)] pub under: bool,
}

/// Inbound focus notification sent from `bridge.js` for a hosted DOM native view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WebFocusSignal {
    /// Standard cross-platform focus handoff event (`Entered`, `Refused`, `ClickedIn`, `TabbedOut`).
    Platform(PlatformFocusEvent),
    /// Focus moved out of `view` onto an element outside Rune (for example host page DOM or
    /// `document.body`), so Rune should clear focus on `view` without stealing DOM focus back.
    Blurred { view: NativeViewId },
}

/// Rounds `v` to 0.01 CSS pixels, normalizing `-0.0` and non-finite inputs to `0.0`.
#[inline]
#[doc(hidden)] pub fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

/// Rounds `v` to 0.001 (used for CSS opacity), normalizing `-0.0` and non-finite inputs to `0.0`.
#[inline]
fn round3(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn push_u64(out: &mut String, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for &b in &buf[i..] {
        out.push(b as char);
    }
}

/// Formats `v` rounded to 0.01 CSS pixels with minimal trailing digits (e.g. `10`, `12.5`, `3.25`).
#[doc(hidden)] pub fn push_css_num(out: &mut String, v: f64) {
    let r = round2(v);
    let cents = (r * 100.0).round() as i64;
    if cents == 0 {
        out.push('0');
        return;
    }
    if cents < 0 {
        out.push('-');
    }
    let abs = cents.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    push_u64(out, whole);
    if frac == 0 {
        return;
    }
    out.push('.');
    if frac % 10 == 0 {
        out.push((b'0' + (frac / 10) as u8) as char);
    } else {
        out.push((b'0' + (frac / 10) as u8) as char);
        out.push((b'0' + (frac % 10) as u8) as char);
    }
}

/// Appends one clockwise axis-aligned rectangle SVG subpath `M x0 y0 H x1 V y1 H x0 Z`.
pub(super) fn push_rect_subpath(out: &mut String, rect: [f64; 4]) {
    let x0 = rect[0];
    let y0 = rect[1];
    let x1 = rect[0] + rect[2];
    let y1 = rect[1] + rect[3];
    if !out.is_empty() {
        out.push(' ');
    }
    out.push('M');
    push_css_num(out, x0);
    out.push(' ');
    push_css_num(out, y0);
    out.push('H');
    push_css_num(out, x1);
    out.push('V');
    push_css_num(out, y1);
    out.push('H');
    push_css_num(out, x0);
    out.push('Z');
}

/// Appends one clockwise rounded-rectangle SVG subpath for `cutout`.
pub(super) fn push_cutout_subpath(out: &mut String, cutout: &ClipCutout) {
    let [tl, tr, br, bl] = cutout.radii;
    if tl <= 0.0 && tr <= 0.0 && br <= 0.0 && bl <= 0.0 {
        push_rect_subpath(out, cutout.rect);
        return;
    }
    let [x0, y0, w, h] = cutout.rect;
    let x1 = x0 + w;
    let y1 = y0 + h;
    if !out.is_empty() {
        out.push(' ');
    }
    out.push('M');
    push_css_num(out, x0 + tl);
    out.push(' ');
    push_css_num(out, y0);
    out.push('H');
    push_css_num(out, x1 - tr);
    if tr > 0.0 {
        out.push('A');
        push_css_num(out, tr);
        out.push(' ');
        push_css_num(out, tr);
        out.push_str(" 0 0 1 ");
        push_css_num(out, x1);
        out.push(' ');
        push_css_num(out, y0 + tr);
    }
    out.push('V');
    push_css_num(out, y1 - br);
    if br > 0.0 {
        out.push('A');
        push_css_num(out, br);
        out.push(' ');
        push_css_num(out, br);
        out.push_str(" 0 0 1 ");
        push_css_num(out, x1 - br);
        out.push(' ');
        push_css_num(out, y1);
    }
    out.push('H');
    push_css_num(out, x0 + bl);
    if bl > 0.0 {
        out.push('A');
        push_css_num(out, bl);
        out.push(' ');
        push_css_num(out, bl);
        out.push_str(" 0 0 1 ");
        push_css_num(out, x0);
        out.push(' ');
        push_css_num(out, y1 - bl);
    }
    out.push('V');
    push_css_num(out, y0 + tl);
    if tl > 0.0 {
        out.push('A');
        push_css_num(out, tl);
        out.push(' ');
        push_css_num(out, tl);
        out.push_str(" 0 0 1 ");
        push_css_num(out, x0 + tl);
        out.push(' ');
        push_css_num(out, y0);
    }
    out.push('Z');
}

/// Builds the CSS `clip-path` value for a clip box of size `(clip_w, clip_h)` occluded by
/// `cutouts` under `plan`.
///
/// - [`MaskPlan::None`] returns `None` (ordinary `overflow: hidden` suffices).
/// - [`MaskPlan::FullyOccluded`] returns `Some("inset(50%)")` so both rendering and pointer hit
///   testing collapse to an empty region.
/// - [`MaskPlan::EvenOddCutouts`] returns `path(evenodd, '...')` containing the full clip box plus
///   each disjoint sharp or rounded cutout hole.
/// - [`MaskPlan::DisjointVisibleRects`] returns `path(nonzero, '...')` covering only the
///   pairwise-disjoint visible fragments so overlapping holes never invert parity back to visible.
#[doc(hidden)] pub fn css_clip_path(
    clip_w: f64,
    clip_h: f64,
    cutouts: &[ClipCutout],
    plan: &MaskPlan,
) -> Option<String> {
    match plan {
        MaskPlan::None => None,
        MaskPlan::FullyOccluded => Some("inset(50%)".into()),
        MaskPlan::EvenOddCutouts => {
            let mut path = String::with_capacity(64 + cutouts.len() * 64);
            push_rect_subpath(&mut path, [0.0, 0.0, clip_w, clip_h]);
            for cutout in cutouts {
                push_cutout_subpath(&mut path, cutout);
            }
            Some(format!("path(evenodd, '{path}')"))
        }
        MaskPlan::DisjointVisibleRects(visible) => {
            if visible.is_empty() {
                return Some("inset(50%)".into());
            }
            let mut path = String::with_capacity(visible.len() * 48);
            for &rect in visible {
                push_rect_subpath(&mut path, rect);
            }
            Some(format!("path(nonzero, '{path}')"))
        }
    }
}

impl WebSlotPlan {
    /// Converts one physical-pixel [`NativeViewDraw`] into a CSS-pixel [`WebSlotPlan`].
    ///
    /// `scale` is `Runtime::window_scale()` (physical pixels per CSS pixel), and `doc_y_offset` is
    /// `0.0` in viewport/embedded mode or `page_offset * zoom` in `App::web_document` mode.
    #[doc(hidden)] pub fn from_draw(
        draw: &NativeViewDraw,
        scale: f32,
        doc_y_offset: f64,
        z_index: u32,
    ) -> Option<Self> {
        Self::from_draw_with_under(draw, scale, doc_y_offset, z_index, true)
    }

    /// Like [`Self::from_draw`], degrading [`NativeViewPlacement::Under`] to `Above` when
    /// `allow_under` is `false` (for example on an opaque 2D/WebGL2 fallback canvas).
    #[doc(hidden)] pub fn from_draw_with_under(
        draw: &NativeViewDraw,
        scale: f32,
        doc_y_offset: f64,
        z_index: u32,
        allow_under: bool,
    ) -> Option<Self> {
        if !draw.rect.iter().all(|v| v.is_finite()) || draw.rect[2] <= 0.0 || draw.rect[3] <= 0.0 {
            return None;
        }
        let (rect, clip, raw_radius) = draw.points(scale);
        let (unshifted_clip, inner_frame) = clip_and_inner_frames(rect, clip);
        if unshifted_clip[2] <= 0.0 || unshifted_clip[3] <= 0.0 {
            return None;
        }
        let under = allow_under && draw.placement == NativeViewPlacement::Under;
        let cutouts = clip_cutouts_from_draw(unshifted_clip, &draw.occluders, scale);
        let mask_plan = plan_mask(unshifted_clip[2], unshifted_clip[3], &cutouts);
        let fully_occluded = matches!(mask_plan, MaskPlan::FullyOccluded);
        let rounded_clip = rounded_clip_from_draw(unshifted_clip, draw.rounded_clip, scale);
        // Under-hosted views rely on Rune's canvas compositing above them and the hit-shield
        // for pointer routing, so leave the slot wrapper unmasked by occluders.
        let clip_path = if under {
            None
        } else {
            super::rounded_clip::css_clip_path_with_rounded(
                unshifted_clip[2],
                unshifted_clip[3],
                &cutouts,
                &mask_plan,
                rounded_clip.as_ref(),
            )
        };
        let half_inner = inner_frame[2].min(inner_frame[3]) * 0.5;
        let radius = round2(raw_radius.clamp(0.0, half_inner.max(0.0)));
        let radius = if radius < 0.05 { 0.0 } else { radius };
        let dy = if doc_y_offset.is_finite() { doc_y_offset } else { 0.0 };
        let clip_frame = [
            round2(unshifted_clip[0]),
            round2(unshifted_clip[1] + dy),
            round2(unshifted_clip[2]),
            round2(unshifted_clip[3]),
        ];
        if clip_frame[2] <= 0.0 || clip_frame[3] <= 0.0 {
            return None;
        }
        let inner_frame = inner_frame.map(round2);
        let opacity = round3(f64::from(draw.opacity.clamp(0.0, 1.0)));
        Some(Self {
            view_id: draw.view_id,
            clip_frame,
            inner_frame,
            radius,
            opacity,
            inert: draw.inert,
            fully_occluded,
            clip_path,
            z_index,
            under,
        })
    }
}

/// Plans all deduplicated visible [`NativeViewDraw`]s for one browser frame in back-to-front
/// painter's order, assigning 1-based CSS `z-index` values.
#[doc(hidden)] pub fn build_frame_plan(
    draws: &[NativeViewDraw],
    scale: f32,
    doc_y_offset: f64,
) -> Vec<WebSlotPlan> {
    build_frame_plan_with_under(draws, scale, doc_y_offset, true)
}

/// Like [`build_frame_plan`], degrading [`NativeViewPlacement::Under`] slots to `Above` when
/// `allow_under` is `false`.
#[doc(hidden)] pub fn build_frame_plan_with_under(
    draws: &[NativeViewDraw],
    scale: f32,
    doc_y_offset: f64,
    allow_under: bool,
) -> Vec<WebSlotPlan> {
    let winners = dedup_last_indices(draws);
    let mut out = Vec::with_capacity(winners.len());
    for idx in winners {
        let z_index = u32::try_from(out.len() + 1).unwrap_or(u32::MAX);
        if let Some(plan) =
            WebSlotPlan::from_draw_with_under(&draws[idx], scale, doc_y_offset, z_index, allow_under)
        {
            out.push(plan);
        }
    }
    out
}

struct UnderRegion {
    rect: [f64; 4],
    radii: [f64; 4],
    cutouts: Vec<ClipCutout>,
    mask: MaskPlan,
}

fn clip_cutout_to_bounds(
    c: &ClipCutout,
    dx: f64,
    dy: f64,
    bx0: f64,
    by0: f64,
    bx1: f64,
    by1: f64,
) -> Option<ClipCutout> {
    const EPS: f64 = 0.01;
    let rx0 = c.rect[0] + dx;
    let ry0 = c.rect[1] + dy;
    let rx1 = rx0 + c.rect[2];
    let ry1 = ry0 + c.rect[3];
    let x0 = rx0.max(bx0);
    let y0 = ry0.max(by0);
    let x1 = rx1.min(bx1);
    let y1 = ry1.min(by1);
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let trim_l = x0 > rx0 + EPS;
    let trim_t = y0 > ry0 + EPS;
    let trim_r = x1 < rx1 - EPS;
    let trim_b = y1 < ry1 - EPS;
    let cap = (w.min(h) * 0.5).max(0.0);
    let radii = [
        if trim_t || trim_l { 0.0 } else { c.radii[0].min(cap) },
        if trim_t || trim_r { 0.0 } else { c.radii[1].min(cap) },
        if trim_b || trim_r { 0.0 } else { c.radii[2].min(cap) },
        if trim_b || trim_l { 0.0 } else { c.radii[3].min(cap) },
    ];
    Some(ClipCutout { rect: [x0, y0, w, h], radii })
}

fn corner_box(rect: [f64; 4], corner: usize, r: f64) -> [f64; 4] {
    let [x0, y0, w, h] = rect;
    match corner {
        0 => [x0, y0, r, r],
        1 => [x0 + w - r, y0, r, r],
        2 => [x0 + w - r, y0 + h - r, r, r],
        _ => [x0, y0 + h - r, r, r],
    }
}

fn rects_overlap_strict(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn cutout_covers_rect(c: &ClipCutout, b: [f64; 4]) -> bool {
    let [cx, cy, cw, ch] = c.rect;
    if b[0] < cx || b[1] < cy || b[0] + b[2] > cx + cw || b[1] + b[3] > cy + ch {
        return false;
    }
    c.radii
        .iter()
        .enumerate()
        .all(|(idx, &cr)| cr <= 0.0 || !rects_overlap_strict(corner_box(c.rect, idx, cr), b))
}

/// Returns per-corner radii safe to emit on a disjoint `evenodd` hole without inverting parity in
/// any rounded corner spandrel, or `None` when an occluder partially overlaps a rounded corner
/// (requiring the conservative `nonzero` fallback).
fn resolve_evenodd_radii(
    rect: [f64; 4],
    radii: [f64; 4],
    cutouts: &[ClipCutout],
) -> Option<[f64; 4]> {
    let mut out = radii;
    for (idx, &rad) in radii.iter().enumerate() {
        if rad <= 0.0 {
            continue;
        }
        let cb = corner_box(rect, idx, rad);
        let (mut touched, mut covered) = (false, false);
        for c in cutouts {
            if !rects_overlap_strict(c.rect, cb) {
                continue;
            }
            touched = true;
            if cutout_covers_rect(c, cb) {
                covered = true;
                break;
            }
        }
        if touched {
            if covered {
                out[idx] = 0.0;
            } else {
                return None;
            }
        }
    }
    Some(out)
}

/// Appends conservative axis-aligned L-bar pairs covering the full circular corner spandrel
/// `bbox(rect) \ rounded(rect, radii)` so `nonzero` shield fallbacks never leak clicks through
/// visually opaque rounded corners.
fn push_corner_spandrel_shields(out: &mut Vec<ClipCutout>, rect: [f64; 4], radii: [f64; 4]) {
    let [x0, y0, w, h] = rect;
    let (x1, y1) = (x0 + w, y0 + h);
    let factor = 1.0 - std::f64::consts::FRAC_1_SQRT_2;
    let mut push = |r: [f64; 4]| {
        if r[2] > 0.0 && r[3] > 0.0 {
            out.push(ClipCutout { rect: r, radii: [0.0; 4] });
        }
    };
    for (idx, &rad) in radii.iter().enumerate() {
        let r = rad.min(w).min(h);
        if r <= 0.0 {
            continue;
        }
        // Any (dx, dy) in [0, r]^2 with (r - dx)^2 + (r - dy)^2 >= r^2 satisfies
        // min(dx, dy) <= r * (1 - 1/sqrt(2)); ceil to 0.01 px to stay conservative.
        let k = (((r * factor) * 100.0).ceil() / 100.0).min(r);
        match idx {
            0 => { push([x0, y0, r, k]); push([x0, y0, k, r]); }
            1 => { push([x1 - r, y0, r, k]); push([x1 - k, y0, k, r]); }
            2 => { push([x1 - r, y1 - k, r, k]); push([x1 - k, y1 - r, k, r]); }
            _ => { push([x0, y1 - k, r, k]); push([x0, y1 - r, k, r]); }
        }
    }
}

/// Builds the CSS `clip-path` for `[data-rune-native-views-shield]` above Rune's canvas, covering
/// `[0, 0, layer_size[0], layer_size[1]]` while punching holes over the uncovered regions of every
/// interactive `Under` slot (`!inert && !fully_occluded`).
///
/// Returns `None` when no interactive `Under` slot is visible (the shield stays hidden and the
/// canvas handles pointer events directly), and `Some("inset(50%)")` when uncovered `Under` slots
/// span the entire layer.
#[doc(hidden)] pub fn build_shield_clip_path(
    draws: &[NativeViewDraw],
    plans: &[WebSlotPlan],
    scale: f32,
    doc_y_offset: f64,
    layer_size: [f64; 2],
) -> Option<String> {
    if !layer_size[0].is_finite()
        || !layer_size[1].is_finite()
        || layer_size[0] <= 0.0
        || layer_size[1] <= 0.0
    {
        return None;
    }
    let lw = round2(layer_size[0]);
    let lh = round2(layer_size[1]);
    if lw <= 0.0 || lh <= 0.0 {
        return None;
    }
    let dy = if doc_y_offset.is_finite() { doc_y_offset } else { 0.0 };
    let mut regions = Vec::new();
    for plan in plans {
        if !plan.under || plan.inert || plan.fully_occluded {
            continue;
        }
        let Some(draw) = draws.iter().rev().find(|d| d.view_id == plan.view_id) else {
            continue;
        };
        let (rect, clip, raw_radius) = draw.points(scale);
        let (unshifted_clip, inner_frame) = clip_and_inner_frames(rect, clip);
        let sx = unshifted_clip[0];
        let sy = unshifted_clip[1] + dy;
        let x0 = sx.max(0.0);
        let y0 = sy.max(0.0);
        let x1 = (sx + unshifted_clip[2]).min(lw);
        let y1 = (sy + unshifted_clip[3]).min(lh);
        let rw = x1 - x0;
        let rh = y1 - y0;
        if rw <= 0.0 || rh <= 0.0 {
            continue;
        }
        let raw_cutouts = clip_cutouts_from_draw(unshifted_clip, &draw.occluders, scale);
        let cutouts: Vec<ClipCutout> = raw_cutouts
            .iter()
            .filter_map(|c| clip_cutout_to_bounds(c, sx, sy, x0, y0, x1, y1))
            .collect();
        let local_cutouts: Vec<ClipCutout> = cutouts
            .iter()
            .map(|c| ClipCutout {
                rect: [c.rect[0] - x0, c.rect[1] - y0, c.rect[2], c.rect[3]],
                radii: c.radii,
            })
            .collect();
        let mask = plan_mask(rw, rh, &local_cutouts);
        if matches!(mask, MaskPlan::FullyOccluded) {
            continue;
        }
        let radii = if raw_radius >= 0.05 {
            let half = (inner_frame[2].min(inner_frame[3]) * 0.5).max(0.0);
            let r = round2(raw_radius.clamp(0.0, half));
            let inner = ClipCutout {
                rect: [sx + inner_frame[0], sy + inner_frame[1], inner_frame[2], inner_frame[3]],
                radii: [r; 4],
            };
            clip_cutout_to_bounds(&inner, 0.0, 0.0, x0, y0, x1, y1).map_or([0.0; 4], |c| c.radii)
        } else {
            [0.0; 4]
        };
        regions.push(UnderRegion { rect: [x0, y0, rw, rh], radii, cutouts, mask });
    }
    if regions.is_empty() {
        return None;
    }
    let outers: Vec<ClipCutout> = regions
        .iter()
        .map(|r| ClipCutout { rect: r.rect, radii: r.radii })
        .collect();
    let evenodd_radii: Option<Vec<[f64; 4]>> = if !any_cutouts_overlap(&outers)
        && regions
            .iter()
            .all(|r| matches!(r.mask, MaskPlan::None | MaskPlan::EvenOddCutouts))
    {
        regions.iter().map(|r| resolve_evenodd_radii(r.rect, r.radii, &r.cutouts)).collect()
    } else {
        None
    };
    if let Some(eff_radii) = evenodd_radii {
        if regions.len() == 1 {
            let r = &regions[0];
            if r.cutouts.is_empty()
                && eff_radii[0] == [0.0; 4]
                && r.rect[0] <= 0.01
                && r.rect[1] <= 0.01
                && r.rect[2] >= lw - 0.01
                && r.rect[3] >= lh - 0.01
            {
                return Some("inset(50%)".into());
            }
        }
        let subpaths: usize = 1 + regions.iter().map(|r| 1 + r.cutouts.len()).sum::<usize>();
        let mut path = String::with_capacity(subpaths * 56);
        push_rect_subpath(&mut path, [0.0, 0.0, lw, lh]);
        for (r, radii) in regions.iter().zip(eff_radii) {
            push_cutout_subpath(&mut path, &ClipCutout { rect: r.rect, radii });
            for c in &r.cutouts {
                push_cutout_subpath(&mut path, c);
            }
        }
        return Some(format!("path(evenodd, '{path}')"));
    }
    let mut holes = Vec::new();
    for r in &regions {
        let mut blocked = r.cutouts.clone();
        push_corner_spandrel_shields(&mut blocked, r.rect, r.radii);
        for rect in subtract_rects(r.rect, &blocked) {
            holes.push(ClipCutout { rect, radii: [0.0; 4] });
        }
    }
    if holes.is_empty() {
        return None;
    }
    let shield_rects = subtract_rects([0.0, 0.0, lw, lh], &holes);
    if shield_rects.is_empty() {
        return Some("inset(50%)".into());
    }
    let mut path = String::with_capacity(shield_rects.len() * 48);
    for rect in shield_rects {
        push_rect_subpath(&mut path, rect);
    }
    Some(format!("path(nonzero, '{path}')"))
}

/// Number of `f64` lanes emitted per changed or hidden slot by [`encode_slot_updates`]:
/// `[id_lo, id_hi, cx, cy, cw, ch, ix, iy, iw, ih, radius, opacity, flags, z_index]`.
#[doc(hidden)] pub const SLOT_UPDATE_STRIDE: usize = 14;
/// Slot flag: inside an `El::inert` subtree (visible, non-interactive, skipped in Tab order).
#[doc(hidden)] pub const SLOT_FLAG_INERT: u32 = 1 << 0;
/// Slot flag: completely covered by non-modal overlays.
#[doc(hidden)] pub const SLOT_FLAG_OCCLUDED: u32 = 1 << 1;
/// Slot flag: slot currently carries a CSS `clip-path` value.
#[doc(hidden)] pub const SLOT_FLAG_HAS_CLIP_PATH: u32 = 1 << 2;
/// Slot flag: `clip-path` changed (or initial/forced sync); consumes one NUL-delimited entry from
/// `clip_paths` iff [`SLOT_FLAG_HAS_CLIP_PATH`] is also set, otherwise clears `clipPath`.
#[doc(hidden)] pub const SLOT_FLAG_CLIP_PATH_CHANGED: u32 = 1 << 3;
/// Slot flag: hide a slot present in `prev` and absent from `next`.
#[doc(hidden)] pub const SLOT_FLAG_HIDE: u32 = 1 << 4;
/// Slot flag: mount slot in `[data-rune-native-views-under]` beneath Rune's canvas.
#[doc(hidden)] pub const SLOT_FLAG_UNDER: u32 = 1 << 5;

/// Encodes only changed, newly attached, forced, and newly hidden slots into reusable `nums`
/// (stride [`SLOT_UPDATE_STRIDE`]) and NUL-delimited `clip_paths` buffers for
/// `platform/web/bridge.js::syncNativeViews`.
#[doc(hidden)] pub fn encode_slot_updates(
    prev: &[WebSlotPlan],
    next: &[WebSlotPlan],
    newly_attached: &[NativeViewId],
    force_all: bool,
    nums: &mut Vec<f64>,
    clip_paths: &mut String,
) {
    nums.clear();
    clip_paths.clear();
    let mut clip_count = 0usize;

    for plan in next {
        let is_new = newly_attached.contains(&plan.view_id);
        let prev_plan = prev.iter().find(|p| p.view_id == plan.view_id);
        if !force_all && !is_new && prev_plan == Some(plan) {
            continue;
        }
        let raw = plan.view_id.get();
        let clip_changed = force_all
            || is_new
            || prev_plan.is_none_or(|old| {
                old.clip_path != plan.clip_path
                    || old.fully_occluded != plan.fully_occluded
                    || old.under != plan.under
            });
        let mut flags = 0u32;
        if plan.inert {
            flags |= SLOT_FLAG_INERT;
        }
        if plan.fully_occluded {
            flags |= SLOT_FLAG_OCCLUDED;
        }
        if plan.under {
            flags |= SLOT_FLAG_UNDER;
        }
        if clip_changed {
            flags |= SLOT_FLAG_CLIP_PATH_CHANGED;
        }
        if let Some(cp) = &plan.clip_path {
            flags |= SLOT_FLAG_HAS_CLIP_PATH;
            if clip_changed {
                debug_assert!(!cp.as_bytes().contains(&0), "CSS clip-path must not contain NUL");
                if clip_count > 0 {
                    clip_paths.push('\0');
                }
                clip_paths.push_str(cp);
                clip_count += 1;
            }
        }
        nums.extend_from_slice(&[
            f64::from((raw & 0xffff_ffff) as u32),
            f64::from((raw >> 32) as u32),
            plan.clip_frame[0],
            plan.clip_frame[1],
            plan.clip_frame[2],
            plan.clip_frame[3],
            plan.inner_frame[0],
            plan.inner_frame[1],
            plan.inner_frame[2],
            plan.inner_frame[3],
            plan.radius,
            plan.opacity,
            f64::from(flags),
            f64::from(plan.z_index),
        ]);
    }

    for old in prev {
        if !next.iter().any(|p| p.view_id == old.view_id) {
            let raw = old.view_id.get();
            nums.extend_from_slice(&[
                f64::from((raw & 0xffff_ffff) as u32),
                f64::from((raw >> 32) as u32),
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                f64::from(SLOT_FLAG_HIDE),
                0.0,
            ]);
        }
    }
}

/// Serializes a deferred [`ResponderCommand`] into JSON for `bridge.js::focusNativeView`.
#[doc(hidden)] pub fn responder_command_json(cmd: ResponderCommand) -> String {
    match cmd {
        ResponderCommand::Enter { view, dir, seq } => json!({
            "kind": "enter",
            "id": view.get().to_string(),
            "backward": dir.is_backward(),
            "seq": seq,
        })
        .to_string(),
        ResponderCommand::Reclaim { view } => json!({
            "kind": "reclaim",
            "id": view.map(|v| v.get().to_string()),
        })
        .to_string(),
    }
}

fn parse_view_id(value: &Value) -> Option<NativeViewId> {
    let raw = match value {
        Value::String(s) => s.parse::<u64>().ok()?,
        other => other.as_u64()?,
    };
    NativeViewId::from_raw(raw)
}

/// Parses an inbound `native_view_focus` JSON event emitted by `bridge.js`.
#[doc(hidden)] pub fn parse_focus_event(event: &Value) -> Option<WebFocusSignal> {
    let view = parse_view_id(&event["id"])?;
    match event["event"].as_str()? {
        "entered" => {
            let seq = event["seq"].as_u64()?;
            Some(WebFocusSignal::Platform(PlatformFocusEvent::Entered { view, seq }))
        }
        "refused" => {
            let seq = event["seq"].as_u64()?;
            Some(WebFocusSignal::Platform(PlatformFocusEvent::Refused { view, seq }))
        }
        "clicked_in" => Some(WebFocusSignal::Platform(PlatformFocusEvent::ClickedIn { view })),
        "tabbed_out" => {
            let backward = event["backward"].as_bool().unwrap_or(false);
            Some(WebFocusSignal::Platform(PlatformFocusEvent::TabbedOut {
                view,
                dir: FocusDir::from_back(backward),
            }))
        }
        "blurred" => Some(WebFocusSignal::Blurred { view }),
        _ => None,
    }
}
