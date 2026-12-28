//! Off-thread system fallback font loading for live windows.
//!
//! When enabled on a `TextSystem` (live windows and overlays; never headless/snapshot runtimes or
//! `measure`), uncached system fallback queries and font file mappings run on an on-demand
//! background worker thread (`"rune-font-fallback"`). The UI thread returns immediately with
//! whatever fonts are already loaded, performing zero blocking fontconfig/DirectWrite/CoreText
//! lookups or file I/O. The worker is spawned only while jobs are queued and exits as soon as the
//! queue drains so idle apps keep no lingering fallback thread. Once the worker resolves the paths
//! and memory-maps the font files into the shared `blobs` cache, it deposits the ready blobs into
//! the requesting `TextSystem`'s inbox and invokes its wake callback so the next frame registers
//! them in memory, drops stale shaped layouts, and redraws cleanly.

use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Weak;

mod pending;
#[cfg(not(target_arch = "wasm32"))]
use pending::job_key;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use pending::result_key;
pub use pending::{Inbox, PendingJobKey, UnresolvedFlag};

use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::collection::FamilyId;

use crate::fonts::FontState;
#[cfg(not(target_arch = "wasm32"))]
use crate::fonts::fallback;

#[cfg(not(target_arch = "wasm32"))]
use super::system_fonts_enabled;
use super::{FontSource, shared_primary_family_ids};

impl FontState {
    pub fn add_symbol_entries(&mut self, entries: Vec<PreloadedFont>) {
        let added = self.load_preloaded_fonts(entries);
        self.register_symbol_family_ids(added);
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn register_script_entries(&mut self, index: usize, entries: Vec<PreloadedFont>) -> bool {
        self.finish_script(index, FontSource::Preloaded(entries), None)
    }

    pub fn register_cjk_entries(&mut self, entries: Vec<PreloadedFont>) -> bool {
        let added = self.load_preloaded_fonts(entries);
        self.record_system_cjk_ids(added)
    }

    pub fn record_system_cjk_ids(&mut self, added: Vec<FamilyId>) -> bool {
        if added.is_empty() { return false; }
        for &id in &added {
            if !self.fallbacks.system_cjk.contains(&id) {
                self.fallbacks.system_cjk.push(id);
            }
        }
        let shared_primary = shared_primary_family_ids(
            &self.fonts,
            &self.family_aliases,
            &self.families.0,
            &self.families.1,
        );
        let prev = self.fallbacks.cjk_families.len();
        for id in added {
            if !shared_primary.contains(&id) && !self.fallbacks.cjk_families.contains(&id) {
                self.fallbacks.cjk_families.push(id);
            }
        }
        if self.fallbacks.cjk_families.len() > prev {
            let cjk = self.fallbacks.cjk_families.clone();
            self.register_cjk_fallbacks(&cjk);
            true
        } else {
            false
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use super::{blobs, platform};

/// Wake callback invoked from the background fallback worker when preloaded font blobs arrive.
pub type AsyncWaker = Arc<dyn Fn() + Send + Sync>;

/// Explicit load phase for a single fallback slot so repeated frames while a background load is in
/// flight never enqueue duplicate jobs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlotLoadState {
    #[default]
    Idle,
    Pending,
    Loaded,
}

/// Which fallback a background load is for; one `SlotLoadState` per slot.
///
/// Every platform lists every slot so one array index works everywhere. A platform that never
/// loads one of them leaves it `Idle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackSlot {
    /// The system symbol families, with the emoji family they bring on some Linux systems.
    #[cfg_attr(windows, allow(dead_code))]
    Symbols,
    /// The emoji families, where the symbol families don't carry them.
    #[cfg_attr(not(any(windows, target_vendor = "apple")), allow(dead_code))]
    Emoji,
    /// The math families.
    Math,
    /// Arabic and Hebrew monospace families.
    MonoScripts,
    /// The system monospace family list.
    SystemMono,
    /// The system UI text family for an unresolved font slot (Apple).
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    SlotFallback,
}

impl FallbackSlot {
    /// How many slots `AsyncFallbacks` tracks.
    pub const COUNT: usize = 6;

    /// This slot's index in the load-state array.
    const fn index(self) -> usize {
        match self {
            Self::Symbols => 0, Self::Emoji => 1, Self::Math => 2,
            Self::MonoScripts => 3, Self::SystemMono => 4, Self::SlotFallback => 5,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub const fn index_for_test(self) -> usize {
        self.index()
    }
}

#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub const WINDOWS_TEXT_SYMBOLS: [&str; 4] = ["Segoe UI", "Arial", "Times New Roman", "Segoe UI Symbol"];

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct CjkJob {
    pub chars: Vec<char>,
    pub locale: Option<String>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub msyh_weights: super::windows_fast_path::MsyhWeights,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_fonts_dir: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct MissingCharsJob {
    pub chars: Vec<char>,
    pub locale: Option<String>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_text_symbols: bool,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_segoe_styles: super::windows_fast_path::SegoeStyles,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_fonts_dir: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub enum FallbackJob {
    #[cfg(not(windows))]
    Symbols {
        #[cfg(target_vendor = "apple")]
        skip_slot_prefix: bool,
    },
    #[cfg(any(windows, target_vendor = "apple"))]
    Emoji,
    Math,
    Script {
        index: usize,
        sample: char,
        locale: Option<String>,
        also_mono_scripts: bool,
    },
    Cjk(Box<CjkJob>),
    MissingChars(Box<MissingCharsJob>),
    SystemMono,
    #[cfg(target_vendor = "apple")]
    SlotFallback,
    InstalledFamily { name: String },
}

#[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
const _: () = assert!(std::mem::size_of::<FallbackJob>() <= 48);

pub type PreloadedFont = (PathBuf, Blob);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct CjkResult {
    pub entries: Vec<PreloadedFont>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub msyh_entries: Vec<PreloadedFont>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub msyh_weights: super::windows_fast_path::MsyhWeights,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct MissingCharsResult {
    pub entries: Vec<PreloadedFont>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_text_entries: Option<Vec<PreloadedFont>>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_text_symbols_checked: bool,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_segoe_entries: Vec<PreloadedFont>,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_segoe_styles: super::windows_fast_path::SegoeStyles,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub enum FallbackResult {
    #[cfg(not(windows))]
    Symbols {
        entries: Vec<PreloadedFont>,
        #[cfg(all(unix, not(target_vendor = "apple")))]
        emoji: Option<Box<(String, Vec<PreloadedFont>)>>,
    },
    #[cfg(any(windows, target_vendor = "apple"))]
    Emoji { entries: Vec<PreloadedFont> },
    Math { entries: Vec<PreloadedFont> },
    Script {
        index: usize,
        entries: Vec<PreloadedFont>,
        mono_entries: Option<Box<[PreloadedFont]>>,
    },
    Cjk(Box<CjkResult>),
    MissingChars(Box<MissingCharsResult>),
    SystemMono { preferred_family: Option<String>, entries: Vec<PreloadedFont> },
    #[cfg(target_vendor = "apple")]
    SlotFallback { entries: Vec<PreloadedFont> },
    InstalledFamily { name: String, entries: Vec<PreloadedFont> },
}
/// Uninhabited browser `wasm32` stub so untouched `pending::Inbox` compiles without payload variants.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
pub enum FallbackResult {}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FallbackResult>() <= 56);

/// Per-`TextSystem` state for non-blocking background system fallback loading.
#[derive(Default)]
pub struct AsyncFallbacks {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] waker: Option<AsyncWaker>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] pub inbox: Option<Arc<Inbox>>,
    /// One load state per [`FallbackSlot`], in its order.
    slots: [SlotLoadState; FallbackSlot::COUNT],
    /// Bit `i` is set while an async `FallbackJob::Script` for `SCRIPT_FONTS[i]` is in flight.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] scripts_pending: u64,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] pending_jobs: usize,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] unresolved_jobs: usize,
    #[cfg(not(target_arch = "wasm32"))] promotable: Vec<(PendingJobKey, Weak<AtomicBool>)>,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))] deferred_promotable: Vec<(PendingJobKey, Arc<AtomicBool>)>,
    #[cfg(not(windows))] #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] #[cfg_attr(target_vendor = "apple", allow(dead_code))]
    pub emoji_wanted_with_symbols: bool,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fail_enqueue: bool,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub defer_jobs_for_test: bool,
}

impl AsyncFallbacks {
    pub fn set_waker(&mut self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] waker: Option<AsyncWaker>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] { if waker.is_some() && self.inbox.is_none() { self.inbox = Some(Arc::new(Inbox::new())); } self.waker = waker; }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        { false }
        #[cfg(not(target_arch = "wasm32"))]
        { self.waker.is_some() }
    }

    #[inline] pub fn is_ready(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] { self.inbox.as_ref().is_some_and(|inbox| inbox.is_ready()) }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { Inbox::new().is_ready() } // ZST `#[inline]` stub returning `false`
    }

    pub fn drain_ready(&mut self) -> Vec<FallbackResult> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { Inbox::new().drain().0 } // ZST `#[inline]` stub returning `Vec::new()`
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] {
            let (results, drained_unresolved) = self.inbox.as_deref().map_or_else(|| (Vec::new(), 0), Inbox::drain);
            if !results.is_empty() {
                self.pending_jobs = self.pending_jobs.saturating_sub(results.len());
                self.unresolved_jobs = self.unresolved_jobs.saturating_sub(drained_unresolved);
                #[cfg(not(target_arch = "wasm32"))] self.promotable.retain(|(_, w)| w.strong_count() > 0);
            }
            results
        }
    }

    #[inline] pub fn pending_jobs(&self) -> usize { #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] { self.pending_jobs } #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { 0 } }
    #[inline] pub fn unresolved_jobs(&self) -> usize { #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] { self.unresolved_jobs } #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { 0 } }
    #[inline] pub fn has_unresolved_pending(&self) -> bool { self.unresolved_jobs() > 0 }

    #[inline]
    pub fn has_unpromoted(&self, #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] key: PendingJobKey) -> bool {
        #[cfg(target_arch = "wasm32")] { false }
        #[cfg(not(target_arch = "wasm32"))] { self.promotable.iter().any(|(k, w)| *k == key && w.upgrade().is_some_and(|f| !f.load(Ordering::Acquire))) }
    }

    /// Promotes every live (queued, active, undrained, or deferred) job matching `key` to
    /// unresolved at most once so held-back uncovered requests cannot stamp `text.complete` early.
    pub fn promote_unresolved(&mut self, #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] key: PendingJobKey) -> bool {
        #[cfg(target_arch = "wasm32")] { false }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (mut matched, unresolved) = (false, &mut self.unresolved_jobs);
            self.promotable.retain(|(k, w)| {
                let Some(f) = w.upgrade() else { return false; };
                if *k == key {
                    matched = true;
                    if !f.swap(true, Ordering::AcqRel) { *unresolved = unresolved.saturating_add(1); }
                }
                true
            });
            matched
        }
    }

    /// Whether `slot`'s fonts are being loaded right now.
    #[inline]
    pub fn is_pending(&self, slot: FallbackSlot) -> bool {
        self.slots[slot.index()] == SlotLoadState::Pending
    }

    /// Whether an async job for `SCRIPT_FONTS[index]` is currently in flight.
    #[inline] pub fn is_script_pending(&self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] index: usize) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] { index < 64 && (self.scripts_pending & (1u64 << index)) != 0 }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { false }
    }

    /// Marks `SCRIPT_FONTS[index]` as having an async load in flight.
    #[inline] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn mark_script_pending(&mut self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] index: usize) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] if index < 64 { self.scripts_pending |= 1u64 << index; }
    }

    /// Clears the in-flight bit for `SCRIPT_FONTS[index]` once its result arrives.
    #[inline] pub fn clear_script_pending(&mut self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] index: usize) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] if index < 64 { self.scripts_pending &= !(1u64 << index); }
    }

    /// Marks `slot` pending unless already in flight or done; true when it moved out of `Idle`.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn mark_pending(&mut self, slot: FallbackSlot) -> bool {
        if self.slots[slot.index()] != SlotLoadState::Idle { return false; }
        self.slots[slot.index()] = SlotLoadState::Pending;
        true
    }

    /// Resets `slot` back to `Idle` if enqueue failed or completed while system fonts were off.
    #[inline]
    pub fn clear_pending(&mut self, slot: FallbackSlot) {
        if self.slots[slot.index()] == SlotLoadState::Pending { self.slots[slot.index()] = SlotLoadState::Idle; }
    }

    /// Clears pending slot/script/Windows fast-path bits for a drained notification skipped while
    /// system fonts are disabled, so no request stays stuck pending after re-enable.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
    pub fn clear_pending_result(
        &mut self,
        result: &FallbackResult,
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        windows_fast: &mut super::windows_fast_path::WindowsFastPathState,
    ) {
        match result {
            #[cfg(not(windows))]
            FallbackResult::Symbols { .. } => {
                self.clear_pending(FallbackSlot::Symbols);
                self.emoji_wanted_with_symbols = false;
            }
            #[cfg(any(windows, target_vendor = "apple"))]
            FallbackResult::Emoji { .. } => self.clear_pending(FallbackSlot::Emoji),
            FallbackResult::Math { .. } => self.clear_pending(FallbackSlot::Math),
            FallbackResult::Script { index, mono_entries, .. } => {
                self.clear_script_pending(*index);
                if mono_entries.is_some() {
                    self.clear_pending(FallbackSlot::MonoScripts);
                }
            }
            FallbackResult::SystemMono { .. } => self.clear_pending(FallbackSlot::SystemMono),
            #[cfg(target_vendor = "apple")]
            FallbackResult::SlotFallback { .. } => self.clear_pending(FallbackSlot::SlotFallback),
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            FallbackResult::Cjk(res) => windows_fast.msyh.clear_pending(res.msyh_weights),
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            FallbackResult::MissingChars(res) => windows_fast
                .segoe
                .clear_pending(res.windows_segoe_styles, res.windows_text_symbols_checked),
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            FallbackResult::Cjk(_) | FallbackResult::MissingChars(_) => {}
            FallbackResult::InstalledFamily { .. } => {}
        }
    }

    /// Records that `slot`'s fonts arrived; true when its load had been in flight (so a frame
    /// that finished registering them has something to redraw).
    #[inline]
    pub fn mark_loaded(&mut self, slot: FallbackSlot) -> bool {
        let was_pending = self.is_pending(slot);
        self.slots[slot.index()] = SlotLoadState::Loaded;
        was_pending
    }

    /// Takes whether the symbol load also carried emoji, so the frame that registers the symbol
    /// families asks for U+FE0F too.
    #[cfg(not(windows))] #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] #[cfg_attr(target_vendor = "apple", allow(dead_code))]
    pub fn take_emoji_wanted_with_symbols(&mut self) -> bool {
        std::mem::take(&mut self.emoji_wanted_with_symbols)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn enqueue(&mut self, job: FallbackJob) -> bool { self.enqueue_with_unresolved(job, false) }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn enqueue_with_unresolved(&mut self, job: FallbackJob, unresolved: bool) -> bool {
        let key = job_key(&job);
        let (flag, weak) = if unresolved { (UnresolvedFlag::Yes, None) } else if key != PendingJobKey::Other {
            let f = Arc::new(AtomicBool::new(false));
            let w = Arc::downgrade(&f);
            (UnresolvedFlag::Promotable(f), Some(w))
        } else { (UnresolvedFlag::No, None) };
        #[cfg(any(test, feature = "test-hooks"))]
        if self.fail_enqueue { return false; } else if self.defer_jobs_for_test {
            self.pending_jobs = self.pending_jobs.saturating_add(1);
            if unresolved { self.unresolved_jobs = self.unresolved_jobs.saturating_add(1); }
            if let (UnresolvedFlag::Promotable(f), Some(w)) = (flag, weak) {
                self.deferred_promotable.push((key, f)); self.promotable.push((key, w));
            }
            return true;
        }
        if !system_fonts_enabled() { return false; }
        let Some(waker) = self.waker.clone() else { return false; };
        let inbox = Arc::downgrade(self.inbox.get_or_insert_with(|| Arc::new(Inbox::new())));
        let queued = dispatch_job(WorkItem { job, inbox, waker, unresolved: flag });
        if queued {
            self.pending_jobs = self.pending_jobs.saturating_add(1);
            if unresolved { self.unresolved_jobs = self.unresolved_jobs.saturating_add(1); }
            if let Some(w) = weak { self.promotable.push((key, w)); }
        }
        queued
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn slots(&self) -> &[SlotLoadState; FallbackSlot::COUNT] {
        &self.slots
    }

    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)]
    pub fn push_for_test(&mut self, result: FallbackResult) { self.push_for_test_with_unresolved(result, false); }

    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)]
    pub fn push_unresolved_for_test(&mut self, result: FallbackResult) { self.push_for_test_with_unresolved(result, true); }

    #[cfg(any(test, feature = "test-hooks"))]
    fn push_for_test_with_unresolved(&mut self, result: FallbackResult, unresolved: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        let flag = if unresolved { UnresolvedFlag::Yes } else {
            let key = result_key(&result);
            if key != PendingJobKey::Other && let Some(i) = self.deferred_promotable.iter().position(|(k, _)| *k == key) {
                UnresolvedFlag::Promotable(self.deferred_promotable.remove(i).1)
            } else { UnresolvedFlag::No }
        };
        #[cfg(target_arch = "wasm32")]
        let flag = if unresolved { UnresolvedFlag::Yes } else { UnresolvedFlag::No };
        self.inbox.get_or_insert_with(|| Arc::new(Inbox::new())).push(result, flag);
        if let Some(waker) = self.waker.as_ref() { waker(); }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct WorkItem { pub job: FallbackJob, pub inbox: Weak<Inbox>, pub waker: AsyncWaker, pub unresolved: UnresolvedFlag }

#[cfg(not(target_arch = "wasm32"))]
static FALLBACK_WORKER: super::worker::OnDemandWorker<WorkItem> = super::worker::OnDemandWorker::new("rune-font-fallback");

#[cfg(not(target_arch = "wasm32"))]
fn notify_inbox(inbox: &Weak<Inbox>, waker: &AsyncWaker, result: FallbackResult, unresolved: UnresolvedFlag) {
    if let Some(inbox) = inbox.upgrade() { inbox.push(result, unresolved); waker(); }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn abort_work_item(item: WorkItem) {
    notify_inbox(&item.inbox, &item.waker, super::dispatch::empty_fallback_result(&item.job), item.unresolved);
}

#[cfg(not(target_arch = "wasm32"))]
fn run_work_item(item: WorkItem) {
    let WorkItem { job, inbox, waker, unresolved } = item;
    if !system_fonts_enabled() {
        notify_inbox(&inbox, &waker, super::dispatch::empty_fallback_result(&job), unresolved);
        return;
    }
    struct PanicAbort<'a>(&'a Weak<Inbox>, &'a AsyncWaker, Option<(FallbackResult, UnresolvedFlag)>);
    impl Drop for PanicAbort<'_> {
        fn drop(&mut self) {
            if let Some((res, flag)) = self.2.take() {
                let _ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notify_inbox(self.0, self.1, res, flag))).is_ok();
            }
        }
    }
    let mut guard = PanicAbort(&inbox, &waker, Some((super::dispatch::empty_fallback_result(&job), unresolved)));
    let result = run_job(job);
    if let Some((_, flag)) = guard.2.take() { notify_inbox(&inbox, &waker, result, flag); }
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch_job(item: WorkItem) -> bool {
    FALLBACK_WORKER.enqueue(item, run_work_item, abort_work_item)
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn fallback_worker_running() -> bool {
    FALLBACK_WORKER.is_running()
}

#[cfg(not(target_arch = "wasm32"))]
fn run_job(job: FallbackJob) -> FallbackResult {
    match job {
        #[cfg(not(windows))]
        FallbackJob::Symbols {
            #[cfg(target_vendor = "apple")]
            skip_slot_prefix,
        } => {
            #[cfg(target_vendor = "apple")]
            let query_names = super::dispatch::symbol_query_names(skip_slot_prefix);
            #[cfg(not(target_vendor = "apple"))]
            let query_names = super::dispatch::symbol_query_names(false);
            let entries = blobs::preload_paths(platform::family_files(query_names));
            #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
            let emoji = super::fontconfig::emoji()
                .map(|(family, files)| Box::new((family, blobs::preload_paths(files))));
            #[cfg(target_os = "android")]
            let emoji = {
                let files = super::android::emoji_files();
                (!files.is_empty()).then(|| Box::new((String::new(), blobs::preload_paths(files))))
            };
            FallbackResult::Symbols {
                entries,
                #[cfg(all(unix, not(target_vendor = "apple")))]
                emoji,
            }
        }
        #[cfg(any(windows, target_vendor = "apple"))]
        FallbackJob::Emoji => {
            #[cfg(target_vendor = "apple")]
            let files = platform::family_files(super::EMOJI_FAMILIES);
            #[cfg(windows)]
            let files = platform::family_files(super::SYMBOL_FAMILIES);
            FallbackResult::Emoji {
                entries: blobs::preload_paths(files),
            }
        }
        FallbackJob::Math => FallbackResult::Math {
            entries: blobs::preload_paths(platform::family_files(fallback::MATH_FAMILIES)),
        },
        FallbackJob::Script { index, sample, locale, also_mono_scripts } => {
            let entries = blobs::preload_paths(super::dispatch::script_fallback_paths(index, sample, locale.as_deref()));
            let mono_entries = also_mono_scripts.then(|| {
                blobs::preload_paths(platform::family_files(fallback::MONO_SCRIPT_FAMILIES)).into_boxed_slice()
            });
            FallbackResult::Script { index, entries, mono_entries }
        }
        FallbackJob::Cjk(job) => {
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let CjkJob { chars, locale, msyh_weights, windows_fonts_dir } = *job;
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            let CjkJob { chars, locale } = *job;
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            {
                let (entries, msyh_entries, msyh_weights) = super::windows_fast_path::run_windows_cjk_job(
                    windows_fonts_dir.as_deref(), chars, locale.as_deref(), msyh_weights,
                );
                FallbackResult::Cjk(Box::new(CjkResult { entries, msyh_entries, msyh_weights }))
            }
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            {
                let files = platform::fallback_family_files(&chars, locale.as_deref())
                    .into_iter()
                    .take(16);
                FallbackResult::Cjk(Box::new(CjkResult { entries: blobs::preload_paths(files) }))
            }
        }
        FallbackJob::MissingChars(job) => {
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let MissingCharsJob { chars, locale, windows_text_symbols, windows_segoe_styles, windows_fonts_dir } = *job;
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            let MissingCharsJob { chars, locale } = *job;
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            {
                let (entries, windows_text_entries, windows_text_symbols_checked, windows_segoe_entries, windows_segoe_styles) =
                    super::windows_fast_path::run_windows_missing_chars_job(
                        windows_fonts_dir.as_deref(), chars, locale.as_deref(), windows_text_symbols, windows_segoe_styles,
                    );
                FallbackResult::MissingChars(Box::new(MissingCharsResult {
                    entries, windows_text_entries, windows_text_symbols_checked, windows_segoe_entries, windows_segoe_styles,
                }))
            }
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            {
                let entries = blobs::preload_paths(super::missing_char_family_files(&chars, locale.as_deref()));
                FallbackResult::MissingChars(Box::new(MissingCharsResult { entries }))
            }
        }
        FallbackJob::SystemMono => {
            let (preferred, fallback_paths) = super::dispatch::collect_system_mono_paths();
            let (preferred_family, mut paths) = preferred.map_or((None, Vec::new()), |(f, fs)| (Some(f), fs));
            for path in fallback_paths { if !paths.contains(&path) { paths.push(path); } }
            FallbackResult::SystemMono { preferred_family, entries: blobs::preload_paths(paths) }
        }
        #[cfg(target_vendor = "apple")]
        FallbackJob::SlotFallback => FallbackResult::SlotFallback {
            entries: blobs::preload_paths(platform::family_files(super::SLOT_FALLBACK_FAMILIES)),
        },
        FallbackJob::InstalledFamily { name } => {
            let entries = blobs::preload_paths(platform::family_files(&[name.as_str()]));
            FallbackResult::InstalledFamily { name, entries }
        }
    }
}

impl FontState {
    /// Installs or clears the wake callback used for off-thread system fallback loading.
    ///
    /// Live windows and overlays install their wake lane here so uncached fallback families load
    /// off the UI thread and trigger a relayout when ready. Headless runtimes, snapshot captures,
    /// and `rune_text::measure` keep this `None` so layout stays synchronous and deterministic.
    #[doc(hidden)]
    pub fn set_async_fallback_waker(&mut self, waker: Option<AsyncWaker>) {
        self.fallbacks.async_load.set_waker(waker);
    }

    /// Whether this text system dispatches uncached system fallback lookups off the UI thread.
    #[doc(hidden)]
    pub fn async_fallbacks_enabled(&self) -> bool {
        self.fallbacks.async_load.is_enabled()
    }

    /// Lock-free check for whether any background-loaded system fallback fonts have arrived and
    /// are waiting to be registered on the next frame.
    #[doc(hidden)] pub fn async_fallbacks_ready(&self) -> bool { self.fallbacks.async_load.is_ready() }
    #[doc(hidden)] pub fn async_fallbacks_unresolved(&self) -> bool { self.fallbacks.async_load.has_unresolved_pending() }

    /// Registers any background-loaded system fallback fonts that have arrived since the last
    /// frame (zero file I/O, pure in-memory registration from pre-mapped blobs). Drops shaped
    /// caches and returns `true` when a relayout/redraw is needed.
    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)]
    pub fn push_installed_family_for_test(&mut self, name: String, entries: Vec<PreloadedFont>) {
        self.fallbacks.async_load.push_for_test(FallbackResult::InstalledFamily { name, entries });
    }

    #[doc(hidden)]
    pub fn follow_async_fallbacks(&mut self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] slot: (&str, &str)) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { false }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] {
            let results = self.fallbacks.async_load.drain_ready();
            if results.is_empty() { return false; }
            let had_pending_installed = !self.pending_installed.is_empty();
            if !self.allows_system_fonts() {
                for result in &results {
                    if let FallbackResult::InstalledFamily { name, .. } = result { self.clear_pending_installed(name); }
                    self.fallbacks.async_load.clear_pending_result(
                        result,
                        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                        &mut self.fallbacks.windows_fast,
                    );
                }
                if had_pending_installed && !self.has_unresolved_or_pending_fallback() { self.measured_unresolved_fallback = false; }
                return false;
            }
            let (mut changed, mut loaded_fallback) = (false, false);
            for result in results {
                let is_fallback = !matches!(result, FallbackResult::InstalledFamily { .. } | FallbackResult::SystemMono { .. });
                let snap = is_fallback.then(|| self.fallback_loaded_snapshot());
                changed |= self.apply_async_fallback(slot, result);
                if snap.is_some_and(|before| self.fallback_loaded_snapshot() != before) { loaded_fallback = true; }
            }
            if loaded_fallback { rune_core::marks::mark("text.fallback.loaded"); }
            if changed {
                if let Some(shared) = self.shared_fonts.as_ref() { shared.bump_mutation_epoch(); }
                self.invalidate_for_system_fallback();
                self.fallbacks.clear_unresolved_chars();
                self.sync_fonts_gauge();
            } else if had_pending_installed && !self.has_unresolved_or_pending_fallback() {
                self.measured_unresolved_fallback = false;
            }
            changed
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
    fn apply_async_fallback(&mut self, slot: (&str, &str), result: FallbackResult) -> bool {
        let files_before = self.font_files.len();
        match result {
            #[cfg(not(windows))]
            FallbackResult::Symbols {
                entries,
                #[cfg(all(unix, not(target_vendor = "apple")))]
                emoji,
            } => {
                let was_pending = self.finish_symbol_families(
                    FontSource::Preloaded(entries),
                    #[cfg(all(unix, not(target_vendor = "apple")))]
                    Some(emoji.map(|boxed| {
                        let (f, e) = *boxed;
                        (f, FontSource::Preloaded(e))
                    })),
                );
                #[cfg(not(target_vendor = "apple"))]
                if self.fallbacks.async_load.take_emoji_wanted_with_symbols() {
                    self.fallbacks.asked.insert('\u{FE0F}');
                }
                was_pending || self.font_files.len() > files_before
            }
            #[cfg(any(windows, target_vendor = "apple"))]
            FallbackResult::Emoji { entries } => {
                self.finish_emoji_families(FontSource::Preloaded(entries))
                    || self.font_files.len() > files_before
            }
            FallbackResult::Math { entries } => {
                let before = self.math.clone();
                self.finish_math_families(FontSource::Preloaded(entries));
                self.font_files.len() > files_before || self.math != before
            }
            FallbackResult::Script { index, entries, mono_entries } => {
                self.finish_script(
                    index,
                    FontSource::Preloaded(entries),
                    mono_entries.map(|mono| FontSource::Preloaded(mono.into_vec())),
                ) || self.font_files.len() > files_before
            }
            FallbackResult::Cjk(res) => {
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                let (entries, msyh_changed) = {
                    let CjkResult { entries, msyh_entries, msyh_weights } = *res;
                    (entries, !msyh_weights.is_empty() && self.register_msyh_entries(msyh_entries, msyh_weights))
                };
                #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
                let (entries, msyh_changed) = (res.entries, false);
                let dw_changed = !entries.is_empty() && self.register_cjk_entries(entries);
                msyh_changed || dw_changed || self.font_files.len() > files_before
            }
            FallbackResult::MissingChars(res) => {
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                { let r = *res; self.apply_windows_missing_result(r.entries, r.windows_text_entries, r.windows_text_symbols_checked, r.windows_segoe_entries, r.windows_segoe_styles, files_before) }
                #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
                {
                    let sym_before = self.symbol_families.len();
                    if !res.entries.is_empty() { self.add_symbol_entries(res.entries); }
                    self.symbol_families.len() > sym_before || self.font_files.len() > files_before
                }
            }
            FallbackResult::SystemMono { preferred_family, entries } => {
                self.finish_system_mono_preloaded(preferred_family, entries)
                    || self.font_files.len() > files_before
            }
            #[cfg(target_vendor = "apple")]
            FallbackResult::SlotFallback { entries } => {
                self.finish_slot_fallback(FontSource::Preloaded(entries))
                    || self.font_files.len() > files_before
            }
            FallbackResult::InstalledFamily { name, entries } => {
                self.clear_pending_installed(&name);
                let (registered, changed) = self.finish_installed_family(&name, FontSource::Preloaded(entries));
                if registered { self.sync_cjk_fallbacks(slot); }
                changed
            }
        }
    }
}
