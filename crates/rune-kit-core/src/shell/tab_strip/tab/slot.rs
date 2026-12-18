//! A tab's status mark and close button, which share one slot.

use rune::{Color, El, el, icon, row};

use super::{DOT, SLOT_END, SlotLook, grounded, hidden, slot_side};
use super::super::layout::{Strip, TabBind};
use super::super::TabItemStatus;
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

/// The status mark and close button, which share one slot: the close button shows in the
/// mark's place while the pointer is on the tab, at once.
pub(super) fn status_slot(look: SlotLook, close_label: Option<String>, st: &Strip, bind: &dyn TabBind, id: &str, k: &Kit) -> Option<El> {
    let SlotLook { status, active, icon_only, hover_overlay, closable, composite, h, width, touch } = look;
    let busy = status == Some(TabItemStatus::Busy);
    let saved = status == Some(TabItemStatus::Saved);
    let in_slot_icon_only = busy || saved;
    // An icon-only tab carries its dots on the avatar; busy and saved take the slot.
    let mark = match status {
        Some(TabItemStatus::Busy) => Some((st.busy)(k)),
        Some(TabItemStatus::Saved) => Some(icon(k.glyph.check, k.text_size(14.0)).key(format!("tab-saved-{id}")).color(k.c.success.fg)),
        Some(s) if !icon_only => {
            let d = k.text_size(DOT);
            Some(el().size(d, d).radius(d / 2.0).fill(dot_color(Some(s), k)))
        }
        _ => None,
    };
    // An icon-only tab that isn't active has no close button, even under the pointer: a press
    // on it selects it (`tab-nav.css`'s `@container (max-width: 44px)`); a busy one keeps
    // spinning over its avatar. A middle click still closes it.
    let close = closable && !(icon_only && !active);
    if mark.is_none() && !close {
        return None;
    }
    // The slot paints the tab under it so a long title never shows through.
    // It's clear unless the pointer or a status is on it, the active tab's too, so a title that
    // runs to the tab's end at rest isn't cut by an empty slot.
    // Under the pointer it's always painted, in the hover's overlay where the tab has none.
    let painted = touch || (status.is_some() && !(icon_only && !in_slot_icon_only));
    let side = slot_side(k);
    let top = (h - side) / 2.0;
    let mut slot = row().key("status").size(side, side).center();
    let ground = |key: &'static str, fill: Color| hidden(el().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(fill).group_opacity(0.0, 1.0));
    if painted {
        slot = grounded(slot, composite, 0.0);
    } else {
        slot = slot.child(ground("ground-base", composite[0]));
        if hover_overlay.is_none() {
            slot = slot.child(ground("ground-rest", composite[1]));
        }
    }
    if let Some(over) = hover_overlay {
        slot = slot.child(ground("ground-hover", over));
    }
    slot = match (icon_only, width) {
        (true, Some(w)) => slot.absolute((w - side) / 2.0, top),
        _ => slot.pin(None, Some(top), Some(SLOT_END), None),
    };
    // An icon-only tab's slot shows only under the pointer, or while it spins or shows Saved.
    if icon_only && !in_slot_icon_only {
        slot = hidden(slot.group_opacity(0.0, 1.0));
    }
    if let Some(m) = mark {
        let keep = icon_only && in_slot_icon_only && !active;
        let m = row().key("status-mark").size(side, side).absolute(0.0, 0.0).center().child(m).a11y_hidden();
        // Without hover the mark stays, beside the close button (`tab-status`'s `inset-inline-end: 20px`).
        slot = slot.child(if touch { m.absolute(4.0 - side, 0.0) } else if close && !keep { hidden(m.group_opacity(1.0, 0.0)) } else { m });
    }
    if close {
        let lock = width.filter(|_| st.horizontal_lock).unwrap_or(0.0);
        let ratio_lock = st.shrink_ratio.filter(|_| st.horizontal_lock);
        let button = bind
            .bind_close_button(
                IconButton::new(st.close_icon.unwrap_or(k.glyph.close))
                    .control_size(ControlSize::Small)
                    .variant(IconButtonVariant::GhostMuted)
                    .label(close_label.unwrap_or_else(|| tab_word(st.words.close, super::super::TabWords::default().close, rune::Label::CloseTab))),
                id.to_owned(),
                lock,
                ratio_lock,
            )
            .build(k);
        // Pointer only unless the strip makes it a Tab stop: the strip's arrows move between tabs,
        // and keyboard focus on the tab shows it without a ring of its own.
        let button = if st.close_tab_stop { button } else { button.focusable(false).no_focus_ring() };
        // Its glyph enters with it, unseen until the pointer comes, so the wrapper lands it at once.
        let close = row().key("close").absolute(0.0, 0.0).instant_changes().child(button);
        slot = slot.child(if touch { close } else { hidden(close.group_opacity(0.0, 1.0)) });
    }
    Some(slot)
}

pub(super) fn dot_color(status: Option<TabItemStatus>, k: &Kit) -> Color {
    match status {
        Some(TabItemStatus::Attention) => k.c.warning.fg,
        Some(TabItemStatus::Failed) => k.c.danger.fg,
        _ => k.c.bg_accent,
    }
}

fn tab_word(word: &'static str, default: &'static str, label: rune::Label<'_>) -> String {
    if word == default {
        rune::labels::label(label)
    } else {
        word.to_owned()
    }
}

pub(super) fn status_words(w: super::super::TabWords, status: TabItemStatus) -> String {
    let defaults = super::super::TabWords::default();
    match status {
        TabItemStatus::Busy => tab_word(w.busy, defaults.busy, rune::Label::Working),
        TabItemStatus::Attention => tab_word(w.attention, defaults.attention, rune::Label::NeedsAttention),
        TabItemStatus::Unread => tab_word(w.unread, defaults.unread, rune::Label::Unread),
        TabItemStatus::Failed => tab_word(w.failed, defaults.failed, rune::Label::Failed),
        TabItemStatus::Saved => tab_word(w.saved, defaults.saved, rune::Label::Saved),
    }
}
