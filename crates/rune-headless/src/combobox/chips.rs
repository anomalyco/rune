//! Multi-select chip render slots, localizable remove/removal labels, and WAI-ARIA token-field
//! chip keyboard navigation helpers shared between `rune-headless` and `rune-kit-core`.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use rune::{Direction, El, Key, KeyEvent, LiveRegion, Mods, ScrollSpec, Tx, TxHandler, el};

use super::{ComboboxOption, ComboboxState, combobox_chip_key, combobox_chip_remove_key};

/// State passed to [`Combobox::render_chip`](super::Combobox::render_chip) and
/// [`Combobox::render_chip_with`](super::Combobox::render_chip_with) callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComboboxChipState<'a> {
    /// Zero-based position inside the ordered selected chip list.
    pub index: usize,
    /// Stable selected option identifier.
    pub id: &'a str,
    /// Resolved display label for this chip (honouring `selected_labels` and raw `id` fallback).
    pub label: &'a str,
    /// Matching [`ComboboxOption`] when present in the current `options` slice (`None` when
    /// omitted under `external_filter(true)` or split `build_trigger`).
    pub option: Option<&'a ComboboxOption>,
    /// Whether this chip currently holds roving keyboard focus (`ComboboxState::focused_chip`).
    pub focused: bool,
    /// Whether the owning combobox is disabled.
    pub disabled: bool,
    /// Whether the owning combobox is effectively read-only.
    ///
    /// `disabled(true)` overrides `read_only(true)`, so `read_only` is `false` when `disabled` is
    /// `true`, matching existing built-in chip rendering.
    pub read_only: bool,
}

/// Localizable accessible labels and polite live-region announcements for multi-select chips.
///
/// [`Default`] matches the built-in English strings verbatim (`"Remove {label}"` for each chip's
/// remove button and `"Removed {label}"` for polite removal announcements).
///
/// ```
/// # use rune_headless::ComboboxLabels;
/// let de = ComboboxLabels::new()
///     .remove_pattern("{label} entfernen")
///     .removed_pattern("{label} entfernt");
/// assert_eq!(de.remove_label("Rust"), "Rust entfernen");
/// assert_eq!(de.removed_announcement("Rust").as_deref(), Some("Rust entfernt"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComboboxLabels {
    remove: Cow<'static, str>,
    remove_pattern: Option<Cow<'static, str>>,
    removed: Cow<'static, str>,
    removed_pattern: Option<Cow<'static, str>>,
    announce_removals: bool,
}

impl Default for ComboboxLabels {
    fn default() -> Self {
        Self {
            remove: Cow::Borrowed("Remove"),
            remove_pattern: None,
            removed: Cow::Borrowed("Removed"),
            removed_pattern: None,
            announce_removals: true,
        }
    }
}

impl ComboboxLabels {
    /// Creates default English chip labels (`"Remove {label}"` / `"Removed {label}"`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the verb/prefix used before each chip label for its remove button's accessible name
    /// (`"{remove} {label}"`; default `"Remove"`). Clears any prior [`Self::remove_pattern`].
    pub fn remove(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.remove = label.into();
        self.remove_pattern = None;
        self
    }

    /// Formats each chip remove button's accessible name from a template containing `{label}`
    /// (for example `"{label} entfernen"`). Overrides [`Self::remove`].
    pub fn remove_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.remove_pattern = Some(pattern.into());
        self
    }

    /// Sets the prefix used before each chip label for polite live-region removal announcements
    /// (`"{removed} {label}"`; default `"Removed"`). Re-enables announcements if previously
    /// disabled via [`Self::no_announcements`] and clears any prior [`Self::removed_pattern`].
    pub fn removed(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.removed = label.into();
        self.removed_pattern = None;
        self.announce_removals = true;
        self
    }

    /// Formats polite live-region removal announcements from a template containing `{label}`
    /// (for example `"{label} entfernt"`). Re-enables announcements if previously disabled via
    /// [`Self::no_announcements`] and overrides [`Self::removed`].
    pub fn removed_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.removed_pattern = Some(pattern.into());
        self.announce_removals = true;
        self
    }

    /// Suppresses polite live-region announcements when chips are removed.
    pub fn no_announcements(mut self) -> Self {
        self.announce_removals = false;
        self
    }

    /// Resolves the accessible name for a chip remove button displaying `item_label`.
    pub fn remove_label(&self, item_label: &str) -> String {
        if let Some(pattern) = &self.remove_pattern {
            return pattern.replace("{label}", item_label);
        }
        if self.remove.is_empty() {
            item_label.to_owned()
        } else {
            format!("{} {item_label}", self.remove)
        }
    }

    /// Resolves the polite live-region announcement text emitted when a chip displaying
    /// `item_label` is removed, or `None` when announcements are disabled or blank.
    pub fn removed_announcement(&self, item_label: &str) -> Option<String> {
        if !self.announce_removals {
            return None;
        }
        let text = if let Some(pattern) = &self.removed_pattern {
            pattern.replace("{label}", item_label)
        } else if self.removed.trim().is_empty() {
            return None;
        } else {
            format!("{} {item_label}", self.removed)
        };
        (!text.trim().is_empty()).then_some(text)
    }
}

/// Pre-wired remove-button handle passed to
/// [`Combobox::render_chip_with`](super::Combobox::render_chip_with).
///
/// Call [`Self::bind`] on your remove button element to stamp `{key}-chip-remove-{id}`,
/// `role("button")`, the localized accessible label, disabled state, `.focusable(false)` (keeping
/// the button in the accessibility tree for pointer/AT activation without adding a Tab stop), and
/// the disabled-safe removal + polite live-region announcement press handler.
pub struct ComboboxChipRemove {
    key: String,
    label: String,
    announcement: Option<String>,
    disabled: bool,
    on_press: Option<TxHandler>,
}

impl ComboboxChipRemove {
    /// Creates a pre-wired chip remove handle for option `id` inside combobox `key`.
    pub fn new(
        key: &str,
        id: &str,
        label: impl Into<String>,
        announcement: Option<String>,
        disabled: bool,
        on_remove: Option<TxHandler>,
    ) -> Self {
        Self {
            key: combobox_chip_remove_key(key, id),
            label: label.into(),
            announcement,
            disabled,
            on_press: on_remove,
        }
    }

    /// Localized accessible label for this chip's remove button (for example `"Remove Rust"`).
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns whether this chip's remove button is disabled (for example when the owning combobox
    /// is disabled or read-only).
    #[inline]
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Wires `button` with canonical key, `role("button")`, localized label, disabled state,
    /// `.focusable(false)` (preserving the accessibility node without adding a Tab stop), and the
    /// removal + polite announcement press handler.
    pub fn bind(self, button: El) -> El {
        let mut btn = button
            .key(self.key)
            .role("button")
            .label(self.label)
            .disabled(self.disabled)
            .focusable(false);
        if !self.disabled {
            if let Some(handler) = self.on_press {
                let announcement = self.announcement;
                btn = btn.chain_on_press(TxHandler::from_erased(move |s, tx| {
                    if let Some(msg) = &announcement {
                        tx.announce(msg.clone(), LiveRegion::Polite);
                    }
                    handler.call(s, tx);
                }));
            } else {
                btn = btn.chain_on_press(TxHandler::any(|_| {}));
            }
        }
        btn
    }
}

/// Result of routing a focused chip's [`KeyEvent`] through [`handle_combobox_chip_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComboboxChipKeyOutcome {
    /// Key was not handled by chip navigation and should continue bubbling (for example `Escape`
    /// or `Tab`).
    Ignored,
    /// Key was consumed (roving focus move, boundary clamp, or key-repeat delete guard).
    Handled,
    /// Non-repeat `Backspace` or `Delete` requested removal of this chip's stable ID after moving
    /// focus to the next target and emitting any polite removal announcement.
    Remove(String),
}

fn value_trigger_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + "-value-trigger".len());
    out.push_str(key);
    out.push_str("-value-trigger");
    out
}

fn focus_chip(state: &mut ComboboxState, key: &str, id: &str, tx: &mut Tx) {
    state.set_focused_chip(Some(id.to_owned()));
    tx.focus(combobox_chip_key(key, id), true);
}

fn return_focus_from_chips(state: &mut ComboboxState, key: &str, open: bool, tx: &mut Tx) {
    state.set_focused_chip(None);
    if open {
        state.search.focused = true;
    } else {
        state.search.focused = false;
        tx.focus(value_trigger_key(key), true);
    }
}

/// Handles roving keyboard navigation (`Left`/`Right` respecting [`Direction::Rtl`], `Home`/`End`)
/// and non-repeat `Backspace`/`Delete` removal on a focused multi-select chip at `index`.
pub fn handle_combobox_chip_key(
    state: &mut ComboboxState,
    key: &str,
    selected: &[String],
    index: usize,
    label: &str,
    labels: &ComboboxLabels,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> ComboboxChipKeyOutcome {
    let open = state.is_open();
    handle_combobox_chip_key_with(state, key, selected, index, label, labels, ev, tx, open)
}

/// Variant of [`handle_combobox_chip_key`] taking the effective popover `open` state (for example
/// `!disabled && !read_only && state.is_open()`) so exiting the trailing chip while an overlay is
/// suppressed returns focus to the trigger instead of targeting an unmounted search field.
pub fn handle_combobox_chip_key_with(
    state: &mut ComboboxState,
    key: &str,
    selected: &[String],
    index: usize,
    label: &str,
    labels: &ComboboxLabels,
    ev: &KeyEvent,
    tx: &mut Tx,
    open: bool,
) -> ComboboxChipKeyOutcome {
    if ev.mods != Mods::default() || index >= selected.len() {
        return ComboboxChipKeyOutcome::Ignored;
    }
    let rtl = tx.key_direction() == Direction::Rtl;
    let (prev_key, next_key) = if rtl { (Key::Right, Key::Left) } else { (Key::Left, Key::Right) };
    if ev.key == prev_key {
        if index > 0 {
            focus_chip(state, key, &selected[index - 1], tx);
        }
        return ComboboxChipKeyOutcome::Handled;
    }
    if ev.key == next_key {
        if index + 1 < selected.len() {
            focus_chip(state, key, &selected[index + 1], tx);
        } else {
            return_focus_from_chips(state, key, open, tx);
        }
        return ComboboxChipKeyOutcome::Handled;
    }
    match ev.key {
        Key::Home => {
            if let Some(first) = selected.first() {
                focus_chip(state, key, first, tx);
            }
            ComboboxChipKeyOutcome::Handled
        }
        Key::End => {
            if let Some(last) = selected.last() {
                focus_chip(state, key, last, tx);
            }
            ComboboxChipKeyOutcome::Handled
        }
        Key::Backspace | Key::Delete => {
            if tx.key_repeat() {
                return ComboboxChipKeyOutcome::Handled;
            }
            if index > 0 {
                focus_chip(state, key, &selected[index - 1], tx);
            } else if index + 1 < selected.len() {
                focus_chip(state, key, &selected[index + 1], tx);
            } else {
                return_focus_from_chips(state, key, open, tx);
            }
            if let Some(msg) = labels.removed_announcement(label) {
                tx.announce(msg, LiveRegion::Polite);
            }
            ComboboxChipKeyOutcome::Remove(selected[index].clone())
        }
        _ => ComboboxChipKeyOutcome::Ignored,
    }
}

/// Preview-phase search-input key handler entering the trailing selected chip on `Left` (`Right`
/// in RTL) — or on non-repeat `Backspace` when `backspace_focuses_chip` is `true` — whenever IME
/// preedit is inactive, no modifiers are held, and the search caret is collapsed at byte `0`.
///
/// Clears `state.search.focused = false` in the same handler turn as `tx.focus(...)` so
/// `keep_focus` does not hold focus on the text input.
pub fn handle_combobox_search_preview_key(
    state: &mut ComboboxState,
    key: &str,
    selected: &[String],
    backspace_focuses_chip: bool,
    direction: Direction,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if state.focused_chip().is_some_and(|id| !selected.iter().any(|s| s == id)) {
        state.set_focused_chip(None);
    }
    if selected.is_empty()
        || state.search.preedit().is_some()
        || ev.mods != Mods::default()
        || state.search.anchor != 0
        || state.search.focus != 0
    {
        return false;
    }
    let rtl = tx.key_direction() == Direction::Rtl || direction == Direction::Rtl;
    let enter_key = if rtl { Key::Right } else { Key::Left };
    let enter_by_arrow = ev.key == enter_key;
    let enter_by_backspace = backspace_focuses_chip && ev.key == Key::Backspace;
    if !enter_by_arrow && !enter_by_backspace {
        return false;
    }
    if enter_by_backspace && tx.key_repeat() {
        return true;
    }
    let Some(last) = selected.last() else {
        return false;
    };
    state.search.focused = false;
    focus_chip(state, key, last, tx);
    true
}

/// Closed-trigger key handler entering the trailing selected chip on `Left` (`Right` in RTL)
/// when the multi-select trigger itself holds focus and at least one chip is selected.
pub fn handle_combobox_trigger_chip_key(
    state: &mut ComboboxState,
    key: &str,
    selected: &[String],
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let open = state.is_open();
    handle_combobox_trigger_chip_key_with(state, key, selected, ev, tx, open)
}

/// Variant of [`handle_combobox_trigger_chip_key`] taking the effective popover `open` state (for
/// example `!disabled && !read_only && state.is_open()`) so arrow-key entry into chips remains
/// available when a read-only combobox suppresses a programmatically opened overlay.
pub fn handle_combobox_trigger_chip_key_with(
    state: &mut ComboboxState,
    key: &str,
    selected: &[String],
    ev: &KeyEvent,
    tx: &mut Tx,
    open: bool,
) -> bool {
    if state.focused_chip().is_some_and(|id| !selected.iter().any(|s| s == id)) {
        state.set_focused_chip(None);
    }
    if open
        || selected.is_empty()
        || ev.mods != Mods::default()
        || !tx.key_on_focused()
    {
        return false;
    }
    let rtl = tx.key_direction() == Direction::Rtl;
    let enter_key = if rtl { Key::Right } else { Key::Left };
    if ev.key != enter_key {
        return false;
    }
    let Some(last) = selected.last() else {
        return false;
    };
    focus_chip(state, key, last, tx);
    true
}

/// Zero-size, accessibility-hidden observer mounted inside an open multi-select popover surface
/// so preview-phase search-field key handlers read the live inherited [`Direction`] (`Ltr`/`Rtl`)
/// without committing the view.
pub fn combobox_dir_probe(dir: Rc<Cell<Direction>>) -> El {
    el().key("surface-dir-probe")
        .role("none")
        .pin(Some(0.0), None, None, Some(0.0))
        .size(0.0, 0.0)
        .a11y_hidden()
        .focusable(false)
        .scroll(ScrollSpec::default())
        .on_scroll_offset(move |pos| dir.set(pos.direction))
}