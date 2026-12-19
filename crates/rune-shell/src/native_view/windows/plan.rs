//! Pure-Rust physical-pixel layout, clipping, rounded-region clamping, visibility transitions,
//! and Win32 Z-order planning for hosted Windows (`HWND`) [`NativeView`](super::super::NativeView)
//! containers.
//!
//! Kept platform-independent so every calculation and state transition runs under deterministic
//! unit tests on all targets.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]

use super::super::focus::FocusDir;
use super::super::cutout::normalize_radii;
use super::super::{
    NativeViewDraw, NativeViewId, NativeViewPlacement, NativeViewRoundedClip, dedup_last_indices,
};

/// Safe coordinate clamp in physical pixels (`±1,000,000 px`), well above any virtual desktop
/// while preventing `f32 -> i32` saturation or subtraction overflow in Win32 `RECT` arithmetic.
const MAX_COORD_PX: f32 = 1_000_000.0;

/// Integer physical-pixel rectangle `(x, y, w, h)` in Win32 client coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PhysicalRect {
    #[doc(hidden)] pub x: i32,
    #[doc(hidden)] pub y: i32,
    #[doc(hidden)] pub w: i32,
    #[doc(hidden)] pub h: i32,
}

impl PhysicalRect {
    #[inline]
    #[doc(hidden)] pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// Whether either dimension collapsed to zero or negative pixels.
    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// Parameters for Win32 `CreateRoundRectRgn(0, 0, right, bottom, ellipse, ellipse)`.
///
/// GDI's `CreateRoundRectRgn` excludes its bottom and right border pixels, so `right` and `bottom`
/// carry `width + 1` and `height + 1` (saturating), and `ellipse` is the clamped corner diameter
/// (`2 * radius`) in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RoundRegionSpec {
    #[doc(hidden)] pub right: i32,
    #[doc(hidden)] pub bottom: i32,
    #[doc(hidden)] pub ellipse: i32,
}

#[inline]
fn sanitize_px(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-MAX_COORD_PX, MAX_COORD_PX) } else { 0.0 }
}

#[inline]
fn edge_rounded_rect(r: [f32; 4]) -> PhysicalRect {
    let left_f = sanitize_px(r[0]);
    let top_f = sanitize_px(r[1]);
    let w_f = sanitize_px(r[2]).max(0.0);
    let h_f = sanitize_px(r[3]).max(0.0);
    let left = left_f.round() as i32;
    let top = top_f.round() as i32;
    let right = sanitize_px(left_f + w_f).round() as i32;
    let bottom = sanitize_px(top_f + h_f).round() as i32;
    PhysicalRect::new(
        left,
        top,
        right.saturating_sub(left).max(0),
        bottom.saturating_sub(top).max(0),
    )
}

/// Splits a draw's physical-pixel full `rect` and optional visible `clip` into:
/// - `clip_rect`: outer clipping `HWND` frame in parent client physical pixels;
/// - `inner_rect`: inner container `HWND` frame relative to `clip_rect`, preserving the full
///   unclipped width/height so scrolled child `HWND`s are clipped rather than resized.
#[inline]
#[doc(hidden)] pub fn clip_and_inner_physical(
    rect: [f32; 4],
    clip: Option<[f32; 4]>,
) -> (PhysicalRect, PhysicalRect) {
    let full = edge_rounded_rect(rect);
    match clip {
        Some(c) => {
            let clip_px = edge_rounded_rect(c);
            let inner = PhysicalRect::new(
                full.x.saturating_sub(clip_px.x),
                full.y.saturating_sub(clip_px.y),
                full.w,
                full.h,
            );
            (clip_px, inner)
        }
        None => (full, PhysicalRect::new(0, 0, full.w, full.h)),
    }
}

/// Computes clamped `CreateRoundRectRgn` parameters for a container of size `(width, height)` and
/// corner radius `radius_px` in physical pixels, or `None` when the container should remain
/// rectangular (no region).
#[inline]
#[doc(hidden)] pub fn round_region_spec(
    width: i32,
    height: i32,
    radius_px: f32,
) -> Option<RoundRegionSpec> {
    if width <= 0 || height <= 0 || !radius_px.is_finite() || radius_px <= 0.0 {
        return None;
    }
    let short_side = width.min(height);
    let max_radius = 0.5 * (short_side as f32);
    let clamped_radius = radius_px.clamp(0.0, max_radius);
    let ellipse = (clamped_radius * 2.0).round().clamp(0.0, short_side as f32) as i32;
    if ellipse <= 0 {
        return None;
    }
    Some(RoundRegionSpec {
        right: width.saturating_add(1),
        bottom: height.saturating_add(1),
        ellipse,
    })
}

/// One occluding cutout rectangle in `clip_hwnd`-local physical pixels for
/// `CombineRgn(base, base, hole, RGN_DIFF)`.
///
/// Coordinates may extend outside `[0, 0, clip_w, clip_h]` because `CombineRgn` clips `hole`
/// against `base` automatically, preserving rounded corners when an overlay straddles the edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WinCutout {
    #[doc(hidden)] pub left: i32,
    #[doc(hidden)] pub top: i32,
    #[doc(hidden)] pub right: i32,
    #[doc(hidden)] pub bottom: i32,
    /// Clamped corner ellipse diameter (`2 * min_radius`) in physical pixels when every corner has
    /// a positive radius, or `0` for rectangular `CreateRectRgn`.
    #[doc(hidden)] pub ellipse: i32,
}

/// Nearest enclosing rounded ancestor clip translated into `clip_hwnd`-local physical pixels.
///
/// `left`/`top`/`right`/`bottom` use exclusive bottom-right edges (matching `CreateRectRgn`);
/// GDI `CreateRoundRectRgn` adds `+1` to `right`/`bottom` when constructing corner regions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WinRoundedClip {
    #[doc(hidden)] pub left: i32,
    #[doc(hidden)] pub top: i32,
    #[doc(hidden)] pub right: i32,
    #[doc(hidden)] pub bottom: i32,
    /// Per-corner ellipse diameters `[tl, tr, br, bl]` in physical pixels (`2 * radius`),
    /// normalized so adjacent radii never exceed their shared edge.
    #[doc(hidden)] pub ellipses: [i32; 4],
}

/// Converts a physical-pixel [`NativeViewRoundedClip`] into `clip_hwnd`-local coordinates,
/// returning `None` when absent, degenerate, non-finite, or when no positive corner ellipse
/// overlaps `[0, 0, clip_rect.w, clip_rect.h]`.
#[doc(hidden)] pub fn win_rounded_clip_from_draw(
    clip_rect: PhysicalRect,
    rounded_clip: Option<NativeViewRoundedClip>,
) -> Option<WinRoundedClip> {
    if clip_rect.is_empty() {
        return None;
    }
    let rc = rounded_clip?;
    if !rc.rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let r = edge_rounded_rect(rc.rect);
    if r.is_empty() {
        return None;
    }
    let left = r.x.saturating_sub(clip_rect.x);
    let top = r.y.saturating_sub(clip_rect.y);
    let right = left.saturating_add(r.w);
    let bottom = top.saturating_add(r.h);
    if right <= 0 || bottom <= 0 || left >= clip_rect.w || top >= clip_rect.h {
        return None;
    }
    let raw_r = rc.radii.map(|v| if v.is_finite() && v > 0.0 { f64::from(v) } else { 0.0 });
    let norm = normalize_radii(raw_r, f64::from(r.w), f64::from(r.h));
    let short_side = f64::from(r.w.min(r.h));
    let ellipses = norm.map(|v| (v * 2.0).round().clamp(0.0, short_side) as i32);
    if ellipses == [0; 4] {
        return None;
    }
    let cw = clip_rect.w;
    let ch = clip_rect.h;
    let touches = [
        (ellipses[0], left, top, true, true),
        (ellipses[1], right, top, false, true),
        (ellipses[2], right, bottom, false, false),
        (ellipses[3], left, bottom, true, false),
    ]
    .into_iter()
    .any(|(e, cx, cy, is_left, is_top)| {
        if e <= 0 {
            return false;
        }
        let rad = (e as u32).div_ceil(2) as i32;
        let (x0, x1) = if is_left { (cx, cx.saturating_add(rad)) } else { (cx.saturating_sub(rad), cx) };
        let (y0, y1) = if is_top { (cy, cy.saturating_add(rad)) } else { (cy.saturating_sub(rad), cy) };
        x0 < cw && x1 > 0 && y0 < ch && y1 > 0
    });
    touches.then_some(WinRoundedClip { left, top, right, bottom, ellipses })
}

/// Target `SetWindowRgn` specification for `clip_hwnd` in physical pixels, or `None` when neither
/// occluded nor rounded by an enclosing ancestor (restoring the full rectangular window region).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WinClipRegion {
    #[doc(hidden)] pub width: i32,
    #[doc(hidden)] pub height: i32,
    #[doc(hidden)] pub rounded: Option<WinRoundedClip>,
    #[doc(hidden)] pub cutouts: Vec<WinCutout>,
}

/// Converts physical-pixel [`crate::Occluder`]s into `clip_hwnd`-local [`WinCutout`]s that
/// intersect `[0, 0, clip_rect.w, clip_rect.h]`.
#[doc(hidden)] pub fn win_cutouts_from_draw(
    clip_rect: PhysicalRect,
    occluders: &[crate::Occluder],
) -> Vec<WinCutout> {
    if clip_rect.is_empty() || occluders.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(occluders.len());
    for occ in occluders {
        if !occ.rect.iter().all(|v| v.is_finite()) || occ.rect[2] <= 0.0 || occ.rect[3] <= 0.0 {
            continue;
        }
        let r = edge_rounded_rect(occ.rect);
        if r.is_empty() {
            continue;
        }
        let left = r.x.saturating_sub(clip_rect.x);
        let top = r.y.saturating_sub(clip_rect.y);
        let right = left.saturating_add(r.w);
        let bottom = top.saturating_add(r.h);
        if right <= 0 || bottom <= 0 || left >= clip_rect.w || top >= clip_rect.h {
            continue;
        }
        let min_r = occ
            .radii
            .iter()
            .copied()
            .map(|v| if v.is_finite() { v.abs() } else { 0.0 })
            .fold(f32::INFINITY, f32::min);
        let short_side = r.w.min(r.h);
        let ellipse = if min_r.is_finite() && min_r > 0.0 && short_side > 0 {
            (min_r * 2.0).round().clamp(0.0, short_side as f32) as i32
        } else {
            0
        };
        out.push(WinCutout { left, top, right, bottom, ellipse });
    }
    out
}

/// Last-applied Win32 physical-pixel properties for one visible hosted native view slot.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WinAppliedState {
    #[doc(hidden)] pub view_id: NativeViewId,
    #[doc(hidden)] pub clip_rect: PhysicalRect,
    #[doc(hidden)] pub inner_rect: PhysicalRect,
    #[doc(hidden)] pub region: Option<RoundRegionSpec>,
    #[doc(hidden)] pub clip_region: Option<WinClipRegion>,
    #[doc(hidden)] pub hit_enabled: bool,
}

impl WinAppliedState {
    /// Converts a physical-pixel [`NativeViewDraw`] into its Win32 `HWND` target state, returning
    /// `None` for [`NativeViewPlacement::Under`] draws (which host via DirectComposition) or if
    /// rounding collapses either the clip or inner rectangle to zero area.
    #[inline]
    #[doc(hidden)] pub fn from_draw(draw: &NativeViewDraw) -> Option<Self> {
        if draw.placement != NativeViewPlacement::Above {
            return None;
        }
        let (clip_rect, inner_rect) = clip_and_inner_physical(draw.rect, draw.clip);
        if clip_rect.is_empty() || inner_rect.is_empty() {
            return None;
        }
        let region = round_region_spec(inner_rect.w, inner_rect.h, draw.radius);
        let rounded = win_rounded_clip_from_draw(clip_rect, draw.rounded_clip);
        let cutouts = win_cutouts_from_draw(clip_rect, &draw.occluders);
        let clip_region = (!cutouts.is_empty() || rounded.is_some()).then_some(WinClipRegion {
            width: clip_rect.w,
            height: clip_rect.h,
            rounded,
            cutouts,
        });
        Some(Self {
            view_id: draw.view_id,
            clip_rect,
            inner_rect,
            region,
            clip_region,
            hit_enabled: !draw.inert,
        })
    }
}

/// Property-level change flags between a slot's previous and next [`WinAppliedState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SlotDiff {
    #[doc(hidden)] pub newly_shown: bool,
    #[doc(hidden)] pub clip_changed: bool,
    #[doc(hidden)] pub inner_changed: bool,
    #[doc(hidden)] pub region_changed: bool,
    #[doc(hidden)] pub clip_region_changed: bool,
    #[doc(hidden)] pub hit_changed: bool,
    #[doc(hidden)] pub went_inert: bool,
}

impl SlotDiff {
    /// Computes which Win32 properties changed between `prev` (`None` when hidden/unattached) and
    /// `next`.
    #[inline]
    #[doc(hidden)] pub fn compute(prev: Option<&WinAppliedState>, next: &WinAppliedState) -> Self {
        match prev {
            None => Self {
                newly_shown: true,
                clip_changed: true,
                inner_changed: true,
                region_changed: true,
                clip_region_changed: true,
                hit_changed: true,
                went_inert: false,
            },
            Some(p) => Self {
                newly_shown: false,
                clip_changed: p.clip_rect != next.clip_rect,
                inner_changed: p.inner_rect != next.inner_rect,
                region_changed: p.region != next.region,
                clip_region_changed: p.clip_region != next.clip_region,
                hit_changed: p.hit_enabled != next.hit_enabled,
                went_inert: p.hit_enabled && !next.hit_enabled,
            },
        }
    }
}

/// Whether `shown` (currently visible Win32 slots in painter's order) exactly matches `draws`
/// after deduplication and zero-area culling.
#[doc(hidden)] pub fn shown_matches_win_draws(
    shown: &[WinAppliedState],
    draws: &[NativeViewDraw],
) -> bool {
    let winners = dedup_last_indices(draws);
    let mut iter = winners.into_iter().filter_map(|idx| WinAppliedState::from_draw(&draws[idx]));
    for expected in shown {
        match iter.next() {
            Some(actual) if actual == *expected => {}
            _ => return false,
        }
    }
    iter.next().is_none()
}

/// Logical visibility/property transition computed by [`plan_visibility_step`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SlotTransition {
    Show(WinAppliedState),
    Update { prev: WinAppliedState, next: WinAppliedState, diff: SlotDiff },
    Hide(NativeViewId),
}

/// Computes the next visible slot list and ordered transitions (`Show` / `Update` / `Hide`) for a
/// frame's deduplicated draws. Used directly by unit tests to verify unmount, modal cover,
/// non-modal overlay occlusion, and `El::inert` transitions deterministically across all platforms.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn plan_visibility_step(
    prev_visible: &[WinAppliedState],
    draws: &[NativeViewDraw],
) -> (Vec<WinAppliedState>, Vec<SlotTransition>) {
    let winners = dedup_last_indices(draws);
    let mut next_visible = Vec::with_capacity(winners.len());
    let mut transitions = Vec::with_capacity(winners.len() + prev_visible.len());

    for idx in winners {
        let Some(next) = WinAppliedState::from_draw(&draws[idx]) else {
            continue;
        };
        if let Some(prev) = prev_visible.iter().find(|p| p.view_id == next.view_id) {
            let diff = SlotDiff::compute(Some(prev), &next);
            if diff.clip_changed
                || diff.inner_changed
                || diff.region_changed
                || diff.clip_region_changed
                || diff.hit_changed
            {
                transitions.push(SlotTransition::Update {
                    prev: prev.clone(),
                    next: next.clone(),
                    diff,
                });
            }
        } else {
            transitions.push(SlotTransition::Show(next.clone()));
        }
        next_visible.push(next);
    }

    for prev in prev_visible {
        if !next_visible.iter().any(|n| n.view_id == prev.view_id) {
            transitions.push(SlotTransition::Hide(prev.view_id));
        }
    }

    (next_visible, transitions)
}

/// Whether `win32_top_to_bottom` (the parent's child `HWND` list from `GW_CHILD` via `GW_HWNDNEXT`,
/// frontmost first) already places `painter_bottom_to_top` in reverse order (frontmost draw first).
///
/// Unrelated sibling `HWND`s in `win32_top_to_bottom` are ignored.
#[doc(hidden)] pub fn z_order_matches(
    win32_top_to_bottom: &[usize],
    painter_bottom_to_top: &[usize],
) -> bool {
    let mut wanted = painter_bottom_to_top.iter().rev().peekable();
    for &hwnd in win32_top_to_bottom {
        let Some(&&target) = wanted.peek() else {
            return true;
        };
        if hwnd == target {
            wanted.next();
        }
    }
    wanted.peek().is_none()
}

/// Returns `(hwnd, insert_after)` pairs in Win32 top-to-bottom order so `DeferWindowPos` /
/// `SetWindowPos` stacks `painter_bottom_to_top` with the last painted view on top (`None` =
/// `HWND_TOP`) and each earlier painted view directly behind the one after it.
#[doc(hidden)] pub fn z_order_steps(painter_bottom_to_top: &[usize]) -> Vec<(usize, Option<usize>)> {
    let mut steps = Vec::with_capacity(painter_bottom_to_top.len());
    let mut above: Option<usize> = None;
    for &hwnd in painter_bottom_to_top.iter().rev() {
        steps.push((hwnd, above));
        above = Some(hwnd);
    }
    steps
}

/// Computes the updated `GWL_EXSTYLE` value when toggling `WS_EX_TRANSPARENT` for `El::inert`,
/// returning `None` if the bit already matches `hit_enabled`.
#[inline]
#[doc(hidden)] pub const fn inert_ex_style(
    current_ex_style: u32,
    hit_enabled: bool,
    ws_ex_transparent: u32,
) -> Option<u32> {
    let next = if hit_enabled {
        current_ex_style & !ws_ex_transparent
    } else {
        current_ex_style | ws_ex_transparent
    };
    if next == current_ex_style { None } else { Some(next) }
}

/// Classifies a `WM_KEYDOWN` virtual key + modifier state inside a hosted container into a
/// `TabbedOut` direction (plain `Tab` or `Shift+Tab`, ignoring `Ctrl`/`Alt` combinations).
#[inline]
#[doc(hidden)] pub const fn classify_tab_key(
    vk: u16,
    shift: bool,
    ctrl: bool,
    alt: bool,
    vk_tab: u16,
) -> Option<FocusDir> {
    if vk != vk_tab || ctrl || alt {
        return None;
    }
    Some(FocusDir::from_back(shift))
}

/// Nearest enclosing rounded ancestor clip translated into `clip_visual`-local physical pixels
/// for [`DcompUnderState`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DcompRoundedClip {
    #[doc(hidden)] pub left: f32,
    #[doc(hidden)] pub top: f32,
    #[doc(hidden)] pub right: f32,
    #[doc(hidden)] pub bottom: f32,
    /// Normalized per-corner radii `[tl, tr, br, bl]` in physical pixels.
    #[doc(hidden)] pub radii: [f32; 4],
}

fn dcomp_rounded_clip_from_draw(
    cx: f32,
    cy: f32,
    cw: f32,
    ch: f32,
    rounded_clip: Option<NativeViewRoundedClip>,
) -> Option<DcompRoundedClip> {
    let rc = rounded_clip?;
    if !rc.rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let rx = sanitize_px(rc.rect[0]);
    let ry = sanitize_px(rc.rect[1]);
    let rw = sanitize_px(rc.rect[2]).max(0.0);
    let rh = sanitize_px(rc.rect[3]).max(0.0);
    if rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let left = rx - cx;
    let top = ry - cy;
    let right = left + rw;
    let bottom = top + rh;
    if right <= 0.0 || bottom <= 0.0 || left >= cw || top >= ch {
        return None;
    }
    let raw_r = rc.radii.map(|v| if v.is_finite() && v > 0.0 { f64::from(v) } else { 0.0 });
    let radii = normalize_radii(raw_r, f64::from(rw), f64::from(rh)).map(|v| v as f32);
    if radii == [0.0; 4] {
        return None;
    }
    let [tl, tr, br, bl] = radii;
    let touches_corner = (tl > 0.0 && left < cw && top < ch && left + tl > 0.0 && top + tl > 0.0)
        || (tr > 0.0 && right > 0.0 && top < ch && right - tr < cw && top + tr > 0.0)
        || (br > 0.0 && right > 0.0 && bottom > 0.0 && right - br < cw && bottom - br < ch)
        || (bl > 0.0 && left < cw && bottom > 0.0 && left + bl > 0.0 && bottom - bl < ch);
    touches_corner.then_some(DcompRoundedClip { left, top, right, bottom, radii })
}

/// Target DirectComposition visual geometry and styling for one visible
/// [`NativeViewPlacement::Under`] slot, in window physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DcompUnderState {
    #[doc(hidden)] pub view_id: NativeViewId,
    /// Outer clipping visual origin `[x, y]` in window physical pixels.
    #[doc(hidden)] pub clip_origin: [f32; 2],
    /// Outer clipping rectangle size `[w, h]` in physical pixels.
    #[doc(hidden)] pub clip_size: [f32; 2],
    /// Optional enclosing rounded ancestor clip intersecting the outer clipping visual's corners.
    #[doc(hidden)] pub rounded_clip: Option<DcompRoundedClip>,
    /// Inner container visual offset `[rect.x - clip.x, rect.y - clip.y]` relative to the outer
    /// clipping visual so scroll/ancestor clips never resize or shift hosted content.
    #[doc(hidden)] pub inner_offset: [f32; 2],
    /// Full unclipped inner container size `[rect.w, rect.h]` in physical pixels.
    #[doc(hidden)] pub inner_size: [f32; 2],
    /// Clamped corner radius in physical pixels (`0.0` for square corners).
    #[doc(hidden)] pub radius: f32,
    /// Effective opacity in `0.0..=1.0`.
    #[doc(hidden)] pub opacity: f32,
}

impl DcompUnderState {
    /// Converts one physical-pixel [`NativeViewDraw`] into its DirectComposition under-visual
    /// target state, returning `None` for `Above` draws, non-finite coordinates, zero-area
    /// boxes, or dimmed-out opacity (`<= 0.001`).
    #[inline]
    #[doc(hidden)] pub fn from_draw(draw: &NativeViewDraw) -> Option<Self> {
        if draw.placement != NativeViewPlacement::Under {
            return None;
        }
        if !draw.rect.iter().all(|v| v.is_finite()) || !draw.opacity.is_finite() {
            return None;
        }
        let opacity = draw.opacity.clamp(0.0, 1.0);
        if opacity <= 0.001 {
            return None;
        }
        let rx = sanitize_px(draw.rect[0]);
        let ry = sanitize_px(draw.rect[1]);
        let rw = sanitize_px(draw.rect[2]).max(0.0);
        let rh = sanitize_px(draw.rect[3]).max(0.0);
        if rw <= 0.0 || rh <= 0.0 {
            return None;
        }
        let (cx, cy, cw, ch) = match draw.clip {
            Some(c) => {
                if !c.iter().all(|v| v.is_finite()) {
                    return None;
                }
                (
                    sanitize_px(c[0]),
                    sanitize_px(c[1]),
                    sanitize_px(c[2]).max(0.0),
                    sanitize_px(c[3]).max(0.0),
                )
            }
            None => (rx, ry, rw, rh),
        };
        if cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let max_radius = 0.5 * rw.min(rh);
        let radius = if draw.radius.is_finite() && draw.radius > 0.0 {
            draw.radius.min(max_radius)
        } else {
            0.0
        };
        let rounded_clip = dcomp_rounded_clip_from_draw(cx, cy, cw, ch, draw.rounded_clip);
        Some(Self {
            view_id: draw.view_id,
            clip_origin: [cx, cy],
            clip_size: [cw, ch],
            rounded_clip,
            inner_offset: [rx - cx, ry - cy],
            inner_size: [rw, rh],
            radius,
            opacity,
        })
    }
}

/// Whether `opacity` requires an `IDCompositionEffectGroup` on the outer clipping visual.
#[inline]
#[doc(hidden)] pub fn dcomp_needs_opacity_effect(opacity: f32) -> bool {
    opacity < 0.999
}

/// Builds the deduplicated back-to-front DirectComposition under-visual plan from a frame's
/// native view draws (last draw wins per [`NativeViewId`], preserving painter's Z-order).
#[doc(hidden)] pub fn dcomp_under_plan_from_draws(draws: &[NativeViewDraw]) -> Vec<DcompUnderState> {
    dedup_last_indices(draws)
        .into_iter()
        .filter_map(|idx| DcompUnderState::from_draw(&draws[idx]))
        .collect()
}

/// Decides whether resizing a direct child `HWND` should pass `SWP_ASYNCWINDOWPOS`.
///
/// Returns `None` when `GetWindowThreadProcessId` could not resolve a live owning thread and
/// process (`child_tid == 0 || child_pid == 0`), `Some(false)` for same-process children (keeping
/// in-process child resizes synchronous and tear-free), and `Some(true)` for child `HWND`s owned
/// by another process so `SetWindowPos` posts the resize asynchronously when the foreign thread
/// runs on an unattached input queue (avoiding synchronous cross-process `SendMessage` stalls,
/// though Win32 input-queue attachment can still synchronize the two threads).
#[inline]
#[doc(hidden)] pub const fn child_resize_uses_async_pos(
    current_pid: u32,
    child_tid: u32,
    child_pid: u32,
) -> Option<bool> {
    if child_tid == 0 || child_pid == 0 {
        return None;
    }
    Some(child_pid != current_pid)
}
