//! Checkbox (`@opencode/ui` forms/checkbox).

use rune::{Color, El, Icon, TextStyle, Tx, col, el, icon, row, text};

use crate::tokens::metrics::non_neg;
use crate::{Acts, Kit, State, headless};

type LabelFn = Box<dyn FnOnce(TextStyle, Color) -> El>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LabelWrap {
    #[default]
    None,
    Wrap,
    WrapAnywhere,
}

pub struct Checkbox {
    label: Option<String>,
    checked: bool,
    indeterminate: bool,
    hide_label: bool,
    hide_description: bool,
    description: Option<String>,
    glyph: Option<&'static Icon>,
    wrap: LabelWrap,
    gap: Option<f32>,
    text_gap: Option<f32>,
    line_height: Option<f32>,
    aria_disabled: bool,
    content: Option<El>,
    label_with: Option<LabelFn>,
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
            hide_description: false,
            description: None,
            glyph: None,
            wrap: LabelWrap::None,
            gap: None,
            text_gap: None,
            line_height: None,
            aria_disabled: false,
            content: None,
            label_with: None,
            state: State::Rest,
            acts: Acts::default(),
        }
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// The visible label stays for accessibility only (leaving any description visible unless
    /// [`Self::hide_description`] is also called).
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }
    /// The visible description stays for accessibility (`aria-description`) only.
    pub fn hide_description(mut self) -> Self {
        self.hide_description = true;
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
    /// Wraps the label at word boundaries when constrained horizontally.
    pub fn wrap(mut self) -> Self {
        self.wrap = LabelWrap::Wrap;
        self
    }
    /// Wraps the label and description at word boundaries and breaks long unbroken tokens anywhere.
    pub fn wrap_anywhere(mut self) -> Self {
        self.wrap = LabelWrap::WrapAnywhere;
        self
    }
    /// Horizontal gap in points between the indicator box and its text/content column (overrides
    /// [`CheckboxMetrics::gap`](crate::CheckboxMetrics::gap)).
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = Some(points);
        self
    }
    /// Vertical gap in points between the visible label and description (overrides
    /// [`CheckboxMetrics::text_gap`](crate::CheckboxMetrics::text_gap)).
    pub fn text_gap(mut self, points: f32) -> Self {
        self.text_gap = Some(points);
        self
    }
    /// Unscaled line height in points for the label text (overrides
    /// [`CheckboxMetrics::label_line_height`](crate::CheckboxMetrics::label_line_height)).
    pub fn line_height(mut self, points: f32) -> Self {
        self.line_height = Some(points);
        self
    }
    /// Marks the checkbox `aria-disabled` while keeping it focusable and dropping toggle handlers.
    /// Hard [`Self::disabled`] takes precedence.
    pub fn aria_disabled(mut self, d: bool) -> Self {
        self.aria_disabled = d;
        self
    }
    /// Replaces the visual text column beside the checkbox box with a custom element while keeping
    /// [`Self::label`] and [`Self::description`] for assistive technology.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }
    /// Replaces the visible label text element with a custom element built from the checkbox's
    /// resolved typography and ink while keeping [`Self::label`] for assistive technology.
    pub fn label_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.label_with = Some(Box::new(f));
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
        self.build_with_tokens(CheckboxTokens::from_kit(k))
    }

    pub(crate) fn build_with_tokens(self, t: CheckboxTokens) -> El {
        let on = self.checked || self.indeterminate;
        let cb = t.cb;
        let cm = t.cm;
        let unchecked_fill = cb.unchecked_fill.unwrap_or(Color::TRANSPARENT);
        let unchecked_border = cb.unchecked_border.unwrap_or(t.border_weak);
        // A kit's own checked colours (or explicit unchecked colours) hold under the pointer too,
        // with the hover overlay on top.
        let custom_checked = on && t.has_custom_checkbox;
        let custom_unchecked = !on && (cb.unchecked_fill.is_some() || cb.unchecked_border.is_some());
        let custom_hover = custom_checked || custom_unchecked;
        let disabled = self.state == State::Disabled;
        let aria_disabled = !disabled && self.aria_disabled;
        let visual_disabled = disabled || aria_disabled;
        let (fill, border, ink) = if visual_disabled {
            (t.surface_disabled, t.border_disabled, t.std_icon)
        } else {
            match self.state {
                State::Hover if custom_checked => (crate::over(t.hover, cb.fill), cb.border, cb.mark),
                State::Hover if custom_unchecked => (crate::over(t.hover, unchecked_fill), unchecked_border, t.std_icon),
                State::Hover => (t.surface_hover, t.border_hover, t.std_icon),
                _ if on => (cb.fill, cb.border, cb.mark),
                _ => (unchecked_fill, unchecked_border, t.std_icon),
            }
        };
        let mark = match self.glyph {
            Some(g) => icon(g, 14.0),
            None if self.indeterminate => icon(t.dash, 10.0),
            None => icon(t.check, 10.0),
        };
        let mut control = el()
            .key("control")
            .size(cb.size, cb.size)
            .center()
            .radius(cb.radius)
            .fill(fill)
            .token_motion(t.motion_control)
            .child(mark.key("mark").color(ink).opacity(if on { 1.0 } else { 0.0 }));
        if cb.border_width > 0.0 {
            control = control.border(cb.border_width, border);
        }
        if self.state == State::Rest && !aria_disabled {
            control = control.hover(if custom_hover { t.hover } else { t.surface_hover });
            if let Some((enter, exit)) = t.hover_motion {
                control = control.token_hover_motion(enter, exit);
            }
        }
        let gap = self.gap.map(non_neg).unwrap_or(cm.gap);
        let text_gap = self.text_gap.map(non_neg).unwrap_or(cm.text_gap);
        let label_lh = self
            .line_height
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(cm.label_line_height);
        let label_style = t.text_small.lh(label_lh * t.text_scale);
        let desc_style = t.text_xsmall.lh(cm.description_line_height * t.text_scale);
        let visible_label = self.label.as_deref().filter(|l| !self.hide_label && !l.is_empty());
        let visible_description = self.description.as_deref().filter(|d| !self.hide_description && !d.is_empty());
        let show_label_with = !self.hide_label && self.label_with.is_some();
        let has_visible_text = self.content.is_some()
            || show_label_with
            || visible_label.is_some()
            || visible_description.is_some();
        let mut root = if t.touch_controls {
            let r = row()
                .min_w(crate::tokens::metrics::TOUCH_TARGET_MIN)
                .min_h(crate::tokens::metrics::TOUCH_TARGET_MIN);
            if has_visible_text { r.center_y() } else { r.center() }
        } else {
            let r = row().center_y();
            if has_visible_text { r } else { r.hit_slop(((24.0 - cb.size) * 0.5).max(0.0)) }
        };
        if self.wrap != LabelWrap::None {
            root = root.shrink();
        }
        control = control.focus_ring(t.focus_width, t.focus_offset, t.border_focus);
        if self.state == State::Focus {
            control = control.outline(t.focus_width, t.focus_offset, t.border_focus);
        }
        root = root.child(control.a11y_hidden());
        if has_visible_text {
            // The label and description above say it.
            let mut content = col().key("content").shrink().a11y_hidden();
            if self.wrap != LabelWrap::None {
                content = content.min_w(0.0);
            }
            if let Some(custom) = self.content {
                content = content.child(custom);
            } else {
                if text_gap > 0.0 {
                    content = content.gap(text_gap);
                }
                if !self.hide_label {
                    if let Some(build_label) = self.label_with {
                        content = content.child(build_label(label_style, t.std_text));
                    } else if let Some(l) = visible_label {
                        let mut lbl = text(l).key("label").font(label_style).color(t.std_text);
                        lbl = match self.wrap {
                            LabelWrap::None => lbl,
                            LabelWrap::Wrap => lbl.wrap(),
                            LabelWrap::WrapAnywhere => lbl.wrap_anywhere(),
                        };
                        content = content.child(lbl);
                    }
                }
                if let Some(d) = visible_description {
                    let mut desc = text(d).key("description").font(desc_style).color(t.std_text);
                    desc = match self.wrap {
                        LabelWrap::WrapAnywhere => desc.wrap_anywhere(),
                        LabelWrap::None | LabelWrap::Wrap => desc.wrap(),
                    };
                    content = content.child(desc);
                }
            }
            root = root.gap(gap).child(content);
        }
        let mut cb = headless::Checkbox::new(self.checked, root)
            .indeterminate(self.indeterminate)
            .disabled(disabled)
            .aria_disabled(aria_disabled)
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

/// Copy-only visual tokens extracted from [`Kit`] for [`Checkbox::build_with_tokens`] so
/// virtualized tree rows never clone [`Kit`] into `'static` closures.
#[derive(Clone, Copy)]
pub(crate) struct CheckboxTokens {
    cb: crate::CheckboxColors,
    cm: crate::CheckboxMetrics,
    has_custom_checkbox: bool,
    border_weak: Color,
    surface_disabled: Color,
    border_disabled: Color,
    std_icon: Color,
    hover: Color,
    surface_hover: Color,
    border_hover: Color,
    border_focus: Color,
    std_text: Color,
    dash: &'static rune::Icon,
    check: &'static rune::Icon,
    motion_control: rune::Spring,
    hover_motion: Option<(rune::Anim, rune::Anim)>,
    focus_width: f32,
    focus_offset: f32,
    touch_controls: bool,
    text_small: rune::TextStyle,
    text_xsmall: rune::TextStyle,
    text_scale: f32,
}

impl CheckboxTokens {
    pub(crate) fn from_kit(k: &Kit) -> Self {
        let c = &k.c;
        let fr = k.focus_ring_metrics();
        Self {
            cb: k.checkbox_colors(),
            cm: k.checkbox_metrics(),
            has_custom_checkbox: k.metrics.checkbox.is_some(),
            border_weak: c.border_weak,
            surface_disabled: c.surface_disabled,
            border_disabled: c.border_disabled,
            std_icon: c.std_icon,
            hover: c.hover,
            surface_hover: c.surface_hover,
            border_hover: c.border_hover,
            border_focus: c.border_focus,
            std_text: c.std_text,
            dash: k.glyph.dash,
            check: k.glyph.check,
            motion_control: k.motion.control,
            hover_motion: k.motion.hover,
            focus_width: fr.width,
            focus_offset: fr.offset,
            touch_controls: k.touch_controls(),
            text_small: k.ty.text_small,
            text_xsmall: k.ty.text_xsmall,
            text_scale: k.text_scale(),
        }
    }
}

#[cfg(test)]
#[path = "checkbox_tests.rs"]
mod tests;
