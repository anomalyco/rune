//! Keyboard bindings, toggle chord (`⌃⌥⌘K` on macOS, `Ctrl+Alt+Shift+K` elsewhere), and panel key
//! navigation for [`Knobs`].

#[cfg(feature = "panel")]
use rune::Key;
use rune::KeyEvent;

#[cfg(feature = "panel")]
use crate::menu;
use crate::{Group, Knobs};

const TOGGLE_MAC: rune::Chord = rune::Chord::new(rune::ChordKey::Char('k'))
    .with(rune::ChordMod::Ctrl)
    .with(rune::ChordMod::Alt)
    .with(rune::ChordMod::Primary);
const TOGGLE_OTHER: rune::Chord = rune::Chord::new(rune::ChordKey::Char('k'))
    .with(rune::ChordMod::Primary)
    .with(rune::ChordMod::Alt)
    .with(rune::ChordMod::Shift);
const PREV_GROUP_MAC: rune::Chord = rune::Chord::new(rune::ChordKey::Char('['))
    .with(rune::ChordMod::Ctrl)
    .with(rune::ChordMod::Alt);
const PREV_GROUP_OTHER: rune::Chord = rune::Chord::new(rune::ChordKey::Char('['))
    .with(rune::ChordMod::Primary)
    .with(rune::ChordMod::Alt)
    .with(rune::ChordMod::Shift);
const NEXT_GROUP_MAC: rune::Chord = rune::Chord::new(rune::ChordKey::Char(']'))
    .with(rune::ChordMod::Ctrl)
    .with(rune::ChordMod::Alt);
const NEXT_GROUP_OTHER: rune::Chord = rune::Chord::new(rune::ChordKey::Char(']'))
    .with(rune::ChordMod::Primary)
    .with(rune::ChordMod::Alt)
    .with(rune::ChordMod::Shift);

/// Default keybind that toggles the knobs panel: `⌃⌥⌘K` on macOS (`ctrl+alt+mod+k`),
/// `Ctrl+Alt+Shift+K` on Windows and Linux.
pub fn keybind() -> rune::Keybind {
    rune::Keybind::from(TOGGLE_MAC)
        .on_chords(rune::KeyPlatform::Windows, &[TOGGLE_OTHER])
        .on_chords(rune::KeyPlatform::Linux, &[TOGGLE_OTHER])
}

/// Default keybind that steps to the previous group while the panel is open: `⌃⌥[` on macOS,
/// `Ctrl+Alt+Shift+[` on Windows and Linux.
pub fn prev_group_keybind() -> rune::Keybind {
    rune::Keybind::from(PREV_GROUP_MAC)
        .on_chords(rune::KeyPlatform::Windows, &[PREV_GROUP_OTHER])
        .on_chords(rune::KeyPlatform::Linux, &[PREV_GROUP_OTHER])
}

/// Default keybind that steps to the next group while the panel is open: `⌃⌥]` on macOS,
/// `Ctrl+Alt+Shift+]` on Windows and Linux.
pub fn next_group_keybind() -> rune::Keybind {
    rune::Keybind::from(NEXT_GROUP_MAC)
        .on_chords(rune::KeyPlatform::Windows, &[NEXT_GROUP_OTHER])
        .on_chords(rune::KeyPlatform::Linux, &[NEXT_GROUP_OTHER])
}

#[cfg(feature = "panel")]
pub(crate) fn group_step_chord(ev: &KeyEvent, tx: Option<&rune::Tx>) -> Option<bool> {
    if tx.is_some_and(|tx| tx.key_modifier_state().alt_graph()) {
        return None;
    }
    let (prev, next) = match tx {
        Some(tx) => (
            prev_group_keybind().matches_tx(ev, tx),
            next_group_keybind().matches_tx(ev, tx),
        ),
        None => (
            prev_group_keybind().matches(ev),
            next_group_keybind().matches(ev),
        ),
    };
    if prev {
        Some(true)
    } else if next {
        Some(false)
    } else {
        None
    }
}

#[cfg(feature = "panel")]
fn plain_escape(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape && !(ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.shift)
}

/// ⌃⌥⌘K (`Ctrl+Alt+Shift+K` on Windows and Linux) toggles the layer, and Esc closes an open
/// popover menu or the layer. Returns true when it took the key.
///
/// Use [`key_groups`] instead in `AppSpec::on_key` when you also want `⌃⌥[` / `⌃⌥]`
/// (`Ctrl+Alt+Shift+[` / `Ctrl+Alt+Shift+]` on Windows and Linux) to switch groups while the panel
/// is open, with slide motion applied only to panel open/close.
#[cfg(feature = "panel")]
pub fn key(k: &mut Knobs, ev: &KeyEvent) -> bool {
    if keybind().matches(ev) {
        k.toggle();
        return true;
    }
    if plain_escape(ev) && k.open && !k.is_composing() {
        if k.menu_open() {
            k.close_menu();
        } else {
            k.close();
        }
        return true;
    }
    false
}

/// Without the `panel` feature, handles no keys and returns `false`.
#[cfg(not(feature = "panel"))]
pub fn key(_k: &mut Knobs, _ev: &KeyEvent) -> bool {
    false
}

/// Like [`key`], using layout-aware [`rune::Keybind::matches_tx`] (rejecting `AltGr`), applying
/// `tx.motion(k.slide())` on panel open/close and `tx.instant()` on menu dismissal or `⌃⌥[` / `⌃⌥]`
/// (`Ctrl+Alt+Shift+[` / `Ctrl+Alt+Shift+]` on Windows and Linux) group cycling while open.
#[cfg(feature = "panel")]
pub fn key_groups(k: &mut Knobs, groups: &[Group], ev: &KeyEvent, tx: &mut rune::Tx) -> bool {
    if !tx.key_modifier_state().alt_graph() && keybind().matches_tx(ev, tx) {
        k.toggle();
        tx.motion(k.slide());
        return true;
    }
    if plain_escape(ev) && k.open && !k.is_composing() {
        if k.menu_open() {
            k.close_menu();
            tx.instant();
        } else {
            k.close();
            tx.motion(k.slide());
        }
        return true;
    }
    if k.open
        && groups.len() > 1
        && !k.is_composing()
        && let Some(back) = group_step_chord(ev, Some(tx))
        && k.step_group(groups, back)
    {
        tx.instant();
        return true;
    }
    false
}

/// Without the `panel` feature, handles no keys and returns `false`.
#[cfg(not(feature = "panel"))]
pub fn key_groups(_k: &mut Knobs, _groups: &[Group], _ev: &KeyEvent, _tx: &mut rune::Tx) -> bool {
    false
}

/// [`Knobs::panel_key`] as the keys of a playground story's side column, for
/// `rune::Story::side_keys` beside [`crate::inline`]: ↑ ↓ pick a knob, ← → step it (⇧ for 10×),
/// Enter or Space opens a choice knob's dropdown, and `[` and `]` switch groups. It leaves Esc,
/// Tab and 1–9 to the playground unless a knobs dropdown is open.
#[cfg(feature = "panel")]
pub fn side_key<S: 'static>(
    groups: &'static [Group],
    lens: fn(&mut S) -> &mut Knobs,
) -> impl Fn(&mut S, &KeyEvent, &mut rune::Tx) -> bool + 'static {
    move |s, ev, tx| side_key_inner(lens(s), groups, ev, tx)
}

/// Without the `panel` feature, handles no keys and returns `false`.
#[cfg(not(feature = "panel"))]
pub fn side_key<S: 'static>(
    _groups: &'static [Group],
    _lens: fn(&mut S) -> &mut Knobs,
) -> impl Fn(&mut S, &KeyEvent, &mut rune::Tx) -> bool + 'static {
    |_, _, _| false
}

#[cfg(feature = "panel")]
#[inline(never)]
fn side_key_inner(k: &mut Knobs, groups: &'static [Group], ev: &KeyEvent, tx: &mut rune::Tx) -> bool {
    k.prune_menu(groups, groups.len() > 1, None);
    if k.menu_open() {
        return k.handle_menu_key(groups, ev, tx);
    }
    if matches!(ev.key, Key::Escape | Key::Tab) {
        return false;
    }
    if !ev.mods.cmd
        && !ev.mods.alt
        && !ev.mods.ctrl
        && matches!(&ev.key, Key::Text(t) if t.len() == 1 && matches!(t.as_bytes()[0], b'1'..=b'9'))
    {
        return false;
    }
    let ret = tx.focused().filter(|_| !tx.text_focused()).map(str::to_owned);
    let taken = k.panel_key_with_focus(groups, ev, ret.as_deref(), Some(tx));
    if taken {
        tx.instant();
    }
    taken
}

impl Knobs {
    /// Steps to the previous (`back == true`) or next (`back == false`) group in `groups`,
    /// wrapping around. Exits region-picking mode and closes any open menu.
    pub fn step_group(&mut self, groups: &[Group], back: bool) -> bool {
        if groups.is_empty() {
            return false;
        }
        if groups.len() == 1 {
            if self.picking || self.group.as_deref() != Some(groups[0].name) {
                self.pick(groups[0].name);
                return true;
            }
            return false;
        }
        let cur = self
            .group
            .as_deref()
            .and_then(|name| groups.iter().position(|x| x.name == name))
            .unwrap_or(0) as i32;
        let next = (cur + if back { -1 } else { 1 }).rem_euclid(groups.len() as i32) as usize;
        self.pick(groups[next].name);
        true
    }

    /// Opens the searchable group picker on the current group when `groups` has more than one
    /// group.
    #[cfg(feature = "panel")]
    pub fn open_groups(&mut self, groups: &[Group]) {
        self.open_groups_from(groups, None);
    }

    /// Opens the searchable group picker (no-op without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn open_groups(&mut self, _groups: &[Group]) {}

    #[cfg(feature = "panel")]
    pub(crate) fn open_groups_from(&mut self, groups: &[Group], return_to: Option<&str>) {
        if groups.len() <= 1 {
            self.close_menu();
            return;
        }
        let prev_return = match std::mem::take(&mut self.menu) {
            menu::Menu::Groups { return_to, .. } => Some(return_to),
            _ => None,
        };
        let current = self.current(groups).map(|g| g.name);
        self.step_menu(menu::Event::ToggleGroups {
            groups,
            current,
            return_to: return_to.or(prev_return.as_deref()),
        });
    }

    /// Opens the searchable group picker filtered by `query` when `groups` has more than one
    /// group.
    #[cfg(feature = "panel")]
    pub fn filter_groups(&mut self, groups: &[Group], query: &str) {
        if groups.len() <= 1 {
            self.close_menu();
            return;
        }
        self.step_menu(menu::Event::OpenGroupsWith { groups, query, return_to: None });
    }

    /// Opens the searchable group picker (no-op without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn filter_groups(&mut self, _groups: &[Group], _query: &str) {}

    /// Opens the multi-choice dropdown menu for `knob` (by key or display title), switching to
    /// its group when needed. Returns `true` if `knob` is a choice in `groups`.
    #[cfg(feature = "panel")]
    pub fn open_choice(&mut self, groups: &[Group], knob: &str) -> bool {
        let found = groups.iter().find_map(|g| {
            g.knobs
                .iter()
                .find(|d| !d.labels.is_empty() && (d.name == knob || d.title() == knob))
                .map(|d| (*g, *d))
        });
        let Some((g, d)) = found else {
            return false;
        };
        if !g.under.is_empty() {
            self.set_folded(g.under, false);
        }
        if let Some(tab) = &mut self.tab {
            g.page().clone_into(tab);
        }
        self.pick(g.name);
        let cur = d.choice_index(self.get(&d));
        self.step_menu(menu::Event::ToggleChoice {
            group: g.name,
            knob: d.name,
            current: cur,
        });
        true
    }

    /// Opens the multi-choice dropdown menu (`false` without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn open_choice(&mut self, _groups: &[Group], _knob: &str) -> bool {
        false
    }

    /// Keys for the panel while it has focus: ↑/↓ pick a knob, ←/→ step it (⇧ for 10×; a choice
    /// moves one option), Enter or Space opens a choice knob's dropdown, 1–9 pick an option of a
    /// choice knob, `/` opens the searchable group picker, Tab, ⇧Tab, `[` and `]` switch groups,
    /// and Esc closes an open popover menu or the panel. True if taken.
    #[cfg(feature = "panel")]
    pub fn panel_key(&mut self, groups: &[Group], ev: &KeyEvent) -> bool {
        self.panel_key_with_focus(groups, ev, None, None)
    }

    /// Without the `panel` feature, handles no keys and returns `false`.
    #[cfg(not(feature = "panel"))]
    pub fn panel_key(&mut self, _groups: &[Group], _ev: &KeyEvent) -> bool {
        false
    }

    #[cfg(feature = "panel")]
    pub(crate) fn panel_key_with_focus(
        &mut self,
        groups: &[Group],
        ev: &KeyEvent,
        focused: Option<&str>,
        tx: Option<&mut rune::Tx>,
    ) -> bool {
        self.prune_menu(groups, groups.len() > 1, None);
        // Focus left the filter field without the panel hearing of it.
        if self.filtering && !self.edit.focused {
            self.filtering = false;
        }
        if groups.len() > 1
            && !self.filtering
            && !self.is_composing()
            && let Some(back) = group_step_chord(ev, tx.as_deref())
        {
            return self.step_group(groups, back);
        }
        if self.menu_open() {
            return match tx {
                Some(tx) => self.handle_menu_key(groups, ev, tx),
                None => self.menu_key(groups, ev).handled,
            };
        }
        if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || self.filtering {
            return false;
        }
        if ev.key == Key::Escape {
            self.close();
            return true;
        }
        if matches!(&ev.key, Key::Text(t) if t == "/") && groups.len() > 1 {
            self.open_groups_from(groups, focused);
            return true;
        }
        let Some(g) = self.current(groups).or(groups.first().copied()) else {
            return false;
        };
        let n = g.knobs.len();
        match &ev.key {
            Key::Up | Key::Down if n > 0 => {
                let at = self.cursor.min(n - 1) as i32 + if ev.key == Key::Down { 1 } else { -1 };
                self.cursor = at.rem_euclid(n as i32) as usize;
            }
            Key::Left | Key::Right if n > 0 => {
                self.step(&g.knobs[self.cursor.min(n - 1)], ev.key == Key::Right, ev.mods.shift);
            }
            Key::Enter if !ev.mods.shift && n > 0 => {
                let d = g.knobs[self.cursor.min(n - 1)];
                if d.labels.is_empty() {
                    return false;
                }
                let cur = d.choice_index(self.get(&d));
                self.step_menu(menu::Event::ToggleChoice {
                    group: g.name,
                    knob: d.name,
                    current: cur,
                });
            }
            Key::Text(t) if t == " " && !ev.mods.shift && n > 0 => {
                let d = g.knobs[self.cursor.min(n - 1)];
                if d.labels.is_empty() {
                    return false;
                }
                let cur = d.choice_index(self.get(&d));
                self.step_menu(menu::Event::ToggleChoice {
                    group: g.name,
                    knob: d.name,
                    current: cur,
                });
            }
            Key::Text(t) if t.len() == 1 && matches!(t.as_bytes()[0], b'1'..=b'9') && n > 0 => {
                let d = &g.knobs[self.cursor.min(n - 1)];
                if d.labels.is_empty() {
                    return false;
                }
                let pick = (t.as_bytes()[0] - b'1') as usize;
                if pick < d.labels.len() {
                    self.change(d, d.choice_value(pick));
                }
            }
            Key::Tab | Key::Text(_) => {
                let back = match &ev.key {
                    Key::Tab => ev.mods.shift,
                    Key::Text(t) if t == "[" => true,
                    Key::Text(t) if t == "]" => false,
                    _ => return false,
                };
                self.step_group(groups, back);
            }
            _ => return false,
        }
        self.kbd = true;
        true
    }
}
