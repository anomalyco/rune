//! Row items, lazy row sources, height resolution, and row element building for [`super::PopupList`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, El, Transition, el, row, text};

use super::super::combobox::builder_setters;
use super::{PopupBind, RowKey};
use crate::{ComboboxOption, Kit, headless};

/// Default height in points for a [`PopupItem::section_header`] row when no explicit height is set.
const SECTION_HEADER_HEIGHT: f32 = 24.0;
/// Default height in points for a [`PopupItem::divider`] row when no explicit height is set.
const DIVIDER_HEIGHT: f32 = 9.0;

/// Default height in points for a row of `kind`, shared between virtual height measurement and
/// mounted row building so both always agree when a height callback returns `None`.
pub(super) fn default_item_height(kind: PopupItemKind, row_h: f32) -> f32 {
    match kind {
        PopupItemKind::Option => row_h,
        PopupItemKind::SectionHeader => SECTION_HEADER_HEIGHT,
        PopupItemKind::Divider => DIVIDER_HEIGHT,
    }
}

/// Kind of row represented by a [`PopupItem`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PopupItemKind {
    #[default]
    Option,
    SectionHeader,
    Divider,
}

/// One row in a [`super::PopupList`]: an option (`PopupItem::new("review", "/review")`), a
/// non-selectable section header (`PopupItem::section_header("recent", "Recent")`), or a
/// non-selectable divider (`PopupItem::divider("sep-1")`).
#[derive(Clone)]
pub struct PopupItem {
    pub(super) id: String,
    pub(super) kind: PopupItemKind,
    label: String,
    label_el: Option<El>,
    description: Option<String>,
    leading: Option<El>,
    trailing: Option<El>,
    pub(super) trailing_actions: Vec<El>,
    selected: bool,
    pub(super) disabled: bool,
    height: Option<f32>,
}

impl PopupItem {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: PopupItemKind::Option,
            label: label.into(),
            label_el: None,
            description: None,
            leading: None,
            trailing: None,
            trailing_actions: Vec::new(),
            selected: false,
            disabled: false,
            height: None,
        }
    }

    /// Creates a non-selectable section header row (`role="none"`), skipped by active-row clamping
    /// and option set-size / position-in-set counts.
    pub fn section_header(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: PopupItemKind::SectionHeader,
            label: label.into(),
            label_el: None,
            description: None,
            leading: None,
            trailing: None,
            trailing_actions: Vec::new(),
            selected: false,
            disabled: true,
            height: None,
        }
    }

    /// Creates a non-selectable horizontal divider row (`role="separator"`, hidden from the
    /// accessibility tree), skipped by active-row clamping and option set-size / position-in-set
    /// counts.
    pub fn divider(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: PopupItemKind::Divider,
            label: String::new(),
            label_el: None,
            description: None,
            leading: None,
            trailing: None,
            trailing_actions: Vec::new(),
            selected: false,
            disabled: true,
            height: None,
        }
    }

    builder_setters! {
        /// Custom element drawn in place of the plain label text (such as highlighted match spans).
        /// The plain `label` passed to [`Self::new`] remains the option's accessible name, and the
        /// custom element is hidden from the accessibility tree so it is not read twice.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use rune::{row, text};
        /// use rune_kit::PopupItem;
        ///
        /// let _item = PopupItem::new("review", "/review")
        ///     .label_with(row().child(text("/rev")).child(text("iew")));
        /// ```
        [some] label_with(el: El) => label_el;
        /// Secondary muted text shown after the label on the same row.
        [non_empty] description(text: impl Into<String>) => description;
        /// Leading element before the label (an icon, avatar, or swatch).
        [some] leading(el: El) => leading;
        /// Trailing decorative element inside the option at the right edge (a keybind hint, badge,
        /// or check icon). For interactive buttons (such as pin or delete), use
        /// [`Self::trailing_action`] so they sit outside `role="option"`.
        [some] trailing(el: El) => trailing;
        /// Whether this option is selected in a multiselectable listbox.
        [set] selected(selected: bool) => selected;
        [set] disabled(disabled: bool) => disabled;
    }

    /// Appends an interactive trailing action (such as a pin, close, or delete button) rendered as
    /// a sibling outside `role="option"`, avoiding nested interactive controls inside an option.
    ///
    /// When at least one trailing action is attached, the outer composite row is keyed
    /// `{list_key}-row-{id}` while the inner `role="option"` keeps `{list_key}-option-{id}`.
    pub fn trailing_action(mut self, action: El) -> Self {
        self.trailing_actions.push(action);
        self
    }

    /// Appends multiple interactive trailing actions rendered as siblings outside `role="option"`.
    pub fn trailing_actions(mut self, actions: impl IntoIterator<Item = El>) -> Self {
        self.trailing_actions.extend(actions);
        self
    }

    /// Explicit height for this row, in points.
    ///
    /// Finite values are clamped to `>= 0.0` and fix this row to `.h(height)` by default (or set a
    /// `.min_h(height)` floor when [`PopupList::auto_row_height`](crate::PopupList::auto_row_height)`(true)`
    /// is also enabled), while reporting the known height to the virtual list so offscreen scroll
    /// extents stay accurate. Non-finite values (`NaN`, `INFINITY`, `NEG_INFINITY`) clear any
    /// previously set height.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::PopupItem;
    ///
    /// let item = PopupItem::new("detail", "Detail").height(44.0);
    /// assert_eq!(item.resolved_height(), Some(44.0));
    /// assert_eq!(item.height(f32::NAN).resolved_height(), None);
    /// ```
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.is_finite().then_some(height.max(0.0));
        self
    }

    /// Explicit height set via [`Self::height`], in points, if any.
    pub fn resolved_height(&self) -> Option<f32> {
        self.height
    }

    /// Returns `true` when this row is an enabled option that can be highlighted and chosen.
    /// Returns `false` for disabled options, [`Self::section_header`], and [`Self::divider`].
    pub fn is_selectable(&self) -> bool {
        matches!(self.kind, PopupItemKind::Option) && !self.disabled
    }

    pub(super) fn is_option(&self) -> bool {
        matches!(self.kind, PopupItemKind::Option)
    }

    pub fn id(&self) -> &str { &self.id }
    pub fn label(&self) -> &str { &self.label }
}

impl From<&PopupItem> for PopupItem {
    fn from(item: &PopupItem) -> Self { item.clone() }
}

impl From<&ComboboxOption> for PopupItem {
    fn from(o: &ComboboxOption) -> Self { Self::new(&o.id, &o.label).description(&o.detail).disabled(o.disabled) }
}

impl From<ComboboxOption> for PopupItem {
    fn from(o: ComboboxOption) -> Self { Self::new(o.id, o.label).description(o.detail).disabled(o.disabled) }
}

/// Element slot that either borrows a pre-built [`El`] (cloning only on mount) or moves a
/// freshly constructed [`El`] with zero clone overhead.
pub(crate) enum SlotEl<'a> {
    Borrowed(&'a El),
    Owned(El),
}

impl SlotEl<'_> {
    fn into_el(self) -> El {
        match self {
            Self::Borrowed(e) => e.clone(),
            Self::Owned(e) => e,
        }
    }
}

/// Borrowed view of one popup row so virtualized sources like [`crate::Combobox`] pass option
/// strings directly into [`build_row`] without allocating an intermediate [`PopupItem`].
pub(crate) struct PopupRowRef<'a> {
    pub(crate) id: &'a str,
    pub(crate) kind: PopupItemKind,
    pub(crate) label: &'a str,
    pub(crate) label_el: Option<SlotEl<'a>>,
    pub(crate) description: Option<&'a str>,
    pub(crate) leading: Option<SlotEl<'a>>,
    pub(crate) trailing: Option<SlotEl<'a>>,
    pub(crate) trailing_actions: &'a [El],
    pub(crate) selected: bool,
    pub(crate) disabled: bool,
    pub(crate) height: Option<f32>,
}

impl PopupRowRef<'_> {
    #[inline]
    pub(super) fn is_option(&self) -> bool {
        self.kind == PopupItemKind::Option
    }

    #[inline]
    pub(super) fn is_selectable(&self) -> bool {
        self.kind == PopupItemKind::Option && !self.disabled
    }
}

/// Copy-only visual tokens extracted from [`Kit`] for [`build_row`] so [`super::PopupListCore`]
/// never clones [`Kit`] (and its elevation `Vec<Shadow>`s) into the virtual row builder closure.
#[derive(Clone, Copy)]
pub(super) struct PopupRowTokens {
    hover: Color,
    text_base: Color,
    text_weak: Color,
    border_weak: Color,
    font: rune::TextStyle,
    section_font: rune::TextStyle,
    divider_thickness: f32,
    hover_motion: Option<(rune::Anim, rune::Anim)>,
}

impl PopupRowTokens {
    pub(super) fn from_kit(k: &Kit) -> Self {
        Self {
            hover: k.c.hover,
            text_base: k.c.text_base,
            text_weak: k.c.text_weak,
            border_weak: k.c.border_weak,
            font: k.ty.ui_compact,
            section_font: k.ty.small_medium,
            divider_thickness: k.divider_thickness(),
            hover_motion: k.motion.hover,
        }
    }

    #[inline]
    fn apply_hover_motion(self, e: El) -> El {
        match self.hover_motion {
            Some((enter, exit)) => e.token_hover_motion(enter, exit),
            None => e,
        }
    }
}

/// The rows a popup list shows. It builds only those in its mounted window, asking each for its
/// item then.
pub(crate) trait PopupRows {
    fn len(&self) -> usize;
    fn id(&self, i: usize) -> Cow<'_, str>;
    fn disabled(&self, i: usize) -> bool;
    fn item(&self, i: usize) -> Cow<'_, PopupItem>;
    /// Kind of row `i` (`Option` by default so lazy sources skip eager building).
    fn kind(&self, _i: usize) -> PopupItemKind { PopupItemKind::Option }
    /// True when the row source contains any non-option rows (section headers or dividers).
    fn has_non_options(&self) -> bool { false }
    /// True when row `i` carries sibling trailing actions outside `role="option"`.
    fn has_trailing_actions(&self, _i: usize) -> bool { false }
    /// Feeds row `i` as a borrowed [`PopupRowRef`] into `f`, avoiding intermediate [`PopupItem`]
    /// string allocations when the backing store already owns the strings.
    fn with_row(&self, i: usize, f: &mut dyn FnMut(PopupRowRef<'_>) -> El) -> El {
        match self.item(i) {
            Cow::Borrowed(item) => f(PopupRowRef {
                id: &item.id,
                kind: item.kind,
                label: &item.label,
                label_el: item.label_el.as_ref().map(SlotEl::Borrowed),
                description: item.description.as_deref(),
                leading: item.leading.as_ref().map(SlotEl::Borrowed),
                trailing: item.trailing.as_ref().map(SlotEl::Borrowed),
                trailing_actions: &item.trailing_actions,
                selected: item.selected,
                disabled: item.disabled,
                height: item.height,
            }),
            Cow::Owned(item) => f(PopupRowRef {
                id: &item.id,
                kind: item.kind,
                label: &item.label,
                label_el: item.label_el.map(SlotEl::Owned),
                description: item.description.as_deref(),
                leading: item.leading.map(SlotEl::Owned),
                trailing: item.trailing.map(SlotEl::Owned),
                trailing_actions: &item.trailing_actions,
                selected: item.selected,
                disabled: item.disabled,
                height: item.height,
            }),
        }
    }
    /// True when row element keys are purely index-based (`0..len`), so `virtual_rows_version`
    /// can skip O(n) key comparison across commits with the same list key and count.
    fn index_keyed(&self) -> bool { false }
    /// True when at least one row carries an explicit per-item height via [`PopupItem::height`] or
    /// a non-option default height.
    fn has_known_heights(&self) -> bool { false }
    /// Explicit per-item height set via [`PopupItem::height`] for row `i`, if any.
    fn known_height(&self, _i: usize) -> Option<f32> { None }
    /// True when items are constructed lazily on demand (`from_count` / `from_count_keyed`), so
    /// mounted rows may carry explicit [`PopupItem::height`] without upfront inspection.
    fn lazy_items(&self) -> bool { false }
}

impl PopupRows for Vec<PopupItem> {
    fn len(&self) -> usize { self.as_slice().len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self[i].id) }
    fn disabled(&self, i: usize) -> bool { !self[i].is_selectable() }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> { Cow::Borrowed(&self[i]) }
    fn kind(&self, i: usize) -> PopupItemKind { self[i].kind }
    fn has_non_options(&self) -> bool { self.iter().any(|item| !item.is_option()) }
    fn has_trailing_actions(&self, i: usize) -> bool { !self[i].trailing_actions.is_empty() }
    fn has_known_heights(&self) -> bool {
        self.iter().any(|item| item.height.is_some() || !item.is_option())
    }
    fn known_height(&self, i: usize) -> Option<f32> {
        self.get(i).and_then(|item| item.height)
    }
}

pub(super) struct IndexedRows {
    pub(super) count: usize,
    pub(super) id: Option<RowKey>,
    pub(super) build: Rc<dyn Fn(usize) -> PopupItem>,
}

impl PopupRows for IndexedRows {
    fn len(&self) -> usize { self.count }
    fn id(&self, i: usize) -> Cow<'_, str> {
        match &self.id {
            Some(id) => Cow::Owned(id(i)),
            None => Cow::Owned(i.to_string()),
        }
    }
    fn disabled(&self, _i: usize) -> bool { false }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> { Cow::Owned((self.build)(i)) }
    fn index_keyed(&self) -> bool { self.id.is_none() }
    fn lazy_items(&self) -> bool { true }
}

/// Resolved vertical sizing applied to a single mounted popup row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RowHeight {
    /// Fixed height in points (`.h(h)`).
    Fixed(f32),
    /// Content-measured height with a minimum floor (`.min_h(min)`).
    Auto { min: f32 },
}

/// Computes the vertical sizing mode for a mounted row from an optional per-row override
/// (`option.height.map(Some)` taking precedence over a `virtual_row_heights` callback result:
/// `None` when neither is set, `Some(None)` when the callback returned `None`, `Some(Some(h))`
/// when an explicit height was supplied), `auto_row_height`, and `default_row_height`.
pub(super) fn resolve_row_height(
    override_height: Option<Option<f32>>,
    auto_row_height: bool,
    default_row_height: f32,
) -> RowHeight {
    match override_height {
        None if auto_row_height => RowHeight::Auto { min: default_row_height },
        None => RowHeight::Fixed(default_row_height),
        Some(h) => match h.filter(|v| v.is_finite()).map(|v| v.max(0.0)) {
            Some(px) if !auto_row_height => RowHeight::Fixed(px),
            Some(px) => RowHeight::Auto { min: px },
            None => RowHeight::Auto { min: default_row_height },
        },
    }
}

fn apply_row_height(el: El, row_height: RowHeight) -> El {
    match row_height {
        RowHeight::Fixed(h) => el.h(h),
        RowHeight::Auto { min } => el.min_h(min),
    }
}

fn populate_option_body(
    tok: PopupRowTokens,
    mut item: El,
    label_text: &str,
    description: Option<&str>,
    leading: Option<SlotEl<'_>>,
    label_el: Option<SlotEl<'_>>,
    trailing: Option<SlotEl<'_>>,
) -> El {
    if let Some(leading) = leading {
        item = item.child(leading.into_el());
    }
    let desc = description.filter(|d| !d.is_empty());
    let has_custom_label = label_el.is_some();
    let mut label = match label_el {
        Some(el) => el.into_el(),
        None => text(label_text).font(tok.font).color(tok.text_base),
    };
    if desc.is_none() {
        label = label.grow(1.0);
    }
    label = label.shrink();
    if !has_custom_label {
        label = label.truncate();
    }
    item = item.child(label.a11y_hidden());
    if let Some(desc) = desc {
        item = item.child(
            text(desc)
                .key("description")
                .font(tok.font)
                .color(tok.text_weak)
                .grow(1.0)
                .shrink()
                .truncate()
                .a11y_hidden(),
        );
    }
    if let Some(trailing) = trailing {
        item = item.child(trailing.into_el());
    }
    item
}

/// Row `i` of the list (`option_pos` holds `Some((opt_pos, opt_count))` for eager option lists
/// and `None` for lazy `from_count` sources where non-option rows cannot be counted upfront),
/// highlighted when `active`.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_row(
    tok: PopupRowTokens,
    list_key: &str,
    row_id: &str,
    outer_is_row: bool,
    option: PopupRowRef<'_>,
    i: usize,
    option_pos: Option<(usize, usize)>,
    active: bool,
    multiselectable: bool,
    row_height: RowHeight,
    row_r: f32,
    bind: &dyn PopupBind,
) -> El {
    match option.kind {
        PopupItemKind::SectionHeader => {
            let mut header = apply_row_height(
                row().w_full().px(8.0).gap(6.0).center_y().role("none"),
                row_height,
            );
            if let Some(leading) = option.leading {
                header = header.child(leading.into_el());
            }
            let has_custom_label = option.label_el.is_some();
            let mut label = match option.label_el {
                Some(el) => el.into_el(),
                None => text(option.label).font(tok.section_font).color(tok.text_weak),
            };
            label = label.grow(1.0).shrink();
            if !has_custom_label {
                label = label.truncate();
            }
            header = header.child(label);
            if let Some(trailing) = option.trailing {
                header = header.child(trailing.into_el());
            }
            return bind.bind_disabled_item(header);
        }
        PopupItemKind::Divider => {
            let sep = apply_row_height(
                row()
                    .w_full()
                    .px(8.0)
                    .center_y()
                    .role("separator")
                    .a11y_hidden()
                    .child(
                        el().key("line")
                            .w_full()
                            .h(tok.divider_thickness)
                            .fill(tok.border_weak)
                            .a11y_hidden(),
                    ),
                row_height,
            );
            return bind.bind_disabled_item(sep);
        }
        PopupItemKind::Option => {}
    }
    let active = active && option.is_selectable();
    let PopupRowRef {
        id,
        label,
        label_el,
        description,
        leading,
        trailing,
        trailing_actions,
        selected,
        disabled,
        ..
    } = option;
    let has_actions = !trailing_actions.is_empty();

    let make_option = |visual: El| match option_pos {
        Some((opt_pos, opt_count)) => {
            let mut h_item = headless::ListboxItem::new(id, label)
                .disabled(disabled)
                .selected(selected)
                .visual(visual);
            if let Some(desc) = description {
                h_item = h_item.description(desc);
            }
            if multiselectable {
                h_item.build_virtual_option_selected(opt_pos, opt_count, active)
            } else {
                h_item.build_virtual_option(opt_pos, opt_count, active)
            }
        }
        None => {
            let mut row_el = visual
                .role("option")
                .label(label)
                .disabled(disabled)
                .focus_selected(active);
            if multiselectable {
                row_el = row_el.checked(selected);
            }
            if let Some(desc) = description.and_then(crate::headless::nonblank) {
                row_el = row_el.description(desc);
            }
            row_el
        }
    };
    if !has_actions && !outer_is_row {
        let mut item = apply_row_height(
            row()
                .w_full()
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(row_r)
                .transition(Transition::opacity())
                .fill(if active { tok.hover } else { Color::TRANSPARENT }),
            row_height,
        );
        if !active && !disabled {
            item = tok.apply_hover_motion(item.hover(tok.hover));
        }
        let item = make_option(populate_option_body(tok, item, label, description, leading, label_el, trailing));
        return if disabled {
            bind.bind_disabled_item(item.layer_opacity(0.5))
        } else {
            bind.bind_item(item, i, id.to_owned())
        };
    }

    // Composite row (eager or lazy) or lazy option row: outer `row()` receives `{list_key}-row-{id}`
    // from `virtual_rows` (and `virtual_selected_row`), inner `role="option"` carries
    // `{list_key}-option-{id}`, and any `trailing_actions` sit as siblings outside `role="option"`.
    let mut outer = apply_row_height(row().w_full().center_y().role("none"), row_height);
    let mut opt_visual = row().grow(1.0).shrink().min_w(0.0).px(8.0).gap(8.0).center_y();
    opt_visual = match row_height {
        RowHeight::Fixed(_) => opt_visual.h_full(),
        RowHeight::Auto { min } => opt_visual.min_h(min),
    };
    if has_actions {
        outer = outer
            .radius(row_r)
            .transition(Transition::opacity())
            .fill(if active { tok.hover } else { Color::TRANSPARENT });
        if !active && !disabled {
            outer = tok.apply_hover_motion(outer.hover(tok.hover));
        }
    } else {
        opt_visual = opt_visual
            .radius(row_r)
            .transition(Transition::opacity())
            .fill(if active { tok.hover } else { Color::TRANSPARENT });
        if !active && !disabled {
            opt_visual = tok.apply_hover_motion(opt_visual.hover(tok.hover));
        }
    }
    // When `outer_is_row` is true (always for eager lists and for lazy lists paired with
    // `row_is_composite`), outer carries `{list_key}-row-{id}` and inner `role="option"` carries
    // `{list_key}-option-{id}`. If a lazy caller omitted `row_is_composite`, avoid a duplicate
    // key collision against the outer virtual row defensively.
    let inner_key = if outer_is_row {
        format!("{list_key}-option-{row_id}")
    } else {
        format!("{list_key}-option-{row_id}-content")
    };
    let opt_el =
        make_option(populate_option_body(tok, opt_visual, label, description, leading, label_el, trailing))
            .key(inner_key);
    let opt_el = if disabled {
        bind.bind_disabled_item(opt_el.layer_opacity(0.5))
    } else {
        bind.bind_item(opt_el, i, id.to_owned())
    };
    if has_actions {
        let actions = row()
            .key("actions")
            .pr(4.0)
            .gap(2.0)
            .center_y()
            .role("none")
            .children(trailing_actions.iter().cloned());
        outer.child(opt_el).child(actions)
    } else {
        outer.child(opt_el)
    }
}
