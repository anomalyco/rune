//! RadioGroup and RadioItem (`@opencode/ui` forms/radio).

use rune::{El, Shadow, TextStyle, Tx, col, el, row, text};

use super::{LabelSpec, label_block};
use crate::{Acts, Kit, State, headless};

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
    label: String,
    description: Option<String>,
    checked: bool,
    state: State,
    invalid: bool,
    surface: RadioSurface,
    acts: Acts,
}

impl RadioItem {
    pub fn new(label: impl Into<String>, checked: bool) -> RadioItem {
        RadioItem {
            label: label.into(),
            description: None,
            checked,
            state: State::Rest,
            invalid: false,
            surface: RadioSurface::Base,
            acts: Acts::default(),
        }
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
    state_setters!();
    pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    fn into_headless(self, k: &Kit, id: String, key: Option<String>) -> headless::RadioItem {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let hover = self.state == State::Hover;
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
            self.state == State::Rest && !self.checked,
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
        control = k.disabled_dim(control, disabled);
        let mut root = row().gap(8.0);
        if k.touch_controls() {
            root = root
                .min_w(crate::tokens::metrics::TOUCH_TARGET_MIN)
                .min_h(crate::tokens::metrics::TOUCH_TARGET_MIN);
            if self.description.is_some() {
                let pad_y = ((crate::tokens::metrics::TOUCH_TARGET_MIN - (stack_h + 6.0 + k.text_size(11.0))) * 0.5).max(0.0);
                root = root.items_start().py(pad_y);
            } else {
                root = root.center_y();
            }
        } else {
            root = root.items_start();
        }
        root = root.child(el().key("stack").size(look.size, stack_h).child(control).a11y_hidden());
        if let Some(key) = key {
            root = root.key(key);
        }
        let (root, words) = label_block(
            root,
            "text",
            6.0,
            LabelSpec {
                label: Some((&self.label, TextStyle { line_height: k.text_size(20.0), ..k.ty.ui }, if disabled { c.text_muted } else { c.text_base })),
                hide_label: false,
                desc: self.description.as_deref().map(|d| (d, k.ty.small.lh(k.text_size(11.0)), if disabled { c.text_faint } else { c.text_muted })),
            },
        );
        let root = root.child(words);
        let mut item = headless::RadioItem::new(id, self.label)
            .checked(self.checked)
            .disabled(disabled)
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
    label: Option<String>,
    description: Option<String>,
    items: Vec<RadioItem>,
    disabled: bool,
    invalid: bool,
    surface: RadioSurface,
}

impl RadioGroup {
    pub fn new() -> RadioGroup {
        RadioGroup { label: None, description: None, items: Vec::new(), disabled: false, invalid: false, surface: RadioSurface::Base }
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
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
        // The group's name and description say its label and the line under it.
        if let Some(l) = &self.label {
            root = root.child(
                text(l.clone()).key("label").font(k.ty.small.lh(k.text_size(11.0))).color(c.text_faint).a11y_hidden(),
            );
        }
        if let Some(d) = &self.description {
            root = root.child(
                text(d.clone()).key("description").font(k.ty.small.lh(k.text_size(13.2))).color(c.text_faint).wrap().a11y_hidden(),
            );
        }
        let items = self.items.into_iter().enumerate().map(|(i, mut item)| {
            if self.disabled {
                item = item.disabled(true);
            }
            item.invalid = self.invalid;
            item.surface = self.surface;
            let key = format!("item{i}");
            item.into_headless(k, key.clone(), Some(key))
        });
        let mut group = headless::RadioGroup::new("")
            .disabled(self.disabled)
            .container(root)
            .items_container(col().key("items").gap(12.0))
            .items(items);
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
