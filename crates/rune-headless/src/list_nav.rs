//! Shared vertical keyboard navigation and type-ahead helpers for list-like widgets
//! (`Combobox`, `Table`, `Tree`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use rune::{Key, KeyEvent, Mods};

/// Seconds of pause after which typing starts a new type-ahead prefix (AppKit's type select).
const TYPE_PAUSE: f64 = 1.0;

/// Rows a Page Up / Page Down jumps across in a viewport of `viewport` points with `row_height`
/// rows: one less than a full screen so context stays visible, and at least one.
pub fn page_size(viewport: f32, row_height: f32) -> usize {
    ((viewport / row_height.max(1.0)).floor() as usize).saturating_sub(1).max(1)
}

/// Returns true when modifiers do not carry Alt, non-command Ctrl, or non-command Logo.
pub fn allows_list_mods(m: Mods) -> bool {
    !(m.alt || m.ctrl && !m.cmd || m.logo && !m.cmd)
}

/// A vertical index step within a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavStep {
    Up,
    Down,
    PageUp(usize),
    PageDown(usize),
    Home,
    End,
}

impl NavStep {
    /// Resolves the target row index in a list of `len` items given the current index `at`.
    /// Returns `None` when `len == 0`. When `wrap` is true, `Up` and `Down` loop around the
    /// ends; `PageUp`, `PageDown`, `Home` and `End` always stop at the ends.
    pub fn target(self, at: Option<usize>, len: usize, wrap: bool) -> Option<usize> {
        if len == 0 {
            return None;
        }
        let last = len - 1;
        let cur = at.map(|r| r.min(last));
        Some(match self {
            NavStep::Up if wrap => cur.unwrap_or(0).checked_sub(1).unwrap_or(last),
            NavStep::Down if wrap => cur.unwrap_or(0).checked_add(1).map_or(0, |n| n % len),
            NavStep::Up => cur.map_or(last, |r| r.saturating_sub(1)),
            NavStep::Down => cur.map_or(0, |r| r.saturating_add(1).min(last)),
            NavStep::Home => 0,
            NavStep::End => last,
            NavStep::PageUp(page) => cur.map_or(0, |r| r.saturating_sub(page)),
            NavStep::PageDown(page) => cur.map_or(0, |r| r.saturating_add(page).min(last)),
        })
    }
}

/// What a key event asks a list widget to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavAction {
    /// Move the cursor or highlight by `step`. `extend` is true when Shift is held.
    Move { step: NavStep, extend: bool },
    /// Select all rows (`Cmd+A`).
    SelectAll,
    /// Activate or choose the current row (`Enter`, or `Space` when enabled).
    Activate,
    /// Dismiss or collapse (`Escape`).
    Escape,
}

/// Keybinding rules for decoding a [`KeyEvent`] into a [`NavAction`].
#[derive(Clone, Copy, Debug)]
pub struct NavPolicy {
    select_all: bool,
    space_activates: bool,
    search_field: bool,
    home_end: bool,
}

impl NavPolicy {
    /// Standalone focused list widget (`Table`, `Tree`): stops at the ends, Shift extends, and
    /// optional `Cmd+A` selects all.
    pub fn list(multi_select: bool) -> Self {
        Self { select_all: multi_select, space_activates: false, search_field: false, home_end: true }
    }

    /// Search-backed popup list (`Combobox`): bare Escape closes, Ctrl+N/P step like arrows,
    /// editor modifiers pass through, and Home/End jump only while `search_empty` is true.
    pub fn search_list(search_empty: bool) -> Self {
        Self { select_all: false, space_activates: false, search_field: true, home_end: search_empty }
    }

    /// Also treat Space as [`NavAction::Activate`].
    pub fn space_activates(mut self) -> Self {
        self.space_activates = true;
        self
    }

    /// Decodes `ev` into a list navigation action, or `None` if this key does not match.
    pub fn decode(self, ev: &KeyEvent, page: usize) -> Option<NavAction> {
        let m = ev.mods;
        if self.search_field {
            if ev.key == Key::Escape {
                return Some(NavAction::Escape);
            }
            if m.alt || m.logo {
                return None;
            }
            if ev.key == Key::Enter {
                return Some(NavAction::Activate);
            }
            let control = m.ctrl && !m.shift;
            let step = match &ev.key {
                Key::PageDown | Key::PageUp | Key::Home | Key::End if m.cmd || m.ctrl || m.shift => return None,
                Key::PageDown => NavStep::PageDown(page),
                Key::PageUp => NavStep::PageUp(page),
                Key::End if self.home_end => NavStep::End,
                Key::Home if self.home_end => NavStep::Home,
                Key::Down if !m.cmd && !m.ctrl => NavStep::Down,
                Key::Up if !m.cmd && !m.ctrl => NavStep::Up,
                Key::Text(c) if control && c == "n" => NavStep::Down,
                Key::Text(c) if control && c == "p" => NavStep::Up,
                Key::Command('n') if control => NavStep::Down,
                Key::Command('p') if control => NavStep::Up,
                _ => return None,
            };
            return Some(NavAction::Move { step, extend: false });
        }

        if !allows_list_mods(m) {
            return None;
        }
        if ev.is_command('a') && self.select_all {
            return Some(NavAction::SelectAll);
        }
        if m.cmd {
            return None;
        }
        let step = match &ev.key {
            Key::Up => NavStep::Up,
            Key::Down => NavStep::Down,
            Key::Home if self.home_end => NavStep::Home,
            Key::End if self.home_end => NavStep::End,
            Key::PageUp => NavStep::PageUp(page),
            Key::PageDown => NavStep::PageDown(page),
            Key::Enter => return Some(NavAction::Activate),
            Key::Text(t) if self.space_activates && t == " " => return Some(NavAction::Activate),
            Key::Escape => return Some(NavAction::Escape),
            _ => return None,
        };
        Some(NavAction::Move { step, extend: m.shift })
    }
}

/// Type-ahead prefix buffer: idle, or accumulating typed characters until a pause resets it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TypeAhead {
    #[default]
    Idle,
    Typing { prefix: String, at: f64 },
}

impl TypeAhead {
    /// Adds `text`, typed at `now`, to the prefix: a key more than `TYPE_PAUSE` after the last
    /// starts a new name. Returns the lowercased prefix to jump to.
    pub fn step(&mut self, text: &str, now: f64) -> String {
        let stamped = if now.is_finite() { now } else { 0.0 };
        match self {
            TypeAhead::Typing { prefix, at } => {
                if !now.is_finite() || !at.is_finite() || now < *at || now - *at > TYPE_PAUSE {
                    prefix.clear();
                }
                *at = stamped;
                push_lowercase(prefix, text);
                prefix.clone()
            }
            TypeAhead::Idle => {
                let mut prefix = String::with_capacity(text.len());
                push_lowercase(&mut prefix, text);
                *self = TypeAhead::Typing { prefix: prefix.clone(), at: stamped };
                prefix
            }
        }
    }

    /// Returns whether a non-empty prefix is still live at clock time `now` (within `TYPE_PAUSE`).
    pub fn is_active(&self, now: f64) -> bool {
        matches!(
            self,
            TypeAhead::Typing { prefix, at }
                if !prefix.is_empty()
                    && now.is_finite()
                    && at.is_finite()
                    && now >= *at
                    && now - *at <= TYPE_PAUSE
        )
    }

    /// Resets any accumulated prefix back to [`TypeAhead::Idle`].
    pub fn reset(&mut self) {
        *self = TypeAhead::Idle;
    }
}

const MAX_TRACKED_TYPE_AHEAD_SLOTS: usize = 64;

struct TypeAheadStore {
    slots: HashMap<String, Weak<RefCell<TypeAhead>>>,
    prune_at: usize,
}

impl Default for TypeAheadStore {
    fn default() -> Self {
        Self { slots: HashMap::new(), prune_at: MAX_TRACKED_TYPE_AHEAD_SLOTS }
    }
}

impl TypeAheadStore {
    fn sweep_dead(&mut self) {
        self.slots.retain(|_, slot| slot.strong_count() > 0);
        self.prune_at = self.slots.len().saturating_mul(2).max(MAX_TRACKED_TYPE_AHEAD_SLOTS);
    }
}

fn rest_type_ahead_store(store: &mut TypeAheadStore, _commit_gen: u64) {
    store.sweep_dead();
    if store.slots.is_empty() {
        store.slots.shrink_to_fit();
    } else {
        let cap = store.slots.len().saturating_mul(2).max(8);
        if store.slots.capacity() > cap {
            store.slots.shrink_to(cap);
        }
    }
}

pub(crate) fn type_ahead_slot(key: &str) -> Rc<RefCell<TypeAhead>> {
    if key.is_empty() {
        return Rc::new(RefCell::new(TypeAhead::default()));
    }
    let store = rune::runtime_slot(TypeAheadStore::default, Some(rest_type_ahead_store));
    let mut store = store.borrow_mut();
    if let Some(existing) = store.slots.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    if store.slots.len() >= store.prune_at {
        store.sweep_dead();
    }
    let created = Rc::new(RefCell::new(TypeAhead::default()));
    store.slots.insert(key.to_owned(), Rc::downgrade(&created));
    created
}

/// Appends `text` lowercased to `prefix`, folding ASCII in place without a temporary.
fn push_lowercase(prefix: &mut String, text: &str) {
    if text.is_ascii() {
        let at = prefix.len();
        prefix.push_str(text);
        prefix[at..].make_ascii_lowercase();
    } else {
        prefix.push_str(&text.to_lowercase());
    }
}

/// The row index typing `prefix` jumps to: the next item whose label starts with everything
/// typed since the last pause, and the same letter repeated cycles through items starting with it.
pub fn type_select<'a>(
    prefix: &str,
    at: Option<usize>,
    len: usize,
    label_at: impl Fn(usize) -> &'a str,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let first = prefix.chars().next()?;
    let cycle = prefix.chars().all(|c| c == first);
    let needle = if cycle { &prefix[..first.len_utf8()] } else { prefix };
    // A longer name keeps matching the row it's on; a repeated letter moves on.
    let start = match at {
        Some(r) if cycle => {
            let rem = r % len;
            if rem + 1 == len { 0 } else { rem + 1 }
        }
        Some(r) => r % len,
        None => 0,
    };
    let tail = len - start;
    // ASCII folds byte for byte, so a scan never lowercases a label; only a non-ASCII pair does.
    (0..len).map(|k| if k < tail { start + k } else { k - tail }).find(|&r| {
        let l = label_at(r);
        if l.is_ascii() && needle.is_ascii() {
            l.len() >= needle.len() && l.as_bytes()[..needle.len()].eq_ignore_ascii_case(needle.as_bytes())
        } else {
            lowercase_starts_with(l, needle)
        }
    })
}

/// `label.to_lowercase().starts_with(needle)` without lowering a copy of `label`: chars fold
/// one at a time and the scan stops at the first mismatch. Only `Σ` lowers by context (a final
/// `ς`), so a label holding it takes the allocating [`str::to_lowercase`] path.
pub(crate) fn lowercase_starts_with(label: &str, needle: &str) -> bool {
    if label.contains('Σ') {
        return label.to_lowercase().starts_with(needle);
    }
    let mut folded = label.chars().flat_map(char::to_lowercase);
    needle.chars().all(|n| folded.next() == Some(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    #[test]
    fn page_size_leaves_one_context_row_and_at_least_one() {
        assert_eq!(page_size(0.0, 28.0), 1);
        assert_eq!(page_size(28.0, 28.0), 1);
        assert_eq!(page_size(192.0, 28.0), 5);
        assert_eq!(page_size(300.0, 28.0), 9);
    }

    #[test]
    fn nav_step_clamps_or_wraps_as_configured() {
        assert_eq!(NavStep::Up.target(None, 0, false), None);
        assert_eq!(NavStep::Up.target(None, 5, false), Some(4));
        assert_eq!(NavStep::Up.target(Some(0), 5, false), Some(0));
        assert_eq!(NavStep::Up.target(Some(0), 5, true), Some(4));
        assert_eq!(NavStep::Down.target(None, 5, false), Some(0));
        assert_eq!(NavStep::Down.target(Some(4), 5, false), Some(4));
        assert_eq!(NavStep::Down.target(Some(4), 5, true), Some(0));
        assert_eq!(NavStep::Home.target(Some(3), 5, true), Some(0));
        assert_eq!(NavStep::End.target(Some(1), 5, true), Some(4));
        assert_eq!(NavStep::PageDown(4).target(Some(2), 5, true), Some(4));
        assert_eq!(NavStep::PageDown(4).target(None, 5, false), Some(0));
        assert_eq!(NavStep::PageUp(4).target(Some(2), 5, true), Some(0));
    }

    #[test]
    fn list_policy_handles_shift_cmd_a_space_and_modifier_guards() {
        let multi = NavPolicy::list(true).space_activates();
        let plain = Mods::default();
        let shift = Mods { shift: true, ..plain };
        let cmd = Mods { cmd: true, ..plain };
        let alt = Mods { alt: true, ..plain };

        assert_eq!(multi.decode(&ev(Key::Down, shift), 5), Some(NavAction::Move { step: NavStep::Down, extend: true }));
        assert_eq!(multi.decode(&ev(Key::Command('a'), cmd), 5), Some(NavAction::SelectAll));
        assert_eq!(NavPolicy::list(false).decode(&ev(Key::Command('a'), cmd), 5), None);
        assert_eq!(multi.decode(&ev(Key::Text(" ".into()), plain), 5), Some(NavAction::Activate));
        assert_eq!(NavPolicy::list(false).decode(&ev(Key::Text(" ".into()), plain), 5), None);
        assert_eq!(multi.decode(&ev(Key::Down, alt), 5), None);
        assert_eq!(multi.decode(&ev(Key::Escape, plain), 5), Some(NavAction::Escape));
    }

    #[test]
    fn search_list_policy_handles_ctrl_n_p_and_home_end_gating() {
        let empty = NavPolicy::search_list(true);
        let filled = NavPolicy::search_list(false);
        let plain = Mods::default();
        let ctrl = Mods { ctrl: true, ..plain };
        let shift = Mods { shift: true, ..plain };
        let alt = Mods { alt: true, ..plain };

        assert_eq!(empty.decode(&ev(Key::Home, plain), 5), Some(NavAction::Move { step: NavStep::Home, extend: false }));
        assert_eq!(filled.decode(&ev(Key::Home, plain), 5), None);
        assert_eq!(empty.decode(&ev(Key::Home, shift), 5), None);
        assert_eq!(filled.decode(&ev(Key::Text("n".into()), ctrl), 5), Some(NavAction::Move { step: NavStep::Down, extend: false }));
        assert_eq!(filled.decode(&ev(Key::Command('p'), ctrl), 5), Some(NavAction::Move { step: NavStep::Up, extend: false }));
        assert_eq!(filled.decode(&ev(Key::Down, alt), 5), None);
        assert_eq!(filled.decode(&ev(Key::Escape, alt), 5), Some(NavAction::Escape));
    }

    #[test]
    fn type_select_ignores_case_without_lowercasing_ascii_labels() {
        let rows = ["Alpha", "BETA", "gamma"];
        assert_eq!(type_select("bet", None, rows.len(), |i| rows[i]), Some(1));
        assert_eq!(type_select("GAMMA", None, rows.len(), |i| rows[i]), Some(2));
        assert_eq!(type_select("delta", None, rows.len(), |i| rows[i]), None);
        assert_eq!(type_select("alphabet", None, rows.len(), |i| rows[i]), None, "a label shorter than the needle never matches");
    }

    #[test]
    fn type_select_folds_a_non_ascii_label_by_its_lowercase() {
        let rows = ["Éclair", "ñandú", "Zebra"];
        assert_eq!(type_select("écl", None, rows.len(), |i| rows[i]), Some(0));
        assert_eq!(type_select("ñan", None, rows.len(), |i| rows[i]), Some(1));
        // A repeated multi-byte letter cycles by its first character alone.
        assert_eq!(type_select("éé", Some(0), rows.len(), |i| rows[i]), Some(0));
    }

    #[test]
    fn type_ahead_accumulates_pauses_and_cycles_repeated_letters() {
        let rows = ["alpha", "beta", "bravo"];
        let mut ta = TypeAhead::default();
        let p = ta.step("b", 0.0);
        assert_eq!(type_select(&p, None, rows.len(), |i| rows[i]), Some(1));
        let p = ta.step("b", 0.1);
        assert_eq!(type_select(&p, Some(1), rows.len(), |i| rows[i]), Some(2));
        let p = ta.step("r", 0.2);
        assert_eq!(type_select(&p, Some(2), rows.len(), |i| rows[i]), None);
        let p = ta.step("b", 2.0);
        assert_eq!(type_select(&p, Some(2), rows.len(), |i| rows[i]), Some(1));
    }

    #[test]
    fn nav_step_type_ahead_and_type_select_guard_extreme_inputs() {
        assert_eq!(NavStep::Up.target(Some(usize::MAX), 5, false), Some(3));
        assert_eq!(NavStep::Up.target(Some(usize::MAX), 5, true), Some(3));
        assert_eq!(NavStep::Down.target(Some(usize::MAX), 5, false), Some(4));
        assert_eq!(NavStep::Down.target(Some(usize::MAX), 5, true), Some(0));
        assert_eq!(NavStep::PageUp(2).target(Some(99), 5, false), Some(2));
        assert_eq!(NavStep::PageDown(usize::MAX).target(Some(usize::MAX), 5, false), Some(4));
        assert_eq!(NavStep::Up.target(Some(0), usize::MAX, true), Some(usize::MAX - 1));
        assert_eq!(NavStep::Up.target(Some(usize::MAX), usize::MAX, true), Some(usize::MAX - 2));
        assert_eq!(NavStep::Down.target(Some(usize::MAX), usize::MAX, true), Some(0));
        assert_eq!(NavStep::Down.target(Some(usize::MAX), usize::MAX, false), Some(usize::MAX - 1));
        assert_eq!(NavStep::Down.target(None, 5, true), Some(1));
        assert_eq!(NavStep::Down.target(None, 1, true), Some(0));
        assert_eq!(NavStep::Up.target(None, usize::MAX, true), Some(usize::MAX - 1));
        assert_eq!(NavStep::Home.target(Some(usize::MAX), usize::MAX, false), Some(0));
        assert_eq!(NavStep::End.target(Some(0), usize::MAX, false), Some(usize::MAX - 1));

        let mut ta = TypeAhead::default();
        assert_eq!(ta.step("a", f64::NAN), "a");
        assert_eq!(ta, TypeAhead::Typing { prefix: "a".into(), at: 0.0 });
        assert_eq!(ta.step("b", 0.5), "ab");
        assert_eq!(ta.step("c", 0.4), "c");
        assert_eq!(ta.step("d", f64::INFINITY), "d");
        assert_eq!(ta, TypeAhead::Typing { prefix: "d".into(), at: 0.0 });
        let mut stale = TypeAhead::Typing { prefix: "xy".into(), at: f64::NEG_INFINITY };
        assert_eq!(stale.step("z", 1.0), "z");
        assert_eq!(stale, TypeAhead::Typing { prefix: "z".into(), at: 1.0 });

        let rows = ["alpha", "beta", "gamma"];
        assert_eq!(type_select("b", Some(usize::MAX), rows.len(), |i| rows[i]), Some(1));
        assert_eq!(type_select("ga", Some(usize::MAX), rows.len(), |i| rows[i]), Some(2));
        assert_eq!(type_select("a", Some(usize::MAX), usize::MAX, |_| "alpha"), Some(1));
        assert_eq!(type_select("a", Some(usize::MAX - 1), usize::MAX, |_| "alpha"), Some(0));
        assert_eq!(type_select("al", Some(usize::MAX), usize::MAX, |_| "alpha"), Some(0));
    }
}
