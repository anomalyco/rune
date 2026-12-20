//! Host-defined `ui.<name>` nodes built directly from JS props and children via [`NodeArgs`].

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Val};
use crate::handle::PinGuard;
use rune::{Color, El, HasPopup};
use rune_core::fx::FxHashMap;

use super::atoms::PropName;
use super::nodes::{is_props_obj, take_children};
use super::props::{Atom, Props, Value, format_num};
use super::{Callback, Env, Frame, TEMPLATES_CAP, top, unwrap_handle, wrap_handle};
use crate::Data;

type BuildNode = dyn Fn(&mut NodeArgs) -> Result<El, String>;
type KnownProps = dyn Fn(&str) -> bool;

/// A node an app adds to `@rune/ui`: `ui.<name>(props?, children?)` or `ui.<name>(content, props?, children?)`.
#[derive(Clone)]
pub struct HostNode {
    pub(crate) name: Rc<str>,
    pub(crate) build: Rc<BuildNode>,
    known: Option<Rc<KnownProps>>,
}

impl HostNode {
    pub fn new(
        name: impl Into<String>,
        build: impl Fn(&mut NodeArgs) -> Result<El, String> + 'static,
    ) -> Self {
        HostNode {
            name: name.into().into(),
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

/// Maximum entries in one frozen host props object eligible for [`HostTemplates`].
const MAX_CACHED_ENTRIES: usize = 256;

/// Maximum nested [`Data`] values in one frozen host props object eligible for [`HostTemplates`].
const MAX_CACHED_DATA_VALUES: usize = 256;

/// Mirrors `crate::data::MAX_DEPTH` so checked conversion matches [`Data::from_val_budget`].
const DATA_MAX_DEPTH: usize = 64;

struct HostEntry {
    name: PropName,
    prop: Option<Prop>,
    raw: Val,
}

pub(super) struct CachedEntry {
    pub(super) name: PropName,
    pub(super) prop: Option<Prop>,
}

pub(super) struct HostTemplate {
    pub(super) entries: Rc<[CachedEntry]>,
    budget_used: usize,
    pub(super) _pinned: Rc<PinGuard>,
}

/// Per-VM cache of decoded `Object.freeze(...)` props objects for custom [`HostNode`]s.
///
/// Keyed by monotonic `obj_id` while the object stays GC-rooted through [`PinGuard`], bounded by
/// `TEMPLATES_CAP`, and flushed when `env.salt` changes (palette/shadow/reduced-motion updates,
/// render errors) or when [`super::Templates::clear`] runs. Only purely static, deeply frozen
/// data entries without JS functions, byte buffers, exotic values, or object-valued complex atoms
/// enter this cache; palette tokens remain unresolved strings and resolve per render against `env`.
#[derive(Default)]
pub(crate) struct HostTemplates {
    pub(super) entries: FxHashMap<u64, HostTemplate>,
    salt: u64,
    #[cfg(test)]
    #[cfg(feature = "compiler")]
    stats: (u64, u64), // (hits, misses)
}

impl HostTemplates {
    pub(crate) fn sync_salt(&mut self, salt: u64) {
        if self.salt != salt {
            self.clear();
            self.salt = salt;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.trim();
    }

    fn get(&mut self, id: u64, salt: u64, budget: usize) -> Option<(Rc<[CachedEntry]>, usize)> {
        self.sync_salt(salt);
        if let Some(t) = self.entries.get(&id)
            && t.budget_used <= budget
        {
            #[cfg(test)]
            #[cfg(feature = "compiler")]
            {
                self.stats.0 += 1;
            }
            return Some((Rc::clone(&t.entries), t.budget_used));
        }
        #[cfg(test)]
        #[cfg(feature = "compiler")]
        {
            self.stats.1 += 1;
        }
        None
    }

    fn put(
        &mut self,
        id: u64,
        salt: u64,
        entries: Rc<[CachedEntry]>,
        budget_used: usize,
        pinned: Rc<PinGuard>,
    ) {
        self.sync_salt(salt);
        if self.entries.len() >= TEMPLATES_CAP && !self.entries.contains_key(&id) {
            self.entries.clear();
        }
        self.entries.insert(
            id,
            HostTemplate { entries, budget_used, _pinned: pinned },
        );
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn stats(&self) -> (usize, u64, u64) {
        (self.entries.len(), self.stats.0, self.stats.1)
    }
}

enum HostEntries {
    Empty,
    Cached(Rc<[CachedEntry]>),
    Owned(Vec<HostEntry>),
}

impl HostEntries {
    #[inline]
    fn len(&self) -> usize {
        match self {
            HostEntries::Empty => 0,
            HostEntries::Cached(s) => s.len(),
            HostEntries::Owned(v) => v.len(),
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> (&str, Option<&Prop>) {
        match self {
            HostEntries::Cached(s) => (s[idx].name.as_str(), s[idx].prop.as_ref()),
            HostEntries::Owned(v) => (v[idx].name.as_str(), v[idx].prop.as_ref()),
            HostEntries::Empty => ("", None),
        }
    }

    #[inline]
    fn rposition_some(&self, name: &str) -> Option<(usize, &Prop)> {
        (0..self.len()).rev().find_map(|i| {
            let (k, p) = self.get(i);
            (k == name).then_some(p).flatten().map(|p| (i, p))
        })
    }

    #[inline]
    fn has_true(&self, name: &str) -> bool {
        (0..self.len()).any(|i| matches!(self.get(i), (k, Some(Prop::Bool(true))) if k == name))
    }

    #[inline]
    fn find_key(&self) -> Option<Rc<str>> {
        (0..self.len()).rev().find_map(|i| {
            let (name, prop) = match self {
                HostEntries::Cached(s) => (&s[i].name, s[i].prop.as_ref()),
                HostEntries::Owned(v) => (&v[i].name, v[i].prop.as_ref()),
                HostEntries::Empty => return None,
            };
            match (name, prop) {
                (PropName::Atom(Atom::Key), Some(Prop::String(s))) => Some(s.as_str().into()),
                (PropName::Atom(Atom::Key), Some(Prop::Number(n))) => Some(format_num(*n).into()),
                _ => None,
            }
        })
    }

    #[inline]
    fn any_used(&self, offset: usize, name: &str, used: u64) -> bool {
        (0..self.len()).any(|i| {
            let (k, p) = self.get(i);
            let idx = offset + i;
            k == name && ((idx >= 64 && p.is_some()) || (idx < 64 && (used & (1 << idx)) != 0))
        })
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    fn cached_rc(&self) -> Option<Rc<[CachedEntry]>> {
        match self {
            HostEntries::Cached(rc) => Some(Rc::clone(rc)),
            HostEntries::Empty | HostEntries::Owned(_) => None,
        }
    }
}

/// Arguments received by a [`HostNode`]'s builder callback.
pub struct NodeArgs {
    content: Option<String>,
    base: HostEntries,
    over: HostEntries,
    pub children: Vec<El>,
    attach: &'static super::Attach,
    pub(super) env: Rc<Env>,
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
        super::run_event(s, tx, &self.cb, "press", self.key.clone(), fields.into());
    }
}

/// A JS callback kept past the host node's build so custom `El` or menu callbacks can invoke it
/// with an explicit event `kind` and fields.
#[derive(Clone)]
pub struct Invoker {
    cb: Rc<Callback>,
    key: Option<Rc<str>>,
}

impl Invoker {
    /// Invokes the JS callback with `ev.kind` set to `kind`, base fields (`key`, `shift`, `alt`,
    /// `mod`), and `fields` written afterwards (so entries in `fields` can override the base
    /// fields). Runs through [`crate::EventRouter`] and [`crate::ScriptOptions::around`] like
    /// [`Press::run`].
    pub fn run<S: 'static>(
        &self,
        s: &mut S,
        tx: &mut rune::Tx,
        kind: &'static str,
        fields: Vec<(&'static str, Data)>,
    ) {
        super::run_event(s, tx, &self.cb, kind, self.key.clone(), fields.into());
    }
}

impl NodeArgs {
    fn key(&self) -> Option<Rc<str>> {
        self.over.find_key().or_else(|| self.base.find_key())
    }

    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    pub fn get(&self, name: &str) -> Option<&Prop> {
        let (i, prop) = if let Some((oi, prop)) = self.over.rposition_some(name) {
            (self.base.len() + oi, prop)
        } else {
            self.base.rposition_some(name)?
        };
        if i < 64 {
            self.used.set(self.used.get() | (1 << i));
        }
        Some(prop)
    }

    fn has_true(&self, name: &str) -> bool {
        self.over.has_true(name) || self.base.has_true(name)
    }

    #[inline]
    fn is_used(&self, idx: usize, name: &str, has_override: bool) -> bool {
        let used = self.used.get();
        if idx < 64 && (used & (1 << idx)) != 0 {
            return true;
        }
        let base_len = self.base.len();
        if !has_override && base_len + self.over.len() <= 64 {
            return false;
        }
        self.base.any_used(0, name, used) || self.over.any_used(base_len, name, used)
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
            el.press_on_down().has_popup(HasPopup::Menu)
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

    /// Captures a JS function prop as an [`Invoker`] so custom `El` or menu callbacks can fire it
    /// later via [`Invoker::run`] with an explicit `ev.kind` and fields (written after `key`,
    /// `shift`, `alt`, and `mod`, and routed through [`crate::EventRouter`] /
    /// [`crate::ScriptOptions::around`] like [`Self::press_later`]).
    pub fn event_later(&self, name: &str) -> Option<Invoker> {
        let key = self.key();
        self.handler(name).map(|h| Invoker { cb: h.0, key })
    }

    fn attach_handler(
        &self,
        el: El,
        name: &str,
        hook: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    ) -> El {
        match self.handler(name) {
            Some(h) => hook(el, h.0, self.key()),
            None => el,
        }
    }

    pub fn on_hover(&self, el: El, name: &str) -> El {
        self.attach_handler(el, name, self.attach.hover)
    }

    pub fn on_middle_press(&self, el: El, name: &str) -> El {
        self.attach_handler(el, name, self.attach.middle)
    }

    pub fn on_drag(&self, el: El, name: &str) -> El {
        self.attach_handler(el, name, self.attach.drag)
    }

    pub fn on_link(&self, el: El, name: &str) -> El {
        self.attach_handler(el, name, self.attach.link)
    }

    /// Attaches a scroll handler when `scrollX` or `scrollY` is enabled, leaving them unconsumed.
    pub fn on_scroll(&self, el: El, name: &str) -> El {
        let Some(h) = self.handler(name) else {
            return el;
        };
        // Matches `props/decode.rs`, enabling scroll axes additively without clearing on `false`.
        if self.has_true("scrollY") || self.has_true("scrollX") {
            (self.attach.scroll)(el, h.0, self.key())
        } else {
            el
        }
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
    } else if let Some(h) = unwrap_handle(v) {
        ArgKind::El(h)
    } else if ctx.is_array(v) {
        ArgKind::Array(v)
    } else if is_props_obj(ctx, v) {
        ArgKind::Props(v)
    } else {
        ArgKind::Other
    }
}

pub(crate) fn ui_host(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
) -> Result<Val, Val> {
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
        let base = match props_val {
            Some(p) => resolve_host_props(ctx, p, &env, &mut budget),
            None => HostEntries::Empty,
        };
        let over = match over_val {
            Some(p) => resolve_host_props(ctx, p, &env, &mut budget),
            None => HostEntries::Empty,
        };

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
            base,
            over,
            children,
            attach,
            env,
            used: Cell::new(0),
        };
        let el = (node.build)(&mut node_args).map_err(|e| format!("ui.{}: {e}", node.name))?;
        build_from(ctx, el, &node_args, &node, over_val.is_some())
    })();

    if built.is_err() { top(|f| f.drop_taken_scrolls()); }
    let handle = built.map_err(|msg| ctx.error(&msg))?;
    Ok(wrap_handle(handle))
}

#[inline]
fn is_complex_atom(atom: Atom) -> bool {
    matches!(
        atom,
        Atom::Corners | Atom::Pin | Atom::Origin | Atom::Offset | Atom::PressOffset | Atom::Gradient
    )
}

fn resolve_host_props(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    env: &Env,
    budget: &mut usize,
) -> HostEntries {
    let cache_id = if ctx.obj_is_frozen(obj) {
        ctx.obj_id(obj)
    } else {
        None
    };

    if let Some(id) = cache_id
        && let Some((entries, budget_used)) =
            env.templates.borrow_mut().host.get(id, env.salt, *budget)
    {
        *budget -= budget_used;
        return HostEntries::Cached(entries);
    }

    let mut owned = Vec::new();
    let start_budget = *budget;
    let cacheable = collect_host_props(ctx, obj, env, budget, cache_id.is_some(), &mut owned);
    let budget_used = start_budget - *budget;

    if cacheable
        && let Some(id) = cache_id
        && owned.len() <= MAX_CACHED_ENTRIES
        && budget_used <= MAX_CACHED_DATA_VALUES
        && let Some(root) = ctx.pin_val(obj).root()
    {
        let entries: Rc<[CachedEntry]> = owned
            .into_iter()
            .map(|e| CachedEntry {
                name: e.name,
                prop: e.prop,
            })
            .collect();
        let pinned = PinGuard::new(Some(root), env.vm, ctx.garbage());
        env.templates
            .borrow_mut()
            .host
            .put(id, env.salt, Rc::clone(&entries), budget_used, pinned);
        return HostEntries::Cached(entries);
    }

    HostEntries::Owned(owned)
}

fn collect_host_props(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    env: &Env,
    budget: &mut usize,
    want_cache: bool,
    out: &mut Vec<HostEntry>,
) -> bool {
    let mut fn_entries: Vec<(usize, Val)> = Vec::new();
    let mut cacheable = want_cache;
    let cache_floor = (*budget).saturating_sub(MAX_CACHED_DATA_VALUES);
    ctx.obj_for_each_ui_prop(obj, |atom, k, v| {
        if cacheable && out.len() >= MAX_CACHED_ENTRIES {
            cacheable = false;
        }
        let prop = if v.is_nullish() {
            None
        } else if let Some(b) = v.as_bool() {
            Some(Prop::Bool(b))
        } else if let Some(n) = v.as_f64() {
            Some(Prop::Number(n))
        } else if let Some(s) = ctx.as_str(v) {
            Some(Prop::String(s))
        } else if ctx.is_fn(v) {
            cacheable = false;
            fn_entries.push((out.len(), v));
            None // populated below once ctx borrow ends
        } else {
            if cacheable && atom.is_some_and(is_complex_atom) {
                cacheable = false;
            }
            let data = if cacheable {
                data_from_val_checked(ctx, v, 0, budget, cache_floor, &mut cacheable)
            } else {
                Data::from_val_budget(ctx, v, budget)
            };
            Some(Prop::Data(data))
        };
        out.push(HostEntry {
            name: PropName::from_entry(atom, k),
            prop,
            raw: v,
        });
    });
    for (idx, fv) in fn_entries {
        if let Some(cb) = env.reference(ctx, fv) {
            out[idx].prop = Some(Prop::Function(Handler(cb)));
        }
    }
    cacheable && !ctx.is_fatal()
}

/// Converts a live JS value to [`Data`] matching [`Data::from_val_budget`], while setting
/// `cacheable = false` if any reachable value is non-frozen, a function, raw bytes, exotic
/// (`SlotKind::Other`), truncated by depth/budget, or larger than `MAX_CACHED_DATA_VALUES`.
fn data_from_val_checked(
    ctx: &HostCtx<'_>,
    v: Val,
    depth: usize,
    budget: &mut usize,
    cache_floor: usize,
    cacheable: &mut bool,
) -> Data {
    if *budget == 0 {
        *cacheable = false;
        return Data::Nil;
    }
    *budget -= 1;
    if *budget < cache_floor {
        *cacheable = false;
    }
    match v {
        Val::Undefined | Val::Null => return Data::Nil,
        Val::Bool(b) => return Data::Bool(b),
        Val::Num(n) => return v.as_i64().map_or(Data::Number(n), Data::Integer),
        _ => {}
    }
    if let Some(s) = ctx.as_str(v) {
        return Data::String(s);
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        *cacheable = false;
        return Data::Bytes(bytes);
    }
    if depth >= DATA_MAX_DEPTH {
        *cacheable = false;
        return Data::Nil;
    }
    if let Some(len) = ctx.array_len(v) {
        *cacheable = *cacheable && ctx.obj_is_frozen(v);
        let mut items = Vec::with_capacity(len.min(*budget).min(1024));
        for i in 0..len {
            if *budget == 0 {
                *cacheable = false;
                break;
            }
            let elem = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
            items.push(data_from_val_checked(ctx, elem, depth + 1, budget, cache_floor, cacheable));
        }
        return Data::List(items);
    }
    if ctx.is_object(v) {
        *cacheable = *cacheable && ctx.is_plain_object(v) && ctx.obj_is_frozen(v);
        let mut fields = BTreeMap::new();
        ctx.obj_for_each(v, |k, val| {
            if *budget == 0 || ctx.is_fn(val) {
                *cacheable = false;
                return;
            }
            if val.is_undefined() {
                return;
            }
            let item = data_from_val_checked(ctx, val, depth + 1, budget, cache_floor, cacheable);
            fields.insert(k.to_owned(), item);
        });
        return Data::Map(fields);
    }
    // Functions inside arrays, `Val::Token` handles, and `SlotKind::Other` (symbols, bigints, etc.) are not cached.
    *cacheable = false;
    Data::Nil
}

struct Apply<'a> {
    el: &'a mut El,
    props: &'a mut Props,
    args: &'a NodeArgs,
    node: &'a HostNode,
    env: &'a Env,
    has_override: bool,
}

impl Apply<'_> {
    #[inline]
    fn check_unknown(&self, name: &str, own: bool) -> Result<(), String> {
        if !own && self.node.known.as_ref().is_some_and(|known| !known(name)) {
            super::unknown_prop(self.env, Some(&self.node.name), name)?;
        }
        Ok(())
    }

    fn apply_one(
        &mut self,
        ctx: &HostCtx<'_>,
        idx: usize,
        name: &str,
        atom: Option<Atom>,
        prop: Option<&Prop>,
        raw: Option<Val>,
    ) -> Result<(), String> {
        let own = self.args.is_used(idx, name, self.has_override);
        match atom {
            Some(
                Atom::OnPress
                | Atom::OnHover
                | Atom::OnMiddlePress
                | Atom::OnDrag
                | Atom::OnLink
                | Atom::OnScroll,
            ) => {
                if own {
                    Ok(())
                } else if self.node.known.is_some() {
                    self.check_unknown(name, false)
                } else if prop.is_some() {
                    super::unconsumed_handler(self.env, &self.node.name, name)
                } else {
                    Ok(())
                }
            }
            Some(atom) if !own && !atom.is_rich_only() => {
                if let Some(r) = raw
                    && is_complex_atom(atom)
                {
                    return self.props.decode_val(self.el, ctx, atom, r, self.env, false);
                }
                let val = match (prop, raw) {
                    (None, Some(r)) if !r.is_nullish() => {
                        return self.props.decode_val(self.el, ctx, atom, r, self.env, false);
                    }
                    (None, _) => return Ok(()),
                    (Some(Prop::Bool(b)), _) => Value::Bool(*b),
                    (Some(Prop::Number(n)), _) => Value::Num(*n),
                    (Some(Prop::String(s)), _) => Value::Str(s.as_str()),
                    (Some(Prop::Data(_) | Prop::Function(_)), Some(r)) => {
                        return self.props.decode_val(self.el, ctx, atom, r, self.env, false);
                    }
                    // Complex atoms with object/array values and `SlotKind::Other` are excluded
                    // from caching, so every cached `Prop::Data` is a plain object or array.
                    (Some(Prop::Data(_)), None) => Value::Other("object"),
                    (Some(Prop::Function(_)), None) => {
                        debug_assert!(false, "cached host entry cannot hold Prop::Function");
                        Value::Func
                    }
                };
                self.props.decode(self.el, atom, val, self.env, false)
            }
            _ => self.check_unknown(name, own),
        }
    }

    fn run(&mut self, ctx: &HostCtx<'_>, entries: &HostEntries, offset: usize) -> Result<(), String> {
        match entries {
            HostEntries::Empty => Ok(()),
            HostEntries::Cached(slice) => {
                for (i, e) in slice.iter().enumerate() {
                    self.apply_one(ctx, offset + i, e.name.as_str(), e.name.atom(), e.prop.as_ref(), None)?;
                }
                Ok(())
            }
            HostEntries::Owned(vec) => {
                for (i, e) in vec.iter().enumerate() {
                    self.apply_one(ctx, offset + i, e.name.as_str(), e.name.atom(), e.prop.as_ref(), Some(e.raw))?;
                }
                Ok(())
            }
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
        let Frame { arena, attach, env, staged_scrolls, .. } = frame;
        let slot = arena.alloc(el)?;
        super::reparent_taken_scrolls(arena, staged_scrolls, slot);
        let mut p = Props::new(env);
        {
            let el = arena.get_mut(slot);
            let mut apply = Apply {
                el,
                props: &mut p,
                args,
                node,
                env,
                has_override,
            };
            apply.run(ctx, &args.base, 0)?;
            apply.run(ctx, &args.over, args.base.len())?;
        }
        p.finish(arena.get_mut(slot), env, false, None, attach);
        Ok(arena.handle(slot))
    })
    .unwrap_or_else(|| Err("ui nodes can only be built while rendering".into()))
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "host_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "host_event_tests.rs"]
mod event_tests;
