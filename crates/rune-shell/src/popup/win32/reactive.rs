//! Reactive repositioning of live native Win32 popups when the parent window moves.

use rune_win32::Win32::Foundation::HWND;

use crate::popup::{BackendEvent, PopupId, sanitize_scale_factor};

use super::Win32PopupBackend;
use super::machine::{
    Win32ParentMoveEntry, Win32PopupEffect, plan_win32_parent_move, step_reactive_move,
};
use super::window::{is_hwnd_iconic, is_hwnd_on_current_thread, move_resize_popup_hwnd};

impl Win32PopupBackend {
    pub(super) fn handle_parent_moved(&mut self, out: &mut Vec<BackendEvent>) {
        let snapshot: Vec<Win32ParentMoveEntry> = self
            .creation_order
            .iter()
            .filter_map(|&id| {
                let entry = self.popups.get(&id).filter(|e| e.state.is_live())?;
                Some(Win32ParentMoveEntry {
                    id,
                    parent_popup: entry.parent_popup,
                    reactive: entry.placement.is_reactive(),
                })
            })
            .collect();
        let plan = plan_win32_parent_move(&snapshot);
        if plan.reposition.is_empty() {
            out.push(BackendEvent::ParentMoved);
            return;
        }
        let Some(root_hwnd) = self.parent_hwnd.filter(|&h| is_hwnd_on_current_thread(h)) else {
            out.push(BackendEvent::ParentMoved);
            return;
        };
        // Windows sends `WM_MOVE` to `(-32000, -32000)` alongside `WM_SIZE(SIZE_MINIMIZED)`.
        // Skip repositioning while minimized so `ParentMinimized` handles teardown cleanly.
        if is_hwnd_iconic(root_hwnd) {
            return;
        }
        let mut kept = Vec::with_capacity(plan.reposition.len());
        let mut failed = Vec::new();
        for id in plan.reposition {
            let parent_failed = self
                .popups
                .get(&id)
                .and_then(|e| e.parent_popup)
                .is_some_and(|pid| failed.contains(&pid));
            if !parent_failed && self.reposition_reactive_popup(root_hwnd, id, out) {
                kept.push(id);
            } else {
                failed.push(id);
            }
        }
        if kept.is_empty() {
            out.push(BackendEvent::ParentMoved);
            return;
        }
        let dismiss_ids: Vec<PopupId> = if failed.is_empty() {
            plan.dismiss
        } else {
            self.creation_order
                .iter()
                .copied()
                .rev()
                .filter(|id| plan.dismiss.contains(id) || failed.contains(id))
                .collect()
        };
        for id in dismiss_ids {
            out.push(BackendEvent::ParentMovedPopup { id });
        }
    }

    fn reposition_reactive_popup(
        &mut self,
        root_hwnd: HWND,
        id: PopupId,
        out: &mut Vec<BackendEvent>,
    ) -> bool {
        let Some((parent_popup, placement, prev_scale, max_dim, req_bleed, prev_logical)) = self
            .popups
            .get(&id)
            .filter(|e| e.state.is_live() && !e.window_data.is_destroyed())
            .map(|entry| {
                (
                    entry.parent_popup,
                    entry.placement,
                    entry.state.scale_factor().unwrap_or(1.0),
                    entry.max_dim(),
                    entry.requested_shadow_insets,
                    entry.state.logical_rect(),
                )
            })
        else {
            return false;
        };
        let Ok((owner_hwnd, parent_origin)) =
            self.resolve_owner_and_origin(root_hwnd, parent_popup)
        else {
            return false;
        };
        let (resolved, effective_bleed) = Self::resolve_placement_for_owner(
            owner_hwnd,
            parent_origin,
            &placement,
            prev_scale,
            max_dim,
            req_bleed,
        );
        let next_scale = sanitize_scale_factor(resolved.scale_factor);
        let scale_changed = (prev_scale - next_scale).abs() > f32::EPSILON;
        let logical_changed = prev_logical != Some(resolved.logical_rect);
        let next_serial = if logical_changed || scale_changed {
            self.alloc_configure_serial()
        } else {
            0
        };
        let Some((hwnd, destroyed, effects)) = self.popups.get_mut(&id).map(|entry| {
            entry.effective_shadow_insets = effective_bleed;
            if scale_changed {
                entry.window_data.set_scale(next_scale);
            }
            let eff = step_reactive_move(
                &mut entry.state,
                resolved.physical_rect,
                resolved.logical_rect,
                next_scale,
                next_serial,
            );
            (entry.hwnd, entry.window_data.is_destroyed(), eff)
        }) else {
            return false;
        };
        for effect in effects {
            match effect {
                Win32PopupEffect::MoveResizeNoActivate { rect } => {
                    if !destroyed {
                        move_resize_popup_hwnd(hwnd, rect);
                    }
                }
                Win32PopupEffect::EmitConfigured { rect, serial } => {
                    if scale_changed {
                        out.push(BackendEvent::PreferredFractionalScale {
                            id,
                            scale_factor: next_scale,
                        });
                    }
                    out.push(BackendEvent::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        true
    }
}
