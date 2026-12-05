//! `ui.*` props decoded onto `rune::El` via pre-interned [`Atom`] keys.

use std::rc::Rc;

use crate::bridge::{HostCtx, Val};
use rune::{Align, Color, El, ScrollSpec, TextStyle};

pub use super::atoms::prop_names;
pub(crate) use super::atoms::{Atom, NAMES, atom};
use super::effects::{self, Gradient};
use super::motion::{self, Presence};
pub(crate) use super::values::{OwnedValue, Value, format_num, name, push_num, read, with_value};
use super::values::{
    Size, finite, non_neg, non_neg_int, numbers, parse_cursor, parse_size, pos_int, positive, role,
    weight, xy_pair,
};
use super::{Attach, Callback, Env};

#[derive(Clone, Copy, Default)]
enum Clip {
    #[default]
    None,
    Soft,
    Rounded(f32),
}

const TOP: u8 = 1;
const RIGHT: u8 = 2;
const BOTTOM: u8 = 4;
const LEFT: u8 = 8;

/// Deferred and order-sensitive props accumulated while walking a props object, applied in `finish`.
#[derive(Clone)]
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
    text: TextStyle,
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
            key: None,
            on_hover: None,
            on_middle_press: None,
            on_drag: None,
            on_link: None,
            on_scroll: None,
            pad: None,
            sides: 0,
            role: None,
            center: false,
            radius: None,
            corners: None,
            selected: false,
            disabled: false,
            menu_trigger: false,
            text: env.text,
            color: None,
            truncate: false,
            fade_out: false,
            single_line: false,
            wrap: false,
            max_lines: None,
            matched_crop: false,
            selectable: false,
            text_align: None,
            border: (None, None),
            outline: (None, None),
            raise: false,
            clip: Clip::None,
            scroll: None,
            stick_bottom: false,
            enter: None,
            exit: None,
            layout: false,
            gradient: None,
            uncacheable: false,
        }
    }

    /// The resolved base text colour (explicit `color` prop or the environment default).
    pub(crate) fn resolved_text_color(&self, env: &Env) -> Color {
        self.color.unwrap_or_else(|| env.text_color())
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
        let key: Option<Rc<str>> = (press.is_some()
            || middle.is_some()
            || drag.is_some()
            || link.is_some()
            || self.on_hover.is_some()
            || self.on_scroll.is_some())
        .then(|| self.key.as_deref().map(Into::into))
        .flatten();
        if let Some(cb) = press {
            (attach.press)(e, cb, key.clone(), Rc::new([]));
            if self.menu_trigger {
                with(e, El::press_on_down);
            }
        }
        if let Some(cb) = middle {
            with(e, |e| (attach.middle)(e, cb, key.clone()));
        }
        if let Some(cb) = drag {
            with(e, |e| (attach.drag)(e, cb, key.clone()));
        }
        if let Some(cb) = link {
            with(e, |e| (attach.link)(e, cb, key.clone()));
        }
        if let Some(cb) = self.on_hover {
            with(e, |e| (attach.hover)(e, cb, key.clone()));
        }
        match (self.pad, self.sides) {
            (Some(p), 0) => _ = e.set_padding(p),
            (Some(p), s) => {
                if s & TOP == 0 {
                    e.set_pt(p);
                }
                if s & RIGHT == 0 {
                    e.set_pr(p);
                }
                if s & BOTTOM == 0 {
                    e.set_pb(p);
                }
                if s & LEFT == 0 {
                    e.set_pl(p);
                }
            }
            (None, _) => {}
        }
        if let Some(r) = self.role {
            e.set_role(r);
        }
        if self.center {
            e.set_center();
        }
        if let Some(r) = self.corners {
            with(e, |e| e.corners(r));
        }
        if self.selected {
            if let Some(c) = env.color("selected") {
                e.set_fill(c);
            }
            with(e, |e| e.focus_selected(true));
        }
        if self.disabled {
            with(e, |e| e.disabled(true));
        }
        if is_text {
            e.set_font(self.text)
                .set_color(self.color.unwrap_or_else(|| env.text_color()));
            if self.truncate {
                e.set_truncate();
            }
            if self.fade_out {
                with(e, El::truncate_fade);
            }
            if self.single_line {
                with(e, El::single_line);
            }
            if self.wrap {
                e.set_wrap();
            }
            if let Some(lines) = self.max_lines {
                with(e, |e| e.max_lines(lines));
            }
            if self.selectable {
                e.set_selectable(true);
            }
            if let Some(a) = self.text_align {
                e.set_align(a);
            }
        } else if let Some(c) = self.color {
            e.set_color(c);
        }
        if self.matched_crop {
            with(e, El::matched_crop);
        }
        if self.border != (None, None) {
            let c = self
                .border
                .1
                .unwrap_or_else(|| env.color("separator").unwrap_or(Color::TRANSPARENT));
            e.set_border(self.border.0.unwrap_or(1.0), c);
        }
        if self.outline != (None, None) {
            let c = self
                .outline
                .1
                .unwrap_or_else(|| env.color("separator").unwrap_or(Color::TRANSPARENT));
            with(e, |e| e.outline(self.outline.0.unwrap_or(1.0), 0.0, c));
        }
        if let Some(g) = self.gradient {
            with(e, |e| g.apply(e));
        }
        if self.raise {
            with(e, El::raise);
        }
        with(e, |e| {
            motion::apply(e, self.enter, self.exit, env.reduced_motion)
        });
        if self.layout && !env.reduced_motion {
            with(e, El::animate_layout);
        }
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
            Atom::Origin if ctx.is_plain_object(raw) => {
                let [x, y] = xy_pair(ctx, raw, "origin", [0.5, 0.5])?;
                with(e, |e| e.origin(x, y));
                return Ok(());
            }
            Atom::Offset if ctx.is_plain_object(raw) => {
                let [x, y] = xy_pair(ctx, raw, "offset", [0.0, 0.0])?;
                with(e, |e| e.offset(x, y));
                return Ok(());
            }
            Atom::PressOffset if ctx.is_plain_object(raw) => {
                let [x, y] = xy_pair(ctx, raw, "pressOffset", [0.0, 0.0])?;
                with(e, |e| e.press_offset(x, y));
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
        let pname = NAMES[atom as usize].0;
        let num = |v: Value<'_>| finite(pname, v);
        let flag = |v: Value<'_>| match v {
            Value::Bool(b) => Ok(b),
            Value::Nil => Ok(false),
            other => Err(format!("{pname} must be a boolean, got {}", name(other))),
        };
        let color = |v: Value<'_>| match v {
            Value::Str(s) => env.resolve(s),
            other => Err(format!(
                "{pname} must be a color token or ui.hex(...), got {}",
                name(other)
            )),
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
            Atom::Shrink => {
                if flag(v)? {
                    e.set_shrink();
                }
            }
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
            Atom::Pt => {
                e.set_pt(num(v)?);
                self.sides |= TOP;
            }
            Atom::Pr => {
                e.set_pr(num(v)?);
                self.sides |= RIGHT;
            }
            Atom::Pb => {
                e.set_pb(num(v)?);
                self.sides |= BOTTOM;
            }
            Atom::Pl => {
                e.set_pl(num(v)?);
                self.sides |= LEFT;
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
                self.role = Some(role(s).ok_or_else(|| format!("unknown role {s}"))?);
            }
            Atom::Label => _ = e.set_label(string(v)?),
            Atom::Help => _ = e.set_help(string(v)?),
            Atom::Gap => _ = e.set_gap(num(v)?),
            Atom::Align => match v {
                Value::Str("start") => _ = e.set_items_start(),
                Value::Str("center") => _ = e.set_items_center(),
                Value::Str("end") => _ = e.set_items_end(),
                Value::Str("stretch") => _ = e.set_items_stretch(),
                other => {
                    return Err(format!(
                        "align must be start, center, end or stretch, got {}",
                        name(other)
                    ));
                }
            },
            Atom::Justify => match v {
                Value::Str("start") => _ = e.set_justify_start(),
                Value::Str("center") => _ = e.set_justify_center(),
                Value::Str("end") => _ = e.set_justify_end(),
                Value::Str("between") => _ = e.set_justify_between(),
                other => {
                    return Err(format!(
                        "justify must be start, center, end or between, got {}",
                        name(other)
                    ));
                }
            },
            Atom::Center => self.center = flag(v)?,
            Atom::Wrap if is_text => self.wrap = flag(v)?,
            Atom::Wrap => {
                if flag(v)? {
                    e.set_flex_wrap();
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
                    Value::Num(n) => {
                        return Err(format!(
                            "clip radius must be a non-negative finite number, got {n}"
                        ));
                    }
                    other => {
                        return Err(format!(
                            "clip must be a boolean or number, got {}",
                            name(other)
                        ));
                    }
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
            Atom::Size => self.text.size = num(v)?,
            Atom::Weight => self.text.weight = weight(env.weights, v)?,
            Atom::HoverTransition => match v {
                Value::Str("instant") => with(e, |e| {
                    e.hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                }),
                Value::Str("default") | Value::Nil => {}
                Value::Num(n) => {
                    let anim = effects::hover_seconds(n)?;
                    with(e, |e| e.hover_motion(anim, anim));
                }
                other => {
                    return Err(format!(
                        "hoverTransition must be default, instant or seconds, got {}",
                        name(other)
                    ));
                }
            },
            Atom::HoverGroup => {
                if flag(v)? {
                    with(e, El::hover_group);
                }
            }
            Atom::HoverGroupColor => {
                let c = color(v)?;
                with(e, |e| e.group_color(c));
            }
            Atom::RevealOnHover => {
                if flag(v)? {
                    with(e, |e| e.group_opacity(0.0, 1.0));
                }
            }
            Atom::Shadow => match v {
                Value::Str(s) => {
                    self.uncacheable = true;
                    if let Some(shadows) = env.shadows.as_ref().and_then(|f| f(s, env.dark)) {
                        with(e, |e| shadows.into_iter().rev().fold(e, El::box_shadow));
                    }
                }
                Value::Nil => {}
                other => {
                    return Err(format!(
                        "shadow must be an elevation name, got {}",
                        name(other)
                    ));
                }
            },
            Atom::Selected => self.selected = flag(v)?,
            Atom::Focusable => {
                if flag(v)? {
                    with(e, |e| e.focusable(true));
                }
            }
            Atom::Disabled => self.disabled = flag(v)?,
            Atom::MenuTrigger => self.menu_trigger = flag(v)?,
            Atom::HelpSide => {
                let side = match v {
                    Value::Str("top") => Some(rune::Side::Top),
                    Value::Str("left") => Some(rune::Side::Left),
                    Value::Str("right") => Some(rune::Side::Right),
                    _ => None,
                };
                if let Some(side) = side {
                    with(e, |e| e.help_side(side));
                }
            }
            Atom::HelpOpen => {
                if flag(v)? {
                    with(e, |e| e.help_open(true));
                }
            }
            Atom::FadeOut => self.fade_out = flag(v)?,
            Atom::Dir => {
                let dir = match string(v)? {
                    "ltr" => rune::Direction::Ltr,
                    "rtl" => rune::Direction::Rtl,
                    "auto" => rune::Direction::Auto,
                    s => return Err(format!("unknown dir {s}")),
                };
                with(e, |e| e.dir(dir));
            }
            Atom::Cursor => {
                let cursor = parse_cursor(string(v)?)?;
                with(e, |e| El::cursor(e, cursor));
            }
            Atom::MaxLines => self.max_lines = Some(non_neg_int(pname, v)?),
            Atom::Matched => {
                let s = string(v)?;
                if s.is_empty() {
                    return Err("matched must be a non-empty string".into());
                }
                with(e, |e| e.matched(s));
            }
            Atom::MatchedCrop => self.matched_crop = flag(v)?,
            Atom::PressScale => {
                let n = positive(pname, v)?;
                with(e, |e| e.press_scale(n));
            }
            Atom::Scale => {
                let n = non_neg(pname, v)?;
                with(e, |e| e.scale(n));
            }
            Atom::Rotate => {
                let deg = finite(pname, v)?;
                with(e, |e| e.rotate(deg.to_radians()));
            }
            Atom::Outline => self.outline.1 = Some(color(v)?),
            Atom::OutlineWidth => self.outline.0 = Some(non_neg(pname, v)?),
            Atom::Raise => self.raise = flag(v)?,
            Atom::Cols => {
                let n = pos_int(pname, v)?;
                with(e, |e| e.equal_columns(n));
            }
            Atom::Aspect => _ = e.set_aspect_ratio(positive(pname, v)?),
            Atom::Enter | Atom::Exit => {
                let side = match v {
                    Value::Nil => None,
                    v => Some(motion::parse(string(v)?, atom == Atom::Exit)?),
                };
                if atom == Atom::Exit {
                    self.exit = side;
                } else {
                    self.enter = side;
                }
            }
            Atom::Layout => self.layout = flag(v)?,
            Atom::DragAxis => match v {
                Value::Str("x") => with(e, |e| e.touch_drag_axis(true)),
                Value::Str("y") => with(e, |e| e.touch_drag_axis(false)),
                Value::Nil => {}
                Value::Str(s) => return Err(format!("dragAxis must be \"x\" or \"y\", got {s:?}")),
                other => {
                    return Err(format!(
                        "dragAxis must be \"x\" or \"y\", got {}",
                        name(other)
                    ));
                }
            },
            Atom::Bounce => {
                if let Some(spring) = effects::bounce(v)? {
                    with(e, |e| e.scale_motion(spring));
                }
            }
            Atom::Loop => match v {
                Value::Str(s) => {
                    let spec = effects::parse_loop(s)?;
                    with(e, |e| e.looping(spec));
                }
                Value::Nil => {}
                other => return Err(format!("loop must be a string, got {}", name(other))),
            },
            Atom::Angle => self
                .gradient
                .get_or_insert_default()
                .set_angle(finite(pname, v)?),
            Atom::Radial => self
                .gradient
                .get_or_insert_default()
                .set_radial(positive(pname, v)?),
            Atom::Cx => self
                .gradient
                .get_or_insert_default()
                .set_cx(finite(pname, v)?),
            Atom::Cy => self
                .gradient
                .get_or_insert_default()
                .set_cy(finite(pname, v)?),
            Atom::Corners
            | Atom::Pin
            | Atom::Origin
            | Atom::Offset
            | Atom::PressOffset
            | Atom::Gradient => {
                return Err(format!(
                    "{pname} must be an object or array, got {}",
                    name(v)
                ));
            }
            Atom::LineHeight => self.text = self.text.lh(num(v)?),
            Atom::Tracking => self.text = self.text.tracking(num(v)?),
            Atom::Mono => {
                if flag(v)? {
                    self.text = self.text.mono();
                }
            }
            Atom::Tabular => {
                if flag(v)? {
                    self.text = self.text.features("'tnum' 1");
                }
            }
            Atom::NoWrap => {
                if flag(v)? {
                    self.wrap = false;
                    self.single_line = true;
                }
            }
            Atom::Truncate => self.truncate = flag(v)?,
            Atom::Selectable => self.selectable = flag(v)?,
            Atom::TextAlign => {
                self.text_align = Some(match v {
                    Value::Str("start") => Align::Start,
                    Value::Str("center") => Align::Center,
                    Value::Str("end") => Align::End,
                    other => {
                        return Err(format!(
                            "textAlign must be start, center or end, got {}",
                            name(other)
                        ));
                    }
                })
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

fn as_str(atom: Atom, v: Value<'_>) -> Result<&str, String> {
    match v {
        Value::Str(s) => Ok(s),
        other => Err(format!(
            "{} must be a string, got {}",
            NAMES[atom as usize].0,
            name(other)
        )),
    }
}

#[cfg(test)]
#[path = "props_tests.rs"]
mod tests;
