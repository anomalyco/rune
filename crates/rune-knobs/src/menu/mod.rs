//! Explicit popover state machine for the panel's searchable group picker and multi-choice
//! dropdown menus. Both menus render out-of-flow via [`rune::El::anchored_fit`] and
//! [`rune::El::anchored_backdrop`], so opening or filtering never shifts the panel's layout.
#![cfg_attr(not(feature = "panel"), allow(dead_code))]

use rune::{Key, KeyEvent};

use crate::{Group, Knobs};

#[cfg(feature = "panel")]
mod view;
#[cfg(feature = "panel")]
pub(crate) use view::{Host, group_picker, overlays};

/// Exclusive popover menu state inside [`Knobs`]. Each open variant carries only the data valid
/// while that menu is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Menu {
    #[default]
    Closed,
    /// Searchable group and knob picker, with highlight on match `cursor`.
    Groups {
        edit: Box<rune::TextEdit>,
        cursor: usize,
        return_to: String,
    },
    /// Multi-choice option menu for one knob, with highlight on `cursor`.
    Choice {
        group: String,
        knob: String,
        cursor: usize,
    },
}

/// One match in the searchable group picker: a group, or a specific knob inside a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Group(usize),
    Knob(usize, usize),
}

impl Hit {
    pub(crate) fn group_index(self) -> usize {
        match self {
            Self::Group(g) | Self::Knob(g, _) => g,
        }
    }
}

/// Events driving [`Menu`].
pub(crate) enum Event<'a> {
    ToggleGroups {
        groups: &'a [Group],
        current: Option<&'a str>,
        return_to: Option<&'a str>,
    },
    OpenGroupsWith {
        groups: &'a [Group],
        query: &'a str,
        return_to: Option<&'a str>,
    },
    ToggleChoice {
        group: &'a str,
        knob: &'a str,
        current: usize,
    },
    Hover(usize),
    QueryEdited {
        groups: &'a [Group],
    },
    Close,
}

/// Side effects requested by a [`Menu`] transition or key step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub handled: bool,
    pub scroll_to: Option<String>,
}

/// Matches groups and knobs against space-separated case-insensitive `query` terms.
///
/// With an empty query, returns every group in registration order. With terms, matching groups
/// come first, followed by matching knobs (skipping redundant knob rows when a group matched
/// solely by its group/parent name and no term matched the knob itself).
pub(crate) fn group_hits(groups: &[Group], query: &str) -> Vec<Hit> {
    let words = crate::tree::query_words(query);
    if words.is_empty() {
        return (0..groups.len()).map(Hit::Group).collect();
    }
    let mut out = Vec::new();
    let mut knobs = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let g_has = |w: &str| {
            crate::tree::contains_icase(g.under, w) || crate::tree::contains_icase(g.name, w)
        };
        let g_hit = words.iter().all(|w| g_has(w));
        if g_hit {
            out.push(Hit::Group(gi));
        }
        for (ki, d) in g.knobs.iter().enumerate() {
            let k_has = |w: &str| {
                crate::tree::contains_icase(d.title(), w)
                    || crate::tree::contains_icase(d.name, w)
                    || crate::tree::contains_icase(d.describe(), w)
            };
            let k_hit = if g_hit {
                words.iter().all(|w| k_has(w))
            } else {
                words.iter().all(|w| g_has(w) || k_has(w))
            };
            if k_hit {
                knobs.push(Hit::Knob(gi, ki));
            }
        }
    }
    out.extend(knobs);
    out
}

pub(crate) fn choice_anchor_key(gi: usize, ki: usize) -> String {
    format!("knobs-choice-{gi}-{ki}")
}

fn resolve_return(prev: &Menu, focused: Option<&str>) -> String {
    if let Some(key) = focused.filter(|k| !k.is_empty() && !k.starts_with('#') && *k != "knobs-group-input") {
        return key.to_owned();
    }
    if let Menu::Groups { return_to, .. } = prev {
        return return_to.clone();
    }
    "knobs-panel".to_owned()
}

impl Knobs {
    pub(crate) fn step_menu(&mut self, event: Event<'_>) {
        match event {
            Event::ToggleGroups { groups, current, return_to } => {
                if groups.len() <= 1 || matches!(self.menu, Menu::Groups { .. }) {
                    self.menu = Menu::Closed;
                    self.hover = None;
                    self.hot_opt = None;
                    return;
                }
                let return_to = resolve_return(&self.menu, return_to);
                let cursor = current
                    .and_then(|name| groups.iter().position(|g| g.name == name))
                    .unwrap_or(0);
                let mut edit = rune::TextEdit::default();
                edit.focused = true;
                self.picking = false;
                self.hover = None;
                self.hot_opt = None;
                self.menu = Menu::Groups { edit: Box::new(edit), cursor, return_to };
            }
            Event::OpenGroupsWith { groups, query, return_to } => {
                if groups.len() <= 1 {
                    self.close_menu();
                    return;
                }
                let return_to = resolve_return(&self.menu, return_to);
                let mut edit = rune::TextEdit::new(query);
                edit.focused = true;
                edit.set_selection(edit.text.len(), edit.text.len());
                let hits = group_hits(groups, query);
                self.picking = false;
                self.hot_opt = None;
                self.hover = if query.trim().is_empty() {
                    None
                } else {
                    hits.first().and_then(|h| groups.get(h.group_index())).map(|g| g.name.to_owned())
                };
                self.menu = Menu::Groups { edit: Box::new(edit), cursor: 0, return_to };
            }
            Event::ToggleChoice { group, knob, current } => {
                let same = matches!(
                    &self.menu,
                    Menu::Choice { group: g, knob: k, .. } if g == group && k == knob
                );
                self.hover = None;
                if same {
                    self.menu = Menu::Closed;
                    self.hot_opt = None;
                } else {
                    self.picking = false;
                    if self.group.as_deref() != Some(group) {
                        group.clone_into(self.group.get_or_insert_with(String::new));
                    }
                    knob.clone_into(self.hot.get_or_insert_with(String::new));
                    self.hot_opt = Some((knob.to_owned(), current));
                    self.menu = Menu::Choice {
                        group: group.to_owned(),
                        knob: knob.to_owned(),
                        cursor: current,
                    };
                }
            }
            Event::Hover(at) => match &mut self.menu {
                Menu::Groups { cursor, .. } | Menu::Choice { cursor, .. } => *cursor = at,
                Menu::Closed => {}
            },
            Event::QueryEdited { groups } => {
                if let Menu::Groups { edit, cursor, .. } = &mut self.menu {
                    *cursor = 0;
                    let q = edit.text.trim();
                    self.hover = if q.is_empty() {
                        None
                    } else {
                        group_hits(groups, q)
                            .first()
                            .and_then(|h| groups.get(h.group_index()))
                            .map(|g| g.name.to_owned())
                    };
                }
            }
            Event::Close => {
                self.menu = Menu::Closed;
                self.hover = None;
                self.hot_opt = None;
            }
        }
    }

    pub(crate) fn close_menu(&mut self) {
        self.step_menu(Event::Close);
    }

    pub(crate) fn menu_open(&self) -> bool {
        !matches!(self.menu, Menu::Closed)
    }

    pub(crate) fn groups_open(&self) -> bool {
        matches!(self.menu, Menu::Groups { .. })
    }

    pub(crate) fn is_composing(&self) -> bool {
        self.edit.is_composing()
            || matches!(&self.menu, Menu::Groups { edit, .. } if edit.is_composing())
    }

    pub(crate) fn choice_open(&self, group: &str, knob: &str) -> bool {
        matches!(&self.menu, Menu::Choice { group: g, knob: k, .. } if g == group && k == knob)
    }

    /// Closes an open menu whose trigger is not mounted in the current host or group selection.
    pub(crate) fn prune_menu(
        &mut self,
        groups: &[Group],
        allow_groups: bool,
        plan: Option<&crate::tree::Plan>,
    ) {
        let keep = match &self.menu {
            Menu::Closed => true,
            Menu::Groups { .. } => allow_groups && groups.len() > 1,
            Menu::Choice { group, knob, .. } => {
                self.current(groups).map(|g| g.name) == Some(group.as_str())
                    && groups
                        .iter()
                        .enumerate()
                        .find(|(_, g)| g.name == group)
                        .and_then(|(gi, g)| {
                            g.knobs
                                .iter()
                                .enumerate()
                                .find(|(_, d)| !d.labels.is_empty() && d.name == knob)
                                .map(|(ki, _)| (gi, ki))
                        })
                        .is_some_and(|(gi, ki)| {
                            plan.is_none_or(|p| {
                                crate::tree::rows(p).contains(&crate::tree::Node::Knob(gi, ki))
                            })
                        })
            }
        };
        if !keep {
            self.close_menu();
        }
    }

    pub(crate) fn pick_hit(&mut self, groups: &[Group], hit: Hit) -> Option<String> {
        match hit {
            Hit::Group(gi) => {
                if let Some(g) = groups.get(gi) {
                    self.pick(g.name);
                }
                self.close_menu();
                None
            }
            Hit::Knob(gi, ki) => {
                if let Some(g) = groups.get(gi) {
                    self.pick(g.name);
                    self.cursor = ki;
                    self.at = Some(crate::tree::Node::Knob(gi, ki));
                    self.kbd = true;
                }
                self.close_menu();
                Some(format!("knobs-knob-{ki}"))
            }
        }
    }

    #[cfg(feature = "panel")]
    pub(crate) fn group_edit_mut(&mut self) -> &mut rune::TextEdit {
        match &mut self.menu {
            Menu::Groups { edit, .. } => edit,
            _ => &mut self.edit,
        }
    }

    /// Runs [`Self::menu_key`] and applies its `Tx` effects (`tx.instant()` and
    /// `tx.scroll_into_view(...)`).
    pub(crate) fn handle_menu_key(
        &mut self,
        groups: &[Group],
        ev: &KeyEvent,
        tx: &mut rune::Tx,
    ) -> bool {
        if !self.is_composing()
            && groups.len() > 1
            && let Some(back) = crate::keys::group_step_chord(ev, Some(tx))
            && self.step_group(groups, back)
        {
            tx.instant();
            return true;
        }
        let out = self.menu_key(groups, ev);
        if out.handled {
            tx.instant();
            if let Some(target) = out.scroll_to {
                tx.scroll_into_view(target);
            }
        }
        out.handled
    }

    /// Handles keys while a popover menu is open. Returns `handled = false` when closed or when a
    /// typing key belongs to the group picker's search input.
    pub(crate) fn menu_key(&mut self, groups: &[Group], ev: &KeyEvent) -> Outcome {
        if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl {
            return Outcome::default();
        }
        match &self.menu {
            Menu::Closed => Outcome::default(),
            Menu::Groups { edit, cursor, .. } => {
                if edit.is_composing() {
                    return Outcome::default();
                }
                if groups.len() <= 1 {
                    self.close_menu();
                    return Outcome::default();
                }
                let hits = group_hits(groups, &edit.text);
                let cur = *cursor;
                match &ev.key {
                    Key::Escape => {
                        self.close_menu();
                        Outcome { handled: true, scroll_to: None }
                    }
                    Key::Enter => {
                        let scroll_to = hits
                            .get(cur.min(hits.len().saturating_sub(1)))
                            .copied()
                            .and_then(|hit| self.pick_hit(groups, hit));
                        if hits.is_empty() {
                            self.close_menu();
                        }
                        Outcome { handled: true, scroll_to }
                    }
                    Key::Up | Key::Down if !hits.is_empty() => {
                        let len = hits.len() as i32;
                        let step = if ev.key == Key::Down { 1 } else { -1 };
                        let next = (cur.min(hits.len() - 1) as i32 + step).rem_euclid(len) as usize;
                        self.step_menu(Event::Hover(next));
                        self.hover = groups
                            .get(hits[next].group_index())
                            .map(|g| g.name.to_owned());
                        Outcome {
                            handled: true,
                            scroll_to: Some(format!("knobs-group-hit-{next}")),
                        }
                    }
                    Key::Up | Key::Down => Outcome { handled: true, scroll_to: None },
                    _ => Outcome::default(),
                }
            }
            Menu::Choice { group, knob, cursor } => {
                if self.current(groups).map(|g| g.name) != Some(group.as_str()) {
                    self.close_menu();
                    return Outcome::default();
                }
                let found = groups
                    .iter()
                    .find(|g| g.name == group)
                    .and_then(|g| g.knobs.iter().find(|d| !d.labels.is_empty() && d.name == knob).copied());
                let Some(d) = found else {
                    self.close_menu();
                    return Outcome::default();
                };
                let n = d.labels.len();
                let cur = (*cursor).min(n.saturating_sub(1));
                let knob_name = d.name;
                match &ev.key {
                    Key::Escape => {
                        self.close_menu();
                        Outcome { handled: true, scroll_to: None }
                    }
                    Key::Up | Key::Down if n > 0 => {
                        let step = if ev.key == Key::Down { 1 } else { -1 };
                        let next = (cur as i32 + step).rem_euclid(n as i32) as usize;
                        self.step_menu(Event::Hover(next));
                        knob_name.clone_into(self.hot.get_or_insert_with(String::new));
                        let opt = self.hot_opt.get_or_insert_with(|| (String::new(), 0));
                        knob_name.clone_into(&mut opt.0);
                        opt.1 = next;
                        Outcome {
                            handled: true,
                            scroll_to: Some(format!("knobs-opt-{next}")),
                        }
                    }
                    Key::Enter => {
                        self.change(&d, d.choice_value(cur));
                        self.close_menu();
                        Outcome { handled: true, scroll_to: None }
                    }
                    Key::Text(t) if t == " " => {
                        self.change(&d, d.choice_value(cur));
                        self.close_menu();
                        Outcome { handled: true, scroll_to: None }
                    }
                    Key::Text(t) if t.len() == 1 && matches!(t.as_bytes()[0], b'1'..=b'9') => {
                        let pick = (t.as_bytes()[0] - b'1') as usize;
                        if pick < n {
                            self.change(&d, d.choice_value(pick));
                            self.close_menu();
                        }
                        Outcome { handled: true, scroll_to: None }
                    }
                    _ => Outcome::default(),
                }
            }
        }
    }
}
