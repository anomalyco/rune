//! Decode script property values into element setters and deferred props.

use rune::{Align, El};

use super::{
    Atom, BOTTOM, Clip, LEFT, Props, RIGHT, TOP, Value, format_num, name, with, with_some,
    with_value,
};
use crate::bridge::{HostCtx, Val};
use crate::ui::values::{
    Size, finite, non_neg, non_neg_int, numbers, parse_cursor, parse_size, pos_int, positive, role,
    weight, xy_pair,
};
use crate::ui::{Env, effects, motion, unknown_prop};

macro_rules! str_pick {
    ($val:expr, $err:literal, $($k:literal => $out:expr),+ $(,)?) => {
        match $val {
            $(Value::Str($k) => $out,)+
            other => return expect_err($err, other),
        }
    };
}

impl Props {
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
            if atom.is_rich_only() {
                return unknown_prop(env, None, atom.as_str());
            }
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
                    if env.scroll_wrap.is_some() {
                        // Defer `finish` until after children attach so the wrapper encloses the
                        // populated viewport instead of receiving its children.
                        self.uncacheable = true;
                    }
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
            Atom::Hit => self.hit = flag(v)?,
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
            | Atom::ScrollToIndex
            | Atom::Text
            | Atom::Bold
            | Atom::Italic
            | Atom::Underline
            | Atom::Strike
            | Atom::Href => {
                unknown_prop(env, None, pname)?;
            }
        }
        Ok(())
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
