//! Safe (`#![forbid(unsafe_code)]`) adapter over native `psychoscript::LiveSession` and
//! `psychoscript::HostCtx<'a>`, providing copyable lifetime-free [`Val`] / [`Key`] / [`ValHandle`]
//! / [`FnHandle`] handles, GC-reclaimed single-thread host closures, and zero-trampoline
//! [`Session::with_ctx`].

mod ctx;
mod raw;
mod retained;
#[cfg(test)]
mod tests;

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};

pub use ctx::HostCtx;
pub(crate) use ctx::clear_obj_entries_pool;
use raw::RawCtx;
pub(crate) use retained::{cached_runtimes_retained_bytes_dedup, try_lock_unpoisoned};

static NEXT_VM_ID: AtomicU64 = AtomicU64::new(1);

/// Hard upper bound on host-interned static property keys so unbounded dynamic keys can never leak.
pub const MAX_INTERNED_KEYS: usize = 4096;

/// Hard upper bound on total UTF-8 bytes held in the global [`Key`] intern table so oversized
/// dynamic keys can never cause unbounded permanent heap growth within [`MAX_INTERNED_KEYS`].
pub const MAX_INTERNED_BYTES: usize = 1024 * 1024;

/// Maximum UTF-8 byte length shown verbatim for a rejected key in a [`Key::intern`] panic message.
const MAX_PANIC_KEY_PREVIEW_BYTES: usize = 128;

/// Interned JS property key (`Copy`, lock-free `&'static str` access).
///
/// Use [`Key::new`] for compile-time static names, [`Key::intern`] or [`Key::try_intern`] for
/// runtime-known static names, and `obj_get_str` / `obj_set_str` for dynamic or untrusted JS
/// object keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(&'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InternCap {
    Keys,
    Bytes,
}

#[derive(Default)]
struct KeyTable {
    set: FxHashSet<&'static str>,
    bytes: usize,
}

struct KeyPool {
    table: RwLock<KeyTable>,
    max_keys: usize,
    max_bytes: usize,
}

impl KeyPool {
    fn new(max_keys: usize, max_bytes: usize) -> Self {
        Self {
            table: RwLock::new(KeyTable::default()),
            max_keys,
            max_bytes,
        }
    }

    fn lookup(&self, name: &str) -> Option<Key> {
        if name.len() > self.max_bytes {
            return None;
        }
        let read = self.table.read().unwrap_or_else(|e| e.into_inner());
        read.set.get(name).copied().map(Key)
    }

    fn try_intern_with(
        &self,
        name: &str,
        alloc: impl FnOnce(&str) -> &'static str,
    ) -> Result<Key, InternCap> {
        if name.len() > self.max_bytes {
            return Err(InternCap::Bytes);
        }
        if let Some(existing) = self.lookup(name) {
            return Ok(existing);
        }
        let mut write = self.table.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = write.set.get(name) {
            return Ok(Key(existing));
        }
        if write.set.len() >= self.max_keys {
            return Err(InternCap::Keys);
        }
        let Some(next_bytes) = write.bytes.checked_add(name.len()) else {
            return Err(InternCap::Bytes);
        };
        if next_bytes > self.max_bytes {
            return Err(InternCap::Bytes);
        }
        let leaked = alloc(name);
        write.set.insert(leaked);
        write.bytes = next_bytes;
        Ok(Key(leaked))
    }

    fn intern_with(&self, name: &str, alloc: impl FnOnce(&str) -> &'static str) -> Key {
        match self.try_intern_with(name, alloc) {
            Ok(key) => key,
            Err(cap) => panic_intern_cap(cap, self.max_keys, self.max_bytes, name),
        }
    }

    fn retained_bytes(&self) -> usize {
        let read = self.table.read().unwrap_or_else(|e| e.into_inner());
        let cap = read.set.capacity();
        if read.set.is_empty() && cap == 0 {
            return 0;
        }
        read.bytes
            .saturating_add(cap.saturating_mul(std::mem::size_of::<&'static str>() + 1))
    }
}

fn leak_str(name: &str) -> &'static str {
    Box::leak(name.to_owned().into_boxed_str())
}

fn format_key_preview(name: &str) -> String {
    if name.len() <= MAX_PANIC_KEY_PREVIEW_BYTES {
        format!("{name:?}")
    } else {
        let end = name.floor_char_boundary(MAX_PANIC_KEY_PREVIEW_BYTES);
        let prefix = &name[..end];
        format!("{prefix:?}... ({} bytes)", name.len())
    }
}

#[cold]
#[inline(never)]
fn panic_intern_cap(cap: InternCap, max_keys: usize, max_bytes: usize, name: &str) -> ! {
    let preview = format_key_preview(name);
    match cap {
        InternCap::Keys => panic!(
            "Key::intern exceeded {max_keys} keys (avoid interning dynamic keys; use obj_get_str/obj_set_str or Key::try_intern; last: {preview})"
        ),
        InternCap::Bytes => panic!(
            "Key::intern exceeded {max_bytes} bytes (avoid interning dynamic keys; use obj_get_str/obj_set_str or Key::try_intern; last: {preview})"
        ),
    }
}

static KEYS: OnceLock<KeyPool> = OnceLock::new();

fn keys() -> &'static KeyPool {
    KEYS.get_or_init(|| KeyPool::new(MAX_INTERNED_KEYS, MAX_INTERNED_BYTES))
}

/// Approximate Rust-heap bytes permanently retained by the global [`Key`] intern table
/// (leaked UTF-8 key strings plus hash-table buckets); returns `0` until initialized.
#[must_use]
pub fn key_pool_retained_bytes() -> usize {
    KEYS.get().map_or(0, KeyPool::retained_bytes)
}

impl Key {
    /// Creates a [`Key`] directly from a compile-time static property name without locking or
    /// consuming [`MAX_INTERNED_KEYS`] / [`MAX_INTERNED_BYTES`] capacity.
    #[inline]
    pub const fn new(name: &'static str) -> Self {
        Key(name)
    }

    /// Looks up an already-interned property `name` without allocating or leaking.
    #[inline]
    #[must_use]
    pub fn lookup(name: &str) -> Option<Self> {
        keys().lookup(name)
    }

    /// Interns a host-known property `name` and returns its compact [`Key`], or `None` if
    /// inserting a new entry would exceed [`MAX_INTERNED_KEYS`] or [`MAX_INTERNED_BYTES`].
    ///
    /// Already-interned keys always return `Some` even after the table is full. For dynamic or
    /// untrusted JS object keys, prefer [`HostCtx::obj_get_str`] and [`HostCtx::obj_set_str`],
    /// which never retain entries in the global table.
    #[must_use]
    pub fn try_intern(name: &str) -> Option<Self> {
        keys().try_intern_with(name, leak_str).ok()
    }

    /// Interns a host-known property `name` and returns its compact [`Key`].
    ///
    /// # Panics
    ///
    /// Panics in both debug and release builds if `name` is not already interned and inserting it
    /// would exceed [`MAX_INTERNED_KEYS`] or [`MAX_INTERNED_BYTES`]. The lock is released before
    /// panicking so the intern table is never poisoned. Use [`Key::try_intern`] to handle capacity
    /// exhaustion without panicking, [`Key::new`] for compile-time static names, and
    /// [`HostCtx::obj_get_str`] / [`HostCtx::obj_set_str`] for dynamic or untrusted keys.
    pub fn intern(name: &str) -> Self {
        keys().intern_with(name, leak_str)
    }

    /// Returns the static string name for this key without locking.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Classification of a heap-backed [`Val::Slot`] captured at intern time (O(1) tag check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Str,
    Object,
    Array,
    Function,
    Bytes,
    Other,
}

/// A live JS value valid within the active [`HostCtx`] call frame.
///
/// Heap-backed values carry `(frame_gen, slot_index, SlotKind)` so stale values can never alias
/// another call frame's slots.
#[derive(Clone, Copy, Debug)]
pub enum Val {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Slot(u32, u32, SlotKind),
}

impl Val {
    pub const UNDEFINED: Val = Val::Undefined;
    pub const NULL: Val = Val::Null;

    #[inline]
    pub const fn bool(b: bool) -> Self {
        Val::Bool(b)
    }

    #[inline]
    pub const fn num(n: f64) -> Self {
        Val::Num(n)
    }

    #[inline]
    pub const fn is_undefined(self) -> bool {
        matches!(self, Val::Undefined)
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        matches!(self, Val::Null)
    }

    #[inline]
    pub const fn is_nullish(self) -> bool {
        matches!(self, Val::Undefined | Val::Null)
    }

    #[inline]
    pub const fn is_str(self) -> bool {
        matches!(self, Val::Slot(_, _, SlotKind::Str))
    }

    #[inline]
    pub const fn is_obj_ref(self) -> bool {
        matches!(
            self,
            Val::Slot(
                _,
                _,
                SlotKind::Object | SlotKind::Array | SlotKind::Function | SlotKind::Bytes
            )
        )
    }

    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub fn as_i64(self) -> Option<i64> {
        let n = self.as_f64()?;
        if n.is_finite()
            && n.fract() == 0.0
            && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n)
        {
            Some(n as i64)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_u32(self) -> Option<u32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= 0.0 && n <= u32::MAX as f64 {
            Some(n as u32)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_i32(self) -> Option<i32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= i32::MIN as f64 && n <= i32::MAX as f64 {
            Some(n as i32)
        } else {
            None
        }
    }
}

impl From<bool> for Val {
    #[inline]
    fn from(b: bool) -> Self {
        Val::Bool(b)
    }
}

impl From<f64> for Val {
    #[inline]
    fn from(n: f64) -> Self {
        Val::Num(n)
    }
}

impl From<i32> for Val {
    #[inline]
    fn from(n: i32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u32> for Val {
    #[inline]
    fn from(n: u32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<i64> for Val {
    #[inline]
    fn from(n: i64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u64> for Val {
    #[inline]
    fn from(n: u64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<usize> for Val {
    #[inline]
    fn from(n: usize) -> Self {
        Val::Num(n as f64)
    }
}

/// A GC-rooted handle to any JS value pinned in a [`Session`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValHandle {
    pub(crate) root: Option<psychoscript::Root>,
}

impl ValHandle {
    /// Underlying native [`psychoscript::Root`], if this handle pinned a live value.
    #[inline]
    pub const fn root(self) -> Option<psychoscript::Root> {
        self.root
    }
}

/// A GC-rooted handle to a callable JS function pinned in a [`Session`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FnHandle {
    pub(crate) root: psychoscript::Root,
}

impl FnHandle {
    /// Underlying native [`psychoscript::Root`].
    #[inline]
    pub const fn root(self) -> psychoscript::Root {
        self.root
    }
}

/// Receiver and argument slice passed to a local direct host function.
#[derive(Clone, Copy)]
pub struct DirectArgs<'a> {
    this: Val,
    args: &'a [Val],
}

impl<'a> DirectArgs<'a> {
    #[inline]
    pub(crate) fn new(this: Val, args: &'a [Val]) -> Self {
        DirectArgs { this, args }
    }

    #[inline]
    pub(crate) fn tail(&self) -> DirectArgs<'a> {
        DirectArgs {
            this: self.this,
            args: self.args.get(1..).unwrap_or(&[]),
        }
    }

    #[inline]
    pub fn this(&self) -> Val {
        self.this
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.args.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Val {
        self.args.get(index).copied().unwrap_or(Val::UNDEFINED)
    }
}

/// Shared per-VM queue of native pinned [`psychoscript::Root`]s released when Rust handles drop.
pub(crate) type GarbageQueue = Rc<RefCell<Vec<psychoscript::Root>>>;

pub(crate) type UserDataTable = RefCell<FxHashMap<TypeId, Box<dyn Any>>>;

/// Per-session typed user-data map stored inside `LiveSession`'s native thread-local store.
/// Wrapped in `Rc` so callers can clone the handle and drop `LiveStore` and `HostCtx` borrows
/// before invoking user closures.
#[derive(Default)]
pub(crate) struct UserDataMap(pub(crate) Rc<UserDataTable>);

pub(crate) fn user_data_set<T: Any + 'static>(table: &UserDataTable, data: T) {
    let old = table.borrow_mut().insert(TypeId::of::<T>(), Box::new(data));
    drop(old);
}

pub(crate) fn user_data_get<T: Any + Clone + 'static>(table: &UserDataTable) -> Option<T> {
    table
        .borrow()
        .get(&TypeId::of::<T>())
        .and_then(|b| b.downcast_ref::<T>())
        .cloned()
}

pub(crate) fn user_data_with<T: Any + 'static, R>(
    table: &UserDataTable,
    f: impl FnOnce(&T) -> R,
) -> Option<R> {
    let map = table.borrow();
    let item = map.get(&TypeId::of::<T>())?.downcast_ref::<T>()?;
    Some(f(item))
}

pub(crate) fn user_data_with_mut<T: Any + 'static, R>(
    table: &UserDataTable,
    f: impl FnOnce(&mut T) -> R,
) -> Option<R> {
    let mut map = table.borrow_mut();
    let item = map.get_mut(&TypeId::of::<T>())?.downcast_mut::<T>()?;
    Some(f(item))
}

pub(crate) fn user_data_with_or_default<T: Any + Default + 'static, R>(
    table: &UserDataTable,
    f: impl FnOnce(&mut T) -> R,
) -> Option<R> {
    let mut map = table.borrow_mut();
    let entry = map
        .entry(TypeId::of::<T>())
        .or_insert_with(|| Box::new(T::default()));
    let item = entry.downcast_mut::<T>()?;
    Some(f(item))
}

/// Bootstrap-captured `JSON.parse` function root, immune to script tampering with global `JSON`.
pub(crate) struct JsonParseRoot(pub(crate) psychoscript::Root);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LimitsKey {
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    max_heap_bytes: Option<u64>,
    max_value_depth: Option<usize>,
    max_source_bytes: Option<usize>,
    slice_ms: Option<u64>,
    max_steps: Option<u64>,
    clock_thread_cpu: bool,
}

impl From<psychoscript::Limits> for LimitsKey {
    fn from(l: psychoscript::Limits) -> Self {
        let psychoscript::Limits {
            timeout_ms,
            max_output_bytes,
            max_heap_bytes,
            max_value_depth,
            max_source_bytes,
            clock,
            slice_ms,
            max_steps,
        } = l;
        LimitsKey {
            timeout_ms,
            max_output_bytes,
            max_heap_bytes,
            max_value_depth,
            max_source_bytes,
            slice_ms,
            max_steps,
            clock_thread_cpu: clock == psychoscript::Clock::ThreadCpu,
        }
    }
}

static RUNTIME_CACHE: OnceLock<Mutex<FxHashMap<LimitsKey, psychoscript::Runtime>>> =
    OnceLock::new();
static EMPTY_PROGRAM_COMPILED: OnceLock<Option<psychoscript::Compiled>> = OnceLock::new();

fn cached_runtime(limits: psychoscript::Limits) -> psychoscript::Runtime {
    let cache = RUNTIME_CACHE.get_or_init(|| Mutex::new(FxHashMap::default()));
    let key = LimitsKey::from(limits);
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rt) = map.get(&key) {
        return rt.clone();
    }
    let rt = psychoscript::Runtime::make().limits(limits);
    if map.len() >= 64 {
        map.clear();
    }
    map.insert(key, rt.clone());
    rt
}

fn empty_program_code() -> psychoscript::Code<'static> {
    const BOOT: &str = "return undefined;";
    match EMPTY_PROGRAM_COMPILED
        .get_or_init(|| psychoscript::Runtime::make().compile(BOOT).ok())
        .as_ref()
    {
        Some(c) => psychoscript::Code::Compiled(c),
        None => psychoscript::Code::Source(BOOT),
    }
}

/// A long-lived single-thread PsychoScript VM session over native [`psychoscript::LiveSession`].
pub struct Session {
    inner: psychoscript::LiveSession,
    vm_id: u64,
    pub(super) garbage: GarbageQueue,
    pub(super) last_heap_bytes: Cell<usize>,
}

impl Session {
    /// Starts a fresh live session with `limits`, reusing a cached [`psychoscript::Runtime`].
    pub fn start(limits: psychoscript::Limits) -> Result<Self, psychoscript::Diagnostic> {
        let rt = cached_runtime(limits);
        Self::start_with_runtime(&rt)
    }

    /// Starts a fresh live session from an already-configured [`psychoscript::Runtime`]
    /// (for example, one carrying precompiled boot modules via [`psychoscript::Runtime::boot_modules`]).
    pub(crate) fn start_with_runtime(
        rt: &psychoscript::Runtime,
    ) -> Result<Self, psychoscript::Diagnostic> {
        let vm_id = NEXT_VM_ID.fetch_add(1, Ordering::Relaxed);
        let opts = psychoscript::ProgramOptions::new().run_id(vm_id.to_string());
        let mut inner = rt.live_session(empty_program_code(), &opts)?;
        inner.set_data(UserDataMap::default());
        // Capture the original `JSON.parse` before any user code can mutate `JSON`.
        let json_parse_root = inner.enter(|raw| {
            let json = raw.get_global("JSON").ok()?;
            let parse = raw.get(json, "parse").ok()?;
            raw.root(parse)
        })?;
        if let Some(root) = json_parse_root {
            inner.set_data(JsonParseRoot(root));
        }
        let _ = inner.take_logs();
        Ok(Session {
            inner,
            vm_id,
            garbage: Rc::default(),
            last_heap_bytes: Cell::new(0),
        })
    }

    /// Unique identifier for this VM session.
    #[inline]
    pub fn vm_id(&self) -> u64 {
        self.vm_id
    }

    /// Whether a fatal runtime limit (timeout/slice/memory/internal error) has ended this session.
    #[inline]
    pub fn is_fatal(&self) -> bool {
        self.inner.is_fatal()
    }

    /// Releases any pinned JS roots queued by dropped `JsVal` / `JsObj` / `JsFn` / `Callback` handles.
    #[inline]
    pub(crate) fn collect_pins(&mut self) {
        let roots = std::mem::take(&mut *self.garbage.borrow_mut());
        if !roots.is_empty() {
            self.inner.unroot(&roots);
        }
    }

    /// Enters the session directly on the calling thread with zero JS trampoline overhead.
    ///
    /// Microtasks spawned during `f` are drained before returning, idle GC runs automatically,
    /// and buffered VM logs are drained so they never accumulate across frames.
    pub fn with_ctx<R>(
        &mut self,
        f: impl FnOnce(&mut HostCtx<'_>) -> R,
    ) -> Result<R, psychoscript::Diagnostic> {
        self.collect_pins();
        let vm_id = self.vm_id;
        let garbage = Rc::downgrade(&self.garbage);
        let res = self.inner.enter(|inner| {
            let mut raw = RawCtx::new(inner, vm_id, garbage);
            let mut ctx = HostCtx::new(&mut raw);
            f(&mut ctx)
        });
        let _ = self.inner.take_logs();
        self.last_heap_bytes.set(0);
        res
    }

    /// Releases a slice of native [`psychoscript::Root`] handles in O(1) per root without entering JS.
    #[inline]
    pub fn unpin_roots(&mut self, roots: &[psychoscript::Root]) {
        if !roots.is_empty() {
            self.inner.unroot(roots);
            self.last_heap_bytes.set(0);
        }
    }

    /// Releases a pinned [`ValHandle`].
    #[inline]
    pub fn unpin_val(&mut self, h: ValHandle) {
        if let Some(root) = h.root {
            self.inner.unroot(&[root]);
            self.last_heap_bytes.set(0);
        }
    }

    /// Releases a pinned [`FnHandle`].
    #[inline]
    pub fn unpin_fn(&mut self, h: FnHandle) {
        self.inner.unroot(&[h.root]);
        self.last_heap_bytes.set(0);
    }

    pub(super) fn user_data_table(&self) -> Option<Rc<UserDataTable>> {
        self.inner.with_data::<UserDataMap, _>(|m| Rc::clone(&m.0))
    }

    /// Stores typed per-VM host state without entering JS.
    pub fn set_user_data<T: Any + 'static>(&self, data: T) {
        if let Some(table) = self.user_data_table() {
            user_data_set(&table, data);
        }
    }

    /// Clones typed per-VM host state without entering JS.
    pub fn get_user_data<T: Any + Clone + 'static>(&self) -> Option<T> {
        let table = self.user_data_table()?;
        user_data_get(&table)
    }

    /// Borrows typed per-VM host state immutably without entering JS.
    pub fn with_user_data<T: Any + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let table = self.user_data_table()?;
        user_data_with(&table, f)
    }

    /// Borrows typed per-VM host state mutably without entering JS.
    pub fn with_user_data_mut<T: Any + 'static, R>(
        &self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        user_data_with_mut(&table, f)
    }

    /// Borrows typed per-VM host state mutably, inserting `T::default()` if absent.
    pub fn with_user_data_or_default<T: Default + 'static, R>(
        &self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        user_data_with_or_default(&table, f)
    }

    /// Drains unhandled promise rejections collected since the last call (and any buffered VM logs).
    pub fn take_unhandled_rejections(&mut self) -> Vec<String> {
        let _ = self.inner.take_logs();
        self.last_heap_bytes.set(0);
        self.inner.take_unhandled_rejections()
    }

    /// Runs one bounded incremental GC step when due without walking the full heap graph.
    #[inline]
    pub fn gc_step(&mut self) {
        self.inner.gc_step();
        self.last_heap_bytes.set(0);
    }

    /// Runs a full garbage collection cycle, reclaiming unreachable JS values and local closures,
    /// and refreshes cached heap bytes.
    #[inline]
    pub fn collect_garbage(&mut self) {
        self.collect_pins();
        self.inner.collect_garbage();
        self.last_heap_bytes.set(self.inner.heap_bytes());
    }

    /// Walks the live heap graph now, caches the reachable byte count, and returns it.
    #[inline]
    pub fn measure_memory(&self) -> usize {
        let bytes = self.inner.heap_bytes();
        self.last_heap_bytes.set(bytes);
        bytes
    }

    /// Returns the live reachable heap bytes of this session, reusing the cached sample when the
    /// VM has not run since the last measurement or full GC and measuring on demand otherwise.
    #[inline]
    pub fn memory_bytes(&self) -> usize {
        let cached = self.last_heap_bytes.get();
        if cached == 0 {
            self.measure_memory()
        } else {
            cached
        }
    }

    /// Detailed breakdown of approximate heap and VM-table memory allocated by this session.
    #[inline]
    pub fn allocated_bytes(&self) -> psychoscript::AllocatedBytes {
        self.inner.allocated_bytes()
    }

    /// Like [`Session::allocated_bytes`], deduplicating shared `Arc` allocations across sessions
    /// via `seen_shared`.
    #[inline]
    pub fn allocated_bytes_dedup(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> psychoscript::AllocatedBytes {
        self.inner.allocated_bytes_dedup(seen_shared)
    }
}
