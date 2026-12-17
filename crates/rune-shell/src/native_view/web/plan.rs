//! Pure-Rust web (`wasm32`) DOM overlay frame planning, CSS `clip-path` occlusion mask
//! generation, flat diffed update encoding, and focus JSON helpers shared between Rust and
//! `platform/web/bridge.js`.
//!
//! Kept platform-independent so every coordinate conversion, scroll-clip split, rounded-corner
//! occlusion SVG path, z-index assignment, and focus event parser runs under deterministic unit
//! tests on native targets.

#![cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]

use rune_json::{Value, json};

use super::super::cutout::{ClipCutout, MaskPlan, clip_cutouts_from_draw, plan_mask};
use super::super::focus::{FocusDir, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewDraw, NativeViewId, clip_and_inner_frames, dedup_last_indices};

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
fn push_rect_subpath(out: &mut String, rect: [f64; 4]) {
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
fn push_cutout_subpath(out: &mut String, cutout: &ClipCutout) {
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
        if !draw.rect.iter().all(|v| v.is_finite()) || draw.rect[2] <= 0.0 || draw.rect[3] <= 0.0 {
            return None;
        }
        let (rect, clip, raw_radius) = draw.points(scale);
        let (unshifted_clip, inner_frame) = clip_and_inner_frames(rect, clip);
        if unshifted_clip[2] <= 0.0 || unshifted_clip[3] <= 0.0 {
            return None;
        }
        let cutouts = clip_cutouts_from_draw(unshifted_clip, &draw.occluders, scale);
        let mask_plan = plan_mask(unshifted_clip[2], unshifted_clip[3], &cutouts);
        let fully_occluded = matches!(mask_plan, MaskPlan::FullyOccluded);
        let clip_path = css_clip_path(unshifted_clip[2], unshifted_clip[3], &cutouts, &mask_plan);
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
    let winners = dedup_last_indices(draws);
    let mut out = Vec::with_capacity(winners.len());
    for idx in winners {
        let z_index = u32::try_from(out.len() + 1).unwrap_or(u32::MAX);
        if let Some(plan) = WebSlotPlan::from_draw(&draws[idx], scale, doc_y_offset, z_index) {
            out.push(plan);
        }
    }
    out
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
                old.clip_path != plan.clip_path || old.fully_occluded != plan.fully_occluded
            });
        let mut flags = 0u32;
        if plan.inert {
            flags |= SLOT_FLAG_INERT;
        }
        if plan.fully_occluded {
            flags |= SLOT_FLAG_OCCLUDED;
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
