//! Roving keyboard focus and list navigation with disabled-item skipping, RTL support, and
//! type-ahead matching.

use rune::{Direction, Key, KeyEvent};

use crate::list_nav::{NavStep, TypeAhead, allows_list_mods, lowercase_starts_with};

/// Which arrow keys step through a roving focus group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RovingAxis {
    /// `Up` and `Down` step backward and forward (listboxes, menus, trees).
    #[default]
    Vertical,
    /// `Left` and `Right` step backward and forward, inverting automatically under
    /// [`Direction::Rtl`] (horizontal tabs, toolbars, segmented controls).
    Horizontal,
    /// Both vertical and horizontal arrows step backward and forward, with horizontal arrows
    /// inverting under [`Direction::Rtl`].
    Both,
}

impl RovingAxis {
    pub(crate) fn matches_unmodified_arrow(self, ev: &KeyEvent) -> bool {
        if ev.mods != rune::Mods::default() {
            return false;
        }
        match ev.key {
            Key::Up | Key::Down => matches!(self, Self::Vertical | Self::Both),
            Key::Left | Key::Right => matches!(self, Self::Horizontal | Self::Both),
            _ => false,
        }
    }
}

/// The result of feeding a [`KeyEvent`] into [`RovingFocus::handle_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RovingOutcome {
    /// Focus moved to the enabled item at this index.
    Moved(usize),
    /// The user activated the enabled item at this index (`Enter`, or `Space` when enabled).
    Activate(usize),
    /// The user pressed `Escape`.
    Escape,
    /// The key event did not match this roving group.
    Ignored,
}

/// Roving keyboard focus controller for composite widgets (listboxes, menus, tabs, toolbars,
/// radio groups).
///
/// Tracks the active item index and type-ahead prefix buffer, skips disabled items on every
/// motion (`Up`/`Down`/`Left`/`Right`, `Home`, `End`, `PageUp`, `PageDown`, and type-ahead),
/// and respects `wrap` and text direction (`Direction::Rtl`).
#[derive(Clone, Debug, PartialEq)]
pub struct RovingFocus {
    active: Option<usize>,
    axis: RovingAxis,
    wrap: bool,
    page_size: usize,
    space_activates: bool,
    require_active: bool,
    type_ahead_enabled: bool,
    type_ahead: TypeAhead,
}

/// Convenience alias for [`RovingFocus`] in list-oriented call sites.
pub type ListNav = RovingFocus;

impl Default for RovingFocus {
    fn default() -> Self {
        Self::new()
    }
}

impl RovingFocus {
    /// Creates a vertical roving focus controller that wraps at ends with page size 10,
    /// Space activation off, and type-ahead on.
    pub fn new() -> Self {
        Self {
            active: None,
            axis: RovingAxis::Vertical,
            wrap: true,
            page_size: 10,
            space_activates: false,
            require_active: false,
            type_ahead_enabled: true,
            type_ahead: TypeAhead::default(),
        }
    }

    /// Creates a vertical roving focus controller (listboxes, menus).
    pub fn vertical() -> Self {
        Self::new().axis(RovingAxis::Vertical)
    }

    /// Creates a horizontal roving focus controller (tabs, toolbars).
    pub fn horizontal() -> Self {
        Self::new().axis(RovingAxis::Horizontal)
    }

    /// Creates a bidirectional roving focus controller (radio groups, grids).
    pub fn both() -> Self {
        Self::new().axis(RovingAxis::Both)
    }

    /// Sets which arrow keys move focus.
    pub fn axis(mut self, axis: RovingAxis) -> Self {
        self.axis = axis;
        self
    }

    /// Sets the initially active index.
    pub fn active(mut self, index: Option<usize>) -> Self {
        self.active = index;
        self
    }

    /// Whether arrow navigation wraps around from the last enabled item to the first and vice
    /// versa (default `true`). `Home`, `End`, `PageUp`, and `PageDown` always clamp.
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Sets how many items `PageUp` and `PageDown` jump (clamped to at least 1).
    pub fn page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size.max(1);
        self
    }

    /// Whether pressing `Space` emits [`RovingOutcome::Activate`] in addition to `Enter`.
    pub fn space_activates(mut self, enabled: bool) -> Self {
        self.space_activates = enabled;
        self
    }

    /// Whether `Enter` (and `Space` when [`Self::space_activates`] is enabled) requires an already
    /// active, enabled item instead of falling back to the first enabled item (default `false`).
    pub fn require_active(mut self, required: bool) -> Self {
        self.require_active = required;
        self
    }

    /// Enables or disables printable-character type-ahead jumping (default `true`).
    pub fn type_ahead_enabled(mut self, enabled: bool) -> Self {
        self.type_ahead_enabled = enabled;
        self
    }

    /// Returns the currently active index, if any.
    pub fn current(&self) -> Option<usize> {
        self.active
    }

    /// Updates the active index directly and resets any in-flight type-ahead prefix.
    pub fn set_active(&mut self, index: Option<usize>) {
        self.active = index;
        self.type_ahead.reset();
    }

    /// Returns whether type-ahead is enabled and a non-empty prefix is still live at `now`.
    pub fn is_type_ahead_active(&self, now: f64) -> bool {
        self.type_ahead_enabled && self.type_ahead.is_active(now)
    }

    /// Clears the type-ahead prefix buffer.
    pub fn reset_type_ahead(&mut self) {
        self.type_ahead.reset();
    }

    pub(crate) fn with_type_ahead(mut self, type_ahead: TypeAhead) -> Self {
        self.type_ahead = type_ahead;
        self
    }

    pub(crate) fn into_type_ahead(self) -> TypeAhead {
        self.type_ahead
    }

    /// First enabled index in `0..len`.
    pub fn first_enabled(len: usize, is_disabled: impl Fn(usize) -> bool) -> Option<usize> {
        (0..len).find(|&i| !is_disabled(i))
    }

    /// Last enabled index in `0..len`.
    pub fn last_enabled(len: usize, is_disabled: impl Fn(usize) -> bool) -> Option<usize> {
        (0..len).rfind(|&i| !is_disabled(i))
    }

    /// Resolves `step` from the current active index across `len` items, skipping disabled items,
    /// and updates `self.active` when an enabled target exists.
    pub fn step(&mut self, step: NavStep, len: usize, is_disabled: impl Fn(usize) -> bool) -> Option<usize> {
        self.type_ahead.reset();
        let next = resolve_step(self.active, step, len, self.wrap, &is_disabled)?;
        self.active = Some(next);
        Some(next)
    }

    /// Jumps to the next enabled item matching typed `text` at clock time `now` (seconds),
    /// accumulating multi-character prefixes and cycling repeated characters.
    #[inline]
    pub fn type_ahead<'a>(
        &mut self,
        text: &str,
        now: f64,
        len: usize,
        label_at: impl Fn(usize) -> &'a str,
        is_disabled: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        self.type_ahead_inner(text, now, len, &label_at, &is_disabled)
    }

    fn type_ahead_inner<'a>(
        &mut self,
        text: &str,
        now: f64,
        len: usize,
        label_at: &dyn Fn(usize) -> &'a str,
        is_disabled: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        let live_space = text == " " && self.type_ahead.is_active(now);
        if len == 0 || (text.trim().is_empty() && !live_space) {
            return None;
        }
        let prefix = self.type_ahead.step(text, now);
        let first = prefix.chars().next()?;
        let cycle = prefix.chars().all(|c| c == first);
        let needle = if cycle { &prefix[..first.len_utf8()] } else { prefix.as_str() };
        let start = match self.active {
            Some(r) if cycle => (r % len + 1) % len,
            Some(r) => r % len,
            None => 0,
        };
        let found = (0..len)
            .map(|k| if k < len - start { start + k } else { k - (len - start) })
            .find(|&r| {
            if is_disabled(r) {
                return false;
            }
            let l = label_at(r);
            if l.is_ascii() && needle.is_ascii() {
                l.len() >= needle.len() && l.as_bytes()[..needle.len()].eq_ignore_ascii_case(needle.as_bytes())
            } else {
                lowercase_starts_with(l, needle)
            }
        });
        if let Some(idx) = found {
            self.active = Some(idx);
        }
        found
    }

    /// Processes a [`KeyEvent`] using the configured axis, text direction, wrapping, and
    /// type-ahead settings, skipping disabled items.
    #[inline]
    pub fn handle_key<'a>(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        now: f64,
        len: usize,
        label_at: impl Fn(usize) -> &'a str,
        is_disabled: impl Fn(usize) -> bool,
    ) -> RovingOutcome {
        self.handle_key_inner(ev, dir, now, len, &label_at, &is_disabled)
    }

    fn handle_key_inner<'a>(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        now: f64,
        len: usize,
        label_at: &dyn Fn(usize) -> &'a str,
        is_disabled: &dyn Fn(usize) -> bool,
    ) -> RovingOutcome {
        if ev.key == Key::Escape && ev.mods == rune::Mods::default() {
            self.type_ahead.reset();
            return RovingOutcome::Escape;
        }
        if !allows_list_mods(ev.mods) || ev.mods.cmd {
            return RovingOutcome::Ignored;
        }

        // Shift+text can still type-select uppercase letters; Shift+arrows are ignored.
        if ev.mods.shift {
            if self.type_ahead_enabled
                && let Key::Text(t) = &ev.key
                && (!t.trim().is_empty() || (t == " " && self.type_ahead.is_active(now)))
                && let Some(idx) = self.type_ahead_inner(t, now, len, label_at, is_disabled)
            {
                return RovingOutcome::Moved(idx);
            }
            return RovingOutcome::Ignored;
        }

        let (back_h, fwd_h) = match dir {
            Direction::Rtl => (Key::Right, Key::Left),
            _ => (Key::Left, Key::Right),
        };
        let step = match &ev.key {
            Key::Up if matches!(self.axis, RovingAxis::Vertical | RovingAxis::Both) => Some(NavStep::Up),
            Key::Down if matches!(self.axis, RovingAxis::Vertical | RovingAxis::Both) => Some(NavStep::Down),
            k if matches!(self.axis, RovingAxis::Horizontal | RovingAxis::Both) && *k == back_h => Some(NavStep::Up),
            k if matches!(self.axis, RovingAxis::Horizontal | RovingAxis::Both) && *k == fwd_h => Some(NavStep::Down),
            Key::Home => Some(NavStep::Home),
            Key::End => Some(NavStep::End),
            Key::PageUp => Some(NavStep::PageUp(self.page_size)),
            Key::PageDown => Some(NavStep::PageDown(self.page_size)),
            _ => None,
        };
        if let Some(step) = step {
            return match self.step(step, len, is_disabled) {
                Some(idx) => RovingOutcome::Moved(idx),
                None => RovingOutcome::Ignored,
            };
        }

        let is_space = matches!(&ev.key, Key::Text(t) if t == " ");
        let live_space = is_space && self.type_ahead_enabled && self.type_ahead.is_active(now);
        let activate = ev.key == Key::Enter || (self.space_activates && is_space && !live_space);
        if activate {
            self.type_ahead.reset();
            let target = self
                .active
                .filter(|&i| i < len && !is_disabled(i))
                .or_else(|| {
                    (!self.require_active)
                        .then(|| Self::first_enabled(len, is_disabled))
                        .flatten()
                });
            return match target {
                Some(idx) => {
                    self.active = Some(idx);
                    RovingOutcome::Activate(idx)
                }
                None => RovingOutcome::Ignored,
            };
        }

        if self.type_ahead_enabled
            && let Key::Text(t) = &ev.key
            && (!t.trim().is_empty() || live_space)
            && let Some(idx) = self.type_ahead_inner(t, now, len, label_at, is_disabled)
        {
            return RovingOutcome::Moved(idx);
        }

        RovingOutcome::Ignored
    }
}

fn resolve_step(
    at: Option<usize>,
    step: NavStep,
    len: usize,
    wrap: bool,
    is_disabled: &impl Fn(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let valid_at = at.filter(|&i| i < len);
    match step {
        NavStep::Home => (0..len).find(|&i| !is_disabled(i)),
        NavStep::End => (0..len).rfind(|&i| !is_disabled(i)),
        NavStep::Down => match valid_at {
            None => (0..len).find(|&i| !is_disabled(i)),
            Some(cur) => {
                if let Some(next) = ((cur + 1)..len).find(|&i| !is_disabled(i)) {
                    Some(next)
                } else if wrap {
                    (0..=cur).find(|&i| !is_disabled(i))
                } else {
                    (!is_disabled(cur)).then_some(cur).or_else(|| (0..cur).rfind(|&i| !is_disabled(i)))
                }
            }
        },
        NavStep::Up => match valid_at {
            None => (0..len).rfind(|&i| !is_disabled(i)),
            Some(cur) => {
                if let Some(prev) = (0..cur).rfind(|&i| !is_disabled(i)) {
                    Some(prev)
                } else if wrap {
                    (cur..len).rfind(|&i| !is_disabled(i))
                } else {
                    (!is_disabled(cur)).then_some(cur).or_else(|| ((cur + 1)..len).find(|&i| !is_disabled(i)))
                }
            }
        },
        NavStep::PageDown(page) => {
            let page = page.max(1);
            let target = valid_at.map_or(0, |cur| cur.saturating_add(page).min(len - 1));
            (target..len)
                .find(|&i| !is_disabled(i))
                .or_else(|| (0..target).rfind(|&i| !is_disabled(i)))
        }
        NavStep::PageUp(page) => {
            let page = page.max(1);
            let target = valid_at.map_or(0, |cur| cur.saturating_sub(page));
            (0..=target)
                .rfind(|&i| !is_disabled(i))
                .or_else(|| ((target + 1)..len).find(|&i| !is_disabled(i)))
        }
    }
}
