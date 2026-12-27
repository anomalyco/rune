//! Row rendering, indicator chrome, shortcut keybind chips, and submenu/press wiring for
//! [`super::MenuItem`].

use std::rc::Rc;
use std::time::Duration;

use rune::{
    BoolHandler, Color, Direction, El, Key, KeyHandler, Spring, TextStyle, TxHandler, col, el,
    icon, row, spacer, text,
};

use super::MenuItem;
use super::super::Menu;
use super::super::access_key::access_key_text;
use super::super::state::{MenuCloser, run_item_select};
use super::super::wiring::{
    Closers, MenuStyle, RowHover, SUBMENU_HOVER_DELAY, SUBMENU_SWITCH_DELAY, close_other_submenus,
    plain, submenu_arrows,
};
use super::super::super::popover::anchored;
use crate::{Keybind, Kit, State, headless};

/// Width and height of each trailing accessory column (check/radio indicator or submenu chevron).
const TRAILING_SLOT: f32 = 16.0;

/// Diameter of a checked radio item's indicator dot in logical points (centred in the 16 pt slot).
const RADIO_DOT: f32 = 6.0;

fn build_indicator(k: &Kit, slot: f32, radio: bool, on: bool, check_ink: Color) -> El {
    let mark = if radio {
        let dot = k.text_size(RADIO_DOT);
        el().key("radio-dot")
            .size(dot, dot)
            .radius(dot * 0.5)
            .fill(check_ink)
            .opacity(if on { 1.0 } else { 0.0 })
    } else {
        icon(k.glyph.check_small, k.text_size(14.0))
            .color(check_ink)
            .opacity(if on { 1.0 } else { 0.0 })
    };
    el().key("indicator").size(slot, slot).center().child(mark).a11y_hidden()
}

fn parse_shortcut_keycaps(s: &str) -> Vec<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(sc) = trimmed.parse::<rune::Shortcut>() {
        return sc.menu_keycaps();
    }
    if trimmed.contains('+') && trimmed != "+" {
        let parts: Vec<String> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    let mut caps = Vec::new();
    let mut rest = trimmed;
    while let Some(ch) = rest.chars().next() {
        if matches!(ch, '⌃' | '⌥' | '⇧' | '⌘') {
            caps.push(ch.to_string());
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    if !rest.is_empty() {
        caps.push(rest.to_owned());
    }
    caps
}

impl MenuItem {
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn build(
        mut self,
        k: &Kit,
        style: MenuStyle,
        menu_key: &str,
        index: usize,
        row_hover: Option<RowHover>,
        tree: &Closers,
        menu_closer: Option<&MenuCloser>,
        layer: &mut Vec<El>,
    ) -> El {
        let MenuStyle { standard, look, leading_check, trailing_slots, show_cues } = style;
        let key = self.key.take().unwrap_or_else(|| format!("{menu_key}-item{index}"));
        let a11y_name = self.a11y_label.take().unwrap_or_else(|| self.label.clone());
        let c = &k.c;
        let mm = k.menu_metrics();
        let row_m = k.popup_row_metrics();
        let check_ink = look
            .check_color
            .or(mm.check_color)
            .unwrap_or(if standard { c.std_icon } else { c.icon_base });
        let selected_fill = look.selected_fill.or(mm.selected_fill).unwrap_or(c.pressed);
        let hard_disabled = self.state == State::Disabled;
        let aria_disabled = !hard_disabled && self.aria_disabled;
        let inactive = hard_disabled || aria_disabled;
        let highlighted = self.state == State::Hover || self.sub.as_ref().is_some_and(|s| s.1);
        let hover = if standard { c.surface_raised_hover } else { c.hover };
        let (font, ink) = if standard {
            (k.ty.text_small_medium, if inactive { c.text_weak } else { c.text_strong })
        } else {
            (k.ty.ui_compact, c.text_base)
        };
        let danger = self.danger && !inactive;
        let ink = if danger { c.danger.fg } else { ink };
        // The item's label, shortcut, badge and check say what this row shows. Content sizes to
        // its intrinsic width (no `grow(1.0)`, whose zero flex-basis would leave the menu at its
        // minimum width) while still shrinking when the surface clamps to a narrow window.
        let mut content = row().key("content").shrink().min_w(0.0).gap(8.0).center_y().a11y_hidden();
        if let Some(l) = self.lead.take() {
            content = content.child(l);
        }
        if let Some(i) = self.icon {
            content = content.child(icon(i, k.text_size(14.0)).key("icon").color(if danger {
                c.danger.fg
            } else if standard {
                c.std_icon
            } else {
                c.icon_base
            }));
        }
        let base = row()
            .radius(if standard { k.radius.sm } else { row_m.radius })
            .gap(8.0)
            .center_y();
        let mut h_item = headless::MenuItem::new(&key, a11y_name.as_str())
            .disabled(hard_disabled)
            .aria_disabled(aria_disabled)
            .visual(base);
        if let Some(on) = self.checked {
            h_item = if self.radio { h_item.radio(on) } else { h_item.checked(on) };
        }
        let a11y_shortcut = self
            .shortcut
            .clone()
            .or_else(|| self.shortcut_keybind.as_ref().map(Keybind::aria_keyshortcuts));
        if let Some(s) = a11y_shortcut.as_deref() {
            h_item = h_item.shortcut(s);
        }
        if let Some(h) = self.help.take() {
            h_item = h_item.help(h);
        }
        {
            let a11y_desc = self.a11y_description.as_deref().or(self.description.as_deref());
            let mut desc_parts = [a11y_desc, self.display_shortcut.as_deref(), self.badge.as_deref()]
                .into_iter()
                .flatten();
            if let Some(first) = desc_parts.next() {
                if let Some(second) = desc_parts.next() {
                    let mut joined = String::from(first);
                    joined.push_str(", ");
                    joined.push_str(second);
                    for rest in desc_parts {
                        joined.push_str(", ");
                        joined.push_str(rest);
                    }
                    h_item = h_item.description(joined);
                } else {
                    h_item = h_item.description(first);
                }
            }
        }
        if let Some((_, open)) = &self.sub {
            h_item = h_item.expanded(*open);
        }
        let has_description = self.description.is_some();
        let mut label = access_key_text(std::mem::take(&mut self.label), self.access_key, show_cues, font, ink, !self.wrap);
        if self.wrap {
            label = label.wrap().shrink().min_w(0.0);
        }
        content = match self.description.take() {
            Some(d) => {
                let (font, ink) = if standard { (k.ty.text_xsmall, c.text_weak) } else { (k.ty.small, c.text_faint) };
                let desc = text(d).key("description").font(font).color(ink);
                let desc = if self.wrap { desc.wrap().shrink().min_w(0.0) } else { desc.truncate() };
                content.child(col().key("text").shrink().min_w(0.0).gap(2.0).child(label).child(desc))
            }
            None => content.child(label),
        };
        // A popup opens on its checked item (NSPopUpButton).
        let mut e = h_item.build_menu_item(key.clone(), self.checked == Some(true));
        let multiline = has_description || self.wrap;
        e = match (standard, multiline) {
            (true, _) => {
                let r = e.px(8.0).py(4.0);
                if k.touch_controls() { r.min_h(crate::tokens::metrics::TOUCH_TARGET_MIN) } else { r }
            }
            (false, false) => e.h(row_m.height).pl(12.0).pr(6.0),
            (false, true) => e.min_h(row_m.height).py(6.0).pl(12.0).pr(6.0),
        };
        if highlighted {
            // Lands at once, as the pointer's highlight it takes over from when a submenu opens
            // under the pointer: a spring would start it from transparent, and the row would
            // blink off and fade back in.
            let fill = if self.selected { crate::over(hover, selected_fill) } else { hover };
            e = e.fill(fill).motion(Spring::NONE);
        } else {
            if self.selected {
                e = e.fill(selected_fill);
            }
            if !hard_disabled {
                // One highlight for pointer and keys, landing at once like NSMenu's.
                e = e.focus_highlight(hover);
            }
        }
        let has_trailing_check = !leading_check && self.checked.is_some();
        let has_sub = self.sub.is_some();
        let has_shortcut = self.display_shortcut.is_some() || self.shortcut.is_some() || self.shortcut_keybind.is_some();
        let slot = k.text_size(TRAILING_SLOT);
        if leading_check {
            if let Some(on) = self.checked {
                e = e.child(build_indicator(k, slot, self.radio, on, check_ink));
            } else {
                e = e.child(el().key("indicator-slot").size(slot, slot).a11y_hidden());
            }
        }
        e = e.child(content);
        if has_shortcut || self.badge.is_some() || has_trailing_check || has_sub || trailing_slots > 0 {
            e = e.child(spacer().a11y_hidden());
        }
        if let Some(s) = self.display_shortcut.take() {
            let st = TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium };
            e = e.child(text(s).key("shortcut").font(st).color(c.text_faint).dir(Direction::Ltr).a11y_hidden());
        } else if let Some(kb) = self.shortcut_keybind.take() {
            e = e.child(kb.build(k).key("shortcut").a11y_hidden());
        } else if let Some(s) = self.shortcut.take() {
            if look.keybind_shortcuts.unwrap_or(false) {
                let caps = self.auto_keycaps.take().unwrap_or_else(|| parse_shortcut_keycaps(&s));
                e = e.child(Keybind::new(&caps).build(k).key("shortcut").a11y_hidden());
            } else {
                let st = TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium };
                e = e.child(text(s).key("shortcut").font(st).color(c.text_faint).dir(Direction::Ltr).a11y_hidden());
            }
        }
        if let Some(b) = self.badge.take() {
            e = e.child(
                row()
                    .a11y_hidden()
                    .key("badge")
                    .h(k.text_size(16.0))
                    .px(4.0)
                    .center()
                    .radius(2.0)
                    .fill(c.layer_02)
                    .border(0.5, c.border_base)
                    .child(text(b).font(TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium }).color(c.text_muted)),
            );
        }
        if !leading_check {
            if let Some(on) = self.checked {
                e = e.child(build_indicator(k, slot, self.radio, on, check_ink));
            } else if trailing_slots >= 2 {
                e = e.child(el().key("indicator-slot").size(slot, slot).a11y_hidden());
            }
        }
        let sub_open = self.sub.as_ref().is_some_and(|s| s.1);
        let toggle = self.sub.as_ref().and(self.sub_toggle.clone()).filter(|_| !inactive);
        let siblings = toggle.as_ref().and_then(|_| row_hover.as_ref().map(|h| (h.index, h.close.clone())));
        if let Some(set) = &toggle {
            let set = set.clone();
            let sub_menu = [key.as_str(), "-sub-menu"].concat();
            let siblings = siblings.clone();
            e = e.chain_on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                if !plain(ev)
                    || !(ev.key == submenu_arrows(tx).0
                        || ev.key == Key::Enter
                        || matches!(&ev.key, Key::Text(t) if t == " "))
                {
                    return false;
                }
                if let Some((index, closers)) = &siblings {
                    close_other_submenus(closers, *index, s.reborrow(), tx);
                }
                // Its first focusable item (APG menu: the submenu opens with focus inside).
                // Request default focus first so `on_submenu_tx` can override it if desired.
                tx.focus_when_shown(sub_menu.clone(), true);
                if !sub_open {
                    set.call(s, true, tx);
                }
                true
            }));
        }
        let has_row_hover = row_hover.is_some();
        if let Some(h) = row_hover {
            // A disabled row still closes an open sibling submenu; it just opens nothing.
            // Keep the handler attached on every row (matching Menubar) so opening a submenu via
            // keyboard while the pointer rests on a sibling does not fire a spurious enter, and
            // skip full-view commits whenever no submenu opens or closes.
            let own = toggle.as_ref().filter(|_| !sub_open).cloned();
            let RowHover { index, close: closers, menu_key: aim_menu_key, aim } = h;
            let has_other_open = closers.iter().any(|(i, _, _)| *i != index);
            let enter_delay = if has_other_open { SUBMENU_SWITCH_DELAY } else { SUBMENU_HOVER_DELAY };
            e = e
                .hover_delays(enter_delay, Duration::ZERO)
                .on_hover_change_handler(BoolHandler::from_erased(move |mut s, inside, tx| {
                    if !inside {
                        tx.live_only();
                        return;
                    }
                    let now = tx.clock();
                    let defer = closers
                        .iter()
                        .filter(|(i, _, _)| *i != index)
                        .filter_map(|(_, sub_key, _)| {
                            aim.borrow_mut().remaining_grace(&aim_menu_key, sub_key, now)
                        })
                        .max();
                    if let Some(delay) = defer {
                        tx.defer_hover_enter(delay);
                        tx.live_only();
                        return;
                    }
                    let mut changed = close_other_submenus(&closers, index, s.reborrow(), tx);
                    if let Some(open) = &own {
                        open.call(s, true, tx);
                        changed = true;
                    }
                    if !changed {
                        tx.live_only();
                    }
                }));
        }
        if let Some((entries, open)) = self.sub.take() {
            // It points where the submenu opens: left, right to left (`menu.css`).
            let chevron = icon(k.glyph.caret_right, k.text_size(TRAILING_SLOT)).key("chevron").a11y_hidden().mirror_in_rtl().color(if standard {
                c.std_icon
            } else {
                c.text_faint
            });
            e = e.child(el().size(k.text_size(TRAILING_SLOT), k.text_size(TRAILING_SLOT)).center().child(chevron).a11y_hidden());
            if open && !inactive {
                let min_width = if self.sub_min_width.is_finite() { self.sub_min_width.max(0.0) } else { 0.0 };
                let label = (!a11y_name.trim().is_empty()).then_some(a11y_name);
                let sub = Menu { key: [key.as_str(), "-sub"].concat(), label, entries, standard, min_width: Some(min_width), look, show_access_keys: Some(show_cues), ..Menu::new("") };
                let mut deeper = Vec::new();
                let mut surface = sub.surface_inner(k, tree, &mut deeper, Some(menu_key), menu_closer);
                if let Some(set) = &toggle {
                    let (set, row_key) = (set.clone(), key.clone());
                    surface = surface.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                        if !plain(ev) || !(ev.key == submenu_arrows(tx).1 || ev.key == Key::Escape) {
                            return false;
                        }
                        tx.focus(row_key.clone(), true);
                        set.call(s, false, tx);
                        true
                    }));
                }
                layer.push(anchored(k, surface, &key, self.sub_placement, self.sub_gutter));
                layer.extend(deeper);
            }
        } else if trailing_slots >= 2 {
            e = e.child(el().key("chevron-slot").size(slot, slot).a11y_hidden());
        } else if trailing_slots == 1 && !has_trailing_check {
            e = e.child(el().key("trailing-slot").size(slot, slot).a11y_hidden());
        }
        let user_hover: Option<Rc<[BoolHandler]>> =
            (!inactive && !self.hovers.is_empty()).then(|| std::mem::take(&mut self.hovers).into());
        let hover_wrap_key = user_hover
            .as_ref()
            .filter(|_| has_row_hover)
            .map(|_| [key.as_str(), "-hover"].concat());
        let mut e = k.disabled_dim(e, inactive && !standard);
        if user_hover.is_some() {
            e = e.hit();
        }
        let auto_close = !has_sub && self.close_on_pick;
        let closer = auto_close.then_some(menu_closer).flatten().cloned();
        if !inactive && (!self.selects.is_empty() || closer.is_some()) {
            let closes_subs_and_cues =
                self.close_on_pick && (closer.is_some() || self.checked.is_none());
            let closers: Closers = if closes_subs_and_cues { tree.clone() } else { Rc::new([]) };
            let calls: Rc<[TxHandler]> = std::mem::take(&mut self.selects).into();
            e = e.on_press(TxHandler::from_erased(move |s, tx| {
                run_item_select(s, tx, &closers, closer.as_ref(), closes_subs_and_cues, &calls);
            }));
        } else if let Some(set) = toggle {
            let row_key = key;
            let sub_menu = [row_key.as_str(), "-sub-menu"].concat();
            e = e.on_press(TxHandler::from_erased(move |mut s, tx| {
                if tx.press_point().is_some() {
                    // Pointer click or touch tap: open immediately without moving focus off
                    // the row; pressing an already-open submenu row keeps it open.
                    let mut changed = match &siblings {
                        Some((index, closers)) => {
                            close_other_submenus(closers, *index, s.reborrow(), tx)
                        }
                        None => false,
                    };
                    if !sub_open {
                        set.call(s, true, tx);
                        changed = true;
                    }
                    if !changed {
                        tx.live_only();
                    }
                } else if sub_open {
                    // Assistive Collapse (or re-activating an open submenu row from assistive
                    // technology): close and return focus to the row.
                    tx.focus(row_key.clone(), true);
                    set.call(s, false, tx);
                } else {
                    // Assistive Click (`AXPress`) / Expand (or non-pointer activation
                    // fallback): open immediately and move focus to the submenu's first item.
                    if let Some((index, closers)) = &siblings {
                        close_other_submenus(closers, *index, s.reborrow(), tx);
                    }
                    tx.focus_when_shown(sub_menu.clone(), true);
                    set.call(s, true, tx);
                }
            }));
        }
        if let Some(calls) = user_hover {
            let cb = BoolHandler::from_erased(move |mut s, inside, tx| {
                for call in calls.iter() {
                    call.call(s.reborrow(), inside, tx);
                }
            });
            e = match hover_wrap_key {
                Some(wrap_key) => {
                    col().key(wrap_key).items_stretch().child(e).on_hover_change_handler(cb)
                }
                None => e.on_hover_change_handler(cb),
            };
        }
        e
    }
}