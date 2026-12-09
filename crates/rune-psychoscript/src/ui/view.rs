//! `view.Memo(key, version, build)`, `view.Handler(fn)`, `view.dark`, `view.reducedMotion`,
//! and `ui.each(items, key, version, build)` (0-based).

use std::hash::{Hash, Hasher};

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::El;

use super::nodes::take_node_or_fragment;
use super::props::{self, Value};
use super::{top, wrap_handle};

/// `view.Memo(key, version, build)`: caches the rendered subtree by `(key, version)`.
pub(crate) fn view_memo(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let key_str = match props::read(ctx, args.get(0)).as_ref() {
        Value::Str(s) => s.to_owned(),
        Value::Num(n) => props::format_num(n),
        other => {
            return Err(ctx.error(&format!(
                "view.Memo key must be a string or number, got {}",
                props::name(other)
            )));
        }
    };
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

    let mut failed: Option<String> = None;
    let memo_key = prefixed_id(&prefix, &key_str, event_tag);
    let el = rune::memo::memo_with_hash(memo_key, mix(version, salt), || {
        let id = prefixed_id(&prefix, &key_str, event_tag);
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

    let key_field = ctx.as_str(key_by);
    let ver_field = ctx.as_str(ver_by);
    const MAX_ITEMS: usize = 100_000;
    let len = ctx.array_len(items).unwrap_or(0);
    if len > MAX_ITEMS {
        return Err(ctx.error(&format!("ui.each: too many items ({len}; max {MAX_ITEMS})")));
    }
    let mut handles: Vec<u64> = Vec::with_capacity(len.min(1024));

    for i in 0..len {
        let item = ctx.array_get(items, i).unwrap_or(Val::UNDEFINED);
        let key_val =
            eval_picker(ctx, item, i, key_by, key_field.as_deref()).map_err(|m| ctx.error(&m))?;
        let item_key = match props::read(ctx, key_val).as_ref() {
            Value::Str(s) => s.to_owned(),
            Value::Num(n) => props::format_num(n),
            other => {
                return Err(ctx.error(&format!(
                    "ui.each: item {i}'s key must be a string or a number, got {}",
                    props::name(other)
                )));
            }
        };
        let ver_val =
            eval_picker(ctx, item, i, ver_by, ver_field.as_deref()).map_err(|m| ctx.error(&m))?;
        let version = version_hash(ctx, ver_val)
            .map_err(|e| ctx.error(&format!("ui.each: item {i}: {e}")))?;

        let mut failed: Option<String> = None;
        let memo_id = tag_id(
            format!("{prefix}{surface}:each:{each_seq}:{item_key}"),
            event_tag,
        );
        let id = memo_id.clone();
        let el = rune::memo::memo_with_hash(memo_id, mix(version, salt), || {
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

/// Hashes a memo version value: null/undefined, boolean, number, or string.
pub(crate) fn version_hash(ctx: &HostCtx<'_>, v: Val) -> Result<u64, String> {
    let mut h = rustc_hash::FxHasher::default();
    props::with_value(ctx, v, |val| match val {
        Value::Nil => {
            0u8.hash(&mut h);
            Ok(())
        }
        Value::Bool(b) => {
            (1u8, b).hash(&mut h);
            Ok(())
        }
        Value::Num(n) => {
            (2u8, n.to_bits()).hash(&mut h);
            Ok(())
        }
        Value::Str(s) => {
            (3u8, s).hash(&mut h);
            Ok(())
        }
        other => Err(format!(
            "a memo version must be null, undefined, a boolean, a number or a string, got {}",
            props::name(other)
        )),
    })?;
    Ok(h.finish())
}

pub(crate) fn mix(version: u64, salt: u64) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (version, salt).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_version(version: u64, salt: u64, generation: u64) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (version, salt, generation).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_salt(salt: u64, dark: bool, reduced_motion: bool, event_tag: Option<u64>) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (salt, dark, reduced_motion, event_tag).hash(&mut h);
    h.finish()
}

/// Appends `@<tag>` to a memo ID when `event_tag` is active so rendering the same surface or
/// memo key under two different tags in the same frame never collides in `rune::memo`.
pub(crate) fn tag_id(base: String, event_tag: Option<u64>) -> String {
    match event_tag {
        Some(tag) => format!("{base}@{tag}"),
        None => base,
    }
}

/// Builds `<prefix><name>` (plus `@<tag>` when `event_tag` is active) in a single allocation
/// without `format!` overhead, so rendering the same surface or memo key under two different tags
/// in the same frame never collides in `rune::memo`.
pub(crate) fn prefixed_id(prefix: &str, name: &str, event_tag: Option<u64>) -> String {
    use std::fmt::Write as _;
    let extra = if event_tag.is_some() { 21 } else { 0 };
    let mut out = String::with_capacity(prefix.len() + name.len() + extra);
    out.push_str(prefix);
    out.push_str(name);
    if let Some(tag) = event_tag {
        out.push('@');
        write!(out, "{tag}").ok();
    }
    out
}
