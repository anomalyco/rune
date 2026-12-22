//! Built-in `@rune/ui` constructors (`box`, `row`, `col`, `spacer`, `text`, `hex`) and children decoding.

mod element;

use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{El, TextStr, col, el, row, spacer, text};

use super::host::{HostNode, ui_host};
use super::props::{self, Value};
use super::{Env, Frame, Slots, top, unwrap_handle};
pub(crate) use element::{Base, Layers, build, build_rich};

#[cfg(test)]
#[cfg(feature = "compiler")]
thread_local! {
    static MATERIALIZED_HOST_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[cfg(feature = "compiler")]
pub(crate) fn reset_materialized_host_nodes() {
    MATERIALIZED_HOST_NODES.with(|c| c.set(0));
}

#[cfg(test)]
#[cfg(feature = "compiler")]
pub(crate) fn materialized_host_nodes() -> usize {
    MATERIALIZED_HOST_NODES.with(std::cell::Cell::get)
}

type BuiltinFn = fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>;

/// Installs built-in constructors onto the `@rune/ui` module object.
pub(crate) fn install_builtins(ctx: &mut HostCtx<'_>, ui: Val) {
    let fns: [(&str, BuiltinFn); 9] = [
        ("row", ui_row),
        ("col", ui_col),
        ("box", ui_box),
        ("spacer", ui_spacer),
        ("text", ui_text),
        ("rich", super::rich::ui_rich),
        ("virtualList", super::rows::ui_virtual_list),
        ("each", super::view::ui_each),
        ("hex", ui_hex),
    ];
    for (name, f) in fns {
        let fn_val = ctx.new_static_fn(name, f);
        ctx.obj_set_str(ui, name, fn_val);
    }
}

/// Installs lazy custom `HostNode` getters on `@rune/ui` through a single per-VM materializer
/// callback, and returns that resolver for lazy JSX tag lookup without eagerly allocating
/// `local_fn` closures for unreferenced nodes at boot.
pub(crate) fn install_host_nodes(
    ctx: &mut HostCtx<'_>,
    ui: Val,
    install_fn: Val,
    nodes: &Rc<[HostNode]>,
) -> Result<Val, crate::ScriptError> {
    if nodes.is_empty() {
        return Ok(Val::NULL);
    }
    let mut name_vals = Vec::with_capacity(nodes.len());
    for node in nodes.iter() {
        name_vals.push(ctx.new_str(&node.name));
    }
    let names_arr = ctx.new_array_from(&name_vals);
    let nodes_ref = Rc::clone(nodes);
    let materialize = ctx.new_local_fn("__rune_ui_node", move |ctx, args| {
        let arg0 = args.get(0);
        if let Some(n) = arg0.as_f64() {
            if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && (n as usize) < nodes_ref.len() {
                let index = n as usize;
                #[cfg(test)]
                #[cfg(feature = "compiler")]
                MATERIALIZED_HOST_NODES.with(|c| c.set(c.get() + 1));
                return Ok(ctx.new_indexed_fn(&nodes_ref[index].name, index, ui_host));
            }
            return Ok(Val::UNDEFINED);
        }
        if let Some(name) = ctx.as_str(arg0) {
            // Return the last-write-wins index so JS shares one materialized-function cache
            // across `ui[name]` and JSX `<tag />` without allocating a duplicate `local_fn`.
            return Ok(nodes_ref
                .iter()
                .rposition(|n| n.name.as_ref() == name)
                .map_or(Val::UNDEFINED, |i| Val::num(i as f64)));
        }
        Ok(Val::UNDEFINED)
    });
    ctx.call_fn_val(install_fn, Val::UNDEFINED, &[ui, names_arr, materialize])
        .map_err(|e| crate::ScriptError::new(crate::ErrorKind::Runtime, ctx.format_val(e)))
}

fn ui_hex(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let v = args.get(0);
    let ok = props::with_value(ctx, v, |val| {
        matches!(
            val,
            Value::Str(s) if s.starts_with('#') && matches!(s.len(), 7 | 9) && rune::color::hex(s).is_some()
        )
    });
    if !ok {
        return Err(ctx.error("ui.hex needs \"#RRGGBB\" or \"#RRGGBBAA\""));
    }
    Ok(v)
}

pub(super) const ROW: (fn() -> El, u8) = (row, 0);
pub(super) const COL: (fn() -> El, u8) = (col, 1);
pub(super) const BOX: (fn() -> El, u8) = (el, 2);
pub(super) const SPACER: (fn() -> El, u8) = (spacer, 3);

pub(super) fn ui_row(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, ROW.0, ROW.1)
}

pub(super) fn ui_col(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, COL.0, COL.1)
}

pub(super) fn ui_box(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, BOX.0, BOX.1)
}

pub(super) fn ui_spacer(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, SPACER.0, SPACER.1)
}

/// `ui.row(props?, children?)`, `ui.row(style, props?, children?)`, or `ui.row(children)`.
fn container(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    base: fn() -> El,
    kind: u8,
) -> Result<Val, Val> {
    let a0 = args.get(0);
    let a1 = args.get(1);
    let a2 = args.get(2);
    let (layers, children) = match (
        is_props_obj(ctx, a0),
        is_props_obj(ctx, a1),
        ctx.is_array(a0),
        ctx.is_array(a1),
        ctx.is_array(a2),
    ) {
        (true, true, _, _, true) => (
            Layers {
                style: Some(a0),
                props: Some(a1),
            },
            ChildSource::JsArray(a2),
        ),
        (true, false, _, false, true) if a1.is_nullish() => {
            (Layers::one(a0), ChildSource::JsArray(a2))
        }
        (true, true, _, _, false) => (
            Layers {
                style: Some(a0),
                props: Some(a1),
            },
            ChildSource::None,
        ),
        (true, false, _, true, _) => (Layers::one(a0), ChildSource::JsArray(a1)),
        (true, false, _, false, _) => (Layers::one(a0), ChildSource::None),
        (false, _, true, _, _) => (Layers::NONE, ChildSource::JsArray(a0)),
        (false, _, false, true, _) if a0.is_nullish() => {
            (Layers::NONE, ChildSource::JsArray(a1))
        }
        _ => (Layers::NONE, ChildSource::None),
    };
    build(ctx, Base::Box(base, kind), layers, children).map_err(|msg| ctx.error(&msg))
}

/// `ui.text(content, props?, ...values)` or `ui.text(content, style, props?, ...values)`.
pub(super) fn ui_text(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let a1 = args.get(1);
    let a2 = args.get(2);
    let (layers, values_start) = match (is_props_obj(ctx, a1), is_props_obj(ctx, a2)) {
        (true, true) => (
            Layers {
                style: Some(a1),
                props: Some(a2),
            },
            3,
        ),
        (true, false) if a2.is_nullish() && args.len() > 3 => (Layers::one(a1), 3),
        (true, false) => (Layers::one(a1), 2),
        (false, true) if a1.is_nullish() => (Layers::one(a2), 3),
        (false, false) if a1.is_nullish() && args.len() > 2 => (Layers::NONE, 2),
        _ => (Layers::NONE, 1),
    };
    let text_str = words(ctx, args, values_start).map_err(|msg| ctx.error(&msg))?;
    build(ctx, Base::Text(text_str), layers, ChildSource::None).map_err(|msg| ctx.error(&msg))
}

/// Interpolates `{1}`, `{2}`... placeholders in argument 0 from arguments starting at `values_start`.
fn words(ctx: &HostCtx<'_>, args: DirectArgs<'_>, values_start: usize) -> Result<TextStr, String> {
    let first = args.get(0);
    if args.len() <= values_start {
        if let Some(s) = ctx.with_str(first, text_from_str) {
            return Ok(s);
        }
        if let Some(n) = first.as_f64() {
            return Ok(num_text(n));
        }
        return Err(text_needs_string(props::with_value(ctx, first, props::name)));
    }
    if let Some(n) = first.as_f64() {
        return Ok(num_text(n));
    }
    if !first.is_str() {
        return Err(text_needs_string(props::with_value(ctx, first, props::name)));
    }
    ctx.with_str(first, |template| {
        if !template.contains('{') {
            return Ok(TextStr::from(template));
        }
        let count = args.len() - values_start;
        let mut out = String::with_capacity(template.len() + 8 * count);
        let mut rest = template;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 || after.as_bytes().get(digits) != Some(&b'}') {
                out.push('{');
                rest = after;
                continue;
            }
            let written = &after[..digits];
            let at = written
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|k| values_start.checked_add(k))
                .filter(|&at| at < args.len());
            let Some(at) = at else {
                return Err(placeholder_err(written, &"has no value"));
            };
            props::with_value(ctx, args.get(at), |val| match val {
                Value::Str(s) => {
                    out.push_str(s);
                    Ok(())
                }
                Value::Num(n) => {
                    props::push_num(&mut out, n);
                    Ok(())
                }
                other => Err(placeholder_err(
                    written,
                    &format_args!("must be a string or a number, got {}", props::name(other)),
                )),
            })?;
            rest = &after[digits + 1..];
        }
        out.push_str(rest);
        Ok(TextStr::from(out))
    })
    .unwrap_or_else(|| Err("ui.text needs a string, got null".into()))
}

#[inline]
pub(super) fn text_from_str(s: &str) -> TextStr {
    TextStr::from(s)
}

struct NumDisplay(f64);

impl std::fmt::Display for NumDisplay {
    #[inline]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        super::values::write_num(f, self.0);
        Ok(())
    }
}

/// Formats `n` directly into a compact [`TextStr`] (inline when short, pooled up to 96 bytes,
/// owned past 96 bytes) using `values::write_num`.
#[inline]
fn num_text(n: f64) -> TextStr {
    TextStr::from_args(format_args!("{}", NumDisplay(n)))
}

#[cold]
#[inline(never)]
fn text_needs_string(what: &str) -> String {
    format!("ui.text needs a string, got {what}")
}

/// `ui.text: {N} <why>`, built off the hot interpolation loop.
#[cold]
#[inline(never)]
fn placeholder_err(written: &str, why: &dyn std::fmt::Display) -> String {
    format!("ui.text: {{{written}}} {why}")
}

/// Whether `v` is a props object (plain object, not an array, not nullish).
#[inline]
pub(crate) fn is_props_obj(ctx: &HostCtx<'_>, v: Val) -> bool {
    ctx.is_plain_object(v)
}

pub(super) const MAX_CHILDREN: usize = 1_000_000;
pub(super) const MAX_CHILD_NEST_DEPTH: usize = 32;

/// Takes a rendered root result, keeping `null`/`undefined` distinct (`Ok(None)`) from an
/// explicitly rendered empty fragment array (`Ok(Some((rune::el(), None)))`). Also returns any
/// pending `scrollToIndex` target id owned directly by the returned root element.
pub(crate) fn take_node_or_fragment_opt(
    ctx: &HostCtx<'_>,
    out: Val,
    what: &str,
) -> Result<Option<(El, Option<u64>)>, String> {
    if out.is_nullish() {
        return Ok(None);
    }
    if let Some(handle) = unwrap_handle(out) {
        return top(|f| f.take_with_scroll_target(handle))
            .unwrap_or_else(|| Err("no render in progress".into()))
            .map(Some);
    }
    if ctx.is_array(out) {
        let (mut els, scroll_target) = top(|f| take_children_with_single_scroll_target(ctx, out, f))
            .unwrap_or_else(|| Err("no render in progress".into()))?;
        return Ok(Some(match els.len() {
            0 => (rune::el(), None),
            1 => (els.swap_remove(0), scroll_target),
            _ => (col().children(els), None),
        }));
    }
    Err(not_a_node(what, ctx.type_name(out)))
}

#[cold]
#[inline(never)]
fn not_a_node(what: &str, got: &str) -> String {
    format!("{what} must return a ui node, not a {got}")
}

/// Takes a rendered root or memo result: `null`/`undefined` becomes an empty element, a UI node
/// handle is unwrapped, and a Fragment array yields empty / single unwrapped element / `col`.
pub(crate) fn take_node_or_fragment(
    ctx: &HostCtx<'_>,
    out: Val,
    what: &str,
) -> Result<(El, Option<u64>), String> {
    take_node_or_fragment_opt(ctx, out, what).map(|el| el.unwrap_or_else(|| (rune::el(), None)))
}

/// Takes elements from a children array (flattening nested arrays such as JSX Fragments);
/// strings/numbers become text, nullish/false are skipped.
pub(crate) fn take_children(
    ctx: &HostCtx<'_>,
    arr: Val,
    frame: &mut Frame,
) -> Result<Vec<El>, String> {
    let mut failed = None;
    let Frame { arena, env, .. } = frame;
    let out: Vec<El> =
        Children::new(ctx, ChildSource::JsArray(arr), arena.all(), env, &mut failed).collect();
    failed.map_or(Ok(out), Err)
}

fn take_children_with_single_scroll_target(
    ctx: &HostCtx<'_>,
    arr: Val,
    frame: &mut Frame,
) -> Result<(Vec<El>, Option<u64>), String> {
    let mut failed = None;
    let Frame { arena, env, .. } = frame;
    let mut iter = Children::new(ctx, ChildSource::JsArray(arr), arena.all(), env, &mut failed);
    let out: Vec<El> = (&mut iter).collect();
    let last_slot = iter.last_handle_slot;
    drop(iter);
    if let Some(e) = failed {
        return Err(e);
    }
    let scroll_target = if out.len() == 1 {
        last_slot.and_then(|slot| arena.take_scroll_target(slot))
    } else {
        None
    };
    Ok((out, scroll_target))
}

/// Child sequence passed into [`build`] without forcing a temporary JS `Array` allocation.
#[derive(Clone, Copy)]
pub(crate) enum ChildSource<'a> {
    None,
    JsArray(Val),
    Slice(&'a [Val]),
    Args(DirectArgs<'a>),
}

#[derive(Clone, Copy)]
enum ActiveChildren<'a> {
    JsArray(Val),
    Direct(DirectArgs<'a>),
}

pub(crate) struct Children<'a, 'ctx> {
    ctx: &'a HostCtx<'ctx>,
    cur: ActiveChildren<'a>,
    next: usize,
    len: usize,
    stack: Vec<(ActiveChildren<'a>, usize, usize)>,
    seen: usize,
    slots: Slots<'a>,
    env: &'a Env,
    failed: &'a mut Option<String>,
    last_handle_slot: Option<usize>,
}

impl<'a, 'ctx> Children<'a, 'ctx> {
    fn new(
        ctx: &'a HostCtx<'ctx>,
        source: ChildSource<'a>,
        slots: Slots<'a>,
        env: &'a Env,
        failed: &'a mut Option<String>,
    ) -> Self {
        let (cur, raw_len) = match source {
            ChildSource::None => (
                ActiveChildren::Direct(DirectArgs::new(Val::UNDEFINED, &[])),
                0,
            ),
            ChildSource::JsArray(arr) => (
                ActiveChildren::JsArray(arr),
                ctx.array_len(arr).unwrap_or(0),
            ),
            ChildSource::Slice(slice) => (
                ActiveChildren::Direct(DirectArgs::new(Val::UNDEFINED, slice)),
                slice.len(),
            ),
            ChildSource::Args(args) => (ActiveChildren::Direct(args), args.len()),
        };
        let len = if raw_len > MAX_CHILDREN {
            *failed = Some(format!("too many children ({raw_len}; max {MAX_CHILDREN})"));
            0
        } else {
            raw_len
        };
        Children {
            ctx,
            cur,
            next: 0,
            len,
            stack: Vec::new(),
            seen: 0,
            slots,
            env,
            failed,
            last_handle_slot: None,
        }
    }
}

impl Iterator for Children<'_, '_> {
    type Item = El;

    fn next(&mut self) -> Option<El> {
        while self.failed.is_none() {
            while self.next >= self.len {
                let (cur, next, len) = self.stack.pop()?;
                self.cur = cur;
                self.next = next;
                self.len = len;
            }
            let i = self.next;
            self.next += 1;
            self.seen += 1;
            if self.seen > MAX_CHILDREN {
                *self.failed = Some(format!("too many children (max {MAX_CHILDREN})"));
                return None;
            }
            let item = match self.cur {
                ActiveChildren::JsArray(arr) => {
                    self.ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED)
                }
                ActiveChildren::Direct(args) => args.get(i),
            };
            if item.is_nullish() || item.as_bool() == Some(false) {
                continue;
            }
            if self.ctx.is_array(item) {
                if self.stack.len() >= MAX_CHILD_NEST_DEPTH {
                    *self.failed = Some("children arrays nested too deeply".into());
                    return None;
                }
                let nested_len = self.ctx.array_len(item).unwrap_or(0);
                if nested_len > MAX_CHILDREN {
                    *self.failed = Some(format!(
                        "too many children ({nested_len}; max {MAX_CHILDREN})"
                    ));
                    return None;
                }
                if nested_len > 0 {
                    self.stack.push((self.cur, self.next, self.len));
                    self.cur = ActiveChildren::JsArray(item);
                    self.next = 0;
                    self.len = nested_len;
                }
                continue;
            }
            if let Some(handle) = unwrap_handle(item) {
                match self.slots.slot(handle) {
                    Ok(slot) if slot.is_some() => {
                        self.last_handle_slot = Slots::slot_index(handle);
                        return slot.take();
                    }
                    Ok(_) => {
                        *self.failed = Some("a node can only be placed once".into());
                        return None;
                    }
                    Err(message) => {
                        *self.failed = Some(message);
                        return None;
                    }
                }
            }
            if let Some(s) = self.ctx.with_str(item, text_from_str) {
                let mut t = text(s);
                t.set_color(self.env.text_color());
                self.last_handle_slot = None;
                return Some(t);
            }
            if let Some(n) = item.as_f64() {
                let mut t = text(num_text(n));
                t.set_color(self.env.text_color());
                self.last_handle_slot = None;
                return Some(t);
            }
            let what = props::with_value(self.ctx, item, props::name);
            *self.failed = Some(format!("child {i} is a {what}, not a ui node"));
            return None;
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.stack.is_empty() {
            let left = self.len.saturating_sub(self.next);
            (left.min(64), Some(left))
        } else {
            (0, None)
        }
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "nodes_tests.rs"]
mod tests;
