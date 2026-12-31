//! `ui.*` props decoded onto `rune::El` via pre-interned [`Atom`] keys.

mod decode;

use std::rc::Rc;

use rune::{Align, Color, El, HasPopup, ScrollSpec, TextStyle};

pub(crate) use super::atoms::Atom;
pub use super::atoms::prop_names;
use super::effects::Gradient;
use super::motion::{self, Presence};
pub(crate) use super::values::{Value, format_num, name, push_num, with_value};
use super::{Attach, Callback, Env};

#[derive(Clone, Copy, Default)]
enum Clip {
    #[default]
    None,
    Soft,
    Rounded(f32),
}

#[derive(Clone, Copy)]
struct DefaultText(TextStyle);

impl Default for DefaultText {
    fn default() -> Self {
        Self(TextStyle::new(0.0, 0.0))
    }
}

const TOP: u8 = 1;
const RIGHT: u8 = 2;
const BOTTOM: u8 = 4;
const LEFT: u8 = 8;

/// Deferred and order-sensitive props accumulated while walking a props object, applied in `finish`.
#[derive(Clone, Default)]
pub(crate) struct Props {
    pub(crate) key: Option<String>,
    pub(crate) on_hover: Option<Rc<Callback>>,
    pub(crate) on_middle_press: Option<Rc<Callback>>,
    pub(crate) on_drag: Option<Rc<Callback>>,
    pub(crate) on_link: Option<Rc<Callback>>,
    pub(crate) on_scroll: Option<Rc<Callback>>,
    pad: Option<f32>,
    sides: u8,
    role: Option<&'static str>,
    center: bool,
    radius: Option<f32>,
    corners: Option<[f32; 4]>,
    selected: bool,
    pub(crate) disabled: bool,
    menu_trigger: bool,
    text: DefaultText,
    color: Option<Color>,
    truncate: bool,
    fade_out: bool,
    single_line: bool,
    wrap: bool,
    max_lines: Option<usize>,
    matched_crop: bool,
    selectable: bool,
    text_align: Option<Align>,
    border: (Option<f32>, Option<Color>),
    outline: (Option<f32>, Option<Color>),
    raise: bool,
    hit: bool,
    clip: Clip,
    pub(crate) scroll: Option<(bool, bool)>,
    stick_bottom: bool,
    enter: Option<Presence>,
    exit: Option<Presence>,
    layout: bool,
    gradient: Option<Box<Gradient>>,
    pub(crate) uncacheable: bool,
}

impl Props {
    pub(crate) fn new(env: &Env) -> Self {
        Props {
            text: DefaultText(env.text),
            ..Props::default()
        }
    }

    /// The resolved base text colour (explicit `color` prop or the environment default).
    pub(crate) fn resolved_text_color(&self, env: &Env) -> Color {
        self.color.unwrap_or_else(|| env.text_color())
    }

    /// Owned Rust-heap bytes beneath `self` (excluding `size_of::<Props>()`).
    pub(crate) fn retained_bytes(&self) -> usize {
        let key = self.key.as_ref().map_or(0, String::capacity);
        let gradient = self
            .gradient
            .as_ref()
            .map_or(0, |g| std::mem::size_of::<Gradient>().saturating_add(g.retained_bytes()));
        key.saturating_add(gradient)
    }

    pub(crate) fn finish(
        self,
        e: &mut El,
        env: &Env,
        is_text: bool,
        press: Option<Rc<Callback>>,
        attach: &'static Attach,
    ) {
        if let Some(axes) = self.finish_unwrapped(e, env, is_text, press, attach)
            && !is_text
            && env.scroll_wrap.is_some()
        {
            with(e, |el| env.wrap_scroll(el, axes));
        }
    }

    /// Applies deferred props without invoking [`Env::wrap_scroll`], returning the enabled
    /// `(scroll_x, scroll_y)` axes so callers that attach viewport children afterward (or assign a
    /// fallback key without altering `event.key`) can wrap the completed viewport.
    pub(crate) fn finish_unwrapped(
        self,
        e: &mut El,
        env: &Env,
        is_text: bool,
        press: Option<Rc<Callback>>,
        attach: &'static Attach,
    ) -> Option<(bool, bool)> {
        let press = press.filter(|_| !self.disabled);
        let middle = self.on_middle_press.filter(|_| !self.disabled);
        let drag = self.on_drag.filter(|_| !self.disabled);
        let link = self.on_link.filter(|_| !self.disabled);
        let has_cb = [
            &press,
            &middle,
            &drag,
            &link,
            &self.on_hover,
            &self.on_scroll,
        ]
        .iter()
        .any(|c| c.is_some());
        let key: Option<Rc<str>> = has_cb
            .then(|| self.key.as_deref().map(Into::into))
            .flatten();
        if let Some(cb) = press {
            (attach.press)(e, cb, key.clone(), Rc::new([]));
            with_if(e, self.menu_trigger, |el| el.press_on_down().has_popup(HasPopup::Menu));
        }
        for (cb, hook) in [
            (middle, attach.middle),
            (drag, attach.drag),
            (link, attach.link),
            (self.on_hover, attach.hover),
        ] {
            if let Some(cb) = cb {
                with(e, |e| hook(e, cb, key.clone()));
            }
        }
        if let Some(p) = self.pad {
            if self.sides == 0 {
                e.set_padding(p);
            } else {
                for (bit, set) in [
                    (TOP, El::set_pt as fn(&mut El, f32) -> &mut El),
                    (RIGHT, El::set_pr),
                    (BOTTOM, El::set_pb),
                    (LEFT, El::set_pl),
                ] {
                    if self.sides & bit == 0 {
                        set(e, p);
                    }
                }
            }
        }
        if let Some(r) = self.role {
            e.set_role(r);
        }
        if self.center {
            e.set_center();
        }
        with_some(e, self.corners, El::corners);
        if self.selected {
            if let Some(c) = env.color("selected") {
                e.set_fill(c);
            }
            with(e, |e| e.focus_selected(true));
        }
        with_if(e, self.disabled, |e| e.disabled(true));
        if is_text {
            e.set_font(self.text.0)
                .set_color(self.color.unwrap_or_else(|| env.text_color()));
            if self.truncate {
                e.set_truncate();
            }
            with_if(e, self.fade_out, El::truncate_fade);
            with_if(e, self.single_line, El::single_line);
            if self.wrap {
                e.set_wrap();
            }
            with_some(e, self.max_lines, El::max_lines);
            if self.selectable {
                e.set_selectable(true);
            }
            if let Some(a) = self.text_align {
                e.set_align(a);
            }
        } else if let Some(c) = self.color {
            e.set_color(c);
        }
        with_if(e, self.matched_crop, El::matched_crop);
        let sep = || env.color("separator").unwrap_or(Color::TRANSPARENT);
        if self.border != (None, None) {
            e.set_border(
                self.border.0.unwrap_or(1.0),
                self.border.1.unwrap_or_else(sep),
            );
        }
        if self.outline != (None, None) {
            let c = self.outline.1.unwrap_or_else(sep);
            with(e, |e| e.outline(self.outline.0.unwrap_or(1.0), 0.0, c));
        }
        with_some(e, self.gradient, |e, g| g.apply(e));
        with_if(e, self.raise, El::raise);
        with_if(e, self.hit, El::hit);
        with(e, |e| {
            motion::apply(e, self.enter, self.exit, env.reduced_motion)
        });
        with_if(e, self.layout && !env.reduced_motion, El::animate_layout);
        match self.clip {
            Clip::None => {}
            Clip::Soft => match self.corners {
                Some(c) if c.iter().any(|&v| v > 0.0) => with(e, |e| e.clip_corners(c)),
                Some(_) => _ = e.set_clip_soft(0.0),
                None => match self.radius {
                    Some(r) if r > 0.0 => with(e, |e| e.clip_rounded(r)),
                    _ => _ = e.set_clip_soft(0.0),
                },
            },
            Clip::Rounded(r) => with(e, |e| e.clip_rounded(r)),
        }
        let scroll = match self.scroll {
            Some((true, true)) => {
                e.set_scroll_xy();
                Some((true, true))
            }
            Some((true, false)) => {
                e.set_scroll_x();
                Some((true, false))
            }
            Some((false, _)) => {
                e.set_scroll(ScrollSpec {
                    stick_bottom: self.stick_bottom,
                });
                Some((false, true))
            }
            None => None,
        };
        if let Some(cb) = self.on_scroll
            && scroll.is_some()
        {
            with(e, |e| (attach.scroll)(e, cb, key));
        }
        if let Some(k) = self.key {
            e.set_key(k);
        }
        scroll
    }
}

fn with(e: &mut El, f: impl FnOnce(El) -> El) {
    let taken = std::mem::replace(e, rune::el());
    *e = f(taken);
}

fn with_if(e: &mut El, cond: bool, f: impl FnOnce(El) -> El) {
    if cond {
        with(e, f);
    }
}

fn with_some<T>(e: &mut El, val: Option<T>, f: impl FnOnce(El, T) -> El) {
    if let Some(val) = val {
        with(e, |e| f(e, val));
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "props_tests.rs"]
mod tests;
