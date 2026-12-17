//! General-purpose multi-line and composite [`ListRow`] component for lists outside sidebars and
//! menus (dialogs, settings views, pickers, and management screens).
//!
//! Renders a primary title, optional muted multi-line [`ListRow::description`], optional
//! [`ListRow::leading`] visuals (icons, swatches, thumbnails), optional decorative
//! [`ListRow::trailing_accessory`] / [`ListRow::chevron`] indicators (chevrons, value hints,
//! badges, keybinds, or status pills), and optional independent [`ListRow::trailing`] controls
//! (switches, buttons, or icon buttons) styled with standard [`Kit`] tokens. Decorative
//! accessories stay inside the press target and are hidden from the accessibility tree so rows
//! without interactive trailing controls hover and click edge-to-edge; [`ListRow::trailing`]
//! controls sit beside the `"trigger"` press target as siblings (matching
//! [`Collapsible::trailing`](crate::Collapsible::trailing)) so controls stay independently
//! focusable and clickable without nesting interactive elements inside a button role.

use rune::{Color, El, IntoPressHandler, TextStyle, col, icon, row, text};

use crate::{Acts, ControlSize, FocusRingMetrics, Kit, State, nonblank};

type TitleRender = Box<dyn FnOnce(TextStyle, Color) -> El>;

struct RowMetrics {
    min_height: f32,
    px: f32,
    py: f32,
    gap: f32,
    text_gap: f32,
    trailing_gap: f32,
    chevron: f32,
    radius: f32,
    title_font: TextStyle,
    description_font: TextStyle,
}

fn row_metrics(k: &Kit, size: ControlSize) -> RowMetrics {
    let mut m = match size {
        ControlSize::Mini => RowMetrics {
            min_height: k.text_size(24.0),
            px: 6.0,
            py: 3.0,
            gap: 6.0,
            text_gap: 1.0,
            trailing_gap: 4.0,
            chevron: k.text_size(12.0),
            radius: k.radius_sm(),
            title_font: k.ty.small_medium,
            description_font: k.ty.small,
        },
        ControlSize::Small => RowMetrics {
            min_height: k.text_size(28.0),
            px: 8.0,
            py: 4.0,
            gap: 8.0,
            text_gap: 1.0,
            trailing_gap: 6.0,
            chevron: k.text_size(12.0),
            radius: k.radius_sm(),
            title_font: k.ty.small_medium.lh(k.text_size(16.0)),
            description_font: k.caption(),
        },
        ControlSize::Regular => RowMetrics {
            min_height: k.text_size(36.0),
            px: 10.0,
            py: 6.0,
            gap: 10.0,
            text_gap: 2.0,
            trailing_gap: 8.0,
            chevron: k.text_size(14.0),
            radius: k.radius_md(),
            title_font: k.ty.ui_medium,
            description_font: k.caption(),
        },
        ControlSize::Large => RowMetrics {
            min_height: k.text_size(44.0),
            px: 12.0,
            py: 8.0,
            gap: 12.0,
            text_gap: 2.0,
            trailing_gap: 8.0,
            chevron: k.text_size(16.0),
            radius: k.radius_md(),
            title_font: k.ty.body_medium,
            description_font: k.ty.text_xsmall,
        },
        ControlSize::ExtraLarge => RowMetrics {
            min_height: k.text_size(52.0),
            px: 14.0,
            py: 10.0,
            gap: 12.0,
            text_gap: 3.0,
            trailing_gap: 10.0,
            chevron: k.text_size(16.0),
            radius: k.radius_md(),
            title_font: k.ty.body_medium,
            description_font: k.ty.ui,
        },
    };
    m.min_height = k.touch_floor(m.min_height);
    m
}

/// A general multi-line or composite list row backed by [`Kit`] tokens.
///
/// Without [`Self::on_press`], the row renders as a non-interactive
/// `listitem` (any interactive [`Self::trailing`] controls remain focusable and clickable). With
/// a press handler and no [`Self::trailing`] slot, the row itself is the full-width focusable
/// `listitem` target (including any decorative [`Self::trailing_accessory`] elements or
/// [`Self::chevron`]); with a [`Self::trailing`] slot, the leading/text/accessory body becomes a
/// `button` keyed `"trigger"` beside a sibling `"trailing"` container so assistive technology
/// never nests controls inside a button role.
///
/// ```
/// # use rune_kit_core::{Kit, ListRow, Switch};
/// # let k = Kit::neutral(true);
/// # struct App { enabled: bool, opened: bool }
/// # let _ =
/// ListRow::new("Notifications")
///     .key("notifications")
///     .description("Send alerts when someone mentions you.")
///     .trailing(
///         Switch::new(true)
///             .label("Enable notifications")
///             .hide_label()
///             .on_toggle(|s: &mut App| s.enabled = !s.enabled)
///             .build(&k),
///     )
///     .on_press(|s: &mut App| s.opened = true)
///     .build(&k)
/// # ;
/// ```
pub struct ListRow {
    key: Option<String>,
    title: String,
    title_el: Option<TitleRender>,
    description: Option<String>,
    leading: Vec<El>,
    trailing_accessory: Vec<El>,
    chevron: bool,
    trailing: Vec<El>,
    size: ControlSize,
    selected: bool,
    state: State,
    acts: Acts,
}

impl ListRow {
    /// Creates a row with `title` as its primary text and accessible name.
    #[inline]
    pub fn new(title: impl Into<String>) -> ListRow {
        ListRow::new_inner(title.into())
    }

    fn new_inner(title: String) -> ListRow {
        ListRow {
            key: None,
            title,
            title_el: None,
            description: None,
            leading: Vec::new(),
            trailing_accessory: Vec::new(),
            chevron: false,
            trailing: Vec::new(),
            size: ControlSize::Regular,
            selected: false,
            state: State::Rest,
            acts: Acts::default(),
        }
    }

    /// Sets an explicit element key on the built root row. Blank values are ignored.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }

    /// Sets an optional muted secondary line (subtitle/description) under the title, wrapped
    /// across multiple lines when constrained horizontally. Also populates the row's accessible
    /// description. Blank values are omitted.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Draws the title with `f`, given the resolved title font and ink colour (for example a
    /// title paired with an inline [`Badge`](crate::Badge) or styled spans). The plain string
    /// passed to [`Self::new`] remains the accessible name.
    pub fn title_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.title_el = Some(Box::new(f));
        self
    }

    /// Appends a leading element before the text column (icon, swatch, avatar, or thumbnail).
    /// Sits inside the row's press target on interactive rows and is hidden from the accessibility
    /// tree so the plain title stays the accessible label.
    pub fn leading(mut self, el: El) -> Self {
        self.leading.push(el);
        self
    }

    /// Appends a decorative trailing element inside the row's press target (chevron, value hint,
    /// [`Badge`](crate::Badge), [`Keybind`](crate::Keybind), or status pill). Unlike
    /// [`Self::trailing`], accessories stay inside the press target and are hidden from the
    /// accessibility tree (matching [`Self::leading`]), so interactive rows without independent
    /// [`Self::trailing`] controls hover, press, focus, dim, and click cleanly edge-to-edge. When
    /// combined with [`Self::trailing`] controls, accessories sit at the trailing edge of
    /// `"trigger"` beside the sibling `"trailing"` slot.
    pub fn trailing_accessory(mut self, el: El) -> Self {
        self.trailing_accessory.push(el);
        self
    }

    /// Appends a standard muted disclosure chevron (`k.glyph.caret_right`, tinted `k.c.icon_muted`,
    /// scaled to [`ControlSize`], and mirrored automatically under [`rune::Direction::Rtl`]) at
    /// the trailing edge of the row's press target, after any [`Self::trailing_accessory`]
    /// elements. Treated as a decorative accessory (hidden from the accessibility tree and sharing
    /// the row's hover, press, click target, and disabled dimming).
    pub fn chevron(mut self) -> Self {
        self.chevron = true;
        self
    }

    /// Appends an independent trailing control at the end of the row (such as a
    /// [`Switch`](crate::Switch), [`Button`](crate::Button), or [`IconButton`](crate::IconButton)).
    /// On interactive rows, sits beside the `"trigger"` press target as a sibling in both
    /// hit-testing and the accessibility tree so interactive controls stay independently focusable
    /// and clickable without nesting inside a button role.
    ///
    /// For decorative trailing visuals that should share the row's hover fill and press target
    /// (chevrons, badges, keybind hints, or status pills), use [`Self::trailing_accessory`] or
    /// [`Self::chevron`] instead.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing.push(el);
        self
    }

    /// Scales minimum height, padding, gaps, corner radius, and typography to `size`
    /// ([`ControlSize::Regular`] by default).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Marks the row as selected, painting the kit's selected fill (`k.c.pressed`) and exposing
    /// the accessible `selected` state on the `listitem`.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    crate::controls::state_setters!(
        /// Forces a visual [`State`] (`Rest` lets the runtime drive hover and press).
        /// On interactive rows with [`Self::trailing`] content, `State::Disabled` (or
        /// [`Self::disabled`]) disables and dims the row trigger while leaving trailing controls
        /// independently managed so callers can disable them without double-dimming.
    );

    /// Attaches a press handler accepting any [`IntoPressHandler`], invoked on click, `Space`,
    /// `Enter`, or assistive `Click`. Dropped when disabled.
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.acts.press_handler(handler.into_tx_handler());
        self
    }

    /// Builds the row element. Symmetric horizontal padding and `row()` layout flow reverse
    /// automatically under [`rune::Direction::Rtl`].
    pub fn build(self, k: &Kit) -> El {
        let m = row_metrics(k, self.size);
        let interactive = !self.acts.is_empty();
        let enabled = self.state != State::Disabled;
        let has_trailing = !self.trailing.is_empty();
        let label = nonblank(self.title.clone());
        let description = self.description;

        let leading_el = (!self.leading.is_empty())
            .then(|| row().key("leading").gap(m.gap).center_y().a11y_hidden().children(self.leading));

        let mut accessories = self.trailing_accessory;
        if self.chevron {
            accessories.push(
                icon(k.glyph.caret_right, m.chevron).key("chevron").color(k.c.icon_muted).mirror_in_rtl(),
            );
        }
        let accessory_el = (!accessories.is_empty())
            .then(|| row().key("trailing-accessory").gap(m.trailing_gap).center_y().a11y_hidden().children(accessories));

        let title_node = match self.title_el {
            Some(f) => f(m.title_font, k.c.text_base),
            None => text(self.title).key("title").font(m.title_font).color(k.c.text_base).truncate().w_full(),
        };
        let mut content = col().key("content").grow(1.0).shrink().min_w(0.0).gap(m.text_gap).a11y_hidden().child(title_node);
        if let Some(desc) = description.as_deref() {
            content = content.child(
                text(desc).key("description").font(m.description_font).color(k.c.text_muted).wrap().w_full(),
            );
        }

        if interactive && has_trailing {
            let trigger = row()
                .key("trigger")
                .role("button")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .min_h(m.min_height)
                .px(m.px)
                .py(m.py)
                .gap(m.gap)
                .center_y()
                .radius(m.radius)
                .focusable(enabled)
                .disabled(!enabled);
            let trigger = apply_a11y_text(trigger, label.as_deref(), description.as_deref());
            let trigger = if enabled { trigger.press_on_return() } else { trigger };
            let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
            let trigger = k.focus_ring_state(trigger, fr.width, fr.offset, self.state == State::Focus && enabled);
            let mut trigger = k.overlay_state(trigger, self.state, self.state == State::Hover, enabled);
            if let Some(lead) = leading_el {
                trigger = trigger.child(lead);
            }
            trigger = trigger.child(content);
            if let Some(acc) = accessory_el {
                trigger = trigger.child(acc);
            }
            let trigger = k.disabled_dim(trigger, !enabled);
            let trigger = self.acts.apply(trigger, enabled);

            let trailing = row()
                .key("trailing")
                .px(m.px)
                .py(m.py)
                .gap(m.trailing_gap)
                .center_y()
                .children(self.trailing);

            let mut root = row()
                .role("listitem")
                .w_full()
                .min_h(m.min_height)
                .items_stretch()
                .radius(m.radius)
                .focus_selected(self.selected)
                .child(trigger)
                .child(trailing);
            if self.selected {
                if let Some(l) = label.as_deref() {
                    root = root.label(l);
                }
                let fill = if enabled { k.c.pressed } else { k.c.pressed.alpha(k.c.pressed.a * 0.5) };
                root = root.fill(fill);
            }
            return apply_key(root, self.key);
        }

        let base = row()
            .w_full()
            .min_h(m.min_height)
            .px(m.px)
            .py(m.py)
            .gap(m.gap)
            .center_y()
            .radius(m.radius)
            .focus_selected(self.selected)
            .disabled(!enabled);
        let base = apply_a11y_text(base, label.as_deref(), description.as_deref());
        let base = if interactive {
            let base = base.focusable(enabled);
            let base = if enabled { base.press_on_return() } else { base };
            let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
            k.focus_ring_state(base, fr.width, fr.offset, self.state == State::Focus && enabled)
        } else {
            base
        };
        let mut root = apply_surface(k, base, self.state, self.selected, interactive && enabled);
        if let Some(lead) = leading_el {
            root = root.child(lead);
        }
        root = root.child(content);
        if let Some(acc) = accessory_el {
            root = root.child(acc);
        }
        if has_trailing {
            root = root.child(row().key("trailing").gap(m.trailing_gap).center_y().children(self.trailing));
        }
        let root = k.disabled_dim(root, !enabled);
        let root = self.acts.apply(root, enabled);
        apply_key(root.role("listitem"), self.key)
    }
}

fn apply_key(e: El, key: Option<String>) -> El {
    match key {
        Some(k) => e.key(k),
        None => e,
    }
}

fn apply_a11y_text(mut e: El, label: Option<&str>, description: Option<&str>) -> El {
    if let Some(l) = label {
        e = e.label(l);
    }
    if let Some(d) = description {
        e = e.description(d);
    }
    e
}

fn apply_surface(k: &Kit, e: El, state: State, selected: bool, live: bool) -> El {
    if selected {
        k.surface_state(e, state, k.c.pressed, k.c.hover, k.c.pressed, live)
    } else {
        k.overlay_state(e, state, state == State::Hover, live)
    }
}

#[cfg(test)]
#[path = "list_row_tests.rs"]
mod tests;
