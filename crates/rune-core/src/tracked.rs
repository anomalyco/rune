//! [`Tracked`]: state a view reads that tells `region`s when it changed.
//!
//! A region is a `memo` with no version of its own: what it read is its version.
//! Each `Tracked` value owns a recycled cell slot tagged with a monotonic per-slot generation,
//! paired with a global atomic version counter. Reading it (`Deref`) while a region builds
//! records the cell and its version with the region; writing it (`DerefMut`) bumps the version.
//! The next build reuses the region, without calling its closure, while every cell it read keeps
//! its generation and version (and its layout and caret reads hold, as any memo's do).
//!
//! ```
//! # use rune_core::Tracked;
//! # struct Tab;
//! # struct TextEdit;
//! # struct Cx<S>(std::marker::PhantomData<S>);
//! # struct El;
//! # impl El { fn child(self, _: El) -> Self { self } }
//! # fn col() -> El { El }
//! # fn region(_: &str, f: impl FnOnce() -> El) -> El { f() }
//! # fn tab_strip(_: &[Tab]) -> El { El }
//! # fn composer(_: &TextEdit) -> El { El }
//! struct App { tabs: Tracked<Vec<Tab>>, draft: Tracked<TextEdit> }
//! fn view(s: &App, _cx: &mut Cx<App>) -> El {
//!     col().child(region("tabs", || tab_strip(&s.tabs))).child(region("composer", || composer(&s.draft)))
//! }
//! ```
//!
//! A region goes stale only by reading state that isn't `Tracked` (a plain field, a global, a
//! `Cell`): when debug verification is enabled (`RUNE_VERIFY_REGION`, `RUNE_VERIFY_MEMO`,
//! `RUNE_MEMO_AUDIT`, `set_verify_mode`, or `Runtime::verify_memos`), debug builds rebuild reused
//! regions and print the first element that differs (`region_warnings`). Versions are stored
//! globally per slot with atomic operations,
//! so writes and drops on any thread invalidate reading scopes on every thread.

use std::cell::{Cell, RefCell};

mod deps;
mod slab;

pub(crate) use deps::{InlineHold, InlineRev, PullDep};
#[doc(hidden)]
pub use deps::{DepsCheck, RecordedDep, all_deps_hold, check_deps_inline, dedup_deps};
use slab::{
    CellKey, DEAD, alloc_cell, alloc_id, bump_tracked_key, drop_tracked_key, entry_holds,
    read_live_version, read_token_version, snapshot_version,
};

/// Maximum number of inactive [`ReadFrame`] slots retained in the thread-local stack once idle.
const MAX_POOLED_FRAMES: usize = 16;
/// Maximum `keys` or `deps` capacity retained per pooled [`ReadFrame`] after pop.
const MAX_POOLED_FRAME_CAP: usize = 64;

#[inline]
fn clear_capped<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > MAX_POOLED_FRAME_CAP {
        v.shrink_to(MAX_POOLED_FRAME_CAP);
    }
}

#[derive(Default)]
struct ReadFrame {
    keys: Vec<CellKey>,
    deps: Vec<RecordedDep>,
}

impl ReadFrame {
    #[inline]
    fn clear_retained(&mut self) {
        clear_capped(&mut self.keys);
        clear_capped(&mut self.deps);
    }

    #[inline]
    fn shrink_to_fit(&mut self) {
        if self.keys.capacity() > self.keys.len() {
            self.keys.shrink_to_fit();
        }
        if self.deps.capacity() > self.deps.len() {
            self.deps.shrink_to_fit();
        }
    }
}

struct ReadStack {
    frames: Vec<ReadFrame>,
    depth: usize,
}

impl ReadStack {
    const fn new() -> Self {
        Self {
            frames: Vec::new(),
            depth: 0,
        }
    }

    #[inline]
    fn active_mut(&mut self) -> Option<&mut ReadFrame> {
        self.depth
            .checked_sub(1)
            .and_then(|idx| self.frames.get_mut(idx))
    }

    #[inline]
    fn push(&mut self) {
        if self.depth == self.frames.len() {
            self.frames.push(ReadFrame::default());
        } else {
            debug_assert!(self.frames[self.depth].keys.is_empty());
            debug_assert!(self.frames[self.depth].deps.is_empty());
        }
        self.depth += 1;
    }

    #[inline]
    fn maybe_truncate_idle(&mut self) {
        if self.depth == 0 && self.frames.len() > MAX_POOLED_FRAMES {
            self.frames.truncate(MAX_POOLED_FRAMES);
            self.frames.shrink_to(MAX_POOLED_FRAMES);
        }
    }

    #[inline]
    fn pop_with<R>(&mut self, f: impl FnOnce(&mut ReadFrame) -> R) -> Option<R> {
        struct ClearOnDrop<'a>(&'a mut ReadStack);
        impl Drop for ClearOnDrop<'_> {
            fn drop(&mut self) {
                self.0.frames[self.0.depth].clear_retained();
                self.0.maybe_truncate_idle();
            }
        }
        let idx = self.depth.checked_sub(1)?;
        self.depth = idx;
        let guard = ClearOnDrop(self);
        let out = f(&mut guard.0.frames[idx]);
        drop(guard);
        Some(out)
    }

    #[inline]
    fn discard(&mut self) -> bool {
        self.pop_with(|_| ()).is_some()
    }

    fn shrink(&mut self) {
        self.frames.truncate(self.depth);
        if self.frames.capacity() > self.frames.len() {
            self.frames.shrink_to_fit();
        }
        for frame in &mut self.frames {
            frame.shrink_to_fit();
        }
    }
}

crate::tls::thread_local! {
    /// Monotonic per-thread mutation epoch (starts at 1; bumped on thread-exclusive Tracked writes/drops and local selector invalidations).
    static WRITE_EPOCH: Cell<u64> = const { Cell::new(1) };
    /// How many regions are building: reads are recorded only inside one.
    static RECORDING: Cell<u32> = const { Cell::new(0) };
    /// Cursor-indexed pool of cells and pull-validated selectors read by each building region;
    /// slots `0..depth` are active (innermost at `depth - 1`) and `depth..` are cleared for reuse.
    static READS: RefCell<ReadStack> = const { RefCell::new(ReadStack::new()) };
}

/// Bumps this thread's local selector invalidation epoch (`0` is reserved as "never verified").
#[inline]
pub(crate) fn bump_epoch() {
    WRITE_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1).max(1)))
        .ok();
}

/// Combined `(local_selector_epoch, global_tracked_epoch)` stamp for O(1) per-epoch selector
/// validation memoization across local selector invalidations and cross-thread `Tracked` writes
/// or drops.
#[inline]
pub(crate) fn current_epoch() -> (u64, u64) {
    let local = WRITE_EPOCH.try_with(Cell::get).unwrap_or(0);
    (local, slab::global_epoch())
}

/// Current reactive mutation epoch for inline [`check_deps_inline`] cache-hit validation.
#[doc(hidden)]
#[inline]
pub fn current_mutation_epoch() -> (u64, u64) {
    current_epoch()
}

/// A value whose reads and writes `region`s see. Use it like the value:
/// it derefs to it. A `&mut` borrow counts as a write whether or not it changes anything, which
/// only costs the regions that read it a rebuild; use [`Tracked::set`] to skip the version bump
/// when `T: PartialEq` and the new value equals the current one. Assign through it
/// (`*field = value`).
pub struct Tracked<T> {
    id: u64,
    key: CellKey,
    value: T,
}

impl<T> Tracked<T> {
    pub fn new(value: T) -> Self {
        Tracked { id: alloc_id(), key: alloc_cell(), value }
    }

    // These are associated functions (`Tracked::touch(&field)`), as `Rc`'s are, so they never
    // shadow a method of the value: `field.touch()` still calls the value's own.

    /// The value, without recording a read: for code outside the view (handlers, polls) that
    /// wants to read without paying the check, and for comparing.
    pub fn untracked(this: &Self) -> &T {
        &this.value
    }

    /// Replaces the value if it differs from the current one, returning `true` when it changed
    /// and bumped the cell's version.
    ///
    /// Pauses tracked read recording during the equality check so nested `Tracked` fields never
    /// attach stale reads, leaves the version untouched when `value == *this`, and bumps the
    /// version before dropping the replaced value.
    #[inline]
    pub fn set(this: &mut Self, value: T) -> bool
    where
        T: PartialEq,
    {
        let same = {
            let _paused = Paused::new();
            this.value == value
        };
        if same {
            return false;
        }
        let prev = std::mem::replace(&mut this.value, value);
        bump_tracked_key(this.key);
        drop(prev);
        true
    }

    /// Marks the value changed without borrowing it: for a value with interior mutability that
    /// changed behind a shared reference.
    pub fn touch(this: &Self) {
        bump_tracked_key(this.key);
    }

    /// The value's unique, strictly monotonic 64-bit cell id.
    ///
    /// Ids are never reused across drop and recreation, so `(Tracked::id, Tracked::version)` is
    /// always a unique stamp even while internal version-table slots are recycled with per-slot
    /// generations.
    pub fn id(this: &Self) -> u64 {
        this.id
    }

    /// How many writes the value has seen across all threads. A region that keeps rebuilding read
    /// a value whose version moves every frame: compare versions to find which.
    pub fn version(this: &Self) -> u64 {
        read_live_version(this.key)
    }

    /// A lightweight `Copy` read token for this cell, without recording a read or allocating a
    /// new cell id or slot. Pass it alongside a borrowed value (for example in an explicit context
    /// object) and call [`TrackedToken::record`] when the value is read inside a `region` or
    /// [`tracked_reads`] scope.
    #[inline]
    pub fn token(this: &Self) -> TrackedToken {
        TrackedToken { id: this.id, key: this.key }
    }

    #[cfg(test)]
    fn slot(this: &Self) -> u32 {
        this.key.slot
    }

    #[cfg(test)]
    fn packed_key(this: &Self) -> u64 {
        this.key.pack()
    }
}

/// A lightweight [`Copy`] handle pointing to an existing [`Tracked`] cell without owning its
/// value or allocating a new cell slot.
///
/// Obtain one with [`Tracked::token`], carry it alongside a plain reference in an explicit
/// context struct, and call [`record`](Self::record) where the underlying value is read. If a
/// `region` or [`tracked_reads`] scope is currently recording on this thread, the cell is added
/// to its dependencies just as dereferencing the owning [`Tracked`] would; otherwise `record` is
/// a no-op.
///
/// Dropping the owning [`Tracked`] (on any thread) invalidates any scope that recorded its token,
/// even after the underlying slot is recycled for a new [`Tracked`]. Calling
/// [`record`](Self::record) after drop never panics and marks the recording scope dirty so it
/// rebuilds instead of caching a stale snapshot. Cell ids and token identities are strictly
/// monotonic and globally unique, and versions are synchronized atomically across threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackedToken {
    id: u64,
    key: CellKey,
}

impl TrackedToken {
    /// Records a read of the underlying [`Tracked`] cell in the currently active `region` or
    /// [`tracked_reads`] scope on this thread, if any.
    #[inline]
    pub fn record(self) {
        record_key(self.key);
    }

    /// The underlying cell's unique, never-reused 64-bit id (matches [`Tracked::id`]); does not
    /// record a read.
    #[inline]
    pub fn id(self) -> u64 {
        self.id
    }

    /// How many writes the underlying cell has seen across all threads (matches
    /// [`Tracked::version`] while live, advances on drop, and returns `u64::MAX` once the dropped
    /// slot has been recycled); does not record a read.
    #[inline]
    pub fn version(self) -> u64 {
        read_token_version(self.key)
    }

    #[cfg(test)]
    fn packed_key(self) -> u64 {
        self.key.pack()
    }
}

#[inline]
fn with_active_frame(f: impl FnOnce(&mut ReadFrame)) {
    // `try_with` fails only once this thread's locals are torn down; no region can be
    // recording reads then, so there is nothing to record into.
    READS.try_with(|r| {
        if let Some(frame) = r.borrow_mut().active_mut() { f(frame); }
    }).ok();
}

#[inline]
fn record_key(key: CellKey) {
    if is_recording() { record_key_active(key); }
}

#[inline(never)]
fn record_key_active(key: CellKey) {
    with_active_frame(|frame| {
        if frame.keys.last() != Some(&key) { frame.keys.push(key); }
    });
}

#[inline]
pub(crate) fn record_dep(dep: RecordedDep) {
    if is_recording() { record_dep_active(dep); }
}

#[inline(never)]
fn record_dep_active(dep: RecordedDep) {
    with_active_frame(|frame| frame.deps.push(dep));
}

/// Appends already-recorded pull-validated selector dependencies into the active read frame
/// when recording is active, preserving exact chronological order across nested scopes.
#[doc(hidden)]
#[inline]
pub fn record_deps(deps: &[RecordedDep]) {
    if is_recording() && !deps.is_empty() { record_deps_active(deps); }
}

#[inline(never)]
fn record_deps_active(deps: &[RecordedDep]) {
    with_active_frame(|frame| frame.deps.extend_from_slice(deps));
}

impl<T> std::ops::Deref for Tracked<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        record_key(self.key);
        &self.value
    }
}

impl<T> std::ops::DerefMut for Tracked<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        bump_tracked_key(self.key);
        &mut self.value
    }
}

/// A value swapped out of its place (`mem::replace`, `mem::take`) counts as a write when it's
/// dropped, so a region that read it builds again; a swapped-out value kept alive doesn't, so
/// assign through it (`*field = value`) instead.
impl<T> Drop for Tracked<T> {
    #[inline]
    fn drop(&mut self) {
        drop_tracked_key(self.key);
    }
}

impl<T: Default> Default for Tracked<T> {
    fn default() -> Self {
        Tracked::new(T::default())
    }
}

/// Clones the value into a new cell, recording a read on `self`: the copy's writes don't touch the
/// original's regions.
impl<T: Clone> Clone for Tracked<T> {
    fn clone(&self) -> Self {
        Tracked::new((**self).clone())
    }
}

/// Formats the value without recording a read, so debug logging never alters reactive
/// subscriptions.
impl<T: std::fmt::Debug> std::fmt::Debug for Tracked<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

/// `a == b`: compares both values, recording reads on both cells.
impl<T: PartialEq> PartialEq for Tracked<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// `tracked == value`: compares the value, recording a read.
impl<T: PartialEq> PartialEq<T> for Tracked<T> {
    fn eq(&self, other: &T) -> bool {
        **self == *other
    }
}

impl<T: Eq> Eq for Tracked<T> {}

impl<T: std::hash::Hash> std::hash::Hash for Tracked<T> {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        (**self).hash(h)
    }
}

impl<A, T: FromIterator<A>> FromIterator<A> for Tracked<T> {
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Tracked::new(iter.into_iter().collect())
    }
}

/// `for x in &tracked`: iterates the value, recording a read.
impl<'a, T> IntoIterator for &'a Tracked<T> where &'a T: IntoIterator {
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        (**self).into_iter()
    }
}

/// `for x in &mut tracked`: iterates the value, counting as a write.
impl<'a, T> IntoIterator for &'a mut Tracked<T> where &'a mut T: IntoIterator {
    type Item = <&'a mut T as IntoIterator>::Item;
    type IntoIter = <&'a mut T as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        (**self).into_iter()
    }
}

impl<T> From<T> for Tracked<T> {
    fn from(value: T) -> Self {
        Tracked::new(value)
    }
}

/// Whether every packed generational `(key, version)` pair still matches a live cell at the exact
/// recorded generation and version across all threads.
#[doc(hidden)]
pub fn all_hold_generational(reads: &[(u64, u64)]) -> bool {
    reads.iter().all(|&(key, version)| entry_holds(CellKey::unpack(key), version))
}

/// Whether a single packed generational `(key, version)` pair still holds across all threads.
#[doc(hidden)]
pub fn key_holds(key: u64, version: u64) -> bool {
    entry_holds(CellKey::unpack(key), version)
}

/// The internal version-table slot encoded in a packed generational cell key (for `RUNE_REGION_MISS` diagnostics).
#[doc(hidden)]
#[inline]
pub fn key_slot(key: u64) -> u32 {
    CellKey::unpack(key).slot
}

/// The write count encoded in a recorded version snapshot (masks off the internal dead flag).
#[doc(hidden)]
#[inline]
pub fn key_version(version: u64) -> u64 {
    version & !DEAD
}

/// Approximate retained heap bytes of the global [`Tracked`] slot table and free-slot pool.
pub fn tracked_slab_bytes() -> usize {
    slab::tracked_slab_bytes()
}

/// Shrinks the global [`Tracked`] free-slot pool with 4×/2× hysteresis when oversized, and trims
/// inactive or over-provisioned frames in the calling thread's read-frame pool.
pub fn shrink_tracked_slab() {
    slab::shrink_tracked_slab();
    READS
        .try_with(|r| {
            if let Ok(mut stack) = r.try_borrow_mut() {
                stack.shrink();
            }
        })
        .ok();
}

/// Whether raw tracked reads currently contribute to a recording scope.
#[doc(hidden)]
#[inline] pub fn is_recording() -> bool { RECORDING.try_with(Cell::get).unwrap_or(0) > 0 }

/// Current active (unpaused) `ReadScope` nesting depth on this thread.
#[doc(hidden)]
#[inline] pub fn recording_depth() -> u32 { RECORDING.try_with(Cell::get).unwrap_or(0) }

/// Temporarily suppress raw reads, while allowing nested regions to record their own.
#[doc(hidden)]
pub struct Paused(u32);

impl Paused {
    pub fn new() -> Self { Self(pause()) }
}

impl Default for Paused {
    fn default() -> Self { Self::new() }
}

impl Drop for Paused {
    fn drop(&mut self) { resume(self.0); }
}

/// A region starts building: its reads go to a frame of their own.
#[doc(hidden)]
pub fn begin() {
    RECORDING.try_with(|c| c.set(c.get() + 1)).ok();
    // Fails only during TLS teardown, when no region builds; `end` tolerates the missing frame.
    READS.try_with(|r| r.borrow_mut().push()).ok();
}

/// A memo that isn't a region starts building: reads inside it record nothing (until a region
/// inside it begins). Returns what `resume` restores.
#[doc(hidden)]
pub fn pause() -> u32 {
    RECORDING.try_with(|c| c.replace(0)).unwrap_or(0)
}

#[doc(hidden)]
pub fn resume(recording: u32) {
    RECORDING.try_with(|c| c.set(recording)).ok();
}

#[inline]
fn prepare_keys(keys: &mut Vec<CellKey>) {
    if keys.len() > 1 {
        crate::sort::small_sort_unstable_by(keys, |a, b| a < b);
        keys.dedup();
    }
}

#[inline]
fn prepare_frame(frame: &mut ReadFrame) {
    prepare_keys(&mut frame.keys);
    dedup_deps(&mut frame.deps);
}

#[inline]
fn pop_frame_with<R>(f: impl FnOnce(&mut ReadFrame) -> R) -> Option<R> {
    RECORDING.try_with(|c| c.set(c.get().saturating_sub(1))).ok();
    READS
        .try_with(|r| r.borrow_mut().pop_with(f))
        .ok()
        .flatten()
}

#[inline]
fn drain_frame_into<K>(
    out_keys: &mut Vec<K>,
    out_deps: &mut Vec<RecordedDep>,
    map_key: impl Fn(CellKey, u64) -> K,
) {
    pop_frame_with(|frame| {
        prepare_frame(frame);
        if !frame.keys.is_empty() {
            if out_keys.capacity() == 0 {
                out_keys.reserve_exact(frame.keys.len());
            }
            out_keys.extend(
                frame
                    .keys
                    .iter()
                    .map(|&key| map_key(key, snapshot_version(key))),
            );
        }
        if !frame.deps.is_empty() {
            if out_deps.capacity() == 0 {
                out_deps.reserve_exact(frame.deps.len());
            }
            out_deps.append(&mut frame.deps);
        }
    });
}

fn end_frame_into(out: &mut Reads) {
    clear_capped(&mut out.keys);
    clear_capped(&mut out.deps);
    drain_frame_into(&mut out.keys, &mut out.deps, |key, ver| (key, ver));
}

/// The region that `begin` started finished: the cells it read, each once, keyed by packed
/// generational cell key `(slot << 32 | generation)` so ABA slot reuse (including mid-scope
/// drop-and-reuse) never aliases a stale dependency.
#[doc(hidden)]
pub fn end_generational() -> Vec<(u64, u64)> {
    pop_frame_with(|frame| {
        prepare_keys(&mut frame.keys);
        frame
            .keys
            .iter()
            .map(|&key| (key.pack(), snapshot_version(key)))
            .collect()
    })
    .unwrap_or_default()
}

fn end_generational_into(states: &mut Vec<(u64, u64)>, deps: &mut Vec<RecordedDep>) {
    drain_frame_into(states, deps, |key, ver| (key.pack(), ver));
}

/// Like [`end_generational`], also returning deduplicated pull-validated
/// [`Selector`](crate::Selector) dependencies recorded inside the frame.
#[doc(hidden)]
pub fn end_generational_with_deps() -> (Vec<(u64, u64)>, Vec<RecordedDep>) {
    let mut states = Vec::new();
    let mut deps = Vec::new();
    end_generational_into(&mut states, &mut deps);
    (states, deps)
}

/// The [`Tracked`] values and [`Selector`](crate::Selector) outputs a closure read, at the
/// versions and output revisions it observed ([`tracked_reads`]): for keeping a value derived
/// from state outside a region (a poll's derived list, a cache in a handler) while its inputs hold.
#[derive(Clone, Debug, Default)]
pub struct Reads {
    keys: Vec<(CellKey, u64)>,
    deps: Vec<RecordedDep>,
}

impl Reads {
    /// Whether any raw [`Tracked`] key read was written or dropped since, without invoking
    /// pull-validated [`Selector`](crate::Selector) closures.
    #[inline]
    pub(crate) fn keys_changed(&self) -> bool {
        self.keys.iter().any(|&(key, version)| !entry_holds(key, version))
    }

    /// Pull-validated [`Selector`](crate::Selector) dependencies in exact first-read order.
    #[inline]
    pub(crate) fn deps(&self) -> &[RecordedDep] {
        &self.deps
    }

    /// Whether every recorded key is still live (no dead token snapshot) and every upstream
    /// [`Selector`](crate::Selector) dependency was verified clean at `epoch`.
    #[inline]
    pub(crate) fn all_verified_at(&self, epoch: (u64, u64)) -> bool {
        self.keys.iter().all(|&(key, ver)| ver & DEAD == 0 && key.generation & 1 != 0)
            && self.deps.iter().all(|dep| dep.is_verified_at(epoch))
    }

    /// Whether any value read was written or dropped since, or any pull-validated
    /// [`Selector`](crate::Selector) dependency advanced its output revision.
    pub fn changed(&self) -> bool {
        self.keys_changed() || (!self.deps.is_empty() && !all_deps_hold(&self.deps))
    }

    /// Counts the values as read again, by a region building around a caller that reuses what
    /// it derived from them instead of reading them.
    pub fn read(&self) {
        if is_recording() && (!self.keys.is_empty() || !self.deps.is_empty()) {
            // Fails only during TLS teardown, when no region is recording reads.
            READS
                .try_with(|r| {
                    if let Some(frame) = r.borrow_mut().active_mut() {
                        frame.keys.extend(self.keys.iter().map(|&(key, _)| key));
                        frame.deps.extend_from_slice(&self.deps);
                    }
                })
                .ok();
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.keys.len() + self.deps.len()
    }

    #[cfg(test)]
    pub(crate) fn buf_stats(&self) -> (usize, usize, usize, usize) {
        (
            self.keys.as_ptr().addr(),
            self.keys.capacity(),
            self.deps.as_ptr().addr(),
            self.deps.capacity(),
        )
    }
}

/// Runs `f`, recording which [`Tracked`] values and [`Selector`](crate::Selector) outputs it reads.
/// A region building around the call reads them too.
pub fn tracked_reads<R>(f: impl FnOnce() -> R) -> (R, Reads) {
    let scope = ReadScope::new();
    let out = f();
    let reads = scope.finish_reads();
    reads.read();
    (out, reads)
}

/// A nested read frame, restored even when its computation unwinds.
#[doc(hidden)]
pub struct ReadScope(bool);

impl ReadScope {
    pub fn new() -> Self {
        begin();
        Self(true)
    }

    pub(crate) fn finish_reads(self) -> Reads {
        let mut out = Reads::default();
        self.finish_reads_into(&mut out);
        out
    }

    pub(crate) fn finish_reads_into(mut self, out: &mut Reads) {
        self.0 = false;
        end_frame_into(out);
    }

    pub fn finish_generational(mut self) -> Vec<(u64, u64)> {
        self.0 = false;
        end_generational()
    }

    /// Ends this scope and appends its deduplicated generational `(key, version)` pairs and
    /// pull-validated [`Selector`](crate::Selector) dependencies into `states` and `deps`,
    /// reusing their existing heap capacity without allocating temporary result vectors.
    ///
    /// Existing entries in `states` and `deps` are preserved so callers propagating reads from
    /// nested scopes can append directly before deduplicating.
    pub fn finish_generational_into(
        mut self,
        states: &mut Vec<(u64, u64)>,
        deps: &mut Vec<RecordedDep>,
    ) {
        self.0 = false;
        end_generational_into(states, deps);
    }

    pub fn finish_generational_with_deps(self) -> (Vec<(u64, u64)>, Vec<RecordedDep>) {
        let mut states = Vec::new();
        let mut deps = Vec::new();
        self.finish_generational_into(&mut states, &mut deps);
        (states, deps)
    }
}

impl Default for ReadScope {
    fn default() -> Self { Self::new() }
}

impl Drop for ReadScope {
    fn drop(&mut self) {
        // Only decrement when a frame popped (or after TLS teardown) so `RECORDING` matches `depth`.
        if self.0
            && READS
                .try_with(|r| r.try_borrow_mut().is_ok_and(|mut s| s.discard()))
                .unwrap_or(true)
        {
            RECORDING.try_with(|c| c.set(c.get().saturating_sub(1))).ok();
        }
    }
}

#[cfg(test)]
#[path = "tracked_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tracked/clone_tests.rs"]
mod clone_tests;

#[cfg(test)]
#[path = "tracked/pool_tests.rs"]
mod pool_tests;
