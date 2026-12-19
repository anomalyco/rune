//! Pure-Rust Linux native view state machine, X11/Wayland geometry, SHAPE cutout/rounded-corner
//! band planning, hiding-over-misclipping policy, and Z-order helpers.
//!
//! Kept free of `x11rb` and `wayland-client` so every policy decision and lifecycle transition
//! runs under deterministic unit tests on all targets.

#![cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]

use crate::Occluder;

use super::super::{NativeViewDraw, NativeViewId, dedup_last_indices};

/// Safe coordinate clamp in pixels (`±1,000,000 px`), preventing `f32 -> i32` saturation or
/// subtraction overflow while far exceeding any virtual desktop.
const MAX_COORD_PX: f32 = 1_000_000.0;

/// Conservative cap on rectangle splits during overlapping X11 SHAPE boolean subtraction so
/// pathological overlay stacks stay bounded; exceeding the cap falls back to hiding rather than
/// misclipping.
#[doc(hidden)] pub const MAX_SHAPE_RECTS: usize = 1024;

/// Edge tolerance in physical pixels when checking whether a clip rect cuts into a draw rect on
/// Wayland (avoids hiding on sub-half-pixel float rounding noise).
const PARTIAL_CLIP_EPS: f32 = 0.5;

/// Active Linux display backend backing an attached [`NativeView`](super::super::NativeView) slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum LinuxBackendKind {
    X11,
    Wayland,
}

/// Lifecycle phase of a lazily backed Linux [`NativeView`](super::super::NativeView) slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum LinuxSlotPhase {
    /// Created off-window or detached after a window closed: `is_backed() == false`,
    /// `in_window() == false`, handles return `Err(HandleError::Unavailable)`.
    #[default]
    Unbacked,
    /// Backed and attached to a live host window (`host_id`). `mapped` tracks whether the host
    /// container is currently visible (`true`) or hidden due to unmount, modal, clip, or
    /// occlusion (`false`, while keeping `is_backed()` and `in_window()` `true`).
    Attached {
        kind: LinuxBackendKind,
        host_id: u64,
        mapped: bool,
    },
}

/// Transition reported by [`LinuxSlotMachine::attach`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum AttachAction {
    /// Slot transitioned from `Unbacked` to freshly backed on `(kind, host_id)`.
    Created,
    /// Slot was already attached to the exact same `(kind, host_id)`.
    ReusedSameHost,
    /// X11 slot moved between two windows on the same backend (`reparent_window`).
    Reparented { from_host: u64 },
    /// Slot tore down its old backing (different backend or Wayland parent change) and recreated
    /// on the new host.
    Recreated { from_kind: LinuxBackendKind, from_host: u64 },
}

/// Pure-Rust state machine modeling Linux lazy backing, attach/hide/detach/reattach lifecycle,
/// explicit `occupied` bit unioned with platform child detection, and Wayland Tab-entry opt-out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct LinuxSlotMachine {
    phase: LinuxSlotPhase,
    occupied: bool,
    platform_children: usize,
}

#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
impl LinuxSlotMachine {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { phase: LinuxSlotPhase::Unbacked, occupied: false, platform_children: 0 }
    }

    #[doc(hidden)] pub const fn phase(&self) -> LinuxSlotPhase { self.phase }
    #[doc(hidden)] pub const fn is_backed(&self) -> bool { matches!(self.phase, LinuxSlotPhase::Attached { .. }) }
    #[doc(hidden)] pub const fn in_window(&self) -> bool { matches!(self.phase, LinuxSlotPhase::Attached { .. }) }
    #[doc(hidden)] pub const fn is_mapped(&self) -> bool { matches!(self.phase, LinuxSlotPhase::Attached { mapped: true, .. }) }

    #[doc(hidden)] pub const fn backend_kind(&self) -> Option<LinuxBackendKind> {
        match self.phase {
            LinuxSlotPhase::Unbacked => None,
            LinuxSlotPhase::Attached { kind, .. } => Some(kind),
        }
    }

    #[doc(hidden)] pub const fn host_id(&self) -> Option<u64> {
        match self.phase {
            LinuxSlotPhase::Unbacked => None,
            LinuxSlotPhase::Attached { host_id, .. } => Some(host_id),
        }
    }

    /// Wayland hosts opt out of programmatic Tab-entry order in v1 because core `wl_subsurface`
    /// cannot transfer `wl_keyboard` focus into a subsurface. Unbacked slots (including headless
    /// tests) and X11-backed slots remain eligible.
    #[doc(hidden)] pub const fn supports_tab_focus(&self) -> bool {
        !matches!(self.phase, LinuxSlotPhase::Attached { kind: LinuxBackendKind::Wayland, .. })
    }

    #[doc(hidden)] pub fn set_occupied(&mut self, occupied: bool) { self.occupied = occupied; }
    #[doc(hidden)] pub const fn is_occupied(&self) -> bool { self.occupied }
    #[doc(hidden)] pub fn set_platform_children(&mut self, count: usize) { self.platform_children = if self.is_backed() { count } else { 0 }; }
    #[doc(hidden)] pub const fn has_subviews(&self) -> bool { self.occupied || self.platform_children > 0 }
    #[doc(hidden)] pub const fn takes_tab_focus(&self) -> bool { self.supports_tab_focus() && self.has_subviews() }

    /// Attaches the slot to `(kind, host_id)`. Newly created or recreated slots start unmapped;
    /// same-host reuse preserves `mapped`; X11 cross-window reparenting unmaps before moving.
    #[doc(hidden)] pub fn attach(&mut self, kind: LinuxBackendKind, host_id: u64) -> AttachAction {
        match self.phase {
            LinuxSlotPhase::Unbacked => {
                self.phase = LinuxSlotPhase::Attached { kind, host_id, mapped: false };
                self.platform_children = 0;
                AttachAction::Created
            }
            LinuxSlotPhase::Attached { kind: prev_kind, host_id: prev_host, .. }
                if prev_kind == kind && prev_host == host_id =>
            {
                AttachAction::ReusedSameHost
            }
            LinuxSlotPhase::Attached { kind: LinuxBackendKind::X11, host_id: prev_host, .. }
                if kind == LinuxBackendKind::X11 =>
            {
                self.phase = LinuxSlotPhase::Attached { kind, host_id, mapped: false };
                AttachAction::Reparented { from_host: prev_host }
            }
            LinuxSlotPhase::Attached { kind: prev_kind, host_id: prev_host, .. } => {
                self.phase = LinuxSlotPhase::Attached { kind, host_id, mapped: false };
                self.platform_children = 0;
                AttachAction::Recreated { from_kind: prev_kind, from_host: prev_host }
            }
        }
    }

    /// Sets mapped visibility while attached. Hiding keeps `is_backed() == true` and
    /// `in_window() == true`. Returns `true` if `mapped` changed.
    #[doc(hidden)] pub fn set_mapped(&mut self, next_mapped: bool) -> bool {
        if let LinuxSlotPhase::Attached { mapped, .. } = &mut self.phase
            && *mapped != next_mapped
        {
            *mapped = next_mapped;
            return true;
        }
        false
    }

    /// Detaches only when attached to `host_id` (window close teardown). Returns `true` if
    /// detached; preserves the app's explicit `occupied` bit while clearing `platform_children`.
    #[doc(hidden)] pub fn detach_from(&mut self, host_id: u64) -> bool {
        if matches!(self.phase, LinuxSlotPhase::Attached { host_id: cur, .. } if cur == host_id) {
            self.phase = LinuxSlotPhase::Unbacked;
            self.platform_children = 0;
            return true;
        }
        false
    }

    /// Unconditionally detaches back to `Unbacked`.
    #[doc(hidden)] pub fn detach_any(&mut self) -> bool {
        if self.is_backed() {
            self.phase = LinuxSlotPhase::Unbacked;
            self.platform_children = 0;
            return true;
        }
        false
    }
}

/// Integer physical-pixel rectangle `(x, y, w, h)` in X11 host-window coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub struct X11Rect {
    #[doc(hidden)] pub x: i32,
    #[doc(hidden)] pub y: i32,
    #[doc(hidden)] pub w: i32,
    #[doc(hidden)] pub h: i32,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
impl X11Rect {
    #[inline]
    #[doc(hidden)] pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Clamps `(x, y, w, h)` into valid X11 `CreateWindow` coordinates (`x, y: i16`,
    /// `w, h: 1..=u16::MAX` because X11 rejects zero dimensions with `BadValue`).
    #[inline]
    #[doc(hidden)] pub fn to_create_geometry(self) -> (i16, i16, u16, u16) {
        let x = self.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let y = self.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let w = self.w.clamp(1, i32::from(u16::MAX)) as u16;
        let h = self.h.clamp(1, i32::from(u16::MAX)) as u16;
        (x, y, w, h)
    }

    /// Clamps `(x, y, w, h)` into valid X11 `ConfigureWindow` values (`w, h >= 1`).
    #[inline]
    #[doc(hidden)] pub fn to_configure_geometry(self) -> (i32, i32, u32, u32) {
        let x = self.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        let y = self.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        let w = self.w.clamp(1, i32::from(u16::MAX)) as u32;
        let h = self.h.clamp(1, i32::from(u16::MAX)) as u32;
        (x, y, w, h)
    }
}

/// Pure-Rust mirror of `x11rb::protocol::xproto::Rectangle` for SHAPE region planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub struct X11ShapeRect {
    #[doc(hidden)] pub x: i16,
    #[doc(hidden)] pub y: i16,
    #[doc(hidden)] pub w: u16,
    #[doc(hidden)] pub h: u16,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
impl X11ShapeRect {
    #[inline]
    #[doc(hidden)] pub const fn new(x: i16, y: i16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }
}

/// X11 SHAPE extension capabilities reported by `shape_query_version`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub struct X11Capabilities {
    /// X SHAPE >= 1.0: `SK::BOUNDING` (clips both visuals and pointer input).
    #[doc(hidden)] pub shape_bounding: bool,
    /// X SHAPE >= 1.1: `SK::INPUT` (suppresses pointer input without hiding visuals).
    #[doc(hidden)] pub shape_input: bool,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
impl X11Capabilities {
    #[doc(hidden)] pub const NONE: Self = Self { shape_bounding: false, shape_input: false };

    #[inline]
    #[doc(hidden)] pub const fn from_shape_version(major: u16, minor: u16) -> Self {
        Self {
            shape_bounding: major >= 1,
            shape_input: major > 1 || (major == 1 && minor >= 1),
        }
    }
}

/// Why an X11-backed slot must stay hidden (unmapped) for a frame rather than misclipping or
/// leaking input above Rune content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub enum X11HideReason {
    /// Either the clip rect or full rect collapsed to zero area after rounding.
    EmptyRect,
    /// Non-modal occluders completely cover the clip rect (or exceeded the split budget).
    FullyOccluded,
    /// Non-modal occluders intersect the slot, but the X server lacks SHAPE bounding support.
    OccludedWithoutShape,
    /// `El::inert` is active, but the X server lacks SHAPE 1.1 input suppression.
    InertWithoutInputShape,
}

/// Last-applied X11 physical-pixel properties for one visible hosted slot.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub struct X11AppliedState {
    #[doc(hidden)] pub view_id: NativeViewId,
    #[doc(hidden)] pub clip_rect: X11Rect,
    #[doc(hidden)] pub inner_rect: X11Rect,
    /// Rounded-corner `SK::BOUNDING` scanline bands on `container_win`, or `None` for rectangular.
    #[doc(hidden)] pub container_shape: Option<Vec<X11ShapeRect>>,
    /// Occluder-subtracted `SK::BOUNDING` (and `SK::INPUT` when non-inert) rects on `clip_win`,
    /// or `None` when unoccluded.
    #[doc(hidden)] pub clip_shape: Option<Vec<X11ShapeRect>>,
    #[doc(hidden)] pub hit_enabled: bool,
}

/// Per-slot X11 presentation decision for one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub enum X11SlotPlan {
    Visible(X11AppliedState),
    Hidden(#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))] X11HideReason),
}

/// Property-level change flags between a slot's previous and next [`X11AppliedState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub struct X11SlotDiff {
    #[doc(hidden)] pub newly_shown: bool,
    #[doc(hidden)] pub clip_changed: bool,
    #[doc(hidden)] pub inner_changed: bool,
    #[doc(hidden)] pub container_shape_changed: bool,
    #[doc(hidden)] pub clip_shape_changed: bool,
    #[doc(hidden)] pub hit_changed: bool,
    #[doc(hidden)] pub went_inert: bool,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
impl X11SlotDiff {
    #[doc(hidden)] pub fn compute(prev: Option<&X11AppliedState>, next: &X11AppliedState) -> Self {
        match prev {
            None => Self {
                newly_shown: true,
                clip_changed: true,
                inner_changed: true,
                container_shape_changed: true,
                clip_shape_changed: true,
                hit_changed: true,
                went_inert: false,
            },
            Some(p) => Self {
                newly_shown: false,
                clip_changed: p.clip_rect != next.clip_rect,
                inner_changed: p.inner_rect != next.inner_rect,
                container_shape_changed: p.container_shape != next.container_shape,
                clip_shape_changed: p.clip_shape != next.clip_shape,
                hit_changed: p.hit_enabled != next.hit_enabled,
                went_inert: p.hit_enabled && !next.hit_enabled,
            },
        }
    }
}

#[inline]
fn sanitize_px(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-MAX_COORD_PX, MAX_COORD_PX) } else { 0.0 }
}

#[inline]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
pub(super) fn edge_rounded_rect(r: [f32; 4]) -> X11Rect {
    let left_f = sanitize_px(r[0]);
    let top_f = sanitize_px(r[1]);
    let w_f = sanitize_px(r[2]).max(0.0);
    let h_f = sanitize_px(r[3]).max(0.0);
    let left = left_f.round() as i32;
    let top = top_f.round() as i32;
    let right = sanitize_px(left_f + w_f).round() as i32;
    let bottom = sanitize_px(top_f + h_f).round() as i32;
    X11Rect::new(
        left,
        top,
        right.saturating_sub(left).max(0),
        bottom.saturating_sub(top).max(0),
    )
}

/// Splits a draw's physical-pixel full `rect` and optional visible `clip` into:
/// - `clip_rect`: outer `clip_win` frame in host-window physical pixels;
/// - `inner_rect`: inner `container_win` frame relative to `clip_rect`, keeping the full
///   unclipped size so scrolling clips instead of resizing the hosted child window.
#[inline]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn clip_and_inner_physical(
    rect: [f32; 4],
    clip: Option<[f32; 4]>,
) -> (X11Rect, X11Rect) {
    let full = edge_rounded_rect(rect);
    match clip {
        Some(c) => {
            let clip_px = edge_rounded_rect(c);
            let inner = X11Rect::new(
                full.x.saturating_sub(clip_px.x),
                full.y.saturating_sub(clip_px.y),
                full.w,
                full.h,
            );
            (clip_px, inner)
        }
        None => (full, X11Rect::new(0, 0, full.w, full.h)),
    }
}

/// Computes compact YX-banded SHAPE rectangles approximating a rounded rectangle
/// `(0, 0, width, height)` with corner radius `radius_px`, or `None` when rectangular.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn rounded_rect_bands(
    width: i32,
    height: i32,
    radius_px: f32,
) -> Option<Vec<X11ShapeRect>> {
    if width <= 0 || height <= 0 || !radius_px.is_finite() || radius_px <= 0.5 {
        return None;
    }
    let w = width.min(i32::from(u16::MAX));
    let h = height.min(i32::from(u16::MAX));
    let max_r = 0.5 * (w.min(h) as f32);
    let r = radius_px.clamp(0.0, max_r);
    let r_rows = (r.ceil() as i32).min(h / 2);
    if r_rows <= 0 {
        return None;
    }
    let r_f64 = f64::from(r);
    let r_sq = r_f64 * r_f64;

    let mut out: Vec<X11ShapeRect> = Vec::with_capacity((r_rows as usize) * 2 + 1);
    let push_band = |out: &mut Vec<X11ShapeRect>, x: i32, y: i32, bw: i32, bh: i32| {
        if bw <= 0 || bh <= 0 {
            return;
        }
        let x16 = x.clamp(0, i32::from(i16::MAX)) as i16;
        let y16 = y.clamp(0, i32::from(i16::MAX)) as i16;
        let w16 = bw.clamp(1, i32::from(u16::MAX)) as u16;
        let h16 = bh.clamp(1, i32::from(u16::MAX)) as u16;
        if let Some(last) = out.last_mut()
            && last.x == x16
            && last.w == w16
            && i32::from(last.y) + i32::from(last.h) == i32::from(y16)
            && let Some(merged_h) = last.h.checked_add(h16)
        {
            last.h = merged_h;
            return;
        }
        out.push(X11ShapeRect::new(x16, y16, w16, h16));
    };

    let inset_for_row = |row: i32| -> i32 {
        let dy = r_f64 - (f64::from(row) + 0.5);
        if dy <= 0.0 {
            return 0;
        }
        let dx = r_f64 - (r_sq - dy * dy).max(0.0).sqrt();
        (dx.floor() as i32).clamp(0, w / 2)
    };

    for row in 0..r_rows {
        let inset = inset_for_row(row);
        push_band(&mut out, inset, row, w - 2 * inset, 1);
    }
    let mid_h = h - 2 * r_rows;
    if mid_h > 0 {
        push_band(&mut out, 0, r_rows, w, mid_h);
    }
    for row in 0..r_rows {
        let dist_from_bottom = r_rows - 1 - row;
        let inset = inset_for_row(dist_from_bottom);
        let y = h - r_rows + row;
        push_band(&mut out, inset, y, w - 2 * inset, 1);
    }

    // If rounding did not trim any corner pixels (for example sub-pixel radius), keep rectangular.
    if out.len() == 1
        && out[0] == X11ShapeRect::new(0, 0, w as u16, h as u16)
    {
        return None;
    }
    Some(out)
}

/// Subtracts intersecting `occluders` from `[0, 0, clip_rect.w, clip_rect.h]` into pairwise
/// disjoint visible [`X11ShapeRect`]s.
///
/// - Returns `None` when no occluder intersects `clip_rect` (keep full rectangular shape).
/// - Returns `Some(empty)` when occluders cover the entire `clip_rect` or exceed
///   [`MAX_SHAPE_RECTS`] (caller hides the slot rather than misclipping).
/// - Returns `Some(rects)` with the remaining visible rectangles otherwise.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn subtract_occluders(
    clip_rect: X11Rect,
    occluders: &[Occluder],
) -> Option<Vec<X11ShapeRect>> {
    if clip_rect.is_empty() || occluders.is_empty() {
        return None;
    }
    let cw = clip_rect.w.min(i32::from(u16::MAX));
    let ch = clip_rect.h.min(i32::from(u16::MAX));
    let mut holes: Vec<[i32; 4]> = Vec::new();
    for occ in occluders {
        if !occ.rect.iter().all(|v| v.is_finite()) || occ.rect[2] <= 0.0 || occ.rect[3] <= 0.0 {
            continue;
        }
        let r = edge_rounded_rect(occ.rect);
        if r.is_empty() {
            continue;
        }
        let x0 = r.x.saturating_sub(clip_rect.x).max(0);
        let y0 = r.y.saturating_sub(clip_rect.y).max(0);
        let x1 = r.x.saturating_add(r.w).saturating_sub(clip_rect.x).min(cw);
        let y1 = r.y.saturating_add(r.h).saturating_sub(clip_rect.y).min(ch);
        if x1 > x0 && y1 > y0 {
            holes.push([x0, y0, x1, y1]);
        }
    }
    if holes.is_empty() {
        return None;
    }

    let mut visible: Vec<[i32; 4]> = vec![[0, 0, cw, ch]];
    let mut next: Vec<[i32; 4]> = Vec::new();
    for [hx0, hy0, hx1, hy1] in holes {
        next.clear();
        for &[vx0, vy0, vx1, vy1] in &visible {
            let ix0 = vx0.max(hx0);
            let iy0 = vy0.max(hy0);
            let ix1 = vx1.min(hx1);
            let iy1 = vy1.min(hy1);
            if ix1 <= ix0 || iy1 <= iy0 {
                next.push([vx0, vy0, vx1, vy1]);
                continue;
            }
            // Top strip above hole.
            if iy0 > vy0 {
                next.push([vx0, vy0, vx1, iy0]);
            }
            // Bottom strip below hole.
            if iy1 < vy1 {
                next.push([vx0, iy1, vx1, vy1]);
            }
            // Left strip beside hole.
            if ix0 > vx0 {
                next.push([vx0, iy0, ix0, iy1]);
            }
            // Right strip beside hole.
            if ix1 < vx1 {
                next.push([ix1, iy0, vx1, iy1]);
            }
            if next.len() > MAX_SHAPE_RECTS {
                return Some(Vec::new());
            }
        }
        std::mem::swap(&mut visible, &mut next);
        if visible.is_empty() {
            return Some(Vec::new());
        }
    }

    let rects = visible
        .into_iter()
        .filter_map(|[x0, y0, x1, y1]| {
            let w = x1 - x0;
            let h = y1 - y0;
            if w <= 0 || h <= 0 {
                return None;
            }
            Some(X11ShapeRect::new(
                x0.clamp(0, i32::from(i16::MAX)) as i16,
                y0.clamp(0, i32::from(i16::MAX)) as i16,
                w.clamp(1, i32::from(u16::MAX)) as u16,
                h.clamp(1, i32::from(u16::MAX)) as u16,
            ))
        })
        .collect();
    Some(rects)
}

/// Plans X11 visibility, two-window geometry, rounded-corner SHAPE bands, and occluder cutouts
/// for one [`NativeViewDraw`] under `caps`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn plan_x11_slot(draw: &NativeViewDraw, caps: X11Capabilities) -> X11SlotPlan {
    let (clip_rect, inner_rect) = clip_and_inner_physical(draw.rect, draw.clip);
    if clip_rect.is_empty() || inner_rect.is_empty() {
        return X11SlotPlan::Hidden(X11HideReason::EmptyRect);
    }
    let hit_enabled = !draw.inert;
    if !hit_enabled && !caps.shape_input {
        return X11SlotPlan::Hidden(X11HideReason::InertWithoutInputShape);
    }
    let mut clip_shape = match subtract_occluders(clip_rect, &draw.occluders) {
        None => None,
        Some(_) if !caps.shape_bounding => {
            return X11SlotPlan::Hidden(X11HideReason::OccludedWithoutShape);
        }
        Some(rects) if rects.is_empty() => {
            return X11SlotPlan::Hidden(X11HideReason::FullyOccluded);
        }
        Some(rects) => Some(rects),
    };
    if caps.shape_bounding && draw.rounded_clip.is_some() {
        clip_shape =
            super::rounded_clip::apply_x11_rounded_clip(clip_rect, draw.rounded_clip, clip_shape);
        if matches!(clip_shape.as_deref(), Some([])) {
            return X11SlotPlan::Hidden(X11HideReason::FullyOccluded);
        }
    }
    let container_shape = if caps.shape_bounding {
        rounded_rect_bands(inner_rect.w, inner_rect.h, draw.radius)
    } else {
        None
    };
    X11SlotPlan::Visible(X11AppliedState {
        view_id: draw.view_id,
        clip_rect,
        inner_rect,
        container_shape,
        clip_shape,
        hit_enabled,
    })
}

/// Whether `shown` (currently mapped X11 slots in back-to-front paint order) exactly matches
/// `draws` under `caps`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn shown_matches_x11_draws(
    shown: &[X11AppliedState],
    draws: &[NativeViewDraw],
    caps: X11Capabilities,
) -> bool {
    let winners = dedup_last_indices(draws);
    let mut visible_count = 0usize;
    for idx in winners {
        if let X11SlotPlan::Visible(state) = plan_x11_slot(&draws[idx], caps) {
            if shown.get(visible_count) != Some(&state) {
                return false;
            }
            visible_count += 1;
        }
    }
    visible_count == shown.len()
}

/// Whether `current_bottom_to_top` (as returned by X11 `query_tree`) already contains
/// `wanted_bottom_to_top` in exact ascending back-to-front relative stacking order.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn x11_z_order_matches(
    current_bottom_to_top: &[u32],
    wanted_bottom_to_top: &[u32],
) -> bool {
    let mut cursor = 0usize;
    for &win in current_bottom_to_top {
        if cursor == wanted_bottom_to_top.len() {
            return true;
        }
        if win == wanted_bottom_to_top[cursor] {
            cursor += 1;
        }
    }
    cursor == wanted_bottom_to_top.len()
}

/// Produces `(window, place_above_sibling)` stacking steps in back-to-front order so each hosted
/// `clip_win` stacks strictly above its predecessor via `ConfigureWindow(sibling, ABOVE)`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn x11_z_order_steps(wanted_bottom_to_top: &[u32]) -> Vec<(u32, u32)> {
    wanted_bottom_to_top
        .windows(2)
        .map(|pair| (pair[1], pair[0]))
        .collect()
}

/// Why a Wayland `wl_subsurface` slot must stay hidden (unmapped) for a frame rather than
/// misclipping or leaking input above Rune content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandHideReason {
    /// Element bounds collapsed to zero or non-finite area.
    EmptyRect,
    /// Enclosing scroll view, clipping ancestor, or window edge clips into the element.
    /// Core `wl_subsurface` cannot clip child buffers without attaching a conflicting
    /// `wp_viewport`, so Rune hides rather than bleeding pixels past the clip rect.
    PartiallyClipped,
    /// One or more non-modal Rune occluders intersect the element. Core `wl_subsurface` has no
    /// cutout mask primitive, so Rune hides rather than drawing above Rune's overlay.
    Occluded,
}

/// Last-applied Wayland surface-local logical state for one visible hosted `wl_subsurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WaylandAppliedState {
    #[doc(hidden)] pub view_id: NativeViewId,
    /// Surface-local logical X coordinate passed to `wl_subsurface.set_position`.
    #[doc(hidden)] pub x: i32,
    /// Surface-local logical Y coordinate passed to `wl_subsurface.set_position`.
    #[doc(hidden)] pub y: i32,
    /// Logical width in surface coordinates (advisory / change-detection only; Rune never
    /// attaches a `wp_viewport` to the embedder's `wl_surface`).
    #[doc(hidden)] pub w: i32,
    /// Logical height in surface coordinates.
    #[doc(hidden)] pub h: i32,
    /// `true` for normal input (`set_input_region(None)`), `false` for `El::inert` (empty
    /// `wl_region` so pointer input passes through to Rune).
    #[doc(hidden)] pub hit_enabled: bool,
}

/// Per-slot Wayland presentation decision for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandSlotPlan {
    Visible(WaylandAppliedState),
    Hidden(#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))] WaylandHideReason),
}

/// Whether `clip` trims any edge of `rect` by more than [`PARTIAL_CLIP_EPS`] physical pixels.
#[inline]
#[doc(hidden)] pub fn is_partially_clipped(rect: [f32; 4], clip: Option<[f32; 4]>) -> bool {
    let Some(c) = clip else {
        return false;
    };
    if !rect.iter().all(|v| v.is_finite()) || !c.iter().all(|v| v.is_finite()) {
        return true;
    }
    c[0] > rect[0] + PARTIAL_CLIP_EPS
        || c[1] > rect[1] + PARTIAL_CLIP_EPS
        || (c[0] + c[2]) < (rect[0] + rect[2]) - PARTIAL_CLIP_EPS
        || (c[1] + c[3]) < (rect[1] + rect[3]) - PARTIAL_CLIP_EPS
}

/// Whether any non-modal occluder in `occluders` intersects `rect` with positive physical area.
#[inline]
#[doc(hidden)] pub fn has_intersecting_occluder(rect: [f32; 4], occluders: &[Occluder]) -> bool {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return false;
    }
    let rx0 = rect[0];
    let ry0 = rect[1];
    let rx1 = rect[0] + rect[2];
    let ry1 = rect[1] + rect[3];
    occluders.iter().any(|occ| {
        if !occ.rect.iter().all(|v| v.is_finite()) || occ.rect[2] <= 0.0 || occ.rect[3] <= 0.0 {
            return false;
        }
        let ox0 = occ.rect[0];
        let oy0 = occ.rect[1];
        let ox1 = occ.rect[0] + occ.rect[2];
        let oy1 = occ.rect[1] + occ.rect[3];
        ox1 > rx0 && oy1 > ry0 && ox0 < rx1 && oy0 < ry1
    })
}

/// Plans Wayland `wl_subsurface` visibility, logical surface position, and `El::inert` input
/// gating for one [`NativeViewDraw`].
#[doc(hidden)] pub fn plan_wayland_slot(draw: &NativeViewDraw, scale: f32) -> WaylandSlotPlan {
    if !draw.rect.iter().all(|v| v.is_finite()) || draw.rect[2] <= 0.0 || draw.rect[3] <= 0.0 {
        return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
    }
    if is_partially_clipped(draw.rect, draw.clip) {
        return WaylandSlotPlan::Hidden(WaylandHideReason::PartiallyClipped);
    }
    if has_intersecting_occluder(draw.rect, &draw.occluders) {
        return WaylandSlotPlan::Hidden(WaylandHideReason::Occluded);
    }
    let (rect_pt, _, _) = draw.points(scale);
    let x = sanitize_px(rect_pt[0] as f32).round() as i32;
    let y = sanitize_px(rect_pt[1] as f32).round() as i32;
    let w = sanitize_px(rect_pt[2] as f32).round() as i32;
    let h = sanitize_px(rect_pt[3] as f32).round() as i32;
    if w <= 0 || h <= 0 {
        return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
    }
    WaylandSlotPlan::Visible(WaylandAppliedState {
        view_id: draw.view_id,
        x,
        y,
        w,
        h,
        hit_enabled: !draw.inert,
    })
}

/// Whether `shown` (currently mapped Wayland subsurfaces in back-to-front paint order) exactly
/// matches `draws` at `scale`.
#[doc(hidden)] pub fn shown_matches_wayland_draws(
    shown: &[WaylandAppliedState],
    draws: &[NativeViewDraw],
    scale: f32,
) -> bool {
    let winners = dedup_last_indices(draws);
    let mut visible_count = 0usize;
    for idx in winners {
        if let WaylandSlotPlan::Visible(state) = plan_wayland_slot(&draws[idx], scale) {
            if shown.get(visible_count) != Some(&state) {
                return false;
            }
            visible_count += 1;
        }
    }
    visible_count == shown.len()
}
