//! Keyboard bindings, toggle chord (`⌃⌥⌘K` on macOS, `Ctrl+Alt+Shift+K` elsewhere), and panel key
//! navigation for [`Knobs`].

use rune::{Key, KeyEvent};

use crate::{Group, Knobs, menu};

const TOGGLE_MAC: rune::Chord = rune::Chord::new(rune::ChordKey::Char('k'))
    .with(rune::ChordMod::Ctrl)
    .with(rune::ChordMod::Alt)
    .with(rune::ChordMod::Primary);
const TOGGLE_OTHER: rune::Chord = rune::Chord::new(rune::ChordKey::Char('k'))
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

fn is_toggle(ev: &KeyEvent) -> bool {
    match rune::KeyPlatform::current() {
        rune::KeyPlatform::Mac => TOGGLE_MAC.matches(ev),
        _ => TOGGLE_OTHER.matches(ev),
    }
}

/// ⌃⌥⌘K (`Ctrl+Alt+Shift+K` on Windows and Linux) toggles the layer, and Esc closes an open
/// popover menu or the layer. Returns true when it took the key.
pub fn key(k: &mut Knobs, ev: &KeyEvent) -> bool {
    if !cfg!(feature = "panel") {
        return false;
    }
    if is_toggle(ev) {
        k.toggle();
        return true;
    }
    if ev.key == Key::Escape
        && k.open
        && !(ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.shift)
    {
        if k.menu_open() {
            k.close_menu();
        } else {
            k.close();
        }
        return true;
    }
    false
}

/// [`Knobs::panel_key`] as the keys of a playground story's side column, for
/// `rune::Story::side_keys` beside [`crate::inline`]: ↑ ↓ pick a knob, ← → step it (⇧ for 10×),
/// Enter or Space opens a choice knob's dropdown, and `[` and `]` switch groups. It leaves Esc,
/// Tab and 1–9 to the playground unless a knobs dropdown is open.
pub fn side_key<S: 'static>(
    groups: &'static [Group],
    lens: fn(&mut S) -> &mut Knobs,
) -> impl Fn(&mut S, &KeyEvent, &mut rune::Tx) -> bool + 'static {
    move |s, ev, tx| {
        let k = lens(s);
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
        let ret = tx.focused().filter(|_| !tx.text_focused());
        let taken = k.panel_key_with_focus(groups, ev, ret);
        if taken {
            tx.instant();
        }
        taken
    }
}

impl Knobs {
    /// Opens the searchable group picker on the current group when `groups` has more than one
    /// group.
    pub fn open_groups(&mut self, groups: &[Group]) {
        self.open_groups_from(groups, None);
    }

    pub(crate) fn open_groups_from(&mut self, groups: &[Group], return_to: Option<&str>) {
        if groups.len() <= 1 {
            self.close_menu();
            return;
        }
        let prev_return = match &self.menu {
            menu::Menu::Groups { return_to, .. } => Some(return_to.clone()),
            _ => None,
        };
        self.menu = menu::Menu::Closed;
        let current = self.current(groups).map(|g| g.name);
        self.step_menu(menu::Event::ToggleGroups {
            groups,
            current,
            return_to: return_to.or(prev_return.as_deref()),
        });
    }

    /// Opens the searchable group picker filtered by `query` when `groups` has more than one
    /// group.
    pub fn filter_groups(&mut self, groups: &[Group], query: &str) {
        if groups.len() <= 1 {
            self.close_menu();
            return;
        }
        self.step_menu(menu::Event::OpenGroupsWith { groups, query, return_to: None });
    }

    /// Opens the multi-choice dropdown menu for `knob` (by key or display title), switching to
    /// its group when needed. Returns `true` if `knob` is a choice in `groups`.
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
        if self.tab.is_some() {
            self.tab = Some(g.page().to_owned());
        }
        self.pick(g.name);
        let cur = self.get(&d).round() as usize;
        self.step_menu(menu::Event::ToggleChoice {
            group: g.name,
            knob: d.name,
            current: cur,
        });
        true
    }

    /// Keys for the panel while it has focus: ↑/↓ pick a knob, ←/→ step it (⇧ for 10×; a choice
    /// moves one option), Enter or Space opens a choice knob's dropdown, 1–9 pick an option of a
    /// choice knob, `/` opens the searchable group picker, Tab, ⇧Tab, `[` and `]` switch groups,
    /// and Esc closes an open popover menu or the panel. True if taken.
    pub fn panel_key(&mut self, groups: &[Group], ev: &KeyEvent) -> bool {
        self.panel_key_with_focus(groups, ev, None)
    }

    pub(crate) fn panel_key_with_focus(
        &mut self,
        groups: &[Group],
        ev: &KeyEvent,
        focused: Option<&str>,
    ) -> bool {
        self.prune_menu(groups, groups.len() > 1, None);
        if self.menu_open() {
            return self.menu_key(groups, ev).handled;
        }
        // Focus left the filter field without the panel hearing of it.
        if self.filtering && !self.edit.focused {
            self.filtering = false;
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
                let cur = self.get(&d).round() as usize;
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
                let cur = self.get(&d).round() as usize;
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
                    self.change(d, pick as f32);
                }
            }
            Key::Tab | Key::Text(_) => {
                let back = match &ev.key {
                    Key::Tab => ev.mods.shift,
                    Key::Text(t) if t == "[" => true,
                    Key::Text(t) if t == "]" => false,
                    _ => return false,
                };
                let i = groups.iter().position(|x| x.name == g.name).unwrap_or(0) as i32;
                let next = (i + if back { -1 } else { 1 }).rem_euclid(groups.len() as i32) as usize;
                self.pick(groups[next].name);
            }
            _ => return false,
        }
        self.kbd = true;
        true
    }
}
