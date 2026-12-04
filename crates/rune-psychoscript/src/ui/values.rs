//! Value readers, size/role parsers, and range validators for `ui.*` props.

use crate::bridge::{HostCtx, Val};

/// Borrowed view of a prop value for pattern matching.
#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Nil,
    Bool(bool),
    Num(f64),
    Str(&'a str),
    Func,
    Other(&'static str),
}

/// Owned prop value read from a JS [`Val`]. Call [`OwnedValue::as_ref`] to borrow as [`Value`].
#[derive(Clone)]
pub(crate) enum OwnedValue {
    Nil,
    Bool(bool),
    Num(f64),
    Str(String),
    Func,
    Other(&'static str),
}

impl OwnedValue {
    #[inline]
    pub(crate) fn as_ref(&self) -> Value<'_> {
        match self {
            OwnedValue::Nil => Value::Nil,
            OwnedValue::Bool(b) => Value::Bool(*b),
            OwnedValue::Num(n) => Value::Num(*n),
            OwnedValue::Str(s) => Value::Str(s.as_str()),
            OwnedValue::Func => Value::Func,
            OwnedValue::Other(t) => Value::Other(t),
        }
    }
}

/// Classifies `v` into an [`OwnedValue`].
#[inline]
pub(crate) fn read(ctx: &HostCtx<'_>, v: Val) -> OwnedValue {
    if v.is_nullish() {
        return OwnedValue::Nil;
    }
    if let Some(b) = v.as_bool() {
        return OwnedValue::Bool(b);
    }
    if let Some(n) = v.as_f64() {
        return OwnedValue::Num(n);
    }
    if let Some(s) = ctx.as_str(v) {
        return OwnedValue::Str(s);
    }
    if ctx.is_fn(v) {
        return OwnedValue::Func;
    }
    OwnedValue::Other(ctx.type_name(v))
}

/// Classifies `v` into a borrowed [`Value`] without allocating a `String` for JS string values.
///
/// Note: `f` must not mutably borrow `ctx` while running.
#[inline]
pub(crate) fn with_value<R>(ctx: &HostCtx<'_>, v: Val, f: impl FnOnce(Value<'_>) -> R) -> R {
    if v.is_nullish() {
        f(Value::Nil)
    } else if let Some(b) = v.as_bool() {
        f(Value::Bool(b))
    } else if let Some(n) = v.as_f64() {
        f(Value::Num(n))
    } else if v.is_str() {
        let mut f = Some(f);
        let mut out = None;
        let _ = ctx.with_str(v, |s| {
            if let Some(cb) = f.take() {
                out = Some(cb(Value::Str(s)));
            }
        });
        match out {
            Some(res) => res,
            None => match f.take() {
                Some(cb) => cb(Value::Nil),
                None => unreachable!(),
            },
        }
    } else if ctx.is_fn(v) {
        f(Value::Func)
    } else {
        f(Value::Other(ctx.type_name(v)))
    }
}

/// A size prop: points, `"full"`, or a CSS percentage fraction.
#[derive(Clone, Copy)]
pub(crate) enum Size {
    Points(f32),
    Full,
    Frac(f32),
}

/// Parses `w` / `h`: points, `"full"`, or a non-negative percentage string like `"40%"`.
pub(crate) fn parse_size(prop: &str, v: Value<'_>) -> Result<Size, String> {
    match v {
        Value::Num(n) if n.is_finite() => Ok(Size::Points(n as f32)),
        Value::Num(n) => Err(format!("{prop} must be a finite number, got {n}")),
        Value::Str("full") => Ok(Size::Full),
        Value::Str(s) => {
            if let Some(pct) = s.strip_suffix('%')
                && let Ok(n) = pct.parse::<f32>()
                && n.is_finite()
                && n >= 0.0
            {
                return Ok(Size::Frac(n / 100.0));
            }
            Err(format!(
                "{prop} must be a number, \"full\", or a percentage like \"40%\", got {s:?}"
            ))
        }
        other => Err(format!(
            "{prop} must be a number, \"full\", or a percentage like \"40%\", got {}",
            name(other)
        )),
    }
}

pub(crate) fn finite(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() => Ok(n as f32),
        Value::Num(n) => Err(format!("{prop} must be a finite number, got {n}")),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn non_neg(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 0.0 => Ok(n as f32),
        Value::Num(n) => Err(format!(
            "{prop} must be a non-negative finite number, got {n}"
        )),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn positive(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() && n > 0.0 => Ok(n as f32),
        Value::Num(n) => Err(format!("{prop} must be a positive finite number, got {n}")),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn non_neg_int(prop: &str, v: Value<'_>) -> Result<usize, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => {
            Ok(n as usize)
        }
        Value::Num(n) => Err(format!("{prop} must be a non-negative integer, got {n}")),
        other => Err(format!(
            "{prop} must be a non-negative integer, got {}",
            name(other)
        )),
    }
}

pub(crate) fn pos_int(prop: &str, v: Value<'_>) -> Result<usize, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 1.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => {
            Ok(n as usize)
        }
        Value::Num(n) => Err(format!("{prop} must be a positive integer, got {n}")),
        other => Err(format!(
            "{prop} must be a positive integer, got {}",
            name(other)
        )),
    }
}

/// Reads `N` finite numbers from a JS array (`keys` empty) or object by property name.
pub(crate) fn numbers<const N: usize>(
    ctx: &HostCtx<'_>,
    val: Val,
    keys: &[&str],
) -> Result<[Option<f32>; N], String> {
    let mut out = [None; N];
    for (i, slot) in out.iter_mut().enumerate() {
        let item = match keys.get(i) {
            Some(&k) => ctx.obj_get_str(val, k),
            None => ctx.array_get(val, i),
        };
        if let Some(v) = item.filter(|v| !v.is_nullish()) {
            match v.as_f64() {
                Some(n) if n.is_finite() => *slot = Some(n as f32),
                Some(n) => return Err(format!("expected a finite number, got {n}")),
                None => {
                    return Err(format!(
                        "expected a finite number, got {}",
                        ctx.type_name(v)
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// Reads an `{ x, y }` object, falling back to `default` for nullish axes.
pub(crate) fn xy_pair(
    ctx: &HostCtx<'_>,
    val: Val,
    prop: &str,
    default: [f32; 2],
) -> Result<[f32; 2], String> {
    let mut out = default;
    for (i, axis) in ["x", "y"].into_iter().enumerate() {
        match ctx.obj_get_str(val, axis) {
            None => out[i] = default[i],
            Some(v) if v.is_nullish() => out[i] = default[i],
            Some(v) => match v.as_f64() {
                Some(n) if n.is_finite() => out[i] = n as f32,
                Some(n) => return Err(format!("{prop}.{axis} must be a finite number, got {n}")),
                None => {
                    return Err(format!(
                        "{prop}.{axis} must be a finite number, got {}",
                        ctx.type_name(v)
                    ));
                }
            },
        }
    }
    Ok(out)
}

/// Maps a WAI-ARIA role name to the static string `El::set_role` expects.
pub(crate) fn role(s: &str) -> Option<&'static str> {
    Some(match s {
        "none" => "none",
        "group" => "group",
        "region" => "region",
        "button" => "button",
        "link" => "link",
        "switch" => "switch",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "tab" => "tab",
        "tablist" => "tablist",
        "list" => "list",
        "listitem" => "listitem",
        "heading" => "heading",
        "img" => "img",
        "status" => "status",
        "timer" => "timer",
        "alert" => "alert",
        "slider" => "slider",
        "spinbutton" => "spinbutton",
        "textbox" => "textbox",
        "progressbar" => "progressbar",
        "dialog" => "dialog",
        "combobox" => "combobox",
        "tooltip" => "tooltip",
        _ => return None,
    })
}

pub(crate) fn name(v: Value<'_>) -> &'static str {
    match v {
        Value::Nil => "null",
        Value::Bool(_) => "boolean",
        Value::Num(_) => "number",
        Value::Str(_) => "string",
        Value::Func => "function",
        Value::Other(t) => t,
    }
}

/// Parses a font weight name (`"regular"`..`"bold"`) or positive finite numeric weight.
pub(crate) fn weight(weights: [f32; 4], v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Str("regular") => Ok(weights[0]),
        Value::Str("medium") => Ok(weights[1]),
        Value::Str("semibold") => Ok(weights[2]),
        Value::Str("bold") => Ok(weights[3]),
        Value::Num(n) if n.is_finite() && n > 0.0 => Ok(n as f32),
        other => Err(format!(
            "weight must be regular, medium, semibold, bold, or a positive number, got {}",
            name(other)
        )),
    }
}

pub(crate) fn parse_cursor(s: &str) -> Result<rune::Cursor, String> {
    Ok(match s {
        "default" => rune::Cursor::Default,
        "pointer" => rune::Cursor::Pointer,
        "text" => rune::Cursor::Text,
        "grab" => rune::Cursor::Grab,
        "grabbing" => rune::Cursor::Grabbing,
        "not-allowed" => rune::Cursor::NotAllowed,
        "move" => rune::Cursor::Move,
        "all-scroll" => rune::Cursor::AllScroll,
        "col-resize" => rune::Cursor::ResizeColumn,
        "row-resize" => rune::Cursor::ResizeRow,
        "ew-resize" => rune::Cursor::ResizeEw,
        "ns-resize" => rune::Cursor::ResizeNs,
        "nwse-resize" => rune::Cursor::ResizeNwse,
        "nesw-resize" => rune::Cursor::ResizeNesw,
        "n-resize" => rune::Cursor::ResizeN,
        "e-resize" => rune::Cursor::ResizeE,
        "s-resize" => rune::Cursor::ResizeS,
        "w-resize" => rune::Cursor::ResizeW,
        "alias" => rune::Cursor::Alias,
        "copy" => rune::Cursor::Copy,
        "crosshair" => rune::Cursor::Crosshair,
        "cell" => rune::Cursor::Cell,
        "zoom-in" => rune::Cursor::ZoomIn,
        "zoom-out" => rune::Cursor::ZoomOut,
        "wait" => rune::Cursor::Wait,
        other => return Err(format!("unknown cursor {other}")),
    })
}

pub(crate) fn format_num(n: f64) -> String {
    let mut s = String::new();
    push_num(&mut s, n);
    s
}

pub(crate) fn push_num(out: &mut String, n: f64) {
    use std::fmt::Write;
    if n.fract() == 0.0 && n.abs() < 1e15 {
        write!(out, "{}", n as i64).ok();
    } else {
        write!(out, "{n}").ok();
    }
}
