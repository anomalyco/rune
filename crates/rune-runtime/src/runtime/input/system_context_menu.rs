//! Hit-testing, preview-bounds projection, and action dispatch for [`El::system_context_menu`].
//!
//! Used directly by iOS's `UIContextMenuInteraction` host (`platform::ios::view::context_menu`)
//! and exposed on [`Runtime`] so headless tests can exercise hit-testing, menu construction,
//! geometry projection, and action dispatch on every platform without UIKit.

use super::*;
use crate::{PopupEntry, PopupMenu};

/// Resolved [`El::system_context_menu`](crate::El::system_context_menu) target at a point in
/// logical view (or window) coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct SystemContextMenuTarget {
    /// Full tree path of the deepest live, enabled, modal-allowed element declaring
    /// [`El::system_context_menu`](crate::El::system_context_menu).
    pub path: String,
    /// Optional [`El::key`](crate::El::key) of the target element.
    pub key: Option<String>,
    /// Validated [`PopupMenu`] returned by the element's menu builder.
    pub menu: PopupMenu,
    /// Element bounds `[x, y, width, height]` in logical points for the native lifted preview.
    pub rect: [f32; 4],
    /// Maximum resolved corner radius in logical points for the lifted preview's clip path.
    pub corner_radius: f32,
}

fn menu_has_items(menu: &PopupMenu) -> bool {
    menu.entries().iter().any(|entry| match entry {
        PopupEntry::Item(_) => true,
        PopupEntry::Separator => false,
        PopupEntry::Submenu { menu, .. } => menu_has_items(menu),
        _ => false,
    })
}

impl RuntimeCore {
    /// Hit-tests `(x, y)` in logical view points for the deepest live, enabled, modal-allowed
    /// element declaring [`El::system_context_menu`](crate::El::system_context_menu).
    ///
    /// When `window_space` is `true`, `rect` and `corner_radius` are projected into logical window
    /// points (`to_window` + `zoom`), matching UIKit `UIView` coordinates.
    #[doc(hidden)] pub fn system_context_menu_at(
        &self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        window_space: bool,
    ) -> Option<SystemContextMenuTarget> {
        if !x.is_finite() || !y.is_finite() || !self.in_viewport(x, y) || self.is_panicked() {
            return None;
        }
        let id = self.top_hit_id_at(x, y)?;
        let start = *self.tree.node_index.get(&id)?;
        for index in focus::ancestor_indices(&self.tree.nodes, Some(start)) {
            if self.subtree_exiting(index)
                || self.subtree_unmounted(index)
                || !self.allowed(index)
            {
                break;
            }
            if self.node_disabled(index) {
                continue;
            }
            let n = &self.tree.nodes[index];
            let Some(spec) = n
                .handlers
                .get()
                .and_then(|h| h.system_context_menu.as_deref())
            else {
                continue;
            };
            let build = Rc::clone(&spec.build);
            let menu = build(app.states_ref());
            if !menu_has_items(&menu) {
                return None;
            }
            let mut ids = std::collections::HashSet::new();
            if menu.validate(&mut ids).is_err() {
                return None;
            }
            let edges = self
                .node_conservative_screen_rect(index)
                .map(|(r, _)| r)
                .unwrap_or_else(|| self.drawn_edges(index));
            let projected = if window_space {
                self.to_window(edges)
            } else {
                edges
            };
            let rw = projected[2] - projected[0];
            let rh = projected[3] - projected[1];
            if !projected.into_iter().all(f32::is_finite) || rw <= 0.0 || rh <= 0.0 {
                return None;
            }
            let drawn_scale = self.paint.drawn_scale.get(index).copied().unwrap_or(1.0);
            let scale = if window_space {
                drawn_scale * self.zoom()
            } else {
                drawn_scale
            };
            let radii = self
                .scene
                .presented(n.id)
                .map_or_else(|| n.vis.radii(), |p| p.radius.0);
            let max_r = radii.into_iter().fold(0.0f32, f32::max);
            let corner_radius = if max_r.is_finite() && max_r > 0.0 && scale.is_finite() && scale > 0.0 {
                (max_r * scale).min(rw.min(rh) * 0.5)
            } else {
                0.0
            };
            return Some(SystemContextMenuTarget {
                path: n.path.to_string(),
                key: n.key.as_deref().map(str::to_owned),
                menu,
                rect: [projected[0], projected[1], rw, rh],
                corner_radius,
            });
        }
        None
    }

    /// Invokes the [`El::system_context_menu`](crate::El::system_context_menu) action callback on
    /// the live, enabled, modal-allowed element at `path` for `action_id`.
    ///
    /// Returns `true` when the callback ran and committed through [`Tx`], or `false` when the
    /// target is missing, exiting, unmounted, blocked by a modal, disabled, or panicked.
    #[doc(hidden)] pub fn invoke_system_context_menu_action(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        action_id: &str,
    ) -> bool {
        if action_id.is_empty() || self.is_panicked() {
            return false;
        }
        let _loc = self.panic_recovery_enabled().then(|| crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.invoke_system_context_menu_action_inner(app, path, action_id)
        }));
        match result {
            Ok(handled) => handled,
            Err(payload) => {
                if self.panic_recovery_enabled() {
                    self.handle_caught_panic_in(app, crate::PanicPhase::Handler, Some(path), payload);
                    false
                } else {
                    std::panic::resume_unwind(payload);
                }
            }
        }
    }

    fn invoke_system_context_menu_action_inner(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        action_id: &str,
    ) -> bool {
        let Some(idx) = self.live_index(path) else {
            return false;
        };
        if self.subtree_exiting(idx)
            || self.subtree_unmounted(idx)
            || !self.allowed(idx)
            || self.node_disabled(idx)
        {
            return false;
        }
        let Some(on_action) = self.tree.nodes[idx]
            .handlers
            .get()
            .and_then(|h| h.system_context_menu.as_deref())
            .map(|spec| Rc::clone(&spec.on_action))
        else {
            return false;
        };
        let (mut one, stall) = self.begin_update(app);
        on_action(app.states(), action_id, &mut one);
        if self.is_node_local_only(idx) {
            one.local_only = true;
        }
        log_event!(self, "system_context_menu {path} {action_id}");
        let changed = !one.live_only;
        let (_, _) = self.finish_update(app, stall, one, changed, false);
        true
    }
}

impl<S: 'static> Runtime<S> {
    /// Hit-tests `(x, y)` in logical view points for the deepest live, enabled, modal-allowed
    /// element declaring [`El::system_context_menu`](crate::El::system_context_menu).
    #[inline]
    pub fn system_context_menu_at(&self, x: f32, y: f32) -> Option<SystemContextMenuTarget> {
        let (core, app) = self.split();
        core.system_context_menu_at(&app, x, y, false)
    }

    /// Hit-tests `(x, y)` in logical window points (mapping through the active pointer map or
    /// zoom) and projects `rect` and `corner_radius` into logical window points for iOS UIKit.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn system_context_menu_at_window(
        &self,
        x: f32,
        y: f32,
    ) -> Option<SystemContextMenuTarget> {
        let (core, app) = self.split();
        let (vx, vy) = core.map_window_point(&app, x, y)?;
        core.system_context_menu_at(&app, vx, vy, true)
    }

    /// Invokes the [`El::system_context_menu`](crate::El::system_context_menu) action callback on
    /// the live, enabled, modal-allowed element at `path` for `action_id`.
    #[inline]
    pub fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool {
        self.with_scoped_driver(|core, app| {
            core.invoke_system_context_menu_action(app, path, action_id)
        })
    }
}