//! `ui.*` props decoded onto `rune::El` via pre-interned [`Atom`] keys.

use std::rc::Rc;

use crate::bridge::{HostCtx, Val};
use rune::{Align, Color, El, ScrollSpec, TextStyle};

pub(crate) use super::atoms::Atom;
pub use super::atoms::prop_names;
use super::effects::{self, Gradient};
use super::motion::{self, Presence};
use super::values::{
    Size, finite, non_neg, non_neg_int, numbers, parse_cursor, parse_size, pos_int, positive, role,
    weight, xy_pair,
};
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

macro_rules! str_pick {
    ($val:expr, $err:literal, $($k:literal => $out:expr),+ $(,)?) => {
        match $val {
            $(Value::Str($k) => $out,)+
            other => return expect_err($err, other),
        }
    };
}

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
            with_if(e, self.menu_trigger, El::press_on_down);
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
        match self.scroll {
            Some((true, true)) => e.set_scroll_xy(),
            Some((true, false)) => e.set_scroll_x(),
            Some((false, _)) => e.set_scroll(ScrollSpec {
                stick_bottom: self.stick_bottom,
            }),
            None => e,
        };
        if let Some(cb) = self.on_scroll
            && self.scroll.is_some()
        {
            with(e, |e| (attach.scroll)(e, cb, key));
        }
        if let Some(k) = self.key {
            e.set_key(k);
        }
    }

    /// Decodes one prop (including object/array-valued `corners`, `pin`, `origin`, `offset`).
    pub(crate) fn decode_val(
        &mut self,
        e: &mut El,
        ctx: &HostCtx<'_>,
        atom: Atom,
        raw: Val,
        env: &Env,
        is_text: bool,
    ) -> Result<(), String> {
        if raw.is_nullish() {
            return Ok(());
        }
        match atom {
            Atom::Corners if ctx.is_array(raw) => {
                let r = numbers::<4>(ctx, raw, &[])?;
                self.corners = Some(r.map(|n| n.unwrap_or(0.0)));
                return Ok(());
            }
            Atom::Pin if ctx.is_plain_object(raw) => {
                let [l, t, r, b] = numbers::<4>(ctx, raw, &["left", "top", "right", "bottom"])?;
                e.set_pin(l, t, r, b);
                return Ok(());
            }
            Atom::Origin | Atom::Offset | Atom::PressOffset if ctx.is_plain_object(raw) => {
                let (prop, default, apply): (&str, [f32; 2], fn(El, f32, f32) -> El) = match atom {
                    Atom::Origin => ("origin", [0.5, 0.5], El::origin),
                    Atom::Offset => ("offset", [0.0, 0.0], El::offset),
                    _ => ("pressOffset", [0.0, 0.0], El::press_offset),
                };
                let [x, y] = xy_pair(ctx, raw, prop, default)?;
                with(e, |e| apply(e, x, y));
                return Ok(());
            }
            Atom::Gradient if ctx.is_array(raw) => {
                return self
                    .gradient
                    .get_or_insert_default()
                    .read_colors(ctx, raw, env);
            }
            _ => {}
        }
        with_value(ctx, raw, |v| self.decode(e, atom, v, env, is_text))
    }

    pub(crate) fn decode(
        &mut self,
        e: &mut El,
        atom: Atom,
        v: Value<'_>,
        env: &Env,
        is_text: bool,
    ) -> Result<(), String> {
        let pname = atom.as_str();
        let num = |v: Value<'_>| finite(pname, v);
        let flag = |v: Value<'_>| match v {
            Value::Bool(b) => Ok(b),
            Value::Nil => Ok(false),
            other => prop_err(pname, "must be a boolean", other),
        };
        let color = |v: Value<'_>| match v {
            Value::Str(s) => env.resolve(s),
            other => prop_err(pname, "must be a color token or ui.hex(...)", other),
        };
        let string = |v| as_str(atom, v);
        match atom {
            Atom::Key => {
                self.key = Some(match v {
                    Value::Num(n) => format_num(n),
                    v => string(v)?.to_owned(),
                })
            }
            Atom::W => match parse_size(pname, v)? {
                Size::Points(n) => _ = e.set_w(n),
                Size::Full => _ = e.set_w_full(),
                Size::Frac(f) => _ = e.set_w_frac(f),
            },
            Atom::H => match parse_size(pname, v)? {
                Size::Points(n) => _ = e.set_h(n),
                Size::Full => _ = e.set_h_full(),
                Size::Frac(f) => _ = e.set_h_frac(f),
            },
            Atom::MinW => _ = e.set_min_w(num(v)?),
            Atom::MaxW => _ = e.set_max_w(num(v)?),
            Atom::MinH => _ = e.set_min_h(num(v)?),
            Atom::MaxH => _ = e.set_max_h(num(v)?),
            Atom::Grow => _ = e.set_grow(num(v)?),
            Atom::Pad => self.pad = Some(num(v)?),
            Atom::Px => {
                let n = num(v)?;
                e.set_pl(n).set_pr(n);
                self.sides |= LEFT | RIGHT;
            }
            Atom::Py => {
                let n = num(v)?;
                e.set_pt(n).set_pb(n);
                self.sides |= TOP | BOTTOM;
            }
            Atom::Pt | Atom::Pr | Atom::Pb | Atom::Pl => {
                let (set, bit): (fn(&mut El, f32) -> &mut El, u8) = match atom {
                    Atom::Pt => (El::set_pt, TOP),
                    Atom::Pr => (El::set_pr, RIGHT),
                    Atom::Pb => (El::set_pb, BOTTOM),
                    _ => (El::set_pl, LEFT),
                };
                set(e, num(v)?);
                self.sides |= bit;
            }
            Atom::M => {
                let n = num(v)?;
                e.set_mt(n).set_mr(n).set_mb(n).set_ml(n);
            }
            Atom::Mx => {
                let n = num(v)?;
                e.set_ml(n).set_mr(n);
            }
            Atom::My => {
                let n = num(v)?;
                e.set_mt(n).set_mb(n);
            }
            Atom::Mt => _ = e.set_mt(num(v)?),
            Atom::Mr => _ = e.set_mr(num(v)?),
            Atom::Mb => _ = e.set_mb(num(v)?),
            Atom::Ml => _ = e.set_ml(num(v)?),
            Atom::Opacity => _ = e.set_opacity(num(v)?),
            Atom::Role => {
                let s = string(v)?;
                self.role = Some(role(s).ok_or_else(|| unknown_role_err(s))?);
            }
            Atom::Label => _ = e.set_label(string(v)?),
            Atom::Help => _ = e.set_help(string(v)?),
            Atom::Gap => _ = e.set_gap(num(v)?),
            Atom::Align => str_pick!(
                v,
                "align must be start, center, end or stretch",
                "start" => _ = e.set_items_start(),
                "center" => _ = e.set_items_center(),
                "end" => _ = e.set_items_end(),
                "stretch" => _ = e.set_items_stretch(),
            ),
            Atom::Justify => str_pick!(
                v,
                "justify must be start, center, end or between",
                "start" => _ = e.set_justify_start(),
                "center" => _ = e.set_justify_center(),
                "end" => _ = e.set_justify_end(),
                "between" => _ = e.set_justify_between(),
            ),
            Atom::Center => self.center = flag(v)?,
            Atom::Wrap if is_text => self.wrap = flag(v)?,
            Atom::Shrink
            | Atom::Wrap
            | Atom::HoverGroup
            | Atom::RevealOnHover
            | Atom::Focusable
            | Atom::HelpOpen => {
                if flag(v)? {
                    match atom {
                        Atom::Shrink => {
                            e.set_shrink();
                        }
                        Atom::Wrap => {
                            e.set_flex_wrap();
                        }
                        Atom::HoverGroup => with(e, El::hover_group),
                        Atom::RevealOnHover => with(e, |e| e.group_opacity(0.0, 1.0)),
                        Atom::Focusable => with(e, |e| e.focusable(true)),
                        _ => with(e, |e| e.help_open(true)),
                    }
                }
            }
            Atom::Fill => _ = e.set_fill(color(v)?),
            Atom::Hover => _ = e.set_hover(color(v)?),
            Atom::Press => _ = e.set_press(color(v)?),
            Atom::Border => self.border.1 = Some(color(v)?),
            Atom::BorderWidth => self.border.0 = Some(num(v)?),
            Atom::Radius => {
                let r = num(v)?;
                self.radius = Some(r);
                _ = e.set_radius(r);
            }
            Atom::Clip => {
                self.clip = match v {
                    Value::Bool(true) => Clip::Soft,
                    Value::Bool(false) | Value::Nil => Clip::None,
                    Value::Num(n) if n.is_finite() && n >= 0.0 => Clip::Rounded(n as f32),
                    Value::Num(n) => return Err(bad_clip_radius(n)),
                    other => return expect_err("clip must be a boolean or number", other),
                };
            }
            Atom::ScrollY | Atom::ScrollX => {
                if flag(v)? {
                    let (x, y) = self.scroll.unwrap_or((false, false));
                    self.scroll = Some(if atom == Atom::ScrollX {
                        (true, y)
                    } else {
                        (x, true)
                    });
                }
            }
            Atom::StickBottom => self.stick_bottom = flag(v)?,
            Atom::Color => self.color = Some(color(v)?),
            Atom::Size => self.text.0.size = num(v)?,
            Atom::Weight => self.text.0.weight = weight(env.weights, v)?,
            Atom::HoverTransition => match v {
                Value::Str("instant") => with(e, |e| {
                    e.hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                }),
                Value::Str("default") | Value::Nil => {}
                Value::Num(n) => {
                    with_ok(e, effects::hover_seconds(n), |e, a| e.hover_motion(a, a))?
                }
                other => {
                    return expect_err(
                        "hoverTransition must be default, instant or seconds",
                        other,
                    );
                }
            },
            Atom::HoverGroupColor => with_ok(e, color(v), El::group_color)?,
            Atom::Shadow => match v {
                Value::Str(s) => {
                    self.uncacheable = true;
                    if let Some(shadows) = env.shadows.as_ref().and_then(|f| f(s, env.dark)) {
                        with(e, |e| shadows.into_iter().rev().fold(e, El::box_shadow));
                    }
                }
                Value::Nil => {}
                other => return expect_err("shadow must be an elevation name", other),
            },
            Atom::Selected => self.selected = flag(v)?,
            Atom::Disabled => self.disabled = flag(v)?,
            Atom::MenuTrigger => self.menu_trigger = flag(v)?,
            Atom::HelpSide => {
                let side = match v {
                    Value::Str("top") => Some(rune::Side::Top),
                    Value::Str("left") => Some(rune::Side::Left),
                    Value::Str("right") => Some(rune::Side::Right),
                    _ => None,
                };
                with_some(e, side, El::help_side);
            }
            Atom::FadeOut => self.fade_out = flag(v)?,
            Atom::Dir => {
                let dir = match string(v)? {
                    "ltr" => rune::Direction::Ltr,
                    "rtl" => rune::Direction::Rtl,
                    "auto" => rune::Direction::Auto,
                    s => return Err(unknown_dir(s)),
                };
                with(e, |e| e.dir(dir));
            }
            Atom::Cursor => with_ok(e, string(v).and_then(parse_cursor), El::cursor)?,
            Atom::MaxLines => self.max_lines = Some(non_neg_int(pname, v)?),
            Atom::Matched => {
                let s = string(v)?;
                if s.is_empty() {
                    return Err("matched must be a non-empty string".into());
                }
                with(e, |e| e.matched(s));
            }
            Atom::MatchedCrop => self.matched_crop = flag(v)?,
            Atom::PressScale => with_ok(e, positive(pname, v), El::press_scale)?,
            Atom::Scale => with_ok(e, non_neg(pname, v), El::scale)?,
            Atom::Rotate => with_ok(e, finite(pname, v), |e, d| e.rotate(d.to_radians()))?,
            Atom::Outline => self.outline.1 = Some(color(v)?),
            Atom::OutlineWidth => self.outline.0 = Some(non_neg(pname, v)?),
            Atom::Raise => self.raise = flag(v)?,
            Atom::Cols => with_ok(e, pos_int(pname, v), El::equal_columns)?,
            Atom::Aspect => _ = e.set_aspect_ratio(positive(pname, v)?),
            Atom::Enter | Atom::Exit => {
                let side = match v {
                    Value::Nil => None,
                    v => Some(motion::parse(string(v)?, atom == Atom::Exit)?),
                };
                *(if atom == Atom::Exit {
                    &mut self.exit
                } else {
                    &mut self.enter
                }) = side;
            }
            Atom::Layout => self.layout = flag(v)?,
            Atom::DragAxis => match v {
                Value::Str("x") => with(e, |e| e.touch_drag_axis(true)),
                Value::Str("y") => with(e, |e| e.touch_drag_axis(false)),
                Value::Nil => {}
                Value::Str(s) => return Err(bad_drag_axis(s)),
                other => return expect_err("dragAxis must be \"x\" or \"y\"", other),
            },
            Atom::Bounce => with_some(e, effects::bounce(v)?, |e, s| e.scale_motion(s)),
            Atom::Loop => match v {
                Value::Str(s) => with_ok(e, effects::parse_loop(s), |e, spec| e.looping(spec))?,
                Value::Nil => {}
                other => return expect_err("loop must be a string", other),
            },
            Atom::Angle | Atom::Radial | Atom::Cx | Atom::Cy => {
                let g = self.gradient.get_or_insert_default();
                match atom {
                    Atom::Angle => g.set_angle(num(v)?),
                    Atom::Radial => g.set_radial(positive(pname, v)?),
                    Atom::Cx => g.set_cx(num(v)?),
                    _ => g.set_cy(num(v)?),
                }
            }
            Atom::Corners
            | Atom::Pin
            | Atom::Origin
            | Atom::Offset
            | Atom::PressOffset
            | Atom::Gradient => {
                return prop_err(pname, "must be an object or array", v);
            }
            Atom::LineHeight => self.text.0 = self.text.0.lh(num(v)?),
            Atom::Tracking => self.text.0 = self.text.0.tracking(num(v)?),
            Atom::Mono | Atom::Tabular | Atom::NoWrap => {
                if flag(v)? {
                    match atom {
                        Atom::Mono => self.text.0 = self.text.0.mono(),
                        Atom::Tabular => self.text.0 = self.text.0.features("'tnum' 1"),
                        _ => {
                            self.wrap = false;
                            self.single_line = true;
                        }
                    }
                }
            }
            Atom::Truncate => self.truncate = flag(v)?,
            Atom::Selectable => self.selectable = flag(v)?,
            Atom::TextAlign => {
                self.text_align = Some(str_pick!(
                    v,
                    "textAlign must be start, center or end",
                    "start" => Align::Start,
                    "center" => Align::Center,
                    "end" => Align::End,
                ))
            }
            Atom::OnPress
            | Atom::OnHover
            | Atom::OnMiddlePress
            | Atom::OnDrag
            | Atom::OnLink
            | Atom::OnScroll
            | Atom::Count
            | Atom::EstimatedRowHeight
            | Atom::Version
            | Atom::RenderRow
            | Atom::RowKey
            | Atom::RowVersions
            | Atom::OnVisibleRows
            | Atom::ScrollToIndex => {
                super::unknown_prop(env, None, pname)?;
            }
        }
        Ok(())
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

fn with_ok<T>(
    e: &mut El,
    val: Result<T, String>,
    f: impl FnOnce(El, T) -> El,
) -> Result<(), String> {
    let val = val?;
    with(e, |e| f(e, val));
    Ok(())
}

#[cold]
#[inline(never)]
fn bad_clip_radius(n: f64) -> String {
    format!("clip radius must be a non-negative finite number, got {n}")
}

#[cold]
#[inline(never)]
fn unknown_dir(s: &str) -> String {
    format!("unknown dir {s}")
}

#[cold]
#[inline(never)]
fn bad_drag_axis(s: &str) -> String {
    format!("dragAxis must be \"x\" or \"y\", got {s:?}")
}

#[cold]
#[inline(never)]
fn expect_err<T>(what: &str, v: Value<'_>) -> Result<T, String> {
    Err(format!("{what}, got {}", name(v)))
}

/// `<pname> <rule>, got <type>` in one buffer (no intermediate `format!`), built off the
/// prop-apply hot path.
#[cold]
#[inline(never)]
fn prop_err<T>(pname: &str, rule: &str, v: Value<'_>) -> Result<T, String> {
    Err(format!("{pname} {rule}, got {}", name(v)))
}

#[cold]
#[inline(never)]
fn unknown_role_err(s: &str) -> String {
    format!("unknown role {s}")
}

fn as_str(atom: Atom, v: Value<'_>) -> Result<&str, String> {
    match v {
        Value::Str(s) => Ok(s),
        other => prop_err(atom.as_str(), "must be a string", other),
    }
}

#[cfg(test)]
#[path = "props_tests.rs"]
mod tests;
