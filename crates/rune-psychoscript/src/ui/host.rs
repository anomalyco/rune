//! Host-defined `ui.<name>` nodes built directly from JS props and children via [`NodeArgs`].

use std::cell::Cell;
use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{Color, El};

use super::nodes::{is_props_obj, take_children};
use super::props::{self, Atom, Props, Value};
use super::{Callback, Env, Frame, top, unwrap_handle, wrap_handle};
use crate::Data;

type BuildNode = dyn Fn(&mut NodeArgs) -> Result<El, String>;
type KnownProps = dyn Fn(&str) -> bool;

/// A node an app adds to `@rune/ui`: `ui.<name>(props?, children?)` or `ui.<name>(content, props?, children?)`.
#[derive(Clone)]
pub struct HostNode {
    pub(crate) name: String,
    pub(crate) build: Rc<BuildNode>,
    known: Option<Rc<KnownProps>>,
}

impl HostNode {
    pub fn new(
        name: impl Into<String>,
        build: impl Fn(&mut NodeArgs) -> Result<El, String> + 'static,
    ) -> Self {
        HostNode {
            name: name.into(),
            build: Rc::new(build),
            known: None,
        }
    }

    /// Declares known props for unknown-prop validation (error in debug, warn once in release).
    pub fn props(mut self, known: impl Fn(&str) -> bool + 'static) -> Self {
        self.known = Some(Rc::new(known));
        self
    }
}

struct HostEntry {
    name: String,
    prop: Option<Prop>,
    raw: Val,
}

/// Arguments received by a [`HostNode`]'s builder callback.
pub struct NodeArgs {
    content: Option<String>,
    entries: Vec<HostEntry>,
    pub children: Vec<El>,
    attach: &'static super::Attach,
    env: Rc<Env>,
    used: Cell<u64>,
}

/// One prop passed to a host node.
#[derive(Clone)]
pub enum Prop {
    Bool(bool),
    Number(f64),
    String(String),
    Data(Data),
    Function(Handler),
}

/// A JS function prop a host node can attach to an element.
#[derive(Clone)]
pub struct Handler(Rc<Callback>);

/// A JS callback kept past the host node's build so elements built later can invoke it on press.
#[derive(Clone)]
pub struct Press {
    cb: Rc<Callback>,
    attach: &'static super::Attach,
    key: Option<Rc<str>>,
}

impl Press {
    pub fn attach(&self, el: El, fields: Vec<(&'static str, Data)>) -> El {
        let mut el = el;
        (self.attach.press)(&mut el, self.cb.clone(), self.key.clone(), fields.into());
        el
    }

    pub fn run<S: 'static>(&self, s: &mut S, tx: &mut rune::Tx, fields: Vec<(&'static str, Data)>) {
        super::run_press(s, tx, &self.cb, self.key.clone(), &fields.into());
    }
}

impl NodeArgs {
    fn key(&self) -> Option<Rc<str>> {
        self.entries.iter().rev().find_map(|e| match &e.prop {
            Some(Prop::String(s)) if e.name == "key" => Some(s.as_str().into()),
            _ => None,
        })
    }

    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    pub fn get(&self, name: &str) -> Option<&Prop> {
        let i = self
            .entries
            .iter()
            .rposition(|e| e.name == name && e.prop.is_some())?;
        if i < 64 {
            self.used.set(self.used.get() | (1 << i));
        }
        self.entries[i].prop.as_ref()
    }

    #[inline]
    fn is_used(&self, idx: usize, name: &str, has_override: bool) -> bool {
        let used = self.used.get();
        if idx < 64 && (used & (1 << idx)) != 0 {
            return true;
        }
        if !has_override && self.entries.len() <= 64 {
            return false;
        }
        self.entries.iter().enumerate().any(|(i, e)| {
            e.name == name && ((i >= 64 && e.prop.is_some()) || (i < 64 && (used & (1 << i)) != 0))
        })
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        match self.get(name) {
            Some(Prop::Number(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn string(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(Prop::String(s)) => Some(s),
            _ => None,
        }
    }

    pub fn flag(&self, name: &str) -> bool {
        matches!(self.get(name), Some(Prop::Bool(true)))
    }

    pub fn data(&self, name: &str) -> Option<Data> {
        match self.get(name)? {
            Prop::Data(d) => Some(d.clone()),
            Prop::String(s) => Some(Data::String(s.clone())),
            Prop::Number(n) => Some(Data::Number(*n)),
            Prop::Bool(b) => Some(Data::Bool(*b)),
            Prop::Function(_) => None,
        }
    }

    pub fn color(&self, name: &str) -> Option<Color> {
        self.string(name).and_then(|c| self.env.resolve(c).ok())
    }

    pub fn palette(&self, name: &str) -> Option<Color> {
        self.env.color(name)
    }

    pub fn dark(&self) -> bool {
        self.env.dark
    }

    pub fn reduced_motion(&self) -> bool {
        self.env.reduced_motion
    }

    pub fn handler(&self, name: &str) -> Option<Handler> {
        match self.get(name) {
            Some(Prop::Function(h)) => Some(h.clone()),
            _ => None,
        }
    }

    pub fn on_press(&self, el: El, name: &str) -> El {
        let el = self.on_press_with(el, name, Vec::new());
        if self.flag("menuTrigger") && self.handler(name).is_some() {
            el.press_on_down()
        } else {
            el
        }
    }

    pub fn on_press_with(&self, el: El, name: &str, fields: Vec<(&'static str, Data)>) -> El {
        let key = self.key();
        match self.handler(name) {
            Some(h) => {
                let mut el = el;
                (self.attach.press)(&mut el, h.0, key, fields.into());
                el
            }
            None => el,
        }
    }

    pub fn press_later(&self, name: &str) -> Option<Press> {
        let key = self.key();
        self.handler(name).map(|h| Press {
            cb: h.0,
            attach: self.attach,
            key,
        })
    }

    pub fn on_hover(&self, el: El, name: &str) -> El {
        let key = self.key();
        match self.handler(name) {
            Some(h) => (self.attach.hover)(el, h.0, key),
            None => el,
        }
    }
}

/// Registers every host node on the `@rune/ui` object.
pub(crate) fn install_host_nodes(ctx: &mut HostCtx<'_>, ui: Val, nodes: &[HostNode]) {
    for (index, node) in nodes.iter().enumerate() {
        let fn_val = ctx.new_local_fn(&node.name, move |ctx, args| ui_host(ctx, args, index));
        ctx.obj_set_str(ui, &node.name, fn_val);
    }
}

#[derive(Clone, Copy)]
enum ArgKind {
    Props(Val),
    El(u64),
    Array(Val),
    Nullish,
    Other,
}

#[derive(Clone, Copy)]
enum ChildrenArg {
    El(u64),
    Array(Val),
}

#[inline]
fn classify_arg(ctx: &HostCtx<'_>, v: Val) -> ArgKind {
    if v.is_nullish() {
        ArgKind::Nullish
    } else if ctx.is_array(v) {
        ArgKind::Array(v)
    } else if is_props_obj(ctx, v) {
        match unwrap_handle(ctx, v) {
            Some(h) => ArgKind::El(h),
            None => ArgKind::Props(v),
        }
    } else {
        ArgKind::Other
    }
}

fn ui_host(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> Result<Val, Val> {
    let lead = args.get(0).is_str();
    let content = lead.then(|| ctx.as_str(args.get(0)).unwrap_or_default());
    let first = usize::from(lead);

    let (env, attach, node) = match top(|frame| {
        let node = frame.env.nodes.get(index).cloned();
        (frame.env.clone(), frame.attach, node)
    }) {
        Some(found) => found,
        None => return Err(ctx.error("ui nodes can only be built while rendering")),
    };

    let k0 = classify_arg(ctx, args.get(first));
    let k1 = classify_arg(ctx, args.get(first + 1));
    let k2 = classify_arg(ctx, args.get(first + 2));
    let (props_val, over_val, children_arg) = match (k0, k1, k2) {
        (ArgKind::Props(p0), ArgKind::Props(p1), ArgKind::El(h)) => {
            (Some(p0), Some(p1), Some(ChildrenArg::El(h)))
        }
        (ArgKind::Props(p0), ArgKind::Props(p1), ArgKind::Array(a)) => {
            (Some(p0), Some(p1), Some(ChildrenArg::Array(a)))
        }
        (ArgKind::Props(p0), ArgKind::Nullish, ArgKind::El(h)) => {
            (Some(p0), None, Some(ChildrenArg::El(h)))
        }
        (ArgKind::Props(p0), ArgKind::Nullish, ArgKind::Array(a)) => {
            (Some(p0), None, Some(ChildrenArg::Array(a)))
        }
        (ArgKind::Props(p0), ArgKind::Props(p1), _) => (Some(p0), Some(p1), None),
        (ArgKind::Props(p0), ArgKind::El(h), _) => (Some(p0), None, Some(ChildrenArg::El(h))),
        (ArgKind::Props(p0), ArgKind::Array(a), _) => (Some(p0), None, Some(ChildrenArg::Array(a))),
        (ArgKind::Props(p0), _, _) => (Some(p0), None, None),
        (ArgKind::Nullish, ArgKind::Props(p1), ArgKind::El(h)) => {
            (Some(p1), None, Some(ChildrenArg::El(h)))
        }
        (ArgKind::Nullish, ArgKind::Props(p1), ArgKind::Array(a)) => {
            (Some(p1), None, Some(ChildrenArg::Array(a)))
        }
        (ArgKind::Nullish, ArgKind::Props(p1), _) => (Some(p1), None, None),
        (ArgKind::El(h), _, _) => (None, None, Some(ChildrenArg::El(h))),
        (ArgKind::Array(a), _, _) => (None, None, Some(ChildrenArg::Array(a))),
        (ArgKind::Nullish, ArgKind::El(h), _) => (None, None, Some(ChildrenArg::El(h))),
        (ArgKind::Nullish, ArgKind::Array(a), _) => (None, None, Some(ChildrenArg::Array(a))),
        (ArgKind::Nullish, ArgKind::Nullish, ArgKind::El(h)) => {
            (None, None, Some(ChildrenArg::El(h)))
        }
        (ArgKind::Nullish, ArgKind::Nullish, ArgKind::Array(a)) => {
            (None, None, Some(ChildrenArg::Array(a)))
        }
        _ => (None, None, None),
    };

    let built = (|| -> Result<u64, String> {
        let node = node.ok_or("unknown host node")?;

        let mut budget = crate::data::MAX_VALUES;
        let mut entries = Vec::new();
        if let Some(p) = props_val {
            collect_host_props(ctx, p, &env, &mut budget, &mut entries);
        }
        if let Some(p) = over_val {
            collect_host_props(ctx, p, &env, &mut budget, &mut entries);
        }

        let children = match children_arg {
            None => Vec::new(),
            Some(ChildrenArg::El(h)) => top(|frame| frame.take(h))
                .ok_or("ui nodes can only be built while rendering")?
                .map(|el| vec![el])?,
            Some(ChildrenArg::Array(arr)) => top(|frame| take_children(ctx, arr, frame))
                .ok_or("ui nodes can only be built while rendering")??,
        };

        let mut node_args = NodeArgs {
            content,
            entries,
            children,
            attach,
            env,
            used: Cell::new(0),
        };
        let el = (node.build)(&mut node_args).map_err(|e| format!("ui.{}: {e}", node.name))?;
        build_from(ctx, el, &node_args, &node, over_val.is_some())
    })();

    let handle = built.map_err(|msg| ctx.error(&msg))?;
    Ok(wrap_handle(ctx, handle))
}

fn collect_host_props(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    env: &Env,
    budget: &mut usize,
    out: &mut Vec<HostEntry>,
) {
    let mut fn_entries: Vec<(usize, Val)> = Vec::new();
    ctx.obj_for_each(obj, |k, v| {
        let prop = if v.is_nullish() {
            None
        } else if let Some(b) = v.as_bool() {
            Some(Prop::Bool(b))
        } else if let Some(n) = v.as_f64() {
            Some(Prop::Number(n))
        } else if let Some(s) = ctx.as_str(v) {
            Some(Prop::String(s))
        } else if ctx.is_fn(v) {
            fn_entries.push((out.len(), v));
            None // populated below once ctx borrow ends
        } else {
            Some(Prop::Data(Data::from_val_budget(ctx, v, budget)))
        };
        out.push(HostEntry {
            name: k.to_owned(),
            prop,
            raw: v,
        });
    });
    for (idx, fv) in fn_entries {
        if let Some(cb) = env.reference(ctx, fv) {
            out[idx].prop = Some(Prop::Function(Handler(cb)));
        }
    }
}

fn build_from(
    ctx: &HostCtx<'_>,
    el: El,
    args: &NodeArgs,
    node: &HostNode,
    has_override: bool,
) -> Result<u64, String> {
    top(|frame| {
        let Frame { arena, attach, env } = frame;
        let slot = arena.alloc(el)?;
        let mut p = Props::new(env);
        let el = arena.get_mut(slot);
        for (idx, entry) in args.entries.iter().enumerate() {
            let name = entry.name.as_str();
            let own = args.is_used(idx, name, has_override);
            let is_unknown = |n: &str| !own && node.known.as_ref().is_some_and(|known| !known(n));
            match props::atom(name) {
                Some(
                    Atom::OnPress
                    | Atom::OnHover
                    | Atom::OnMiddlePress
                    | Atom::OnDrag
                    | Atom::OnLink
                    | Atom::OnScroll,
                ) => {
                    if is_unknown(name) {
                        super::unknown_prop(env, Some(&node.name), name)?;
                    }
                }
                Some(atom) if !own => match atom {
                    Atom::Corners
                    | Atom::Pin
                    | Atom::Origin
                    | Atom::Offset
                    | Atom::PressOffset
                    | Atom::Gradient => {
                        p.decode_val(el, ctx, atom, entry.raw, env, false)?;
                    }
                    _ => match &entry.prop {
                        None if entry.raw.is_nullish() => {}
                        None => {
                            p.decode_val(el, ctx, atom, entry.raw, env, false)?;
                        }
                        Some(Prop::Bool(b)) => {
                            p.decode(el, atom, Value::Bool(*b), env, false)?;
                        }
                        Some(Prop::Number(n)) => {
                            p.decode(el, atom, Value::Num(*n), env, false)?;
                        }
                        Some(Prop::String(s)) => {
                            p.decode(el, atom, Value::Str(s.as_str()), env, false)?;
                        }
                        Some(Prop::Data(_) | Prop::Function(_)) => {
                            p.decode_val(el, ctx, atom, entry.raw, env, false)?;
                        }
                    },
                },
                None if is_unknown(name) => {
                    super::unknown_prop(env, Some(&node.name), name)?;
                }
                _ => {}
            }
        }
        p.finish(arena.get_mut(slot), env, false, None, attach);
        Ok(arena.handle(slot))
    })
    .unwrap_or_else(|| Err("ui nodes can only be built while rendering".into()))
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
