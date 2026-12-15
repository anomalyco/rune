//! Row items, lazy row sources, height resolution, and row element building for [`super::PopupList`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, El, Transition, row, text};

use super::super::combobox::builder_setters;
use super::{PopupBind, RowKey};
use crate::{ComboboxOption, Kit, headless};

/// One row in a [`super::PopupList`]: `PopupItem::new("review", "/review").description("Review changes")`.
#[derive(Clone)]
pub struct PopupItem {
    pub(super) id: String,
    label: String,
    label_el: Option<El>,
    description: Option<String>,
    leading: Option<El>,
    trailing: Option<El>,
    selected: bool,
    pub(super) disabled: bool,
    height: Option<f32>,
}

impl PopupItem {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            label_el: None,
            description: None,
            leading: None,
            trailing: None,
            selected: false,
            disabled: false,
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
        /// Trailing element at the right edge of the row (a keybind hint, badge, or check icon).
        [some] trailing(el: El) => trailing;
        /// Whether this option is selected in a multiselectable listbox.
        [set] selected(selected: bool) => selected;
        [set] disabled(disabled: bool) => disabled;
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

/// The rows a popup list shows. It builds only those in its mounted window, asking each for its
/// item then.
pub(crate) trait PopupRows {
    fn len(&self) -> usize;
    fn id(&self, i: usize) -> Cow<'_, str>;
    fn disabled(&self, i: usize) -> bool;
    fn item(&self, i: usize) -> Cow<'_, PopupItem>;
    /// True when row element keys are purely index-based (`0..len`), so `virtual_rows_version`
    /// can skip O(n) key comparison across commits with the same list key and count.
    fn index_keyed(&self) -> bool { false }
    /// True when at least one row carries an explicit per-item height via [`PopupItem::height`].
    fn has_known_heights(&self) -> bool { false }
    /// Explicit per-item height for row `i`, if any.
    fn known_height(&self, _i: usize) -> Option<f32> { None }
    /// True when items are constructed lazily on demand (`from_count` / `from_count_keyed`), so
    /// mounted rows may carry explicit [`PopupItem::height`] without upfront inspection.
    fn lazy_items(&self) -> bool { false }
}

impl PopupRows for Vec<PopupItem> {
    fn len(&self) -> usize { self.as_slice().len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self[i].id) }
    fn disabled(&self, i: usize) -> bool { self[i].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> { Cow::Borrowed(&self[i]) }
    fn has_known_heights(&self) -> bool { self.iter().any(|item| item.height.is_some()) }
    fn known_height(&self, i: usize) -> Option<f32> { self.get(i).and_then(|item| item.height) }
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
    fn disabled(&self, i: usize) -> bool { (self.build)(i).disabled }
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

/// Option row `i` of `count`, highlighted when `active`.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_row(
    k: &Kit,
    option: &PopupItem,
    i: usize,
    count: usize,
    active: bool,
    multiselectable: bool,
    row_height: RowHeight,
    row_r: f32,
    bind: &dyn PopupBind,
) -> El {
    let mut item = row()
        .w_full()
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(row_r)
        .transition(Transition::opacity())
        .fill(if active { k.c.hover } else { Color::TRANSPARENT });
    item = match row_height {
        RowHeight::Fixed(h) => item.h(h),
        RowHeight::Auto { min } => item.min_h(min),
    };
    if !active && !option.disabled {
        item = k.apply_hover_motion(item.hover(k.c.hover));
    }
    if let Some(leading) = &option.leading {
        item = item.child(leading.clone());
    }
    let desc = option.description.as_deref().filter(|d| !d.is_empty());
    let mut label = match &option.label_el {
        Some(el) => el.clone(),
        None => text(&option.label).font(k.ty.ui_compact).color(k.c.text_base),
    };
    if desc.is_none() {
        label = label.grow(1.0);
    }
    label = label.shrink();
    if option.label_el.is_none() {
        label = label.truncate();
    }
    item = item.child(label.a11y_hidden());
    if let Some(desc) = desc {
        item = item.child(
            text(desc)
                .key("description")
                .font(k.ty.ui_compact)
                .color(k.c.text_weak)
                .grow(1.0)
                .shrink()
                .truncate()
                .a11y_hidden(),
        );
    }
    if let Some(trailing) = &option.trailing {
        item = item.child(trailing.clone());
    }
    let mut h_item = headless::ListboxItem::new(&option.id, &option.label)
        .disabled(option.disabled)
        .selected(option.selected)
        .visual(item);
    if let Some(desc) = option.description.as_deref() {
        h_item = h_item.description(desc);
    }
    let item = if multiselectable {
        h_item.build_virtual_option_selected(i, count, active)
    } else {
        h_item.build_virtual_option(i, count, active)
    };
    if option.disabled {
        bind.bind_disabled_item(k.disabled_dim(item, true))
    } else {
        bind.bind_item(item, i, option.id.clone())
    }
}
