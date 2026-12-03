//! [`HostCtx`]: single-lifetime, `#![forbid(unsafe_code)]` facade over `psychoscript::HostCtx<'a>`.
//!
//! Uses a private lifetime-erased `dyn RawHost` inside a `RefCell` so all read methods work on
//! `&HostCtx<'_>` and callers never see the invariant VM lifetime `'a`.

use std::any::{Any, TypeId};
use std::cell::RefCell;

use super::raw::{EntryKey, RawHost};
use super::{DirectArgs, FnHandle, Key, SlotKind, Val, ValHandle};

/// Active host execution context inside a PsychoScript session entry or host callback.
pub struct HostCtx<'a> {
    raw: RefCell<&'a mut dyn RawHost>,
    vm_id: u64,
}

impl<'a> HostCtx<'a> {
    pub(crate) fn new(raw: &'a mut dyn RawHost, vm_id: u64) -> Self {
        HostCtx {
            raw: RefCell::new(raw),
            vm_id,
        }
    }

    pub(crate) fn reborrow(&mut self) -> HostCtx<'_> {
        HostCtx {
            raw: RefCell::new(*self.raw.get_mut()),
            vm_id: self.vm_id,
        }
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
            Val::Slot(_, _, SlotKind::Str) => "string",
            Val::Slot(_, _, SlotKind::Function) => "function",
            Val::Slot(_, _, SlotKind::Object | SlotKind::Array | SlotKind::Bytes) => "object",
            Val::Slot(_, _, SlotKind::Other) => self.raw.borrow().type_of_other(v),
        }
    }

    #[inline]
    pub fn type_of(&self, v: Val) -> &'static str {
        self.type_name(v)
    }

    #[inline]
    pub fn is_str(&self, v: Val) -> bool {
        v.is_str()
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
    pub fn is_function(&self, v: Val) -> bool {
        self.is_fn(v)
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

    /// Formats `v` into a human-readable string safely in Rust without invoking JS.
    #[inline]
    pub fn format_val(&self, v: Val) -> String {
        self.raw.borrow().format_val(v)
    }

    /// Whether `v` is an object frozen via `Object.freeze` (O(1) Rust flag check).
    #[inline]
    pub fn obj_is_frozen(&self, v: Val) -> bool {
        if !v.is_obj_ref() {
            return false;
        }
        self.raw.borrow().obj_is_frozen(v)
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
    pub fn new_object(&mut self, _capacity: usize) -> Val {
        self.raw.borrow_mut().new_object()
    }

    pub fn new_object_with(&mut self, fields: &[(Key, Val)]) -> Val {
        let mut raw = self.raw.borrow_mut();
        let obj = raw.new_object();
        for &(k, v) in fields {
            raw.obj_set(obj, k.as_str(), v);
        }
        obj
    }

    #[inline]
    pub fn new_array(&mut self, _capacity: usize) -> Val {
        self.raw.borrow_mut().new_array()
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

    #[inline]
    pub fn key(&mut self, name: &str) -> Key {
        Key::intern(name)
    }

    #[inline]
    pub fn key_name(&self, key: Key) -> &'static str {
        key.as_str()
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

    #[inline]
    pub fn obj_push_new(&mut self, o: Val, key: Key, val: Val) {
        self.obj_set(o, key, val);
    }

    /// Iterates own enumerable properties of `o` safely without interning or leaking keys.
    pub fn obj_for_each(&self, o: Val, mut f: impl FnMut(&str, Val)) {
        if !o.is_obj_ref() {
            return;
        }
        let entries = self.raw.borrow_mut().obj_entries(o);
        for (key, val) in entries {
            f(key.as_str(), val);
        }
    }

    /// Iterates own enumerable properties of `o`, looking up already-interned [`Key`]s read-only
    /// (never allocating or leaking dynamic keys).
    pub fn obj_for_each_key(&self, o: Val, mut f: impl FnMut(Option<Key>, &str, Val)) {
        if !o.is_obj_ref() {
            return;
        }
        let entries = self.raw.borrow_mut().obj_entries(o);
        for (entry_key, val) in entries {
            match entry_key {
                EntryKey::Known(k) => f(Some(k), k.as_str(), val),
                EntryKey::Dynamic(name) => f(None, &name, val),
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

    pub fn array_for_each(&self, a: Val, mut f: impl FnMut(usize, Val)) {
        const MAX_ITER: usize = 100_000;
        let Some(len) = self.array_len(a) else {
            return;
        };
        let count = len.min(MAX_ITER);
        let mut items = Vec::with_capacity(count.min(1024));
        for i in 0..count {
            items.push(self.array_get(a, i).unwrap_or(Val::Undefined));
        }
        for (i, item) in items.into_iter().enumerate() {
            f(i, item);
        }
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

    #[inline]
    pub fn get_global_by_key(&self, key: Key) -> Option<Val> {
        self.get_global(key.as_str())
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

    /// Creates a one-shot GC-reclaimed single-thread direct JS function whose closure is dropped
    /// immediately after its first invocation (or when GC sweeps the function if never called).
    pub fn new_once_local_fn(
        &mut self,
        name: &str,
        f: impl FnOnce(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static,
    ) -> Val {
        let cell = RefCell::new(Some(f));
        self.new_local_fn(name, move |ctx, args| match cell.borrow_mut().take() {
            Some(cb) => cb(ctx, args),
            None => Ok(Val::Undefined),
        })
    }

    #[inline]
    pub fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        self.raw.borrow_mut().call_fn_val(f, this, args)
    }

    #[inline]
    pub fn pin_val(&mut self, v: Val) -> ValHandle {
        ValHandle {
            vm_id: self.vm_id,
            root: self.raw.borrow_mut().root(v),
        }
    }

    #[inline]
    pub fn pin_fn(&mut self, v: Val) -> Option<FnHandle> {
        if !self.is_fn(v) {
            return None;
        }
        let root = self.raw.borrow_mut().root(v)?;
        Some(FnHandle {
            vm_id: self.vm_id,
            root,
        })
    }

    #[inline]
    pub fn get_val(&self, h: ValHandle) -> Val {
        if h.vm_id != self.vm_id {
            return Val::Undefined;
        }
        match h.root {
            Some(root) => self.raw.borrow_mut().get_root(root),
            None => Val::Undefined,
        }
    }

    #[inline]
    pub fn get_fn(&self, h: FnHandle) -> Val {
        if h.vm_id != self.vm_id {
            return Val::Undefined;
        }
        self.raw.borrow_mut().get_root(h.root)
    }

    #[inline]
    pub fn unpin_val(&mut self, h: ValHandle) {
        if h.vm_id == self.vm_id
            && let Some(root) = h.root
        {
            self.raw.borrow_mut().unroot(root);
        }
    }

    #[inline]
    pub fn unpin_fn(&mut self, h: FnHandle) {
        if h.vm_id == self.vm_id {
            self.raw.borrow_mut().unroot(h.root);
        }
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
        let mut old: Option<Box<dyn Any>> = None;
        let mut data = Some(Box::new(data) as Box<dyn Any>);
        self.raw.borrow().with_user_data_map(&mut |cell| {
            if let Some(val) = data.take() {
                old = cell.borrow_mut().insert(TypeId::of::<T>(), val);
            }
        });
        drop(old);
    }

    pub fn get_user_data<T: Any + Clone + 'static>(&self) -> Option<T> {
        let mut out = None;
        self.raw.borrow().with_user_data_map(&mut |cell| {
            out = cell
                .borrow()
                .get(&TypeId::of::<T>())
                .and_then(|b| b.downcast_ref::<T>())
                .cloned();
        });
        out
    }

    pub fn with_user_data<T: Any + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let mut f = Some(f);
        let mut out = None;
        self.raw.borrow().with_user_data_map(&mut |cell| {
            let map = cell.borrow();
            if let Some(val) = map
                .get(&TypeId::of::<T>())
                .and_then(|b| b.downcast_ref::<T>())
                && let Some(cb) = f.take()
            {
                out = Some(cb(val));
            }
        });
        out
    }

    pub fn with_user_data_mut<T: Any + 'static, R>(
        &mut self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let mut f = Some(f);
        let mut out = None;
        self.raw.borrow().with_user_data_map(&mut |cell| {
            let mut map = cell.borrow_mut();
            if let Some(val) = map
                .get_mut(&TypeId::of::<T>())
                .and_then(|b| b.downcast_mut::<T>())
                && let Some(cb) = f.take()
            {
                out = Some(cb(val));
            }
        });
        out
    }
}
