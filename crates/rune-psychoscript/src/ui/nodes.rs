//! Built-in `@rune/ui` constructors (`box`, `row`, `col`, `spacer`, `text`, `hex`) and children decoding.

use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{El, col, el, row, spacer, text};

use super::host::{HostNode, ui_host};
use super::props::{self, Atom, Props, Value};
use super::{Callback, Env, Frame, Reuse, Slots, top, unwrap_handle, wrap_handle};

#[cfg(test)]
thread_local! {
    static MATERIALIZED_HOST_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_materialized_host_nodes() {
    MATERIALIZED_HOST_NODES.with(|c| c.set(0));
}

#[cfg(test)]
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

fn ui_row(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, row, 0)
}

fn ui_col(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, col, 1)
}

fn ui_box(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, el, 2)
}

fn ui_spacer(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, spacer, 3)
}

enum Base {
    Box(fn() -> El, u8),
    Text(String),
    Rich(Val),
}

#[derive(Clone, Copy)]
pub(crate) struct Layers {
    pub(crate) style: Option<Val>,
    pub(crate) props: Option<Val>,
}

impl Layers {
    pub(crate) const NONE: Layers = Layers {
        style: None,
        props: None,
    };

    pub(crate) fn one(v: Val) -> Self {
        Layers {
            style: Some(v),
            props: None,
        }
    }
}

/// Builds a `ui.rich(items, ...)` node from the segment array `items`.
pub(crate) fn build_rich(ctx: &mut HostCtx<'_>, items: Val, layers: Layers) -> Result<Val, String> {
    build(ctx, Base::Rich(items), layers, None)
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
            Some(a2),
        ),
        (true, false, _, false, true) if a1.is_nullish() => (Layers::one(a0), Some(a2)),
        (true, true, _, _, false) => (
            Layers {
                style: Some(a0),
                props: Some(a1),
            },
            None,
        ),
        (true, false, _, true, _) => (Layers::one(a0), Some(a1)),
        (true, false, _, false, _) => (Layers::one(a0), None),
        (false, _, true, _, _) => (Layers::NONE, Some(a0)),
        (false, _, false, true, _) if a0.is_nullish() => (Layers::NONE, Some(a1)),
        _ => (Layers::NONE, None),
    };
    build(ctx, Base::Box(base, kind), layers, children).map_err(|msg| ctx.error(&msg))
}

/// `ui.text(content, props?, ...values)` or `ui.text(content, style, props?, ...values)`.
fn ui_text(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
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
    build(ctx, Base::Text(text_str), layers, None).map_err(|msg| ctx.error(&msg))
}

/// Interpolates `{1}`, `{2}`... placeholders in argument 0 from arguments starting at `values_start`.
fn words(ctx: &HostCtx<'_>, args: DirectArgs<'_>, values_start: usize) -> Result<String, String> {
    let first = args.get(0);
    if args.len() <= values_start {
        if let Some(s) = ctx.as_str(first) {
            return Ok(s);
        }
        if let Some(n) = first.as_f64() {
            return Ok(props::format_num(n));
        }
        return Err(text_needs_string(props::with_value(ctx, first, props::name)));
    }
    if let Some(n) = first.as_f64() {
        return Ok(props::format_num(n));
    }
    if !first.is_str() {
        return Err(text_needs_string(props::with_value(ctx, first, props::name)));
    }
    ctx.with_str(first, |template| {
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
        Ok(out)
    })
    .unwrap_or_else(|| Err("ui.text needs a string, got null".into()))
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

fn build(
    ctx: &mut HostCtx<'_>,
    base: Base,
    layers: Layers,
    children: Option<Val>,
) -> Result<Val, String> {
    let Some(handle) = top(|frame| -> Result<u64, String> {
        let is_text = matches!(base, Base::Text(_) | Base::Rich(_));
        let is_rich = matches!(base, Base::Rich(_));
        let kind = match base {
            Base::Box(_, kind) => kind,
            Base::Text(_) | Base::Rich(_) => u8::MAX,
        };
        let Frame { arena, attach, env } = frame;
        // Decode `ui.rich` segments before any template colour recording begins.
        let (box_fn, text_content, rich) = match base {
            Base::Box(f, _) => (Some(f), None, None),
            Base::Text(s) => (None, Some(s), None),
            Base::Rich(items) => {
                let (s, r) = super::rich::read_segments(ctx, items, env)?;
                (None, Some(s), Some(r))
            }
        };
        let layered = layers.props.is_some() || is_rich;
        let template = layers
            .style
            .filter(|&s| ctx.obj_is_frozen(s))
            .and_then(|s| ctx.obj_id(s).map(|id| (id, kind)));
        let reused = template.and_then(|key| {
            env.templates
                .borrow_mut()
                .get(key, env, layered, is_text, attach)
        });

        let (slot, pending) = match reused {
            Some(Reuse::Whole(mut el)) => {
                if let Some(s) = text_content {
                    el.set_content(s);
                }
                (arena.alloc(el)?, None)
            }
            Some(Reuse::Under(mut el, mut p)) => {
                if let Some(s) = text_content {
                    el.set_content(s);
                }
                let slot = arena.alloc(el)?;
                let press =
                    decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))?;
                (slot, Some((p, press)))
            }
            None => {
                let slot = arena.alloc(match (box_fn, text_content) {
                    (Some(f), _) => f(),
                    (None, Some(s)) => text(s).dir(rune::Direction::Auto),
                    (None, None) => rune::el(),
                })?;
                let mut p = Props::new(env);
                if template.is_some() {
                    *env.recording.borrow_mut() = Some(Vec::new());
                }
                let decoded =
                    decode_props(ctx, layers.style, env, is_text, &mut p, arena.get_mut(slot));
                let mut press = match decoded {
                    Ok(press) => press,
                    Err(err) => {
                        env.recording.take();
                        return Err(err);
                    }
                };
                let has_cb = p
                    .on_hover
                    .as_ref()
                    .or(p.on_middle_press.as_ref())
                    .or(p.on_drag.as_ref())
                    .or(p.on_link.as_ref())
                    .or(p.on_scroll.as_ref());
                let can_cache = press.is_none() && has_cb.is_none() && !p.uncacheable;
                if can_cache && let (Some(key), Some(style_val)) = (template, layers.style) {
                    if layered {
                        if let Some(colors) = env.recording.take() {
                            let mut under = arena.get_mut(slot).clone();
                            if is_text {
                                under.set_content("");
                            }
                            env.templates.borrow_mut().put_under(
                                ctx,
                                style_val,
                                key,
                                env,
                                under,
                                p.clone(),
                                colors,
                                is_text,
                                attach,
                            );
                        }
                        if let Some(own) = decode_props(
                            ctx,
                            layers.props,
                            env,
                            is_text,
                            &mut p,
                            arena.get_mut(slot),
                        )? {
                            press = Some(own);
                        }
                        (slot, Some((p, press)))
                    } else {
                        // Unlayered hit: finish once onto the live element and cache only `Whole`,
                        // avoiding eager `under` + `Props` clones and a second `finish` pass.
                        p.finish(arena.get_mut(slot), env, is_text, None, attach);
                        if let Some(colors) = env.recording.take() {
                            let mut whole = arena.get_mut(slot).clone();
                            if is_text {
                                whole.set_content("");
                            }
                            env.templates
                                .borrow_mut()
                                .put_whole(ctx, style_val, key, env, whole, colors);
                        }
                        (slot, None)
                    }
                } else {
                    env.recording.take();
                    if let Some(own) =
                        decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))?
                    {
                        press = Some(own);
                    }
                    (slot, Some((p, press)))
                }
            }
        };

        if let Some(children_arr) = children {
            let (slots, el) = arena.split(slot);
            let mut failed = None;
            el.extend_children(Children::new(ctx, children_arr, slots, env, &mut failed));
            if let Some(message) = failed {
                return Err(message);
            }
        }
        let mut rich_default_color = None;
        if let Some((p, press)) = pending {
            if rich.is_some() {
                rich_default_color = Some(p.resolved_text_color(env));
            }
            p.finish(arena.get_mut(slot), env, is_text, press, attach);
        }
        if let Some(rich) = rich {
            rich.apply(
                arena.get_mut(slot),
                rich_default_color.unwrap_or_else(|| env.text_color()),
            );
        }
        Ok(arena.handle(slot))
    }) else {
        return Err("ui nodes can only be built while rendering".into());
    };
    Ok(wrap_handle(handle?))
}

/// Decodes an optional props object onto `el` and returns its pinned `onPress` callback if set.
fn decode_props(
    ctx: &mut HostCtx<'_>,
    props_val: Option<Val>,
    env: &Env,
    is_text: bool,
    p: &mut Props,
    el: &mut El,
) -> Result<Option<Rc<Callback>>, String> {
    let Some(obj) = props_val else {
        return Ok(None);
    };
    let mut press_val: Option<Val> = None;
    let mut hover_val: Option<Val> = None;
    let mut middle_val: Option<Val> = None;
    let mut drag_val: Option<Val> = None;
    let mut link_val: Option<Val> = None;
    let mut scroll_val: Option<Val> = None;
    let mut err: Option<String> = None;

    ctx.obj_for_each_ui_prop(obj, |atom, name, val| {
        if err.is_some() {
            return;
        }
        match atom {
            Some(Atom::OnPress) => {
                if ctx.is_fn(val) {
                    press_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onPress must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnHover) => {
                if ctx.is_fn(val) {
                    hover_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onHover must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnMiddlePress) => {
                if ctx.is_fn(val) {
                    middle_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onMiddlePress must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnDrag) => {
                if ctx.is_fn(val) {
                    drag_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onDrag must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnLink) => {
                if ctx.is_fn(val) {
                    link_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onLink must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnScroll) => {
                if ctx.is_fn(val) {
                    scroll_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onScroll must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(atom) => {
                if let Err(e) = p.decode_val(el, ctx, atom, val, env, is_text) {
                    err = Some(e);
                }
            }
            None => {
                if let Err(e) = super::unknown_prop(env, None, name) {
                    err = Some(e);
                }
            }
        }
    });

    if let Some(e) = err {
        return Err(e);
    }
    if let Some(v) = hover_val {
        p.on_hover = env.reference(ctx, v);
    }
    if let Some(v) = middle_val {
        p.on_middle_press = env.reference(ctx, v);
    }
    if let Some(v) = drag_val {
        p.on_drag = env.reference(ctx, v);
    }
    if let Some(v) = link_val {
        p.on_link = env.reference(ctx, v);
    }
    if let Some(v) = scroll_val {
        p.on_scroll = env.reference(ctx, v);
    }
    Ok(press_val.and_then(|v| env.reference(ctx, v)))
}

const MAX_CHILDREN: usize = 1_000_000;
const MAX_CHILD_NEST_DEPTH: usize = 32;

/// Takes a rendered root result, keeping `null`/`undefined` distinct (`Ok(None)`) from an
/// explicitly rendered empty fragment array (`Ok(Some(rune::el()))`).
pub(crate) fn take_node_or_fragment_opt(
    ctx: &HostCtx<'_>,
    out: Val,
    what: &str,
) -> Result<Option<El>, String> {
    if out.is_nullish() {
        return Ok(None);
    }
    if let Some(handle) = unwrap_handle(out) {
        return top(|f| f.take(handle))
            .unwrap_or_else(|| Err("no render in progress".into()))
            .map(Some);
    }
    if ctx.is_array(out) {
        let mut els = top(|f| take_children(ctx, out, f))
            .unwrap_or_else(|| Err("no render in progress".into()))?;
        return Ok(Some(match els.len() {
            0 => rune::el(),
            1 => els.swap_remove(0),
            _ => col().children(els),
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
pub(crate) fn take_node_or_fragment(ctx: &HostCtx<'_>, out: Val, what: &str) -> Result<El, String> {
    take_node_or_fragment_opt(ctx, out, what).map(|el| el.unwrap_or_else(rune::el))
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
    let out: Vec<El> = Children::new(ctx, arr, arena.all(), env, &mut failed).collect();
    failed.map_or(Ok(out), Err)
}

pub(crate) struct Children<'a, 'ctx> {
    ctx: &'a HostCtx<'ctx>,
    arr: Val,
    next: usize,
    len: usize,
    stack: Vec<(Val, usize, usize)>,
    seen: usize,
    slots: Slots<'a>,
    env: &'a Env,
    failed: &'a mut Option<String>,
}

impl<'a, 'ctx> Children<'a, 'ctx> {
    fn new(
        ctx: &'a HostCtx<'ctx>,
        arr: Val,
        slots: Slots<'a>,
        env: &'a Env,
        failed: &'a mut Option<String>,
    ) -> Self {
        let raw_len = ctx.array_len(arr).unwrap_or(0);
        let len = if raw_len > MAX_CHILDREN {
            *failed = Some(format!("too many children ({raw_len}; max {MAX_CHILDREN})"));
            0
        } else {
            raw_len
        };
        Children {
            ctx,
            arr,
            next: 0,
            len,
            stack: Vec::new(),
            seen: 0,
            slots,
            env,
            failed,
        }
    }
}

impl Iterator for Children<'_, '_> {
    type Item = El;

    fn next(&mut self) -> Option<El> {
        while self.failed.is_none() {
            while self.next >= self.len {
                let (arr, next, len) = self.stack.pop()?;
                self.arr = arr;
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
            let item = self.ctx.array_get(self.arr, i).unwrap_or(Val::UNDEFINED);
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
                    self.stack.push((self.arr, self.next, self.len));
                    self.arr = item;
                    self.next = 0;
                    self.len = nested_len;
                }
                continue;
            }
            if let Some(handle) = unwrap_handle(item) {
                match self.slots.slot(handle) {
                    Ok(slot) if slot.is_some() => return slot.take(),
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
            if let Some(s) = self.ctx.as_str(item) {
                let mut t = text(s);
                t.set_color(self.env.text_color());
                return Some(t);
            }
            if let Some(n) = item.as_f64() {
                let mut t = text(props::format_num(n));
                t.set_color(self.env.text_color());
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
