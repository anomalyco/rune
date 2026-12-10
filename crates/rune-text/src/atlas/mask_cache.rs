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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::fill::{QueuedFill, Residency};
use crate::*;
use rune_core::machine::Effects;
use rune_core::time::Instant;

/// The encoding's version: bump it whenever what's stored changes shape.
const FORMAT: u32 = 2;
const MAGIC: [u8; 8] = *b"RUNEMSK1";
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
struct StableKey(GlyphKey);
const _: () = assert!(std::mem::size_of::<StableKey>() == 32);

/// The font an icon's mask is stored under: no font's identity (`font_identity` hashes a file).
const ICON_FONT: u64 = u64::from_le_bytes(*b"runeicon");
const KEY_BYTES: usize = 40;
const ENTRY_BYTES: usize = KEY_BYTES + 16;

impl StableKey {
    fn of(key: &GlyphKey, font: u64) -> StableKey { StableKey(key.with_font(font, false)) }

    fn from_icon_id(id: u64, size: u32, stroke_scale: u16) -> StableKey {
        StableKey(GlyphKey::from_raw(ICON_FONT, u32::from(stroke_scale), ((id >> 32) as u32) & GlyphKey::MAX_GLYPH, size, id, 0, 0, 0, 0, 0, false, false))
    }

    /// An icon's drawing at `size` (canvas, shortfall and facing) and quantized `stroke_scale`.
    fn icon(icon: &Icon, size: u32, stroke_scale: u16) -> StableKey {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        icon.body.hash(&mut h);
        icon.view.to_bits().hash(&mut h);
        Self::from_icon_id(h.finish(), size, stroke_scale)
    }

    /// Colour glyph `key`'s (its `color_key`).
    fn color(key: &GlyphKey, font: u64) -> StableKey { StableKey(key.with_font(font, true)) }

    fn put(&self, out: &mut Vec<u8>) {
        let k = self.0;
        let glyph = if k.font == ICON_FONT { (k.coords >> 32) as u32 } else { k.glyph() };
        out.extend_from_slice(&k.font.to_le_bytes());
        out.extend_from_slice(&k.coords.to_le_bytes());
        for v in [k.index(), glyph, k.size, k.dilation] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&[k.subpx(), k.subpy(), k.apple(), k.skew(), u8::from(k.bold()), u8::from(k.color()), 0, 0]);
    }

    fn read(b: &[u8]) -> Option<StableKey> {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap_or_default());
        let (font, coords, index, glyph, size, dilation) = (u64_at(0), u64_at(8), u32_at(16), u32_at(20), u32_at(24), u32_at(28));
        let (subpx, subpy, apple, skew, bold, color) = (b[32], b[33], b[34], b[35], b[36] != 0, b[37] != 0);
        if index > u32::from(u16::MAX) || subpx > GlyphKey::MAX_SUBPX || subpy > GlyphKey::MAX_SUBPY || skew > GlyphKey::MAX_SKEW {
            return None;
        }
        let packed_glyph = if font == ICON_FONT {
            if glyph != (coords >> 32) as u32 { return None; }
            glyph & GlyphKey::MAX_GLYPH
        } else if glyph <= GlyphKey::MAX_GLYPH {
            glyph
        } else {
            return None;
        };
        Some(StableKey(GlyphKey::from_raw(font, index, packed_glyph, size, coords, subpx, subpy, dilation, apple, skew, bold, color)))
    }
}

const ENTRY_LCD: u8 = 1 << 0;
const ENTRY_COLOR: u8 = 1 << 1;

/// Packed 16-byte stored mask descriptor (`w` × `h` `<= ATLAS_SIZE`, `left`/`top` bearings,
/// byte offset `at` in `MaskCache::data`, and `lcd`/`color` flags).
#[derive(Clone, Copy)]
struct Entry { at: u32, w: u16, h: u16, left: i16, top: i16, flags: u8 }
const _: () = assert!(std::mem::size_of::<Entry>() == 16);

impl Entry {
    #[inline]
    const fn new(at: u32, w: u16, h: u16, left: i16, top: i16, lcd: bool, color: bool) -> Self {
        let mut flags = 0;
        if lcd { flags |= ENTRY_LCD; }
        if color { flags |= ENTRY_COLOR; }
        Self { at, w, h, left, top, flags }
    }
    #[inline] const fn lcd(self) -> bool { self.flags & ENTRY_LCD != 0 }
    #[inline] const fn color(self) -> bool { self.flags & ENTRY_COLOR != 0 }
    #[inline]
    fn len(&self) -> usize {
        usize::from(self.w).saturating_mul(usize::from(self.h)).saturating_mul(if self.color() { 4 } else { 1 })
    }
    #[inline]
    fn range(&self) -> std::ops::Range<usize> { let s = self.at as usize; s..s + self.len() }
}

/// Masks an earlier launch of this build saved, decoded.
#[derive(Default)]
pub struct MaskCache {
    entries: HashMap<StableKey, Entry, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    data: Vec<u8>,
    /// It holds colour glyphs, so a colour font's lookups are worth naming it.
    color: bool,
    _gauge: crate::layout::cache::CacheLease,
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

fn decode(bytes: &[u8], stamp: Option<u64>) -> Option<MaskCache> {
    let stamp = stamp?;
    let rest = bytes.strip_prefix(&MAGIC)?;
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if u32_at(rest, 0)? != FORMAT || rest.get(4..12)? != stamp.to_le_bytes() { return None; }
    let count = u32_at(rest, 12)? as usize;
    // A count or an entry larger than the bytes that hold it is no cache: a corrupt or hostile
    // file must not overflow the table's or a mask's size and be read as something it isn't.
    let table_len = count.checked_mul(ENTRY_BYTES)?;
    let data_at = 16usize.checked_add(table_len)?;
    let table = rest.get(16..data_at)?;
    let data = rest.get(data_at..)?.to_vec();
    let mut entries = HashMap::with_capacity_and_hasher(count, Default::default());
    let table = table.as_chunks::<ENTRY_BYTES>().0;
    // Bytes follow in the table's order.
    let mut offset = 0usize;
    for e in table {
        let at = |i: usize| u32_at(e, KEY_BYTES + i).unwrap_or_default();
        let (wl, h, left, top) = (at(0), at(4), at(8) as i32, at(12) as i32);
        let (w, lcd, color) = (wl & 0x3fff_ffff, wl >> 31 != 0, wl >> 30 & 1 != 0);
        // A mask wider or taller than an atlas page is no cache, whatever the file claims.
        if w > crate::atlas::ATLAS_SIZE || h > crate::atlas::ATLAS_SIZE { return None; }
        let len = (w as usize).saturating_mul(h as usize).saturating_mul(if color { 4 } else { 1 });
        let next = offset.checked_add(len)?;
        if let (Ok(left), Ok(top), Ok(at_u32), Some(key)) = (i16::try_from(left), i16::try_from(top), u32::try_from(offset), StableKey::read(&e[..KEY_BYTES])) {
            entries.insert(key, Entry::new(at_u32, w as u16, h as u16, left, top, lcd, color));
        }
        offset = next;
    }
    let color = entries.values().any(|e| e.color());
    if offset != data.len() {
        return None;
    }
    let mut gauge = crate::layout::cache::CacheLease::default();
    let held = entries.capacity().saturating_mul(std::mem::size_of::<(StableKey, Entry)>())
        .saturating_add(data.capacity());
    gauge.set(held);
    Some(MaskCache { entries, data, color, _gauge: gauge })
}

/// Thread-safe slot holding the decoded boot-time mask snapshot until startup settles.
struct OfferedSlot {
    cache: Mutex<Option<Arc<MaskCache>>>,
    /// Fast lock-free mirror of `cache.is_some()`, updated while holding `cache`.
    present: AtomicBool,
}

impl OfferedSlot {
    const fn new() -> Self {
        Self { cache: Mutex::new(None), present: AtomicBool::new(false) }
    }

    fn set(&self, cache: MaskCache) {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.is_empty() {
            *guard = None;
            self.present.store(false, Ordering::Release);
        } else {
            *guard = Some(Arc::new(cache));
            self.present.store(true, Ordering::Release);
        }
    }

    fn get(&self) -> Option<Arc<MaskCache>> {
        if !self.present.load(Ordering::Acquire) {
            return None;
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn holds_same(&self, target: &Arc<MaskCache>) -> bool {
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

    #[cfg(test)]
    fn is_present(&self) -> bool {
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

/// This build's identity: the link time stamp the running image's PE header carries, which every
/// link of other code changes. None where there's no such stamp, and the cache stays off.
#[allow(unsafe_code)]
pub fn build_stamp() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "C" {
            /// The image's base, which the MSVC linker defines.
            static __ImageBase: u8;
        }
        // SAFETY: `__ImageBase` is the start of this module's mapped image: a DOS header whose
        // `e_lfanew` (at 0x3c) leads to the PE signature and file header, all mapped and
        // readable for the life of the process. Reads are unaligned.
        unsafe {
            let base = &raw const __ImageBase;
            let pe = base.add(0x3c).cast::<u32>().read_unaligned() as usize;
            let stamp = base.add(pe + 8).cast::<u32>().read_unaligned();
            (stamp != 0).then_some(u64::from(stamp))
        }
    }
    #[cfg(not(target_os = "windows"))]
    None
}

/// When a text system writes its masks: as an explicit machine.
#[derive(Default)]
pub(super) enum Saving {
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

pub(super) enum SavingEvent {
    Frame { now: Instant, placed: u64 },
    /// A timer's poll on a window that draws nothing new: it writes when due, but never starts
    /// the settling (the first frame does).
    Poll { now: Instant, placed: u64 },
    /// A rest or trim check: advances a completed background write (`Writing` -> `Written`)
    /// without starting settling or scheduling a new write.
    Settle { now: Instant },
}

#[derive(PartialEq, Eq)]
pub(super) enum SavingEffect {
    Write,
    /// Ask the window to wake when the first write is due, so one that draws nothing more
    /// after launch still writes.
    WakeIn(std::time::Duration),
}

impl Saving {
    pub(super) fn step(&mut self, event: SavingEvent) -> Effects<SavingEffect> {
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
    pub(super) fn writing(&mut self, done: Arc<AtomicBool>, placed: u64) {
        *self = Saving::Writing { done, placed };
    }
}

/// A text system's side of the cache: the masks it was offered, its fonts' hashes, and its
/// writes.
#[derive(Default)]
pub(crate) struct Masks {
    offered: Option<Arc<MaskCache>>,
    /// Each font's (blob id's) bytes and their identity, once worked out.
    fonts: FxHashMap<u64, (parley::fontique::Blob<u8>, Option<u64>)>,
    /// Each icon the atlas was asked for (its `icons` key), by the key a write stores it under.
    icons: FxHashMap<super::IconKey, StableKey>,
    saving: Saving,
}

impl Masks {
    /// Drops this text system's retained boot-time mask snapshot and clears `OFFERED` (only if
    /// `Arc::ptr_eq` matches the snapshot this window consumed) once this window's own write has
    /// settled—or on idle `rest()` when no save sink / build stamp is configured—and drops a stale
    /// local clone once another settled window has retired that snapshot.
    pub(crate) fn trim(&mut self, idle_rest: bool) {
        self.trim_with(&OFFERED, idle_rest, SINK.get().is_some() && build_stamp().is_some());
    }

    fn trim_with(&mut self, slot: &OfferedSlot, idle_rest: bool, has_sink_and_stamp: bool) {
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
    pub(crate) fn retain_icons<S: std::hash::BuildHasher>(
        &mut self,
        live: &std::collections::HashMap<super::IconKey, Option<AtlasGlyph>, S>,
    ) {
        if self.icons.is_empty() {
            return;
        }
        self.icons.retain(|k, _| live.contains_key(k));
        let cap = self.icons.len().saturating_mul(2).max(16);
        if self.icons.capacity() > cap {
            self.icons.shrink_to(cap);
        }
    }

    /// Retires font blobs whose masks, colour glyphs, and outline records are no longer live.
    pub(crate) fn retain_fonts(&mut self, live: &FxHashSet<u64>) {
        if self.fonts.is_empty() {
            return;
        }
        self.fonts.retain(|id, _| live.contains(id));
        let cap = self.fonts.len().saturating_mul(2).max(8);
        if self.fonts.capacity() > cap {
            self.fonts.shrink_to(cap);
        }
    }
}

#[cfg(test)]
impl Masks {
    pub(crate) fn has_icon_key(&self, key: IconCacheKey) -> bool {
        self.icons.keys().any(|k| k.icon == key)
    }
}

impl TextSystem {
    /// The cached mask for `key` (a Windfoil mask's), placed in the atlas as one the CPU drew;
    /// None when there's no cache or it lacks the mask.
    pub(crate) fn cached_mask(&mut self, key: &GlyphKey, face: &Face) -> Option<Rasterized> {
        let cache = self.masks.offered.clone()?;
        if cache.is_empty() { return None; }
        let font = self.font_hash(face);
        let entry = *cache.entries.get(&StableKey::of(key, font))?;
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        if entry.w == 0 || entry.h == 0 {
            self.atlas.map.insert(*key, Residency::Blank);
            return Some(Rasterized::Empty);
        }
        let bytes = &cache.data[entry.range()];
        let mut mask = self.atlas.put(u32::from(entry.w), u32::from(entry.h), bytes, i32::from(entry.left), i32::from(entry.top))?;
        mask.lcd = entry.lcd();
        self.atlas.map.insert(*key, Residency::Uploaded(mask));
        Some(Rasterized::Placed(mask))
    }

    /// The mask an earlier launch saved for `icon` on a `px` canvas (`key` is the atlas's),
    /// placed as a fresh drawing is; None when there's no cache or it lacks the icon. Either way
    /// the icon is noted, so a write can name it.
    pub(crate) fn cached_icon(&mut self, icon: &Icon, px: u32, key: super::IconKey) -> Option<Rasterized> {
        let stable = StableKey::icon(icon, key.size, key.stroke_scale);
        self.masks.icons.insert(key, stable);
        let cache = self.masks.offered.clone()?;
        let entry = *cache.entries.get(&stable)?;
        if entry.w == 0 || entry.h == 0 {
            if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
            return Some(Rasterized::Empty);
        }
        if u32::from(entry.w) != px || u32::from(entry.h) != px || entry.color() { return None; }
        let (slot, _) = self.atlas.put_bordered(px, &cache.data[entry.range()])?;
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        Some(Rasterized::Placed(slot))
    }

    /// The colour glyph an earlier launch saved for `key` (its `color_key`), as a fresh paint
    /// gives it: the image and its placement. None when there's no cache or it lacks the glyph.
    pub(crate) fn cached_color(&mut self, key: &GlyphKey, face: &Face) -> Option<(rune_image::pixels::Pixels, zeno::Placement)> {
        let cache = self.masks.offered.clone()?;
        if !cache.color { return None; }
        let font = self.font_hash(face);
        let entry = *cache.entries.get(&StableKey::color(key, font))?;
        if rune_core::marks::counting() { rune_core::marks::add("text.mask_cache_hits", 1); }
        let pixels = rune_image::pixels::Pixels::new();
        let (w, h) = (u32::from(entry.w), u32::from(entry.h));
        pixels.set(w, h, cache.data[entry.range()].to_vec());
        Some((pixels, zeno::Placement { left: i32::from(entry.left), top: i32::from(entry.top), width: w, height: h }))
    }

    /// Notes the font of a Windfoil mask, so a write can name it by its bytes.
    pub(crate) fn note_mask_font(&mut self, face: &Face) {
        self.masks.fonts.entry(face.font.data.id()).or_insert_with(|| (face.font.data.clone(), None));
    }

    /// Returns the font blob previously recorded for `font_id`, if any.
    pub(crate) fn mask_font_blob(&self, font_id: u64) -> Option<&parley::fontique::Blob<u8>> {
        self.masks.fonts.get(&font_id).map(|(blob, _)| blob)
    }

    /// Trims boot-time mask snapshots, retires evicted icon keys from `masks.icons`, and retires
    /// unreferenced font blobs from `masks.fonts` while preserving every font referenced by live
    /// atlas masks, colour glyphs, or outline records.
    pub(crate) fn trim_masks(&mut self, idle_rest: bool) {
        if idle_rest {
            self.atlas.rest_outlines();
        }
        self.masks.trim(idle_rest);
        self.masks.retain_icons(&self.atlas.icons);
        if self.masks.fonts.is_empty() {
            return;
        }
        let mut live = FxHashSet::default();
        for key in self.atlas.map.keys() {
            live.insert(key.font);
        }
        for key in self.color_glyphs.keys() {
            live.insert(key.font);
        }
        self.atlas.outlines.live_font_ids(&mut live);
        self.masks.retain_fonts(&live);
    }

    /// `face`'s font's identity, worked out once.
    fn font_hash(&mut self, face: &Face) -> u64 {
        let entry = self.masks.fonts.entry(face.font.data.id()).or_insert_with(|| (face.font.data.clone(), None));
        *entry.1.get_or_insert_with(|| font_identity(face.font.data.as_ref()))
    }

    /// Each frame (and each timer poll, `frame` false): takes the masks offered, and starts a
    /// write when it's due. Returns when the window should wake for the first write.
    #[doc(hidden)]
    pub fn mask_cache_frame(&mut self, frame: bool) -> Option<std::time::Duration> {
        if self.masks.offered.is_none() && !matches!(self.masks.saving, Saving::Written { .. }) {
            self.masks.offered = OFFERED.get();
        }
        let &sink = SINK.get()?;
        let placed = self.atlas.rasterized + self.color_placed;
        let now = rune_core::time::now();
        let event = if frame { SavingEvent::Frame { now, placed } } else { SavingEvent::Poll { now, placed } };
        let mut write = false;
        let mut wake = None;
        for effect in self.masks.saving.step(event) {
            match effect {
                SavingEffect::Write => write = true,
                SavingEffect::WakeIn(after) => wake = Some(after),
            }
        }
        if matches!(self.masks.saving, Saving::Written { .. })
            && let Some(consumed) = self.masks.offered.take()
        {
            OFFERED.clear_if_same(&consumed);
        }
        if !write { return wake; }
        let Some(stamp) = build_stamp() else { return wake };
        let snapshot = self.mask_snapshot(stamp);
        let done = Arc::new(AtomicBool::new(false));
        self.masks.saving.writing(done.clone(), placed);
        let spawned = std::thread::Builder::new().name("rune-mask-cache".into()).spawn(move || {
            sink(snapshot.encode());
            done.store(true, Ordering::Release);
        });
        if spawned.is_err() { self.masks.saving = Saving::Written { at: rune_core::time::now(), placed }; }
        wake
    }

    /// What a write needs, copied: the Windfoil masks the atlas holds (their bytes, or their
    /// fills for those the GPU filled), the outline records those read, the fonts, and the
    /// masks offered, kept after these.
    fn mask_snapshot(&self, stamp: u64) -> Snapshot {
        let mut items = Vec::new();
        let mut fills = Vec::new();
        for (key, residency) in self.atlas.map.iter() {
            if key.apple() & (glyph_emit::WINDFOIL_KEY | glyph_emit::DIRECT_WRITE_KEY) != glyph_emit::WINDFOIL_KEY || !self.masks.fonts.contains_key(&key.font) { continue; }
            match *residency {
                Residency::Blank => items.push((*key, Item::Blank)),
                Residency::Uploaded(g) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    let Some(bytes) = self.atlas.copy_mask_bytes(usize::from(g.page), x, y, w, h) else { continue };
                    items.push((*key, Item::Bytes(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false }, bytes)));
                }
                Residency::Pending(g, fill) | Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    items.push((*key, Item::Fill(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false }, fills.len())));
                    fills.push(QueuedFill { rect: [x, y, w, h], fill });
                }
                Residency::GpuMask(g) => {
                    let (w, h) = (u32::from(g.w), u32::from(g.h));
                    let Some(bytes) = self.reconstruct_gpu_mask(key, g) else { continue };
                    items.push((*key, Item::Bytes(Mask { w, h, left: i32::from(g.left), top: i32::from(g.top), lcd: g.lcd, color: false }, bytes)));
                }
            }
        }
        // Colour glyphs after the masks, each its RGBA image under its `color_key`.
        for (key, glyph) in self.color_glyphs.iter() {
            if !self.masks.fonts.contains_key(&key.font) { continue; }
            let Some(pixels) = self.color_pixels.get(glyph.index as usize - 1) else { continue };
            let bytes = pixels.rgba();
            if bytes.len() != (glyph.w * glyph.h * 4) as usize { continue; }
            items.push((*key, Item::Bytes(Mask { w: glyph.w, h: glyph.h, left: glyph.left, top: glyph.top, lcd: false, color: true }, bytes)));
        }
        // Icons, each its coverage inside its slot's one-texel border.
        let mut icons = Vec::new();
        for (key, slot) in self.atlas.icons.iter() {
            let Some(&stable) = self.masks.icons.get(key) else { continue };
            let Some(g) = *slot else {
                icons.push((stable, Item::Blank));
                continue;
            };
            let px = u32::from(g.w).saturating_sub(2);
            let Some(bytes) = self.atlas.copy_mask_bytes(usize::from(g.page), u32::from(g.x) + 1, u32::from(g.y) + 1, px, px) else { continue };
            icons.push((stable, Item::Bytes(Mask { w: px, h: px, left: 0, top: 0, lcd: false, color: false }, bytes)));
        }
        let (store, rebuild) = if fills.is_empty() {
            (None, None)
        } else if self.atlas.outlines.has_full_cpu_texels() {
            (Some(outline::OutlineStore::from_texels(self.atlas.outlines.used_texels().to_vec())), None)
        } else {
            let mut wanted = rune_core::HashSet::default();
            let mut hints = FxHashMap::default();
            for q in &fills {
                wanted.insert(q.fill.record);
                if q.fill.hint != 0
                    && let std::collections::hash_map::Entry::Vacant(slot) = hints.entry(q.fill.hint)
                    && let Some(bits) = self.atlas.outlines.hint_bits_for_record(q.fill.hint)
                {
                    slot.insert(bits);
                }
            }
            let records = self.atlas.outlines.collect_keys_for_records(&wanted);
            let mut coords = FxHashMap::default();
            for key in records.values() {
                let ck = (key.font, key.index, key.coords);
                if let std::collections::hash_map::Entry::Vacant(slot) = coords.entry(ck)
                    && let Some(c) = self.outline_coords.get(&ck)
                {
                    slot.insert(c.clone());
                }
            }
            (None, Some(OutlineRebuild { records, hints, coords }))
        };
        let fonts = self.masks.fonts.iter().map(|(&id, (blob, hash))| (id, (blob.clone(), *hash))).collect();
        Snapshot { stamp, items, icons, fills, store, rebuild, fonts, earlier: self.masks.offered.clone() }
    }
}

/// A mask's place relative to its pen.
#[derive(Clone, Copy)]
struct Mask { w: u32, h: u32, left: i32, top: i32, lcd: bool, color: bool }

enum Item {
    Blank,
    Bytes(Mask, Vec<u8>),
    /// Filled on the GPU: its fill, by index.
    Fill(Mask, usize),
}

/// Compact metadata captured when `OutlineBacking::Gpu` has dropped CPU texels so the background
/// mask-cache thread can re-extract only the unique records referenced by `Snapshot::fills`.
struct OutlineRebuild {
    records: FxHashMap<u32, outline::Key>,
    hints: FxHashMap<u32, [u32; 11]>,
    coords: FxHashMap<(u64, u32, u64), Box<[i16]>>,
}

/// A write's inputs, owned, for its thread.
struct Snapshot {
    stamp: u64,
    items: Vec<(GlyphKey, Item)>,
    icons: Vec<(StableKey, Item)>,
    fills: Vec<QueuedFill>,
    store: Option<outline::OutlineStore>,
    rebuild: Option<OutlineRebuild>,
    fonts: FxHashMap<u64, (parley::fontique::Blob<u8>, Option<u64>)>,
    earlier: Option<Arc<MaskCache>>,
}

impl Snapshot {
    /// The cache's bytes: the masks in use (the GPU's filled again here), then earlier ones not
    /// among them, until [`BUDGET`].
    fn encode(mut self) -> Vec<u8> {
        let mut filled: Vec<Vec<u8>> = vec![Vec::new(); self.fills.len()];
        let mut active_indices: Option<Vec<usize>> = None;
        let mut active_fills: Vec<QueuedFill> = Vec::new();
        if self.store.is_none()
            && let Some(rebuild) = self.rebuild.take()
        {
            let mut local = outline::OutlineStore::default();
            let mut rec_map: FxHashMap<u32, u32> = FxHashMap::default();
            let mut hint_map: FxHashMap<u32, u32> = FxHashMap::default();
            for (old_hint, bits) in rebuild.hints {
                let new_hint = local.push_hint_bits(bits);
                if new_hint != 0 {
                    hint_map.insert(old_hint, new_hint);
                }
            }
            for (old_rec, key) in rebuild.records {
                let Some((blob, _)) = self.fonts.get(&key.font) else { continue };
                let Ok(font_ref) = skrifa::FontRef::from_index(blob.as_ref(), key.index) else { continue };
                let coords: &[i16] = rebuild
                    .coords
                    .get(&(key.font, key.index, key.coords))
                    .map_or(&[], |c| c.as_ref());
                let hinting = outline::Hinting::from_key(key.hinted);
                if let outline::Found::Outline(g) = local.glyph(key, || {
                    outline::extract(&font_ref, key.font, key.index, coords, key.glyph as u16, key.skew, hinting)
                }) {
                    rec_map.insert(old_rec, g.record);
                }
            }
            let mut idx_map = Vec::with_capacity(self.fills.len());
            for (orig_idx, q) in self.fills.iter().enumerate() {
                let Some(&record) = rec_map.get(&q.fill.record) else { continue };
                let hint = if q.fill.hint == 0 {
                    0
                } else {
                    let Some(&h) = hint_map.get(&q.fill.hint) else { continue };
                    h
                };
                idx_map.push(orig_idx);
                active_fills.push(QueuedFill { rect: q.rect, fill: crate::atlas::fill::Fill { record, hint, ..q.fill } });
            }
            active_indices = Some(idx_map);
            self.store = Some(local);
        }
        if let Some(store) = &self.store {
            let fills_slice: &[QueuedFill] = if active_indices.is_some() { &active_fills } else { &self.fills };
            for group in outline::share_rows(fills_slice) {
                let mut outs: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
                outline::fill_shared::<outline::F4>(store, fills_slice, &group, &mut outs, None);
                for (&i, bytes) in group.iter().zip(outs) {
                    let dst = active_indices.as_ref().map_or(i as usize, |m| m[i as usize]);
                    filled[dst] = bytes;
                }
            }
        }
        let font = |id: u64| self.fonts.get(&id).map(|(blob, hash)| hash.unwrap_or_else(|| font_identity(blob.as_ref())));
        let mut sums: FxHashMap<u64, u64> = FxHashMap::default();
        let mut table = Vec::new();
        let mut data = Vec::new();
        let mut seen = FxHashSet::default();
        let mut add = |key: StableKey, m: Option<Mask>, bytes: &[u8], table: &mut Vec<u8>, data: &mut Vec<u8>| {
            let m = m.unwrap_or(Mask { w: 0, h: 0, left: 0, top: 0, lcd: false, color: false });
            if i16::try_from(m.left).is_err() || i16::try_from(m.top).is_err() || table.len() + ENTRY_BYTES + data.len() + bytes.len() > BUDGET || !seen.insert(key) { return; }
            key.put(table);
            for v in [m.w | (u32::from(m.lcd) << 31) | (u32::from(m.color) << 30), m.h, m.left as u32, m.top as u32] { table.extend_from_slice(&v.to_le_bytes()); }
            data.extend_from_slice(bytes);
        };
        for (key, item) in &self.items {
            let hash = match sums.entry(key.font) {
                std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
                std::collections::hash_map::Entry::Vacant(vac) => {
                    let Some(h) = font(key.font) else { continue };
                    *vac.insert(h)
                }
            };
            let stable = match item {
                Item::Bytes(m, _) if m.color => StableKey::color(key, hash),
                _ => StableKey::of(key, hash),
            };
            match item {
                Item::Blank => add(stable, None, &[], &mut table, &mut data),
                Item::Bytes(m, bytes) => add(stable, Some(*m), bytes, &mut table, &mut data),
                Item::Fill(m, i) => if filled[*i].len() == (m.w as usize).saturating_mul(m.h as usize) { add(stable, Some(*m), &filled[*i], &mut table, &mut data); },
            }
        }
        for (key, item) in &self.icons {
            match item {
                Item::Blank => add(*key, None, &[], &mut table, &mut data),
                Item::Bytes(m, bytes) => add(*key, Some(*m), bytes, &mut table, &mut data),
                Item::Fill(..) => {}
            }
        }
        if let Some(earlier) = &self.earlier {
            for (key, e) in &earlier.entries {
                let bytes = &earlier.data[e.range()];
                add(*key, Some(Mask { w: u32::from(e.w), h: u32::from(e.h), left: i32::from(e.left), top: i32::from(e.top), lcd: e.lcd(), color: e.color() }), bytes, &mut table, &mut data);
            }
        }
        let count = (table.len() / ENTRY_BYTES) as u32;
        let mut out = Vec::with_capacity(8 + 16 + table.len() + data.len());
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT.to_le_bytes());
        out.extend_from_slice(&self.stamp.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&table);
        out.extend_from_slice(&data);
        out
    }
}

/// A font's identity across launches, cheap enough for a 100 MB emoji file at its first lookup:
/// its length, its first and last 64 KiB (the table directory, and the tables at the end), and
/// its first face's `head` table, whose `checkSumAdjustment` sums the whole file and whose
/// `modified` dates it.
fn font_identity(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    const EDGE: usize = 64 * 1024;
    let mut h = rustc_hash::FxHasher::default();
    h.write_usize(bytes.len());
    h.write(&bytes[..bytes.len().min(EDGE)]);
    h.write(&bytes[bytes.len().saturating_sub(EDGE)..]);
    if let Ok(font) = skrifa::FontRef::from_index(bytes, 0)
        && let Some(head) = font.table_data(skrifa::Tag::new(b"head"))
    {
        h.write(head.as_bytes());
    }
    h.finish()
}

#[cfg(test)]
#[path = "mask_cache_tests.rs"]
mod tests;
