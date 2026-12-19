//! [`HostCtx`]: single-lifetime, `#![forbid(unsafe_code)]` facade over `psychoscript::HostCtx<'a>`.
//!
//! Uses a private lifetime-erased `dyn RawHost` inside a `RefCell` so all read methods work on
//! `&HostCtx<'_>` and callers never see the invariant VM lifetime `'a`.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Weak;

use super::raw::{ObjEntries, RawHost, UiPropEntries, UiPropKey};

rune_core::tls::thread_local! {
    static OBJ_ENTRIES_POOL: RefCell<Vec<ObjEntries>> = const { RefCell::new(Vec::new()) };
    static UI_PROP_ENTRIES_POOL: RefCell<Vec<UiPropEntries>> = const { RefCell::new(Vec::new()) };
}

const POOL_MAX_BUFFERS: usize = 8;
const POOL_MAX_NAME_BYTES: usize = 4096;
const POOL_MAX_ENTRIES: usize = 128;

pub(crate) fn clear_obj_entries_pool() {
    OBJ_ENTRIES_POOL
        .try_with(|p| {
            if let Ok(mut pool) = p.try_borrow_mut() {
                pool.clear();
                pool.shrink_to_fit();
            }
        })
        .ok();
    UI_PROP_ENTRIES_POOL
        .try_with(|p| {
            if let Ok(mut pool) = p.try_borrow_mut() {
                pool.clear();
                pool.shrink_to_fit();
            }
        })
        .ok();
}

struct PooledEntries(ObjEntries);

impl PooledEntries {
    #[inline]
    fn take() -> Self {
        let buf = OBJ_ENTRIES_POOL
            .try_with(|p| p.borrow_mut().pop())
            .ok()
            .flatten()
            .unwrap_or_else(ObjEntries::new);
        PooledEntries(buf)
    }

    #[inline]
    fn get_mut(&mut self) -> &mut ObjEntries {
        &mut self.0
    }
}

impl Drop for PooledEntries {
    fn drop(&mut self) {
        let mut buf = std::mem::replace(&mut self.0, ObjEntries::new());
        if buf.names.capacity() > POOL_MAX_NAME_BYTES || buf.entries.capacity() > POOL_MAX_ENTRIES {
            return;
        }
        buf.clear();
        OBJ_ENTRIES_POOL
            .try_with(|p| {
                let mut pool = p.borrow_mut();
                if pool.len() < POOL_MAX_BUFFERS {
                    pool.push(buf);
                }
            })
            .ok();
    }
}

struct PooledUiProps(UiPropEntries);

impl PooledUiProps {
    #[inline]
    fn take() -> Self {
        let buf = UI_PROP_ENTRIES_POOL
            .try_with(|p| p.borrow_mut().pop())
            .ok()
            .flatten()
            .unwrap_or_else(UiPropEntries::new);
        PooledUiProps(buf)
    }

    #[inline]
    fn get_mut(&mut self) -> &mut UiPropEntries {
        &mut self.0
    }
}

impl Drop for PooledUiProps {
    fn drop(&mut self) {
        let mut buf = std::mem::replace(&mut self.0, UiPropEntries::new());
        if buf.names.capacity() > POOL_MAX_NAME_BYTES || buf.entries.capacity() > POOL_MAX_ENTRIES {
            return;
        }
        buf.clear();
        UI_PROP_ENTRIES_POOL
            .try_with(|p| {
                let mut pool = p.borrow_mut();
                if pool.len() < POOL_MAX_BUFFERS {
                    pool.push(buf);
                }
            })
            .ok();
    }
}
use super::{
    DirectArgs, FnHandle, Key, SlotKind, Val, ValHandle, user_data_get, user_data_set,
    user_data_with, user_data_with_mut, user_data_with_or_default,
};
use crate::Completer;
use crate::task::Sched;

/// Active host execution context inside a PsychoScript session entry or host callback.
pub struct HostCtx<'a> {
    raw: RefCell<&'a mut dyn RawHost>,
}

impl<'a> HostCtx<'a> {
    pub(crate) fn new(raw: &'a mut dyn RawHost) -> Self {
        HostCtx {
            raw: RefCell::new(raw),
        }
    }

    pub(crate) fn reborrow(&mut self) -> HostCtx<'_> {
        HostCtx {
            raw: RefCell::new(*self.raw.get_mut()),
        }
    }

    /// Unique identifier for the active VM session.
    #[inline]
    pub fn vm_id(&self) -> u64 {
        self.raw.borrow().vm_id()
    }

    #[inline]
    pub(crate) fn garbage(&self) -> Weak<RefCell<Vec<psychoscript::Root>>> {
        self.raw.borrow().garbage()
    }

    /// Whether a fatal VM condition (e.g. slice/memory limit) has ended this session.
    #[inline]
    pub fn is_fatal(&self) -> bool {
        self.raw.borrow().is_fatal()
    }

    // ---- Type & value inspection --------------------------------------------------------------

    #[inline]
    pub fn type_name(&self, v: Val) -> &'static str {
        match v {
            Val::Undefined => "undefined",
            Val::Null => "null",
            Val::Bool(_) => "boolean",
            Val::Num(_) => "number",
            Val::Token(_) => "object",
            Val::Slot(_, _, SlotKind::Str) => "string",
            Val::Slot(_, _, SlotKind::Function) => "function",
            Val::Slot(_, _, SlotKind::Object | SlotKind::Array | SlotKind::Bytes) => "object",
            Val::Slot(_, _, SlotKind::Other) => self.raw.borrow().type_of_other(v),
        }
    }

    #[inline]
    pub fn is_object(&self, v: Val) -> bool {
        matches!(
            v,
            Val::Slot(_, _, SlotKind::Object | SlotKind::Array | SlotKind::Bytes)
        )
    }

    #[inline]
    pub fn is_plain_object(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Object))
    }

    #[inline]
    pub fn is_array(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Array))
    }

    #[inline]
    pub fn is_fn(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Function))
    }

    #[inline]
    pub fn is_bytes(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Bytes))
    }

    #[inline]
    pub fn as_str(&self, v: Val) -> Option<String> {
        if !v.is_str() {
            return None;
        }
        self.raw.borrow().text(v)
    }

    /// Borrows a JS string value directly as `&str` without heap allocation when possible.
    ///
    /// # Panics
    ///
    /// Panics if `f` re-enters any `HostCtx` method that mutably borrows the underlying VM
    /// context (such as `obj_get`, `obj_set`, `obj_for_each`, `array_len`, or `call_fn_val`)
    /// while the shared borrow is held.
    #[inline]
    pub fn with_str<R>(&self, v: Val, f: impl FnOnce(&str) -> R) -> Option<R> {
        if !v.is_str() {
            return None;
        }
        let mut f = Some(f);
        let mut out = None;
        let ok = self.raw.borrow().with_text(v, &mut |s| {
            if let Some(f) = f.take() {
                out = Some(f(s));
            }
        });
        if ok { out } else { None }
    }

    #[deprecated(note = "use as_str")]
    #[inline]
    pub fn to_string_lossy(&self, v: Val) -> Option<String> {
        self.as_str(v)
    }

    #[inline]
    pub fn as_bytes(&self, v: Val) -> Option<Vec<u8>> {
        if !self.is_bytes(v) {
            return None;
        }
        self.raw.borrow().bytes_copy(v)
    }

    /// Formats `v` into a human-readable string, preserving `Error.stack` traces when present.
    #[inline]
    pub fn format_val(&self, v: Val) -> String {
        self.raw.borrow_mut().format_val(v)
    }

    /// Whether `v` is an object frozen via `Object.freeze` (O(1) Rust flag check).
    #[inline]
    pub fn obj_is_frozen(&self, v: Val) -> bool {
        if !v.is_obj_ref() {
            return false;
        }
        self.raw.borrow().obj_is_frozen(v)
    }

    /// Freezes a plain object, array, or other freezable heap object in place (O(1) Rust flag
    /// update, zero JS eval, immune to tampered `Object.freeze`).
    ///
    /// Returns `false` for primitives, non-empty typed arrays, namespaces, or fatal VMs.
    #[inline]
    pub fn obj_freeze(&mut self, v: Val) -> bool {
        if !v.is_obj_ref() {
            return false;
        }
        self.raw.borrow_mut().obj_freeze(v)
    }

    /// ABA-safe monotonic identity for a live heap object within this VM (O(1) Rust lookup).
    #[inline]
    pub fn obj_id(&self, v: Val) -> Option<u64> {
        if !v.is_obj_ref() {
            return None;
        }
        self.raw.borrow().obj_id(v)
    }

    // ---- Constructors -------------------------------------------------------------------------

    #[inline]
    pub fn new_str(&mut self, s: &str) -> Val {
        self.raw.borrow_mut().new_str(s)
    }

    #[inline]
    pub fn new_object(&mut self, capacity: usize) -> Val {
        self.raw.borrow_mut().new_object(capacity)
    }

    pub fn new_object_with(&mut self, fields: &[(Key, Val)]) -> Val {
        let mut raw = self.raw.borrow_mut();
        let obj = raw.new_object(fields.len());
        for &(k, v) in fields {
            raw.obj_set(obj, k.as_str(), v);
        }
        obj
    }

    /// Creates an empty JS array with pre-reserved backing capacity for up to `capacity` elements.
    #[inline]
    pub fn new_array(&mut self, capacity: usize) -> Val {
        self.raw.borrow_mut().new_array_with_capacity(capacity)
    }

    /// Creates a JS array initialized from `items` in a single native allocation.
    #[inline]
    pub fn new_array_from(&mut self, items: &[Val]) -> Val {
        self.raw.borrow_mut().new_array_from(items)
    }

    #[inline]
    pub fn new_bytes(&mut self, bytes: &[u8]) -> Val {
        self.raw.borrow_mut().new_bytes(bytes)
    }

    #[inline]
    pub fn error(&mut self, msg: &str) -> Val {
        self.raw.borrow_mut().error(msg)
    }

    #[inline]
    pub fn type_error(&mut self, msg: &str) -> Val {
        self.raw.borrow_mut().type_error(msg)
    }

    // ---- Objects & Arrays ---------------------------------------------------------------------

    /// Interns a host-known property `name` into the bounded global [`Key`] table.
    ///
    /// # Panics
    ///
    /// Panics in both debug and release builds if inserting `name` would exceed
    /// [`MAX_INTERNED_KEYS`](crate::bridge::MAX_INTERNED_KEYS) or
    /// [`MAX_INTERNED_BYTES`](crate::bridge::MAX_INTERNED_BYTES). Use [`Self::try_key`] for
    /// fallible interning, [`Key::new`] for compile-time static names, and [`Self::obj_get_str`] /
    /// [`Self::obj_set_str`] for dynamic or untrusted keys.
    #[inline]
    pub fn key(&mut self, name: &str) -> Key {
        Key::intern(name)
    }

    /// Fallibly interns a host-known property `name`, returning `None` if inserting a new entry
    /// would exceed [`MAX_INTERNED_KEYS`](crate::bridge::MAX_INTERNED_KEYS) or
    /// [`MAX_INTERNED_BYTES`](crate::bridge::MAX_INTERNED_BYTES).
    ///
    /// Already-interned keys always return `Some` even after the table is full. For dynamic or
    /// untrusted keys, prefer [`Self::obj_get_str`] and [`Self::obj_set_str`].
    #[inline]
    #[must_use]
    pub fn try_key(&self, name: &str) -> Option<Key> {
        Key::try_intern(name)
    }

    #[inline]
    pub fn obj_get(&self, o: Val, key: Key) -> Option<Val> {
        if !o.is_obj_ref() {
            return None;
        }
        self.raw.borrow_mut().obj_get(o, key.as_str())
    }

    #[inline]
    pub fn obj_get_str(&self, o: Val, name: &str) -> Option<Val> {
        if !o.is_obj_ref() {
            return None;
        }
        self.raw.borrow_mut().obj_get(o, name)
    }

    #[inline]
    pub fn obj_get_f64(&self, o: Val, key: Key) -> Option<f64> {
        self.obj_get(o, key).and_then(Val::as_f64)
    }

    #[inline]
    pub fn obj_set(&mut self, o: Val, key: Key, val: Val) {
        if o.is_obj_ref() {
            self.raw.borrow_mut().obj_set(o, key.as_str(), val);
        }
    }

    #[inline]
    pub fn obj_set_str(&mut self, o: Val, name: &str, val: Val) {
        if o.is_obj_ref() {
            self.raw.borrow_mut().obj_set(o, name, val);
        }
    }

    /// Iterates own enumerable properties of `o` safely without interning or leaking keys.
    pub fn obj_for_each(&self, o: Val, mut f: impl FnMut(&str, Val)) {
        if !o.is_obj_ref() {
            return;
        }
        let mut guard = PooledEntries::take();
        let entries = guard.get_mut();
        self.raw.borrow_mut().fill_obj_entries(o, entries);
        for &(start, end, val) in &entries.entries {
            f(&entries.names[start..end], val);
        }
    }

    /// Iterates own enumerable properties of `o`, resolving standard `@rune/ui` prop names into
    /// [`Atom`](crate::ui::atoms::Atom) during the VM walk with zero name copy for known props and
    /// exact string parity for unknown or custom `HostNode` props.
    pub(crate) fn obj_for_each_ui_prop(
        &self,
        o: Val,
        mut f: impl FnMut(Option<crate::ui::atoms::Atom>, &str, Val),
    ) {
        if !o.is_obj_ref() {
            return;
        }
        let mut guard = PooledUiProps::take();
        let entries = guard.get_mut();
        self.raw.borrow_mut().fill_ui_prop_entries(o, entries);
        for &(key, val) in &entries.entries {
            match key {
                UiPropKey::Atom(atom) => f(Some(atom), atom.as_str(), val),
                UiPropKey::Name(start, end) => f(None, &entries.names[start..end], val),
            }
        }
    }

    #[inline]
    pub fn array_len(&self, a: Val) -> Option<usize> {
        if !self.is_array(a) {
            return None;
        }
        self.raw.borrow_mut().array_len(a)
    }

    #[inline]
    pub fn array_get(&self, a: Val, index: usize) -> Option<Val> {
        if !self.is_array(a) {
            return None;
        }
        self.raw.borrow_mut().array_get(a, index)
    }

    /// Reads `a[index]`, returning any thrown JS getter exception instead of swallowing it.
    #[inline]
    pub(crate) fn try_array_get(&self, a: Val, index: usize) -> Result<Val, Val> {
        if !self.is_array(a) {
            return Ok(Val::Undefined);
        }
        self.raw.borrow_mut().try_array_get(a, index)
    }

    /// Current temporary slot watermark for this call frame.
    #[inline]
    pub(crate) fn slot_mark(&self) -> usize {
        self.raw.borrow().slot_mark()
    }

    /// Reclaims temporary `Val::Slot` entries interned after `mark`.
    /// Callers must ensure no `Val` allocated after `mark` is used afterward.
    #[inline]
    pub(crate) fn truncate_slots(&self, mark: usize) {
        self.raw.borrow_mut().truncate_slots(mark);
    }

    #[inline]
    pub fn array_push(&mut self, a: Val, item: Val) {
        if self.is_array(a) {
            self.raw.borrow_mut().array_push(a, item);
        }
    }

    /// Parses `text` with the bootstrap-captured `JSON.parse`, immune to global tampering.
    pub fn parse_json(&mut self, text: &str) -> Result<Val, Val> {
        self.raw.borrow_mut().parse_json(text)
    }

    // ---- Globals ------------------------------------------------------------------------------

    #[inline]
    pub fn set_global(&mut self, name: &str, val: Val) {
        self.raw.borrow_mut().set_global(name, val);
    }

    #[inline]
    pub fn get_global(&self, name: &str) -> Option<Val> {
        self.raw.borrow_mut().get_global(name)
    }

    // ---- Functions & Pinning ------------------------------------------------------------------

    /// Creates a GC-reclaimed single-thread direct JS function (no `Send` requirement).
    pub fn new_local_fn(
        &mut self,
        name: &str,
        f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static,
    ) -> Val {
        self.raw.borrow_mut().new_local_fn(name, Box::new(f))
    }

    /// Creates a GC-reclaimed stateless direct JS function without an intermediate `Box`.
    #[inline]
    pub(crate) fn new_static_fn(
        &mut self,
        name: &str,
        f: fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>,
    ) -> Val {
        self.raw.borrow_mut().new_static_fn(name, f)
    }

    /// Creates a GC-reclaimed indexed direct JS function without an intermediate `Box`.
    #[inline]
    pub(crate) fn new_indexed_fn(
        &mut self,
        name: &str,
        index: usize,
        f: fn(&mut HostCtx<'_>, DirectArgs<'_>, usize) -> Result<Val, Val>,
    ) -> Val {
        self.raw.borrow_mut().new_indexed_fn(name, index, f)
    }

    /// Creates a one-shot GC-reclaimed single-thread direct JS function whose closure is dropped
    /// immediately after its first invocation (or when GC sweeps the function if never called).
    pub fn new_once_local_fn(
        &mut self,
        name: &str,
        f: impl FnOnce(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static,
    ) -> Val {
        let cell = RefCell::new(Some(f));
        self.new_local_fn(name, move |ctx, args| {
            let cb = cell.borrow_mut().take();
            match cb {
                Some(cb) => cb(ctx, args),
                None => Ok(Val::Undefined),
            }
        })
    }

    /// Creates a JS function returning a native `Promise` settled when `f` completes its [`Completer`].
    ///
    /// Returning `Err(val)` immediately rejects the returned `Promise` with `val` and releases
    /// the settlement handle.
    pub fn async_fn(
        &mut self,
        name: &str,
        f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> Result<(), Val> + 'static,
    ) -> Val {
        let Some((shared, prelude_async)) = self
            .with_user_data::<Sched, _>(|s| Some((s.shared.clone(), s.prelude_async()?)))
            .flatten()
        else {
            return self.new_local_fn(name, |ctx, _| {
                Err(ctx.error("async_fn requires a Script VM session"))
            });
        };
        let submit = self.new_local_fn(name, move |ctx, args| {
            let Some(settle) = ctx.pin_fn(args.get(0)) else {
                return Err(ctx.type_error("async submit missing settle"));
            };
            let done = shared.job_for(ctx.vm_id());
            let job_id = done.id();
            ctx.with_user_data_mut::<Sched, _>(|s| s.register_job(job_id, settle));
            if let Err(err) = f(ctx, args.tail(), done) {
                if let Some(Some(handle)) =
                    ctx.with_user_data_mut::<Sched, _>(|s| s.cancel_job(job_id))
                {
                    ctx.unpin_fn(handle);
                }
                return Err(err);
            }
            Ok(Val::UNDEFINED)
        });
        let wrapper = self.get_fn(prelude_async);
        self.call_fn_val(wrapper, Val::UNDEFINED, &[submit])
            .unwrap_or(Val::UNDEFINED)
    }

    #[inline]
    pub fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        self.raw.borrow_mut().call_fn_val(f, this, args)
    }

    #[inline]
    pub fn pin_val(&mut self, v: Val) -> ValHandle {
        ValHandle {
            root: self.raw.borrow_mut().root(v),
        }
    }

    #[inline]
    pub fn pin_fn(&mut self, v: Val) -> Option<FnHandle> {
        if !self.is_fn(v) {
            return None;
        }
        let root = self.raw.borrow_mut().root(v)?;
        Some(FnHandle { root })
    }

    #[inline]
    pub fn get_val(&self, h: ValHandle) -> Val {
        match h.root {
            Some(root) => self.raw.borrow_mut().get_root(root),
            None => Val::Undefined,
        }
    }

    #[inline]
    pub fn get_fn(&self, h: FnHandle) -> Val {
        self.raw.borrow_mut().get_root(h.root)
    }

    #[inline]
    pub fn unpin_val(&mut self, h: ValHandle) {
        if let Some(root) = h.root {
            self.raw.borrow_mut().unroot(root);
        }
    }

    #[inline]
    pub fn unpin_fn(&mut self, h: FnHandle) {
        self.raw.borrow_mut().unroot(h.root);
    }

    // ---- Modules ------------------------------------------------------------------------------

    #[inline]
    pub fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val> {
        self.raw.borrow_mut().eval_compiled(module)
    }

    #[inline]
    pub fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val> {
        self.raw.borrow_mut().eval_module(source, name)
    }

    // ---- User data ----------------------------------------------------------------------------

    pub fn set_user_data<T: Any + 'static>(&mut self, data: T) {
        if let Some(table) = self.raw.borrow().user_data_table() {
            user_data_set(&table, data);
        }
    }

    pub fn get_user_data<T: Any + Clone + 'static>(&self) -> Option<T> {
        let table = self.raw.borrow().user_data_table()?;
        user_data_get(&table)
    }

    pub fn with_user_data<T: Any + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let table = self.raw.borrow().user_data_table()?;
        user_data_with(&table, f)
    }

    pub fn with_user_data_mut<T: Any + 'static, R>(
        &mut self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.raw.borrow().user_data_table()?;
        user_data_with_mut(&table, f)
    }

    /// Borrows typed per-VM host state mutably, inserting `T::default()` if absent.
    pub fn with_user_data_or_default<T: Default + 'static, R>(
        &mut self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.raw.borrow().user_data_table()?;
        user_data_with_or_default(&table, f)
    }
}
