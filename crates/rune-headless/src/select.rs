//! Composable headless [`Select`] primitive: pairs a caller-supplied trigger [`El`] with a
//! modal anchored listbox overlay (`role="combobox"` / `role="listbox"` / `role="option"`),
//! WAI-ARIA attributes, disabled-aware closed arrow stepping, grouped options, split
//! trigger/overlay rendering, focus return, and outside-press / Escape dismissal without any
//! default visual chrome.

use std::rc::Rc;

use rune::{El, HasPopup, Key, KeyHandler, Mods, Tx, TxHandler, col, row, text};

use crate::{
    Dismiss, FloatingPlacement, ListboxItem, Placement, Popover, StrHandler, content_key, nonblank,
    scrim_key, trigger_key,
};

/// One option in a [`Select`] with a stable identifier distinct from its display label.
///
/// Use with [`Select::options`] when option labels can repeat or when application state stores
/// a stable value ID independently of the visible text.
///
/// ```
/// use rune_headless::{Select, SelectOption};
///
/// let options = [
///     SelectOption::new("pool-a", "Fast").detail("Pool A"),
///     SelectOption::new("pool-b", "Fast").detail("Pool B"),
/// ];
/// let _select = Select::new("storage").options(&options).current(Some("pool-b"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    id: String,
    label: String,
    group: Option<String>,
    detail: Option<String>,
    disabled: bool,
}

impl SelectOption {
    /// Creates an option with a stable `id` and display `label`.
    ///
    /// `id` should be unique within a [`Select`]: each option row is keyed `{key}-option-{id}`,
    /// and [`Select::current`], [`Select::highlighted`], [`Select::step_closed`], and
    /// [`Select::on_choose`] match and report `id` while the trigger and listbox display `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into(), group: None, detail: None, disabled: false }
    }

    /// Optional section header this option appears under. Consecutive options with the same
    /// group share one header row; blank values are ignored.
    pub fn group(mut self, group: impl Into<String>) -> Self { self.group = nonblank(group); self }

    /// Secondary description text exposed to assistive technology (matching [`Select::details`]).
    /// Blank values are ignored.
    pub fn detail(mut self, detail: impl Into<String>) -> Self { self.detail = nonblank(detail); self }

    /// Marks this option as disabled: skipped by keyboard navigation and closed arrow stepping
    /// ([`Select::step_closed`]), exposed as disabled to assistive technology, and ignored on
    /// pointer press.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }

    /// Returns this option's stable identifier.
    pub fn id(&self) -> &str { &self.id }

    /// Returns this option's display label.
    pub fn label(&self) -> &str { &self.label }

    /// Returns this option's section header label, if any.
    pub fn group_label(&self) -> Option<&str> { self.group.as_deref() }

    /// Returns this option's secondary description text, if any.
    pub fn detail_text(&self) -> Option<&str> { self.detail.as_deref() }

    /// Returns whether this option is disabled.
    pub fn is_disabled(&self) -> bool { self.disabled }
}

impl From<&SelectOption> for SelectOption {
    fn from(option: &SelectOption) -> Self {
        option.clone()
    }
}

/// State passed to a [`Select::render_option`] render callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectOptionState<'a> {
    /// Zero-based index of this option in the full list.
    pub index: usize,
    /// Stable identifier of this option.
    pub id: &'a str,
    /// Display and accessible label of this option.
    pub label: &'a str,
    /// Optional section header label.
    pub group: Option<&'a str>,
    /// Resolved secondary description text (including any [`Select::details`] override).
    pub detail: Option<&'a str>,
    /// Whether this option matches [`Select::current`].
    pub selected: bool,
    /// Whether this enabled option matches [`Select::highlighted`].
    pub highlighted: bool,
    /// Whether this option is disabled.
    pub disabled: bool,
    /// Whether a group header row was emitted directly before this option.
    pub after_group_header: bool,
}

/// Standard option element key for a keyed [`Select`]: `{select_key}-option-{option_id}`.
pub fn select_option_key(select_key: &str, option_id: &str) -> String {
    format!("{select_key}-option-{option_id}")
}

/// Previous or next enabled option in `options` (`(id, disabled)` pairs) while a select is
/// closed, clamping at the first and last enabled option. When `current` is absent (or no longer
/// in `options`), `down == true` picks the first enabled option and `down == false` picks the
/// last enabled option.
pub fn step_select_option<'a>(
    options: &'a [(String, bool)],
    current: Option<&str>,
    down: bool,
) -> Option<&'a str> {
    let next = match current.and_then(|c| options.iter().position(|(id, _)| id == c)) {
        Some(i) if down => ((i + 1)..options.len()).find(|&j| !options[j].1)?,
        Some(i) => (0..i).rev().find(|&j| !options[j].1)?,
        None if down => options.iter().position(|(_, disabled)| !disabled)?,
        None => options.iter().rposition(|(_, disabled)| !disabled)?,
    };
    Some(options[next].0.as_str())
}

type RenderOptionFn = Box<dyn Fn(SelectOptionState<'_>) -> El>;
type RenderGroupFn = Box<dyn Fn(usize, &str) -> El>;
type WrapElFn = Box<dyn FnOnce(El) -> El>;

/// Composable headless select (`role="combobox"` trigger + modal anchored `role="listbox"` overlay)
/// built on [`Popover`], [`ListboxItem`], [`FloatingPlacement`], and [`Dismiss`].
///
/// Supports both combined rendering ([`Self::build`]) and split rendering
/// ([`Self::build_trigger`] + [`Self::build_overlay`]) for clipped or memoized trigger subtrees.
pub struct Select {
    key: String,
    options: Vec<SelectOption>,
    details: Vec<Option<String>>,
    current: Option<String>,
    current_label: Option<String>,
    match_current_by_id: bool,
    highlighted: Option<String>,
    label: Option<String>,
    placeholder: String,
    open: bool,
    disabled: bool,
    step_closed: bool,
    has_popup: bool,
    key_options_by_index: bool,
    emit_active_descendant: bool,
    floating: FloatingPlacement,
    modal_wheel_outside: bool,
    trigger: Option<El>,
    surface: Option<El>,
    rows_container: Option<El>,
    wrap_rows: Option<WrapElFn>,
    wrap_anchored: Option<WrapElFn>,
    render_option: Option<RenderOptionFn>,
    render_group: Option<RenderGroupFn>,
    toggle: Option<TxHandler>,
    dismiss: Option<Dismiss>,
    choose: Option<StrHandler>,
}

impl Select {
    /// Creates a headless select keyed `key` (closed, enabled, `BottomStart` placement,
    /// `aria-haspopup="listbox"`, option keys `{key}-option-{id}`, and `active_descendant`
    /// enabled by default).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            options: Vec::new(),
            details: Vec::new(),
            current: None,
            current_label: None,
            match_current_by_id: true,
            highlighted: None,
            label: None,
            placeholder: String::new(),
            open: false,
            disabled: false,
            step_closed: false,
            has_popup: true,
            key_options_by_index: false,
            emit_active_descendant: true,
            floating: FloatingPlacement::new(Placement::BottomStart),
            modal_wheel_outside: false,
            trigger: None,
            surface: None,
            rows_container: None,
            wrap_rows: None,
            wrap_anchored: None,
            render_option: None,
            render_group: None,
            toggle: None,
            dismiss: None,
            choose: None,
        }
    }

    /// Returns this select's base key.
    pub fn key(&self) -> &str { &self.key }
    /// Returns whether this select is currently open.
    pub fn is_open(&self) -> bool { self.open }
    /// Returns whether this select is disabled.
    pub fn is_disabled(&self) -> bool { self.disabled }
    /// Returns the placeholder text.
    pub fn placeholder_text(&self) -> &str { &self.placeholder }
    /// Returns the resolved accessible name (explicit [`Self::label`] or [`Self::placeholder`]).
    pub fn accessible_name(&self) -> String {
        self.label.clone().unwrap_or_else(|| self.placeholder.clone())
    }

    /// Resolves the trigger's display and accessibility value label: explicit
    /// [`Self::current_label`] wins, else looks up [`Self::current`] by ID in options (when
    /// [`Self::match_current_by_id`] is true) or returns [`Self::current`] directly.
    pub fn resolve_current_label(&self) -> Option<String> {
        self.current_label.clone().or_else(|| {
            self.current.as_deref().and_then(|id| {
                if self.match_current_by_id {
                    self.options.iter().find(|opt| opt.id == id).map(|opt| opt.label.clone())
                } else {
                    Some(id.to_owned())
                }
            })
        })
    }

    /// Appends one [`SelectOption`].
    pub fn option(mut self, option: impl Into<SelectOption>) -> Self {
        self.options.push(option.into());
        self
    }

    /// Appends multiple [`SelectOption`]s.
    pub fn options(mut self, options: impl IntoIterator<Item = impl Into<SelectOption>>) -> Self {
        self.options.extend(options.into_iter().map(Into::into));
        self
    }

    /// Per-option secondary description overrides (in option order; `None` keeps
    /// [`SelectOption::detail`]).
    pub fn details<S: AsRef<str>>(mut self, details: &[Option<S>]) -> Self {
        self.details = details.iter().map(|d| d.as_ref().map(|s| s.as_ref().to_owned())).collect();
        self
    }

    /// Sets the currently chosen option identifier.
    pub fn current(mut self, current: Option<&str>) -> Self { self.current = current.map(str::to_owned); self }
    /// Explicit display label exposed as the trigger's accessibility value instead of looking up
    /// [`Self::current`] in options (useful for out-of-list values or split memoized triggers).
    pub fn current_label(mut self, label: Option<impl Into<String>>) -> Self { self.current_label = label.map(Into::into); self }
    /// When `true` (default), [`Self::resolve_current_label`] returns `None` if [`Self::current`]
    /// matches no option ID. When `false`, unmatched [`Self::current`] values are returned verbatim.
    pub fn match_current_by_id(mut self, enabled: bool) -> Self { self.match_current_by_id = enabled; self }
    /// Sets the highlighted option identifier while open.
    pub fn highlighted(mut self, id: Option<&str>) -> Self { self.highlighted = id.map(str::to_owned); self }
    /// Accessible name shared by the trigger and the open listbox.
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = Some(label.into()); self }
    /// Fallback accessible name when [`Self::label`] is unset.
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self { self.placeholder = placeholder.into(); self }
    /// Controls whether the listbox overlay is mounted and `aria-expanded` is true.
    pub fn open(mut self, open: bool) -> Self { self.open = open; self }
    /// Disables the select: suppresses trigger handlers and omits the overlay.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// When `true`, bare `Up` and `Down` while closed call [`Self::on_choose`] with the adjacent
    /// enabled option (clamping at the ends) without opening the popup. `Alt+Down`, `Space`, and
    /// pointer presses still open the popup.
    pub fn step_closed(mut self, enabled: bool) -> Self { self.step_closed = enabled; self }
    /// Whether the trigger emits `aria-haspopup="listbox"` and `aria-controls="{key}-content"`
    /// (default `true`). Set `false` for standalone field triggers driving a custom picker.
    pub fn has_popup(mut self, enabled: bool) -> Self { self.has_popup = enabled; self }
    /// When `true`, option rows are keyed `option{i}` instead of `{key}-option-{id}` (default `false`).
    pub fn key_options_by_index(mut self, enabled: bool) -> Self { self.key_options_by_index = enabled; self }
    /// Whether the open listbox sets `aria-activedescendant` to the highlighted, selected, or
    /// first enabled option (default `true`).
    pub fn emit_active_descendant(mut self, enabled: bool) -> Self { self.emit_active_descendant = enabled; self }

    /// Preferred placement relative to the trigger (preserves the current gap).
    pub fn placement(mut self, placement: Placement) -> Self {
        let gap = self.floating.gap_points();
        self.floating = FloatingPlacement::new(placement).gap(gap);
        self
    }

    /// Distance in points between trigger and floating listbox (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self { self.floating = self.floating.gap(gap); self }
    /// Full [`FloatingPlacement`] configuration for the open listbox overlay.
    pub fn floating(mut self, floating: FloatingPlacement) -> Self { self.floating = floating; self }
    /// Dismisses the open listbox on a non-momentum wheel event outside its surface and forwards
    /// that wheel to what lies beneath. Requires [`Self::on_close`], [`Self::on_close_tx`], or
    /// [`Self::dismiss`] (in any order).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self { self.modal_wheel_outside = enabled; self }
    /// Supplies the custom trigger visual [`El`].
    pub fn trigger(mut self, trigger: El) -> Self { self.trigger = Some(trigger); self }
    /// Supplies the custom listbox surface [`El`] (`role="listbox"` is applied onto it).
    pub fn surface(mut self, surface: El) -> Self { self.surface = Some(surface); self }
    /// Supplies the custom rows container [`El`] holding option and group-header children.
    pub fn rows_container(mut self, container: El) -> Self { self.rows_container = Some(container); self }
    /// Wraps the built rows container before mounting it inside the listbox surface.
    pub fn wrap_rows(mut self, wrap: impl FnOnce(El) -> El + 'static) -> Self { self.wrap_rows = Some(Box::new(wrap)); self }
    /// Wraps the anchored overlay element after [`FloatingPlacement::apply`].
    pub fn wrap_anchored(mut self, wrap: impl FnOnce(El) -> El + 'static) -> Self { self.wrap_anchored = Some(Box::new(wrap)); self }
    /// Render-prop slot invoked for every option with its [`SelectOptionState`].
    pub fn render_option(mut self, render: impl Fn(SelectOptionState<'_>) -> El + 'static) -> Self { self.render_option = Some(Box::new(render)); self }
    /// Render-prop slot invoked for the first option of each consecutive distinct non-blank group
    /// (`(first_option_index, group_label)`).
    pub fn render_group(mut self, render: impl Fn(usize, &str) -> El + 'static) -> Self { self.render_group = Some(Box::new(render)); self }
    /// Registers a trigger press callback (open or close the listbox).
    pub fn on_toggle<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self { self.on_toggle_handler(TxHandler::new(move |s: &mut S, _: &mut Tx| f(s))) }
    /// [`Self::on_toggle`] receiving [`Tx`].
    pub fn on_toggle_tx<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_toggle_handler(TxHandler::new(f)) }
    /// Installs a pre-erased [`TxHandler`] for trigger toggle presses.
    pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self { self.toggle = Some(handler); self }
    /// Supplies a custom [`Dismiss`] strategy for the open listbox.
    pub fn dismiss(mut self, dismiss: Dismiss) -> Self { self.dismiss = Some(dismiss); self }
    /// Registers a modal close callback for outside presses and `Escape`.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self { self.dismiss = Some(Dismiss::modal(scrim_key(&self.key), f)); self }
    /// [`Self::on_close`] receiving [`Tx`].
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.dismiss = Some(Dismiss::modal_tx(scrim_key(&self.key), f)); self }
    /// Installs a pre-erased [`TxHandler`] for modal outside-press and `Escape` dismissal.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self { self.dismiss = Some(Dismiss::modal_handler(scrim_key(&self.key), handler)); self }

    /// Registers the selection callback invoked when an enabled option is chosen (via click,
    /// `Enter`/`Space` inside the open listbox, or closed arrow stepping when
    /// [`Self::step_closed`] is enabled).
    pub fn on_choose<S: 'static>(
        self,
        f: impl Fn(&mut S, &str, &mut Tx) + Clone + 'static,
    ) -> Self {
        self.on_choose_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)))
    }

    /// Installs a pre-erased [`StrHandler`] invoked on option selection and closed arrow stepping.
    pub fn on_choose_handler(mut self, handler: StrHandler) -> Self { self.choose = Some(handler); self }

    fn option_row_key(&self, index: usize, id: &str) -> String {
        if self.key_options_by_index { format!("option{index}") } else { select_option_key(&self.key, id) }
    }

    fn resolve_active_key(&self) -> Option<String> {
        let idx = self
            .highlighted
            .as_deref()
            .and_then(|id| self.options.iter().position(|o| !o.disabled && o.id == id))
            .or_else(|| {
                self.current
                    .as_deref()
                    .and_then(|id| self.options.iter().position(|o| !o.disabled && o.id == id))
            })
            .or_else(|| self.options.iter().position(|o| !o.disabled))?;
        Some(self.option_row_key(idx, &self.options[idx].id))
    }

    fn build_trigger_part(&mut self) -> El {
        let anchor_key = trigger_key(&self.key);
        let current_label = self.resolve_current_label();
        let name = self.accessible_name();
        let mut trigger = self
            .trigger
            .take()
            .unwrap_or_else(row)
            .key(anchor_key)
            .role("combobox")
            .label(name)
            .expanded(self.open)
            .disabled(self.disabled)
            .focusable(!self.disabled);
        if let Some(value) = current_label {
            trigger = trigger.a11y_value(value);
        }
        if self.has_popup {
            trigger = trigger.has_popup(HasPopup::Listbox).controls(content_key(&self.key));
        }
        if !self.disabled {
            if let Some(toggle) = self.toggle.take() {
                trigger = trigger.on_press_handler(toggle);
            }
            if self.step_closed
                && !self.open
                && let Some(step) = self.choose.clone()
            {
                let options: Vec<(String, bool)> =
                    self.options.iter().map(|opt| (opt.id.clone(), opt.disabled)).collect();
                let current = self.current.clone();
                trigger = trigger.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    if ev.mods != Mods::default() || !matches!(ev.key, Key::Up | Key::Down) {
                        return false;
                    }
                    let Some(next) =
                        step_select_option(&options, current.as_deref(), ev.key == Key::Down)
                    else {
                        return true;
                    };
                    if current.as_deref() != Some(next) {
                        step(s, next, tx);
                    }
                    true
                }));
            }
        }
        trigger
    }

    /// Builds only the keyed trigger element (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key`.
    pub fn build_trigger(mut self) -> El {
        self.build_trigger_part()
    }

    /// Pushes only the open listbox's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        self.build_overlay_with(layer, std::convert::identity);
    }

    /// Like [`Self::build_overlay`], passing the built rows container through a borrowed
    /// `wrap_rows` closure (for wrapping in a scroll viewport using a borrowed theme handle).
    pub fn build_overlay_with(mut self, layer: &mut Vec<El>, wrap_rows: impl FnOnce(El) -> El) {
        if self.disabled || !self.open {
            return;
        }
        let active_key = if self.emit_active_descendant { self.resolve_active_key() } else { None };
        let name = self.accessible_name();
        let count = self.options.len();
        let mut rows = self.rows_container.take().unwrap_or_else(|| col().key("rows"));
        let mut group: Option<&str> = None;
        for (i, opt) in self.options.iter().enumerate() {
            let mut after_group_header = false;
            if opt.group.as_deref() != group {
                group = opt.group.as_deref();
                if let Some(g) = group {
                    let header = match &self.render_group {
                        Some(render) => render(i, g),
                        None => row().key(format!("group{i}")).child(text(g)),
                    };
                    rows = rows.child(header);
                    after_group_header = true;
                }
            }
            let selected = self.current.as_deref() == Some(opt.id.as_str());
            let highlighted = !opt.disabled && self.highlighted.as_deref() == Some(opt.id.as_str());
            let detail = self.details.get(i).and_then(|d| d.as_deref()).or(opt.detail.as_deref());
            let row_key = self.option_row_key(i, &opt.id);
            let visual = match &self.render_option {
                Some(render) => render(SelectOptionState {
                    index: i,
                    id: &opt.id,
                    label: &opt.label,
                    group: opt.group.as_deref(),
                    detail,
                    selected,
                    highlighted,
                    disabled: opt.disabled,
                    after_group_header,
                }),
                None => row().child(text(opt.label.clone()).a11y_hidden()),
            };
            let mut h_item = ListboxItem::new(&opt.id, &opt.label).disabled(opt.disabled).visual(visual);
            if let Some(d) = detail {
                h_item = h_item.description(d);
            }
            let mut item = h_item
                .build_virtual_option(i, count, selected)
                .key(row_key)
                .focusable(!opt.disabled);
            if !opt.disabled
                && let Some(choose) = &self.choose
            {
                let (cb, id) = (Rc::clone(choose), opt.id.clone());
                item = item.chain_on_press_handler(TxHandler::from_erased(move |s, tx| {
                    cb(s, &id, tx);
                }));
            }
            rows = rows.child(item);
        }

        let rows = match self.wrap_rows {
            Some(wrap) => wrap_rows(wrap(rows)),
            None => wrap_rows(rows),
        };
        let mut surface = self.surface.unwrap_or_else(col).label(name).focus_group();
        if let Some(active) = active_key {
            surface = surface.active_descendant(active);
        }
        surface = surface.child(rows);

        let mut pop = Popover::new(&self.key)
            .open(true)
            .floating(self.floating)
            .role("listbox")
            .focus_return(true)
            .modal(true)
            .modal_wheel_outside(self.modal_wheel_outside)
            .content(surface);
        if let Some(dismiss) = self.dismiss {
            pop = pop.dismiss(dismiss);
        }
        let _anchor = pop.build(layer);
        if let Some(wrap) = self.wrap_anchored
            && let Some(anchored) = layer.pop()
        {
            layer.push(wrap(anchored));
        }
    }

    /// Builds the keyed trigger in place and, while open and enabled, pushes the anchored modal
    /// listbox overlay (and any dismiss scrim) into `layer`.
    pub fn build(mut self, layer: &mut Vec<El>) -> El {
        let trigger = self.build_trigger_part();
        self.build_overlay(layer);
        trigger
    }

    /// Like [`Self::build`], wrapping the open listbox's rows container with a borrowed closure.
    pub fn build_with(mut self, layer: &mut Vec<El>, wrap_rows: impl FnOnce(El) -> El) -> El {
        let trigger = self.build_trigger_part();
        self.build_overlay_with(layer, wrap_rows);
        trigger
    }
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
