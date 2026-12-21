//! Two-layer JSX helper (`__rune_jsx_s(tag, style, props, ...children)`) for lowered JSX elements
//! whose static literal attributes were hoisted into a module-level frozen template.
//!
//! Installed from Rust at VM boot (when `@rune/ui` is enabled) so `prelude.js` and its precompiled
//! `.psbc` blobs stay untouched. Untouched native built-ins pass [`Layers`] and [`ChildSource`]
//! straight to [`build`] without temporary JS arrays, empty JS strings, or wrapper argument probes,
//! while lazy [`HostNode`]s still receive `(style, props, ...)` with a real JS array when children
//! are present, preserving frozen-template caching, lazy host-node materialization, and post-boot
//! tamper resistance. When host setup touched or
//! replaced `@rune/ui` (or for non-string, unknown, reserved, `virtualList`, or shadowed
//! `text`/`rich` tags), `style` is shallow-cloned (and merged with `props` when present) into a
//! fresh mutable plain object before forwarding to the captured `__rune_jsx` closure.

use std::cell::RefCell;
use std::rc::Rc;

use rune::TextStr;

use crate::bridge::{DirectArgs, HostCtx, Val};
use crate::handle::JsFn;

use super::host::{HostNode, ui_host};
use super::nodes::{
    BOX, Base, COL, ChildSource, Layers, MAX_CHILD_NEST_DEPTH, MAX_CHILDREN, ROW, SPACER, build,
    is_props_obj, text_from_str,
};

const BIT_ROW: u8 = 1 << 0;
const BIT_COL: u8 = 1 << 1;
const BIT_BOX: u8 = 1 << 2;
const BIT_SPACER: u8 = 1 << 3;
const BIT_TEXT: u8 = 1 << 4;
const BIT_RICH: u8 = 1 << 5;
const ALL_BUILTINS: u8 = BIT_ROW | BIT_COL | BIT_BOX | BIT_SPACER | BIT_TEXT | BIT_RICH;

#[derive(Clone, Copy)]
enum Builtin {
    Row,
    Col,
    Box,
    Spacer,
    Rich,
}

#[derive(Clone, Copy)]
enum Target {
    Builtin(Builtin),
    Text,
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
        "row" => Some((BIT_ROW, Target::Builtin(Builtin::Row))),
        "col" => Some((BIT_COL, Target::Builtin(Builtin::Col))),
        "box" => Some((BIT_BOX, Target::Builtin(Builtin::Box))),
        "spacer" => Some((BIT_SPACER, Target::Builtin(Builtin::Spacer))),
        "text" => Some((BIT_TEXT, Target::Text)),
        "rich" => Some((BIT_RICH, Target::Builtin(Builtin::Rich))),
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
        if matches!(target, Target::Text | Target::Builtin(Builtin::Rich)) {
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
    let layers = build_layers(style, props_val);
    let raw = args.tail().tail().tail();
    match target {
        Target::Builtin(builtin) if raw.is_empty() => {
            build_builtin(ctx, builtin, layers, ChildSource::None)
        }
        Target::Builtin(builtin) if are_children_flat(ctx, raw) => {
            build_builtin(ctx, builtin, layers, ChildSource::Args(raw))
        }
        Target::Builtin(builtin) => {
            let flat = flatten_children(ctx, raw)?;
            let items = flat.as_slice();
            let source = if items.is_empty() {
                ChildSource::None
            } else {
                ChildSource::Slice(items)
            };
            build_builtin(ctx, builtin, layers, source)
        }
        Target::Text => {
            let content = read_text_children(ctx, raw)?;
            build(ctx, Base::Text(content), layers, ChildSource::None)
                .map_err(|msg| ctx.error(&msg))
        }
        Target::Host(idx, is_container) => {
            let (buf, n) = if raw.is_empty() {
                ensure_host_resolved(ctx, tag, idx, state)?;
                pack_args(None, style, props_val, None)
            } else {
                let flat = flatten_children(ctx, raw)?;
                let items = flat.as_slice();
                ensure_host_resolved(ctx, tag, idx, state)?;
                let (lead, tail) = if !is_container && !items.is_empty() && all_text_or_num(items) {
                    (Some(join_text_children(ctx, items)?), None)
                } else {
                    (None, (!items.is_empty()).then(|| ctx.new_array_from(items)))
                };
                pack_args(lead, style, props_val, tail)
            };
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

const INLINE_CHILDREN: usize = 16;

/// Stack storage for up to [`INLINE_CHILDREN`] flattened JSX children before spilling to a `Vec`.
enum FlatChildren {
    Inline { items: [Val; INLINE_CHILDREN], len: usize },
    Heap(Vec<Val>),
}

impl FlatChildren {
    #[inline]
    fn new() -> Self {
        Self::Inline { items: [Val::UNDEFINED; INLINE_CHILDREN], len: 0 }
    }

    #[inline]
    fn as_slice(&self) -> &[Val] {
        match self {
            Self::Inline { items, len } => &items[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    fn push(&mut self, item: Val) {
        match self {
            Self::Inline { items, len } if *len < INLINE_CHILDREN => {
                items[*len] = item;
                *len += 1;
            }
            Self::Inline { items, len } => {
                let mut vec: Vec<Val> = Vec::with_capacity(INLINE_CHILDREN * 2);
                vec.extend_from_slice(&items[..*len]);
                vec.push(item);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(item),
        }
    }
}

#[inline]
fn build_layers(style: Val, props_val: Val) -> Layers {
    match (style.is_nullish(), props_val.is_nullish()) {
        (false, false) => Layers { style: Some(style), props: Some(props_val) },
        (false, true) => Layers::one(style),
        (true, false) => Layers::one(props_val),
        (true, true) => Layers::NONE,
    }
}

#[inline]
fn build_builtin(
    ctx: &mut HostCtx<'_>,
    builtin: Builtin,
    layers: Layers,
    source: ChildSource<'_>,
) -> Result<Val, Val> {
    let (base, children) = match builtin {
        Builtin::Row => (Base::Box(ROW.0, ROW.1), source),
        Builtin::Col => (Base::Box(COL.0, COL.1), source),
        Builtin::Box => (Base::Box(BOX.0, BOX.1), source),
        Builtin::Spacer => (Base::Box(SPACER.0, SPACER.1), source),
        Builtin::Rich => (Base::Rich(source), ChildSource::None),
    };
    build(ctx, base, layers, children).map_err(|msg| ctx.error(&msg))
}

#[inline]
fn are_children_flat(ctx: &HostCtx<'_>, children: DirectArgs<'_>) -> bool {
    if children.len() > MAX_CHILDREN {
        return false;
    }
    for i in 0..children.len() {
        let item = children.get(i);
        if item.is_nullish() || item.as_bool().is_some() || ctx.is_array(item) {
            return false;
        }
    }
    true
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

enum ChildErr {
    Depth,
    TooMany,
    Thrown(Val),
}

fn flatten_children(ctx: &mut HostCtx<'_>, children: DirectArgs<'_>) -> Result<FlatChildren, Val> {
    let mut flat = FlatChildren::new();
    let mut seen = 0usize;
    for i in 0..children.len() {
        if let Err(err) = push_jsx_child(ctx, children.get(i), 0, &mut seen, &mut flat) {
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
    out: &mut FlatChildren,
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
    if out.as_slice().len() >= MAX_CHILDREN {
        return Err(ChildErr::TooMany);
    }
    out.push(item);
    Ok(())
}

fn all_text_or_num(flat: &[Val]) -> bool {
    flat.iter().all(|c| c.is_str() || c.as_f64().is_some())
}

fn read_text_children(ctx: &mut HostCtx<'_>, raw: DirectArgs<'_>) -> Result<TextStr, Val> {
    if raw.is_empty() {
        return Ok(TextStr::EMPTY);
    }
    if raw.len() == 1
        && let Some(s) = ctx.with_str(raw.get(0), text_from_str)
    {
        return Ok(s);
    }
    let flat = flatten_children(ctx, raw)?;
    let items = flat.as_slice();
    if items.is_empty() {
        return Ok(TextStr::EMPTY);
    }
    if items.len() == 1
        && let Some(s) = ctx.with_str(items[0], text_from_str)
    {
        return Ok(s);
    }
    Ok(TextStr::from(join_text_buf(ctx, items)?))
}

fn join_text_buf(ctx: &mut HostCtx<'_>, flat: &[Val]) -> Result<String, Val> {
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
    Ok(out)
}

fn join_text_children(ctx: &mut HostCtx<'_>, flat: &[Val]) -> Result<Val, Val> {
    if flat.is_empty() {
        return Ok(ctx.new_str(""));
    }
    if flat.len() == 1 && flat[0].is_str() {
        return Ok(flat[0]);
    }
    let out = join_text_buf(ctx, flat)?;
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

#[cfg(test)]
#[cfg(feature = "compiler")]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::{El, TextStr};

    use super::super::rich::APPLIED;
    use super::{FlatChildren, INLINE_CHILDREN, build_layers};
    use crate::bridge::Val;
    use crate::{HostNode, Script, ScriptOptions, Sources};

    fn find_by_key<'a>(el: &'a El, key: &str) -> Option<&'a El> {
        if el.key_ref() == Some(key) {
            return Some(el);
        }
        el.children.iter().find_map(|child| find_by_key(child, key))
    }

    fn text_of<'a>(root: &'a El, key: &str) -> &'a TextStr {
        let el = find_by_key(root, key).unwrap_or_else(|| panic!("missing key {key}"));
        &el.text
            .as_ref()
            .unwrap_or_else(|| panic!("key {key} is not a text element"))
            .content
    }

    fn child_texts(root: &El, key: &str) -> Vec<String> {
        let el = find_by_key(root, key).unwrap_or_else(|| panic!("missing key {key}"));
        el.children
            .iter()
            .map(|c| {
                c.text
                    .as_ref()
                    .map_or_else(String::new, |t| t.content.as_str().to_owned())
            })
            .collect()
    }

    #[test]
    fn flat_children_stays_inline_through_cap_and_spills_in_order() {
        let mut buf = FlatChildren::new();
        assert!(matches!(buf, FlatChildren::Inline { .. }));
        assert!(buf.as_slice().is_empty());

        for i in 0..INLINE_CHILDREN {
            buf.push(Val::num(i as f64));
        }
        assert!(matches!(buf, FlatChildren::Inline { .. }));
        assert_eq!(buf.as_slice().len(), INLINE_CHILDREN);
        let inline_vals: Vec<Option<f64>> = buf.as_slice().iter().map(|v| v.as_f64()).collect();
        let want_inline: Vec<Option<f64>> = (0..INLINE_CHILDREN).map(|i| Some(i as f64)).collect();
        assert_eq!(inline_vals, want_inline);

        buf.push(Val::num(INLINE_CHILDREN as f64));
        buf.push(Val::num((INLINE_CHILDREN + 1) as f64));
        assert!(matches!(buf, FlatChildren::Heap(_)));
        let heap_vals: Vec<Option<f64>> = buf.as_slice().iter().map(|v| v.as_f64()).collect();
        let want_heap: Vec<Option<f64>> =
            (0..INLINE_CHILDREN + 2).map(|i| Some(i as f64)).collect();
        assert_eq!(heap_vals, want_heap);
    }

    #[test]
    fn build_layers_normalizes_single_and_paired_objects() {
        let a = Val::token(1);
        let b = Val::token(2);

        let none = build_layers(Val::NULL, Val::UNDEFINED);
        assert!(none.style.is_none() && none.props.is_none());

        let style_only = build_layers(a, Val::NULL);
        assert_eq!(style_only.style.and_then(Val::as_token), Some(1));
        assert!(style_only.props.is_none());

        let props_only = build_layers(Val::UNDEFINED, b);
        assert_eq!(props_only.style.and_then(Val::as_token), Some(2));
        assert!(props_only.props.is_none());

        let both = build_layers(a, b);
        assert_eq!(both.style.and_then(Val::as_token), Some(1));
        assert_eq!(both.props.and_then(Val::as_token), Some(2));
    }

    #[test]
    fn direct_children_inline_spill_empty_text_rich_and_host() {
        let host_counts: Rc<RefCell<Vec<(usize, Option<String>)>>> = Rc::default();
        let host_counts_in = Rc::clone(&host_counts);
        let card = HostNode::new("card", move |a| {
            host_counts_in
                .borrow_mut()
                .push((a.children.len(), a.content().map(str::to_owned)));
            Ok(rune::el())
        });

        let src = r#"
export default {
  render() {
    const many = [];
    for (let i = 0; i < 18; i++) many.push("s" + i);
    const propsOnly = { key: "np", w: 12 };
    let nested32 = "ok32";
    for (let i = 0; i < 32; i++) nested32 = [nested32];
    return (
      <col w={320} h={200}>
        <row key="er" w={10} />
        <col key="ec" w={10} />
        <box key="eb" w={10} />
        <spacer key="es" grow={1} />
        <text key="et" size={12} />
        <text key="st" size={12}>{"hi {1}"}</text>
        <text key="ft" size={12}>{false}{true}{null}{undefined}</text>
        <row key="fr" w={10}>{false}{true}{null}{undefined}{[]}</row>
        <row key="flat18" w={10}>
          {"f0"}{"f1"}{"f2"}{"f3"}{"f4"}{"f5"}{"f6"}{"f7"}{"f8"}
          {"f9"}{"f10"}{"f11"}{"f12"}{"f13"}{"f14"}{"f15"}{"f16"}{"f17"}
        </row>
        <row key="flt" w={10}>{true}{"a"}{false}{<>{"b"}{"c"}</>}{["d", [null, "e"]]}</row>
        <row key="spill" w={10}>{false}{many}</row>
        <row key="d32" w={10}>{nested32}</row>
        <rich key="erich" size={12} />
        <rich key="frich" size={12}>{"a"}{ { text: "b", bold: true } }{3}</rich>
        <rich key="fltrich" size={12}>{true}{false}{["x", { text: "y", italic: true }]}</rich>
        <card w={10}><box w={1} />{[<box w={2} />, false]}</card>
        <card w={10}>hi {4}</card>
        {__rune_jsx_s("box", null, propsOnly, "ok")}
      </col>
    );
  },
  deep() {
    let a = "x";
    for (let i = 0; i < 33; i++) a = [a];
    return <row w={10}>{a}</row>;
  },
  badProps() {
    return __rune_jsx_s("row", 42, null);
  },
  throwing() {
    const arr = new Array(1);
    Object.defineProperty(Object.prototype, 0, {
      configurable: true,
      get() {
        throw new Error("getter-boom");
      },
    });
    try {
      return <row w={10}>{arr}</row>;
    } finally {
      delete Object.prototype[0];
    }
  },
};
"#;
        let script = Script::with_options(
            "jsx_direct_children",
            Sources::new().with("init.tsx", src),
            ScriptOptions::new().node(card),
        );
        assert!(script.error().is_none(), "start: {:?}", script.error());

        APPLIED.with(|a| a.borrow_mut().clear());
        let root = script.render_uncached::<()>("render", false);
        assert!(script.log().is_empty(), "logs: {:?}", script.log());

        for key in ["er", "ec", "eb", "es", "fr"] {
            assert!(child_texts(&root, key).is_empty(), "key={key}");
        }
        assert!(matches!(text_of(&root, "et"), TextStr::Static("")));
        assert!(matches!(text_of(&root, "ft"), TextStr::Static("")));
        assert_eq!(text_of(&root, "st").as_str(), "hi {1}");

        let want_flat: Vec<String> = (0..18).map(|i| format!("f{i}")).collect();
        assert_eq!(child_texts(&root, "flat18"), want_flat);
        assert_eq!(child_texts(&root, "flt"), ["a", "b", "c", "d", "e"]);
        let want_spill: Vec<String> = (0..18).map(|i| format!("s{i}")).collect();
        assert_eq!(child_texts(&root, "spill"), want_spill);
        assert_eq!(child_texts(&root, "d32"), ["ok32"]);
        assert_eq!(child_texts(&root, "np"), ["ok"]);

        assert_eq!(text_of(&root, "erich").as_str(), "");
        assert_eq!(text_of(&root, "frich").as_str(), "ab3");
        assert_eq!(text_of(&root, "fltrich").as_str(), "xy");
        APPLIED.with(|a| {
            let applied = a.borrow();
            assert_eq!(applied.len(), 3);
            assert_eq!((applied[0].content.as_str(), applied[0].spans.len()), ("", 0));
            assert_eq!(
                (applied[1].content.as_str(), applied[1].spans.len()),
                ("ab3", 1)
            );
            assert_eq!(
                (applied[2].content.as_str(), applied[2].spans.len()),
                ("xy", 1)
            );
        });
        assert_eq!(
            host_counts.borrow().as_slice(),
            &[(2, None), (0, Some("hi 4".to_owned()))]
        );

        assert!(find_by_key(&script.render_uncached::<()>("deep", false), "deep").is_none());
        assert!(
            script
                .log()
                .iter()
                .any(|l| l.message.contains("children arrays nested too deeply")),
            "expected depth error in {:?}",
            script.log()
        );
        assert!(
            find_by_key(&script.render_uncached::<()>("badProps", false), "badProps").is_none()
        );
        assert!(
            script
                .log()
                .iter()
                .any(|l| l.message.contains("JSX props must be an object, null, or undefined")),
            "expected props error in {:?}",
            script.log()
        );
        assert!(
            find_by_key(&script.render_uncached::<()>("throwing", false), "throwing").is_none()
        );
        assert!(
            script
                .log()
                .iter()
                .any(|l| l.message.contains("getter-boom")),
            "expected getter error in {:?}",
            script.log()
        );
    }
}
