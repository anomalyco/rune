//! Checkbox (`@opencode/ui` forms/checkbox).

use rune::{Color, El, Icon, Tx, col, el, icon, row, text};

use crate::{Acts, Kit, State, headless};

pub struct Checkbox {
    label: Option<String>,
    checked: bool,
    indeterminate: bool,
    hide_label: bool,
    description: Option<String>,
    glyph: Option<&'static Icon>,
    state: State,
    acts: Acts,
}

impl Checkbox {
    pub fn new(checked: bool) -> Checkbox {
        Checkbox {
            label: None,
            checked,
            indeterminate: false,
            hide_label: false,
            description: None,
            glyph: None,
            state: State::Rest,
            acts: Acts::default(),
        }
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// The visible label stays for accessibility only.
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn indeterminate(mut self, on: bool) -> Self {
        self.indeterminate = on;
        self
    }
    /// Replace the check mark (the web's `icon` prop), drawn at 14 points.
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.glyph = Some(i);
        self
    }
    state_setters!();
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let on = self.checked || self.indeterminate;
        let cb = k.checkbox_colors();
        let unchecked_fill = cb.unchecked_fill.unwrap_or(Color::TRANSPARENT);
        let unchecked_border = cb.unchecked_border.unwrap_or(c.border_weak);
        // A kit's own checked colours (or explicit unchecked colours) hold under the pointer too,
        // with the hover overlay on top.
        let custom_checked = on && k.metrics.checkbox.is_some();
        let custom_unchecked = !on && (cb.unchecked_fill.is_some() || cb.unchecked_border.is_some());
        let custom_hover = custom_checked || custom_unchecked;
        let (fill, border, ink) = match self.state {
            State::Disabled => (c.surface_disabled, c.border_disabled, c.std_icon),
            State::Hover if custom_checked => (crate::over(c.hover, cb.fill), cb.border, cb.mark),
            State::Hover if custom_unchecked => (crate::over(c.hover, unchecked_fill), unchecked_border, c.std_icon),
            State::Hover => (c.surface_hover, c.border_hover, c.std_icon),
            _ if on => (cb.fill, cb.border, cb.mark),
            _ => (unchecked_fill, unchecked_border, c.std_icon),
        };
        let mark = match self.glyph {
            Some(g) => icon(g, 14.0),
            None if self.indeterminate => icon(k.glyph.dash, 10.0),
            None => icon(k.glyph.check, 10.0),
        };
        let mut control = el()
            .key("control")
            .size(cb.size, cb.size)
            .center()
            .radius(cb.radius)
            .fill(fill)
            .token_motion(k.motion.control)
            .child(mark.key("mark").color(ink).opacity(if on { 1.0 } else { 0.0 }));
        if cb.border_width > 0.0 {
            control = control.border(cb.border_width, border);
        }
        if self.state == State::Rest {
            control = k.apply_hover_motion(control.hover(if custom_hover { c.hover } else { c.surface_hover }));
        }
        let disabled = self.state == State::Disabled;
        let fr = k.focus_ring_metrics();
        let visible_label = self.label.as_deref().filter(|l| !self.hide_label && !l.is_empty());
        let visible_description = self.description.as_deref().filter(|d| !d.is_empty());
        let has_visible_text = visible_label.is_some() || visible_description.is_some();
        let mut root = if k.touch_controls() {
            let r = row()
                .min_w(crate::tokens::metrics::TOUCH_TARGET_MIN)
                .min_h(crate::tokens::metrics::TOUCH_TARGET_MIN);
            if has_visible_text { r.center_y() } else { r.center() }
        } else {
            row().center_y()
        };
        root = root.child(k.focus_ring_state(control, fr.width, fr.offset, self.state == State::Focus).a11y_hidden());
        if has_visible_text {
            // The label and description above say it.
            let mut content = col().key("content").shrink().a11y_hidden();
            if let Some(l) = visible_label {
                content = content.child(text(l).key("label").font(k.ty.text_small.lh(k.text_size(24.0))).color(c.std_text));
            }
            if let Some(d) = visible_description {
                content = content.child(
                    text(d).key("description").font(k.ty.text_xsmall.lh(k.text_size(15.6))).color(c.std_text).wrap(),
                );
            }
            root = root.gap(12.0).child(content);
        }
        let mut cb = headless::Checkbox::new(self.checked, root)
            .indeterminate(self.indeterminate)
            .disabled(disabled)
            .with_acts(self.acts);
        if let Some(l) = self.label {
            cb = cb.label(l);
        }
        if let Some(d) = self.description {
            cb = cb.description(d);
        }
        cb.build()
    }
}

#[cfg(test)]
#[path = "checkbox_tests.rs"]
mod tests;
