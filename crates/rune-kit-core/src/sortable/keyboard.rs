//! Keyboard reorder and cancel transitions for [`SortableState`].

use rune::machine::Effects;
use rune::{Key, KeyEvent};

use super::announce::{
    format_cancel_announcement, format_direct_move_announcement, format_drop_announcement, format_kept_announcement,
    format_move_preview_announcement,
};
use super::labels::LabelsFn;
use super::layout::{KeyboardStep, SortableLayout, reveal_for_target, step_keyboard_target_allowed};
use super::machine::SortableState;
use super::types::{
    ReleaseGuard, SortableEffect, SortableKeyboardMode, SortableMove, SortablePhase, SortableReveal, SortableTarget,
};

impl SortableState {
    pub(super) fn step_keyboard_move(
        &mut self,
        step: KeyboardStep,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
        allowed_groups: Option<&[bool]>,
    ) -> Effects<SortableEffect> {
        let SortablePhase::KeyboardLifted { item_label, from_group, from_index, target, .. } = &mut self.phase else {
            return Effects::none();
        };
        let Some(next) =
            step_keyboard_target_allowed(layout, from_group.as_deref(), *from_index, target, step, allowed_groups)
        else {
            return Effects::none();
        };
        if next == *target {
            return Effects::none();
        }
        self.target_noop = next.group == *from_group && next.index == *from_index;
        *target = next.clone();
        let msg = format_move_preview_announcement(item_label, &next, layout, from_group.as_deref(), labels);
        self.set_announcement(&msg);
        let mut effects = Effects::one(SortableEffect::Announce(msg));
        if let Some(reveal) = reveal_for_target(&next, layout) {
            effects.push(SortableEffect::ScrollIntoView(reveal));
        }
        effects
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_keyboard_direct(
        &mut self,
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        step: KeyboardStep,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
        allowed_groups: Option<&[bool]>,
    ) -> Effects<SortableEffect> {
        let current = SortableTarget { group: group.clone(), index, gap: index, on_header: false };
        let Some(next) =
            step_keyboard_target_allowed(layout, group.as_deref(), index, &current, step, allowed_groups)
        else {
            return Effects::none();
        };
        let mv = SortableMove {
            item_id,
            from_group: group.clone(),
            from_index: index,
            to_group: next.group.clone(),
            to_index: next.index,
        };
        if mv.is_noop() {
            return Effects::none();
        }
        self.reset_drag_tracking();
        self.phase = SortablePhase::Idle;
        let msg = format_direct_move_announcement(&item_label, &next, layout, group.as_deref(), labels);
        self.commit_move(mv, msg)
    }

    pub(super) fn step_keyboard_commit(
        &mut self,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
        allowed_groups: Option<&[bool]>,
    ) -> Effects<SortableEffect> {
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::KeyboardLifted { item_id, item_label, from_group, from_index, target } = prev else {
            return Effects::none();
        };
        let mv = SortableMove {
            item_id,
            from_group: from_group.clone(),
            from_index,
            to_group: target.group.clone(),
            to_index: target.index,
        };
        if mv.is_noop() {
            let msg = format_kept_announcement(&item_label, &target, layout, from_group.as_deref(), labels);
            self.set_announcement(&msg);
            return Effects::one(SortableEffect::Announce(msg));
        }
        let target_allowed = allowed_groups.is_none_or(|mask| {
            layout
                .groups
                .iter()
                .position(|g| g.id == target.group)
                .is_some_and(|idx| mask.get(idx).copied().unwrap_or(false))
        });
        if !target_allowed {
            let msg = format_cancel_announcement(&item_label, labels);
            self.set_announcement(&msg);
            return Effects::one(SortableEffect::Announce(msg));
        }
        let msg = format_drop_announcement(&item_label, &target, layout, from_group.as_deref(), labels);
        self.commit_move(mv, msg)
    }

    /// Announces `msg`, commits `mv`, then focuses and reveals the moved item.
    fn commit_move(&mut self, mv: SortableMove, msg: String) -> Effects<SortableEffect> {
        self.set_announcement(&msg);
        let item_id = mv.item_id.clone();
        let mut effects = Effects::one(SortableEffect::Commit(mv));
        effects.push(SortableEffect::Focus(item_id.clone()));
        effects.push(SortableEffect::ScrollIntoView(SortableReveal::Item(item_id)));
        effects.push(SortableEffect::Announce(msg));
        effects
    }

    pub(super) fn step_cancel(&mut self, labels: Option<&LabelsFn>) -> Effects<SortableEffect> {
        self.guard = ReleaseGuard::default();
        self.reset_drag_tracking();
        match std::mem::replace(&mut self.phase, SortablePhase::Idle) {
            SortablePhase::KeyboardLifted { item_label, .. } => {
                let msg = format_cancel_announcement(&item_label, labels);
                self.set_announcement(&msg);
                Effects::one(SortableEffect::Announce(msg))
            }
            SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. } | SortablePhase::Idle => {
                Effects::none()
            }
        }
    }
}

pub(crate) enum LiftedKey {
    Step(KeyboardStep),
    PageUp,
    PageDown,
    Commit,
    Cancel,
}

pub(crate) fn decode_lifted_key(ev: &KeyEvent, key_repeat: bool) -> Option<LiftedKey> {
    decode_lifted_key_axis(ev, key_repeat, false)
}

pub(crate) fn decode_lifted_key_axis(ev: &KeyEvent, key_repeat: bool, horizontal: bool) -> Option<LiftedKey> {
    let no_cmd_ctrl = !ev.mods.cmd && !ev.mods.ctrl;
    let is_activate = ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t == " ");
    match &ev.key {
        Key::Left if horizontal && no_cmd_ctrl => Some(LiftedKey::Step(KeyboardStep::Up)),
        Key::Right if horizontal && no_cmd_ctrl => Some(LiftedKey::Step(KeyboardStep::Down)),
        Key::Up if !horizontal && no_cmd_ctrl => Some(LiftedKey::Step(KeyboardStep::Up)),
        Key::Down if !horizontal && no_cmd_ctrl => Some(LiftedKey::Step(KeyboardStep::Down)),
        Key::PageUp if no_cmd_ctrl => Some(LiftedKey::PageUp),
        Key::PageDown if no_cmd_ctrl => Some(LiftedKey::PageDown),
        Key::Home => Some(LiftedKey::Step(KeyboardStep::Start)),
        Key::End => Some(LiftedKey::Step(KeyboardStep::End)),
        Key::Escape => Some(LiftedKey::Cancel),
        _ if is_activate && !key_repeat => Some(LiftedKey::Commit),
        _ => None,
    }
}

pub(crate) fn alt_arrow_step(ev: &KeyEvent) -> Option<KeyboardStep> {
    let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl;
    match ev.key {
        Key::Up if alt_only => Some(KeyboardStep::Up),
        Key::Down if alt_only => Some(KeyboardStep::Down),
        _ => None,
    }
}

pub(crate) fn direct_arrow_step(ev: &KeyEvent, mode: SortableKeyboardMode, self_focused: bool) -> Option<KeyboardStep> {
    direct_arrow_step_axis(ev, mode, self_focused, false)
}

pub(crate) fn direct_arrow_step_axis(ev: &KeyEvent, mode: SortableKeyboardMode, self_focused: bool, horizontal: bool) -> Option<KeyboardStep> {
    if horizontal {
        let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl;
        let bare = !ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.shift && !ev.mods.logo;
        if alt_only || (mode == SortableKeyboardMode::DirectArrows && self_focused && bare) {
            return match ev.key {
                Key::Left => Some(KeyboardStep::Up),
                Key::Right => Some(KeyboardStep::Down),
                _ => None,
            };
        }
        return None;
    }
    if let Some(step) = alt_arrow_step(ev) {
        return Some(step);
    }
    let bare = !ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.shift && !ev.mods.logo;
    if mode == SortableKeyboardMode::DirectArrows && self_focused && bare {
        return match ev.key {
            Key::Up => Some(KeyboardStep::Up),
            Key::Down => Some(KeyboardStep::Down),
            _ => None,
        };
    }
    None
}

pub(crate) fn is_lift_trigger(ev: &KeyEvent, mode: SortableKeyboardMode, key_repeat: bool) -> bool {
    mode == SortableKeyboardMode::Standard
        && !key_repeat
        && !ev.mods.alt
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.shift
        && (ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t == " "))
}
