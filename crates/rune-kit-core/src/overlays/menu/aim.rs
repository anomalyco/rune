//! Submenu safe-triangle (aim-cone) grace for diagonal pointer motion across sibling rows.
//!
//! Tracks each menu surface's laid-out window rect and recent pointer positions per runtime
//! ([`rune::runtime_slot`]) so moving diagonally from a parent row across siblings toward an open
//! submenu — whether opening to the right, flipped to the left, or right-to-left — defers closing
//! the submenu while pointer motion stays inside the aim triangle and closes horizontal distance.
//! Pausing on a sibling, moving outside the triangle, or hitting the bounded stall cap unlocks
//! sibling hover promptly.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// How long after the last qualifying move inside the safe triangle a resting pointer keeps the
/// open submenu locked before sibling hover switches.
const AIM_REST_TIMEOUT: Duration = Duration::from_millis(100);

/// Maximum continuous safe-triangle deferral without reaching the open submenu, bounding slow
/// creeping or pointer jitter over a sibling row.
const AIM_MAX_STALL: Duration = Duration::from_millis(1000);

/// Minimum re-arm quantum when a sibling hover fires just before the grace deadline.
const MIN_DEFER: Duration = Duration::from_millis(10);

/// Points shifted behind the previous pointer position along the approach axis to form the
/// triangle apex, absorbing small vertical jitter at the start of a diagonal move.
const APEX_BACK_SHIFT: f32 = 4.0;

/// Vertical tolerance in points added above and below the open submenu's leading-edge corners.
const CORNER_TOLERANCE: f32 = 8.0;

/// Maximum tracked menus per runtime before resetting the cache to bound memory.
const MAX_TRACKED_MENUS: usize = 64;

/// Which side of the parent menu an open submenu sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmenuSide {
    Right,
    Left,
}

/// Classification of one pointer move relative to an open submenu's aim triangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveIntent {
    /// Inside the submenu rect, or inside the aim triangle while closing horizontal distance.
    TowardSubmenu,
    /// Inside the aim triangle with zero horizontal progress (for example a vertical quantization
    /// step during a steep diagonal move): neither arms nor cancels existing grace.
    NeutralInCone,
    /// Outside the aim triangle or moving away from the submenu's leading edge.
    Away,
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
fn resolve_side(
    parent_rect: Option<[f32; 4]>,
    prev: [f32; 2],
    sub_rect: [f32; 4],
) -> SubmenuSide {
    let sub_cx = sub_rect[0] + sub_rect[2] * 0.5;
    let ref_x = match parent_rect {
        Some(pr) if rect_valid(pr) => pr[0] + pr[2] * 0.5,
        _ => prev[0],
    };
    if sub_cx >= ref_x { SubmenuSide::Right } else { SubmenuSide::Left }
}

/// Classifies a pointer move from `prev` to `curr` against `sub`'s leading edge on `side`.
fn evaluate_move(
    prev: [f32; 2],
    curr: [f32; 2],
    sub: [f32; 4],
    side: SubmenuSide,
) -> MoveIntent {
    if !rect_valid(sub)
        || !prev.iter().all(|v| v.is_finite())
        || !curr.iter().all(|v| v.is_finite())
    {
        return MoveIntent::Away;
    }
    if point_in_rect(curr, sub) {
        return MoveIntent::TowardSubmenu;
    }
    let (edge_x, progress, apex_x, on_approach_side) = match side {
        SubmenuSide::Right => {
            let edge = sub[0];
            let progress = curr[0] - prev[0];
            let apex = (prev[0] - APEX_BACK_SHIFT).min(edge - 1.0);
            (edge, progress, apex, prev[0] <= edge + 2.0)
        }
        SubmenuSide::Left => {
            let edge = sub[0] + sub[2];
            let progress = prev[0] - curr[0];
            let apex = (prev[0] + APEX_BACK_SHIFT).max(edge + 1.0);
            (edge, progress, apex, prev[0] >= edge - 2.0)
        }
    };
    if !on_approach_side || progress < 0.0 {
        return MoveIntent::Away;
    }
    let a = [apex_x, prev[1]];
    let b = [edge_x, sub[1] - CORNER_TOLERANCE];
    let c = [edge_x, sub[1] + sub[3] + CORNER_TOLERANCE];
    if !point_in_triangle(curr, a, b, c) {
        return MoveIntent::Away;
    }
    if progress > 0.0 {
        MoveIntent::TowardSubmenu
    } else {
        MoveIntent::NeutralInCone
    }
}

#[derive(Clone, Debug, Default)]
struct MenuAim {
    last_pos: Option<[f32; 2]>,
    active_sub: Option<String>,
    lock_started: Option<f64>,
    grace_until: Option<f64>,
}

/// Per-runtime menu geometry and safe-triangle aim-cone state.
#[derive(Default)]
pub(super) struct MenuAimStore {
    rects: HashMap<String, [f32; 4]>,
    menus: HashMap<String, MenuAim>,
}

pub(super) fn aim_store() -> Rc<RefCell<MenuAimStore>> {
    rune::runtime_slot(MenuAimStore::default, None)
}

impl MenuAimStore {
    fn entry_mut(&mut self, menu_key: &str) -> &mut MenuAim {
        if self.menus.len() >= MAX_TRACKED_MENUS && !self.menus.contains_key(menu_key) {
            self.menus.clear();
        }
        self.menus.entry(menu_key.to_owned()).or_default()
    }

    pub(super) fn record_layout(&mut self, menu_key: &str, rect: [f32; 4]) {
        if !rect_valid(rect) {
            return;
        }
        if self.rects.len() >= MAX_TRACKED_MENUS && !self.rects.contains_key(menu_key) {
            self.rects.clear();
        }
        self.rects.insert(menu_key.to_owned(), rect);
    }

    pub(super) fn sync_open_sub(&mut self, menu_key: &str, open_sub_key: Option<&str>) {
        let entry = self.entry_mut(menu_key);
        if entry.active_sub.as_deref() != open_sub_key {
            entry.active_sub = open_sub_key.map(str::to_owned);
            entry.lock_started = None;
            entry.grace_until = None;
        }
    }

    pub(super) fn record_pointer_move(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
    ) {
        if !pos.iter().all(|v| v.is_finite()) || !now.is_finite() {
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
        let side = resolve_side(parent_rect, prev, sub_rect);
        match evaluate_move(prev, pos, sub_rect, side) {
            MoveIntent::TowardSubmenu => {
                let started = *entry.lock_started.get_or_insert(now);
                let max_until = started + AIM_MAX_STALL.as_secs_f64();
                let rest_until = now + AIM_REST_TIMEOUT.as_secs_f64();
                let next_until = rest_until.min(max_until);
                entry.grace_until = (next_until > now).then_some(next_until);
            }
            MoveIntent::NeutralInCone => {}
            MoveIntent::Away => {
                // Keep `lock_started` monotonic across transient `Away` jitter while the pointer
                // remains outside the submenu so alternating `Away`/`TowardSubmenu` moves cannot
                // reset `AIM_MAX_STALL`. It clears only when the submenu closes, changes, or the
                // pointer enters the submenu.
                entry.grace_until = None;
            }
        }
    }

    pub(super) fn remaining_grace(
        &mut self,
        menu_key: &str,
        open_sub_key: &str,
        now: f64,
    ) -> Option<Duration> {
        if !now.is_finite() {
            return None;
        }
        let entry = self.menus.get_mut(menu_key)?;
        if entry.active_sub.as_deref() != Some(open_sub_key) {
            return None;
        }
        let until = entry.grace_until?;
        let remaining = until - now;
        if remaining > 1e-4 {
            Some(Duration::from_secs_f64(remaining).max(MIN_DEFER))
        } else {
            entry.grace_until = None;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_side_aim_triangle_accepts_diagonals_and_rejects_away_or_vertical() {
        let sub = [180.0, 60.0, 160.0, 120.0];
        let parent = Some([20.0, 40.0, 160.0, 220.0]);
        assert_eq!(resolve_side(parent, [80.0, 72.0], sub), SubmenuSide::Right);

        // Down-right diagonal toward the lower half of the submenu.
        assert_eq!(evaluate_move([80.0, 72.0], [110.0, 100.0], sub, SubmenuSide::Right), MoveIntent::TowardSubmenu);
        // Up-right diagonal toward a submenu clamped above the trigger row.
        assert_eq!(evaluate_move([80.0, 160.0], [110.0, 130.0], sub, SubmenuSide::Right), MoveIntent::TowardSubmenu);
        // Inside the submenu rect always counts.
        assert_eq!(evaluate_move([170.0, 100.0], [190.0, 100.0], sub, SubmenuSide::Right), MoveIntent::TowardSubmenu);
        // Moving left (away from right-side submenu) immediately cancels.
        assert_eq!(evaluate_move([110.0, 100.0], [95.0, 100.0], sub, SubmenuSide::Right), MoveIntent::Away);
        // Steep downward jump outside the lower triangle edge cancels.
        assert_eq!(evaluate_move([80.0, 72.0], [90.0, 170.0], sub, SubmenuSide::Right), MoveIntent::Away);
        // Pure vertical step with zero x progress does not arm grace.
        assert_eq!(evaluate_move([80.0, 72.0], [80.0, 74.0], sub, SubmenuSide::Right), MoveIntent::NeutralInCone);
    }

    #[test]
    fn left_side_and_rtl_aim_triangle_mirrors_leading_edge() {
        let sub = [460.0, 60.0, 160.0, 120.0];
        let parent = Some([620.0, 40.0, 160.0, 220.0]);
        assert_eq!(resolve_side(parent, [700.0, 72.0], sub), SubmenuSide::Left);

        // Down-left diagonal toward left-side submenu's right edge (x = 620).
        assert_eq!(evaluate_move([700.0, 72.0], [670.0, 100.0], sub, SubmenuSide::Left), MoveIntent::TowardSubmenu);
        // Up-left diagonal toward upper leading corner.
        assert_eq!(evaluate_move([700.0, 160.0], [670.0, 130.0], sub, SubmenuSide::Left), MoveIntent::TowardSubmenu);
        // Moving right (away from left-side submenu) immediately cancels.
        assert_eq!(evaluate_move([670.0, 100.0], [690.0, 100.0], sub, SubmenuSide::Left), MoveIntent::Away);
        // Outside the lower edge of the left-opening triangle cancels.
        assert_eq!(evaluate_move([700.0, 72.0], [690.0, 170.0], sub, SubmenuSide::Left), MoveIntent::Away);
    }

    #[test]
    fn degenerate_or_non_finite_geometry_returns_away() {
        assert_eq!(evaluate_move([80.0, 72.0], [100.0, 90.0], [180.0, 60.0, 0.0, 120.0], SubmenuSide::Right), MoveIntent::Away);
        assert_eq!(evaluate_move([f32::NAN, 72.0], [100.0, 90.0], [180.0, 60.0, 160.0, 120.0], SubmenuSide::Right), MoveIntent::Away);
    }

    #[test]
    fn aim_store_enforces_rest_timeout_and_bounded_max_stall() {
        let mut store = MenuAimStore::default();
        store.record_layout("file", [20.0, 40.0, 160.0, 220.0]);
        store.record_layout("export-sub", [180.0, 60.0, 160.0, 120.0]);
        store.sync_open_sub("file", Some("export-sub"));

        store.record_pointer_move("file", None, [60.0, 72.0], 1.0);
        store.record_pointer_move("file", None, [90.0, 90.0], 1.05);
        assert!(store.remaining_grace("file", "export-sub", 1.10).is_some());
        // Rest timeout expires at 1.05 + 0.10 = 1.15.
        assert_eq!(store.remaining_grace("file", "export-sub", 1.16), None);

        // Closing and re-opening the submenu resets `lock_started` for a fresh aim sequence.
        store.sync_open_sub("file", None);
        store.sync_open_sub("file", Some("export-sub"));

        // Continuous tiny steps still hit the bounded max-stall cap.
        let mut x = 60.0;
        let mut t = 2.0;
        store.record_pointer_move("file", None, [x, 80.0], t);
        for step in 0..25 {
            x += 1.0;
            t += 0.05;
            store.record_pointer_move("file", None, [x, 80.0], t);
            if step == 4 {
                assert!(store.remaining_grace("file", "export-sub", t + 0.01).is_some());
            }
        }
        // Started at 2.05 -> max stall caps at 3.05, so at t = 3.25 grace is gone.
        assert_eq!(store.remaining_grace("file", "export-sub", t), None);
    }

    #[test]
    fn aim_store_jitter_cannot_reset_max_stall_until_submenu_entered_or_changed() {
        let mut store = MenuAimStore::default();
        store.record_layout("file", [20.0, 40.0, 160.0, 220.0]);
        store.record_layout("export-sub", [180.0, 60.0, 160.0, 120.0]);
        store.sync_open_sub("file", Some("export-sub"));

        // Initial diagonal move arms `lock_started` at t = 1.05 (cap = 2.05).
        store.record_pointer_move("file", None, [60.0, 90.0], 1.0);
        store.record_pointer_move("file", None, [90.0, 95.0], 1.05);
        assert!(store.remaining_grace("file", "export-sub", 1.08).is_some());

        // Alternate Away (-2 pt) and TowardSubmenu (+2 pt) every 30 ms for > 1 s.
        // Each Away clears `grace_until` without resetting `lock_started`.
        let mut t = 1.05;
        for step in 0..20 {
            t += 0.03;
            store.record_pointer_move("file", None, [88.0, 95.0], t);
            assert_eq!(store.remaining_grace("file", "export-sub", t), None);

            t += 0.03;
            store.record_pointer_move("file", None, [90.0, 95.0], t);
            if step < 14 {
                assert!(
                    store.remaining_grace("file", "export-sub", t + 0.01).is_some(),
                    "jitter should still defer before original AIM_MAX_STALL at step {step} (t={t:.2})",
                );
            }
        }
        // By step 19, t = 2.25 > 2.05 -> original 1 s cap is exhausted.
        assert_eq!(store.remaining_grace("file", "export-sub", t), None);

        // Entering the submenu resets `lock_started` on the parent menu.
        store.record_pointer_move("export-sub", Some("file"), [200.0, 95.0], 3.0);
        assert_eq!(store.remaining_grace("file", "export-sub", 3.0), None);
        store.record_pointer_move("file", None, [80.0, 95.0], 3.05);
        store.record_pointer_move("file", None, [100.0, 95.0], 3.10);
        assert!(store.remaining_grace("file", "export-sub", 3.12).is_some());
    }
}