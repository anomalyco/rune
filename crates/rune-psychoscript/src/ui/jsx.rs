//! Two-layer JSX helper (`__rune_jsx_s(tag, style, props, ...children)`) for lowered JSX elements
//! whose static literal attributes were hoisted into a module-level frozen template.
//!
//! Installed from Rust at VM boot (when `@rune/ui` is enabled) so `prelude.js` and its precompiled
//! `.psbc` blobs stay untouched. Untouched native built-ins and lazy [`HostNode`]s dispatch directly
//! to their two-object constructors (`(style, props, ...)`), preserving frozen-template caching,
//! lazy host-node materialization, and post-boot tamper resistance. When host setup touched or
//! replaced `@rune/ui` (or for non-string, unknown, reserved, `virtualList`, or shadowed
//! `text`/`rich` tags), `style` is shallow-cloned (and merged with `props` when present) into a
//! fresh mutable plain object before forwarding to the captured `__rune_jsx` closure.

use std::cell::RefCell;
use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Val};
use crate::handle::JsFn;

use super::host::{HostNode, ui_host};
use super::nodes::{
    MAX_CHILD_NEST_DEPTH, MAX_CHILDREN, is_props_obj, ui_box, ui_col, ui_row, ui_spacer, ui_text,
};
use super::rich::ui_rich;

const BIT_ROW: u8 = 1 << 0;
const BIT_COL: u8 = 1 << 1;
const BIT_BOX: u8 = 1 << 2;
const BIT_SPACER: u8 = 1 << 3;
const BIT_TEXT: u8 = 1 << 4;
const BIT_RICH: u8 = 1 << 5;
const ALL_BUILTINS: u8 = BIT_ROW | BIT_COL | BIT_BOX | BIT_SPACER | BIT_TEXT | BIT_RICH;

#[derive(Clone, Copy)]
enum Target {
    Row,
    Col,
    Box,
    Spacer,
    Text,
    Rich,
    Host(usize, bool),
}

struct State {
    fallback: Option<JsFn>,
    native_builtins: u8,
    nodes: Rc<[HostNode]>,
    resolve_fn: Option<JsFn>,
    resolved: RefCell<Vec<bool>>,
}

/// Creates the `__rune_jsx_s` host function for a VM with `@rune/ui` enabled.
pub(crate) fn install_styled_jsx(
    ctx: &mut HostCtx<'_>,
    jsx_fn: Val,
    host_node_state: Val,
    untouched_ui: bool,
    nodes: &Rc<[HostNode]>,
) -> Val {
    let fallback = JsFn::pin(ctx, jsx_fn);
    let (native_builtins, native_nodes, resolve_fn): (u8, Rc<[HostNode]>, Option<JsFn>) =
        if untouched_ui {
            let mut mask = ALL_BUILTINS;
            for node in nodes.iter() {
                if let Some((bit, _)) = builtin_target(node.name.as_ref()) {
                    mask &= !bit;
                }
            }
            let resolve = if !nodes.is_empty() && !host_node_state.is_nullish() {
                ctx.obj_get_str(host_node_state, "resolve")
                    .and_then(|v| JsFn::pin(ctx, v))
            } else {
                None
            };
            (mask, Rc::clone(nodes), resolve)
        } else {
            (0, Rc::<[HostNode]>::from([]), None)
        };
    let state = State {
        fallback,
        native_builtins,
        nodes: native_nodes,
        resolve_fn,
        resolved: RefCell::new(Vec::new()),
    };
    ctx.new_local_fn("__rune_jsx_s", move |ctx, args| dispatch(ctx, args, &state))
}

fn builtin_target(name: &str) -> Option<(u8, Target)> {
    match name {
        "row" => Some((BIT_ROW, Target::Row)),
        "col" => Some((BIT_COL, Target::Col)),
        "box" => Some((BIT_BOX, Target::Box)),
        "spacer" => Some((BIT_SPACER, Target::Spacer)),
        "text" => Some((BIT_TEXT, Target::Text)),
        "rich" => Some((BIT_RICH, Target::Rich)),
        _ => None,
    }
}

fn lookup(name: &str, state: &State) -> Option<Target> {
    if matches!(name, "h" | "Fragment" | "each" | "hex" | "virtualList") {
        return None;
    }
    if let Some((bit, target)) = builtin_target(name) {
        if state.native_builtins & bit != 0 {
            return Some(target);
        }
        // A `HostNode` shadowing `text` or `rich` still goes through `makeJsx`'s specialized
        // child-coercion branch, so keep it on the fallback path.
        if matches!(target, Target::Text | Target::Rich) {
            return None;
        }
    }
    let idx = state.nodes.iter().rposition(|n| n.name.as_ref() == name)?;
    let is_container = matches!(
        name,
        "box" | "row" | "col" | "scroll" | "spacer" | "divider"
    );
    Some(Target::Host(idx, is_container))
}

fn validate_props(ctx: &mut HostCtx<'_>, v: Val) -> Result<(), Val> {
    if !v.is_nullish() && !is_props_obj(ctx, v) {
        return Err(ctx.type_error("JSX props must be an object, null, or undefined"));
    }
    Ok(())
}

fn dispatch(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, state: &State) -> Result<Val, Val> {
    let tag = args.get(0);
    let style = args.get(1);
    let props_val = args.get(2);
    validate_props(ctx, style)?;
    validate_props(ctx, props_val)?;

    let target = ctx.with_str(tag, |name| lookup(name, state)).flatten();
    let Some(target) = target else {
        return fallback_jsx(ctx, args, tag, style, props_val, state.fallback.as_ref());
    };

    if args.len() <= 3 {
        return match target {
            Target::Row => call_with_props(ctx, None, style, props_val, None, ui_row),
            Target::Col => call_with_props(ctx, None, style, props_val, None, ui_col),
            Target::Box => call_with_props(ctx, None, style, props_val, None, ui_box),
            Target::Spacer => call_with_props(ctx, None, style, props_val, None, ui_spacer),
            Target::Text => {
                let empty = ctx.new_str("");
                call_with_props(ctx, Some(empty), style, props_val, None, ui_text)
            }
            Target::Rich => {
                let empty = ctx.new_array(0);
                call_with_props(ctx, Some(empty), style, props_val, None, ui_rich)
            }
            Target::Host(idx, _) => {
                ensure_host_resolved(ctx, tag, idx, state)?;
                let (buf, n) = pack_args(None, style, props_val, None);
                ui_host(ctx, DirectArgs::new(Val::UNDEFINED, &buf[..n]), idx)
            }
        };
    }

    if matches!(target, Target::Text) && args.len() == 4 && args.get(3).is_str() {
        return call_with_props(ctx, Some(args.get(3)), style, props_val, None, ui_text);
    }

    let flat = flatten_children(ctx, args)?;
    match target {
        Target::Row => call_container(ctx, style, props_val, &flat, ui_row),
        Target::Col => call_container(ctx, style, props_val, &flat, ui_col),
        Target::Box => call_container(ctx, style, props_val, &flat, ui_box),
        Target::Spacer => call_container(ctx, style, props_val, &flat, ui_spacer),
        Target::Text => {
            let label = join_text_children(ctx, &flat)?;
            call_with_props(ctx, Some(label), style, props_val, None, ui_text)
        }
        Target::Rich => {
            let items = ctx.new_array_from(&flat);
            call_with_props(ctx, Some(items), style, props_val, None, ui_rich)
        }
        Target::Host(idx, is_container) => {
            ensure_host_resolved(ctx, tag, idx, state)?;
            let (lead, tail) = if !is_container && !flat.is_empty() && all_text_or_num(&flat) {
                (Some(join_text_children(ctx, &flat)?), None)
            } else {
                (None, (!flat.is_empty()).then(|| ctx.new_array_from(&flat)))
            };
            let (buf, n) = pack_args(lead, style, props_val, tail);
            ui_host(ctx, DirectArgs::new(Val::UNDEFINED, &buf[..n]), idx)
        }
    }
}

fn ensure_host_resolved(
    ctx: &mut HostCtx<'_>,
    tag: Val,
    idx: usize,
    state: &State,
) -> Result<(), Val> {
    let already = state.resolved.borrow().get(idx).copied().unwrap_or(false);
    if already {
        return Ok(());
    }
    if let Some(resolve_fn) = state.resolve_fn.as_ref() {
        let f = resolve_fn.val(ctx);
        ctx.call_fn_val(f, Val::UNDEFINED, &[tag])?;
    }
    let mut resolved = state.resolved.borrow_mut();
    if resolved.len() <= idx {
        resolved.resize(state.nodes.len(), false);
    }
    resolved[idx] = true;
    Ok(())
}

fn call_container(
    ctx: &mut HostCtx<'_>,
    style: Val,
    props_val: Val,
    flat: &[Val],
    f: fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>,
) -> Result<Val, Val> {
    let tail = (!flat.is_empty()).then(|| ctx.new_array_from(flat));
    call_with_props(ctx, None, style, props_val, tail, f)
}

fn pack_args(
    lead: Option<Val>,
    style: Val,
    props_val: Val,
    tail: Option<Val>,
) -> ([Val; 4], usize) {
    let mut buf = [Val::UNDEFINED; 4];
    let mut n = 0;
    if let Some(v) = lead {
        buf[n] = v;
        n += 1;
    }
    if !style.is_nullish() {
        buf[n] = style;
        n += 1;
    }
    if !props_val.is_nullish() {
        buf[n] = props_val;
        n += 1;
    }
    if let Some(v) = tail {
        buf[n] = v;
        n += 1;
    }
    (buf, n)
}

fn call_with_props(
    ctx: &mut HostCtx<'_>,
    lead: Option<Val>,
    style: Val,
    props_val: Val,
    tail: Option<Val>,
    f: fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>,
) -> Result<Val, Val> {
    let (buf, n) = pack_args(lead, style, props_val, tail);
    f(ctx, DirectArgs::new(Val::UNDEFINED, &buf[..n]))
}

enum ChildErr {
    Depth,
    TooMany,
    Thrown(Val),
}

fn flatten_children(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Vec<Val>, Val> {
    let mut flat = Vec::with_capacity(args.len().saturating_sub(3));
    let mut seen = 0usize;
    for i in 3..args.len() {
        if let Err(err) = push_jsx_child(ctx, args.get(i), 0, &mut seen, &mut flat) {
            return Err(match err {
                ChildErr::Depth => ctx.error("children arrays nested too deeply"),
                ChildErr::TooMany => ctx.error(&format!("too many children (max {MAX_CHILDREN})")),
                ChildErr::Thrown(e) => e,
            });
        }
    }
    Ok(flat)
}

fn push_jsx_child(
    ctx: &HostCtx<'_>,
    item: Val,
    depth: usize,
    seen: &mut usize,
    out: &mut Vec<Val>,
) -> Result<(), ChildErr> {
    if item.is_nullish() || item.as_bool().is_some() {
        return Ok(());
    }
    if let Some(len) = ctx.array_len(item) {
        if depth >= MAX_CHILD_NEST_DEPTH {
            return Err(ChildErr::Depth);
        }
        for i in 0..len {
            *seen += 1;
            if *seen > MAX_CHILDREN {
                return Err(ChildErr::TooMany);
            }
            let child = ctx.try_array_get(item, i).map_err(ChildErr::Thrown)?;
            push_jsx_child(ctx, child, depth + 1, seen, out)?;
        }
        return Ok(());
    }
    if out.len() >= MAX_CHILDREN {
        return Err(ChildErr::TooMany);
    }
    out.push(item);
    Ok(())
}

fn all_text_or_num(flat: &[Val]) -> bool {
    flat.iter().all(|c| c.is_str() || c.as_f64().is_some())
}

fn join_text_children(ctx: &mut HostCtx<'_>, flat: &[Val]) -> Result<Val, Val> {
    if flat.is_empty() {
        return Ok(ctx.new_str(""));
    }
    if flat.len() == 1 && flat[0].is_str() {
        return Ok(flat[0]);
    }
    let mut out = String::new();
    for &c in flat {
        if c.as_f64().is_some() {
            // `HostCtx::format_val` delegates numeric values directly to PsychoScript's ECMA-262
            // `num_to_string` without invoking JS (immune to tampered `String` / `Number`).
            out.push_str(&ctx.format_val(c));
        } else if ctx.with_str(c, |s| out.push_str(s)).is_none() {
            let what = ctx.type_name(c);
            return Err(ctx.type_error(&format!(
                "JSX <text> children must be strings or numbers, got {what} (use <rich> for inline styled elements)"
            )));
        }
    }
    Ok(ctx.new_str(&out))
}

fn fallback_jsx(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    tag: Val,
    style: Val,
    props_val: Val,
    fallback: Option<&JsFn>,
) -> Result<Val, Val> {
    let Some(jsx_fn) = fallback else {
        return Err(ctx.type_error("invalid JSX runtime"));
    };
    let merged = if style.is_nullish() {
        props_val
    } else {
        let mut entries: Vec<(String, Val)> = Vec::new();
        ctx.obj_for_each(style, |k, v| entries.push((k.to_owned(), v)));
        if !props_val.is_nullish() {
            ctx.obj_for_each(props_val, |k, v| entries.push((k.to_owned(), v)));
        }
        let obj = ctx.new_object(entries.len());
        for (k, v) in entries {
            ctx.obj_set_str(obj, &k, v);
        }
        obj
    };
    let f = jsx_fn.val(ctx);
    if args.len() <= 3 {
        return ctx.call_fn_val(f, Val::UNDEFINED, &[tag, merged]);
    }
    let mut call_args = Vec::with_capacity(args.len() - 1);
    call_args.push(tag);
    call_args.push(merged);
    for i in 3..args.len() {
        call_args.push(args.get(i));
    }
    ctx.call_fn_val(f, Val::UNDEFINED, &call_args)
}
