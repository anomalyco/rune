//! `ui.rich(items, props?)`: inline rich text built on `El::spans`, `El::strikes`, and
//! `El::link`.

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{Color, El, Link, Span};

use super::Env;
use super::nodes::{ChildSource, Layers, build_rich, is_props_obj};
use super::props::{self, Atom, Value};
use super::values::{name, positive, weight as parse_weight};

/// A styled range waiting for the node's final text colour (for `underline: true`).
struct PendingSpan {
    span: Span,
    default_underline: bool,
}

/// Decoded `ui.rich` styling: byte-offset spans, strikes, and links for the element's text.
pub(crate) struct Rich {
    #[cfg(test)]
    #[cfg(feature = "compiler")]
    content: String,
    spans: Vec<PendingSpan>,
    strikes: Vec<(usize, usize, Option<Color>)>,
    links: Vec<(usize, usize, String)>,
}

/// `ui.rich(items, props?)` or `ui.rich(items, style, props?)`.
pub(crate) fn ui_rich(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let items = args.get(0);
    if !ctx.is_array(items) {
        let what = props::with_value(ctx, items, name);
        return Err(not_a_list_err(ctx, what));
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

const MAX_PREALLOC_SEGMENTS: usize = 256;

/// Reads the segment source `items` into a [`Rich`] payload.
pub(crate) fn read_segments(
    ctx: &HostCtx<'_>,
    items: ChildSource<'_>,
    env: &Env,
) -> Result<(String, Rich), String> {
    const MAX_SEGMENTS: usize = 100_000;
    let len = match items {
        ChildSource::None => 0,
        ChildSource::JsArray(arr) => ctx.array_len(arr).unwrap_or(0),
        ChildSource::Slice(slice) => slice.len(),
        ChildSource::Args(args) => args.len(),
    };
    if len > MAX_SEGMENTS {
        return Err(too_many_segments_err(len, MAX_SEGMENTS));
    }
    let mut content = if len > 1 {
        String::with_capacity(len.min(MAX_PREALLOC_SEGMENTS) * 16)
    } else {
        String::new()
    };
    let mut spans = Vec::new();
    let mut strikes = Vec::new();
    let mut links = Vec::new();
    for i in 0..len {
        let item = match items {
            ChildSource::None => Val::UNDEFINED,
            ChildSource::JsArray(arr) => ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED),
            ChildSource::Slice(slice) => slice[i],
            ChildSource::Args(args) => args.get(i),
        };
        if item.is_nullish() || item.as_bool() == Some(false) {
            continue;
        }
        if ctx.is_plain_object(item) {
            read_segment(
                ctx,
                item,
                i,
                len - i,
                env,
                &mut content,
                &mut spans,
                &mut strikes,
                &mut links,
            )?;
            continue;
        }
        props::with_value(ctx, item, |val| match val {
            Value::Str(s) => {
                content.push_str(s);
                Ok(())
            }
            Value::Num(n) => {
                props::push_num(&mut content, n);
                Ok(())
            }
            other => Err(segment_type_error(i, "must be a string, number or object", other)),
        })?;
    }
    #[cfg(all(test, feature = "compiler"))]
    let rich = Rich {
        content: content.clone(),
        spans,
        strikes,
        links,
    };
    #[cfg(not(all(test, feature = "compiler")))]
    let rich = Rich {
        spans,
        strikes,
        links,
    };
    Ok((content, rich))
}

/// `ui.rich needs a list of segments, got <type>`, built off the call path.
#[cold]
#[inline(never)]
fn not_a_list_err(ctx: &mut HostCtx<'_>, what: &str) -> Val {
    ctx.error(&format!("ui.rich needs a list of segments, got {what}"))
}

/// `ui.rich: too many segments (<len>; max <max>)`, built off the call path.
#[cold]
#[inline(never)]
fn too_many_segments_err(len: usize, max: usize) -> String {
    format!("ui.rich: too many segments ({len}; max {max})")
}

/// `ui.rich: segment <i> <rule>, got <type>`, built off the per-segment hot path.
#[cold]
#[inline(never)]
fn segment_type_error(i: usize, rule: &str, got: Value<'_>) -> String {
    format!("ui.rich: segment {i} {rule}, got {}", name(got))
}

/// `ui.rich: segment <i> <detail>`, built off the per-segment hot path.
#[cold]
#[inline(never)]
fn segment_err(i: usize, detail: &str) -> String {
    format!("ui.rich: segment {i} {detail}")
}

#[allow(clippy::too_many_arguments)]
fn read_segment(
    ctx: &HostCtx<'_>,
    seg: Val,
    i: usize,
    remaining: usize,
    env: &Env,
    content: &mut String,
    spans: &mut Vec<PendingSpan>,
    strikes: &mut Vec<(usize, usize, Option<Color>)>,
    links: &mut Vec<(usize, usize, String)>,
) -> Result<(), String> {
    let saved_len = content.len();
    let mut has_text = false;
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

    ctx.obj_for_each_ui_prop(seg, |atom, key, val| {
        if err.is_some() {
            return;
        }
        let res = props::with_value(ctx, val, |v| match atom {
            Some(Atom::Text) => match v {
                Value::Str(s) => {
                    if has_text {
                        content.truncate(saved_len);
                    }
                    content.push_str(s);
                    has_text = true;
                    Ok(())
                }
                Value::Num(n) => {
                    if has_text {
                        content.truncate(saved_len);
                    }
                    props::push_num(content, n);
                    has_text = true;
                    Ok(())
                }
                other => Err(segment_type_error(i, "text must be a string", other)),
            },
            Some(Atom::Color) => match v {
                Value::Nil => Ok(()),
                Value::Str(s) => env.resolve(s).map(|c| color = Some(c)),
                other => Err(segment_type_error(
                    i,
                    "color must be a color token or ui.hex(...)",
                    other,
                )),
            },
            Some(Atom::Bold) => match v {
                Value::Bool(b) => {
                    bold = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(segment_type_error(i, "bold must be a boolean", other)),
            },
            Some(Atom::Weight) => match v {
                Value::Nil => Ok(()),
                other => parse_weight(env.weights, other)
                    .map(|w| weight = Some(w))
                    .map_err(|e| segment_err(i, &e)),
            },
            Some(Atom::Italic) => match v {
                Value::Bool(b) => {
                    italic = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(segment_type_error(i, "italic must be a boolean", other)),
            },
            Some(Atom::Mono) => match v {
                Value::Bool(b) => {
                    mono = b;
                    Ok(())
                }
                Value::Nil => Ok(()),
                other => Err(segment_type_error(i, "mono must be a boolean", other)),
            },
            Some(Atom::Size) => match v {
                Value::Nil => Ok(()),
                other => positive("size", other)
                    .map(|n| size = Some(n))
                    .map_err(|e| segment_err(i, &e)),
            },
            Some(Atom::Underline) => match v {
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
                other => Err(segment_type_error(i, "underline must be a boolean or color", other)),
            },
            Some(Atom::Strike) => match v {
                Value::Bool(true) => {
                    strike = Some(None);
                    Ok(())
                }
                Value::Bool(false) | Value::Nil => Ok(()),
                Value::Str(s) => env.resolve(s).map(|c| strike = Some(Some(c))),
                other => Err(segment_type_error(i, "strike must be a boolean or color", other)),
            },
            Some(Atom::Href) => match v {
                Value::Nil => Ok(()),
                Value::Str(s) if !s.is_empty() => {
                    href = Some(s.to_owned());
                    Ok(())
                }
                Value::Str(_) => Err(segment_err(i, "href must be a non-empty string")),
                other => Err(segment_type_error(i, "href must be a string", other)),
            },
            _ => super::unknown_prop(env, Some("rich"), key),
        });
        if let Err(e) = res {
            err = Some(e);
        }
    });

    if let Some(e) = err {
        content.truncate(saved_len);
        return Err(e);
    }
    if !has_text {
        return Err(segment_err(i, "needs a text string"));
    }

    let start = saved_len;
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
            if spans.is_empty() {
                spans.reserve(remaining.min(MAX_PREALLOC_SEGMENTS));
            }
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
        #[cfg(feature = "compiler")]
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
#[cfg(feature = "compiler")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppliedRich {
    pub(crate) content: String,
    pub(crate) spans: Vec<Span>,
    pub(crate) strikes: Vec<(usize, usize, Option<Color>)>,
    pub(crate) links: Vec<(usize, usize, String)>,
}

#[cfg(test)]
#[cfg(feature = "compiler")]
thread_local! {
    /// Every `ui.rich` node applied on this thread, for tests: Rune has no public read of a text
    /// element's spans, strikes, or links.
    pub(crate) static APPLIED: std::cell::RefCell<Vec<AppliedRich>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "rich_tests.rs"]
mod tests;
