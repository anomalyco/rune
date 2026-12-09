//! `view.Memo(key, version, build)`, `view.Handler(fn)`, `view.dark`, `view.reducedMotion`,
//! and `ui.each(items, key, version, build)` (0-based).

use std::hash::{Hash, Hasher};

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::El;

use super::nodes::take_node_or_fragment;
use super::props::{self, Value};
use super::{top, wrap_handle};

/// Maximum nesting depth for array memo version keys (also stops cyclic JS arrays).
const MAX_VERSION_DEPTH: usize = 8;
/// Maximum total elements visited across one memo version key (guards sparse or DAG arrays).
const MAX_VERSION_ITEMS: usize = 4096;

/// `view.Memo(key, version, build)`: caches the rendered subtree by `(key, version)`.
pub(crate) fn view_memo(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let key_val = args.get(0);
    if !key_val.is_str() && key_val.as_f64().is_none() {
        let what = props::with_value(ctx, key_val, props::name);
        return Err(ctx.error(&format!(
            "view.Memo key must be a string or number, got {what}"
        )));
    }
    let version = version_hash(ctx, args.get(1)).map_err(|m| ctx.error(&m))?;
    let build_fn = args.get(2);
    if !ctx.is_fn(build_fn) {
        return Err(ctx.error("view.Memo needs a build function"));
    }
    let Some((salt, prefix, event_tag)) = top(|f| {
        (
            mix_salt(
                f.env.salt,
                f.env.dark,
                f.env.reduced_motion,
                f.env.event_tag,
            ),
            f.env.prefix.clone(),
            f.env.event_tag,
        )
    }) else {
        return Err(ctx.error("view.Memo can only be called while rendering"));
    };

    let memo_key = prefixed_val_id(ctx, key_val, &prefix, event_tag).map_err(|what| {
        ctx.error(&format!(
            "view.Memo key must be a string or number, got {what}"
        ))
    })?;
    let mut failed: Option<String> = None;
    let el = rune::memo::memo_with_hash(memo_key, mix(version, salt), || {
        // `key_val` is `args.get(0)` (rooted on the JS call stack) and read before invoking JS.
        let id = prefixed_val_id(ctx, key_val, &prefix, event_tag).unwrap_or_default();
        build_el(ctx, build_fn, &[], &mut failed, "view.Memo build").key(id)
    });
    if let Some(message) = failed {
        top(|f| f.env.memo_failed.set(true));
        drop(el);
        return Err(ctx.error(&message));
    }
    let handle = top(|f| f.put(el))
        .ok_or_else(|| ctx.error("view.Memo can only be called while rendering"))?
        .map_err(|m| ctx.error(&m))?;
    Ok(wrap_handle(ctx, handle))
}

/// `view.Handler(fn)`: identity helper for symmetry with hosts that wrap handlers.
pub(crate) fn view_handler(_ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    Ok(args.get(0))
}

/// `ui.each(items, key, version, build)`: per-item memoized list builder (0-based index).
pub(crate) fn ui_each(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let items = args.get(0);
    let key_by = args.get(1);
    let ver_by = args.get(2);
    let build_fn = args.get(3);
    let valid_pick = |ctx: &HostCtx<'_>, v: Val| v.is_str() || ctx.is_fn(v);
    if !ctx.is_array(items)
        || !valid_pick(ctx, key_by)
        || !valid_pick(ctx, ver_by)
        || !ctx.is_fn(build_fn)
    {
        return Err(ctx.error(
            "ui.each needs items (array), a key and a version (field names or functions) and a build function",
        ));
    }
    let Some((salt, prefix, surface, each_seq, event_tag)) = top(|f| {
        let seq = f.env.each_seq.get();
        f.env.each_seq.set(seq.wrapping_add(1));
        (
            mix_salt(
                f.env.salt,
                f.env.dark,
                f.env.reduced_motion,
                f.env.event_tag,
            ),
            f.env.prefix.clone(),
            f.env.surface.clone(),
            seq,
            f.env.event_tag,
        )
    }) else {
        return Err(ctx.error("ui.each can only be called while rendering"));
    };

    const MAX_ITEMS: usize = 100_000;
    let len = ctx.array_len(items).unwrap_or(0);
    if len > MAX_ITEMS {
        return Err(ctx.error(&format!("ui.each: too many items ({len}; max {MAX_ITEMS})")));
    }
    if len == 0 {
        return Ok(ctx.new_array_from(&[]));
    }
    let key_field = ctx.as_str(key_by);
    let ver_field = ctx.as_str(ver_by);
    let each_prefix = format!("{prefix}{surface}:each:{each_seq}:");
    let mut id_buf = String::with_capacity(each_prefix.len() + 32);
    let mut handles: Vec<u64> = Vec::with_capacity(len.min(1024));

    for i in 0..len {
        let item = ctx.array_get(items, i).unwrap_or(Val::UNDEFINED);
        let key_val =
            eval_picker(ctx, item, i, key_by, key_field.as_deref()).map_err(|m| ctx.error(&m))?;
        write_prefixed_val_id(&mut id_buf, ctx, key_val, &each_prefix, event_tag).map_err(
            |what| {
                ctx.error(&format!(
                    "ui.each: item {i}'s key must be a string or a number, got {what}"
                ))
            },
        )?;
        let ver_val =
            eval_picker(ctx, item, i, ver_by, ver_field.as_deref()).map_err(|m| ctx.error(&m))?;
        let version = version_hash(ctx, ver_val)
            .map_err(|e| ctx.error(&format!("ui.each: item {i}: {e}")))?;

        let mut failed: Option<String> = None;
        let el = rune::memo::memo_with_hash(id_buf.as_str(), mix(version, salt), || {
            let id = String::from(id_buf.as_str());
            build_el(
                ctx,
                build_fn,
                &[item, Val::from(i)],
                &mut failed,
                "ui.each build",
            )
            .key(id)
        });
        if let Some(message) = failed {
            top(|f| f.env.memo_failed.set(true));
            return Err(ctx.error(&message));
        }
        let handle = top(|f| f.put(el))
            .ok_or_else(|| ctx.error("ui.each can only be called while rendering"))?
            .map_err(|m| ctx.error(&m))?;
        handles.push(handle);
    }
    let out: Vec<Val> = handles.into_iter().map(|h| wrap_handle(ctx, h)).collect();
    Ok(ctx.new_array_from(&out))
}

fn eval_picker(
    ctx: &mut HostCtx<'_>,
    item: Val,
    i: usize,
    picker: Val,
    field_name: Option<&str>,
) -> Result<Val, String> {
    if let Some(name) = field_name {
        if !ctx.is_object(item) {
            return Err(format!(
                "ui.each: item {i} is a {}, not an object with fields",
                ctx.type_name(item)
            ));
        }
        return Ok(ctx.obj_get_str(item, name).unwrap_or(Val::UNDEFINED));
    }
    ctx.call_fn_val(picker, Val::UNDEFINED, &[item, Val::from(i)])
        .map_err(|e| ctx.format_val(e))
}

fn build_el(
    ctx: &mut HostCtx<'_>,
    build_fn: Val,
    call_args: &[Val],
    failed: &mut Option<String>,
    what: &str,
) -> El {
    match ctx.call_fn_val(build_fn, Val::UNDEFINED, call_args) {
        Err(e) => {
            *failed = Some(ctx.format_val(e));
            rune::el()
        }
        Ok(out) => match take_node_or_fragment(ctx, out, what) {
            Ok(el) => el,
            Err(message) => {
                *failed = Some(message);
                rune::el()
            }
        },
    }
}

/// Canonical IEEE-754 bit pattern so `-0.0` hashes identically to `+0.0` (matching JS `===`)
/// and any `NaN` payload hashes consistently across frames.
#[inline]
fn canonical_f64_bits(n: f64) -> u64 {
    if n == 0.0 {
        0.0_f64.to_bits()
    } else if n.is_nan() {
        f64::NAN.to_bits()
    } else {
        n.to_bits()
    }
}

/// Hashes a memo version value: null/undefined, boolean, number, string, or nested JS arrays
/// thereof (up to [`MAX_VERSION_DEPTH`] nesting levels and [`MAX_VERSION_ITEMS`] total elements).
///
/// Every value kind uses a distinct domain-separation tag and length prefix for strings and
/// arrays so `[1, 23] != [12, 3]`, `"12" != 12`, `[1, "a"] != "1:a"`, and `["ab", "c"] != ["a", "bc"]`.
pub(crate) fn version_hash(ctx: &HostCtx<'_>, v: Val) -> Result<u64, String> {
    let mut h = rustc_hash::FxHasher::default();
    let mut budget = MAX_VERSION_ITEMS;
    hash_version(ctx, v, 0, &mut budget, &mut h)?;
    Ok(h.finish())
}

fn hash_version(
    ctx: &HostCtx<'_>,
    v: Val,
    depth: usize,
    budget: &mut usize,
    h: &mut rustc_hash::FxHasher,
) -> Result<(), String> {
    if ctx.is_array(v) {
        if depth >= MAX_VERSION_DEPTH {
            return Err(format!(
                "a memo version array exceeds max nesting depth ({MAX_VERSION_DEPTH})"
            ));
        }
        let len = ctx.array_len(v).unwrap_or(0);
        if len > *budget {
            return Err(format!(
                "a memo version array exceeds max element budget ({MAX_VERSION_ITEMS})"
            ));
        }
        *budget -= len;
        (4u8, len).hash(h);
        for i in 0..len {
            let item = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
            hash_version(ctx, item, depth + 1, budget, h)?;
        }
        0xFEu8.hash(h);
        return Ok(());
    }
    props::with_value(ctx, v, |val| match val {
        Value::Nil => {
            0u8.hash(h);
            Ok(())
        }
        Value::Bool(b) => {
            (1u8, b).hash(h);
            Ok(())
        }
        Value::Num(n) => {
            (2u8, canonical_f64_bits(n)).hash(h);
            Ok(())
        }
        Value::Str(s) => {
            (3u8, s.len()).hash(h);
            h.write(s.as_bytes());
            Ok(())
        }
        other => Err(format!(
            "a memo version must be null, undefined, a boolean, a number, a string, or an array of them, got {}",
            props::name(other)
        )),
    })
}

pub(crate) fn mix(version: u64, salt: u64) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (version, salt).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_salt(salt: u64, dark: bool, reduced_motion: bool, event_tag: Option<u64>) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (salt, dark, reduced_motion, event_tag).hash(&mut h);
    h.finish()
}

/// Builds `<prefix><name>` (plus `@<tag>` when `event_tag` is active) in a single allocation
/// without `format!` overhead, so rendering the same surface or memo key under two different tags
/// in the same frame never collides in `rune::memo`.
pub(crate) fn prefixed_id(prefix: &str, name: &str, event_tag: Option<u64>) -> String {
    let extra = if event_tag.is_some() { 21 } else { 0 };
    let mut out = String::with_capacity(prefix.len() + name.len() + extra);
    out.push_str(prefix);
    out.push_str(name);
    append_event_tag(&mut out, event_tag);
    out
}

/// Builds `<prefix><key>` (plus optional `@<tag>`) directly from a borrowed JS string or number
/// in a single allocation, without intermediate `String` copies.
fn prefixed_val_id(
    ctx: &HostCtx<'_>,
    key_val: Val,
    prefix: &str,
    event_tag: Option<u64>,
) -> Result<String, &'static str> {
    props::with_value(ctx, key_val, |val| match val {
        Value::Str(s) => Ok(prefixed_id(prefix, s, event_tag)),
        Value::Num(n) => {
            let extra = if event_tag.is_some() { 21 } else { 0 };
            let mut out = String::with_capacity(prefix.len() + 24 + extra);
            out.push_str(prefix);
            props::push_num(&mut out, n);
            append_event_tag(&mut out, event_tag);
            Ok(out)
        }
        other => Err(props::name(other)),
    })
}

/// Writes `<prefix><key>` (plus optional `@<tag>`) into a reusable scratch buffer from a borrowed
/// JS string or number.
fn write_prefixed_val_id(
    out: &mut String,
    ctx: &HostCtx<'_>,
    key_val: Val,
    prefix: &str,
    event_tag: Option<u64>,
) -> Result<(), &'static str> {
    props::with_value(ctx, key_val, |val| match val {
        Value::Str(s) => {
            out.clear();
            out.push_str(prefix);
            out.push_str(s);
            append_event_tag(out, event_tag);
            Ok(())
        }
        Value::Num(n) => {
            out.clear();
            out.push_str(prefix);
            props::push_num(out, n);
            append_event_tag(out, event_tag);
            Ok(())
        }
        other => Err(props::name(other)),
    })
}

#[inline]
fn append_event_tag(out: &mut String, event_tag: Option<u64>) {
    use std::fmt::Write as _;
    if let Some(tag) = event_tag {
        out.push('@');
        write!(out, "{tag}").ok();
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
