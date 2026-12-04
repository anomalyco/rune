//! What keeps `El` at three cache lines: rarely set fields behind `Cold<ElCold>`, booleans packed
//! into `ElFlags`, and the role as a one-byte `RoleTag`. A plain row, column, box or text
//! allocates none of them.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};

use crate::cold::Cold;
use crate::el::{A11y, Anchor, FocusSpec, GrowthSpec, InputSpec, ScrollAxes, ScrollEdges, ScrollSpec, Sticky, WindowDrag};

/// Which macOS Option key acts as Alt while an [`El::ime_cursor`](crate::El::ime_cursor) caret
/// holds the input method ([`El::ime_option_as_alt_mode`](crate::El::ime_option_as_alt_mode)).
///
/// Mirrors winit's macOS `OptionAsAlt` (`None`, `OnlyLeft`, `OnlyRight`, `Both`). Ignored off
/// macOS.
///
/// ```
/// use rune::{OptionAsAlt, el};
///
/// let caret = el().ime_cursor().ime_option_as_alt_mode(OptionAsAlt::Left);
/// # let _ = caret;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OptionAsAlt {
    /// Neither Option key acts as Alt: both compose the keyboard layout's characters and reach
    /// the input method as usual (the default).
    #[default]
    None,
    /// Only the left Option key acts as Alt; the right Option key keeps composing the layout's
    /// characters (such as `[` or `@` on a German keyboard).
    Left,
    /// Only the right Option key acts as Alt; the left Option key keeps composing the layout's
    /// characters.
    Right,
    /// Both Option keys act as Alt (same as `El::ime_option_as_alt(true)`).
    Both,
}

impl From<bool> for OptionAsAlt {
    #[inline]
    fn from(on: bool) -> Self {
        if on { Self::Both } else { Self::None }
    }
}

/// Content purpose hint published to the platform input method while an
/// [`El::ime_cursor`](crate::El::ime_cursor) caret holds the input method
/// ([`El::ime_purpose`](crate::El::ime_purpose)).
///
/// Mirrors winit's `ImePurpose` (`Normal`, `Password`, `Terminal`). Used on Wayland
/// (`zwp_text_input_v3.set_content_type`), where compositors and virtual keyboards adapt
/// their input behaviour to the surface (for example, KDE Plasma Keyboard skips its
/// hold-key accent popup for `Terminal` so key repeat works while IME composition stays
/// available). Ignored on platforms where winit does not expose IME purpose.
///
/// ```
/// use rune::{ImePurpose, el};
///
/// let caret = el().ime_cursor().ime_purpose(ImePurpose::Terminal);
/// # let _ = caret;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImePurpose {
    /// Ordinary text input (the default).
    #[default]
    Normal,
    /// Password or secret input.
    Password,
    /// Terminal input.
    Terminal,
}

/// Its fields, their empty values and how two of these compare are one table, from
/// which the struct, Empty::EMPTY and ElCold::same all come.
macro_rules! el_cold_table {
    ($(
        $(#[$fmeta:meta])*
        $vis:vis $field:ident : $ty:ty = $empty:expr, same: $same:expr $(, cfg: $cfg:meta)?
    );* $(;)?) => {
        /// Element fields most elements leave at their defaults.
        #[derive(Clone)]
        pub(crate) struct ElCold {
            $( $(#[$fmeta])* $vis $field: $ty, )*
        }

        impl crate::cold::Empty for ElCold {
            const EMPTY: &'static Self = &ElCold {
                $( $(#[cfg($cfg)])? $field: $empty, )*
            };
        }

        impl ElCold {
            /// Whether two of these are the same, field for field.
            #[inline]
            pub(crate) fn same(&self, other: &Self, expanded_virtual_root: bool) -> bool {
                $(
                    $(#[cfg($cfg)])?
                    {
                        if !field_same(&self.$field, &other.$field, $same) { return false; }
                    }
                )*
                // The expanded virtual root compares its rows with the expansion in hand.
                same_virtual_rows(&self.virtual_rows, &other.virtual_rows, expanded_virtual_root)
            }
        }
    };
}

el_cold_table! {
    pub(crate) focus: Cold<FocusSpec> = Cold::NONE, same: same_focus;
    pub(crate) looping: Option<Box<rune_motion::LoopSpec>> = None, same: same_eq;
    pub(crate) loop_times: Option<u32> = None, same: same_eq;
    pub(crate) trace_name: Option<&'static str> = None, same: same_eq;
    pub(crate) trace_namespace: Option<(&'static str, &'static str)> = None, same: same_eq;
    pub(crate) ride_bottom: Option<f32> = None, same: same_opt_f32_bits;
    /// A role outside `RoleTag`'s table, read when the tag is `RoleTag::CUSTOM`.
    pub(crate) role: &'static str = "group", same: same_eq;
    pub(crate) label: Option<std::borrow::Cow<'static, str>> = None, same: same_eq;
    pub(crate) live: Vec<crate::live::Bound> = Vec::new(), same: same_live;
    pub(crate) above: Option<Anchor> = None, same: same_eq;
    pub(crate) above_boundary: Option<String> = None, same: same_eq;
    pub(crate) motion: Option<Spring> = None, same: same_eq;
    pub(crate) frame_motion: Option<Box<Anim>> = None, same: same_eq;
    pub(crate) opacity_motion: Option<Box<Anim>> = None, same: same_eq;
    pub(crate) lead: Option<(Spring, Spring)> = None, same: same_eq;
    /// `El::animated_changes`: an ancestor's `El::instant_changes` stops here.
    pub(crate) animated_changes: bool = false, same: same_eq;
    /// `El::instant_entrances`: what this subtree gains mounts whole.
    pub(crate) instant_entrances: bool = false, same: same_eq;
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    pub(crate) option_as_alt: OptionAsAlt = OptionAsAlt::None, same: same_eq;
    /// `El::ime_purpose`.
    pub(crate) ime_purpose: ImePurpose = ImePurpose::Normal, same: same_eq;
    /// `El::window_resize` edge, read when `ElFlags` holds the resize tag.
    pub(crate) window_resize: Option<crate::ResizeEdge> = None, same: same_eq;
    pub(crate) transition: Option<Box<Transition>> = None, same: same_eq;
    pub(crate) transition_motion: Option<Box<(Anim, Anim)>> = None, same: same_eq;
    /// `El::enter_in_instant`: play this element's entrance transition in a `Tx::instant` commit.
    pub(crate) enter_in_instant: bool = false, same: same_eq;
    pub(crate) matched: Option<Rc<str>> = None, same: same_eq;
    pub(crate) matched_motion: Option<Box<Anim>> = None, same: same_eq;
    pub(crate) scroll: Option<ScrollSpec> = None, same: same_eq;
    pub(crate) scroll_axes: ScrollAxes = ScrollAxes::Y, same: same_eq;
    /// `El::wheel_scrolls`: the viewport a wheel over this element scrolls, in place of what it
    /// starts on.
    pub(crate) wheel_scrolls: Option<Box<str>> = None, same: same_eq;
    /// `El::bind_path`: runs during flattening once this element's full tree path is known.
    #[allow(clippy::type_complexity)]
    pub(crate) on_path: Option<Rc<dyn Fn(&str, &mut crate::el::PathBind)>> = None, same: same_optional_rc;
    pub(crate) sticky: Option<Box<Sticky>> = None, same: same_eq;
    pub(crate) scroll_edges: ScrollEdges = ScrollEdges { fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0, anchor: false, no_anchor: false, drag_auto_scroll: None }, same: same_eq;
    pub(crate) growth: Option<Box<GrowthSpec>> = None, same: same_eq;
    pub(crate) virtual_estimate: Option<f32> = None, same: same_eq;
    /// Axis of a virtual list (`None` for `.virtualize(..)`, which auto-detects from layout/scroll).
    pub(crate) virtual_axis: Option<crate::el::virtual_list::VirtualAxis> = None, same: same_eq;
    /// 2D wrapped virtual grid configuration (`El::virtual_grid` / `El::virtual_grid_cols`).
    pub(crate) virtual_grid: Option<crate::el::virtual_list::VirtualGridSpec> = None, same: same_eq;
    /// Rows `El::virtual_rows` builds at layout time, in place of `children`.
    pub(crate) virtual_rows: Option<Rc<crate::el::virtual_rows::RowSource>> = None, same: |_, _| true;
    /// [`El::virtual_rows_version`](crate::El::virtual_rows_version), hashed.
    pub(crate) virtual_rows_version: Option<u64> = None, same: same_eq;
    /// [`El::virtual_rows_append_only`](crate::El::virtual_rows_append_only).
    pub(crate) virtual_rows_append_only: bool = false, same: same_eq;
    /// [`El::virtual_overscan`](crate::El::virtual_overscan), clamped `(overscan, edge)` in viewports.
    pub(crate) virtual_overscan: Option<(f32, f32)> = None, same: same_eq;
    /// [`El::virtual_row_heights`](crate::El::virtual_row_heights).
    pub(crate) virtual_row_heights: Option<crate::el::virtual_rows::RowHeights> = None, same: same_row_heights;
    /// [`El::virtual_row_set_pos`](crate::El::virtual_row_set_pos).
    pub(crate) virtual_row_set_pos: Option<crate::el::virtual_rows::RowSetPos> = None, same: same_row_set_pos;
    /// [`El::virtual_sticky_headers`](crate::El::virtual_sticky_headers), sorted and deduplicated row indices.
    pub(crate) virtual_sticky_headers: Option<Rc<[usize]>> = None, same: same_eq;
    /// [`El::virtual_items`](crate::El::virtual_items): app-windowed keyed item source.
    pub(crate) virtual_items: Option<Rc<dyn crate::el::items::VirtualItems>> = None, same: same_optional_rc;
    /// The memo this element was expanded from (`El::expand_memo`) to mount virtual rows.
    pub(crate) expanded_memo: Option<Rc<crate::memo::Built>> = None, same: |_, _| true;
    /// Per-list flattened-slice reuse tag for a `virtual_rows` list inside a kept `region`.
    pub(crate) virtual_flat: VirtualFlat = VirtualFlat::None, same: |_, _| true;
    pub(crate) glide: Option<crate::growth::FoldGlide> = None, same: same_eq;
    pub(crate) input: Option<Box<InputSpec>> = None, same: same_input_none;
    pub(crate) time_scale: f32 = 1.0, same: same_eq;
    /// `El::help`: its rows, each its words then its keycaps.
    pub(crate) help: Option<Box<super::help::HelpText>> = None, same: same_help;
    /// `El::help_when_truncated`: the tooltip shows only while the text is cut short.
    pub(crate) help_cut: bool = false, same: same_eq;
    /// `El::help_side`: the side the tooltip shows on; None for under the element.
    pub(crate) help_side: Option<crate::Side> = None, same: same_eq;
    /// `El::help_delay`: seconds before the tooltip shows; None for `HelpLook::delay` / `Runtime::help_delay`.
    pub(crate) help_delay: Option<f64> = None, same: same_help_delay;
    /// `El::help_anchor`: key or key path of the element the tooltip places against; None for this element.
    pub(crate) help_anchor: Option<String> = None, same: same_eq;
    /// `El::help_open`: the tooltip shows whatever the pointer does.
    pub(crate) help_open: bool = false, same: same_eq;
    pub(crate) material: Option<(crate::SystemMaterial, crate::MaterialParams)> = None, same: same_eq;
    /// `El::aspect_fit`'s width over height; 0 when unset.
    pub(crate) aspect_fit: f32 = 0.0, same: same_eq;
    /// Outside disc: logical ascent, descent and line height; resolved with this commit's scale.
    pub(crate) list_disc: Option<[f32; 3]> = None, same: same_eq;
    /// `El::level` and `El::expanded`.
    pub(crate) a11y: A11y = A11y::EMPTY, same: same_eq;
    /// `El::data`: one value per type.
    pub(crate) data: Vec<crate::el::data::ElData> = Vec::new(), same: same_data;
    /// `El::selection_enabled`: `Some(false)` turns off the selectable texts in this subtree,
    /// `Some(true)` turns them back on under an ancestor's `false`; `None` inherits.
    pub(crate) selection_enabled: Option<bool> = None, same: same_eq;
    #[cfg(debug_assertions)]
    pub(crate) scroll_source: Option<&'static std::panic::Location<'static>> = None, same: |_, _| true, cfg: debug_assertions;
    #[cfg(debug_assertions)]
    pub(crate) virtual_source: Option<&'static std::panic::Location<'static>> = None, same: |_, _| true, cfg: debug_assertions;
    #[cfg(debug_assertions)]
    pub(crate) virtual_append_source: Option<&'static std::panic::Location<'static>> = None, same: |_, _| true, cfg: debug_assertions;
    #[cfg(debug_assertions)]
    pub(crate) virtual_items_source: Option<&'static std::panic::Location<'static>> = None, same: |_, _| true, cfg: debug_assertions;
}

/// Where an element stands on taking focus, the state its `enabled`, `opt_out` and `disabled`
/// bits encode: `El::focusable` and `El::disabled` write it, and the flattened node reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FocusMode {
    /// Neither builder decided: the element takes focus by its role and `Cx::web_focus`.
    #[default]
    Inherit,
    /// `El::focusable(true)`: a Tab stop and a focus target.
    Enabled,
    /// `El::disabled(true)`: hard-disabled for focus, whatever order the builders ran in.
    Disabled,
    /// `El::focusable(false)`: not a Tab stop even where `Cx::web_focus` would make it one.
    OptedOut,
}

impl FocusSpec {
    /// Where this element stands on focus.
    #[inline]
    pub(crate) fn mode(&self) -> FocusMode {
        match (self.enabled, self.opt_out, self.disabled) {
            (false, false, false) => FocusMode::Inherit,
            (_, _, true) => FocusMode::Disabled,
            (_, true, _) => FocusMode::OptedOut,
            (true, false, false) => FocusMode::Enabled,
        }
    }

    /// Whether the bits the builders wrote contradict each other.
    #[inline]
    pub(crate) fn contradictory(&self) -> bool {
        (self.disabled || self.opt_out) && (self.enabled || !self.opt_out)
    }

    /// Settles a pair the builders left contradictory: a hard-disabled or opted-out element
    /// never also reads enabled.
    #[inline]
    pub(crate) fn normalize(&mut self) {
        if self.contradictory() {
            self.set_mode(if self.disabled { FocusMode::Disabled } else { FocusMode::OptedOut });
        }
    }

    /// Makes it a focus target when no builder decided either way.
    #[inline]
    pub(crate) fn enable_if_allowed(&mut self) {
        if matches!(self.mode(), FocusMode::Inherit) {
            self.set_mode(FocusMode::Enabled);
        }
    }

    /// Sets where it stands, moving all three bits together so no half state can be written.
    #[inline]
    pub(crate) fn set_mode(&mut self, mode: FocusMode) {
        let (enabled, opt_out, disabled) = match mode {
            FocusMode::Inherit => (false, false, false),
            FocusMode::Enabled => (true, false, false),
            FocusMode::Disabled => (false, true, true),
            FocusMode::OptedOut => (false, true, false),
        };
        self.enabled = enabled;
        self.opt_out = opt_out;
        self.disabled = disabled;
    }
}

/// Per-list flattened-slice reuse state for a `virtual_rows` list inside a kept `region`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum VirtualFlat {
    #[default]
    None,
    /// Record this list's flattened node slice under its `RowSource::id`.
    Record(std::num::NonZeroU64),
    /// Reuse the flattened node slice recorded under its `RowSource::id`.
    Reuse(std::num::NonZeroU64),
}

/// An element's booleans and small enums, one bit (or two) each.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ElFlags(u16);

impl ElFlags {
    /// This element or anything under it uses `virtualize` or `virtual_rows`.
    pub(crate) const HAS_VIRTUAL: u16 = 1;
    pub(crate) const WIDTH_LEADS: u16 = 1 << 1;
    pub(crate) const ANIMATE_LAYOUT: u16 = 1 << 2;
    pub(crate) const INSTANT_CHANGES: u16 = 1 << 3;
    pub(crate) const VIRTUAL_MOUNT: u16 = 1 << 4;
    pub(crate) const STREAMING: u16 = 1 << 5;
    pub(crate) const WHOLE: u16 = 1 << 6;
    /// `El::ime_cursor`.
    pub(crate) const IME_CURSOR: u16 = 1 << 7;
    pub(crate) const SELECTION_GROUP: u16 = 1 << 8;
    pub(crate) const INERT: u16 = 1 << 9;
    /// The memo placeholder was expanded or given extra children: it shares its cached
    /// children still, but is no longer the cached subtree itself.
    pub(crate) const MEMO_EXTENDED: u16 = 1 << 10;
    const DRAG_SHIFT: u16 = 11;
    const DRAG_MASK: u16 = 0b11 << Self::DRAG_SHIFT;
    /// `El::dir`: none (its parent's), `Ltr`, `Rtl` or `Auto`.
    const DIR_SHIFT: u16 = 13;
    const DIR_MASK: u16 = 0b11 << Self::DIR_SHIFT;
    /// `El::unmirrored`: a right-to-left parent doesn't mirror where it sits.
    pub(crate) const UNMIRRORED: u16 = 1 << 15;

    #[inline(always)]
    pub(crate) fn dir(self) -> Option<crate::Direction> {
        match (self.0 & Self::DIR_MASK) >> Self::DIR_SHIFT {
            1 => Some(crate::Direction::Ltr),
            2 => Some(crate::Direction::Rtl),
            3 => Some(crate::Direction::Auto),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn set_dir(&mut self, dir: crate::Direction) {
        let bits = match dir {
            crate::Direction::Ltr => 1,
            crate::Direction::Rtl => 2,
            crate::Direction::Auto => 3,
        };
        self.0 = (self.0 & !Self::DIR_MASK) | (bits << Self::DIR_SHIFT);
    }

    #[inline(always)]
    pub(crate) fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    #[inline(always)]
    pub(crate) fn window_drag_raw(self) -> u16 {
        (self.0 & Self::DRAG_MASK) >> Self::DRAG_SHIFT
    }

    #[inline(always)]
    pub(crate) fn set_window_drag(&mut self, drag: WindowDrag) {
        let bits = match drag {
            WindowDrag::None => 0,
            WindowDrag::Drag => 1,
            WindowDrag::NoDrag => 2,
            WindowDrag::Resize(_) => 3,
        };
        self.0 = (self.0 & !Self::DRAG_MASK) | (bits << Self::DRAG_SHIFT);
    }
}

/// An element's accessible role as an index into [`crate::a11y::roles::ROLES`];
/// `CUSTOM` reads `ElCold::role`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleTag(u8);

impl RoleTag {
    const fn known(role: &str) -> RoleTag {
        match crate::a11y::roles::index(role) {
            Some(i) => RoleTag(i),
            None => panic!("unknown RoleTag constant"),
        }
    }

    pub(crate) const GROUP: RoleTag = RoleTag::known("group");
    pub(crate) const TEXT: RoleTag = RoleTag::known("text");
    pub(crate) const BUTTON: RoleTag = RoleTag::known("button");
    pub(crate) const ICON: RoleTag = RoleTag::known("icon");
    pub(crate) const IMAGE: RoleTag = RoleTag::known("image");
    pub(crate) const TEXTBOX: RoleTag = RoleTag::known("textbox");
    pub(crate) const SLIDER: RoleTag = RoleTag::known("slider");
    pub(crate) const CUSTOM: RoleTag = RoleTag(u8::MAX);

    /// The tag for `role`, or `None` when it isn't in the canonical role table.
    #[inline]
    pub(crate) fn of(role: &str) -> Option<RoleTag> {
        crate::a11y::roles::ROLES.iter().position(|r| r.name == role).map(|i| RoleTag(i as u8))
    }

    /// The role's name; `CUSTOM` has none of its own.
    #[inline(always)]
    pub(crate) fn name(self) -> Option<&'static str> {
        crate::a11y::roles::ROLES.get(self.0 as usize).map(|r| r.name)
    }
}

impl crate::El {
    /// The accessible role, as [`role`](crate::El::role) set it.
    #[inline]
    pub(crate) fn role_name(&self) -> &'static str {
        self.role.name().unwrap_or(self.cold.role)
    }

    #[inline]
    pub(crate) fn set_role_name(&mut self, role: &'static str) {
        match RoleTag::of(role) {
            Some(tag) => self.role = tag,
            None => {
                self.role = RoleTag::CUSTOM;
                self.cold_mut().role = role;
            }
        }
    }

    /// What a press on this element does to its window (`window_drag`, `no_window_drag`,
    /// `window_resize`), reading `cold` only when the resize tag is set.
    #[inline(always)]
    pub(crate) fn window_drag_mode(&self) -> WindowDrag {
        match self.flags.window_drag_raw() {
            1 => WindowDrag::Drag,
            2 => WindowDrag::NoDrag,
            3 => self.cold.window_resize.map_or(WindowDrag::None, WindowDrag::Resize),
            _ => WindowDrag::None,
        }
    }

    /// The rarely set fields, for writing: the first write allocates them.
    #[inline]
    pub(crate) fn cold_mut(&mut self) -> &mut ElCold {
        &mut self.cold
    }
}

/// Structural equality for one table field: ==, for every field with no comparison of its own.
#[inline]
pub(super) fn same_eq<T: PartialEq>(a: &T, b: &T) -> bool { a == b }

/// The same when both optional Rcs point at one value.
#[inline]
pub(super) fn same_optional_rc<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

/// Runs one field's comparison over both values: a comparison function, or a closure for a
/// field whose comparison reads more than the two values.
#[inline(always)]
pub(super) fn field_same<T>(a: &T, b: &T, same: impl Fn(&T, &T) -> bool) -> bool { same(a, b) }

/// Two focus states are the same when they share their spec.
#[inline]
fn same_focus(a: &Cold<FocusSpec>, b: &Cold<FocusSpec>) -> bool { Cold::ptr_eq(a, b) }

/// A changed ride_bottom moves the element, even between two zeros or NaNs.
#[inline]
fn same_opt_f32_bits(a: &Option<f32>, b: &Option<f32>) -> bool { a.map(f32::to_bits) == b.map(f32::to_bits) }

/// A memo never carries live bindings: both sides must be empty.
#[inline]
fn same_live(a: &Vec<crate::live::Bound>, b: &Vec<crate::live::Bound>) -> bool { a.is_empty() && b.is_empty() }

/// A memo never carries an input spec: both sides must be absent.
#[inline]
fn same_input_none(a: &Option<Box<InputSpec>>, b: &Option<Box<InputSpec>>) -> bool { a.is_none() && b.is_none() }

#[inline]
fn same_virtual_rows(
    a: &Option<Rc<crate::el::virtual_rows::RowSource>>,
    b: &Option<Rc<crate::el::virtual_rows::RowSource>>,
    expanded_virtual_root: bool,
) -> bool {
    same_optional_rc(a, b) || (expanded_virtual_root && a.is_none() && b.is_some())
}

#[inline]
fn same_row_heights(a: &Option<crate::el::virtual_rows::RowHeights>, b: &Option<crate::el::virtual_rows::RowHeights>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.ptr_eq(y),
        _ => false,
    }
}

#[inline]
fn same_row_set_pos(a: &Option<crate::el::virtual_rows::RowSetPos>, b: &Option<crate::el::virtual_rows::RowSetPos>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.ptr_eq(y),
        _ => false,
    }
}

#[inline]
fn same_help(a: &Option<Box<super::help::HelpText>>, b: &Option<Box<super::help::HelpText>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => std::ptr::eq(&**x, &**y) || x == y,
        _ => false,
    }
}

#[inline]
fn same_help_delay(a: &Option<f64>, b: &Option<f64>) -> bool { a.map(f64::to_bits) == b.map(f64::to_bits) }

#[inline]
fn same_data(a: &Vec<crate::el::data::ElData>, b: &Vec<crate::el::data::ElData>) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| std::sync::Arc::ptr_eq(x, y))
}
