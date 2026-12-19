//! Lifetime-erased `RawHost` trait and `RawCtx<'a, 'b>` wrapping native `psychoscript::HostCtx<'a>`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use super::ctx::HostCtx;
use super::{DirectArgs, JsonParseRoot, SlotKind, UserDataMap, UserDataTable, Val};

rune_core::tls::thread_local! {
    static NEXT_FRAME_GEN: Cell<u32> = const { Cell::new(1) };
}

fn next_frame_gen() -> u32 {
    NEXT_FRAME_GEN
        .try_with(|c| {
            let cur = c.get();
            c.set(cur.wrapping_add(1).max(1));
            cur
        })
        .unwrap_or(1)
}

pub(crate) type LocalDirectFn =
    Box<dyn Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static>;
pub(crate) type StaticDirectFn = fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>;
pub(crate) type IndexedDirectFn = fn(&mut HostCtx<'_>, DirectArgs<'_>, usize) -> Result<Val, Val>;

#[inline]
fn invoke_direct<'a>(
    inner: &mut psychoscript::HostCtx<'a>,
    args: psychoscript::Args<'a>,
    vm_id: u64,
    garbage: &Weak<RefCell<Vec<psychoscript::Root>>>,
    call: impl FnOnce(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>,
) -> Result<psychoscript::Val<'a>, psychoscript::Val<'a>> {
    let mut raw = RawCtx::new(inner, vm_id, garbage.clone());
    let this_val = raw.intern(args.this());
    let len = args.len();
    let mut stack_args = [Val::Undefined; 8];
    let result = if len <= stack_args.len() {
        for (i, slot) in stack_args[..len].iter_mut().enumerate() {
            *slot = raw.intern(args.get(i));
        }
        let mut ctx = HostCtx::new(&mut raw);
        call(&mut ctx, DirectArgs::new(this_val, &stack_args[..len]))
    } else {
        let mut arg_vals = Vec::with_capacity(len);
        for i in 0..len {
            arg_vals.push(raw.intern(args.get(i)));
        }
        let mut ctx = HostCtx::new(&mut raw);
        call(&mut ctx, DirectArgs::new(this_val, &arg_vals))
    };
    match result {
        Ok(v) => Ok(raw.to_inner(v)),
        Err(e) => Err(raw.to_inner(e)),
    }
}

/// Own property snapshot packed into a single contiguous name buffer, pooled per thread so
/// hot `obj_for_each` walks perform zero heap allocations after warm-up.
pub(crate) struct ObjEntries {
    pub(crate) names: String,
    pub(crate) entries: Vec<(usize, usize, Val)>,
}

impl ObjEntries {
    pub(crate) fn new() -> Self {
        ObjEntries {
            names: String::new(),
            entries: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.names.clear();
        self.entries.clear();
    }
}

/// Key of one own property captured by [`UiPropEntries`]: either a pre-decoded built-in
/// [`Atom`](crate::ui::atoms::Atom) (zero name copy) or a byte slice in `UiPropEntries::names`.
#[derive(Clone, Copy)]
pub(crate) enum UiPropKey {
    Atom(crate::ui::atoms::Atom),
    Name(usize, usize),
}

/// Own property snapshot specialized for `@rune/ui` prop decoding: standard prop names resolve to
/// [`Atom`](crate::ui::atoms::Atom) during the VM walk without copying into `names`, while unknown
/// or custom host prop names buffer in `names` for exact string parity.
pub(crate) struct UiPropEntries {
    pub(crate) names: String,
    pub(crate) entries: Vec<(UiPropKey, Val)>,
}

impl UiPropEntries {
    pub(crate) fn new() -> Self {
        UiPropEntries {
            names: String::new(),
            entries: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.names.clear();
        self.entries.clear();
    }
}

const INLINE_VALS: usize = 16;

struct ValBuf<'a> {
    inline: [psychoscript::Val<'a>; INLINE_VALS],
    len: usize,
    overflow: Vec<psychoscript::Val<'a>>,
}

impl<'a> ValBuf<'a> {
    #[inline]
    fn new() -> Self {
        ValBuf {
            inline: [psychoscript::Val::undefined(); INLINE_VALS],
            len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, v: psychoscript::Val<'a>) -> u32 {
        let idx = self.len;
        if idx < INLINE_VALS {
            self.inline[idx] = v;
        } else {
            self.overflow.push(v);
        }
        self.len = idx + 1;
        idx as u32
    }

    #[inline]
    fn get(&self, idx: usize) -> Option<psychoscript::Val<'a>> {
        if idx >= self.len {
            None
        } else if idx < INLINE_VALS {
            Some(self.inline[idx])
        } else {
            self.overflow.get(idx - INLINE_VALS).copied()
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn truncate(&mut self, mark: usize) {
        if mark < self.len {
            self.overflow.truncate(mark.saturating_sub(INLINE_VALS));
            self.len = mark;
        }
    }
}

pub(crate) struct RawCtx<'a, 'b> {
    inner: &'b mut psychoscript::HostCtx<'a>,
    frame_gen: u32,
    vals: ValBuf<'a>,
    vm_id: u64,
    garbage: Weak<RefCell<Vec<psychoscript::Root>>>,
}

impl<'a, 'b> RawCtx<'a, 'b> {
    pub(crate) fn new(
        inner: &'b mut psychoscript::HostCtx<'a>,
        vm_id: u64,
        garbage: Weak<RefCell<Vec<psychoscript::Root>>>,
    ) -> Self {
        RawCtx {
            inner,
            frame_gen: next_frame_gen(),
            vals: ValBuf::new(),
            vm_id,
            garbage,
        }
    }

    #[inline]
    pub(crate) fn intern(&mut self, v: psychoscript::Val<'a>) -> Val {
        if v.is_undefined() {
            return Val::Undefined;
        }
        if v.is_null() {
            return Val::Null;
        }
        if let Some(b) = v.as_bool() {
            return Val::Bool(b);
        }
        if let Some(n) = v.as_f64() {
            return Val::Num(n);
        }
        if let Some(tok) = v.as_token() {
            return Val::from_raw_token(tok);
        }
        let kind = match self.inner.type_of(v) {
            "string" => SlotKind::Str,
            "function" => SlotKind::Function,
            "object" => {
                if self.inner.is_array(v) {
                    SlotKind::Array
                } else if self.inner.bytes(v).is_some() {
                    SlotKind::Bytes
                } else {
                    SlotKind::Object
                }
            }
            _ => SlotKind::Other,
        };
        let idx = self.vals.push(v);
        Val::Slot(self.frame_gen, idx, kind)
    }

    #[inline]
    pub(crate) fn intern_with_kind(&mut self, v: psychoscript::Val<'a>, kind: SlotKind) -> Val {
        let idx = self.vals.push(v);
        Val::Slot(self.frame_gen, idx, kind)
    }

    #[inline]
    pub(crate) fn to_inner(&self, v: Val) -> psychoscript::Val<'a> {
        match v {
            Val::Undefined => psychoscript::Val::undefined(),
            Val::Null => psychoscript::Val::null(),
            Val::Bool(b) => psychoscript::Val::bool(b),
            Val::Num(n) => psychoscript::Val::num(n),
            Val::Token(bits) => psychoscript::Val::token(bits.raw()),
            Val::Slot(fgen, idx, _) => {
                debug_assert_eq!(
                    fgen, self.frame_gen,
                    "stale Val::Slot used across HostCtx call frames"
                );
                if fgen != self.frame_gen {
                    return psychoscript::Val::undefined();
                }
                self.vals
                    .get(idx as usize)
                    .unwrap_or_else(psychoscript::Val::undefined)
            }
        }
    }
}

pub(crate) trait RawHost {
    fn vm_id(&self) -> u64;
    fn garbage(&self) -> Weak<RefCell<Vec<psychoscript::Root>>>;
    fn is_fatal(&self) -> bool;
    fn type_of_other(&self, v: Val) -> &'static str;
    fn text(&self, v: Val) -> Option<String>;
    fn with_text(&self, v: Val, f: &mut dyn FnMut(&str)) -> bool;
    fn bytes_copy(&self, v: Val) -> Option<Vec<u8>>;
    fn format_val(&mut self, v: Val) -> String;
    fn parse_json(&mut self, text: &str) -> Result<Val, Val>;
    fn new_str(&mut self, s: &str) -> Val;
    fn new_object(&mut self, capacity: usize) -> Val;
    fn new_array_with_capacity(&mut self, capacity: usize) -> Val;
    fn new_array_from(&mut self, items: &[Val]) -> Val;
    fn new_bytes(&mut self, bytes: &[u8]) -> Val;
    fn error(&mut self, msg: &str) -> Val;
    fn type_error(&mut self, msg: &str) -> Val;
    fn obj_get(&mut self, o: Val, name: &str) -> Option<Val>;
    fn obj_set(&mut self, o: Val, name: &str, v: Val);
    fn fill_obj_entries(&mut self, o: Val, out: &mut ObjEntries);
    fn fill_ui_prop_entries(&mut self, o: Val, out: &mut UiPropEntries);
    fn obj_is_frozen(&self, o: Val) -> bool;
    fn obj_freeze(&mut self, o: Val) -> bool;
    fn obj_id(&self, o: Val) -> Option<u64>;
    fn array_len(&mut self, a: Val) -> Option<usize>;
    fn array_get(&mut self, a: Val, index: usize) -> Option<Val>;
    fn try_array_get(&mut self, a: Val, index: usize) -> Result<Val, Val>;
    fn slot_mark(&self) -> usize;
    fn truncate_slots(&mut self, mark: usize);
    fn array_push(&mut self, a: Val, item: Val);
    fn set_global(&mut self, name: &str, v: Val);
    fn get_global(&mut self, name: &str) -> Option<Val>;
    fn new_local_fn(&mut self, name: &str, f: LocalDirectFn) -> Val;
    fn new_static_fn(&mut self, name: &str, f: StaticDirectFn) -> Val;
    fn new_indexed_fn(&mut self, name: &str, index: usize, f: IndexedDirectFn) -> Val;
    fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val>;
    fn root(&mut self, v: Val) -> Option<psychoscript::Root>;
    fn get_root(&mut self, root: psychoscript::Root) -> Val;
    fn unroot(&mut self, root: psychoscript::Root);
    fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val>;
    fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val>;
    fn user_data_table(&self) -> Option<Rc<UserDataTable>>;
}

impl RawHost for RawCtx<'_, '_> {
    #[inline]
    fn vm_id(&self) -> u64 {
        self.vm_id
    }

    #[inline]
    fn garbage(&self) -> Weak<RefCell<Vec<psychoscript::Root>>> {
        self.garbage.clone()
    }

    fn is_fatal(&self) -> bool {
        self.inner.is_fatal()
    }

    fn type_of_other(&self, v: Val) -> &'static str {
        self.inner.type_of(self.to_inner(v))
    }

    fn text(&self, v: Val) -> Option<String> {
        self.inner.text(self.to_inner(v)).map(|c| c.into_owned())
    }

    fn with_text(&self, v: Val, f: &mut dyn FnMut(&str)) -> bool {
        self.inner.with_str(self.to_inner(v), f).is_some()
    }

    fn bytes_copy(&self, v: Val) -> Option<Vec<u8>> {
        self.inner.bytes(self.to_inner(v)).map(|b| b.to_vec())
    }

    fn format_val(&mut self, v: Val) -> String {
        let iv = self.to_inner(v);
        if matches!(v, Val::Slot(_, _, SlotKind::Object))
            && !self.inner.is_fatal()
            && let Ok(stack_val) = self.inner.get(iv, "stack")
            && let Some(stack) = self.inner.text(stack_val)
            && !stack.is_empty()
        {
            return stack.into_owned();
        }
        self.inner.format_val(iv)
    }

    fn parse_json(&mut self, text: &str) -> Result<Val, Val> {
        let parse_fn = self
            .inner
            .with_data::<JsonParseRoot, _>(|r| r.0)
            .and_then(|root| self.inner.get_root(root));
        let Some(f) = parse_fn else {
            return Err(self.error("JSON.parse unavailable"));
        };
        let text_val = self.inner.string(text);
        match self
            .inner
            .call(f, psychoscript::Val::undefined(), &[text_val])
        {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => Err(self.intern(e)),
        }
    }

    fn new_str(&mut self, s: &str) -> Val {
        let v = self.inner.string(s);
        self.intern_with_kind(v, SlotKind::Str)
    }

    fn new_object(&mut self, capacity: usize) -> Val {
        let v = self.inner.object_with_capacity(capacity);
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn new_array_with_capacity(&mut self, capacity: usize) -> Val {
        let v = self.inner.array_with_capacity(capacity);
        self.intern_with_kind(v, SlotKind::Array)
    }

    fn new_array_from(&mut self, items: &[Val]) -> Val {
        if items.is_empty() {
            return self.new_array_with_capacity(0);
        }
        let mut stack = [psychoscript::Val::undefined(); INLINE_VALS];
        let v = if items.len() <= stack.len() {
            for (dst, &src) in stack[..items.len()].iter_mut().zip(items) {
                *dst = self.to_inner(src);
            }
            self.inner.array(&stack[..items.len()])
        } else {
            let arr = self.inner.array_with_capacity(items.len());
            for &item in items {
                let iv = self.to_inner(item);
                match self.inner.array_push(arr, iv) {
                    Ok(ok) => debug_assert!(ok),
                    Err(_) => break,
                }
            }
            arr
        };
        self.intern_with_kind(v, SlotKind::Array)
    }

    fn new_bytes(&mut self, bytes: &[u8]) -> Val {
        let v = self.inner.new_bytes(bytes);
        self.intern_with_kind(v, SlotKind::Bytes)
    }

    fn error(&mut self, msg: &str) -> Val {
        let v = self.inner.error(msg);
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn type_error(&mut self, msg: &str) -> Val {
        let v = self.inner.type_error(msg);
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn obj_get(&mut self, o: Val, name: &str) -> Option<Val> {
        let io = self.to_inner(o);
        let got = self.inner.get(io, name).ok()?;
        if got.is_undefined() {
            return None;
        }
        Some(self.intern(got))
    }

    fn obj_set(&mut self, o: Val, name: &str, v: Val) {
        let io = self.to_inner(o);
        let iv = self.to_inner(v);
        self.inner.set(io, name, iv).ok();
    }

    fn fill_obj_entries(&mut self, o: Val, out: &mut ObjEntries) {
        out.clear();
        let io = self.to_inner(o);
        let mut raw_inline = [(0usize, 0usize, psychoscript::Val::undefined()); INLINE_VALS];
        let mut raw_len = 0usize;
        let mut raw_overflow: Vec<(usize, usize, psychoscript::Val<'_>)> = Vec::new();
        self.inner
            .for_each_own(io, |name, val| {
                let start = out.names.len();
                out.names.push_str(name);
                let end = out.names.len();
                if raw_len < INLINE_VALS {
                    raw_inline[raw_len] = (start, end, val);
                } else {
                    raw_overflow.push((start, end, val));
                }
                raw_len += 1;
                Ok(())
            })
            .ok();
        out.entries.reserve(raw_len);
        for &(start, end, iv) in &raw_inline[..raw_len.min(INLINE_VALS)] {
            out.entries.push((start, end, self.intern(iv)));
        }
        for (start, end, iv) in raw_overflow {
            out.entries.push((start, end, self.intern(iv)));
        }
    }

    fn fill_ui_prop_entries(&mut self, o: Val, out: &mut UiPropEntries) {
        out.clear();
        let io = self.to_inner(o);
        let mut raw_inline = [(UiPropKey::Name(0, 0), psychoscript::Val::undefined()); INLINE_VALS];
        let mut raw_len = 0usize;
        let mut raw_overflow: Vec<(UiPropKey, psychoscript::Val<'_>)> = Vec::new();
        self.inner
            .for_each_own(io, |name, val| {
                let key = match crate::ui::atoms::atom(name) {
                    Some(atom) => UiPropKey::Atom(atom),
                    None => {
                        let start = out.names.len();
                        out.names.push_str(name);
                        let end = out.names.len();
                        UiPropKey::Name(start, end)
                    }
                };
                if raw_len < INLINE_VALS {
                    raw_inline[raw_len] = (key, val);
                } else {
                    raw_overflow.push((key, val));
                }
                raw_len += 1;
                Ok(())
            })
            .ok();
        out.entries.reserve(raw_len);
        for &(key, iv) in &raw_inline[..raw_len.min(INLINE_VALS)] {
            out.entries.push((key, self.intern(iv)));
        }
        for (key, iv) in raw_overflow {
            out.entries.push((key, self.intern(iv)));
        }
    }

    fn obj_is_frozen(&self, o: Val) -> bool {
        self.inner.is_frozen(self.to_inner(o))
    }

    fn obj_freeze(&mut self, o: Val) -> bool {
        self.inner.freeze(self.to_inner(o))
    }

    fn obj_id(&self, o: Val) -> Option<u64> {
        self.inner.object_id(self.to_inner(o))
    }

    fn array_len(&mut self, a: Val) -> Option<usize> {
        let ia = self.to_inner(a);
        if let Some(len) = self.inner.array_len(ia) {
            return Some(len);
        }
        let len = self.inner.get(ia, "length").ok()?.as_f64()?;
        (len.is_finite() && len >= 0.0 && len <= u32::MAX as f64).then_some(len as usize)
    }

    fn array_get(&mut self, a: Val, index: usize) -> Option<Val> {
        u32::try_from(index)
            .ok()
            .and_then(|_| self.try_array_get(a, index).ok())
    }

    fn try_array_get(&mut self, a: Val, index: usize) -> Result<Val, Val> {
        let Ok(idx) = u32::try_from(index) else {
            return Ok(Val::Undefined);
        };
        let ia = self.to_inner(a);
        match self.inner.get_index(ia, idx) {
            Ok(got) => Ok(self.intern(got)),
            Err(err) => Err(self.intern(err)),
        }
    }

    #[inline]
    fn slot_mark(&self) -> usize {
        self.vals.len()
    }

    #[inline]
    fn truncate_slots(&mut self, mark: usize) {
        self.vals.truncate(mark);
    }

    fn array_push(&mut self, a: Val, item: Val) {
        let ia = self.to_inner(a);
        let iv = self.to_inner(item);
        self.inner.array_push(ia, iv).ok();
    }

    fn set_global(&mut self, name: &str, v: Val) {
        let iv = self.to_inner(v);
        self.inner.set_global(name, iv).ok();
    }

    fn get_global(&mut self, name: &str) -> Option<Val> {
        let got = self.inner.get_global(name).ok()?;
        if got.is_undefined() {
            return None;
        }
        Some(self.intern(got))
    }

    fn new_local_fn(&mut self, name: &str, f: LocalDirectFn) -> Val {
        let vm_id = self.vm_id;
        let garbage = self.garbage.clone();
        let made = self.inner.local_fn(name, move |inner, args| {
            invoke_direct(inner, args, vm_id, &garbage, |ctx, a| f(ctx, a))
        });
        match made {
            Ok(v) => self.intern_with_kind(v, SlotKind::Function),
            Err(_) => Val::Undefined,
        }
    }

    fn new_static_fn(&mut self, name: &str, f: StaticDirectFn) -> Val {
        let vm_id = self.vm_id;
        let garbage = self.garbage.clone();
        let made = self.inner.local_fn(name, move |inner, args| {
            invoke_direct(inner, args, vm_id, &garbage, f)
        });
        match made {
            Ok(v) => self.intern_with_kind(v, SlotKind::Function),
            Err(_) => Val::Undefined,
        }
    }

    fn new_indexed_fn(&mut self, name: &str, index: usize, f: IndexedDirectFn) -> Val {
        let vm_id = self.vm_id;
        let garbage = self.garbage.clone();
        let made = self.inner.local_fn(name, move |inner, args| {
            invoke_direct(inner, args, vm_id, &garbage, |ctx, a| f(ctx, a, index))
        });
        match made {
            Ok(v) => self.intern_with_kind(v, SlotKind::Function),
            Err(_) => Val::Undefined,
        }
    }

    fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        let inf = self.to_inner(f);
        let inthis = self.to_inner(this);
        let mut stack = [psychoscript::Val::undefined(); 8];
        let res = if args.len() <= stack.len() {
            for (dst, &src) in stack[..args.len()].iter_mut().zip(args) {
                *dst = self.to_inner(src);
            }
            self.inner.call(inf, inthis, &stack[..args.len()])
        } else {
            let inargs: Vec<psychoscript::Val<'_>> =
                args.iter().map(|&a| self.to_inner(a)).collect();
            self.inner.call(inf, inthis, &inargs)
        };
        match res {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => Err(self.intern(e)),
        }
    }

    fn root(&mut self, v: Val) -> Option<psychoscript::Root> {
        let iv = self.to_inner(v);
        self.inner.root(iv)
    }

    fn get_root(&mut self, root: psychoscript::Root) -> Val {
        match self.inner.get_root(root) {
            Some(v) => self.intern(v),
            None => Val::Undefined,
        }
    }

    fn unroot(&mut self, root: psychoscript::Root) {
        self.inner.unroot(root);
    }

    fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val> {
        match self.inner.eval_compiled(module) {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => Err(self.intern(e)),
        }
    }

    fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val> {
        match self.inner.eval_module(source, name) {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => Err(self.intern(e)),
        }
    }

    fn user_data_table(&self) -> Option<Rc<UserDataTable>> {
        self.inner.with_data::<UserDataMap, _>(|m| Rc::clone(&m.0))
    }
}
