//! Read-only [`DescriptionList`] component for aligned label-and-value rows in details panes,
//! About boxes, and inspectors (HTML `<dl>` / `<dt>` / `<dd>`).
//!
//! Each item pairs a muted [`Kit`] term label (`role("term")`, AccessKit `Role::Term`, web `<dt>`)
//! with a wrapped, selectable value (`role("definition")`, AccessKit `Role::Definition`, web
//! `<dd>`) inside a single `role("description-list")` container (`Role::DescriptionList`, web
//! `<dl>`). Plain and monospace text values share one [`El::selection_group`] by default so users
//! can drag-select or `Select All` across rows as a single group. Custom interactive values (such
//! as a [`Link`](crate::Link) or [`Badge`](crate::Badge)) pass through [`DescriptionList::item_el`]
//! untouched.

use rune::{Align, El, TextStyle, col, el, row, text};

use crate::tokens::metrics::non_neg;
use crate::{ControlSize, Kit, nonblank};

/// How each label-and-value pair in a [`DescriptionList`] is arranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DescriptionListLayout {
    /// Aligned fixed-width label column beside the flexible wrapping value column (default).
    /// Reverses automatically under [`rune::Direction::Rtl`].
    #[default]
    Horizontal,
    /// Full-width label stacked above the full-width value (useful for narrow side panes).
    Stacked,
}

enum ItemValue {
    Text(String),
    Mono(String),
    El(El),
}

struct Entry {
    label: String,
    value: ItemValue,
}

struct ListMetrics {
    label_width: f32,
    column_gap: f32,
    row_gap: f32,
    stacked_gap: f32,
    divider_py: f32,
    label_font: TextStyle,
    value_font: TextStyle,
    mono_font: TextStyle,
}

fn list_metrics(k: &Kit, size: ControlSize) -> ListMetrics {
    let mono_for = |base: TextStyle| TextStyle {
        size: (base.size - k.text_size(1.0)).max(k.text_size(10.0)),
        weight: base.weight,
        line_height: base.line_height,
        ..k.ty.mono
    };
    match size {
        ControlSize::Mini => {
            let value_font = k.ty.small.lh(k.text_size(16.0));
            ListMetrics {
                label_width: k.text_size(88.0),
                column_gap: 8.0,
                row_gap: 4.0,
                stacked_gap: 1.0,
                divider_py: 3.0,
                label_font: k.ty.small.lh(k.text_size(16.0)),
                value_font,
                mono_font: mono_for(value_font),
            }
        }
        ControlSize::Small => {
            let value_font = k.ty.text_xsmall.lh(k.text_size(16.0));
            ListMetrics {
                label_width: k.text_size(100.0),
                column_gap: 10.0,
                row_gap: 6.0,
                stacked_gap: 1.0,
                divider_py: 4.0,
                label_font: k.caption(),
                value_font,
                mono_font: mono_for(value_font),
            }
        }
        ControlSize::Regular => ListMetrics {
            label_width: k.text_size(112.0),
            column_gap: 12.0,
            row_gap: 8.0,
            stacked_gap: 2.0,
            divider_py: 6.0,
            label_font: k.caption(),
            value_font: k.ty.ui,
            mono_font: mono_for(k.ty.ui),
        },
        ControlSize::Large => ListMetrics {
            label_width: k.text_size(132.0),
            column_gap: 14.0,
            row_gap: 10.0,
            stacked_gap: 2.0,
            divider_py: 8.0,
            label_font: k.ty.text_xsmall,
            value_font: k.ty.body,
            mono_font: mono_for(k.ty.body),
        },
        ControlSize::ExtraLarge => ListMetrics {
            label_width: k.text_size(152.0),
            column_gap: 16.0,
            row_gap: 12.0,
            stacked_gap: 3.0,
            divider_py: 10.0,
            label_font: k.ty.ui,
            value_font: k.ty.body,
            mono_font: mono_for(k.ty.body),
        },
    }
}

/// Read-only label-and-value rows backed by [`Kit`] tokens and semantic description-list roles.
///
/// The root emits `role("description-list")` (`rune::a11y::Role::DescriptionList`, HTML `<dl>`).
/// Each item's layout container carries `role("none")` so assistive technology sees direct
/// `role("term")` (`Role::Term`, `<dt>`) and `role("definition")` (`Role::Definition`, `<dd>`)
/// children without redundant intermediate groups. Plain and monospace values wrap and share a
/// single [`El::selection_group`] by default.
///
/// ```
/// # use rune_kit_core::{DescriptionList, Kit, Link};
/// # let k = Kit::neutral(true);
/// # struct App { opened: bool }
/// # let _ =
/// DescriptionList::new()
///     .label("Package details")
///     .item("Version", "1.4.2")
///     .item("Size", "3.1 MB")
///     .item_el(
///         "Location",
///         Link::new("Open folder")
///             .on_press(|s: &mut App| s.opened = true)
///             .build(&k),
///     )
///     .build(&k)
/// # ;
/// ```
pub struct DescriptionList {
    key: Option<String>,
    label: Option<String>,
    entries: Vec<Entry>,
    size: ControlSize,
    layout: DescriptionListLayout,
    label_width: Option<f32>,
    label_align: Align,
    column_gap: Option<f32>,
    row_gap: Option<f32>,
    dividers: bool,
    selectable: bool,
    selectable_labels: bool,
}

impl DescriptionList {
    /// Creates an empty description list with horizontal layout, [`ControlSize::Regular`] metrics,
    /// and group text selection enabled for values.
    pub fn new() -> DescriptionList {
        DescriptionList {
            key: None,
            label: None,
            entries: Vec::new(),
            size: ControlSize::Regular,
            layout: DescriptionListLayout::Horizontal,
            label_width: None,
            label_align: Align::Start,
            column_gap: None,
            row_gap: None,
            dividers: false,
            selectable: true,
            selectable_labels: false,
        }
    }

    /// Sets an explicit element key on the built root container. Blank values are ignored.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }

    /// Sets an optional accessible name on the `description-list` root. Blank values are ignored.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Appends a read-only row with a plain text label and a wrapping text value.
    pub fn item(mut self, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.entries.push(Entry { label: label.into(), value: ItemValue::Text(value.into()) });
        self
    }

    /// Appends a read-only row whose value is set in the kit's monospace face (`k.ty.mono`), for
    /// versions, hashes, identifiers, paths, or tabular numbers.
    pub fn item_mono(mut self, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.entries.push(Entry { label: label.into(), value: ItemValue::Mono(value.into()) });
        self
    }

    /// Appends a row with a plain text label and a custom value element (such as a built
    /// [`Link`](crate::Link), [`Badge`](crate::Badge), or inline `row()`).
    pub fn item_el(mut self, label: impl Into<String>, value: El) -> Self {
        self.entries.push(Entry { label: label.into(), value: ItemValue::El(value) });
        self
    }

    /// Appends multiple plain `(label, value)` rows from an iterator.
    pub fn items<L, V>(mut self, iter: impl IntoIterator<Item = (L, V)>) -> Self
    where
        L: Into<String>,
        V: Into<String>,
    {
        self.entries.extend(iter.into_iter().map(|(label, value)| Entry {
            label: label.into(),
            value: ItemValue::Text(value.into()),
        }));
        self
    }

    /// Scales default label width, gaps, divider padding, and typography to `size`
    /// ([`ControlSize::Regular`] by default).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Arranges rows side-by-side ([`DescriptionListLayout::Horizontal`], default) or stacked
    /// ([`DescriptionListLayout::Stacked`]).
    pub fn layout(mut self, layout: DescriptionListLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Overrides the aligned label column width in points for [`DescriptionListLayout::Horizontal`]
    /// layout (default scales with [`ControlSize`], `112.0` at [`ControlSize::Regular`]).
    /// Non-finite or negative values clamp to `0.0`.
    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = Some(non_neg(width));
        self
    }

    /// Aligns label text within its column ([`Align::Start`] by default). Uses logical alignment
    /// so `Start` and `End` flip automatically under [`rune::Direction::Rtl`].
    pub fn label_align(mut self, align: Align) -> Self {
        self.label_align = align;
        self
    }

    /// Overrides the horizontal gap in points between the label column and value column in
    /// [`DescriptionListLayout::Horizontal`] layout. Non-finite or negative values clamp to `0.0`.
    pub fn column_gap(mut self, gap: f32) -> Self {
        self.column_gap = Some(non_neg(gap));
        self
    }

    /// Overrides the vertical spacing in points between rows. When [`Self::dividers`] is enabled,
    /// each divider is centred inside this gap. Non-finite or negative values clamp to `0.0`.
    pub fn row_gap(mut self, gap: f32) -> Self {
        self.row_gap = Some(non_neg(gap));
        self
    }

    /// Draws subtle decorative hairline rules (`k.c.border_muted`, hidden from assistive
    /// technology) between consecutive rows (`false` by default).
    pub fn dividers(mut self, on: bool) -> Self {
        self.dividers = on;
        self
    }

    /// Enables or disables group text selection across values (`true` by default).
    pub fn selectable(mut self, on: bool) -> Self {
        self.selectable = on;
        self
    }

    /// Includes term labels alongside values in the list's [`El::selection_group`] when
    /// [`Self::selectable`] is enabled (`false` by default, so dragging or Select All copies
    /// values cleanly).
    pub fn selectable_labels(mut self, on: bool) -> Self {
        self.selectable_labels = on;
        self
    }

    /// Builds the description list element. Row flow and logical text alignment mirror
    /// automatically under [`rune::Direction::Rtl`].
    pub fn build(self, k: &Kit) -> El {
        let m = list_metrics(k, self.size);
        let label_width = self.label_width.unwrap_or(m.label_width);
        let column_gap = self.column_gap.unwrap_or(m.column_gap);
        let row_gap = self.row_gap.unwrap_or(m.row_gap);
        let row_py = if self.dividers {
            self.row_gap.map_or(m.divider_py, |g| g * 0.5)
        } else {
            0.0
        };
        let label_top_pad = ((m.value_font.line_height - m.label_font.line_height) * 0.5).max(0.0);
        let divider_thickness = k.divider_thickness();
        let select_labels = self.selectable && self.selectable_labels;

        let mut root = col()
            .role("description-list")
            .w_full()
            .items_stretch()
            .selection_group(self.selectable);
        if !self.dividers && row_gap > 0.0 {
            root = root.gap(row_gap);
        }
        if let Some(key) = self.key {
            root = root.key(key);
        }
        if let Some(label) = self.label {
            root = root.label(label);
        }

        for (i, entry) in self.entries.into_iter().enumerate() {
            if self.dividers && i > 0 {
                root = root.child(
                    el().key(format!("divider-{i}"))
                        .role("separator")
                        .w_full()
                        .h(divider_thickness)
                        .fill(k.c.border_muted)
                        .a11y_hidden(),
                );
            }

            let label_text = text(entry.label)
                .key("text")
                .font(m.label_font)
                .color(k.c.text_muted)
                .align(self.label_align)
                .wrap()
                .w_full()
                .selectable(select_labels);

            let value_node = match entry.value {
                ItemValue::Text(v) => text(v)
                    .key("text")
                    .font(m.value_font)
                    .color(k.c.text_base)
                    .wrap()
                    .w_full()
                    .selectable(self.selectable),
                ItemValue::Mono(v) => text(v)
                    .key("text")
                    .font(m.mono_font)
                    .color(k.c.text_base)
                    .wrap()
                    .w_full()
                    .selectable(self.selectable),
                ItemValue::El(custom) => custom,
            };

            let item_key = format!("item-{i}");
            let mut item_el = match self.layout {
                DescriptionListLayout::Horizontal => {
                    let mut term = el()
                        .key("term")
                        .role("term")
                        .w(label_width)
                        .shrink_by(0.0)
                        .child(label_text);
                    if label_top_pad > 0.0 {
                        term = term.pt(label_top_pad);
                    }
                    let definition = col()
                        .key("definition")
                        .role("definition")
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .items_start()
                        .child(value_node);
                    row()
                        .key(item_key)
                        .role("none")
                        .w_full()
                        .items_start()
                        .gap(column_gap)
                        .child(term)
                        .child(definition)
                }
                DescriptionListLayout::Stacked => {
                    let term = el().key("term").role("term").w_full().child(label_text);
                    let definition = col()
                        .key("definition")
                        .role("definition")
                        .w_full()
                        .items_start()
                        .child(value_node);
                    col()
                        .key(item_key)
                        .role("none")
                        .w_full()
                        .items_start()
                        .gap(m.stacked_gap)
                        .child(term)
                        .child(definition)
                }
            };
            if row_py > 0.0 {
                item_el = item_el.py(row_py);
            }
            root = root.child(item_el);
        }

        root
    }
}

impl Default for DescriptionList {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "description_list_tests.rs"]
mod tests;
