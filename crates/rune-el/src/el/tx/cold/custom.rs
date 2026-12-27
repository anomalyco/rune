//! Custom field folding, cleanliness checks, and out-of-line `Vec` append helpers for [`TxCold`].

use super::super::{KeyedWake, KeyedWakeOp, WakeKey};
use super::{TxCold, TxColdCustom, TxColdCustomRef, TxColdLocalRef};

/// Appends `src` onto `dst` in order, swapping buffers in `O(1)` when `dst` is empty and
/// keeping the both-non-empty append out of line so [`TxCold::merge`] stays compact.
#[inline]
pub(super) fn merge_vec<T>(dst: &mut Vec<T>, mut src: Vec<T>) {
    if src.is_empty() {
        return;
    }
    if dst.is_empty() {
        std::mem::swap(dst, &mut src);
        return;
    }
    append_vec_cold(dst, src);
}

#[cold]
#[inline(never)]
fn append_vec_cold<T>(dst: &mut Vec<T>, mut src: Vec<T>) {
    dst.append(&mut src);
}

impl TxCold {
    /// Folds the `custom` requests, in the order a handler's turn made them: a menu opened later
    /// supersedes an earlier action's resolution, a secret cleared before a copy is written, and a
    /// selection only takes its `select_from_change` alongside it.
    pub(super) fn merge_custom(&mut self, one: TxColdCustom) {
        let TxColdCustom {
            keyed_wakes,
            live_growth,
            trace,
            hold_frame,
            field_menu_opened,
            field_menu_resolution,
            popup_menu_opened,
            popup_menu_resolution,
            window_frame,
            paste,
            history_backs,
            clear_secret,
            clear_offer,
            copy,
            copy_image_callback,
            shell,
            quit_consent,
            minimize_order,
            script_fallbacks,
            script_fallback_updates,
            family_feature_updates,
            family_size_adjust_updates,
            select,
            select_from_change,
        } = one;
        for wake in keyed_wakes { self.set_keyed_wake(wake.key, wake.op); }
        for (stack, ink) in live_growth { self.grow_live(stack, ink); }
        if let Some(one) = trace {
            let trace = self.trace.get_or_insert_with(Default::default);
            merge_vec(&mut trace.events, one.events);
            merge_vec(&mut trace.channels, one.channels);
        }
        if let Some(max) = hold_frame {
            self.hold_frame = crate::window::frame_hold::merge_hold_duration(self.hold_frame, max);
        }
        if field_menu_opened {
            self.field_menu_opened = true;
            self.field_menu_resolution = field_menu_resolution;
        } else if field_menu_resolution.is_some() {
            self.field_menu_resolution = field_menu_resolution;
        }
        if popup_menu_opened {
            self.popup_menu_opened = true;
            self.popup_menu_resolution = popup_menu_resolution;
        } else if popup_menu_resolution.is_some() {
            self.popup_menu_resolution = popup_menu_resolution;
        }
        if let Some(request) = window_frame {
            self.window_frame = Some(self.window_frame.unwrap_or_default().merge(request));
        }
        self.paste = self.paste.saturating_add(paste);
        self.history_backs = self.history_backs.saturating_add(history_backs);
        if clear_secret && self.copy.as_ref().is_some_and(crate::ClipboardWrite::is_secret) { self.copy = None; }
        self.clear_secret |= clear_secret;
        if self.copy.as_ref().is_some_and(|c| !c.is_secret() && clear_offer.matches(c.offer_token())) {
            if let Some(old) = self.copy.take() { old.fire_lost(); }
            if let Some(cb) = self.copy_image_callback.take() { self.superseded_copy_images.push(cb); }
        }
        self.clear_offer.merge(clear_offer);
        if copy.is_some() {
            if let Some(old_copy) = self.copy.take() { old_copy.fire_lost(); }
            if let Some(old) = self.copy_image_callback.take() { self.superseded_copy_images.push(old); }
            self.copy = copy;
            self.copy_image_callback = copy_image_callback;
        }
        self.shell = self.shell.max(shell);
        if let Some(next) = quit_consent {
            self.quit_consent = Some(match self.quit_consent {
                Some(prev) => prev.merge(next),
                None => next,
            });
        }
        self.minimize_order = self.minimize_order.max(minimize_order);
        if script_fallbacks.is_some() {
            self.script_fallbacks = script_fallbacks;
            self.script_fallback_updates.clear();
        }
        merge_vec(&mut self.script_fallback_updates, script_fallback_updates);
        merge_vec(&mut self.family_feature_updates, family_feature_updates);
        merge_vec(&mut self.family_size_adjust_updates, family_size_adjust_updates);
        if select.is_some() {
            self.select = select;
            self.select_from_change = select_from_change;
        }
    }

    /// Records the latest keyed wake mutation for `key`, overwriting any earlier request for
    /// the same key in place so repeated calls within a turn do not grow the vector.
    #[doc(hidden)] pub fn set_keyed_wake(&mut self, key: WakeKey, op: KeyedWakeOp) {
        if let Some(entry) = self.keyed_wakes.iter_mut().find(|entry| entry.key == key) {
            entry.op = op;
        } else {
            self.keyed_wakes.push(KeyedWake { key, op });
        }
    }

    /// Lets `stack`'s visible tail grow for this commit, once per stack: asking again only adds
    /// the ink.
    #[doc(hidden)] pub fn grow_live(&mut self, stack: String, ink: bool) {
        if let Some((_, carry)) = self.live_growth.iter_mut().find(|(key, _)| *key == stack) {
            *carry |= ink;
        } else {
            self.live_growth.push((stack, ink));
        }
    }

    pub(super) fn custom_clean(custom: TxColdCustomRef<'_>) -> bool {
        let TxColdCustomRef {
            keyed_wakes, live_growth, trace, hold_frame, field_menu_opened,
            field_menu_resolution, popup_menu_opened, popup_menu_resolution, window_frame,
            paste,
            history_backs,
            clear_secret, clear_offer, copy, copy_image_callback, shell, quit_consent,
            minimize_order, script_fallbacks, script_fallback_updates,
            family_feature_updates, family_size_adjust_updates, select, select_from_change,
        } = custom;
        keyed_wakes.is_empty()
            && live_growth.is_empty()
            && trace.as_ref().is_none_or(|t| t.events.is_empty() && t.channels.is_empty())
            && hold_frame.is_none()
            && !*field_menu_opened
            && field_menu_resolution.is_none()
            && !*popup_menu_opened
            && popup_menu_resolution.is_none()
            && window_frame.is_none()
            && *paste == 0
            && *history_backs == 0
            && !*clear_secret
            && clear_offer.is_empty()
            && copy.is_none()
            && copy_image_callback.is_none()
            && shell.is_none()
            && quit_consent.is_none()
            && minimize_order.is_none()
            && script_fallbacks.is_none()
            && script_fallback_updates.is_empty()
            && family_feature_updates.is_empty()
            && family_size_adjust_updates.is_empty()
            && select.is_none()
            && !*select_from_change
    }

    pub(super) fn local_clean(local: TxColdLocalRef<'_>) -> bool {
        let TxColdLocalRef {
            drop_op_set, drop_desc_set, drag_repeat_after, defer_hover_enter, wheel_route,
            wheel_forward_event, wheel_forward_curve, wheel_forward_keep_handler,
            link_rect, shortcut_activation_token,
            // Read-only context snapshots populated by dispatch / transaction construction.
            app_drag_pointer: _, virtual_selection: _, keymap_snapshot: _,
            input_tag: _, outgoing_input_tag: _,
            retained_only, defer_to_menu, copy_writes,
        } = local;
        drop_op_set.is_none()
            && drop_desc_set.is_none()
            && drag_repeat_after.is_none()
            && defer_hover_enter.is_none()
            && wheel_route.is_none()
            && wheel_forward_event.is_none()
            && wheel_forward_curve.is_none()
            && !*wheel_forward_keep_handler
            && link_rect.is_none()
            && shortcut_activation_token.is_none()
            && !*retained_only
            && !*defer_to_menu
            && *copy_writes == 0
    }
}
