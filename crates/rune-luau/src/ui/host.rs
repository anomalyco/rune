//! Nodes an app adds to `ui`: `ui.<name>(props?, children?)`, `ui.<name>(content, props?)` or
//! `ui.<name>(props, node)`, built by the app from [`NodeArgs`]; a second props table after the
//! first lays its props over it (`ui.icon("copy", STYLE, { color = ink })`). The standard layout
//! props (`w`, `pad`, `key`, `label`, ...) apply after the app's build, except the ones it read.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::os::raw::c_int;
use std::rc::Rc;

use mlua::ffi;
use rune::{Color, El};

use super::nodes::{keyed, take_children};
use super::props::{self, Atom, Props, Value};
use super::{Callback, Env, Frame, guard, top};
use crate::Data;

type BuildNode = dyn Fn(&mut NodeArgs) -> Result<El, String>;

/// The props a node has, asked by name ([`HostNode::props`]).
type KnownProps = dyn Fn(&str) -> bool;

/// A node an app adds to `ui`: `ui.<name>(props, children)` calls `build` with the props as
/// [`NodeArgs`]. Use it for native views a script places (a code view, a terminal) and for the
/// app's own controls (a button, a switch).
#[derive(Clone)]
pub struct HostNode {
    pub(crate) name: String,
    pub(crate) build: Rc<BuildNode>,
    /// The props the node has ([`HostNode::props`]): a key that is neither one of them nor a
    /// standard prop is unknown ([`super::unknown_prop`]).
    known: Option<Rc<KnownProps>>,
}

impl HostNode {
    pub fn new(name: impl Into<String>, build: impl Fn(&mut NodeArgs) -> Result<El, String> + 'static) -> Self {
        HostNode { name: name.into(), build: Rc::new(build), known: None }
    }

    /// The props the node has, as its contract lists them. With it, a script's prop that is
    /// neither one of these nor a standard prop is an error in debug builds and a warning (once
    /// per script) in release, instead of being dropped without a word. Without it the node's
    /// unknown props go unreported, as a prop its build reads only sometimes can't be told apart.
    pub fn props(mut self, known: impl Fn(&str) -> bool + 'static) -> Self {
        self.known = Some(Rc::new(known));
        self
    }
}

/// A host node's arguments: a leading string (`ui.icon("copy", props)`), its props and its
/// children (an array, or one node: `ui.settingsRow(props, control)`).
pub struct NodeArgs {
    content: Option<String>,
    props: Vec<(Key, Prop)>,
    pub children: Vec<El>,
    attach: &'static super::Attach,
    env: Rc<Env>,
    /// Props the build read, by index in `props` (past 64 all count as read): the standard pass
    /// leaves them alone.
    used: Cell<u64>,
}

/// A prop's name: the bytes of the key string in the props table. The table sits on the Luau
/// stack for the whole host node call, which is a `NodeArgs`'s whole life, and keeps it alive.
struct Key(*const u8, usize);

impl Key {
    fn as_str(&self) -> &str {
        // SAFETY: as the type says; `host_props` only makes keys of UTF-8 strings.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.0, self.1)) }
    }
}

/// One prop a host node received.
#[derive(Clone)]
pub enum Prop {
    Bool(bool),
    Number(f64),
    String(String),
    /// A table, as plain data.
    Data(Data),
    /// A function; [`NodeArgs::on_press`] attaches it.
    Function(Handler),
}

/// A script function a host node can run on press.
#[derive(Clone)]
pub struct Handler(Rc<Callback>);

/// A script function a host node keeps past its build ([`NodeArgs::press_later`]): each element
/// it attaches to runs it on press, with that element's own event fields.
#[derive(Clone)]
pub struct Press {
    cb: Rc<Callback>,
    attach: &'static super::Attach,
    key: Option<Rc<str>>,
}

impl Press {
    /// Runs the function when `el` is pressed, with `fields` added to its `press` event.
    pub fn attach(&self, el: El, fields: Vec<(&'static str, Data)>) -> El {
        let mut el = el;
        (self.attach.press)(&mut el, self.cb.clone(), self.key.clone(), fields.into());
        el
    }

    /// Runs the function now, as a `press` of the node with `fields` added to its event: for
    /// input the host node takes itself, such as a key its element handles (`El::on_key`), where
    /// there is no press to attach to.
    pub fn run<S: 'static>(&self, s: &mut S, tx: &mut rune::Tx, fields: Vec<(&'static str, Data)>) {
        super::run_press(s, tx, &self.cb, self.key.as_deref(), &fields.into());
    }
}

impl NodeArgs {
    /// The node's key, which the standard pass applies: reading it here leaves it there.
    fn key(&self) -> Option<Rc<str>> {
        self.props.iter().rev().find_map(|(k, v)| match v {
            Prop::String(s) if k.as_str() == "key" => Some(s.as_str().into()),
            _ => None,
        })
    }

    /// The leading string argument, if the node was called with one.
    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    /// Prop `name`: from the props laid over a style, else from the style.
    pub fn get(&self, name: &str) -> Option<&Prop> {
        let i = self.props.iter().rposition(|(k, _)| k.as_str() == name)?;
        if i < 64 {
            self.used.set(self.used.get() | 1 << i);
        }
        Some(&self.props[i].1)
    }

    /// The names of the props the build read.
    fn read(&self) -> impl Iterator<Item = &str> {
        let used = self.used.get();
        self.props.iter().enumerate().filter(move |(i, _)| *i >= 64 || used & (1 << i) != 0).map(|(_, (k, _))| k.as_str())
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

    /// A table prop as plain data (a string or number prop too).
    pub fn data(&self, name: &str) -> Option<Data> {
        match self.get(name)? {
            Prop::Data(d) => Some(d.clone()),
            Prop::String(s) => Some(Data::String(s.clone())),
            Prop::Number(n) => Some(Data::Number(*n)),
            Prop::Bool(b) => Some(Data::Bool(*b)),
            Prop::Function(_) => None,
        }
    }

    /// The colour prop `name` names (a palette name or `ui.hex`), resolved for this render.
    pub fn color(&self, name: &str) -> Option<Color> {
        self.string(name).and_then(|c| self.env.resolve(c).ok())
    }

    /// Palette colour `name`, resolved for this render.
    pub fn palette(&self, name: &str) -> Option<Color> {
        self.env.color(name)
    }

    /// Whether the render is for the dark appearance.
    pub fn dark(&self) -> bool {
        self.env.dark
    }

    /// Whether the render is under reduced motion ([`rune::Cx::is_reduced_motion`]).
    ///
    /// ```
    /// use rune_luau::HostNode;
    ///
    /// let _node = HostNode::new("badge", |args| {
    ///     let label = if args.reduced_motion() { "Still" } else { "Animated" };
    ///     Ok(rune::text(label))
    /// });
    /// ```
    pub fn reduced_motion(&self) -> bool {
        self.env.reduced_motion
    }

    /// The script function in prop `name`.
    pub fn handler(&self, name: &str) -> Option<Handler> {
        match self.get(name) {
            Some(Prop::Function(h)) => Some(h.clone()),
            _ => None,
        }
    }

    /// Runs the script function in prop `name` when `el` is pressed; with `menuTrigger = true`, a
    /// mouse runs it as the button goes down (`El::press_on_down`), as on a `ui` node.
    pub fn on_press(&self, el: El, name: &str) -> El {
        let el = self.on_press_with(el, name, Vec::new());
        if self.flag("menuTrigger") && self.handler(name).is_some() { el.press_on_down() } else { el }
    }

    /// Runs the script function in prop `name` when `el` is pressed, with `fields` added to its
    /// event (`checked` for a switch).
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

    /// The script function in prop `name`, kept to run on a press of elements the node builds
    /// later, such as the rows of a virtual list it makes.
    pub fn press_later(&self, name: &str) -> Option<Press> {
        let key = self.key();
        self.handler(name).map(|h| Press { cb: h.0, attach: self.attach, key })
    }

    /// Runs the script function in prop `name` as the pointer enters and leaves `el`.
    pub fn on_hover(&self, el: El, name: &str) -> El {
        let key = self.key();
        match self.handler(name) {
            Some(h) => (self.attach.hover)(el, h.0, key),
            None => el,
        }
    }
}

/// `ui.<host node>(...)`: upvalue 1 is the node's index in the script's host nodes.
pub(crate) unsafe extern "C-unwind" fn ui_host(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: reads this C function's arguments and upvalue.
    unsafe {
        let index = ffi::lua_tointegerx(state, ffi::lua_upvalueindex(1), std::ptr::null_mut()) as usize;
        let lead = ffi::lua_type(state, 1) == ffi::LUA_TSTRING;
        let content = lead.then(|| match props::read(state, 1) {
            Value::Str(s) => s.to_owned(),
            _ => String::new(),
        });
        let first = if lead { 2 } else { 1 };
        let props_at = if ffi::lua_type(state, first) == ffi::LUA_TTABLE { first } else { 0 };
        // Props laid over a style: `ui.icon("copy", STYLE, { color = ink })`.
        let over_at = if props_at > 0 && ffi::lua_type(state, first + 1) == ffi::LUA_TTABLE && keyed(state, first + 1) { first + 1 } else { 0 };
        let next = if over_at > 0 { over_at + 1 } else { first + 1 };
        let children_at = match ffi::lua_type(state, next) {
            ffi::LUA_TTABLE | ffi::LUA_TLIGHTUSERDATA => next,
            _ => 0,
        };
        guard(state, || {
            let args = top(|frame| -> Result<NodeArgs, String> {
                let mut budget = crate::data::MAX_VALUES;
                let mut props = if props_at > 0 { host_props(state, props_at, frame, &mut budget)? } else { Vec::new() };
                if over_at > 0 {
                    props.extend(host_props(state, over_at, frame, &mut budget)?);
                }
                let children = match children_at {
                    0 => Vec::new(),
                    at if ffi::lua_type(state, at) == ffi::LUA_TLIGHTUSERDATA => vec![frame.take(ffi::lua_tolightuserdata(state, at))?],
                    at => take_children(state, at, frame)?,
                };
                Ok(NodeArgs { content, props, children, attach: frame.attach, env: frame.env.clone(), used: Cell::new(0) })
            });
            let mut args = args.ok_or("ui nodes can only be built while rendering")??;
            let node = top(|frame| frame.env.nodes.get(index).cloned()).flatten().ok_or("unknown host node")?;
            let el = (node.build)(&mut args).map_err(|e| format!("ui.{}: {e}", node.name))?;
            // Standard layout props still apply, after the host's own.
            build_from(state, el, [props_at, over_at], &args, &node)
        })
    }
}

unsafe fn build_from(state: *mut ffi::lua_State, el: El, tables: [c_int; 2], args: &NodeArgs, node: &HostNode) -> Result<c_int, String> {
    top(|frame| {
        let Frame { arena, attach, env } = frame;
        let slot = arena.alloc(el)?;
        let mut p = Props::new(env);
        for props_at in tables.into_iter().filter(|&at| at > 0) {
            let el = arena.get_mut(slot);
            // SAFETY: walks the props table again, decoding the standard props the build left.
            unsafe {
                let mut iter = 0;
                while {
                    iter = ffi::lua_rawiter(state, props_at, iter);
                    iter >= 0
                } {
                    let key = match props::read(state, -2) {
                        Value::Str(k) => Some(k),
                        _ => None,
                    };
                    let own = key.is_some_and(|k| args.read().any(|u| u == k));
                    // Neither read by the build nor in the node's listed props.
                    let unknown = |name: &str| !own && node.known.as_ref().is_some_and(|known| !known(name));
                    match props::key_atom(state, -2) {
                        // The build attaches the handlers it takes; one it didn't read is unknown.
                        Ok(Atom::OnPress | Atom::OnHover | Atom::OnMiddlePress | Atom::OnDrag | Atom::OnLink | Atom::OnScroll) => {
                            if let Some(k) = key
                                && unknown(k)
                            {
                                super::unknown_prop(env, Some(&node.name), k)?;
                            }
                        }
                        Ok(atom) if !own => p.decode_at(el, state, atom, -1, env, false)?,
                        Err(name) if unknown(name) => super::unknown_prop(env, Some(&node.name), name)?,
                        _ => {}
                    }
                    ffi::lua_settop(state, -3);
                }
            }
        }
        p.finish(arena.get_mut(slot), env, false, None, attach);
        let handle = arena.handle(slot);
        // SAFETY: pushes the handle as this C function's result.
        unsafe { ffi::lua_pushlightuserdata(state, handle) };
        Ok(1)
    })
    .unwrap_or_else(|| Err("ui nodes can only be built while rendering".into()))
}

unsafe fn host_props(
    state: *mut ffi::lua_State,
    idx: c_int,
    frame: &Frame,
    budget: &mut usize,
) -> Result<Vec<(Key, Prop)>, String> {
    let mut out = Vec::new();
    // SAFETY: walks the table at `idx`, popping each value.
    unsafe {
        let mut iter = 0;
        while {
            iter = ffi::lua_rawiter(state, idx, iter);
            iter >= 0
        } {
            let key = match props::read(state, -2) {
                Value::Str(s) => Some(Key(s.as_ptr(), s.len())),
                _ => None,
            };
            let value = match props::read(state, -1) {
                Value::Bool(b) => Some(Prop::Bool(b)),
                Value::Num(n) => Some(Prop::Number(n)),
                Value::Str(s) => Some(Prop::String(s.to_owned())),
                Value::Func => Some(Prop::Function(Handler(frame.env.reference(state, -1)))),
                Value::Other("table") => Some(Prop::Data(crate::data::from_stack_budget(state, -1, budget))),
                Value::Nil | Value::Other(_) => None,
            };
            if let (Some(k), Some(v)) = (key, value) {
                out.push((k, v));
            }
            ffi::lua_settop(state, -3);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
