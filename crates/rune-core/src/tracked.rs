//! [`Tracked`]: state a view reads that tells `region`s when it changed.
//!
//! A region is a `memo` with no version of its own: what it read is its version.
//! Each `Tracked` value owns a recycled cell slot tagged with a monotonic per-slot generation,
//! paired with a per-thread version counter. Reading it (`Deref`) while a region builds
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
//! `Cell`): debug builds build every reused region again and print the first element that
//! differs (`region_warnings`). Versions belong to the UI thread that reads and writes them.

use std::cell::{Cell, RefCell};

mod deps;
mod slab;

pub(crate) use deps::{InlineHold, InlineRev, PullDep};
#[doc(hidden)]
pub use deps::{DepsCheck, RecordedDep, all_deps_hold, check_deps_inline, dedup_deps};
use slab::{
    CellKey, DEAD, VersionTable, alloc_cell, alloc_id, dead_entry_version, entry_holds, free_cell,
    slot_generation, snapshot_version,
};

#[derive(Default)]
struct ReadFrame {
    keys: Vec<CellKey>,
    deps: Vec<RecordedDep>,
}

thread_local! {
    /// Each slot's version on this thread, paged to avoid gap allocations; an unwritten live cell is at 0.
    static VERSIONS: RefCell<VersionTable> = const { RefCell::new(VersionTable::new()) };
    /// Monotonic per-thread mutation epoch (starts at 1; bumped on every local write, drop, or selector invalidation).
    static WRITE_EPOCH: Cell<u64> = const { Cell::new(1) };
    /// How many regions are building: reads are recorded only inside one.
    static RECORDING: Cell<u32> = const { Cell::new(0) };
    /// The cells and pull-validated selectors read by each building region, innermost last.
    static READS: RefCell<Vec<ReadFrame>> = const { RefCell::new(Vec::new()) };
}

/// Bumps this thread's reactive mutation epoch (`0` is reserved as "never verified").
#[inline]
pub(crate) fn bump_epoch() {
    WRITE_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1).max(1)))
        .ok();
}

/// Combined `(local_write_epoch, global_drop_epoch)` stamp for O(1) per-epoch selector validation memoization.
#[inline]
pub(crate) fn current_epoch() -> (u64, u64) {
    let local = WRITE_EPOCH.try_with(Cell::get).unwrap_or(0);
    (local, slab::drop_epoch())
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
    id: u32,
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
        bump(this.key);
        drop(prev);
        true
    }

    /// Marks the value changed without borrowing it: for a value with interior mutability that
    /// changed behind a shared reference.
    pub fn touch(this: &Self) {
        bump(this.key);
    }

    /// The value's unique, strictly monotonic cell id.
    ///
    /// Ids are never reused across drop and recreation, so `(Tracked::id, Tracked::version)` is
    /// always a unique stamp even while internal version-table slots are recycled with per-slot
    /// generations.
    pub fn id(this: &Self) -> u32 {
        this.id
    }

    /// How many writes the value has seen on this thread. A region that keeps rebuilding read a
    /// value whose version moves every frame: compare versions to find which.
    pub fn version(this: &Self) -> u64 {
        version_live(this.key)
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
/// monotonic and globally unique while versions belong to the thread that reads and writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackedToken {
    id: u32,
    key: CellKey,
}

impl TrackedToken {
    /// Records a read of the underlying [`Tracked`] cell in the currently active `region` or
    /// [`tracked_reads`] scope on this thread, if any.
    #[inline]
    pub fn record(self) {
        record_key(self.key);
    }

    /// The underlying cell's unique, never-reused id (matches [`Tracked::id`]); does not record
    /// a read.
    #[inline]
    pub fn id(self) -> u32 {
        self.id
    }

    /// How many writes the underlying cell has seen on this thread (matches
    /// [`Tracked::version`]); does not record a read.
    #[inline]
    pub fn version(self) -> u64 {
        version_key(self.key)
    }

    #[cfg(test)]
    fn packed_key(self) -> u64 {
        self.key.pack()
    }
}

#[inline]
fn record_key(key: CellKey) {
    if RECORDING.get() > 0 {
        // `try_with` fails only once this thread's locals are torn down; no region can be
        // recording reads then, so there is nothing to record into.
        READS
            .try_with(|r| {
                if let Some(frame) = r.borrow_mut().last_mut() {
                    frame.keys.push(key);
                }
            })
            .ok();
    }
}

#[inline]
pub(crate) fn record_dep(dep: RecordedDep) {
    if RECORDING.get() > 0 {
        READS
            .try_with(|r| {
                if let Some(frame) = r.borrow_mut().last_mut() {
                    frame.deps.push(dep);
                }
            })
            .ok();
    }
}

/// Appends already-recorded pull-validated selector dependencies into the active read frame
/// when recording is active, preserving exact chronological order across nested scopes.
#[doc(hidden)]
#[inline]
pub fn record_deps(deps: &[RecordedDep]) {
    if RECORDING.get() > 0 && !deps.is_empty() {
        READS
            .try_with(|r| {
                if let Some(frame) = r.borrow_mut().last_mut() {
                    frame.deps.extend_from_slice(deps);
                }
            })
            .ok();
    }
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
        bump(self.key);
        &mut self.value
    }
}

/// A value swapped out of its place (`mem::replace`, `mem::take`) counts as a write when it's
/// dropped, so a region that read it builds again; a swapped-out value kept alive doesn't, so
/// assign through it (`*field = value`) instead.
impl<T> Drop for Tracked<T> {
    fn drop(&mut self) {
        mark_dropped(self.key);
        free_cell(self.key);
    }
}

impl<T: Default> Default for Tracked<T> {
    fn default() -> Self {
        Tracked::new(T::default())
    }
}

impl<T: Clone> Clone for Tracked<T> {
    /// A new cell holding a copy: the copy's writes don't touch the original's regions.
    fn clone(&self) -> Self {
        Tracked::new(self.value.clone())
    }
}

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

/// Serializes the value, recording a read.
impl<T: serde::Serialize> serde::Serialize for Tracked<T> {
    fn serialize<Z: serde::Serializer>(&self, s: Z) -> Result<Z::Ok, Z::Error> {
        (**self).serialize(s)
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Tracked<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Tracked::new)
    }
}

fn bump(key: CellKey) {
    bump_epoch();
    // Skip once this thread's table is gone during TLS teardown: nothing can read versions after.
    VERSIONS
        .try_with(|v| {
            let mut v = v.borrow_mut();
            let entry = v.get_mut_or_alloc(key.slot);
            if entry.generation != key.generation {
                entry.generation = key.generation;
                entry.raw = 1;
            } else {
                entry.raw = (entry.raw & DEAD) | (entry.raw.wrapping_add(1) & !DEAD);
            }
        })
        .ok();
}

fn mark_dropped(key: CellKey) {
    bump_epoch();
    // Update an existing TLS entry without allocating a new page for cells never written on this
    // thread (`SLOT_GENS` already captures liveness across all threads). Skips cleanly once this
    // thread's table is gone during TLS teardown.
    VERSIONS
        .try_with(|v| {
            let mut v = v.borrow_mut();
            if let Some(entry) = v.get_mut_existing(key.slot)
                && entry.generation == key.generation
            {
                entry.raw = (entry.raw.wrapping_add(1) & !DEAD) | DEAD;
            }
        })
        .ok();
}

#[inline]
fn version_live(key: CellKey) -> u64 {
    VERSIONS
        .try_with(|v| {
            let entry = v.borrow().get(key.slot);
            if entry.generation == key.generation { entry.raw & !DEAD } else { 0 }
        })
        .unwrap_or(0)
}

#[inline]
fn version_key(key: CellKey) -> u64 {
    VERSIONS
        .try_with(|v| {
            let entry = v.borrow().get(key.slot);
            if slot_generation(key.slot) == key.generation {
                if entry.generation == key.generation { entry.raw & !DEAD } else { 0 }
            } else {
                dead_entry_version(entry, key.generation)
            }
        })
        .unwrap_or(0)
}

/// Whether every packed generational `(key, version)` pair still matches a live cell at the exact
/// recorded generation and version, checked under a single TLS borrow.
#[doc(hidden)]
pub fn all_hold_generational(reads: &[(u64, u64)]) -> bool {
    if reads.is_empty() {
        return true;
    }
    VERSIONS
        .try_with(|v| {
            let v = v.borrow();
            reads.iter().all(|&(key, version)| entry_holds(&v, CellKey::unpack(key), version))
        })
        .unwrap_or_else(|_| reads.iter().all(|&(_, version)| version == 0))
}

/// Whether a single packed generational `(key, version)` pair still holds on this thread.
#[doc(hidden)]
pub fn key_holds(key: u64, version: u64) -> bool {
    VERSIONS
        .try_with(|v| entry_holds(&v.borrow(), CellKey::unpack(key), version))
        .unwrap_or(version == 0)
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

/// Whether raw tracked reads currently contribute to a recording scope.
#[doc(hidden)]
pub fn is_recording() -> bool { RECORDING.get() > 0 }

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
    RECORDING.set(RECORDING.get() + 1);
    // Fails only during TLS teardown, when no region builds; `end` tolerates the missing frame.
    READS.try_with(|r| r.borrow_mut().push(ReadFrame::default())).ok();
}

/// A memo that isn't a region starts building: reads inside it record nothing (until a region
/// inside it begins). Returns what `resume` restores.
#[doc(hidden)]
pub fn pause() -> u32 {
    RECORDING.replace(0)
}

#[doc(hidden)]
pub fn resume(recording: u32) {
    RECORDING.set(recording);
}

fn end_frame() -> (Vec<(CellKey, u64)>, Vec<RecordedDep>) {
    RECORDING.set(RECORDING.get().saturating_sub(1));
    let mut frame = READS
        .try_with(|r| r.borrow_mut().pop())
        .ok()
        .flatten()
        .unwrap_or_default();
    frame.keys.sort_unstable();
    frame.keys.dedup();
    dedup_deps(&mut frame.deps);
    let keys = VERSIONS
        .try_with(|v| {
            let v = v.borrow();
            frame.keys.iter().map(|&key| (key, snapshot_version(&v, key))).collect()
        })
        .unwrap_or_else(|_| frame.keys.into_iter().map(|key| (key, 0)).collect());
    (keys, frame.deps)
}

/// The region that `begin` started finished: the cells it read, each once, keyed by packed
/// generational cell key `(slot << 32 | generation)` so ABA slot reuse (including mid-scope
/// drop-and-reuse) never aliases a stale dependency.
#[doc(hidden)]
pub fn end_generational() -> Vec<(u64, u64)> {
    end_frame().0.into_iter().map(|(key, ver)| (key.pack(), ver)).collect()
}

/// Like [`end_generational`], also returning deduplicated pull-validated
/// [`Selector`](crate::Selector) dependencies recorded inside the frame.
#[doc(hidden)]
pub fn end_generational_with_deps() -> (Vec<(u64, u64)>, Vec<RecordedDep>) {
    let (keys, deps) = end_frame();
    (keys.into_iter().map(|(key, ver)| (key.pack(), ver)).collect(), deps)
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
        !self.keys.is_empty()
            && VERSIONS
                .try_with(|v| {
                    let v = v.borrow();
                    self.keys.iter().any(|&(key, version)| !entry_holds(&v, key, version))
                })
                .unwrap_or(false)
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
        // Check pull-validated selector deps only after releasing `VERSIONS` borrow so selector
        // recomputation can read or bump tracked state without colliding with TLS borrows.
        self.keys_changed() || (!self.deps.is_empty() && !all_deps_hold(&self.deps))
    }

    /// Counts the values as read again, by a region building around a caller that reuses what
    /// it derived from them instead of reading them.
    pub fn read(&self) {
        if RECORDING.get() > 0 && (!self.keys.is_empty() || !self.deps.is_empty()) {
            // Fails only during TLS teardown, when no region is recording reads.
            READS
                .try_with(|r| {
                    if let Some(frame) = r.borrow_mut().last_mut() {
                        frame.keys.extend(self.keys.iter().map(|&(key, _)| key));
                        frame.deps.extend(self.deps.iter().cloned());
                    }
                })
                .ok();
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.keys.len() + self.deps.len()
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

    pub(crate) fn finish_reads(mut self) -> Reads {
        self.0 = false;
        let (keys, deps) = end_frame();
        Reads { keys, deps }
    }

    pub fn finish_generational(mut self) -> Vec<(u64, u64)> {
        self.0 = false;
        end_generational()
    }

    pub fn finish_generational_with_deps(mut self) -> (Vec<(u64, u64)>, Vec<RecordedDep>) {
        self.0 = false;
        end_generational_with_deps()
    }
}

impl Default for ReadScope {
    fn default() -> Self { Self::new() }
}

impl Drop for ReadScope {
    fn drop(&mut self) {
        if self.0 {
            RECORDING.set(RECORDING.get().saturating_sub(1));
            READS.try_with(|r| r.borrow_mut().pop()).ok();
        }
    }
}

#[cfg(test)]
fn tls_allocated_pages() -> usize {
    VERSIONS.try_with(|v| v.borrow().allocated_pages()).unwrap_or(0)
}

#[cfg(test)]
#[path = "tracked_tests.rs"]
mod tests;
