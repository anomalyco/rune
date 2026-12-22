//! `ui.rich(items, props?)`: inline rich text built on `El::spans`, `El::strikes`, and
//! `El::link`.

use std::cell::{Cell, RefCell};

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{Color, El, Link, Span, TextStr};
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::Env;
use super::nodes::{ChildSource, Layers, build_rich, is_props_obj};
use super::props::{self, Atom, Value};
use super::values::{name, positive, weight as parse_weight};

const MAX_PREALLOC_SEGMENTS: usize = 256;
const MAX_SEGMENTS: usize = 100_000;
const _: () = assert!(MAX_SEGMENTS <= u32::MAX as usize);

/// Maximum `String` byte capacity kept warm in `RICH_SCRATCH` after an active trim hook fires.
const ACTIVE_TRIM_CAP: usize = 1_024;
/// Maximum `String` byte capacity kept warm in `RICH_SCRATCH` between calls in steady state.
const MAX_RETAINED_CAP: usize = 4_096;

/// Per-thread scratch buffer for concatenating `ui.rich` segments before building [`TextStr`].
#[derive(Default)]
struct RichScratch {
    content: String,
}

rune_core::tls::thread_local! {
    static RICH_SCRATCH: RefCell<Option<RichScratch>> = const { RefCell::new(None) };
    static RICH_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static RICH_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_content(content: &mut String, max_cap: usize) -> bool {
    content.clear();
    if content.capacity() > max_cap {
        content.shrink_to(max_cap);
    }
    let cap = content.capacity();
    cap > 0 && cap <= max_cap
}

fn park_scratch(scratch: RichScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    RICH_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && RICH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_rich_scratch() {
    let epoch = RICH_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let taken = RICH_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let Some(mut scratch) = taken else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if clear_and_cap_content(&mut scratch.content, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_rich_scratch() {
    RICH_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = RICH_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_rich_scratch);
    register_thread_rest_hook(release_rich_scratch);
}

struct RichScratchGuard {
    scratch: RichScratch,
    rest_epoch: u64,
}

impl Drop for RichScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if RICH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_content(&mut scratch.content, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`RichScratch`] taken from this thread's slot, or a fresh fallback when
/// entered re-entrantly or during TLS teardown.
fn with_rich_scratch<R>(f: impl FnOnce(&mut RichScratch) -> R) -> R {
    if !RICH_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = RICH_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = RICH_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = RichScratchGuard {
        scratch,
        rest_epoch,
    };
    debug_assert!(guard.scratch.content.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

/// Decoded `ui.rich` styling: byte-offset spans, strikes, and links for the element's text.
pub(crate) struct Rich {
    #[cfg(test)]
    #[cfg(feature = "compiler")]
    content: String,
    spans: Vec<Span>,
    /// Bit `idx` is set when `spans[idx]` requested `underline: true` (for `idx < 64`).
    default_underline_mask: u64,
    /// Overflow `spans` indices (`idx >= 64`) that requested `underline: true`; stays unallocated
    /// until a `ui.rich` node contains more than 64 styled spans.
    extra_default_underlines: Vec<u32>,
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

/// Reads the segment source `items` into a [`TextStr`] and [`Rich`] payload.
pub(crate) fn read_segments(
    ctx: &HostCtx<'_>,
    items: ChildSource<'_>,
    env: &Env,
) -> Result<(TextStr, Rich), String> {
    let len = match items {
        ChildSource::None => 0,
        ChildSource::JsArray(arr) => ctx.array_len(arr).unwrap_or(0),
        ChildSource::Slice(slice) => slice.len(),
        ChildSource::Args(args) => args.len(),
    };
    if len == 0 {
        return Ok((TextStr::EMPTY, Rich::empty()));
    }
    if len > MAX_SEGMENTS {
        return Err(too_many_segments_err(len, MAX_SEGMENTS));
    }
    with_rich_scratch(|scratch| {
        let content = &mut scratch.content;
        if len > 1 {
            let want = len.min(MAX_PREALLOC_SEGMENTS) * 16;
            if content.capacity() < want {
                content.reserve(want);
            }
        }
        let mut spans = Vec::new();
        let mut default_underline_mask = 0u64;
        let mut extra_default_underlines = Vec::new();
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
                    content,
                    &mut spans,
                    &mut default_underline_mask,
                    &mut extra_default_underlines,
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
                    props::push_num(content, n);
                    Ok(())
                }
                other => Err(segment_type_error(i, "must be a string, number or object", other)),
            })?;
        }
        let text = TextStr::from(content.as_str());
        let rich = Rich {
            #[cfg(all(test, feature = "compiler"))]
            content: content.as_str().to_owned(),
            spans,
            default_underline_mask,
            extra_default_underlines,
            strikes,
            links,
        };
        Ok((text, rich))
    })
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

#[inline]
fn record_default_underline(
    idx: usize,
    seg_i: usize,
    mask: &mut u64,
    extra: &mut Vec<u32>,
) -> Result<(), String> {
    if idx < u64::BITS as usize {
        *mask |= 1u64 << idx;
        return Ok(());
    }
    extra.push(u32::try_from(idx).map_err(|_| segment_err(seg_i, "too many styled spans"))?);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn read_segment(
    ctx: &HostCtx<'_>,
    seg: Val,
    i: usize,
    remaining: usize,
    env: &Env,
    content: &mut String,
    spans: &mut Vec<Span>,
    default_underline_mask: &mut u64,
    extra_default_underlines: &mut Vec<u32>,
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
            if default_underline {
                record_default_underline(
                    spans.len(),
                    i,
                    default_underline_mask,
                    extra_default_underlines,
                )?;
            }
            if spans.is_empty() {
                spans.reserve(remaining.min(MAX_PREALLOC_SEGMENTS));
            }
            spans.push(span);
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
    #[inline]
    fn empty() -> Self {
        Self {
            #[cfg(all(test, feature = "compiler"))]
            content: String::new(),
            spans: Vec::new(),
            default_underline_mask: 0,
            extra_default_underlines: Vec::new(),
            strikes: Vec::new(),
            links: Vec::new(),
        }
    }

    /// Applies the decoded spans, strikes, and links onto `e`, using `default_color` for any
    /// segment with `underline: true` and no segment `color`.
    pub(crate) fn apply(mut self, e: &mut El, default_color: Color) {
        let mut mask = self.default_underline_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let span = &mut self.spans[idx];
            span.underline = Some(span.color.unwrap_or(default_color));
        }
        for idx in self.extra_default_underlines {
            let span = &mut self.spans[idx as usize];
            span.underline = Some(span.color.unwrap_or(default_color));
        }
        #[cfg(test)]
        #[cfg(feature = "compiler")]
        APPLIED.with(|a| {
            a.borrow_mut().push(AppliedRich {
                content: self.content,
                spans: self.spans.clone(),
                strikes: self.strikes.clone(),
                links: self.links.clone(),
            });
        });
        if !self.spans.is_empty() {
            with(e, |e| e.spans(self.spans));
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
fn rich_scratch_stats() -> Option<(usize, usize)> {
    RICH_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let scratch = slot.as_ref()?;
            Some((scratch.content.len(), scratch.content.capacity()))
        })
        .ok()
        .flatten()
}

#[cfg(test)]
#[cfg(feature = "compiler")]
fn rich_scratch_rest_epoch() -> u64 {
    RICH_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "rich_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "rich_pool_tests.rs"]
mod pool_tests;
