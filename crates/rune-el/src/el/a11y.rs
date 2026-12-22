//! What an element tells assistive technology beyond its role and label: description, value,
//! state, live updates and its place in a set. Screen readers, Voice Control and automation
//! tools read it through the OS accessibility tree (`crate::a11y`).

use std::borrow::Cow;

use crate::El;

mod actions;
mod describe;
mod large_content;
mod payload;
#[cfg(test)]
mod payload_tests;
mod presets;
mod properties;
mod proxy;
mod table;
pub use large_content::LargeContentSpec;
#[doc(hidden)] pub use payload::{A11yIndex, A11yMoreBox};
#[doc(hidden)] pub use proxy::A11yProxy;

/// How assistive technology announces changes to an element's text ([`El::live_region`]), as ARIA's
/// `aria-live`. Role `"status"` is polite and `"alert"` assertive unless set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LiveRegion {
    /// Changes aren't announced.
    #[default]
    Off,
    /// Announced when the user is idle: a status line, a saved notice.
    Polite,
    /// Announced at once, interrupting: an error.
    Assertive,
}

macro_rules! aria_enum {
    ($(
        $(#[$emeta:meta])*
        pub enum $Name:ident {
            $( $(#[$vmeta:meta])* $Variant:ident => $aria:literal, )+
        }
    )*) => {
        $(
            $(#[$emeta])*
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
            pub enum $Name {
                $( $(#[$vmeta])* $Variant, )+
            }

            impl $Name {
                #[doc(hidden)] pub fn as_aria(self) -> &'static str {
                    match self {
                        $( Self::$Variant => $aria, )+
                    }
                }
            }
        )*
    };
}

aria_enum! {
    /// The kind of interactive popup an element opens ([`El::has_popup`]), as ARIA's `aria-haspopup`.
    ///
    /// ```
    /// # use rune::{HasPopup, el, text};
    /// let trigger = el()
    ///     .key("fruit-btn")
    ///     .role("button")
    ///     .has_popup(HasPopup::Listbox)
    ///     .child(text("Fruit"));
    /// ```
    pub enum HasPopup {
        /// Opens a menu (`aria-haspopup="menu"`).
        Menu => "menu",
        /// Opens a listbox (`aria-haspopup="listbox"`).
        Listbox => "listbox",
        /// Opens a tree (`aria-haspopup="tree"`).
        Tree => "tree",
        /// Opens a grid (`aria-haspopup="grid"`).
        Grid => "grid",
        /// Opens a dialog (`aria-haspopup="dialog"`).
        Dialog => "dialog",
    }

    /// The layout axis of a composite widget, toolbar, scrollbar, or separator ([`El::orientation`]),
    /// as ARIA's `aria-orientation`.
    ///
    /// ```
    /// # use rune::{Orientation, row};
    /// let tabs = row().key("tabs").role("tablist").orientation(Orientation::Horizontal);
    /// ```
    pub enum Orientation {
        /// Items run horizontally (`aria-orientation="horizontal"`).
        Horizontal => "horizontal",
        /// Items run vertically (`aria-orientation="vertical"`).
        Vertical => "vertical",
    }

    /// How typing in a text field or editable combobox suggests or completes values
    /// ([`El::auto_complete`]), as ARIA's `aria-autocomplete`.
    ///
    /// Leave unset for ARIA's implicit `none` default (no completion).
    ///
    /// ```
    /// # use rune::{AutoComplete, TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let field = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .role("combobox")
    ///     .label("Fruit")
    ///     .auto_complete(AutoComplete::List);
    /// ```
    pub enum AutoComplete {
        /// Inserts an inline suggestion after the caret (`aria-autocomplete="inline"`).
        Inline => "inline",
        /// Filters or presents a popup list of suggestions (`aria-autocomplete="list"`).
        List => "list",
        /// Completes inline and presents a popup list of suggestions (`aria-autocomplete="both"`).
        Both => "both",
    }

    /// Which item an element currently represents within a set ([`El::current`]), as ARIA's
    /// `aria-current`.
    ///
    /// Leave unset when the element is not current (ARIA's implicit `false` default).
    ///
    /// ```
    /// # use rune::{Current, col, el, text};
    /// let nav = col()
    ///     .role("navigation")
    ///     .label("Sections")
    ///     .child(el().key("home").href("/").current(Current::Page).child(text("Home")));
    /// ```
    pub enum Current {
        /// Current page within a set of pages (`aria-current="page"`).
        Page => "page",
        /// Current step within a process (`aria-current="step"`).
        Step => "step",
        /// Current location within a navigation context, such as a breadcrumb (`aria-current="location"`).
        Location => "location",
        /// Current date within a collection of dates (`aria-current="date"`).
        Date => "date",
        /// Current time within a set of times (`aria-current="time"`).
        Time => "time",
        /// Current item within a set when none of the more specific tokens apply (`aria-current="true"`).
        True => "true",
    }
}

/// A checkbox's, switch's or toggle button's state for accessibility ([`El::checked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum Checked {
    False,
    True,
    Mixed,
}

/// A range control's value ([`El::range_value`]).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Range {
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
}

impl Range {
    /// The bounds `(min, max)` when finite and ordered (`min <= max`).
    #[doc(hidden)] pub fn usable_bounds(self) -> Option<(f64, f64)> {
        (self.min.is_finite() && self.max.is_finite() && self.min <= self.max)
            .then_some((self.min, self.max))
    }

    /// The step when the range is finite, ordered (`min <= max`) and has a finite positive step.
    #[doc(hidden)] pub fn usable_step(self) -> Option<f64> {
        if !self.value.is_finite() || self.usable_bounds().is_none() {
            return None;
        }
        self.step.filter(|s| s.is_finite() && *s > 0.0)
    }
}

/// One-shot live-region announcement carried by a settled async region (such as `LazyView`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct SettleAnnounce {
    pub attempt: u64,
    pub text: String,
    pub how: LiveRegion,
}

/// Bit-packed boolean accessibility flags stored on [`A11yMore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct A11yMoreFlags(u8);

impl A11yMoreFlags {
    #[doc(hidden)] pub const INVALID: u8 = 1 << 0;
    pub const MULTISELECTABLE: u8 = 1 << 1;
    #[doc(hidden)] pub const REQUIRED: u8 = 1 << 2;
    pub const DISABLED_PRESSABLE: u8 = 1 << 3;
    #[doc(hidden)] pub const BUSY: u8 = 1 << 4;
    pub const READ_ONLY: u8 = 1 << 5;
    #[doc(hidden)] pub const HIT_BOX: u8 = 1 << 6;

    #[inline]
    #[doc(hidden)] pub const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    #[doc(hidden)] pub fn set(&mut self, bit: u8, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

/// The rarer accessibility properties, boxed so an element without them stays small.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct A11yMore {
    pub description: Option<Cow<'static, str>>,
    /// `El::role_description` / `El::role_description_static` (ARIA `aria-roledescription`).
    pub role_description: Option<Cow<'static, str>>,
    pub value: Option<String>,
    pub range: Option<Range>,
    /// 1-based position and the set's size.
    pub set: Option<(usize, usize)>,
    pub shortcut: Option<String>,
    /// `El::active_descendant`'s key.
    pub active: Option<String>,
    /// Packed boolean flags (`invalid`, `multiselectable`, `required`, `disabled_pressable`, `busy`, `read_only`, `hit_box`).
    pub flags: A11yMoreFlags,
    /// `El::sorted`: ascending or descending.
    pub sorted: Option<bool>,
    /// `El::href`: the URL this element links to.
    pub href: Option<String>,
    /// `El::labelled_by`'s key.
    pub labelled_by: Option<Cow<'static, str>>,
    /// `El::described_by`'s key.
    pub described_by: Option<Cow<'static, str>>,
    /// Total rows in a `table`, `grid` or `treegrid` (`El::row_count`).
    pub row_count: Option<u32>,
    /// Total columns in a `table`, `grid` or `treegrid` (`El::column_count`).
    pub column_count: Option<u32>,
    /// 1-based row index of a `row`, `cell`, `gridcell`, `columnheader` or `rowheader` (`El::row_index`).
    pub row_index: Option<u32>,
    /// 1-based column index of a `row`, `cell`, `gridcell`, `columnheader` or `rowheader` (`El::column_index`).
    pub column_index: Option<u32>,
    /// Rows a merged `cell`, `gridcell`, `columnheader` or `rowheader` covers (`El::row_span`).
    pub row_span: Option<std::num::NonZeroU32>,
    /// Columns a merged `cell`, `gridcell`, `columnheader` or `rowheader` covers (`El::column_span`).
    pub column_span: Option<std::num::NonZeroU32>,
    /// Kind of interactive popup triggered by this element (`El::has_popup`).
    pub has_popup: Option<HasPopup>,
    /// Layout axis of a composite widget, toolbar, scrollbar or separator (`El::orientation`).
    pub orientation: Option<Orientation>,
    /// How typing suggests or completes values (`El::auto_complete`).
    pub auto_complete: Option<AutoComplete>,
    /// Which item this element currently represents in a set (`El::current`, ARIA `aria-current`).
    pub current: Option<Current>,
    /// `El::controls`'s key (ARIA `aria-controls`).
    pub controls: Option<Box<str>>,
    /// `El::owns`'s key (ARIA `aria-owns`).
    pub owns: Option<Box<str>>,
    /// Starting ordinal of an ordered `"list"` element (HTML `<ol start="…">`).
    pub list_start: Option<u64>,
    /// Test selector identifier (`El::test_id`).
    pub test_id: Option<Box<str>>,
    /// Native AccessKit proxy hooks (`El::a11y_clip`, `a11y_scroll_y`, `a11y_selected`, …).
    pub proxy: A11yProxy,
    /// One-shot live-region announcement emitted when this node settles on a non-initial commit.
    pub settle_announce: Option<Box<SettleAnnounce>>,
}

impl A11yMore {
    #[inline]
    #[doc(hidden)] pub const fn invalid(&self) -> bool {
        self.flags.has(A11yMoreFlags::INVALID)
    }

    #[inline]
    #[doc(hidden)] pub fn set_invalid(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::INVALID, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn multiselectable(&self) -> bool {
        self.flags.has(A11yMoreFlags::MULTISELECTABLE)
    }

    #[inline]
    #[doc(hidden)] pub fn set_multiselectable(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::MULTISELECTABLE, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn required(&self) -> bool {
        self.flags.has(A11yMoreFlags::REQUIRED)
    }

    #[inline]
    #[doc(hidden)] pub fn set_required(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::REQUIRED, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn disabled_pressable(&self) -> bool {
        self.flags.has(A11yMoreFlags::DISABLED_PRESSABLE)
    }

    #[inline]
    #[doc(hidden)] pub fn set_disabled_pressable(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::DISABLED_PRESSABLE, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn busy(&self) -> bool {
        self.flags.has(A11yMoreFlags::BUSY)
    }

    #[inline]
    #[doc(hidden)] pub fn set_busy(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::BUSY, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn read_only(&self) -> bool {
        self.flags.has(A11yMoreFlags::READ_ONLY)
    }

    #[inline]
    #[doc(hidden)] pub fn set_read_only(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::READ_ONLY, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn is_hit_box(&self) -> bool {
        self.flags.has(A11yMoreFlags::HIT_BOX)
    }

    #[inline]
    #[doc(hidden)] pub fn set_hit_box(&mut self, on: bool) {
        self.flags.set(A11yMoreFlags::HIT_BOX, on);
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<A11yMore>() <= 464);

/// Accessibility state beyond role and label (`El::level`, `El::expanded`, `El::secure`, and
/// the accessibility property builders).
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct A11y {
    pub level: Option<u32>,
    pub expanded: Option<bool>,
    pub secure: bool,
    pub checked: Option<Checked>,
    pub disabled: bool,
    pub hidden: bool,
    /// `El::unselectable`: a web page's mirror leaves this subtree's text out of the selection.
    pub unselectable: bool,
    pub live: Option<LiveRegion>,
    pub more: Option<A11yMoreBox>,
}

impl A11y {
    #[doc(hidden)] pub const EMPTY: A11y = A11y {
        level: None,
        expanded: None,
        secure: false,
        checked: None,
        disabled: false,
        hidden: false,
        unselectable: false,
        live: None,
        more: None,
    };

    #[doc(hidden)] pub fn more(&mut self) -> &mut A11yMore {
        self.more.get_or_insert_with(A11yMoreBox::new_full)
    }

    /// Heap bytes owned by `self.more` (including its `Rc` header and any inner box/strings).
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.more.as_ref().map_or(0, A11yMoreBox::heap_bytes)
    }

    #[inline]
    #[doc(hidden)] pub fn set(&self) -> Option<(usize, usize)> {
        self.more.as_ref().and_then(A11yMoreBox::set)
    }

    #[inline]
    #[doc(hidden)] pub fn row_count(&self) -> Option<u32> {
        self.more.as_ref().and_then(A11yMoreBox::row_count)
    }

    #[inline]
    #[doc(hidden)] pub fn column_count(&self) -> Option<u32> {
        self.more.as_ref().and_then(A11yMoreBox::column_count)
    }

    #[inline]
    #[doc(hidden)] pub fn row_index(&self) -> Option<u32> {
        self.more.as_ref().and_then(A11yMoreBox::row_index)
    }

    #[inline]
    #[doc(hidden)] pub fn column_index(&self) -> Option<u32> {
        self.more.as_ref().and_then(A11yMoreBox::column_index)
    }

    #[inline]
    #[doc(hidden)] pub fn row_span(&self) -> Option<std::num::NonZeroU32> {
        self.more.as_ref().and_then(A11yMoreBox::row_span)
    }

    #[inline]
    #[doc(hidden)] pub fn column_span(&self) -> Option<std::num::NonZeroU32> {
        self.more.as_ref().and_then(A11yMoreBox::column_span)
    }

    #[inline]
    fn set_preset_or_mutate(
        &mut self,
        preset: Option<presets::PresetId>,
        mutate: impl FnOnce(&mut A11yMore),
    ) {
        match (&mut self.more, preset) {
            (None, Some(id)) => self.more = Some(presets::shared(id)),
            (Some(more), Some(id)) if more.preset() == Some(id) => {}
            _ => mutate(self.more()),
        }
    }

    fn set_position_in_set(&mut self, pos: usize, size: usize) {
        match &mut self.more {
            Some(more) => more.set_position_in_set(pos, size),
            None => self.more = Some(A11yMoreBox::from_set(pos, size)),
        }
    }

    fn set_row_count(&mut self, count: u32) {
        match &mut self.more {
            Some(more) => more.set_row_count(count),
            None => self.more = Some(A11yMoreBox::new(payload::A11yPayload::RowCount(count))),
        }
    }

    fn set_column_count(&mut self, count: u32) {
        match &mut self.more {
            Some(more) => more.set_column_count(count),
            None => self.more = Some(A11yMoreBox::new(payload::A11yPayload::ColumnCount(count))),
        }
    }

    fn set_row_index(&mut self, index: u32) {
        match &mut self.more {
            Some(more) => more.set_row_index(index),
            None => self.more = Some(A11yMoreBox::new(payload::A11yPayload::RowIndex(index))),
        }
    }

    fn set_column_index(&mut self, index: u32) {
        match &mut self.more {
            Some(more) => more.set_column_index(index),
            None => self.more = Some(A11yMoreBox::new(payload::A11yPayload::ColumnIndex(index))),
        }
    }

    fn set_row_span(&mut self, span: Option<std::num::NonZeroU32>) {
        match &mut self.more {
            Some(more) => more.set_row_span(span),
            None if span.is_some() => {
                self.more = Some(A11yMoreBox::new(payload::A11yPayload::Index(Box::new(
                    A11yIndex { row_span: span, ..Default::default() },
                ))));
            }
            None => {}
        }
    }

    fn set_column_span(&mut self, span: Option<std::num::NonZeroU32>) {
        match &mut self.more {
            Some(more) => more.set_column_span(span),
            None if span.is_some() => {
                self.more = Some(A11yMoreBox::new(payload::A11yPayload::Index(Box::new(
                    A11yIndex { column_span: span, ..Default::default() },
                ))));
            }
            None => {}
        }
    }

    #[inline]
    #[doc(hidden)] pub fn disabled_pressable(&self) -> bool {
        self.more.as_deref().is_some_and(A11yMore::disabled_pressable)
    }

    #[inline]
    #[doc(hidden)] pub fn is_hit_box(&self) -> bool {
        self.more.as_deref().is_some_and(A11yMore::is_hit_box)
    }
}

impl El {
    /// Attaches a one-shot live-region announcement keyed by settled `attempt` to this element.
    ///
    /// No-op when `how == LiveRegion::Off` or `text` is blank.
    #[doc(hidden)] pub fn set_settle_announce(&mut self, attempt: u64, text: String, how: LiveRegion) {
        if how == LiveRegion::Off || text.trim().is_empty() {
            return;
        }
        self.cold_mut().a11y.more().settle_announce =
            Some(Box::new(SettleAnnounce { attempt, text, how }));
    }

    #[inline]
    fn set_a11y_flag(
        &mut self,
        on: bool,
        preset: presets::PresetId,
        get: fn(&A11yMore) -> bool,
        set: fn(&mut A11yMore, bool),
    ) {
        if self.cold.a11y.more.as_deref().is_some_and(get) != on {
            self.cold_mut()
                .a11y
                .set_preset_or_mutate(on.then_some(preset), |m| set(m, on));
        }
    }

    #[inline]
    fn set_a11y_opt<T: Copy + PartialEq>(
        &mut self,
        value: Option<T>,
        preset: Option<presets::PresetId>,
        get: fn(&A11yMore) -> Option<T>,
        set: fn(&mut A11yMore, Option<T>),
    ) {
        if self.cold.a11y.more.as_deref().and_then(get) != value {
            self.cold_mut()
                .a11y
                .set_preset_or_mutate(preset, |m| set(m, value));
        }
    }
}
