//! Submenu safe-triangle (aim-cone) geometry and grace tracking.
//!
//! Defers closing an open submenu or anchored panel while pointer motion stays inside the aim
//! triangle closing distance toward the target's leading edge, across all four [`rune::Side`]
//! orientations (`Right`, `Left`, `Bottom`, `Top`). Pausing on a sibling (`rest_timeout`),
//! moving outside the triangle, or hitting the monotonic continuous-stall cap (`max_stall`)
//! unlocks sibling hover promptly.
//!
//! Pure, deterministic, and clock-injected (`now: f64` seconds supplied by the caller): carries
//! zero runtime globals, zero wall-clock calls, and zero visual styling.

use std::collections::HashMap;
use std::time::Duration;

use rune::Side;

/// Configuration for safe-triangle aim-cone geometry, timing, and cache bounds.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuAimConfig {
    /// How long after the last qualifying move inside the safe triangle a resting pointer keeps
    /// the open submenu locked before sibling hover switches. Default `100 ms`.
    pub rest_timeout: Duration,
    /// Maximum continuous safe-triangle deferral without reaching the open submenu, bounding slow
    /// creeping or alternating pointer jitter over a sibling row. Default `1000 ms`.
    pub max_stall: Duration,
    /// Minimum re-arm quantum returned by [`MenuAimTracker::remaining_grace`] when a sibling hover
    /// fires just before the grace deadline. Default `10 ms`.
    pub min_defer: Duration,
    /// Points shifted behind the previous pointer position along the approach axis to form the
    /// triangle apex, absorbing small perpendicular jitter at the start of a diagonal move.
    /// Default `4.0`.
    pub apex_back_shift: f32,
    /// Cross-axis tolerance in points added past both corners of the target's leading edge.
    /// Default `8.0`.
    pub corner_tolerance: f32,
    /// Maximum tracked menu surfaces per [`MenuAimTracker`] before resetting the cache to bound
    /// memory. Default `64`.
    pub max_tracked: usize,
}

impl Default for MenuAimConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl MenuAimConfig {
    /// Default safe-triangle tuning matching desktop submenu ergonomics.
    pub const DEFAULT: Self = Self {
        rest_timeout: Duration::from_millis(100),
        max_stall: Duration::from_millis(1000),
        min_defer: Duration::from_millis(10),
        apex_back_shift: 4.0,
        corner_tolerance: 8.0,
        max_tracked: 64,
    };

    /// Creates a new configuration initialized to [`Self::DEFAULT`].
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Sets `rest_timeout`.
    pub const fn rest_timeout(mut self, timeout: Duration) -> Self {
        self.rest_timeout = timeout;
        self
    }

    /// Sets `max_stall`.
    pub const fn max_stall(mut self, max_stall: Duration) -> Self {
        self.max_stall = max_stall;
        self
    }

    /// Sets `min_defer`.
    pub const fn min_defer(mut self, min_defer: Duration) -> Self {
        self.min_defer = min_defer;
        self
    }

    /// Sets `apex_back_shift` in points (negative values clamp to `0.0`; non-finite values fall
    /// back to [`Self::DEFAULT`]).
    pub fn apex_back_shift(mut self, points: f32) -> Self {
        self.apex_back_shift = sanitize_nonneg(points, Self::DEFAULT.apex_back_shift);
        self
    }

    /// Sets `corner_tolerance` in points (negative values clamp to `0.0`; non-finite values fall
    /// back to [`Self::DEFAULT`]).
    pub fn corner_tolerance(mut self, points: f32) -> Self {
        self.corner_tolerance = sanitize_nonneg(points, Self::DEFAULT.corner_tolerance);
        self
    }

    /// Sets `max_tracked` (values below `1` clamp to `1`).
    pub const fn max_tracked(mut self, max_tracked: usize) -> Self {
        self.max_tracked = if max_tracked > 0 { max_tracked } else { 1 };
        self
    }
}

/// Classification of one pointer move relative to an open target's safe-triangle aim cone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AimMoveIntent {
    /// Inside the target rect, or inside the aim triangle while closing distance toward its
    /// leading edge.
    TowardTarget,
    /// Inside the aim triangle with zero approach-axis progress (for example a perpendicular
    /// quantization step during a steep diagonal move): neither arms nor cancels existing grace.
    NeutralInCone,
    /// Outside the aim triangle, moving away from the target's leading edge, or given degenerate
    /// / non-finite geometry.
    Away,
}

#[inline]
fn sanitize_nonneg(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { fallback }
}

#[inline]
fn point_finite(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

#[inline]
fn rect_valid(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0
}

#[inline]
fn point_in_rect(p: [f32; 2], r: [f32; 4]) -> bool {
    (r[0]..=r[0] + r[2]).contains(&p[0]) && (r[1]..=r[1] + r[3]).contains(&p[1])
}

#[inline]
fn cross(o: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Whether `p` lies inside or on the boundary of triangle `(a, b, c)`, independent of winding.
fn point_in_triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Resolves whether `sub_rect` opened to the right or left of its parent menu (falling back to
/// `prev[0]` before the parent menu's rect is known).
///
/// Always returns [`Side::Right`] or [`Side::Left`].
pub fn resolve_submenu_side(
    parent_rect: Option<[f32; 4]>,
    prev: [f32; 2],
    sub_rect: [f32; 4],
) -> Side {
    let sub_cx = sub_rect[0] + sub_rect[2] * 0.5;
    let ref_x = match parent_rect {
        Some(pr) if rect_valid(pr) => pr[0] + pr[2] * 0.5,
        _ => prev[0],
    };
    if sub_cx >= ref_x { Side::Right } else { Side::Left }
}

/// Classifies a pointer move from `prev` to `curr` against `target_rect`'s leading edge on `side`.
///
/// Supports all four [`rune::Side`] directions (`Right`, `Left`, `Bottom`, `Top`). Non-finite
/// coordinates or zero-area target rects return [`AimMoveIntent::Away`].
///
/// ```
/// use rune::Side;
/// use rune_headless::menu_aim::{AimMoveIntent, MenuAimConfig, evaluate_aim_move};
///
/// let submenu = [180.0, 60.0, 160.0, 120.0];
/// let intent = evaluate_aim_move(
///     [80.0, 72.0],
///     [110.0, 100.0],
///     submenu,
///     Side::Right,
///     &MenuAimConfig::DEFAULT,
/// );
/// assert_eq!(intent, AimMoveIntent::TowardTarget);
/// ```
pub fn evaluate_aim_move(
    prev: [f32; 2],
    curr: [f32; 2],
    target_rect: [f32; 4],
    side: Side,
    config: &MenuAimConfig,
) -> AimMoveIntent {
    if !rect_valid(target_rect) || !point_finite(prev) || !point_finite(curr) {
        return AimMoveIntent::Away;
    }
    if point_in_rect(curr, target_rect) {
        return AimMoveIntent::TowardTarget;
    }
    let apex_shift = sanitize_nonneg(config.apex_back_shift, MenuAimConfig::DEFAULT.apex_back_shift);
    let corner_tol =
        sanitize_nonneg(config.corner_tolerance, MenuAimConfig::DEFAULT.corner_tolerance);
    let (a, b, c, progress, on_approach_side) = match side {
        Side::Right => {
            let edge = target_rect[0];
            let progress = curr[0] - prev[0];
            let apex_x = (prev[0] - apex_shift).min(edge - 1.0);
            (
                [apex_x, prev[1]],
                [edge, target_rect[1] - corner_tol],
                [edge, target_rect[1] + target_rect[3] + corner_tol],
                progress,
                prev[0] <= edge + 2.0,
            )
        }
        Side::Left => {
            let edge = target_rect[0] + target_rect[2];
            let progress = prev[0] - curr[0];
            let apex_x = (prev[0] + apex_shift).max(edge + 1.0);
            (
                [apex_x, prev[1]],
                [edge, target_rect[1] - corner_tol],
                [edge, target_rect[1] + target_rect[3] + corner_tol],
                progress,
                prev[0] >= edge - 2.0,
            )
        }
        Side::Bottom => {
            let edge = target_rect[1];
            let progress = curr[1] - prev[1];
            let apex_y = (prev[1] - apex_shift).min(edge - 1.0);
            (
                [prev[0], apex_y],
                [target_rect[0] - corner_tol, edge],
                [target_rect[0] + target_rect[2] + corner_tol, edge],
                progress,
                prev[1] <= edge + 2.0,
            )
        }
        Side::Top => {
            let edge = target_rect[1] + target_rect[3];
            let progress = prev[1] - curr[1];
            let apex_y = (prev[1] + apex_shift).max(edge + 1.0);
            (
                [prev[0], apex_y],
                [target_rect[0] - corner_tol, edge],
                [target_rect[0] + target_rect[2] + corner_tol, edge],
                progress,
                prev[1] >= edge - 2.0,
            )
        }
    };
    if !on_approach_side || progress < 0.0 || !point_in_triangle(curr, a, b, c) {
        return AimMoveIntent::Away;
    }
    if progress > 0.0 { AimMoveIntent::TowardTarget } else { AimMoveIntent::NeutralInCone }
}

#[derive(Clone, Debug, Default)]
struct MenuAimEntry {
    last_pos: Option<[f32; 2]>,
    active_sub: Option<String>,
    lock_started: Option<f64>,
    grace_until: Option<f64>,
}

/// Deterministic tracker for menu surface rectangles and safe-triangle aim-cone grace windows.
///
/// Callers feed layout rectangles via [`Self::record_layout`], active child keys via
/// [`Self::sync_open_submenu`], and pointer coordinates with a monotonic clock (`now: f64` in
/// seconds) via [`Self::record_pointer_move`] or [`Self::record_pointer_move_for_side`], then
/// query [`Self::remaining_grace`] before switching sibling hover.
#[derive(Clone, Debug, Default)]
pub struct MenuAimTracker {
    config: MenuAimConfig,
    rects: HashMap<String, [f32; 4]>,
    menus: HashMap<String, MenuAimEntry>,
}

impl MenuAimTracker {
    /// Creates a tracker configured with [`MenuAimConfig::DEFAULT`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a tracker using a custom [`MenuAimConfig`].
    pub fn with_config(config: MenuAimConfig) -> Self {
        Self { config, rects: HashMap::new(), menus: HashMap::new() }
    }

    /// Returns the active [`MenuAimConfig`].
    pub fn config(&self) -> &MenuAimConfig {
        &self.config
    }

    fn cap(&self) -> usize {
        self.config.max_tracked.max(1)
    }

    fn entry_mut(&mut self, menu_key: &str) -> &mut MenuAimEntry {
        let cap = self.cap();
        if self.menus.len() >= cap && !self.menus.contains_key(menu_key) {
            self.menus.clear();
        }
        self.menus.entry(menu_key.to_owned()).or_default()
    }

    /// Records the laid-out window rectangle `[x, y, w, h]` for `menu_key`.
    ///
    /// Degenerate or non-finite rectangles are ignored.
    pub fn record_layout(&mut self, menu_key: &str, rect: [f32; 4]) {
        if !rect_valid(rect) {
            return;
        }
        let cap = self.cap();
        if self.rects.len() >= cap && !self.rects.contains_key(menu_key) {
            self.rects.clear();
        }
        self.rects.insert(menu_key.to_owned(), rect);
    }

    /// Synchronizes which child submenu key is currently open under `menu_key`.
    ///
    /// Changing or closing the active submenu clears any existing grace window and monotonic
    /// stall timestamp.
    pub fn sync_open_submenu(&mut self, menu_key: &str, open_sub_key: Option<&str>) {
        let entry = self.entry_mut(menu_key);
        if entry.active_sub.as_deref() != open_sub_key {
            entry.active_sub = open_sub_key.map(str::to_owned);
            entry.lock_started = None;
            entry.grace_until = None;
        }
    }

    /// Records a pointer move over `menu_key` at window coordinates `pos` and time `now` (seconds),
    /// inferring horizontal submenu side via [`resolve_submenu_side`].
    pub fn record_pointer_move(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
    ) {
        self.record_pointer_move_inner(menu_key, parent_menu_key, pos, now, None);
    }

    /// Records a pointer move over `menu_key` using an explicit [`rune::Side`] (for example
    /// [`Side::Bottom`] or [`Side::Top`] dropdown/dropup panels).
    pub fn record_pointer_move_for_side(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
        side: Side,
    ) {
        self.record_pointer_move_inner(menu_key, parent_menu_key, pos, now, Some(side));
    }

    fn record_pointer_move_inner(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
        explicit_side: Option<Side>,
    ) {
        if !point_finite(pos) || !now.is_finite() {
            return;
        }
        // Entering or moving inside a child submenu keeps the parent's `last_pos` fresh so
        // returning from the submenu onto a sibling registers as moving away, not toward it.
        if let Some(parent_key) = parent_menu_key {
            let parent = self.entry_mut(parent_key);
            parent.last_pos = Some(pos);
            parent.lock_started = None;
            parent.grace_until = None;
        }

        let config = self.config;
        let parent_rect = self.rects.get(menu_key).copied();
        let active_sub = self.menus.get(menu_key).and_then(|m| m.active_sub.clone());
        let sub_rect = active_sub.as_deref().and_then(|k| self.rects.get(k).copied());

        let entry = self.entry_mut(menu_key);
        let prev = entry.last_pos;
        entry.last_pos = Some(pos);

        let (Some(prev), Some(sub_rect)) = (prev, sub_rect) else {
            entry.lock_started = None;
            entry.grace_until = None;
            return;
        };
        if prev == pos {
            return;
        }
        let side =
            explicit_side.unwrap_or_else(|| resolve_submenu_side(parent_rect, prev, sub_rect));
        match evaluate_aim_move(prev, pos, sub_rect, side, &config) {
            AimMoveIntent::TowardTarget => {
                let started = *entry.lock_started.get_or_insert(now);
                let max_until = started + config.max_stall.as_secs_f64();
                let rest_until = now + config.rest_timeout.as_secs_f64();
                let next_until = rest_until.min(max_until);
                entry.grace_until = (next_until.is_finite() && next_until > now).then_some(next_until);
            }
            AimMoveIntent::NeutralInCone => {}
            AimMoveIntent::Away => {
                // Keep `lock_started` monotonic across transient `Away` jitter while the pointer
                // remains outside the target so alternating `Away`/`TowardTarget` moves cannot
                // reset `max_stall`. It clears only when the submenu closes, changes, or the
                // pointer enters the submenu.
                entry.grace_until = None;
            }
        }
    }

    /// Returns the remaining deferral duration for `open_sub_key` under `menu_key` at `now`
    /// (seconds), floored at `config.min_defer`, or `None` once expired or inactive.
    pub fn remaining_grace(
        &mut self,
        menu_key: &str,
        open_sub_key: &str,
        now: f64,
    ) -> Option<Duration> {
        if !now.is_finite() {
            return None;
        }
        let min_defer = self.config.min_defer;
        let entry = self.menus.get_mut(menu_key)?;
        if entry.active_sub.as_deref() != Some(open_sub_key) {
            return None;
        }
        let until = entry.grace_until?;
        let remaining = until - now;
        if remaining.is_finite() && remaining > 1e-4 {
            let clamped = remaining.min(Duration::MAX.as_secs_f64() * 0.5);
            Some(Duration::from_secs_f64(clamped).max(min_defer))
        } else {
            entry.grace_until = None;
            None
        }
    }

    /// Drops all cached surface rectangles and per-menu aim state.
    pub fn clear(&mut self) {
        self.rects.clear();
        self.menus.clear();
    }
}

#[cfg(test)]
#[path = "menu_aim_tests.rs"]
mod tests;
