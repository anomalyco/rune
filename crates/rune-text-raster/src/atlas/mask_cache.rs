//! Windfoil's atlas masks kept across launches: a glyph whose mask an earlier launch of this
//! build made is placed from those bytes, with no outline built and no fill, so a first screen
//! of text seen before costs a copy. An icon's mask is kept the same way, under what it draws
//! (its body and view box) and its size and facing, so a first screen's icons aren't parsed and
//! filled again either. It's a cache of computed inputs, not a picture: every mask
//! is keyed by what decides its texels (the font by its identity, `font_identity`, never this run's id;
//! the glyph, size, variation, x and y phase, dilation, look, slant and synthetic bold), and the
//! whole cache by this build's link stamp, so any other build, font or setting misses and fills
//! as before. It's read before the first frame wherever the app reads it from ([`offer`]), and
//! written a few seconds after launch and then as the screen's masks change, on a thread of its
//! own ([`save_with`]), bounded by [`BUDGET`] with the masks in use first. Windows only for now:
//! it's the platform whose first frame is filled on the CPU, and the one whose image carries a
//! link stamp to key by.

#[doc(hidden)]
pub mod atlas_masks;
#[cfg(test)]
mod build_stamp_tests;
#[doc(hidden)]
pub mod codec;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::fill::QueuedFill;
use codec::decode;
use crate::*;
use rune_core::machine::Effects;
use rune_core::time::Instant;
use rune_font::{FontRef, tags};

/// The encoding's version: bump it whenever what's stored changes shape.
#[doc(hidden)]
pub const FORMAT: u32 = 2;
#[doc(hidden)]
pub const MAGIC: [u8; 8] = *b"RUNEMSK1";
/// Mask bytes a cache keeps: the masks in use when it's written, then earlier ones, most recent
/// first. A session's first screen at 2880x1800 is about 112 KB.
pub const BUDGET: usize = 1 << 20;
/// Seconds after the first frame before the first write (never during launch), and between
/// writes after it.
const SETTLE: f64 = 3.0;
const BETWEEN: f64 = 30.0;

/// 32-byte packed key with the font named by its identity (`font_identity`), reusing `GlyphKey`'s
/// packed layout and `4 × u64` FxHash while keeping the 40-byte `FORMAT = 2` wire bytes identical.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct StableKey(#[doc(hidden)] pub GlyphKey);
const _: () = assert!(std::mem::size_of::<StableKey>() == 32);

/// The font an icon's mask is stored under: no font's identity (`font_identity` hashes a file).
#[doc(hidden)]
pub const ICON_FONT: u64 = u64::from_le_bytes(*b"runeicon");
#[doc(hidden)]
pub const KEY_BYTES: usize = 40;
#[doc(hidden)]
pub const ENTRY_BYTES: usize = KEY_BYTES + 16;

impl StableKey {
    pub fn of(key: &GlyphKey, font: u64) -> StableKey { StableKey(key.with_font(font, false)) }

    pub fn from_icon_id(id: u64, size: u32, stroke_scale: u16) -> StableKey {
        StableKey(GlyphKey::from_raw(ICON_FONT, u32::from(stroke_scale), ((id >> 32) as u32) & GlyphKey::MAX_GLYPH, size, id, 0, 0, 0, 0, 0, false, false))
    }

    /// An icon's drawing at `size` (canvas, shortfall and facing) and quantized `stroke_scale`.
    pub fn icon(icon: &Icon, size: u32, stroke_scale: u16) -> StableKey {
        use std::hash::{Hash, Hasher};
        let mut h = rune_core::fx::FxHasher::default();
        icon.body.hash(&mut h);
        icon.view.to_bits().hash(&mut h);
        Self::from_icon_id(h.finish(), size, stroke_scale)
    }

    /// Colour glyph `key`'s (its `color_key`).
    pub fn color(key: &GlyphKey, font: u64) -> StableKey { StableKey(key.with_font(font, true)) }
}

/// Whether a non-empty mask rect (`w > 0 && h > 0`) has zero coverage across every byte.
///
/// Legitimate blank glyphs (whitespace) are stored with `w == 0 || h == 0`. A non-empty alpha,
/// LCD subpixel (3 texels/px), or RGBA colour mask whose bytes are all `0x00` indicates a
/// poisoned/dropped-outline rasterization and must neither be persisted nor served from cache.
#[inline]
#[doc(hidden)] pub fn is_poisoned_zero_mask(w: u32, h: u32, bytes: &[u8]) -> bool {
    w > 0 && h > 0 && bytes.iter().all(|&b| b == 0)
}

const ENTRY_LCD: u8 = 1 << 0;
const ENTRY_COLOR: u8 = 1 << 1;

/// Packed 16-byte stored mask descriptor (`w` × `h` `<= ATLAS_SIZE`, `left`/`top` bearings,
/// byte offset `at` in `MaskCache::data`, and `lcd`/`color` flags).
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct Entry { pub at: u32, pub w: u16, pub h: u16, pub left: i16, pub top: i16, pub flags: u8 }
const _: () = assert!(std::mem::size_of::<Entry>() == 16);

impl Entry {
    #[inline]
    pub const fn new(at: u32, w: u16, h: u16, left: i16, top: i16, lcd: bool, color: bool) -> Self {
        let mut flags = 0;
        if lcd { flags |= ENTRY_LCD; }
        if color { flags |= ENTRY_COLOR; }
        Self { at, w, h, left, top, flags }
    }
    #[doc(hidden)] #[inline] pub const fn lcd(self) -> bool { self.flags & ENTRY_LCD != 0 }
    #[doc(hidden)] #[inline] pub const fn color(self) -> bool { self.flags & ENTRY_COLOR != 0 }
    #[inline]
    pub fn len(&self) -> usize {
        usize::from(self.w).saturating_mul(usize::from(self.h)).saturating_mul(if self.color() { 4 } else { 1 })
    }
    #[inline]
    pub fn range(&self) -> std::ops::Range<usize> { let s = self.at as usize; s..s + self.len() }
}

/// Masks an earlier launch of this build saved, decoded.
#[derive(Default)]
pub struct MaskCache {
    #[doc(hidden)]
    pub entries: HashMap<StableKey, Entry, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    #[doc(hidden)]
    pub data: Vec<u8>,
    /// It holds colour glyphs, so a colour font's lookups are worth naming it.
    #[doc(hidden)]
    pub color: bool,
    _gauge: super::cache_gauge::CacheLease,
}

impl MaskCache {
    /// The masks in `bytes` if this build wrote them (its link stamp and this encoding);
    /// anything else is an empty cache.
    pub fn decode(bytes: &[u8]) -> MaskCache {
        decode(bytes, build_stamp()).unwrap_or_default()
    }

    /// Masks it holds.
    pub fn len(&self) -> usize { self.entries.len() }

    pub fn is_empty(&self) -> bool { self.entries.is_empty() }
}

/// Thread-safe slot holding the decoded boot-time mask snapshot until startup settles.
#[doc(hidden)]
pub struct OfferedSlot {
    cache: Mutex<Option<Arc<MaskCache>>>,
    /// Fast lock-free mirror of `cache.is_some()`, updated while holding `cache`.
    present: AtomicBool,
}

impl OfferedSlot {
    pub const fn new() -> Self {
        Self { cache: Mutex::new(None), present: AtomicBool::new(false) }
    }

    pub fn set(&self, cache: MaskCache) {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.is_empty() {
            *guard = None;
            self.present.store(false, Ordering::Release);
        } else {
            *guard = Some(Arc::new(cache));
            self.present.store(true, Ordering::Release);
        }
    }

    pub fn get(&self) -> Option<Arc<MaskCache>> {
        if !self.present.load(Ordering::Acquire) {
            return None;
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn holds_same(&self, target: &Arc<MaskCache>) -> bool {
        if !self.present.load(Ordering::Acquire) {
            return false;
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, target))
    }

    /// Clears the slot only if it still holds the exact `Arc<MaskCache>` snapshot `consumed`,
    /// so a settled window can never discard a newer `offer()`.
    fn clear_if_same(&self, consumed: &Arc<MaskCache>) {
        if !self.present.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, consumed)) {
            *guard = None;
            self.present.store(false, Ordering::Release);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_present(&self) -> bool {
        self.present.load(Ordering::Acquire)
    }
}

/// The masks offered for the text systems made from now on, and those already running.
static OFFERED: OfferedSlot = OfferedSlot::new();
/// Where text systems hand the masks they save.
static SINK: OnceLock<fn(Vec<u8>)> = OnceLock::new();

/// Gives every text system the masks an earlier launch saved (`bytes` as [`save_with`]'s sink
/// got them): decoded here, on the caller's thread. Call it as early as the bytes are read, on
/// any thread; a text system takes it at its next frame, the first one included, and releases it
/// once startup saving settles.
pub fn offer(bytes: &[u8]) {
    OFFERED.set(MaskCache::decode(bytes));
}

/// Where text systems hand the masks to keep: `sink` gets the encoded bytes on a thread of the
/// cache's own, a few seconds after launch and then as the masks in use change. Set it once.
pub fn save_with(sink: fn(Vec<u8>)) {
    let _sink = SINK.get_or_init(|| sink);
}

/// Minimum size of a mapped Windows PE header page (one 4 KiB page).
#[cfg(any(target_os = "windows", test))]
const PE_HEADER_PAGE: usize = 4096;
/// Size of `IMAGE_DOS_HEADER` (`e_lfanew` occupies bytes `0x3c..0x40`).
#[cfg(any(target_os = "windows", test))]
const PE_DOS_HEADER_BYTES: usize = 0x40;
/// Byte offset of `IMAGE_DOS_HEADER::e_lfanew`.
#[cfg(any(target_os = "windows", test))]
const PE_LFANEW_OFFSET: usize = 0x3c;
/// Combined byte size of the 4-byte `"PE\0\0"` signature and 20-byte `IMAGE_FILE_HEADER`.
#[cfg(any(target_os = "windows", test))]
const PE_NT_FILE_HEADER_BYTES: usize = 24;
/// Byte offset of `IMAGE_FILE_HEADER::TimeDateStamp` relative to `e_lfanew` (`4 + 4`).
#[cfg(any(target_os = "windows", test))]
const PE_TIMESTAMP_OFFSET: usize = 8;

/// Parses the non-zero COFF `TimeDateStamp` from a PE header slice, validating DOS `"MZ"` magic,
/// checked `e_lfanew` bounds within `header`, and the `"PE\0\0"` NT signature.
#[cfg(any(target_os = "windows", test))]
fn parse_pe_timestamp(header: &[u8]) -> Option<u64> {
    if header.len() < PE_DOS_HEADER_BYTES || header.get(0..2)? != b"MZ" {
        return None;
    }
    let lfanew: [u8; 4] = header.get(PE_LFANEW_OFFSET..PE_LFANEW_OFFSET + 4)?.try_into().ok()?;
    let pe = usize::try_from(u32::from_le_bytes(lfanew)).ok()?;
    if pe < PE_DOS_HEADER_BYTES {
        return None;
    }
    let nt = header.get(pe..pe.checked_add(PE_NT_FILE_HEADER_BYTES)?)?;
    if &nt[0..4] != b"PE\0\0" {
        return None;
    }
    let stamp = u32::from_le_bytes(nt[PE_TIMESTAMP_OFFSET..PE_TIMESTAMP_OFFSET + 4].try_into().ok()?);
    (stamp != 0).then_some(u64::from(stamp))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_build_stamp() -> Option<u64> {
    use rune_win32::Win32::Foundation::HMODULE;
    use rune_win32::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    };

    static STAMP: OnceLock<Option<u64>> = OnceLock::new();
    *STAMP.get_or_init(|| {
        let mut module: HMODULE = std::ptr::null_mut();
        let addr = (windows_build_stamp as *const ()).cast::<u16>();
        // SAFETY: `FROM_ADDRESS | UNCHANGED_REFCOUNT` resolves the currently executing module's
        // base handle without altering its refcount; `addr` points into this module's code and
        // `&raw mut module` is a valid aligned out-pointer.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                addr,
                &raw mut module,
            )
        };
        if ok == 0 || module.is_null() {
            return None;
        }
        // SAFETY: `GetModuleHandleExW` returned the mapped PE image base (`SEC_IMAGE`) for the
        // currently executing module, which stays mapped and read-only for this call; Windows
        // maps at least one 4 KiB header page at byte 0 of every loaded PE image.
        let header =
            unsafe { std::slice::from_raw_parts(module.cast::<u8>().cast_const(), PE_HEADER_PAGE) };
        parse_pe_timestamp(header)
    })
}

/// This build's identity: the link time stamp the running image's PE header carries, which every
/// link of other code changes. None where there's no such stamp, and the cache stays off.
pub fn build_stamp() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        windows_build_stamp()
    }
    #[cfg(not(target_os = "windows"))]
    None
}

/// When a text system writes its masks: as an explicit machine.
#[derive(Default)]
#[doc(hidden)] pub enum Saving {
    /// No frame yet.
    #[default]
    Unstarted,
    /// Launch settling: the first write waits until `SETTLE` after `since`.
    Settling { since: Instant },
    /// A write is on its thread; `done` is set when it's through.
    Writing { done: Arc<AtomicBool>, placed: u64 },
    /// Written with the atlas at `placed` masks placed, at `at`.
    Written { at: Instant, placed: u64 },
}

#[doc(hidden)] pub enum SavingEvent {
    Frame { now: Instant, placed: u64 },
    /// A timer's poll on a window that draws nothing new: it writes when due, but never starts
    /// the settling (the first frame does).
    Poll { now: Instant, placed: u64 },
    /// A rest or trim check: advances a completed background write (`Writing` -> `Written`)
    /// without starting settling or scheduling a new write.
    Settle { now: Instant },
}

#[derive(PartialEq, Eq)]
#[doc(hidden)] pub enum SavingEffect {
    Write,
    /// Ask the window to wake when the first write is due, so one that draws nothing more
    /// after launch still writes.
    WakeIn(std::time::Duration),
}

impl Saving {
    #[doc(hidden)] pub fn step(&mut self, event: SavingEvent) -> Effects<SavingEffect> {
        match event {
            SavingEvent::Settle { now } => {
                if let Saving::Writing { done, placed } = self
                    && done.load(Ordering::Acquire)
                {
                    *self = Saving::Written { at: now, placed: *placed };
                }
            }
            SavingEvent::Frame { now, placed } | SavingEvent::Poll { now, placed } => {
                let frame = matches!(event, SavingEvent::Frame { .. });
                match self {
                    Saving::Unstarted if frame => {
                        *self = Saving::Settling { since: now };
                        return Effects::one(SavingEffect::WakeIn(std::time::Duration::from_secs_f64(SETTLE)));
                    }
                    Saving::Settling { since } if now.duration_since(*since).as_secs_f64() >= SETTLE => {
                        return Effects::one(SavingEffect::Write);
                    }
                    Saving::Writing { done, placed: p } if done.load(Ordering::Acquire) => {
                        *self = Saving::Written { at: now, placed: *p };
                    }
                    Saving::Written { at, placed: p } if *p != placed && now.duration_since(*at).as_secs_f64() >= BETWEEN => {
                        return Effects::one(SavingEffect::Write);
                    }
                    _ => {}
                }
            }
        }
        Effects::none()
    }

    /// A write started for the atlas at `placed`.
    #[doc(hidden)] pub fn writing(&mut self, done: Arc<AtomicBool>, placed: u64) {
        *self = Saving::Writing { done, placed };
    }
}

/// A text system's side of the cache: the masks it was offered, its fonts' hashes, and its
/// writes.
#[derive(Default)]
#[doc(hidden)]
pub struct Masks {
    pub offered: Option<Arc<MaskCache>>,
    /// Cached 64-bit identity hash per font blob ID (zero `FontBlob` `Arc` retention).
    pub font_hashes: FxHashMap<u64, u64>,
    /// Each icon the atlas was asked for (its `icons` key), by the key a write stores it under.
    pub icons: FxHashMap<super::IconKey, StableKey>,
    /// Reusable live-font scratch set for `TextSystem::trim_masks` so repeat `rest()` calls
    /// perform zero temporary allocations.
    live_fonts_scratch: FxHashSet<u64>,
    pub saving: Saving,
}

impl Masks {
    /// Drops this text system's retained boot-time mask snapshot and clears `OFFERED` (only if
    /// `Arc::ptr_eq` matches the snapshot this window consumed) once this window's own write has
    /// settled—or on idle `rest()` when no save sink / build stamp is configured—and drops a stale
    /// local clone once another settled window has retired that snapshot.
    #[doc(hidden)] pub fn trim(&mut self, idle_rest: bool) {
        self.trim_with(&OFFERED, idle_rest, SINK.get().is_some() && build_stamp().is_some());
    }

    pub fn trim_with(&mut self, slot: &OfferedSlot, idle_rest: bool, has_sink_and_stamp: bool) {
        let _ = self.saving.step(SavingEvent::Settle { now: rune_core::time::now() });
        let settled = matches!(self.saving, Saving::Written { .. })
            || (idle_rest && !has_sink_and_stamp);
        if settled {
            if let Some(consumed) = self.offered.take() {
                slot.clear_if_same(&consumed);
            }
        } else if let Some(cur) = &self.offered
            && !slot.holds_same(cur)
        {
            self.offered = None;
        }
    }

    /// Retires icon-cache keys whose atlas slots have already been evicted.
    #[doc(hidden)] pub fn retain_icons<S: std::hash::BuildHasher>(
        &mut self,
        live: &std::collections::HashMap<super::IconKey, Option<AtlasGlyph>, S>,
    ) {
        if self.icons.is_empty() {
            return;
        }
        self.icons.retain(|k, _| live.contains_key(k));
        let cap = self.icons.len().saturating_mul(2).max(16);
        if self.icons.capacity() > crate::hash_usable_cap(cap) {
            self.icons.shrink_to(cap);
        }
    }

    /// Retires font identity hashes whose masks, colour glyphs, and outline records are no longer live.
    #[doc(hidden)] pub fn retain_fonts(&mut self, live: &FxHashSet<u64>) {
        if self.font_hashes.is_empty() {
            return;
        }
        self.font_hashes.retain(|id, _| live.contains(id));
        let cap = self.font_hashes.len().saturating_mul(2).max(8);
        if self.font_hashes.capacity() > crate::hash_usable_cap(cap) {
            self.font_hashes.shrink_to(cap);
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Masks {
    #[doc(hidden)] pub fn has_icon_key(&self, key: IconCacheKey) -> bool {
        self.icons.keys().any(|k| k.icon == key)
    }
}

/// A mask's place relative to its pen.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct Mask { pub w: u32, pub h: u32, pub left: i32, pub top: i32, pub lcd: bool, pub color: bool }

#[doc(hidden)]
pub enum Item {
    Blank,
    Bytes(Mask, Vec<u8>),
    /// Filled on the GPU: its fill, by index.
    Fill(Mask, usize),
    /// Settled GPU-only mask (`Residency::GpuMask`): reconstructed lazily on `"rune-mask-cache"`
    /// only while the encoded snapshot remains within [`BUDGET`].
    GpuMask(Mask),
}

/// Compact metadata captured when `OutlineBacking::Gpu` has dropped CPU texels so the background
/// mask-cache thread can re-extract only the unique records referenced by `Snapshot::fills`.
#[doc(hidden)]
pub struct OutlineRebuild {
    pub records: FxHashMap<u32, outline::Key>,
    pub hints: FxHashMap<u32, [u32; 11]>,
    pub coords: FxHashMap<(u64, u32, u64), Box<[i16]>>,
}

/// A write's inputs, owned, for its thread.
#[doc(hidden)]
pub struct Snapshot {
    pub stamp: u64,
    pub items: Vec<(GlyphKey, Item)>,
    pub icons: Vec<(StableKey, Item)>,
    pub fills: Vec<QueuedFill>,
    pub store: Option<outline::OutlineStore>,
    pub rebuild: Option<OutlineRebuild>,
    /// Variation coordinates (`(font_id, face_index, coords_key) -> coords`) for `Item::GpuMask`.
    pub gpu_coords: FxHashMap<(u64, u32, u64), Box<[i16]>>,
    /// CoreGraphics pipeline snapshot when any `Item::GpuMask` uses `OutlineHint::CoreGraphics`.
    pub apple_pipeline: Option<ApplePipeline>,
    pub fonts: FxHashMap<u64, (crate::fonts::blob::FontBlob, Option<u64>)>,
    pub earlier: Option<Arc<MaskCache>>,
}

const _: () = {
    const fn assert_send<T: Send + 'static>() {}
    assert_send::<Snapshot>();
};

/// A font's identity across launches, cheap enough for a 100 MB emoji file at its first lookup:
/// its length, its first and last 64 KiB (the table directory, and the tables at the end), and
/// its first face's `head` table, whose `checkSumAdjustment` sums the whole file and whose
/// `modified` dates it.
fn font_identity(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    const EDGE: usize = 64 * 1024;
    let mut h = rune_core::fx::FxHasher::default();
    h.write_usize(bytes.len());
    h.write(&bytes[..bytes.len().min(EDGE)]);
    h.write(&bytes[bytes.len().saturating_sub(EDGE)..]);
    if !crate::fonts::WEB_PLATFORM_TEXT
        && let Ok(font) = FontRef::from_index(bytes, 0)
        && let Some(head) = font.table_data(tags::HEAD)
    {
        h.write(head);
    }
    h.finish()
}
