//! Styled snapping vertical scroll wheel builder ([`WheelPicker`]).

use std::rc::Rc;

use rune::{Color, Cursor, El, Haptic, Orientation, StateAccess, TextStyle, Tx, TxHandler, el, text};

use super::handlers::{
    HandlerSpec, HorizontalKeyFn, SharedItems, StateLens, ValueCallback, attach_handlers,
};
use super::math::{compute_row_look, edge_enabled_index, snap_nearest_index, wrap_offset};
use super::{
    DEFAULT_ITEM_HEIGHT, DEFAULT_VISIBLE_COUNT, RowLook, WheelIndicatorStyle, WheelOption,
    WheelPhase, WheelPickerState, WheelRole, sanitize_item_height, sanitize_visible_count, tabular,
};
use crate::{Kit, State, legible, nonblank, over};

const DEFAULT_MIN_OPACITY: f32 = 0.5;
const DEFAULT_MIN_SCALE: f32 = 0.85;
const DEFAULT_WHEEL_LABEL: &str = "Picker";

type RowRenderer<'a, T> = Box<dyn Fn(&WheelOption<T>, RowLook) -> El + 'a>;

/// Touch-friendly snapping vertical scroll wheel.
///
/// Supports drag-and-fling with momentum snapping, click/tap-to-select, mouse wheel notches and
/// precise trackpad gestures, vertical drag claiming over enclosing scroll views
/// (`El::claims_drag_axis(false)`), keyboard navigation (`Up`/`Down`/`PageUp`/`PageDown`/
/// `Home`/`End` + prefix typeahead), optional circular looping, `Haptic::Selection` ticks,
/// Increase Contrast safe styling, and AccessKit `spinbutton` or `listbox` semantics.
///
/// ```
/// # use rune_kit::{Kit, WheelOption, WheelPicker, WheelPickerState};
/// struct App { wheel: WheelPickerState, year: i32 }
/// let items: Vec<_> = (2020..=2030).map(|y| WheelOption::new(y, y.to_string())).collect();
/// let s = App { wheel: WheelPickerState::at(6), year: 2026 };
/// let k = Kit::neutral(true);
/// let el = WheelPicker::new(&s.wheel, &items)
///     .value(Some(s.year))
///     .label("Year")
///     .on_edit(|s: &mut App| &mut s.wheel)
///     .on_change(|s: &mut App, v| s.year = v)
///     .build(&k);
/// # drop(el);
/// ```
pub struct WheelPicker<'a, T: Clone + PartialEq + 'static> {
    state: &'a WheelPickerState,
    items: &'a [WheelOption<T>],
    key: Option<String>,
    value: Option<T>,
    lens: Option<StateLens>,
    on_change: Option<ValueCallback<T>>,
    on_live_change: Option<ValueCallback<T>>,
    on_horizontal_key: Option<HorizontalKeyFn>,
    item_height: f32,
    visible_count: usize,
    width: Option<f32>,
    looping: bool,
    haptics: bool,
    tilt: bool,
    fade: bool,
    fade_surface: Option<Color>,
    min_opacity: f32,
    min_scale: f32,
    indicator: WheelIndicatorStyle,
    momentum_poll: bool,
    reduced_motion: bool,
    text_style: Option<TextStyle>,
    tabular_nums: bool,
    role: WheelRole,
    label: Option<String>,
    description: Option<String>,
    visual_state: State,
    render_item: Option<RowRenderer<'a, T>>,
}

impl<'a, T: Clone + PartialEq + 'static> WheelPicker<'a, T> {
    /// Creates a wheel picker backed by `state` showing `items`.
    pub fn new(state: &'a WheelPickerState, items: &'a [WheelOption<T>]) -> Self {
        Self {
            state,
            items,
            key: None,
            value: None,
            lens: None,
            on_change: None,
            on_live_change: None,
            on_horizontal_key: None,
            item_height: DEFAULT_ITEM_HEIGHT,
            visible_count: DEFAULT_VISIBLE_COUNT,
            width: None,
            looping: false,
            haptics: true,
            tilt: false,
            fade: true,
            fade_surface: None,
            min_opacity: DEFAULT_MIN_OPACITY,
            min_scale: DEFAULT_MIN_SCALE,
            indicator: WheelIndicatorStyle::default(),
            momentum_poll: false,
            reduced_motion: false,
            text_style: None,
            tabular_nums: false,
            role: WheelRole::SpinButton,
            label: None,
            description: None,
            visual_state: State::Rest,
            render_item: None,
        }
    }

    /// Sets an explicit element key for focus, accessibility, and row subkeys (`"{key}-row-{i}"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }

    /// Sets the controlled currently selected value.
    ///
    /// When `state` is idle and not pinned to a mid-scroll offset, the wheel centers the matching
    /// option automatically.
    pub fn value(mut self, value: Option<T>) -> Self {
        self.value = value;
        self
    }

    /// Binds this wheel to its app-owned [`WheelPickerState`].
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'s> Fn(&'s mut S) -> &'s mut WheelPickerState + 'static,
    ) -> Self {
        self.lens = Some(Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&f)));
        self
    }

    pub(crate) fn on_edit_erased(mut self, lens: StateLens) -> Self {
        self.lens = Some(lens);
        self
    }

    /// Called when a row is committed (on settle/release, tap, keyboard step, typeahead, or
    /// mouse wheel notch).
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, T) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, T, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |s: StateAccess<'_>, v: T, tx: &mut Tx| {
            if let Some(app) = s.cast::<S>() {
                f(app, v, tx);
            }
        }));
        self
    }

    pub(crate) fn on_change_erased(mut self, cb: ValueCallback<T>) -> Self {
        self.on_change = Some(cb);
        self
    }

    /// Optional callback invoked whenever a different enabled row crosses the center band during a
    /// drag or precise trackpad scroll.
    pub fn on_live_change<S: 'static>(mut self, f: impl Fn(&mut S, T) + 'static) -> Self {
        self.on_live_change = Some(Rc::new(move |s: StateAccess<'_>, v: T, _| {
            if let Some(app) = s.cast::<S>() {
                f(app, v);
            }
        }));
        self
    }

    pub(crate) fn on_horizontal_key(mut self, cb: HorizontalKeyFn) -> Self {
        self.on_horizontal_key = Some(cb);
        self
    }

    /// Height of each row in logical points (default `44.0`, clamped to `16.0..=200.0`).
    pub fn item_height(mut self, height: f32) -> Self {
        self.item_height = sanitize_item_height(height);
        self
    }

    /// Number of visible rows (default `5`; even values are rounded up to the next odd count in
    /// `1..=15` so one row sits cleanly centered in the band).
    pub fn visible_count(mut self, count: usize) -> Self {
        self.visible_count = sanitize_visible_count(count);
        self
    }

    /// Explicit column width in logical points. When unset, the wheel fills available row width
    /// with a `64.0` pt floor.
    pub fn width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.width = Some(width);
        }
        self
    }

    /// Enables circular wrap-around scrolling (useful for months, days, hours, and minutes).
    /// Default `false`.
    pub fn looping(mut self, looping: bool) -> Self {
        self.looping = looping;
        self
    }

    /// Enables `Haptic::Selection` ticks when crossing rows (default `true`).
    pub fn haptics(mut self, enabled: bool) -> Self {
        self.haptics = enabled;
        self
    }

    /// Enables a 2D cylinder tilt approximation (cosine vertical foreshortening and curved spacing)
    /// for an iOS drum feel without requiring 3D shaders. Default `false`.
    pub fn tilt(mut self, enabled: bool) -> Self {
        self.tilt = enabled;
        self
    }

    /// Enables top and bottom edge fade masks (default `true`, alpha `clip_fade_linear` unless
    /// [`Self::fade_surface`] is set).
    pub fn fade(mut self, enabled: bool) -> Self {
        self.fade = enabled;
        self
    }

    /// Draws top and bottom opaque-to-transparent fade gradients in `surface` colour instead of
    /// the default alpha `clip_fade_linear` mask.
    pub fn fade_surface(mut self, surface: Color) -> Self {
        self.fade_surface = Some(surface);
        self.fade = true;
        self
    }

    /// Minimum opacity for outer visible rows (default `0.5`). Automatically lifted under Increase
    /// Contrast (`0.85+`) and forced-colors (`1.0`).
    pub fn min_opacity(mut self, opacity: f32) -> Self {
        if opacity.is_finite() {
            self.min_opacity = opacity.clamp(0.0, 1.0);
        }
        self
    }

    /// Minimum uniform scale factor for outer visible rows (default `0.85`).
    pub fn min_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() {
            self.min_scale = scale.clamp(0.5, 1.0);
        }
        self
    }

    /// Customizes the center selection indicator band (radius, fill, border, optional glass blur).
    pub fn indicator(mut self, style: WheelIndicatorStyle) -> Self {
        self.indicator = style;
        self
    }

    /// When `true`, drag releases and trackpad ends leave `state` in [`WheelPhase::Settling`] and
    /// schedule [`Tx::wake_at`] for the app to step via [`WheelPickerState::poll`]. When `false`
    /// (default), releases snap directly to the projected fling row and fire `on_change` at once.
    pub fn momentum_poll(mut self, enabled: bool) -> Self {
        self.momentum_poll = enabled;
        self
    }

    /// Disables settling animations (snapping directly even when `momentum_poll` is `true`).
    pub fn reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced_motion = reduced;
        self
    }

    /// Overrides the text style used by default row labels.
    pub fn text_style(mut self, style: TextStyle) -> Self {
        self.text_style = Some(style);
        self
    }

    /// Turns on OpenType tabular figures (`'tnum' 1`) for default row labels so numeric columns do
    /// not jitter horizontally while spinning.
    pub fn tabular_nums(mut self, enabled: bool) -> Self {
        self.tabular_nums = enabled;
        self
    }

    /// Sets the AccessKit role (`SpinButton` by default, or `ListBox`).
    pub fn role(mut self, role: WheelRole) -> Self {
        self.role = role;
        self
    }

    /// Accessible name announced by screen readers (defaults to `"Picker"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description for this wheel.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = nonblank(desc);
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the wheel, dimming it and removing interaction handlers.
    );

    /// Supplies a custom row builder receiving the option and its [`RowLook`].
    pub fn render_item(mut self, f: impl Fn(&WheelOption<T>, RowLook) -> El + 'a) -> Self {
        self.render_item = Some(Box::new(f));
        self
    }

    fn resolve_selection_and_offset(&self) -> (Option<usize>, f64) {
        let len = self.items.len();
        if len == 0 {
            return (None, 0.0);
        }
        let value_idx = self
            .value
            .as_ref()
            .and_then(|v| self.items.iter().position(|o| o.value == *v));

        if self.state.phase() != WheelPhase::Idle {
            let offset = self.state.offset();
            let nearest = snap_nearest_index(offset, len, self.looping, |i| self.items[i].disabled);
            return (nearest, offset);
        }

        if self.state.is_initialized() {
            let raw_offset = self.state.offset();
            let is_mid_scroll = (raw_offset - raw_offset.round()).abs() > 1e-4;
            if is_mid_scroll {
                let nearest =
                    snap_nearest_index(raw_offset, len, self.looping, |i| self.items[i].disabled);
                return (nearest, raw_offset);
            }
            if let Some(v_idx) = value_idx
                && self.state.selected_index() != Some(v_idx)
            {
                return (Some(v_idx), v_idx as f64);
            }
            let norm = if self.looping {
                wrap_offset(raw_offset, len)
            } else {
                raw_offset.clamp(0.0, (len - 1) as f64)
            };
            let idx = self
                .state
                .selected_index()
                .filter(|&i| i < len && !self.items[i].disabled)
                .or_else(|| snap_nearest_index(norm, len, self.looping, |i| self.items[i].disabled));
            return (idx, norm);
        }

        if let Some(v_idx) = value_idx {
            return (Some(v_idx), v_idx as f64);
        }
        let first = edge_enabled_index(false, len, |i| self.items[i].disabled);
        (first, first.unwrap_or(0) as f64)
    }

    /// Builds the styled wheel element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let item_h = self.item_height;
        let visible = self.visible_count;
        let half = visible / 2;
        let viewport_h = item_h * visible as f32;
        let center_top = item_h * half as f32;
        let disabled = self.visual_state == State::Disabled;
        let forced_focus = self.visual_state == State::Focus;
        let high_contrast = k.is_increased_contrast();
        let forced_colors = k.forced.is_some();
        let animate_poll = self.momentum_poll && !self.reduced_motion;
        let looping = self.looping && self.items.len() > 1;
        let haptics = self.haptics;
        let key_prefix = self.key.clone();

        let controlled_idx = self
            .value
            .as_ref()
            .and_then(|v| self.items.iter().position(|o| o.value == *v));
        let (active_idx, offset) = self.resolve_selection_and_offset();
        let active_label = active_idx
            .and_then(|i| self.items.get(i))
            .map(|o| o.label.clone())
            .unwrap_or_default();

        // Center selection indicator band (behind rows so labels remain sharp).
        let band_fill = if forced_colors {
            k.c.bg_base
        } else {
            self.indicator.fill.unwrap_or(k.c.layer_02)
        };
        let band_border = if let Some(hi) = k.forced {
            hi
        } else if let Some(custom) = self.indicator.border {
            custom
        } else if high_contrast {
            k.c.border_strong
        } else {
            k.c.border_muted
        };
        let band_border_w = if forced_colors {
            2.0
        } else if high_contrast {
            self.indicator.border_width.max(1.5)
        } else {
            self.indicator.border_width
        };
        let band_radius = self.indicator.radius.unwrap_or(k.radius.md);
        let inset_x = self.indicator.inset_x;

        let mut indicator_el = el()
            .pin(Some(inset_x), Some(center_top), Some(inset_x), None)
            .h(item_h)
            .radius(band_radius)
            .fill(band_fill)
            .a11y_hidden();
        if band_border_w > 0.0 {
            indicator_el = indicator_el.border(band_border_w, band_border);
        }
        if self.indicator.backdrop_blur > 0.0 && !forced_colors {
            indicator_el = indicator_el.backdrop_blur(self.indicator.backdrop_blur);
        }

        // Resolve text tokens with contrast guarantees on the indicator band surface.
        let band_surface = over(band_fill, k.c.bg_base);
        let contrast_floor = if high_contrast { 7.0 } else { 4.5 };
        let selected_ink = if forced_colors {
            k.c.text_base
        } else {
            legible(k.c.text_accent, band_surface, contrast_floor)
        };
        let unselected_ink = k.c.text_muted;
        let disabled_ink = k.c.text_faint;

        let base_font = self.text_style.unwrap_or(k.ty.body);
        let selected_font = self.text_style.unwrap_or(k.ty.body_medium);
        let base_font = if self.tabular_nums { tabular(base_font) } else { base_font };
        let selected_font = if self.tabular_nums { tabular(selected_font) } else { selected_font };

        let shared = Rc::new(SharedItems::from_slice(self.items));
        let interactive = !disabled && !self.items.is_empty();

        // Build visible rows + 1-row overscan on each edge for smooth mid-scroll clipping.
        let mut rows: Vec<El> = Vec::with_capacity(visible + 2);
        let mut active_row_key: Option<String> = None;
        if !self.items.is_empty() {
            let len_i = self.items.len() as isize;
            let base = offset.floor() as isize;
            let overscan = (half as isize) + 1;

            for slot in -overscan..=overscan {
                let v_idx = base + slot;
                let item_idx = if looping {
                    v_idx.rem_euclid(len_i) as usize
                } else {
                    if v_idx < 0 || v_idx >= len_i {
                        continue;
                    }
                    v_idx as usize
                };
                let item = &self.items[item_idx];
                let dist = (v_idx as f64 - offset) as f32;
                let is_center = active_idx == Some(item_idx) && dist.abs() < 0.5;
                let (look, y_factor) = compute_row_look(
                    dist,
                    half,
                    is_center,
                    item.disabled,
                    self.min_opacity,
                    self.min_scale,
                    self.tilt,
                    high_contrast,
                    forced_colors,
                );

                let row_h = (item_h * look.vertical_scale).max(1.0);
                let top = viewport_h * 0.5 + y_factor * item_h - row_h * 0.5;

                let content = if let Some(ref renderer) = self.render_item {
                    renderer(item, look)
                } else {
                    let fg = if item.disabled {
                        disabled_ink
                    } else if look.selected {
                        selected_ink
                    } else {
                        unselected_ink
                    };
                    let font = if look.selected { selected_font } else { base_font };
                    text(item.label.clone())
                        .font(font)
                        .color(fg)
                        .single_line()
                        .truncate()
                        .unselectable()
                        .a11y_hidden()
                };

                let mut row_el = el()
                    .pin(Some(0.0), Some(top), Some(0.0), None)
                    .h(row_h)
                    .px(8.0)
                    .center()
                    .scale(look.scale)
                    .layer_opacity(look.opacity)
                    .child(content);

                let row_key = key_prefix.as_ref().map(|p| {
                    if looping {
                        format!("{p}-row-{item_idx}-s{}", slot + overscan)
                    } else {
                        format!("{p}-row-{item_idx}")
                    }
                });
                if let Some(rk) = row_key {
                    if is_center && active_row_key.is_none() {
                        active_row_key = Some(rk.clone());
                    }
                    row_el = row_el.key(rk);
                }

                match self.role {
                    WheelRole::SpinButton => {
                        row_el = row_el.a11y_hidden();
                    }
                    WheelRole::ListBox => {
                        row_el = row_el
                            .role("option")
                            .label(item.label.clone())
                            .checked(is_center)
                            .aria_disabled(item.disabled);
                    }
                }

                if interactive && !item.disabled {
                    row_el = row_el.cursor(Cursor::Pointer);
                    let lens = self.lens.clone();
                    let on_change = self.on_change.clone();
                    let val = item.value.clone();
                    let len = self.items.len();
                    let focus_key = key_prefix.clone();
                    row_el = row_el.on_press_handler(TxHandler::from_erased(
                        move |mut s: StateAccess<'_>, tx: &mut Tx| {
                            if let Some(fk) = &focus_key {
                                tx.focus(fk.clone(), false);
                            }
                            let changed = active_idx != Some(item_idx);
                            if let Some(l) = &lens
                                && let Some(st) = l(s.reborrow())
                            {
                                st.sync_context(len, looping, haptics);
                                if animate_poll && changed {
                                    st.start_glide(item_idx, len, looping, tx.clock());
                                    WheelPickerState::schedule_wake(tx.clock(), tx);
                                } else {
                                    st.snap_to_index(item_idx);
                                }
                            }
                            if changed && haptics {
                                tx.haptic(Haptic::Selection);
                            }
                            if changed
                                && let Some(cb) = &on_change
                            {
                                cb(s, val.clone(), tx);
                            }
                        },
                    ));
                }

                rows.push(row_el);
            }
        }

        // Viewport wraps indicator + rows and clips cleanly so scaled rows never spill over siblings.
        let fade_h = if self.fade && visible >= 3 && !forced_colors {
            let factor = if high_contrast { 0.45 } else { 0.9 };
            (item_h * half as f32 * factor).min(viewport_h * 0.45)
        } else {
            0.0
        };

        let mut viewport = el().w_full().h(viewport_h).child(indicator_el).children(rows);

        if let Some(surface) = self.fade_surface
            && fade_h > 0.0
        {
            let clear = surface.alpha(0.0);
            viewport = viewport
                .clip_soft(0.0)
                .child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), None)
                        .h(fade_h)
                        .linear_gradient(std::f32::consts::PI, [(0.0, surface), (1.0, clear)])
                        .a11y_hidden(),
                )
                .child(
                    el().pin(Some(0.0), None, Some(0.0), Some(0.0))
                        .h(fade_h)
                        .linear_gradient(0.0, [(0.0, surface), (1.0, clear)])
                        .a11y_hidden(),
                );
        } else if fade_h > 0.0 {
            viewport = viewport.clip_fade_linear(0.0, fade_h, 0.0, fade_h);
        } else {
            viewport = viewport.clip_soft(0.0);
        }

        let mut root = el().h(viewport_h).radius(band_radius).child(viewport);
        if let Some(w) = self.width {
            root = root.w(w);
        } else {
            root = root.min_w(k.text_size(64.0)).grow(1.0);
        }
        if let Some(k_str) = &key_prefix {
            root = root.key(k_str.clone());
        }

        let a11y_label = self.label.unwrap_or_else(|| DEFAULT_WHEEL_LABEL.to_owned());
        root = root
            .label(a11y_label)
            .orientation(Orientation::Vertical)
            .a11y_value(active_label);
        if let Some(desc) = self.description {
            root = root.description(desc);
        }

        match self.role {
            WheelRole::SpinButton => {
                root = root.role("spinbutton");
                if !self.items.is_empty() {
                    let cur = active_idx.unwrap_or(0) as f64;
                    let max = (self.items.len() - 1) as f64;
                    root = root.range_value(cur, 0.0, max).range_step(1.0);
                }
            }
            WheelRole::ListBox => {
                root = root.role("listbox");
                if let Some(ad) = active_row_key {
                    root = root.active_descendant(ad);
                }
            }
        }

        if let Some(hi) = k.forced {
            root = root.focus_ring(2.0, 2.0, hi);
            if forced_focus {
                root = root.outline(2.0, 2.0, hi);
            }
        } else {
            root = k.focus_ring_state(root, 2.0, 2.0, forced_focus);
        }

        if disabled {
            return k.disabled_dim(root.disabled(true), true);
        }

        if !self.items.is_empty() {
            root = root
                .focusable(true)
                .cursor(if self.state.is_dragging() { Cursor::Grabbing } else { Cursor::Grab })
                .claims_drag_axis(false);

            root = attach_handlers(
                root,
                HandlerSpec {
                    shared,
                    lens: self.lens,
                    on_change: self.on_change,
                    on_live_change: self.on_live_change,
                    on_horizontal_key: self.on_horizontal_key,
                    focus_key: key_prefix,
                    item_h,
                    page_step: visible as i32,
                    looping,
                    haptics,
                    animate_poll,
                    initial_offset: offset,
                    initial_idx: active_idx,
                    controlled_idx,
                    role: self.role,
                },
            );
        }

        root
    }
}

