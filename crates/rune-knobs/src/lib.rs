//! Live tuning for any Rune app, in the look of a web knobs panel.
//! Knobs live in groups, each tied to the keyed element it tunes. ⌃⌥⌘K (`Ctrl+Alt+Shift+K` on
//! Windows and Linux) opens the panel on the last group used. [`side`] makes it a right-hand side
//! panel that slides in and pushes the page over, every group a section in one scroll; [`layer`]
//! floats it over the window with a searchable group and knob picker. Hovering a group row or
//! header outlines its part of the window. The target button picks a part by pointing at it. With
//! the panel focused (click in it), ↑/↓ pick a knob, ←/→ step it (⇧ for 10×), `/` filters groups
//! and knobs, and Tab or `[` `]` switch groups. Multi-choice knobs with many options open an
//! anchored dropdown menu instead of wrapping across rows. Each group has Random, Reset, Undo,
//! Copy (`name = value` lines) and presets, both declared in code and saved from the panel. Esc
//! closes an open menu first, then the panel.
//!
//! Values are plain `name -> f32`; the app saves `values`, `saved` and `kept` with its other
//! state. [`Knobs::change`] makes an undoable change ([`Knobs::undo`], [`Knobs::redo`]);
//! [`Knobs::keep`] saves the values Revert goes back to and [`Knobs::differs`] marks.
//! The panel is a dev tool: without the `panel` feature, `layer` draws nothing, `key` handles
//! nothing and `get` returns each knob's default, so a shipped build runs on the constants.
//!
//! ```
//! # use rune::{Color, KeyEvent, el};
//! # use rune_knobs::{Group, Knob, Knobs, Style};
//! # struct State { knobs: Knobs }
//! # let s = State { knobs: Knobs::default() };
//! # let (panel, root) = (el(), el());
//! const RIM: Knob = Knob::new("Rim width", 0.0, 3.0, 1.0);
//! const GROUPS: &[Group] = &[Group::new("Panel", "panel", &[RIM])];
//! let panel = panel.border(s.knobs.get(&RIM), Color::WHITE);
//! let _root = root
//!     .child(panel)
//!     .child(rune_knobs::layer(&s.knobs, GROUPS, Style::dark(), |s: &mut State| &mut s.knobs));
//! # fn _on_key(s: &mut State, ev: &KeyEvent) -> bool {
//! // in on_key:
//! if rune_knobs::key(&mut s.knobs, ev) { return true; }
//! # false
//! # }
//! ```

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

mod drag;
#[cfg(feature = "panel")]
mod icons;
mod keys;
mod menu;
#[cfg(feature = "panel")]
mod rows;
#[cfg(feature = "panel")]
mod side;
#[cfg(feature = "panel")]
mod side_list;
mod style;
mod tree;
#[cfg(feature = "panel")]
mod view;

pub use keys::key;
pub use keys::key_groups;
pub use keys::keybind;
pub use keys::next_group_keybind;
pub use keys::prev_group_keybind;
pub use keys::side_key;
#[cfg(feature = "panel")]
pub use side::side;
pub use style::Style;
#[cfg(feature = "panel")]
pub use view::actions;
#[cfg(feature = "panel")]
pub use view::inline;
#[cfg(feature = "panel")]
pub use view::layer;

/// The spring the side panel slides in and out on by default; send ⌃⌥⌘K's commit on
/// [`Knobs::slide`] (`tx.motion(s.knobs.slide())`), so the page moves over with the panel.
pub const SLIDE: rune::Spring = rune::Spring::new(0.3, 0.0);
/// [`SLIDE`] as knobs, for a story that tunes it.
pub const SLIDE_TIME: Knob = Knob::new("Knobs slide", 0.1, 0.8, 0.3).label("Panel slide time");
pub const SLIDE_BOUNCE: Knob = Knob::new("Knobs slide bounce", 0.0, 0.4, 0.0).label("Panel slide bounce");
/// How the side panel lays its groups out, for comparing: a tree of pages and their parts,
/// what's on screen first, or a tab per page.
pub const LAYOUT: Knob = Knob::choice("Knobs layout", &["Tree", "On screen", "Tabs"], 0).label("Panel layout").about("How this panel lists its parts: a folding tree, what's on screen first, or a tab per page");
/// How long a section takes to fold or open.
pub const FOLD_TIME: Knob = Knob::new("Knobs fold", 0.05, 0.6, 0.2).label("Section fold time").about("How long a section of this panel takes to fold or open");
/// The side panel's width until its edge is dragged, and the range it can be dragged in.
pub const SIDE_W: f32 = 340.0;
pub const SIDE_MIN: f32 = 280.0;
pub const SIDE_MAX: f32 = 640.0;

/// A button that does one thing, with the key that does it: see [`actions`].
pub struct Action<S> {
    pub cap: &'static str,
    pub label: &'static str,
    pub run: fn(&mut S, &mut rune::Tx),
}

/// A tunable number. `step` snaps it (0 is continuous); `labels` make it a choice between
/// `min`, `min + 1`, … shown as a segmented control when compact or a dropdown menu otherwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knob {
    /// The knob's key: values and presets are stored under it, so it never changes.
    pub name: &'static str,
    /// What the panel calls it, in plain words, when that differs from `name`.
    pub label: &'static str,
    /// Lower bound. When `min >= max` or `max` is NaN, the range collapses to `min` (falling
    /// back to `max`, `default`, or `0.0` if `min` is NaN). A NaN value clamps to `min`.
    pub min: f32,
    /// Upper bound; see [`Self::min`] when bounds are inverted or NaN.
    pub max: f32,
    pub default: f32,
    pub step: f32,
    pub labels: &'static [&'static str],
    /// One plain line on what it changes, shown while it's hovered or the keyboard is on it.
    pub about: &'static str,
    /// One short line per option of a choice, shown while that option is hovered or picked.
    pub hints: &'static [&'static str],
}

/// What an app says about a knob from one table instead of on the knob: a plainer name, one
/// line on what it changes, and a line per option, keyed by the option's label so a reordered
/// knob keeps them right. Hand the table to [`describe`]; a note wins over the knob's own label,
/// about and hints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub name: &'static str,
    pub label: &'static str,
    pub about: &'static str,
    pub hints: &'static [(&'static str, &'static str)],
}

impl Note {
    pub const fn new(name: &'static str, about: &'static str) -> Self {
        Self { name, label: "", about, hints: &[] }
    }
    pub const fn label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }
    pub const fn hints(mut self, hints: &'static [(&'static str, &'static str)]) -> Self {
        self.hints = hints;
        self
    }
}

static NOTES: std::sync::OnceLock<&'static [Note]> = std::sync::OnceLock::new();

/// Sets the app's notes on its knobs, once; later calls are ignored.
pub fn describe(notes: &'static [Note]) {
    NOTES.set(notes).ok();
}

fn note(name: &str) -> Option<&'static Note> {
    NOTES.get()?.iter().find(|n| n.name == name)
}

impl Knob {
    pub const fn new(name: &'static str, min: f32, max: f32, default: f32) -> Self {
        Self { name, label: "", min, max, default, step: 0.0, labels: &[], about: "", hints: &[] }
    }
    /// Shows the knob as `label` and keeps storing it under its name.
    pub const fn label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }
    /// Says in one plain line what it changes.
    pub const fn about(mut self, about: &'static str) -> Self {
        self.about = about;
        self
    }
    /// One line per option, in order.
    pub const fn hints(mut self, hints: &'static [&'static str]) -> Self {
        self.hints = hints;
        self
    }
    /// What the panel calls it.
    pub fn title(&self) -> &'static str {
        match note(self.name) {
            Some(n) if !n.label.is_empty() => n.label,
            _ if self.label.is_empty() => self.name,
            _ => self.label,
        }
    }
    /// The line on what it changes: its note's, or its own.
    pub fn describe(&self) -> &'static str {
        note(self.name).map(|n| n.about).filter(|a| !a.is_empty()).unwrap_or(self.about)
    }
    /// The line on option `i` of a choice, or "" when there isn't one.
    pub fn hint(&self, i: usize) -> &'static str {
        let own = self.hints.get(i).copied().unwrap_or("");
        let label = self.labels.get(i).copied().unwrap_or("");
        note(self.name).and_then(|n| n.hints.iter().find(|(l, _)| *l == label)).map(|(_, h)| *h).filter(|h| !h.is_empty()).unwrap_or(own)
    }
    pub const fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }
    /// One of `labels`, stored as its index.
    pub const fn choice(name: &'static str, labels: &'static [&'static str], default: usize) -> Self {
        Self { name, label: "", min: 0.0, max: (labels.len().saturating_sub(1)) as f32, default: default as f32, step: 1.0, labels, about: "", hints: &[] }
    }
    fn clamp(&self, v: f32) -> f32 {
        // `!(min < max)` was this test: an inverted or NaN pair has no range to clamp into.
        if self.min.is_nan() || self.max.is_nan() || self.min >= self.max {
            return if !self.min.is_nan() {
                self.min
            } else if !self.max.is_nan() {
                self.max
            } else if !self.default.is_nan() {
                self.default
            } else {
                0.0
            };
        }
        let v = if v.is_nan() { self.min } else { v.clamp(self.min, self.max) };
        if self.step > 0.0 && self.step.is_finite() {
            let snapped = self.min + ((v - self.min) / self.step).round() * self.step;
            if snapped.is_finite() {
                return snapped.min(self.max);
            }
        }
        v
    }
}

/// Values a group starts from, by knob name; knobs it leaves out take their defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub values: &'static [(&'static str, f32)],
}

/// Knobs for one part of the window: `region` is the key of the element they tune.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Group {
    pub name: &'static str,
    pub region: &'static str,
    pub knobs: &'static [Knob],
    pub presets: &'static [Preset],
    /// What the defaults' chip says ("Default"), when they are a version with a name.
    pub default_label: &'static str,
    /// The page this group is a part of ("Item page"), which the side panel folds as one;
    /// empty for a group that stands alone.
    pub under: &'static str,
}

impl Group {
    pub const fn new(name: &'static str, region: &'static str, knobs: &'static [Knob]) -> Self {
        Self { name, region, knobs, presets: &[], default_label: DEFAULT, under: "" }
    }
    /// Files the group under a page: names must still be unique across all groups.
    pub const fn under(mut self, page: &'static str) -> Self {
        self.under = page;
        self
    }
    /// The page it's on: its own name when it stands alone.
    pub fn page(&self) -> &'static str {
        if self.under.is_empty() { self.name } else { self.under }
    }
    pub const fn presets(mut self, presets: &'static [Preset]) -> Self {
        self.presets = presets;
        self
    }
    /// Names the defaults' chip, as knobs' `defaultLabel`: "Native" when the defaults are
    /// what the platform does.
    pub const fn default_label(mut self, label: &'static str) -> Self {
        self.default_label = label;
        self
    }
}

/// A preset saved from the panel.
pub type Saved = Vec<(String, BTreeMap<String, f32>)>;

/// Where a preset's values come from, borrowed, so [`Knobs::drifted`] (run for every preset row
/// and Reset button drawn) and [`Knobs::apply`] read values without building [`Knobs::preset`]'s
/// map of owned `String` keys.
#[derive(Clone, Copy)]
enum PresetSrc<'a> {
    Declared(&'static [(&'static str, f32)]),
    Saved(&'a BTreeMap<String, f32>),
    Default,
}

impl PresetSrc<'_> {
    /// `k`'s value in the preset: the last pair naming it (as `extend` leaves the map), or its
    /// default where the preset leaves it out.
    fn value(self, k: &Knob) -> f32 {
        match self {
            Self::Declared(vals) => vals
                .iter()
                .rev()
                .find(|(n, _)| *n == k.name)
                .map_or(k.default, |&(_, v)| v),
            Self::Saved(vals) => vals.get(k.name).copied().unwrap_or(k.default),
            Self::Default => k.default,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Knobs {
    /// The layer is showing.
    pub open: bool,
    /// Values that were changed; the rest are at their defaults.
    pub values: BTreeMap<String, f32>,
    /// Presets saved from the panel, by group name, in the order they were saved.
    pub saved: BTreeMap<String, Saved>,
    /// The values as last kept with [`Knobs::keep`]: [`Knobs::revert`] goes back to them and
    /// [`Knobs::differs`] marks a knob moved off them. Knobs left out were kept at their
    /// defaults. The app saves it with `values`.
    pub kept: BTreeMap<String, f32>,
    /// The group the panel shows; the last one used, and the first group until one is picked.
    pub group: Option<String>,
    /// Picking a region with the target button: the panel shows no group meanwhile.
    pub picking: bool,
    /// What the app is set to while other values are tried (a storybook sets it as it opens),
    /// by knob name: choice rows mark that option with a dot. Knobs left out get no mark.
    pub settled: Option<BTreeMap<String, f32>>,
    /// The side panel's width as dragged (0 until it is); the app saves it.
    pub width: f32,
    /// Side panel sections folded, and ones opened, by group or page name, while the panel
    /// is open. Opening it again folds everything but the group last opened (see [`show`]).
    ///
    /// [`show`]: Knobs::show
    pub folded: BTreeSet<String>,
    pub unfolded: BTreeSet<String>,
    /// What has been typed to filter the side panel: the filter field's text, kept in step with
    /// it on every edit. Set it with [`Knobs::set_query`] so the field follows.
    pub query: String,
    /// The filter field is editing: `/` (or a click on it) starts, Esc or Return stops. While
    /// it does, the field owns the keys it edits with.
    pub filtering: bool,
    /// The filter field's model: caret, selection, undo. `query` mirrors its text.
    edit: rune::TextEdit,
    /// The page the side panel's Tabs layout shows, once one is picked.
    pub tab: Option<String>,
    /// The side panel's keyboard row.
    at: Option<tree::Node>,
    /// Exclusive popover state for the searchable group picker and multi-choice dropdown menu.
    menu: menu::Menu,
    /// The group whose region is outlined: under the pointer while picking, or hovered in the
    /// group picker or side header.
    hover: Option<String>,
    /// The active knob for the keyboard, and whether the keyboard is driving the panel.
    cursor: usize,
    kbd: bool,
    /// The floating panel's shift from its default top-right dock, in window points.
    /// Persists across toggle open/close within the session and clamps to window bounds on draw.
    panel_offset: [f32; 2],
    /// Shared interior drag phase and live GPU offset for the floating panel header.
    panel_drag: drag::DragState,
    /// The slider under the pointer, and the one being dragged.
    hot: Option<String>,
    /// The option of a choice under the pointer: its knob and index.
    hot_opt: Option<(String, usize)>,
    drag: Option<String>,
    /// The preset each group last applied.
    active: BTreeMap<String, String>,
    undo: VecDeque<BTreeMap<String, f32>>,
    redo: Vec<BTreeMap<String, f32>>,
    seed: u64,
}

impl Knobs {
    /// The side panel's spring, from [`SLIDE_TIME`] and [`SLIDE_BOUNCE`].
    pub fn slide(&self) -> rune::Spring {
        rune::Spring::new(self.get(&SLIDE_TIME), self.get(&SLIDE_BOUNCE))
    }

    pub fn get(&self, k: &Knob) -> f32 {
        if !cfg!(feature = "panel") {
            return k.default;
        }
        k.clamp(self.values.get(k.name).copied().unwrap_or(k.default))
    }
    pub fn set(&mut self, k: &Knob, v: f32) {
        let v = k.clamp(v);
        // A drag sets the same knob every frame: overwrite by borrowed key, allocating only once.
        if let Some(slot) = self.values.get_mut(k.name) {
            *slot = v;
        } else {
            self.values.insert(k.name.to_owned(), v);
        }
    }

    /// The floating panel's offset `[dx, dy]` in window points from its default top-right dock.
    pub fn panel_offset(&self) -> [f32; 2] {
        self.current_panel_offset()
    }
    /// Resets the floating panel back to its default top-right dock position `[0.0, 0.0]`.
    pub fn reset_panel_offset(&mut self) {
        self.panel_offset = [0.0, 0.0];
        self.reset_panel_drag();
    }

    /// The side panel's width, open or not.
    pub fn side_w(&self) -> f32 {
        if self.width > 0.0 { self.width.clamp(SIDE_MIN, SIDE_MAX) } else { SIDE_W }
    }
    /// How much room the side panel takes from the page: its width while open, else 0.
    pub fn side_room(&self) -> f32 {
        if cfg!(feature = "panel") && self.open { self.side_w() } else { 0.0 }
    }
    /// The side panel's fold spring, from [`FOLD_TIME`].
    pub fn fold_spring(&self) -> rune::Spring {
        rune::Spring::new(self.get(&FOLD_TIME), 0.0)
    }
    /// Whether side panel section `name` is folded, given whether it would be by default.
    pub fn is_folded(&self, name: &str, by_default: bool) -> bool {
        if self.folded.contains(name) {
            true
        } else if self.unfolded.contains(name) {
            false
        } else {
            by_default
        }
    }
    /// Folds or opens a side panel section, and remembers it.
    pub fn set_folded(&mut self, name: &str, fold: bool) {
        let (on, off) = if fold {
            (&mut self.folded, &mut self.unfolded)
        } else {
            (&mut self.unfolded, &mut self.folded)
        };
        off.remove(name);
        if !on.contains(name) {
            on.insert(name.to_owned());
        }
    }

    /// Opens the panel. Coming from shut, every section starts folded, a list of all the parts,
    /// except the group last used if it was left open (and so its page).
    pub fn show(&mut self) {
        if !self.open {
            let keep = self.group.as_ref().filter(|g| self.unfolded.contains(g.as_str())).cloned();
            self.folded.clear();
            self.unfolded.clear();
            self.unfolded.extend(keep);
        }
        self.open = true;
        self.picking = false;
        self.kbd = false;
        self.reset_panel_drag();
        self.close_menu();
    }
    /// Starts picking a region of the window with the pointer.
    pub fn pick_region(&mut self) {
        self.close_menu();
        self.picking = true;
        self.hover = None;
    }
    /// The group the panel shows, if not picking.
    pub fn current(&self, groups: &[Group]) -> Option<Group> {
        if self.picking {
            return None;
        }
        self.group.as_deref().and_then(|n| groups.iter().find(|g| g.name == n)).or(groups.first()).copied()
    }
    /// Puts the pointer over knob `name` (and option `option` of a choice), for a still or a test.
    pub fn hover(&mut self, name: &str, option: Option<usize>) {
        name.clone_into(self.hot.get_or_insert_with(String::new));
        self.hot_opt = option.map(|j| (name.to_owned(), j));
    }
    /// Sets the filter's text, in the field and in `query`.
    pub fn set_query(&mut self, q: &str) {
        self.close_menu();
        q.clone_into(&mut self.query);
        self.sync_edit();
    }
    /// Brings the field's text to `query`, if the app changed `query` itself.
    pub(crate) fn sync_edit(&mut self) {
        if self.edit.text != self.query {
            self.edit.replace_text(self.query.clone());
        }
    }
    /// Starts filtering, as `/` does: the field takes focus with its text selected, so typing
    /// replaces it.
    pub fn filter(&mut self, query: &str) {
        self.set_query(query);
        self.start_filter();
    }
    pub(crate) fn start_filter(&mut self) {
        self.close_menu();
        self.sync_edit();
        self.filtering = true;
        self.edit.focused = true;
        self.edit.set_selection(0, self.edit.text.len());
    }
    /// Stops filtering; focus goes back to the panel.
    pub(crate) fn stop_filter(&mut self) {
        self.filtering = false;
        self.edit.focused = false;
    }
    /// The field's model, for [`rune::El::on_edit`].
    #[cfg(feature = "panel")]
    pub(crate) fn edit_mut(&mut self) -> &mut rune::TextEdit {
        &mut self.edit
    }
    /// The field's model as the view draws it.
    #[cfg(feature = "panel")]
    pub(crate) fn edit(&self) -> &rune::TextEdit {
        &self.edit
    }
    /// The field changed: `query` follows.
    #[cfg(feature = "panel")]
    pub(crate) fn edited(&mut self) {
        self.query.clone_from(&self.edit.text);
    }
    pub fn close(&mut self) {
        self.open = false;
        self.picking = false;
        self.kbd = false;
        self.stop_filter();
        self.close_menu();
        self.hot = None;
        self.hot_opt = None;
        self.drag = None;
        self.reset_panel_drag();
    }
    pub fn toggle(&mut self) {
        if self.open { self.close() } else { self.show() }
    }
    /// Shows `group`'s knobs.
    pub fn pick(&mut self, group: &str) {
        if self.group.as_deref() != Some(group) {
            self.cursor = 0;
        }
        group.clone_into(self.group.get_or_insert_with(String::new));
        self.set_folded(group, false);
        self.picking = false;
        self.close_menu();
    }

    /// One step of `d` up or down (⇧ for 10×; a choice moves one option), undoable.
    pub(crate) fn step(&mut self, d: &Knob, up: bool, big: bool) {
        let unit = if !d.labels.is_empty() { 1.0 } else if d.step > 0.0 { d.step } else { (d.max - d.min) / 100.0 };
        let unit = if big && d.labels.is_empty() { unit * 10.0 } else { unit };
        let before = self.get(d);
        self.checkpoint();
        self.set(d, before + if up { unit } else { -unit });
        if self.get(d) == before && self.undo.back() == Some(&self.values) {
            self.undo.pop_back();
        }
    }

    /// Anything Reset would change in `g`.
    pub fn can_reset(&self, g: &Group) -> bool {
        g.knobs.iter().any(|k| (self.get(k) - k.default).abs() > 1e-4) || self.active.get(g.name).is_some_and(|a| self.drifted(g, a))
    }

    /// Remembers the values for Undo, once per change: call it before a change the panel makes
    /// itself (a drag calls it once, as it starts). A new change drops what Redo had.
    pub fn checkpoint(&mut self) {
        if self.undo.back() != Some(&self.values) {
            self.undo.push_back(self.values.clone());
            if self.undo.len() > 100 {
                self.undo.pop_front();
            }
        }
        self.redo.clear();
    }
    /// Sets `k` to `v` so Undo can take it back.
    pub fn change(&mut self, k: &Knob, v: f32) {
        if (self.get(k) - k.clamp(v)).abs() > 1e-6 {
            self.checkpoint();
            self.set(k, v);
        }
    }
    /// Takes back the last change. True if there was one.
    pub fn undo(&mut self) -> bool {
        let Some(v) = self.undo.pop_back() else { return false };
        self.redo.push(std::mem::replace(&mut self.values, v));
        true
    }
    /// Puts back the change Undo took. True if there was one.
    pub fn redo(&mut self) -> bool {
        let Some(v) = self.redo.pop() else { return false };
        self.undo.push_back(std::mem::replace(&mut self.values, v));
        true
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// What `k` was when the values were last kept.
    pub fn kept_value(&self, k: &Knob) -> f32 {
        k.clamp(self.kept.get(k.name).copied().unwrap_or(k.default))
    }
    /// `k` has moved off its kept value.
    pub fn differs(&self, k: &Knob) -> bool {
        (self.get(k) - self.kept_value(k)).abs() > 1e-4
    }
    /// Keeps every value as it is now, as what Revert goes back to.
    pub fn keep(&mut self) {
        self.kept.clone_from(&self.values);
    }
    /// Keeps `knobs` as they are now, the rest as they were kept.
    pub fn keep_some(&mut self, knobs: &[Knob]) {
        for k in knobs {
            match self.values.get(k.name) {
                Some(v) => self.kept.insert(k.name.to_owned(), *v),
                None => self.kept.remove(k.name),
            };
        }
    }
    /// Puts `knobs` back to their kept values, undoably.
    pub fn revert(&mut self, knobs: &[Knob]) {
        if !knobs.iter().any(|k| self.differs(k)) {
            return;
        }
        self.checkpoint();
        for k in knobs {
            match self.kept.get(k.name) {
                Some(v) => self.values.insert(k.name.to_owned(), *v),
                None => self.values.remove(k.name),
            };
        }
    }

    /// Each of `g`'s knobs to a random value in its range.
    pub fn random(&mut self, g: &Group) {
        self.checkpoint();
        if self.seed == 0 {
            self.seed = rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
        }
        for k in g.knobs {
            // xorshift64
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            let f = (self.seed >> 40) as f32 / (1u64 << 24) as f32;
            self.set(k, k.min + f * (k.max - k.min));
        }
    }

    /// Puts one knob back to its default, undoably.
    pub fn reset_knob(&mut self, d: &Knob) {
        if self.values.contains_key(d.name) {
            self.checkpoint();
            self.values.remove(d.name);
        }
    }

    /// Back to the active preset, or, already there, to the defaults.
    pub fn reset(&mut self, g: &Group) {
        let at = self.active.get(g.name).cloned();
        match at {
            Some(name) if self.drifted(g, &name) => self.apply(g, &name),
            _ => {
                self.checkpoint();
                for k in g.knobs {
                    self.values.remove(k.name);
                }
                self.active.remove(g.name);
            }
        }
    }

    /// A preset's values for every knob in `g`, defaults filled in; "Default" is the defaults.
    pub fn preset(&self, g: &Group, name: &str) -> Option<BTreeMap<String, f32>> {
        let mut out: BTreeMap<String, f32> = g.knobs.iter().map(|k| (k.name.to_owned(), k.default)).collect();
        if let Some(p) = g.presets.iter().find(|p| p.name == name) {
            out.extend(p.values.iter().map(|(n, v)| ((*n).to_owned(), *v)));
        } else if let Some((_, v)) = self.saved.get(g.name).and_then(|s| s.iter().find(|(n, _)| n == name)) {
            out.extend(v.iter().filter(|(n, _)| g.knobs.iter().any(|k| k.name == *n)).map(|(n, v)| (n.clone(), *v)));
        } else if name != DEFAULT {
            return None;
        }
        Some(out)
    }
    /// Where preset `name` takes its values from, in [`Knobs::preset`]'s order; `None` for none.
    fn preset_src(&self, g: &Group, name: &str) -> Option<PresetSrc<'_>> {
        if let Some(p) = g.presets.iter().find(|p| p.name == name) {
            Some(PresetSrc::Declared(p.values))
        } else if let Some((_, v)) = self
            .saved
            .get(g.name)
            .and_then(|s| s.iter().find(|(n, _)| n == name))
        {
            Some(PresetSrc::Saved(v))
        } else {
            (name == DEFAULT).then_some(PresetSrc::Default)
        }
    }
    pub fn apply(&mut self, g: &Group, name: &str) {
        let Some(src) = self.preset_src(g, name) else {
            return;
        };
        // `checkpoint` and `set` need `self` mutably, so read the values out first.
        let vals: Vec<f32> = g.knobs.iter().map(|k| src.value(k)).collect();
        self.checkpoint();
        for (k, v) in g.knobs.iter().zip(vals) {
            if v == k.default {
                self.values.remove(k.name);
            } else {
                self.set(k, v);
            }
        }
        if name == DEFAULT {
            self.active.remove(g.name);
        } else {
            self.active.insert(g.name.to_owned(), name.to_owned());
        }
    }
    /// The preset `g` last applied ("Default" if none).
    pub fn active(&self, g: &Group) -> &str {
        self.active.get(g.name).map_or(DEFAULT, |s| s.as_str())
    }
    /// The values have moved off preset `name`.
    pub fn drifted(&self, g: &Group, name: &str) -> bool {
        let Some(src) = self.preset_src(g, name) else {
            return false;
        };
        g.knobs
            .iter()
            .any(|k| (self.get(k) - k.clamp(src.value(k))).abs() > 1e-4)
    }
    /// Saves `g`'s values as a new preset and makes it active.
    pub fn save(&mut self, g: &Group) -> String {
        let vals = g.knobs.iter().map(|k| (k.name.to_owned(), self.get(k))).collect();
        let list = self.saved.entry(g.name.to_owned()).or_default();
        let mut name = String::with_capacity(12);
        for n in 1u64.. {
            name.clear();
            write!(name, "Saved {n}").ok();
            if !list.iter().any(|(s, _)| *s == name) {
                break;
            }
        }
        list.push((name.clone(), vals));
        self.active.insert(g.name.to_owned(), name.clone());
        name
    }
    pub fn delete(&mut self, g: &Group, name: &str) {
        if let Some(list) = self.saved.get_mut(g.name) {
            list.retain(|(n, _)| n != name);
        }
        if self.active.get(g.name).is_some_and(|a| a == name) {
            self.active.remove(g.name);
        }
    }

    /// `name = value` lines for `g`'s knobs; a choice adds its label.
    pub fn code(&self, g: &Group) -> String {
        let mut out = String::with_capacity(g.knobs.len().saturating_mul(24));
        let mut num = String::with_capacity(16);
        for (i, k) in g.knobs.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let v = self.get(k);
            num.clear();
            write!(num, "{v:.3}").ok();
            let trimmed = num.trim_end_matches('0').trim_end_matches('.');
            let trimmed = if trimmed == "-0" { "0" } else { trimmed };
            match k.labels.get(v as usize) {
                Some(label) => {
                    write!(out, "{} = {trimmed} ({label})", k.name).ok();
                }
                None => {
                    write!(out, "{} = {trimmed}", k.name).ok();
                }
            }
        }
        out
    }
}

const DEFAULT: &str = "Default";

/// Without the `panel` feature the layer is an empty element.
#[cfg(not(feature = "panel"))]
pub fn layer<S: 'static>(_: &Knobs, _: &'static [Group], _: Style, _: fn(&mut S) -> &mut Knobs) -> rune::El {
    rune::el().key("knobs-layer").unmirrored().dir(rune::Direction::Ltr)
}

#[cfg(not(feature = "panel"))]
pub fn inline<S: 'static>(_: &Knobs, _: &'static [Group], _: Style, _: fn(&mut S) -> &mut Knobs, _: bool) -> rune::El {
    rune::el().key("knobs-panel")
}

/// Without the `panel` feature the page shows alone.
#[cfg(not(feature = "panel"))]
pub fn side<S: 'static>(page: rune::El, _: &Knobs, _: &'static [Group], _: Style, _: fn(&mut S) -> &mut Knobs) -> rune::El {
    page
}

#[cfg(not(feature = "panel"))]
pub fn actions<S: 'static>(_: Style, _: &[Action<S>]) -> rune::El {
    rune::el().key("knobs-actions")
}

#[cfg(all(test, feature = "panel"))]
#[path = "tests.rs"]
mod tests;