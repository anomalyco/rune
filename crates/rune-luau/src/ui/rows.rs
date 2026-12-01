//! `ui.virtualList({ count, estimatedRowHeight, renderRow, rowKey?, version?, key, ... })`: a
//! vertical scroll viewport over `El::virtual_rows`. Layout asks for rows only as they enter the
//! mounted window, and each row is memoized by its key and the list's `version`, so scrolling
//! calls `renderRow(i)` (1-based) only for rows coming in, and a frame that scrolls nothing new
//! into the window calls no Luau at all. Without `rowKey`, row `i` is keyed by its index.
//! `rowVersions` gives each row a version of its own beside the list's, so a row rebuilds only
//! when the list's or its own moves. With `scrollY = false` the list has no viewport of its own: it is a stack inside a scrolling
//! column, under or among other content, and windows against that column's viewport.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::os::raw::c_int;
use std::rc::{Rc, Weak};

use mlua::ffi;
use rune::{El, GrowthSpec, col};
use rustc_hash::FxHashMap;

use super::props::{self, Atom, Props, Value};
use super::view::{mix, mix_salt, version_hash};
use super::{Callback, Event, guard, top};
use crate::script::Inner;

/// Cap on per-spec cached `rowKey` results so even a huge list stays bounded in memory.
const KEY_CACHE_CAP: usize = 65_536;

/// A list's rows, as layout asks for them.
#[derive(Clone)]
pub(crate) struct Spec {
    pub(crate) count: usize,
    pub(crate) estimate: f32,
    pub(crate) render: Rc<Callback>,
    pub(crate) key: Option<Rc<Callback>>,
    /// The list's version mixed with the script's salt: rows rebuild when it changes. Without
    /// a `version` prop it is the script's own, which moves whenever script code runs.
    pub(crate) version: u64,
    /// `rowVersions`: each row's own version, mixed with `version`, so a row rebuilds when
    /// either moves. Rows past its end take `version` alone.
    pub(crate) row_versions: Option<Rc<[u64]>>,
    /// What `virtual_rows_version` gets: rows keyed by index never change keys; rows keyed by
    /// `rowKey` change keys when `version` does.
    pub(crate) keys_version: Option<u64>,
    pub(crate) id: Rc<str>,
    pub(crate) visible: Option<Rc<Callback>>,
    pub(crate) gap: f32,
    /// The rows stack in the list's own element, inside a scrolling ancestor, rather than in a
    /// viewport of their own.
    pub(crate) inline: bool,
    /// Appearance and motion mode active when this list was built, carried into lazy row builds.
    pub(crate) dark: bool,
    pub(crate) reduced_motion: bool,
}

pub(crate) unsafe extern "C-unwind" fn ui_virtual_list(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: argument 1 is the props table on this C function's stack.
    unsafe {
        if ffi::lua_type(state, 1) != ffi::LUA_TTABLE {
            return guard(state, || Err("ui.virtualList needs a props table".into()));
        }
        guard(state, || {
            top(|frame| {
                let mut p = Props::new(&frame.env);
                let mut list = col();
                list.set_w_full();
                let (mut count, mut estimate, mut version, mut key) = (0usize, 32.0f32, None, None::<String>);
                let (mut render, mut row_key, mut visible, mut gap, mut own) = (None, None, None, 0.0f32, true);
                let mut row_versions: Option<Vec<u64>> = None;
                let mut iter = 0;
                while {
                    iter = ffi::lua_rawiter(state, 1, iter);
                    iter >= 0
                } {
                    let v = props::read(state, -1);
                    match (props::key_atom(state, -2), v) {
                        (Ok(Atom::Count), Value::Num(n)) => {
                            if !(n.is_finite() && (0.0..=1_000_000.0).contains(&n)) {
                                return Err("ui.virtualList count must be 0..1000000".into());
                            }
                            count = n as usize;
                        }
                        (Ok(Atom::EstimatedRowHeight), Value::Num(n)) => {
                            if !(n.is_finite() && (1.0..=100_000.0).contains(&n)) {
                                return Err("ui.virtualList estimatedRowHeight must be 1..100000".into());
                            }
                            estimate = n as f32;
                        }
                        (Ok(Atom::RowVersions), Value::Other("table")) => row_versions = Some(versions(state)?),
                        (Ok(Atom::Version), _) => version = Some(version_hash(state, -1)?),
                        (Ok(Atom::RenderRow), Value::Func) => render = Some(frame.env.reference(state, -1)),
                        (Ok(Atom::RowKey), Value::Func) => row_key = Some(frame.env.reference(state, -1)),
                        (Ok(Atom::OnVisibleRows), Value::Func) => visible = Some(frame.env.reference(state, -1)),
                        (Ok(Atom::OnScroll), Value::Func) => p.on_scroll = Some(frame.env.reference(state, -1)),
                        (Ok(Atom::OnScroll), Value::Nil) => {}
                        (Ok(Atom::OnScroll), other) => return Err(format!("onScroll must be a function, got {}", props::name(other))),
                        (Ok(Atom::Gap), Value::Num(n)) => {
                            if !(n.is_finite() && (0.0..=100_000.0).contains(&n)) {
                                return Err("ui.virtualList gap must be 0..100000".into());
                            }
                            gap = n as f32;
                        }
                        (Ok(Atom::ScrollY), Value::Bool(b)) => own = b,
                        (Ok(Atom::Key), Value::Str(s)) => key = Some(s.to_owned()),
                        (Ok(Atom::Key), Value::Num(n)) => key = Some(props::format_num(n)),
                        (Ok(atom @ (Atom::Count | Atom::EstimatedRowHeight | Atom::RenderRow | Atom::RowKey | Atom::RowVersions | Atom::OnVisibleRows | Atom::Gap)), other) => {
                            return Err(format!("ui.virtualList {atom:?} can't be a {}", props::name(other)));
                        }
                        (Ok(Atom::OnPress), _) => super::unknown_prop(&frame.env, Some("virtualList"), "onPress")?,
                        (Ok(atom), _) => p.decode_at(&mut list, state, atom, -1, &frame.env, false)?,
                        (Err(name), _) => super::unknown_prop(&frame.env, Some("virtualList"), name)?,
                    }
                    ffi::lua_settop(state, -3);
                }
                let render = render.ok_or("ui.virtualList needs renderRow")?;
                let key = key.unwrap_or_else(|| "list".to_owned());
                let env = &frame.env;
                let env_salt = mix_salt(env.salt, env.dark, env.reduced_motion);
                let version = mix(version.unwrap_or(env.version), env_salt);
                let spec = Spec {
                    count,
                    estimate,
                    keys_version: if row_key.is_none() { Some(env_salt) } else { Some(version) },
                    version,
                    row_versions: row_versions.map(|vs| vs.into_iter().map(|v| mix(v, version)).collect()),
                    render,
                    key: row_key,
                    visible,
                    gap,
                    id: format!("{}{key}", env.prefix).into(),
                    inline: !own,
                    dark: env.dark,
                    reduced_motion: env.reduced_motion,
                };
                if own {
                    p.scroll = Some((false, true));
                }
                p.key = Some(key);
                p.finish(&mut list, env, false, None, frame.attach);
                let el = (frame.attach.rows)(list, spec);
                let handle = frame.put(el)?;
                ffi::lua_pushlightuserdata(state, handle);
                Ok(1)
            })
            .unwrap_or_else(|| Err("ui nodes can only be built while rendering".into()))
        })
    }
}

/// The versions in the list on top of the stack, one per row.
unsafe fn versions(state: *mut ffi::lua_State) -> Result<Vec<u64>, String> {
    // SAFETY: the top slot holds a table; each entry is pushed, hashed and popped.
    unsafe {
        let at = ffi::lua_absindex(state, -1);
        let len = ffi::lua_objlen(state, at);
        (1..=len)
            .map(|i| {
                ffi::lua_rawgeti(state, at, i as ffi::lua_Integer);
                let v = version_hash(state, -1);
                ffi::lua_settop(state, -2);
                v.map_err(|e| format!("ui.virtualList rowVersions {i}: {e}"))
            })
            .collect()
    }
}

/// Resolves row `i`'s key from the per-spec cache or computes it once via `compute`.
/// Drops the cache borrow before entering the VM so a callback can never re-enter a live borrow.
fn cached_row_key(cache: &RefCell<FxHashMap<usize, Rc<str>>>, i: usize, compute: impl FnOnce() -> Option<String>) -> String {
    if let Some(cached) = cache.borrow().get(&i) {
        return cached.to_string();
    }
    match compute() {
        Some(key) => {
            let mut map = cache.borrow_mut();
            if map.len() < KEY_CACHE_CAP {
                map.insert(i, Rc::from(key.as_str()));
            }
            key
        }
        None => i.to_string(),
    }
}

/// Makes `list` (the node its props built) a virtual list: the rows' stack inside it as its
/// viewport, or itself when the list is inline.
pub(crate) fn attach<S: 'static>(list: El, spec: Spec) -> El {
    let keys = spec.clone();
    let rows = spec.clone();
    let key_cache: Rc<RefCell<FxHashMap<usize, Rc<str>>>> = Rc::default();
    let keys_cache = key_cache.clone();
    let rows_cache = key_cache;
    let (stack, viewport) = if spec.inline { (list, None) } else { (col().key("rows").w_full(), Some(list)) };
    let mut stack = stack.gap(spec.gap).growth(GrowthSpec::default()).virtual_rows(
        spec.count,
        spec.estimate,
        move |s: &S, i| match &keys.key {
            Some(cb) => cached_row_key(&keys_cache, i, || {
                upgrade(&cb.script).and_then(|script| script.around_read(s, || script.row_key(cb, i)))
            })
            .into(),
            None => i.to_string().into(),
        },
        move |s: &S, i| {
            let Some(script) = upgrade(&rows.render.script) else { return rune::el() };
            script
                .around_read(s, || {
                    let key = match &rows.key {
                        Some(cb) => cached_row_key(&rows_cache, i, || Some(script.row_key(cb, i))),
                        None => i.to_string(),
                    };
                    // Rune keys the row by `key` whatever its memo id; keying the root by that id
                    // keeps memo from reporting a replaced key.
                    let id = format!("{}/{key}", rows.id);
                    let version = rows.row_versions.as_ref().and_then(|vs| vs.get(i).copied()).unwrap_or(rows.version);
                    rune::memo::memo_with_hash(id.clone(), version, || script.row::<S>(&rows, i).key(id))
                })
                .unwrap_or_else(rune::el)
        },
    );
    if let Some(v) = spec.keys_version {
        stack = stack.virtual_rows_version(v);
    }
    if let Some(cb) = spec.visible {
        stack = stack.on_visible_rows(move |s: &mut S, range| {
            let Some(script) = cb.script.upgrade() else { return false };
            let event = Event { kind: "visible-rows", key: None, mods: None, rows: Some((range.start + 1, range.end)), entered: None, scroll: None, drag: None, href: None, fields: Rc::new([]) };
            script.around_write(s, None, |tx| script.handle(&cb, event, tx));
            true
        });
    }
    match viewport {
        Some(viewport) => viewport.child(stack),
        None => stack,
    }
}

fn upgrade(script: &Weak<Inner>) -> Option<Rc<Inner>> {
    script.upgrade()
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
