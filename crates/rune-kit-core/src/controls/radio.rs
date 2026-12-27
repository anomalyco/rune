//! RadioGroup and RadioItem (`@opencode/ui` forms/radio).

use rune::{Color, El, Orientation, Shadow, TextStyle, Tx, col, el, row, text};

use super::{LabelSpec, label_block};
use crate::tokens::metrics::non_neg;
use crate::{Acts, Kit, State, headless, nonblank};

type LabelFn = Box<dyn FnOnce(TextStyle, Color) -> El>;

/// What a radio group's controls sit on (`@opencode/ui` radio `surface`): the fill of a control
/// that is neither selected nor invalid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadioSurface {
    /// `c.bg_base`, for a group on the window's or a dialog's own background.
    #[default]
    Base,
    /// `c.layer_01`, for a group on a raised layer (`surface="layer-1"`).
    Layer1,
}

pub struct RadioItem {
    key: Option<String>,
    label: String,
    description: Option<String>,
    hide_label: bool,
    hide_description: bool,
    checked: bool,
    state: State,
    aria_disabled: bool,
    invalid: bool,
    surface: RadioSurface,
    content: Option<El>,
    label_with: Option<LabelFn>,
    acts: Acts,
}

impl RadioItem {
    pub fn new(label: impl Into<String>, checked: bool) -> RadioItem {
        RadioItem {
            key: None,
            label: label.into(),
            description: None,
            hide_label: false,
            hide_description: false,
            checked,
            state: State::Rest,
            aria_disabled: false,
            invalid: false,
            surface: RadioSurface::Base,
            content: None,
            label_with: None,
            acts: Acts::default(),
        }
    }
    /// Explicit element key for this radio item (overrides the default `item{i}` key inside a
    /// [`RadioGroup`]).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }
    /// What the control sits on ([`RadioGroup::surface`] sets it for a group's items).
    pub fn surface(mut self, s: RadioSurface) -> Self {
        self.surface = s;
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    /// Keeps the label for accessibility (`aria-label`) while hiding it visually.
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }
    /// Keeps the description for accessibility (`aria-description`) while hiding it visually.
    pub fn hide_description(mut self) -> Self {
        self.hide_description = true;
        self
    }
    /// Marks the radio item `aria-disabled` while keeping it focusable and dropping activation
    /// handlers. Hard [`Self::disabled`] takes precedence.
    pub fn aria_disabled(mut self, d: bool) -> Self {
        self.aria_disabled = d;
        self
    }
    /// Replaces the text column beside the radio indicator with a custom element while keeping
    /// [`Self::label`] and [`Self::description`] for assistive technology.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }
    /// Replaces the visible label text element with a custom element built from the radio item's
    /// resolved typography and ink while keeping the accessible label intact.
    pub fn label_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.label_with = Some(Box::new(f));
        self
    }
    state_setters!();
    pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    fn into_headless(self, k: &Kit, id: String, fallback_key: Option<String>) -> headless::RadioItem {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let aria_disabled = !disabled && self.aria_disabled;
        let visual_disabled = disabled || aria_disabled;
        let hover = self.state == State::Hover && !aria_disabled;
        let look = k.radio_look();
        let checked_fill = look.checked_fill.unwrap_or(c.bg_accent);
        // radio.css: only a selected control has the top light; one that is not is flat, on its
        // surface (or the danger background when invalid, with a ring in the danger foreground).
        let (base, sheen) = if self.checked {
            (checked_fill, k.light_on(0.2, checked_fill))
        } else if self.invalid {
            (c.danger.bg, k.light(0.0))
        } else {
            let surface = look.unchecked_fill.unwrap_or(match self.surface {
                RadioSurface::Base => c.bg_base,
                RadioSurface::Layer1 => c.layer_01,
            });
            (surface, k.light(0.0))
        };
        let overlay = if self.checked { k.on(c.contrast_hover, checked_fill) } else { c.hover };
        let ring = if self.invalid && !self.checked {
            c.danger.fg
        } else if self.checked {
            look.checked_border.unwrap_or(c.border_strong)
        } else {
            look.unchecked_border.unwrap_or(c.border_strong)
        };
        let stack_h = k.text_size(20.0).max(look.size);
        let top_y = ((20.0 - look.size) * 0.5).max(0.0);
        let mut raw = el()
            .key("control")
            .size(look.size, look.size)
            .absolute(0.0, top_y)
            .radius(look.size * 0.5);
        if look.sheen {
            raw = raw.gradient(sheen, k.light(0.0));
        }
        if look.border_width > 0.0 {
            raw = raw.box_shadow(Shadow { spread: look.border_width, color: ring, inset: true, ..Shadow::default() });
        }
        let mut control = k.hover_surface(
            raw.token_motion(k.motion.control),
            base,
            overlay,
            hover,
            self.state == State::Rest && !self.checked && !aria_disabled,
        );
        let fr = k.focus_ring_metrics();
        control = k.focus_ring_state(control, fr.width, fr.offset, self.state == State::Focus);
        if self.checked {
            // The dot: the depth gradient over its grey, a ring in the contrast icon colour and
            // the small elements' drop (radio.css, `radio-v2-item-indicator`).
            let dot = look.dot_fill.unwrap_or(c.knob_on);
            let dot_inset = (look.size - look.dot_size) * 0.5;
            let mut indicator = el()
                .key("dot")
                .size(look.dot_size, look.dot_size)
                .absolute(dot_inset, dot_inset)
                .radius(look.dot_size * 0.5)
                .fill(dot);
            if look.dot_depth {
                indicator = k.elevate(
                    indicator
                        .gradient(k.on(c.depth_top, dot), k.on(c.depth_bottom, dot))
                        .box_shadow(Shadow { spread: 0.5, color: c.icon_contrast, inset: true, ..Shadow::default() }),
                    &k.elevation.elements,
                );
            }
            control = control.child(indicator);
        }
        control = k.disabled_dim(control, visual_disabled);
        let visible_desc = self.description.as_deref().filter(|d| !self.hide_description && !d.is_empty());
        let show_label_with = !self.hide_label && self.label_with.is_some();
        let has_side = self.content.is_some()
            || show_label_with
            || (!self.hide_label && !self.label.is_empty())
            || visible_desc.is_some();
        let mut root = if has_side { row().gap(8.0) } else { row() };
        if k.touch_controls() {
            root = root
                .min_w(crate::tokens::metrics::TOUCH_TARGET_MIN)
                .min_h(crate::tokens::metrics::TOUCH_TARGET_MIN);
            if visible_desc.is_some() && self.content.is_none() {
                let pad_y = ((crate::tokens::metrics::TOUCH_TARGET_MIN - (stack_h + 6.0 + k.text_size(11.0))) * 0.5).max(0.0);
                root = root.items_start().py(pad_y);
            } else if has_side {
                root = root.center_y();
            } else {
                root = root.center();
            }
        } else {
            let sx = if has_side { 0.0 } else { ((24.0 - look.size) * 0.5).max(0.0) };
            let sy = ((24.0 - stack_h) * 0.5).max(0.0);
            root = root.items_start().hit_slop_xy(sx, sy);
        }
        root = root.child(el().key("stack").size(look.size, stack_h).child(control).a11y_hidden());
        if let Some(key) = self.key.or(fallback_key) {
            root = root.key(key);
        }
        let label_style = TextStyle { line_height: k.text_size(20.0), ..k.ty.ui };
        let label_color = if visual_disabled { c.text_muted } else { c.text_base };
        let desc_style = k.ty.small.lh(k.text_size(11.0));
        let desc_color = if visual_disabled { c.text_faint } else { c.text_muted };
        let root = if let Some(custom) = self.content {
            root.child(col().key("text").shrink().a11y_hidden().child(custom))
        } else if let Some(build_label) = self.label_with {
            if has_side {
                let mut words = col().key("text").shrink().a11y_hidden().gap(6.0);
                if !self.hide_label {
                    words = words.child(build_label(label_style, label_color));
                }
                if let Some(d) = visible_desc {
                    words = words.child(text(d).key("description").font(desc_style).color(desc_color).wrap());
                }
                root.child(words)
            } else {
                root
            }
        } else if has_side {
            let (root, words) = label_block(
                root,
                "text",
                6.0,
                LabelSpec {
                    label: (!self.label.is_empty()).then_some((&self.label, label_style, label_color)),
                    hide_label: self.hide_label,
                    desc: visible_desc.map(|d| (d, desc_style, desc_color)),
                },
            );
            root.child(words)
        } else {
            root
        };
        let mut item = headless::RadioItem::new(id, self.label)
            .checked(self.checked)
            .disabled(disabled)
            .aria_disabled(aria_disabled)
            .visual(root)
            .with_acts(self.acts);
        if let Some(d) = self.description {
            item = item.description(d);
        }
        item
    }

    pub fn build(self, k: &Kit) -> El {
        self.into_headless(k, String::new(), None).build()
    }
}

pub struct RadioGroup {
    key: Option<String>,
    label: Option<String>,
    description: Option<String>,
    hide_label: bool,
    hide_description: bool,
    orientation: Option<Orientation>,
    gap: Option<f32>,
    items: Vec<RadioItem>,
    disabled: bool,
    aria_disabled: bool,
    invalid: bool,
    surface: RadioSurface,
}

impl RadioGroup {
    pub fn new() -> RadioGroup {
        RadioGroup {
            key: None,
            label: None,
            description: None,
            hide_label: false,
            hide_description: false,
            orientation: None,
            gap: None,
            items: Vec::new(),
            disabled: false,
            aria_disabled: false,
            invalid: false,
            surface: RadioSurface::Base,
        }
    }
    /// Explicit element key for the outer `radiogroup` container.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    /// Keeps the group label for accessibility (`aria-label`) while hiding it visually.
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }
    /// Keeps the group description for accessibility (`aria-description`) while hiding it
    /// visually.
    pub fn hide_description(mut self) -> Self {
        self.hide_description = true;
        self
    }
    /// Explicit layout direction and `aria-orientation` for the radio group (`None` by default).
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = Some(orientation);
        self
    }
    /// Lays items out in a horizontal row and sets `aria-orientation="horizontal"`.
    pub fn horizontal(mut self) -> Self {
        self.orientation = Some(Orientation::Horizontal);
        self
    }
    /// Spacing in points between radio items (`12.0` by default).
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = Some(points);
        self
    }
    pub fn item(mut self, i: RadioItem) -> Self {
        self.items.push(i);
        self
    }
    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }
    /// Marks the group and its items `aria-disabled` while keeping items focusable and dropping
    /// activation handlers. Hard [`Self::disabled`] takes precedence.
    pub fn aria_disabled(mut self, d: bool) -> Self {
        self.aria_disabled = d;
        self
    }
    pub fn invalid(mut self, i: bool) -> Self {
        self.invalid = i;
        self
    }
    /// What the group's controls sit on: [`RadioSurface::Base`] unless set.
    pub fn surface(mut self, s: RadioSurface) -> Self {
        self.surface = s;
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let mut root = col().gap(8.0);
        if let Some(key) = &self.key {
            root = root.key(key.as_str());
        }
        // The group's name and description say its label and the line under it.
        if !self.hide_label && let Some(l) = &self.label {
            root = root.child(
                text(l.clone()).key("label").font(k.ty.small.lh(k.text_size(11.0))).color(c.text_faint).a11y_hidden(),
            );
        }
        if !self.hide_description && let Some(d) = &self.description {
            root = root.child(
                text(d.clone()).key("description").font(k.ty.small.lh(k.text_size(13.2))).color(c.text_faint).wrap().a11y_hidden(),
            );
        }
        let group_aria_disabled = !self.disabled && self.aria_disabled;
        let items = self.items.into_iter().enumerate().map(|(i, mut item)| {
            if self.disabled {
                item = item.disabled(true);
            } else if group_aria_disabled {
                item = item.aria_disabled(true);
            }
            item.invalid = self.invalid;
            item.surface = self.surface;
            let key = item.key.take().unwrap_or_else(|| format!("item{i}"));
            item.into_headless(k, key.clone(), Some(key))
        });
        let item_gap = self.gap.map(non_neg).unwrap_or(12.0);
        let items_container = match self.orientation {
            Some(Orientation::Horizontal) => row().key("items").gap(item_gap),
            Some(Orientation::Vertical) | None => col().key("items").gap(item_gap),
        };
        let mut group = headless::RadioGroup::new(self.key.unwrap_or_default())
            .disabled(self.disabled)
            .aria_disabled(group_aria_disabled)
            .container(root)
            .items_container(items_container)
            .items(items);
        if let Some(orientation) = self.orientation {
            group = group.orientation(orientation);
        }
        if let Some(l) = self.label {
            group = group.label(l);
        }
        if let Some(d) = self.description {
            group = group.description(d);
        }
        group.build()
    }
}

impl Default for RadioGroup {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "radio_tests.rs"]
mod tests;
