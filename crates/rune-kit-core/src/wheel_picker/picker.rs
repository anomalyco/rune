//! Styled snapping vertical scroll wheel builder ([`WheelPicker`]).

use std::rc::Rc;

use rune::{Cursor, El, Haptic, Orientation, StateAccess, TextStyle, Transition, Tx, TxHandler, el, text};

use super::handlers::{
    HandlerSpec, HorizontalKeyFn, IndexCallback, OptionSlice, SharedItems, StateLens, ValueCallback, attach_handlers,
};
use super::math::{compute_row_look, edge_enabled_index, snap_nearest_index, wrap_offset};
use super::{
    RowLook, WheelChrome, WheelOption, WheelPhase, WheelPickerState, WheelRole, tabular, wheel_callback_setters,
    wheel_chrome_setters,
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
/// # use rune_kit_core::{Kit, WheelOption, WheelPicker, WheelPickerState};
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
enum WheelItems<'a, T> {
    Borrowed(&'a [WheelOption<T>]),
    Shared(Rc<[WheelOption<T>]>),
}

impl<T: Clone> WheelItems<'_, T> {
    #[inline]
    fn as_slice(&self) -> &[WheelOption<T>] {
        match self {
            Self::Borrowed(s) => s,
            Self::Shared(rc) => rc,
        }
    }

    #[inline]
    fn to_rc(&self) -> Rc<[WheelOption<T>]> {
        match self {
            Self::Borrowed(s) => Rc::from(*s),
            Self::Shared(rc) => Rc::clone(rc),
        }
    }
}

pub struct WheelPicker<'a, T: Clone + PartialEq + 'static> {
    state: &'a WheelPickerState,
    items: WheelItems<'a, T>,
    key: Option<String>,
    value: Option<T>,
    lens: Option<StateLens>,
    on_change: Option<ValueCallback<T>>,
    on_live_change: Option<ValueCallback<T>>,
    on_horizontal_key: Option<HorizontalKeyFn>,
    pub(super) chrome: WheelChrome,
    width: Option<f32>,
    looping: bool,
    min_opacity: f32,
    min_scale: f32,
    text_style: Option<TextStyle>,
    tabular_nums: bool,
    label: Option<String>,
    description: Option<String>,
    render_item: Option<RowRenderer<'a, T>>,
}

impl<'a, T: Clone + PartialEq + 'static> WheelPicker<'a, T> {
    /// Creates a wheel picker backed by `state` showing `items`.
    pub fn new(state: &'a WheelPickerState, items: &'a [WheelOption<T>]) -> Self {
        Self::from_items(state, WheelItems::Borrowed(items))
    }

    /// Creates a wheel picker backed by `state` and a reference-counted option slice, avoiding
    /// per-frame cloning of option values and labels into interaction handlers.
    pub fn shared(state: &'a WheelPickerState, items: Rc<[WheelOption<T>]>) -> Self {
        Self::from_items(state, WheelItems::Shared(items))
    }

    fn from_items(state: &'a WheelPickerState, items: WheelItems<'a, T>) -> Self {
        Self {
            state,
            items,
            key: None,
            value: None,
            lens: None,
            on_change: None,
            on_live_change: None,
            on_horizontal_key: None,
            chrome: WheelChrome::default(),
            width: None,
            looping: false,
            min_opacity: DEFAULT_MIN_OPACITY,
            min_scale: DEFAULT_MIN_SCALE,
            text_style: None,
            tabular_nums: false,
            label: None,
            description: None,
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

    wheel_callback_setters!(
        state: WheelPickerState,
        value: T;
        edit_doc:
            /// Binds this wheel to its app-owned [`WheelPickerState`].
        ;
        change_doc:
            /// Called when a row is committed (on settle/release, tap, keyboard step, typeahead, or
            /// mouse wheel notch).
        ;
    );

    pub(crate) fn on_edit_erased(mut self, lens: StateLens) -> Self {
        self.lens = Some(lens);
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

    wheel_chrome_setters!(
        chrome;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the wheel, dimming it and removing interaction handlers.
    );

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

    /// Supplies a custom row builder receiving the option and its [`RowLook`].
    pub fn render_item(mut self, f: impl Fn(&WheelOption<T>, RowLook) -> El + 'a) -> Self {
        self.render_item = Some(Box::new(f));
        self
    }

    #[cfg(test)]
    pub(super) fn resolve_selection_and_offset(&self) -> (Option<usize>, f64) {
        let items = self.items.as_slice();
        let value_idx = self.value.as_ref().and_then(|v| items.iter().position(|o| o.value == *v));
        resolve_selection_and_offset_inner(
            self.state,
            self.looping,
            self.chrome.visible_count,
            items.len(),
            value_idx,
            &|i| items[i].disabled,
        )
    }

    /// Builds the styled wheel element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let items = self.items.as_slice();
        let disabled = self.chrome.visual_state == State::Disabled;
        let interactive = !disabled && !items.is_empty();
        let value_idx = self.value.as_ref().and_then(|v| items.iter().position(|o| o.value == *v));
        let shared_rc = interactive.then(|| self.items.to_rc());
        let on_change = bind_index_callback(shared_rc.as_ref(), self.on_change);
        let on_live_change = bind_index_callback(shared_rc.as_ref(), self.on_live_change);
        let shared = shared_rc.map(SharedItems::from_rc);
        let renderer = self.render_item.as_deref();
        let has_render_item = renderer.is_some();
        let render_fn = |idx: usize, look: RowLook| renderer.map(|r| r(&items[idx], look));
        let spec = PickerBuildSpec {
            state: self.state,
            shared,
            value_idx,
            key: self.key,
            lens: self.lens,
            on_change,
            on_live_change,
            on_horizontal_key: self.on_horizontal_key,
            chrome: self.chrome,
            width: self.width,
            looping: self.looping,
            min_opacity: self.min_opacity,
            min_scale: self.min_scale,
            text_style: self.text_style,
            tabular_nums: self.tabular_nums,
            label: self.label,
            description: self.description,
            has_render_item,
        };
        build_wheel_inner(&items, spec, &render_fn, k)
    }
}

struct PickerBuildSpec<'a> {
    state: &'a WheelPickerState,
    shared: Option<SharedItems>,
    value_idx: Option<usize>,
    key: Option<String>,
    lens: Option<StateLens>,
    on_change: Option<IndexCallback>,
    on_live_change: Option<IndexCallback>,
    on_horizontal_key: Option<HorizontalKeyFn>,
    chrome: WheelChrome,
    width: Option<f32>,
    looping: bool,
    min_opacity: f32,
    min_scale: f32,
    text_style: Option<TextStyle>,
    tabular_nums: bool,
    label: Option<String>,
    description: Option<String>,
    has_render_item: bool,
}

fn bind_index_callback<T: Clone + 'static>(
    items: Option<&Rc<[WheelOption<T>]>>,
    cb: Option<ValueCallback<T>>,
) -> Option<IndexCallback> {
    let (items, cb) = (Rc::clone(items?), cb?);
    Some(Rc::new(move |s: StateAccess<'_>, idx: usize, tx: &mut Tx| {
        cb(s, items[idx].value.clone(), tx);
    }))
}

#[inline(never)]
fn resolve_selection_and_offset_inner(
    state: &WheelPickerState,
    looping: bool,
    visible_count: usize,
    len: usize,
    value_idx: Option<usize>,
    is_disabled: &dyn Fn(usize) -> bool,
) -> (Option<usize>, f64) {
    if len == 0 {
        return (None, 0.0);
    }
    let normalize = |raw: f64| {
        if !raw.is_finite() {
            0.0
        } else if looping {
            wrap_offset(raw, len)
        } else {
            let pad = (visible_count / 2).saturating_add(3) as f64;
            raw.clamp(-pad, (len - 1) as f64 + pad)
        }
    };

    if state.phase() != WheelPhase::Idle {
        let offset = normalize(state.offset());
        let nearest = snap_nearest_index(offset, len, looping, is_disabled);
        return (nearest, offset);
    }

    if state.is_initialized() {
        let raw_offset = normalize(state.offset());
        let is_mid_scroll = (raw_offset - raw_offset.round()).abs() > 1e-4;
        if is_mid_scroll {
            let nearest = snap_nearest_index(raw_offset, len, looping, is_disabled);
            return (nearest, raw_offset);
        }
        if let Some(v_idx) = value_idx
            && state.selected_index() != Some(v_idx)
        {
            return (Some(v_idx), v_idx as f64);
        }
        let norm = if looping { wrap_offset(raw_offset, len) } else { raw_offset.clamp(0.0, (len - 1) as f64) };
        let idx = state
            .selected_index()
            .filter(|&i| i < len && !is_disabled(i))
            .or_else(|| snap_nearest_index(norm, len, looping, is_disabled));
        return (idx, norm);
    }

    if let Some(v_idx) = value_idx {
        return (Some(v_idx), v_idx as f64);
    }
    let first = edge_enabled_index(false, len, is_disabled);
    (first, first.unwrap_or(0) as f64)
}

#[inline(never)]
fn build_wheel_inner(
    items: &dyn OptionSlice,
    spec: PickerBuildSpec<'_>,
    render_item: &dyn Fn(usize, RowLook) -> Option<El>,
    k: &Kit,
) -> El {
    let item_h = spec.chrome.item_height;
    let visible = spec.chrome.visible_count;
    let half = visible / 2;
    let viewport_h = item_h * visible as f32;
    let center_top = item_h * half as f32;
    let disabled = spec.chrome.visual_state == State::Disabled;
    let forced_focus = spec.chrome.visual_state == State::Focus;
    let high_contrast = k.is_increased_contrast();
    let forced_colors = k.forced.is_some();
    let animate_poll = spec.chrome.momentum_poll && !spec.chrome.reduced_motion;
    let len = items.len();
    let is_empty = len == 0;
    let (active_idx, offset) = resolve_selection_and_offset_inner(
        spec.state,
        spec.looping,
        visible,
        len,
        spec.value_idx,
        &|i| items.disabled(i),
    );
    let looping = spec.looping && len > 1;
    let haptics = spec.chrome.haptics;
    let key_prefix = spec.key;
    let controlled_idx = spec.value_idx;

    // Center selection indicator band (behind rows so labels remain sharp).
    let band_fill = if forced_colors { k.c.bg_base } else { spec.chrome.indicator.fill.unwrap_or(k.c.layer_02) };
    let band_border = if let Some(hi) = k.forced {
        hi
    } else if let Some(custom) = spec.chrome.indicator.border {
        custom
    } else if high_contrast {
        k.c.border_strong
    } else {
        k.c.border_muted
    };
    let band_border_w = if forced_colors {
        2.0
    } else if high_contrast {
        spec.chrome.indicator.border_width.max(1.5)
    } else {
        spec.chrome.indicator.border_width
    };
    let band_radius = spec.chrome.indicator.radius.unwrap_or(k.radius.md);
    let inset_x = spec.chrome.indicator.inset_x;

    let mut indicator_el = el()
        .pin(Some(inset_x), Some(center_top), Some(inset_x), None)
        .h(item_h)
        .radius(band_radius)
        .fill(band_fill)
        .a11y_hidden();
    if band_border_w > 0.0 {
        indicator_el = indicator_el.border(band_border_w, band_border);
    }
    if spec.chrome.indicator.backdrop_blur > 0.0 && !forced_colors {
        indicator_el = indicator_el.backdrop_blur(spec.chrome.indicator.backdrop_blur);
    }

    // Resolve text tokens with contrast guarantees on the indicator band surface.
    let band_surface = over(band_fill, k.c.bg_base);
    let contrast_floor = if high_contrast { 7.0 } else { 4.5 };
    let selected_ink =
        if forced_colors { k.c.text_base } else { legible(k.c.text_accent, band_surface, contrast_floor) };
    let unselected_ink = k.c.text_muted;
    let disabled_ink = k.c.text_faint;

    let base_font = spec.text_style.unwrap_or(k.ty.body);
    let selected_font = spec.text_style.unwrap_or(k.ty.body_medium);
    let base_font = if spec.tabular_nums { tabular(base_font) } else { base_font };
    let selected_font = if spec.tabular_nums { tabular(selected_font) } else { selected_font };

    let key_prefix_rc: Option<Rc<str>> = key_prefix.as_deref().map(Rc::from);
    let interactive = !disabled && !is_empty;

    // Build visible rows + 1-row overscan on each edge for smooth mid-scroll clipping.
    let mut rows: Vec<El> = Vec::with_capacity(visible + 2);
    let mut active_row_key: Option<String> = None;
    if !is_empty {
        let len_i = len as i128;
        let overscan = (half as i128) + 1;
        let render_offset = if looping {
            wrap_offset(offset, len)
        } else {
            let pad = (overscan + 2) as f64;
            if offset.is_finite() { offset.clamp(-pad, (len_i - 1) as f64 + pad) } else { 0.0 }
        };
        let base = render_offset.floor() as i128;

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
            let item_disabled = items.disabled(item_idx);
            let item_label = items.label(item_idx);
            let dist = (v_idx as f64 - render_offset) as f32;
            let is_center = active_idx == Some(item_idx) && dist.abs() < 0.5;
            let (look, y_factor) = compute_row_look(
                dist,
                half,
                is_center,
                item_disabled,
                spec.min_opacity,
                spec.min_scale,
                spec.chrome.tilt,
                high_contrast,
                forced_colors,
            );

            let row_h = (item_h * look.vertical_scale).max(1.0);
            let top = viewport_h * 0.5 + y_factor * item_h - row_h * 0.5;

            let content = if let Some(custom) = render_item(item_idx, look) {
                custom
            } else {
                let fg = if item_disabled {
                    disabled_ink
                } else if look.selected {
                    selected_ink
                } else {
                    unselected_ink
                };
                let font = if look.selected { selected_font } else { base_font };
                let t = text(item_label).font(font).color(fg).single_line().truncate().unselectable();
                // In ListBox mode, `role="option"` is a content-named leaf, so keeping this
                // text visible to a11y names the option without cloning `item.label` per frame.
                if spec.chrome.role == WheelRole::ListBox { t } else { t.a11y_hidden() }
            };

            let mut row_el = el()
                .pin(Some(0.0), Some(top), Some(0.0), None)
                .h(row_h)
                .px(8.0)
                .center()
                .scale(look.scale)
                .layer_opacity(look.opacity)
                .transition(Transition::none())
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

            match spec.chrome.role {
                WheelRole::SpinButton => {
                    row_el = row_el.a11y_hidden();
                }
                WheelRole::ListBox => {
                    row_el = row_el.role("option").checked(is_center).aria_disabled(item_disabled);
                    if spec.has_render_item {
                        row_el = row_el.label(item_label);
                    }
                }
            }

            if interactive && !item_disabled {
                row_el = row_el.cursor(Cursor::Pointer);
                let lens = spec.lens.clone();
                let on_change = spec.on_change.clone();
                let focus_key = key_prefix_rc.clone();
                row_el = row_el.on_press(TxHandler::from_erased(move |mut s: StateAccess<'_>, tx: &mut Tx| {
                    if let Some(fk) = &focus_key {
                        tx.focus(&**fk, false);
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
                    if changed && let Some(cb) = &on_change {
                        cb(s, item_idx, tx);
                    }
                }));
            }

            rows.push(row_el);
        }
    }

    // Viewport wraps indicator + rows and clips cleanly so scaled rows never spill over siblings.
    let fade_h = if spec.chrome.fade && visible >= 3 && !forced_colors {
        let factor = if high_contrast { 0.45 } else { 0.9 };
        (item_h * half as f32 * factor).min(viewport_h * 0.45)
    } else {
        0.0
    };

    let mut viewport = el().w_full().h(viewport_h).instant_changes().child(indicator_el).children(rows);

    if let Some(surface) = spec.chrome.fade_surface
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
    if let Some(w) = spec.width {
        root = root.w(w);
    } else {
        root = root.min_w(k.text_size(64.0)).grow(1.0);
    }
    if let Some(k_str) = &key_prefix {
        root = root.key(k_str.clone());
    }

    let a11y_label = spec.label.as_deref().unwrap_or(DEFAULT_WHEEL_LABEL);
    let active_label = active_idx.filter(|&i| i < len).map_or("", |i| items.label(i));
    root = root.label(a11y_label).orientation(Orientation::Vertical).a11y_value(active_label);
    if let Some(desc) = spec.description {
        root = root.description(desc);
    }

    match spec.chrome.role {
        WheelRole::SpinButton => {
            root = root.role("spinbutton");
            if !is_empty {
                let cur = active_idx.unwrap_or(0) as f64;
                let max = (len - 1) as f64;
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

    let fr = k.focus_ring_metrics();
    if let Some(hi) = k.forced {
        root = root.focus_ring(fr.width, fr.offset, hi);
        if forced_focus {
            root = root.outline(fr.width, fr.offset, hi);
        }
    } else {
        root = k.focus_ring_state(root, fr.width, fr.offset, forced_focus);
    }

    if disabled {
        return k.disabled_dim(root.disabled(true), true);
    }

    if let Some(shared) = spec.shared {
        root = root
            .focusable(true)
            .cursor(if spec.state.is_dragging() { Cursor::Grabbing } else { Cursor::Grab })
            .claims_drag_axis(false);

        root = attach_handlers(
            root,
            HandlerSpec {
                shared,
                lens: spec.lens,
                on_change: spec.on_change,
                on_live_change: spec.on_live_change,
                on_horizontal_key: spec.on_horizontal_key,
                focus_key: key_prefix,
                item_h,
                page_step: visible as i32,
                looping,
                haptics,
                animate_poll,
                initial_offset: offset,
                initial_idx: active_idx,
                controlled_idx,
                role: spec.chrome.role,
            },
        );
    }

    root
}
