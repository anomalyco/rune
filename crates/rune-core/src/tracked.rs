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
use std::cmp::Reverse;

mod slab;

use slab::{
    CellKey, DEAD, VersionTable, alloc_cell, dead_entry_version, entry_holds, free_cell,
    slot_generation, snapshot_version,
};

thread_local! {
    /// Each slot's version on this thread, paged to avoid gap allocations; an unwritten live cell is at 0.
    static VERSIONS: RefCell<VersionTable> = const { RefCell::new(VersionTable::new()) };
    /// How many regions are building: reads are recorded only inside one.
    static RECORDING: Cell<u32> = const { Cell::new(0) };
    /// The cells read by each building region, innermost last.
    static READS: RefCell<Vec<Vec<CellKey>>> = const { RefCell::new(Vec::new()) };
}

/// A value whose reads and writes `region`s see. Use it like the value:
/// it derefs to it. A `&mut` borrow counts as a write whether or not it changes anything, which
/// only costs the regions that read it a rebuild; use [`Tracked::set`] to skip the version bump
/// when `T: PartialEq` and the new value equals the current one. Assign through it
/// (`*field = value`).
pub struct Tracked<T> {
    key: CellKey,
    value: T,
}

impl<T> Tracked<T> {
    pub fn new(value: T) -> Self {
        Tracked { key: alloc_cell(), value }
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
    /// Does not record a read, and leaves the version untouched when `value == *this`.
    #[inline]
    pub fn set(this: &mut Self, value: T) -> bool
    where
        T: PartialEq,
    {
        if this.value == value {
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

    /// The value's cell slot: what `RUNE_REGION_MISS` names a `Tracked` read by.
    ///
    /// Slots are recycled after drop with a higher per-slot generation so stale observers never
    /// alias a new cell occupying the same slot.
    pub fn id(this: &Self) -> u32 {
        this.key.slot
    }

    /// How many writes the value has seen on this thread. A region that keeps rebuilding read a
    /// value whose version moves every frame: compare versions to find which.
    pub fn version(this: &Self) -> u64 {
        version_live(this.key)
    }

    /// A lightweight `Copy` read token for this cell, without recording a read or allocating a
    /// new cell slot. Pass it alongside a borrowed value (for example in an explicit context
    /// object) and call [`TrackedToken::record`] when the value is read inside a `region` or
    /// [`tracked_reads`] scope.
    #[inline]
    pub fn token(this: &Self) -> TrackedToken {
        TrackedToken(this.key)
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
/// rebuilds instead of caching a stale snapshot. Token identities `(slot, generation)` are
/// globally unique while versions belong to the thread that reads and writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackedToken(CellKey);

impl TrackedToken {
    /// Records a read of the underlying [`Tracked`] cell in the currently active `region` or
    /// [`tracked_reads`] scope on this thread, if any.
    #[inline]
    pub fn record(self) {
        record_key(self.0);
    }

    /// The underlying cell's slot id (matches [`Tracked::id`]); does not record a read.
    #[inline]
    pub fn id(self) -> u32 {
        self.0.slot
    }

    /// How many writes the underlying cell has seen on this thread (matches
    /// [`Tracked::version`]); does not record a read.
    #[inline]
    pub fn version(self) -> u64 {
        version_key(self.0)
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
                    frame.push(key);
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

/// Cell `id`'s version now.
#[doc(hidden)]
pub fn version(id: u32) -> u64 {
    VERSIONS
        .try_with(|v| {
            let slot_gen = slot_generation(id);
            if slot_gen == 0 {
                return 0;
            }
            let entry = v.borrow().get(id);
            if slot_gen & 1 == 1 {
                if entry.generation == slot_gen { entry.raw & !DEAD } else { 0 }
            } else {
                dead_entry_version(entry, slot_gen - 1)
            }
        })
        .unwrap_or(0)
}

/// Whether every `(id, version)` pair still matches its cell's current version, checking all
/// entries under a single TLS borrow.
#[doc(hidden)]
pub fn all_hold(reads: &[(u32, u64)]) -> bool {
    if reads.is_empty() {
        return true;
    }
    VERSIONS
        .try_with(|v| {
            let v = v.borrow();
            reads.iter().all(|&(id, version)| {
                if version & DEAD != 0 {
                    return false;
                }
                let slot_gen = slot_generation(id);
                if slot_gen & 1 == 0 {
                    return false;
                }
                let entry = v.get(id);
                let current = if entry.generation == slot_gen { entry.raw } else { 0 };
                current == version
            })
        })
        .unwrap_or_else(|_| reads.iter().all(|&(_, version)| version == 0))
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

/// The slot id encoded in a packed generational cell key (matches [`Tracked::id`]).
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
    READS.try_with(|r| r.borrow_mut().push(Vec::new())).ok();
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

fn end_keys() -> Vec<(CellKey, u64)> {
    RECORDING.set(RECORDING.get().saturating_sub(1));
    let mut keys = READS
        .try_with(|r| r.borrow_mut().pop())
        .ok()
        .flatten()
        .unwrap_or_default();
    keys.sort_unstable();
    keys.dedup();
    VERSIONS
        .try_with(|v| {
            let v = v.borrow();
            keys.iter().map(|&key| (key, snapshot_version(&v, key))).collect()
        })
        .unwrap_or_else(|_| keys.into_iter().map(|key| (key, 0)).collect())
}

/// The region that `begin` started finished: the cells it read, each once, with their versions.
#[doc(hidden)]
pub fn end() -> Vec<(u32, u64)> {
    let mut pairs: Vec<(u32, u64)> = end_keys()
        .into_iter()
        .map(|(key, ver)| (key.slot, ver))
        .collect();
    if pairs.len() >= 2 {
        // Keep the highest version per slot so any `DEAD`-flagged read wins if a slot was
        // dropped and recycled mid-scope.
        pairs.sort_unstable_by_key(|&(slot, ver)| (slot, Reverse(ver)));
        pairs.dedup_by_key(|(slot, _)| *slot);
    }
    pairs
}

/// Like [`end`], returning packed generational cell keys `(slot << 32 | generation)` so ABA
/// slot reuse (including mid-scope drop-and-reuse) never aliases a stale dependency.
#[doc(hidden)]
pub fn end_generational() -> Vec<(u64, u64)> {
    end_keys().into_iter().map(|(key, ver)| (key.pack(), ver)).collect()
}

/// The [`Tracked`] values a closure read, at the versions it read them ([`tracked_reads`]): for
/// keeping a value derived from state outside a region (a poll's derived list, a cache in a
/// handler) while the state it came from is unchanged.
#[derive(Clone, Debug, Default)]
pub struct Reads(Vec<(CellKey, u64)>);

impl Reads {
    /// Whether any value read was written or dropped since.
    pub fn changed(&self) -> bool {
        if self.0.is_empty() {
            return false;
        }
        VERSIONS
            .try_with(|v| {
                let v = v.borrow();
                self.0.iter().any(|&(key, version)| !entry_holds(&v, key, version))
            })
            .unwrap_or(false)
    }

    /// Counts the values as read again, by a region building around a caller that reuses what
    /// it derived from them instead of reading them.
    pub fn read(&self) {
        if RECORDING.get() > 0 {
            // Fails only during TLS teardown, when no region is recording reads.
            READS
                .try_with(|r| {
                    if let Some(frame) = r.borrow_mut().last_mut() {
                        frame.extend(self.0.iter().map(|&(key, _)| key));
                    }
                })
                .ok();
        }
    }
}

/// Runs `f`, recording which [`Tracked`] values it reads. A region building around the call
/// reads them too.
pub fn tracked_reads<R>(f: impl FnOnce() -> R) -> (R, Reads) {
    let scope = ReadScope::new();
    let out = f();
    let reads = Reads(scope.finish_keys());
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

    fn finish_keys(mut self) -> Vec<(CellKey, u64)> {
        self.0 = false;
        end_keys()
    }

    pub fn finish(mut self) -> Vec<(u32, u64)> {
        self.0 = false;
        end()
    }

    pub fn finish_generational(mut self) -> Vec<(u64, u64)> {
        self.0 = false;
        end_generational()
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
