//! `ui.rich(items, props?)`: inline rich text built on `El::spans`, `El::strikes`, and
//! `El::link`.

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{Color, El, Link, Span};

use super::Env;
use super::nodes::{Layers, build_rich, is_props_obj};
use super::props::{self, Value};
use super::values::{format_num, name, positive, weight as parse_weight};

/// A styled range waiting for the node's final text colour (for `underline: true`).
struct PendingSpan {
    span: Span,
    default_underline: bool,
}

/// Decoded `ui.rich` styling: byte-offset spans, strikes, and links for the element's text.
pub(crate) struct Rich {
    #[cfg(test)]
    content: String,
    spans: Vec<PendingSpan>,
    strikes: Vec<(usize, usize, Option<Color>)>,
    links: Vec<(usize, usize, String)>,
}

/// `ui.rich(items, props?)` or `ui.rich(items, style, props?)`.
pub(crate) fn ui_rich(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let items = args.get(0);
    if !ctx.is_array(items) {
        let owned = props::read(ctx, items);
        let what = name(owned.as_ref());
        return Err(ctx.error(&format!("ui.rich needs a list of segments, got {what}")));
    }
    let a1 = args.get(1);
    let a2 = args.get(2);
    let layers = match (is_props_obj(ctx, a1), is_props_obj(ctx, a2)) {
        (true, true) => Layers {
            style: Some(a1),
            props: Some(a2),
        },
        (true, false) => Layers::one(a1),
        (false, true) if a1.is_nullish() => Layers::one(a2),
        _ => Layers::NONE,
    };
    build_rich(ctx, items, layers).map_err(|msg| ctx.error(&msg))
}

/// Reads the segment array `arr` into a [`Rich`] payload.
pub(crate) fn read_segments(
    ctx: &HostCtx<'_>,
    arr: Val,
    env: &Env,
) -> Result<(String, Rich), String> {
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut strikes = Vec::new();
    let mut links = Vec::new();
    const MAX_SEGMENTS: usize = 100_000;
    let len = ctx.array_len(arr).unwrap_or(0);
    if len > MAX_SEGMENTS {
        return Err(format!(
            "ui.rich: too many segments ({len}; max {MAX_SEGMENTS})"
        ));
    }
    for i in 0..len {
        let item = ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED);
        if item.is_nullish() || item.as_bool() == Some(false) {
            continue;
        }
        if ctx.is_plain_object(item) {
            read_segment(
                ctx,
                item,
                i,
                env,
                &mut content,
                &mut spans,
                &mut strikes,
                &mut links,
            )?;
            continue;
        }
        match props::read(ctx, item).as_ref() {
            Value::Str(s) => content.push_str(s),
            Value::Num(n) => props::push_num(&mut content, n),
            other => {
                return Err(format!(
                    "ui.rich: segment {i} must be a string, number or object, got {}",
                    name(other)
                ));
            }
        }
    }
    #[cfg(test)]
    let rich = Rich {
        content: content.clone(),
        spans,
        strikes,
        links,
    };
    #[cfg(not(test))]
    let rich = Rich {
        spans,
        strikes,
        links,
    };
    Ok((content, rich))
}

#[allow(clippy::too_many_arguments)]
fn read_segment(
    ctx: &HostCtx<'_>,
    seg: Val,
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
    let mut err: Option<String> = None;

    ctx.obj_for_each(seg, |key, val| {
        if err.is_some() {
            return;
        }
        let owned = props::read(ctx, val);
        let v = owned.as_ref();
        let res = match key {
            "text" => match v {
                Value::Str(s) => {
                    text = Some(s.to_owned());
                    Ok(())
                }
                Value::Num(n) => {
                    text = Some(format_num(n));
                    Ok(())
                }
                other => Err(format!(
                    "ui.rich: segment {i} text must be a string, got {}",
                    name(other)
                )),
            },
            "color" => match v {
                Value::Nil => Ok(()),
                Value::Str(s) => env.resolve(s).map(|c| color = Some(c)),
                other => Err(format!(
                    "ui.rich: segment {i} color must be a color token or ui.hex(...), got {}",
                    name(other)
                )),
            },
            "bold" => match v {
                Value::Bool(b) => {
                    bold = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(format!(
                    "ui.rich: segment {i} bold must be a boolean, got {}",
                    name(other)
                )),
            },
            "weight" => match v {
                Value::Nil => Ok(()),
                other => parse_weight(env.weights, other)
                    .map(|w| weight = Some(w))
                    .map_err(|e| format!("ui.rich: segment {i} {e}")),
            },
            "italic" => match v {
                Value::Bool(b) => {
                    italic = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(format!(
                    "ui.rich: segment {i} italic must be a boolean, got {}",
                    name(other)
                )),
            },
            "mono" => match v {
                Value::Bool(b) => {
                    mono = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(format!(
                    "ui.rich: segment {i} mono must be a boolean, got {}",
                    name(other)
                )),
            },
            "size" => match v {
                Value::Nil => Ok(()),
                other => positive("size", other)
                    .map(|n| size = Some(n))
                    .map_err(|e| format!("ui.rich: segment {i} {e}")),
            },
            "underline" => match v {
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
                other => Err(format!(
                    "ui.rich: segment {i} underline must be a boolean or color, got {}",
                    name(other)
                )),
            },
            "strike" => match v {
                Value::Bool(true) => {
                    strike = Some(None);
                    Ok(())
                }
                Value::Bool(false) | Value::Nil => Ok(()),
                Value::Str(s) => env.resolve(s).map(|c| strike = Some(Some(c))),
                other => Err(format!(
                    "ui.rich: segment {i} strike must be a boolean or color, got {}",
                    name(other)
                )),
            },
            "href" => match v {
                Value::Nil => Ok(()),
                Value::Str(s) if !s.is_empty() => {
                    href = Some(s.to_owned());
                    Ok(())
                }
                Value::Str(_) => Err(format!(
                    "ui.rich: segment {i} href must be a non-empty string"
                )),
                other => Err(format!(
                    "ui.rich: segment {i} href must be a string, got {}",
                    name(other)
                )),
            },
            unknown => super::unknown_prop(env, Some("rich"), unknown),
        };
        if let Err(e) = res {
            err = Some(e);
        }
    });

    if let Some(e) = err {
        return Err(e);
    }

    let seg_text = text.ok_or_else(|| format!("ui.rich: segment {i} needs a text string"))?;
    let start = content.len();
    content.push_str(&seg_text);
    let end = content.len();
    if start < end {
        let final_weight = weight.or(bold.then_some(env.weights[3]));
        if color.is_some()
            || final_weight.is_some()
            || italic
            || mono
            || size.is_some()
            || underline.is_some()
            || default_underline
        {
            let mut span = Span::new(start, end);
            span.color = color;
            span.weight = final_weight;
            span.italic = italic;
            span.mono = mono;
            span.size = size;
            span.underline = underline;
            spans.push(PendingSpan {
                span,
                default_underline,
            });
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
    /// Applies the decoded spans, strikes, and links onto `e`, using `default_color` for any
    /// segment with `underline: true` and no segment `color`.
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
            with(e, |e| {
                e.link(Link::new(start..end, href.clone()).href(href))
            });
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
    /// element's spans, strikes, or links.
    pub(crate) static APPLIED: std::cell::RefCell<Vec<AppliedRich>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
#[path = "rich_tests.rs"]
mod tests;
