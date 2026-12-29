//! Shared-window peer awareness and menu focus routing for [`super::TypedWindowApp`].

use super::TypedWindowApp;

impl<S: 'static> TypedWindowApp<S> {
    pub(super) fn has_live_shared_peers_impl(&self) -> bool {
        let Some(defaults) = &self.shared_defaults else { return false };
        defaults.owner_app_id == self.shared.core.id() && defaults.has_live_peers()
    }

    pub(super) fn set_menu_focus_impl(&self, focused: bool) {
        if !focused {
            self.clear_menu_focus_impl();
            return;
        }
        let Some(defaults) = &self.shared_defaults else {
            self.shared.set_focused_menu_target(None);
            return;
        };
        if defaults.owner_app_id != self.shared.core.id()
            && let Some(owner) = defaults.owner_shared_weak::<S>().and_then(|weak| weak.upgrade())
        {
            owner.set_focused_menu_target(Some(&self.shared));
        } else {
            self.shared.set_focused_menu_target(None);
        }
    }

    pub(super) fn clear_menu_focus_impl(&self) {
        let Some(defaults) = &self.shared_defaults else { return };
        if defaults.owner_app_id != self.shared.core.id()
            && let Some(owner) = defaults.owner_shared_weak::<S>().and_then(|weak| weak.upgrade())
        {
            owner.clear_focused_menu_target_if(&self.shared);
        }
    }
}
