//! What keeps `El` at three cache lines: rarely set fields behind `Cold<ElCold>`, booleans packed
//! into `ElFlags`, and the role as a one-byte `RoleTag`. A plain row, column, box or text
//! allocates none of them.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};

use crate::cold::{Cold, Empty};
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

/// Element fields most elements leave at their defaults.
#[derive(Clone)]
pub(crate) struct ElCold {
    pub(crate) focus: Cold<FocusSpec>,
    pub(crate) looping: Option<Box<rune_motion::LoopSpec>>,
    pub(crate) loop_times: Option<u32>,
    pub(crate) trace_name: Option<&'static str>,
    pub(crate) trace_namespace: Option<(&'static str, &'static str)>,
    pub(crate) ride_bottom: Option<f32>,
    /// A role outside `RoleTag`'s table, read when the tag is `RoleTag::CUSTOM`.
    pub(crate) role: &'static str,
    pub(crate) label: Option<std::borrow::Cow<'static, str>>,
    pub(crate) live: Vec<crate::live::Bound>,
    pub(crate) above: Option<Anchor>,
    pub(crate) above_boundary: Option<String>,
    pub(crate) portal: Option<Box<crate::el::ElPortalCold>>,
    pub(crate) span_y_of: Option<Rc<str>>,
    pub(crate) motion: Option<Spring>,
    pub(crate) frame_motion: Option<Box<Anim>>,
    pub(crate) opacity_motion: Option<Box<Anim>>,
    pub(crate) lead: Option<(Spring, Spring)>,
    /// `El::animated_changes`: an ancestor's `El::instant_changes` stops here.
    pub(crate) animated_changes: bool,
    /// `El::instant_entrances`: what this subtree gains mounts whole.
    pub(crate) instant_entrances: bool,
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    pub(crate) option_as_alt: OptionAsAlt,
    /// `El::ime_purpose`.
    pub(crate) ime_purpose: ImePurpose,
    /// `El::window_resize` edge, read when `ElFlags` holds the resize tag.
    pub(crate) window_resize: Option<crate::ResizeEdge>,
    pub(crate) transition: Option<Box<Transition>>,
    pub(crate) transition_motion: Option<Box<(Anim, Anim)>>,
    pub(crate) transition_opacity_motion: Option<Box<(Anim, Anim)>>,
    /// `El::enter_in_instant`: play this element's entrance transition in a `Tx::instant` commit.
    pub(crate) enter_in_instant: bool,
    pub(crate) matched: Option<Rc<str>>,
    pub(crate) matched_motion: Option<Box<Anim>>,
    pub(crate) scroll: Option<ScrollSpec>,
    pub(crate) scroll_axes: ScrollAxes,
    /// `El::wheel_scrolls`: the viewport a wheel over this element scrolls, in place of what it
    /// starts on.
    pub(crate) wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard that detaches `stick_bottom`
    /// before clamping to the bottom pushes `target_key` above `viewport.top + top_offset`.
    pub(crate) stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// Cold CSS Scroll Snap viewport and/or child configuration (`El::scroll_snap_*`, `scroll_padding*`).
    pub(crate) scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::bind_path`: runs during flattening once this element's full tree path is known.
    #[allow(clippy::type_complexity)]
    pub(crate) on_path: Option<Rc<dyn Fn(&str, &mut crate::el::PathBind)>>,
    pub(crate) sticky: Option<Box<Sticky>>,
    pub(crate) scroll_edges: ScrollEdges,
    pub(crate) growth: Option<Box<GrowthSpec>>,
    pub(crate) virtual_estimate: Option<f32>,
    /// Axis of a virtual list (`None` for `.virtualize(..)`, which auto-detects from layout/scroll).
    pub(crate) virtual_axis: Option<crate::el::virtual_list::VirtualAxis>,
    /// 2D wrapped virtual grid configuration (`El::virtual_grid` / `El::virtual_grid_cols`).
    pub(crate) virtual_grid: Option<crate::el::virtual_list::VirtualGridSpec>,
    /// Rows `El::virtual_rows` builds at layout time, in place of `children`.
    pub(crate) virtual_rows: Option<Rc<crate::el::virtual_rows::RowSource>>,
    /// [`El::virtual_rows_version`](crate::El::virtual_rows_version), hashed.
    pub(crate) virtual_rows_version: Option<u64>,
    /// [`El::virtual_rows_append_only`](crate::El::virtual_rows_append_only).
    pub(crate) virtual_rows_append_only: bool,
    /// [`El::virtual_selection_skip_eager`](crate::El::virtual_selection_skip_eager).
    pub(crate) virtual_selection_skip_eager: bool,
    /// [`El::virtual_overscan`](crate::El::virtual_overscan), clamped `(overscan, edge)` in viewports.
    pub(crate) virtual_overscan: Option<(f32, f32)>,
    /// [`El::virtual_row_heights`](crate::El::virtual_row_heights).
    pub(crate) virtual_row_heights: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_heights_version`](crate::El::virtual_row_heights_version), hashed.
    pub(crate) virtual_row_heights_version: Option<u64>,
    /// [`El::virtual_row_estimates`](crate::El::virtual_row_estimates).
    pub(crate) virtual_row_estimates: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_estimates_version`](crate::El::virtual_row_estimates_version), hashed.
    pub(crate) virtual_row_estimates_version: Option<u64>,
    /// [`El::virtual_row_set_pos`](crate::El::virtual_row_set_pos).
    pub(crate) virtual_row_set_pos: Option<crate::el::virtual_rows::RowSetPos>,
    /// [`El::virtual_sticky_headers`](crate::El::virtual_sticky_headers), sorted and deduplicated row indices.
    pub(crate) virtual_sticky_headers: Option<Rc<[usize]>>,
    /// [`El::virtual_items`](crate::El::virtual_items): app-windowed keyed item source.
    pub(crate) virtual_items: Option<Rc<dyn crate::el::items::VirtualItems>>,
    /// [`El::retained`](crate::El::retained): opt-in keyed retained reactive boundary.
    pub(crate) retained: Option<Rc<crate::memo::retained::RetainedSpec>>,
    /// [`El::retained_layer`](crate::El::retained_layer): opt-in independently presented 2D layer.
    pub(crate) retained_layer: Option<Box<crate::present::RetainedLayerSpec>>,
    /// The memo this element was expanded from (`El::expand_memo`) to mount virtual rows.
    pub(crate) expanded_memo: Option<Rc<crate::memo::Built>>,
    /// Preserved public `memo` / `region` `(path, version)` identity when `El::expand_memo` runs.
    pub(crate) memo_identity: Option<(Rc<str>, u64)>,
    /// Per-list flattened-slice reuse tag for a `virtual_rows` list inside a kept `region`.
    pub(crate) virtual_flat: VirtualFlat,
    pub(crate) glide: Option<crate::growth::FoldGlide>,
    pub(crate) input: Option<Box<InputSpec>>,
    pub(crate) time_scale: f32,
    pub(crate) help: Option<String>,
    /// Per-keycap icons for `El::help_keys`, indexed by keycap order across rows.
    pub(crate) help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// `El::help_when_truncated`: the tooltip shows only while the text is cut short.
    pub(crate) help_cut: bool,
    /// Relative descendant key path whose visible text node gates `help_cut` (`None` = self).
    pub(crate) help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows that remain visible when `help_cut` is untruncated (`0` = none).
    pub(crate) help_cut_rest: usize,
    /// `El::help_side`: the side the tooltip shows on; None for under the element.
    pub(crate) help_side: Option<crate::Side>,
    /// `El::help_delay`: seconds before the tooltip shows; None for `HelpLook::delay` / `Runtime::help_delay`.
    pub(crate) help_delay: Option<f64>,
    /// `El::help_anchor`: key or key path of the element the tooltip places against; None for this element.
    pub(crate) help_anchor: Option<String>,
    /// `El::help_open`: the tooltip shows whatever the pointer does.
    pub(crate) help_open: bool,
    pub(crate) material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    pub(crate) native_view: Option<crate::NativeView>,
    /// `El::aspect_fit`'s width over height; 0 when unset.
    pub(crate) aspect_fit: f32,
    /// Outside disc: logical ascent, descent and line height; resolved with this commit's scale.
    pub(crate) list_disc: Option<[f32; 3]>,
    /// `El::level` and `El::expanded`.
    pub(crate) a11y: A11y,
    /// `El::data`: one value per type.
    pub(crate) data: Vec<crate::el::data::ElData>,
    /// `El::selection_enabled`: `Some(false)` turns off the selectable texts in this subtree,
    /// `Some(true)` turns them back on under an ancestor's `false`; `None` inherits.
    pub(crate) selection_enabled: Option<bool>,
    /// `El::trailing_space_on_double_click`: `Some(false)` keeps a double-click's word without
    /// trailing spaces or tabs on Windows, `Some(true)` restores the platform rule under an
    /// ancestor's `false`; `None` inherits.
    pub(crate) trailing_space_on_double_click: Option<bool>,
    /// `El::freeze_while_selected`: `Some(true)` pins selectable read-only text in this subtree
    /// to a snapshot while armed, dragging, or holding a non-empty selection; `Some(false)` opts
    /// a descendant back out; `None` inherits.
    pub(crate) freeze_while_selected: Option<bool>,
    #[cfg(debug_assertions)]
    pub(crate) scroll_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_append_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_items_source: Option<&'static std::panic::Location<'static>>,
}

impl Empty for ElCold {
    const EMPTY: &'static Self = &ElCold {
        focus: Cold::NONE,
        looping: None,
        loop_times: None,
        trace_name: None,
        trace_namespace: None,
        ride_bottom: None,
        role: "group",
        label: None,
        live: Vec::new(),
        above: None,
        above_boundary: None,
        portal: None,
        span_y_of: None,
        motion: None,
        frame_motion: None,
        opacity_motion: None,
        lead: None,
        animated_changes: false,
        instant_entrances: false,
        option_as_alt: OptionAsAlt::None,
        ime_purpose: ImePurpose::Normal,
        window_resize: None,
        transition: None,
        transition_motion: None,
        transition_opacity_motion: None,
        enter_in_instant: false,
        matched: None,
        matched_motion: None,
        scroll: None,
        scroll_axes: ScrollAxes::Y,
        wheel_scrolls: None,
        stick_bottom_stop: None,
        scroll_snap: None,
        on_path: None,
        sticky: None,
        scroll_edges: ScrollEdges { fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0, anchor: false, no_anchor: false, resize_proportion: false, x_wheel: false, drag_auto_scroll: None },
        growth: None,
        virtual_estimate: None,
        virtual_axis: None,
        virtual_grid: None,
        virtual_rows: None,
        virtual_rows_version: None,
        virtual_rows_append_only: false,
        virtual_selection_skip_eager: false,
        virtual_overscan: None,
        virtual_row_heights: None,
        virtual_row_heights_version: None,
        virtual_row_estimates: None,
        virtual_row_estimates_version: None,
        virtual_row_set_pos: None,
        virtual_sticky_headers: None,
        virtual_items: None,
        retained: None,
        retained_layer: None,
        expanded_memo: None,
        memo_identity: None,
        virtual_flat: VirtualFlat::None,
        glide: None,
        input: None,
        time_scale: 1.0,
        help: None,
        help_icons: Vec::new(),
        help_cut: false,
        help_cut_target: None,
        help_cut_rest: 0,
        help_side: None,
        help_delay: None,
        help_anchor: None,
        help_open: false,
        material: None,
        native_view: None,
        aspect_fit: 0.0,
        list_disc: None,
        a11y: A11y::EMPTY,
        data: Vec::new(),
        selection_enabled: None,
        trailing_space_on_double_click: None,
        freeze_while_selected: None,
        #[cfg(debug_assertions)]
        scroll_source: None,
        #[cfg(debug_assertions)]
        virtual_source: None,
        #[cfg(debug_assertions)]
        virtual_append_source: None,
        #[cfg(debug_assertions)]
        virtual_items_source: None,
    };
}

/// An element's optional sibling key (`El::key`), carrying its caller source location in debug
/// builds within the same three-word inline footprint (`24` bytes on 64-bit, `12` bytes on 32-bit)
/// so `size_of::<El>() == 192` in both debug and release without allocating `ElCold`.
#[derive(Clone)]
pub(crate) struct ElKey {
    #[cfg(not(debug_assertions))]
    text: Option<String>,
    #[cfg(debug_assertions)]
    text: Option<Box<str>>,
    #[cfg(debug_assertions)]
    source: Option<&'static std::panic::Location<'static>>,
}

const _: () = assert!(std::mem::size_of::<ElKey>() == std::mem::size_of::<Option<String>>());

impl ElKey {
    pub(crate) const NONE: Self = Self {
        text: None,
        #[cfg(debug_assertions)]
        source: None,
    };

    #[inline(always)]
    pub(crate) fn as_deref(&self) -> Option<&str> {
        self.text.as_deref()
    }

    #[inline]
    pub(crate) fn to_string_opt(&self) -> Option<String> {
        #[cfg(not(debug_assertions))]
        { self.text.clone() }
        #[cfg(debug_assertions)]
        { self.text.as_deref().map(str::to_owned) }
    }

    #[inline]
    pub(crate) fn into_string(self) -> Option<String> {
        #[cfg(not(debug_assertions))]
        { self.text }
        #[cfg(debug_assertions)]
        { self.text.map(String::from) }
    }

    /// Takes the key text while preserving any debug caller location on `self` (for `Built::new`).
    #[inline]
    pub(crate) fn take_string(&mut self) -> Option<String> {
        #[cfg(not(debug_assertions))]
        { self.text.take() }
        #[cfg(debug_assertions)]
        { self.text.take().map(String::from) }
    }

    /// Sets the key text and, in debug builds, records the caller location.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub(crate) fn set(&mut self, key: String) {
        #[cfg(not(debug_assertions))]
        { self.text = Some(key); }
        #[cfg(debug_assertions)]
        {
            self.text = Some(key.into_boxed_str());
            self.source = Some(std::panic::Location::caller());
        }
    }

    /// Sets the key text without altering any recorded debug caller location.
    #[inline]
    pub(crate) fn set_text(&mut self, key: String) {
        #[cfg(not(debug_assertions))]
        { self.text = Some(key); }
        #[cfg(debug_assertions)]
        { self.text = Some(key.into_boxed_str()); }
    }

    /// Replaces the optional key text without altering any recorded debug caller location.
    #[inline]
    pub(crate) fn replace_text(&mut self, key: Option<String>) {
        #[cfg(not(debug_assertions))]
        { self.text = key; }
        #[cfg(debug_assertions)]
        { self.text = key.map(String::into_boxed_str); }
    }

    #[cfg(debug_assertions)]
    #[inline(always)]
    pub(crate) fn source(&self) -> Option<&'static std::panic::Location<'static>> {
        self.source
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
    pub(crate) const fn of(role: &str) -> Option<RoleTag> {
        match crate::a11y::roles::index(role) {
            Some(i) => Some(RoleTag(i)),
            None => None,
        }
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
