//! `ui.rich(items, props?)`: inline rich text built on `El::spans`, `El::strikes` and
//! `El::link`.

#![allow(unsafe_code)]

use std::os::raw::c_int;

use mlua::ffi;
use rune::{Color, El, Link, Span};

use super::Env;
use super::nodes::{Layers, build_rich};
use super::props::{self, Value};
use super::values::{format_num, name, positive, weight as parse_weight};

/// A styled range waiting for the node's final text colour (for `underline = true`).
struct PendingSpan {
    span: Span,
    default_underline: bool,
}

/// Decoded `ui.rich` styling: byte-offset spans, strikes and links for the element's text.
pub(crate) struct Rich {
    #[cfg(test)]
    content: String,
    spans: Vec<PendingSpan>,
    strikes: Vec<(usize, usize, Option<Color>)>,
    links: Vec<(usize, usize, String)>,
}

/// `ui.rich(items, props?)` or `ui.rich(items, style, props?)`.
pub(crate) unsafe extern "C-unwind" fn ui_rich(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: reads arguments on this C function's stack.
    unsafe {
        if ffi::lua_type(state, 1) != ffi::LUA_TTABLE {
            let what = name(props::read(state, 1));
            return super::guard(state, || Err(format!("ui.rich needs a list of segments, got {what}")));
        }
        let layers = match (ffi::lua_type(state, 2), ffi::lua_type(state, 3)) {
            (ffi::LUA_TTABLE, ffi::LUA_TTABLE) => Layers { style: 2, props: 3 },
            (ffi::LUA_TTABLE, _) => Layers::one(2),
            (ffi::LUA_TNIL, ffi::LUA_TTABLE) => Layers::one(3),
            _ => Layers::NONE,
        };
        super::guard(state, || build_rich(state, 1, layers))
    }
}

/// Reads the segment array at stack slot `idx` into a [`Rich`] payload.
pub(crate) unsafe fn read_segments(state: *mut ffi::lua_State, idx: c_int, env: &Env) -> Result<(String, Rich), String> {
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut strikes = Vec::new();
    let mut links = Vec::new();
    // SAFETY: `idx` is a table on `state`'s stack; every pushed item is popped before continuing.
    unsafe {
        let idx = ffi::lua_absindex(state, idx);
        let len = ffi::lua_objlen(state, idx);
        for i in 1..=len {
            let kind = ffi::lua_rawgeti(state, idx, i as ffi::lua_Integer);
            let res = match kind {
                ffi::LUA_TNIL => Ok(()),
                ffi::LUA_TBOOLEAN if ffi::lua_toboolean(state, -1) == 0 => Ok(()),
                ffi::LUA_TSTRING => {
                    if let Value::Str(s) = props::read(state, -1) {
                        content.push_str(s);
                    }
                    Ok(())
                }
                ffi::LUA_TNUMBER => {
                    if let Value::Num(n) = props::read(state, -1) {
                        props::push_num(&mut content, n);
                    }
                    Ok(())
                }
                ffi::LUA_TTABLE => read_segment(state, -1, i, env, &mut content, &mut spans, &mut strikes, &mut links),
                _ => {
                    let what = name(props::read(state, -1));
                    Err(format!("ui.rich: segment {i} must be a string, number or table, got {what}"))
                }
            };
            ffi::lua_settop(state, -2);
            res?;
        }
    }
    #[cfg(test)]
    let rich = Rich { content: content.clone(), spans, strikes, links };
    #[cfg(not(test))]
    let rich = Rich { spans, strikes, links };
    Ok((content, rich))
}

#[allow(clippy::too_many_arguments)]
unsafe fn read_segment(
    state: *mut ffi::lua_State,
    idx: c_int,
    i: usize,
    env: &Env,
    content: &mut String,
    spans: &mut Vec<PendingSpan>,
    strikes: &mut Vec<(usize, usize, Option<Color>)>,
    links: &mut Vec<(usize, usize, String)>,
) -> Result<(), String> {
    let mut text: Option<String> = None;
    let mut color: Option<Color> = None;
    let mut bold = false;
    let mut weight: Option<f32> = None;
    let mut italic = false;
    let mut mono = false;
    let mut size: Option<f32> = None;
    let mut underline: Option<Color> = None;
    let mut default_underline = false;
    let mut strike: Option<Option<Color>> = None;
    let mut href: Option<String> = None;

    // SAFETY: `idx` is a table; `lua_rawiter` pushes key and value, popped each step.
    unsafe {
        let seg = ffi::lua_absindex(state, idx);
        let mut iter = 0;
        while {
            iter = ffi::lua_rawiter(state, seg, iter);
            iter >= 0
        } {
            let key = match props::read(state, -2) {
                Value::Str(k) => Ok(k),
                _ => Err("(non-string key)"),
            };
            let v = props::read(state, -1);
            let res = match key {
                Ok("text") => match v {
                    Value::Str(s) => {
                        text = Some(s.to_owned());
                        Ok(())
                    }
                    Value::Num(n) => {
                        text = Some(format_num(n));
                        Ok(())
                    }
                    other => Err(format!("ui.rich: segment {i} text must be a string, got {}", name(other))),
                },
                Ok("color") => match v {
                    Value::Nil => Ok(()),
                    Value::Str(s) => env.resolve(s).map(|c| color = Some(c)),
                    other => Err(format!("ui.rich: segment {i} color must be a color token or ui.hex(...), got {}", name(other))),
                },
                Ok("bold") => match v {
                    Value::Bool(b) => {
                        bold = b;
                        Ok(())
                    }
                    Value::Nil => Ok(()),
                    other => Err(format!("ui.rich: segment {i} bold must be a boolean, got {}", name(other))),
                },
                Ok("weight") => match v {
                    Value::Nil => Ok(()),
                    other => parse_weight(env.weights, other)
                        .map(|w| weight = Some(w))
                        .map_err(|e| format!("ui.rich: segment {i} {e}")),
                },
                Ok("italic") => match v {
                    Value::Bool(b) => {
                        italic = b;
                        Ok(())
                    }
                    Value::Nil => Ok(()),
                    other => Err(format!("ui.rich: segment {i} italic must be a boolean, got {}", name(other))),
                },
                Ok("mono") => match v {
                    Value::Bool(b) => {
                        mono = b;
                        Ok(())
                    }
                    Value::Nil => Ok(()),
                    other => Err(format!("ui.rich: segment {i} mono must be a boolean, got {}", name(other))),
                },
                Ok("size") => match v {
                    Value::Nil => Ok(()),
                    other => positive("size", other)
                        .map(|n| size = Some(n))
                        .map_err(|e| format!("ui.rich: segment {i} {e}")),
                },
                Ok("underline") => match v {
                    Value::Bool(true) => {
                        default_underline = true;
                        underline = None;
                        Ok(())
                    }
                    Value::Bool(false) | Value::Nil => Ok(()),
                    Value::Str(s) => env.resolve(s).map(|c| {
                        underline = Some(c);
                        default_underline = false;
                    }),
                    other => Err(format!("ui.rich: segment {i} underline must be a boolean or color, got {}", name(other))),
                },
                Ok("strike") => match v {
                    Value::Bool(true) => {
                        strike = Some(None);
                        Ok(())
                    }
                    Value::Bool(false) | Value::Nil => Ok(()),
                    Value::Str(s) => env.resolve(s).map(|c| strike = Some(Some(c))),
                    other => Err(format!("ui.rich: segment {i} strike must be a boolean or color, got {}", name(other))),
                },
                Ok("href") => match v {
                    Value::Nil => Ok(()),
                    Value::Str(s) if !s.is_empty() => {
                        href = Some(s.to_owned());
                        Ok(())
                    }
                    Value::Str(_) => Err(format!("ui.rich: segment {i} href must be a non-empty string")),
                    other => Err(format!("ui.rich: segment {i} href must be a string, got {}", name(other))),
                },
                Ok(unknown) | Err(unknown) => super::unknown_prop(env, Some("rich"), unknown),
            };
            ffi::lua_settop(state, -3);
            res?;
        }
    }

    let seg_text = text.ok_or_else(|| format!("ui.rich: segment {i} needs a text string"))?;
    let start = content.len();
    content.push_str(&seg_text);
    let end = content.len();
    if start < end {
        let final_weight = weight.or(bold.then_some(env.weights[3]));
        if color.is_some() || final_weight.is_some() || italic || mono || size.is_some() || underline.is_some() || default_underline {
            let mut span = Span::new(start, end);
            span.color = color;
            span.weight = final_weight;
            span.italic = italic;
            span.mono = mono;
            span.size = size;
            span.underline = underline;
            spans.push(PendingSpan { span, default_underline });
        }
        if let Some(strike_color) = strike {
            strikes.push((start, end, strike_color));
        }
        if let Some(url) = href {
            links.push((start, end, url));
        }
    }
    Ok(())
}

impl Rich {
    /// Applies the decoded spans, strikes and links onto `e`, using `default_color` for any
    /// segment with `underline = true` and no segment `color`.
    pub(crate) fn apply(self, e: &mut El, default_color: Color) {
        let spans: Vec<Span> = self
            .spans
            .into_iter()
            .map(|mut p| {
                if p.default_underline {
                    p.span.underline = Some(p.span.color.unwrap_or(default_color));
                }
                p.span
            })
            .collect();
        #[cfg(test)]
        APPLIED.with(|a| {
            a.borrow_mut().push(AppliedRich {
                content: self.content,
                spans: spans.clone(),
                strikes: self.strikes.clone(),
                links: self.links.clone(),
            });
        });
        if !spans.is_empty() {
            with(e, |e| e.spans(spans));
        }
        if !self.strikes.is_empty() {
            with(e, |e| e.strikes(self.strikes));
        }
        for (start, end, href) in self.links {
            with(e, |e| e.link(Link::new(start..end, href.clone()).href(href)));
        }
    }
}

fn with(e: &mut El, f: impl FnOnce(El) -> El) {
    let taken = std::mem::replace(e, rune::el());
    *e = f(taken);
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppliedRich {
    pub(crate) content: String,
    pub(crate) spans: Vec<Span>,
    pub(crate) strikes: Vec<(usize, usize, Option<Color>)>,
    pub(crate) links: Vec<(usize, usize, String)>,
}

#[cfg(test)]
thread_local! {
    /// Every `ui.rich` node applied on this thread, for tests: Rune has no public read of a text
    /// element's spans, strikes or links.
    pub(crate) static APPLIED: std::cell::RefCell<Vec<AppliedRich>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
#[path = "rich_tests.rs"]
mod tests;
