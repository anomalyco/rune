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

#[cfg(feature = "panel")]
use std::collections::VecDeque;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(feature = "panel")]
mod drag;
#[cfg(feature = "panel")]
mod icons;
mod keys;
#[cfg(feature = "panel")]
mod lens;
#[cfg(feature = "panel")]
mod menu;
mod presets;
#[cfg(feature = "panel")]
mod rows;
#[cfg(feature = "panel")]
mod side;
#[cfg(feature = "panel")]
mod side_list;
mod state;
mod style;
#[cfg(feature = "panel")]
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
    /// Lower bound. When `min >= max` or either bound is NaN, the range collapses to the first
    /// finite value among `min`, `max`, `default`, and `0.0`; ordered infinite bounds clamp to
    /// `[-f32::MAX, f32::MAX]`. A NaN value clamps to the effective lower bound.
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
    /// Zero-based index into [`Self::labels`] for stored value `v` (relative to [`Self::min`]),
    /// clamped to the valid option range.
    pub(crate) fn choice_index(&self, v: f32) -> usize {
        let last = self.labels.len().saturating_sub(1);
        if last == 0 || !v.is_finite() || !self.min.is_finite() {
            return 0;
        }
        let offset = (v as f64 - self.min as f64).round();
        if !offset.is_finite() || offset <= 0.0 {
            return 0;
        }
        (offset as usize).min(last)
    }
    /// Stored value for zero-based option `idx` of a choice (relative to [`Self::min`]).
    #[cfg(feature = "panel")]
    pub(crate) fn choice_value(&self, idx: usize) -> f32 {
        if !self.min.is_finite() {
            return self.clamp(self.min);
        }
        let idx = idx.min(self.labels.len().saturating_sub(1));
        self.min + idx as f32
    }
    /// Finite `(lo, hi)` bounds (`lo <= hi`). NaN or inverted bounds collapse to the first finite
    /// value among `min`, `max`, `default`, and `0.0`; ordered infinite bounds clamp to
    /// `[-f32::MAX, f32::MAX]`.
    pub(crate) fn bounds(&self) -> (f32, f32) {
        if self.min.is_nan() || self.max.is_nan() || self.min >= self.max {
            let v = if self.min.is_finite() {
                self.min
            } else if self.max.is_finite() {
                self.max
            } else if self.default.is_finite() {
                self.default
            } else {
                0.0
            };
            return (v, v);
        }
        (self.min.clamp(-f32::MAX, f32::MAX), self.max.clamp(-f32::MAX, f32::MAX))
    }
    fn clamp(&self, v: f32) -> f32 {
        // `f64` resolves half-steps only while both `|v - lo| / step` and `max(|v|, |lo|) / step`
        // stay below `2^52`; beyond that, subtracting `lo` loses `v`'s precision (e.g. `6.0` on
        // `[-f32::MAX, f32::MAX]` with `step = 0.5` would snap to `0.0`).
        const MAX_EXACT_STEPS: f64 = (1u64 << 52) as f64;
        let (lo, hi) = self.bounds();
        let v = if v.is_nan() { lo } else { v.clamp(lo, hi) };
        if self.min.is_finite() && self.step > 0.0 && self.step.is_finite() {
            let (lo64, hi64, step64, v64) = (lo as f64, hi as f64, self.step as f64, v as f64);
            let steps = (v64 - lo64) / step64;
            let scale = v64.abs().max(lo64.abs());
            if steps.is_finite() && steps.abs() < MAX_EXACT_STEPS && scale / step64 < MAX_EXACT_STEPS {
                let snapped = lo64 + steps.round() * step64;
                if snapped.is_finite() {
                    return snapped.clamp(lo64, hi64) as f32;
                }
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
    #[cfg(feature = "panel")]
    edit: rune::TextEdit,
    /// The page the side panel's Tabs layout shows, once one is picked.
    pub tab: Option<String>,
    /// The side panel's keyboard row.
    #[cfg(feature = "panel")]
    at: Option<tree::Node>,
    /// Exclusive popover state for the searchable group picker and multi-choice dropdown menu.
    #[cfg(feature = "panel")]
    menu: menu::Menu,
    /// The group whose region is outlined: under the pointer while picking, or hovered in the
    /// group picker or side header.
    #[cfg(feature = "panel")]
    hover: Option<String>,
    /// The active knob for the keyboard, and whether the keyboard is driving the panel.
    #[cfg(feature = "panel")]
    cursor: usize,
    #[cfg(feature = "panel")]
    kbd: bool,
    /// The floating panel's shift from its default top-right dock, in window points.
    /// Persists across toggle open/close within the session and clamps to window bounds on draw.
    #[cfg(feature = "panel")]
    panel_offset: [f32; 2],
    /// Shared interior drag phase and live GPU offset for the floating panel header.
    #[cfg(feature = "panel")]
    panel_drag: drag::DragState,
    /// The slider under the pointer, and the one being dragged.
    #[cfg(feature = "panel")]
    hot: Option<String>,
    /// The option of a choice under the pointer: its knob and index.
    #[cfg(feature = "panel")]
    hot_opt: Option<(String, usize)>,
    #[cfg(feature = "panel")]
    drag: Option<String>,
    /// The preset each group last applied.
    #[cfg(feature = "panel")]
    active: BTreeMap<String, String>,
    #[cfg(feature = "panel")]
    undo: VecDeque<BTreeMap<String, f32>>,
    #[cfg(feature = "panel")]
    redo: Vec<BTreeMap<String, f32>>,
    #[cfg(feature = "panel")]
    seed: u64,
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
