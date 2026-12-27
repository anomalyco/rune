//! Shaper-verified tabular-digit template fast path for single-line `LiveText` updates.
//!
//! When a short single-line ASCII `LiveText` updates only its ASCII digits (`'0'..='9'`) in a
//! tabular-figures (`'tnum' 1`) or monospace style, every value sharing the same digit mask
//! has the exact same line metrics, run geometry, cluster bounds and glyph positions, differing
//! only in the digit glyph IDs.
//!
//! Invariance is proven directly from Parley's own shaping output and the font's OpenType tables
//! before the fast path is ever enabled for a mask:
//! 1. Lazy activation: the first string of a mask is shaped normally; on the second distinct
//!    string of the same mask, if `full_width()` differs, the mask is marked `Ineligible` with
//!    zero extra shaping calls.
//! 2. All 10 uniform digit fills (`'0'..='9'`) are shaped and compared bit-for-bit across
//!    layout metrics, line metrics, run metadata, 1-to-1 cluster boundaries, non-digit glyph IDs
//!    and positions, and digit slot positions/advances.
//! 3. When any adjacent digit slots exist, a 102-byte order-2 De Bruijn sequence over `'0'..='9'`
//!    (covering all 100 ordered digit pairs strictly interior) is shaped to prove zero digit-pair
//!    kerning, ligatures or GPOS adjustments.
//! 4. Each run's OpenType `GSUB`/`GPOS`/`GDEF`/`kern` tables (and absence of AAT `morx`/`mort`/`kerx`)
//!    are checked fail-closed (`tables::verify_run_tables`) to rule out mixed-digit ligatures
//!    (such as `1/2` under `frac`/`dlig`) and multi-glyph contextual rules.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Alignment, BaseDirection, BrokenParagraph};
use rune_core::HashMap;
use rune_core::tok::{Family, OpticalSize, TextStyle};

use crate::atlas::glyph_emit::Face;
use crate::{Keep, TextSystem};

mod probe;
mod tables;
#[cfg(test)]
pub(crate) mod tests;

use probe::*;

/// Maximum byte length eligible for tabular-digit templating.
pub(crate) const MAX_TABULAR_LEN: usize = 64;
/// Maximum cached masks (observed, verified, or ineligible) kept per `TextSystem`.
pub(crate) const MAX_TABULAR_TEMPLATES: usize = 128;
/// Byte budget for cached tabular templates.
const MAX_TABULAR_BYTES: usize = 1 << 20;

/// 102-byte order-2 De Bruijn sequence over ASCII `'0'..='9'` with a leading `'0'` so all 100
/// ordered digit pairs `(a, b)` occur strictly interior (at indices `0..101`, never depending on
/// trailing end-of-line letter-spacing handling at index `101`).
const DE_BRUIJN_DIGITS: &str = "009989796959493929190887868584838281807767574737271706656463626160554535251504434241403323130221201100";

/// Process-wide monotonic value ID for `TabularGlyphs`, starting at 1 (0 is reserved for
/// non-tabular text in paint's copied-quad cache key).
static NEXT_VALUE_ID: AtomicU64 = AtomicU64::new(1);

fn next_value_id() -> u64 {
    NEXT_VALUE_ID.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct OpticalSizeKey(u8, u32);

impl OpticalSizeKey {
    fn from(o: OpticalSize) -> Option<Self> {
        match o {
            OpticalSize::Auto => Some(OpticalSizeKey(0, 0)),
            OpticalSize::FontDefault => Some(OpticalSizeKey(1, 0)),
            OpticalSize::Fixed(v) => {
                (v.is_finite() && v > 0.0).then(|| OpticalSizeKey(2, canon_bits(v)))
            }
        }
    }
}

/// Exact collision-free cache key: digit mask bytes + every field of `TextStyle` + `scale`.
#[derive(Clone, PartialEq, Eq, Hash)]
struct TabularKey {
    mask: [u8; MAX_TABULAR_LEN],
    len: u8,
    size_bits: u32,
    weight_bits: u32,
    family: Family,
    line_height_bits: u32,
    tracking_bits: u32,
    variations: &'static str,
    features: &'static str,
    optical_size: OpticalSizeKey,
    italic: bool,
    scale_bits: u32,
    family_features_hash: u64,
}

impl TabularKey {
    fn from_text(text: &str, style: TextStyle, scale: f32, family_features_hash: u64) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_TABULAR_LEN
            || !scale.is_finite()
            || scale <= 0.0
            || !style.size.is_finite()
            || style.size <= 0.0
            || !style.weight.is_finite()
            || !style.line_height.is_finite()
            || !style.tracking.is_finite()
        {
            return None;
        }
        let optical_size = OpticalSizeKey::from(style.optical_size)?;
        let mut mask = [0u8; MAX_TABULAR_LEN];
        let mut has_digit = false;
        for (i, &b) in bytes.iter().enumerate() {
            // Printable ASCII only: rejects newlines, tabs, control chars, and all non-ASCII
            // (including RTL scripts and combining marks).
            if !(0x20..=0x7e).contains(&b) {
                return None;
            }
            if b.is_ascii_digit() {
                mask[i] = b'0';
                has_digit = true;
            } else {
                mask[i] = b;
            }
        }
        if !has_digit {
            return None;
        }
        Some(TabularKey {
            mask,
            len: bytes.len() as u8,
            size_bits: canon_bits(style.size),
            weight_bits: canon_bits(style.weight),
            family: style.family,
            line_height_bits: canon_bits(style.line_height),
            tracking_bits: canon_bits(style.tracking),
            variations: style.variations,
            features: style.features,
            optical_size,
            italic: style.italic,
            scale_bits: canon_bits(scale),
            family_features_hash,
        })
    }

    fn mask_bytes(&self) -> &[u8] {
        &self.mask[..self.len as usize]
    }
}

pub(crate) struct TabularFace {
    pub(crate) face: Face,
    pub(crate) coords: Vec<i16>,
}

pub(crate) struct TabularSlot {
    pub(crate) face: u16,
    /// Fixed glyph ID for non-digit slots, or digit `'0'`'s glyph ID for digit slots.
    pub(crate) glyph_id: u32,
    /// Cumulative run pen offset before adding `x` (matches `glyphs_in_band`'s `rel` to the bit).
    pub(crate) rel: f32,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) byte: u32,
    /// Index into `TabularTemplate::digit_glyphs`, or `u8::MAX` for non-digit slots.
    pub(crate) digit_slot: u8,
}

pub(crate) struct TabularTemplate {
    /// Verified `'0'`-fill layout, shared as `node.text_layout = Some(TextLayout::Single(...))`.
    pub(crate) layout: Rc<BrokenParagraph>,
    pub(crate) block_min: f32,
    pub(crate) block_max: f32,
    pub(crate) faces: Vec<TabularFace>,
    pub(crate) slots: Vec<TabularSlot>,
    pub(crate) digit_glyphs: Vec<[u32; 10]>,
    pub(crate) digit_positions: Vec<u8>,
    bytes: usize,
}

impl TabularTemplate {
    fn instantiate(self: &Rc<Self>, text: &str) -> TabularGlyphs {
        let mut digits = [0u8; MAX_TABULAR_LEN];
        fill_digits(&mut digits, &self.digit_positions, text.as_bytes());
        TabularGlyphs { template: self.clone(), digits, value_id: next_value_id() }
    }
}

fn fill_digits(dst: &mut [u8; MAX_TABULAR_LEN], positions: &[u8], bytes: &[u8]) {
    for (slot, &pos) in positions.iter().enumerate() {
        dst[slot] = bytes[pos as usize] - b'0';
    }
}

/// Verified tabular-digit glyph substitution over a shared template layout.
#[doc(hidden)]
#[derive(Clone)]
pub struct TabularGlyphs {
    pub(crate) template: Rc<TabularTemplate>,
    pub(crate) digits: [u8; MAX_TABULAR_LEN],
    value_id: u64,
}

impl TabularGlyphs {
    /// Monotonic non-zero ID distinguishing this digit sequence from every other value sharing
    /// the same template layout, for folding into paint's copied-quad cache key.
    #[inline]
    pub fn value_id(&self) -> u64 {
        self.value_id
    }

    /// The shared template layout whose metrics and cluster positions match this value bit-for-bit.
    #[inline]
    pub fn layout(&self) -> &Rc<BrokenParagraph> {
        &self.template.layout
    }

    /// Updates `self` in place when the incoming value uses the same verified template, avoiding
    /// a fresh `Rc` allocation on every live tick.
    fn update_if_same_template(&mut self, template: &Rc<TabularTemplate>, bytes: &[u8]) -> bool {
        if !Rc::ptr_eq(&self.template, template) {
            return false;
        }
        fill_digits(&mut self.digits, &template.digit_positions, bytes);
        self.value_id = next_value_id();
        true
    }
}

enum EntryState {
    Observed {
        first_width_bits: u32,
        first_bytes: [u8; MAX_TABULAR_LEN],
        len: u8,
    },
    Verified(Rc<TabularTemplate>),
    Ineligible,
}

impl EntryState {
    fn bytes(&self) -> usize {
        match self {
            EntryState::Verified(t) => t.bytes,
            EntryState::Observed { .. } | EntryState::Ineligible => 0,
        }
    }
}

struct CacheEntry {
    state: EntryState,
    used: u64,
}

/// Bounded cache of tabular-digit templates, cleared on font/language changes (`drop_shaped`).
#[derive(Default)]
pub(crate) struct TabularCache {
    entries: HashMap<TabularKey, CacheEntry>,
    payload_bytes: usize,
    tick: u64,
    gauge: crate::layout::cache::CacheLease,
}

impl TabularCache {
    pub(crate) fn clear(&mut self) {
        self.release();
    }

    /// Drops every cached tabular-digit template and frees its map storage.
    pub(crate) fn release(&mut self) {
        self.entries = Default::default();
        self.payload_bytes = 0;
        self.gauge.set(0);
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn map_bytes(&self) -> usize {
        crate::layout::cache::hashbrown_map_bytes(
            self.entries.capacity(),
            size_of::<(TabularKey, CacheEntry)>(),
        )
    }

    pub(crate) fn bytes(&self) -> usize {
        self.payload_bytes.saturating_add(self.map_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes());
    }

    /// Evicts unheld templates (unless `keep_held` is true) and shrinks sparse map storage.
    pub(crate) fn trim(&mut self, keep_held: bool) {
        if !keep_held {
            self.entries.retain(|_, entry| match &entry.state {
                EntryState::Verified(tpl) => {
                    Rc::strong_count(tpl) > 1 || Rc::strong_count(&tpl.layout) > 1
                }
                EntryState::Observed { .. } | EntryState::Ineligible => false,
            });
            self.payload_bytes = self
                .entries
                .values()
                .fold(0usize, |acc, e| acc.saturating_add(e.state.bytes()));
        }
        if self.entries.is_empty() {
            self.entries = Default::default();
            self.payload_bytes = 0;
        } else {
            let floor = if keep_held { 16 } else { 8 };
            let len = self.entries.len();
            let target = len.saturating_add(len >> 2).max(floor);
            if self.entries.capacity() > crate::hash_usable_cap(target) {
                self.entries.shrink_to(target);
            }
        }
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    fn bump_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn insert(&mut self, key: TabularKey, state: EntryState) {
        let added = state.bytes();
        let tick = self.bump_tick();
        if let Some(old) = self.entries.insert(key, CacheEntry { state, used: tick }) {
            self.payload_bytes = self.payload_bytes.saturating_sub(old.state.bytes());
        }
        self.payload_bytes = self.payload_bytes.saturating_add(added);
        self.evict_if_over();
        self.sync_gauge();
    }

    fn evict_if_over(&mut self) {
        while self.entries.len() > MAX_TABULAR_TEMPLATES || self.bytes() > MAX_TABULAR_BYTES {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone()) else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.payload_bytes = self.payload_bytes.saturating_sub(removed.state.bytes());
            }
        }
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries = Default::default();
            self.payload_bytes = 0;
        }
    }
}

impl TextSystem {
    /// Shapes a single-line `LiveText` string, using a shaper-verified tabular-digit template
    /// when proven bit-identical to a full reshape. Returns the layout to store in
    /// `node.text_layout` and, on a verified hit, the `TabularGlyphs` for paint emission.
    #[doc(hidden)]
    pub fn layout_live_tabular(
        &mut self,
        text: &str,
        style: TextStyle,
        scale: f32,
    ) -> (Rc<BrokenParagraph>, Option<Rc<TabularGlyphs>>) {
        let mut slot = None;
        let layout = self.layout_live_tabular_into(text, style, scale, &mut slot);
        (layout, slot)
    }

    /// Like [`Self::layout_live_tabular`], updating `slot` in place when the previous value
    /// already holds a unique `Rc<TabularGlyphs>` on the same template so per-tick updates
    /// allocate nothing.
    #[doc(hidden)]
    pub fn layout_live_tabular_into(
        &mut self,
        text: &str,
        style: TextStyle,
        scale: f32,
        slot: &mut Option<Rc<TabularGlyphs>>,
    ) -> Rc<BrokenParagraph> {
        self.follow_full_faces();
        self.follow_global_epochs();
        self.follow_language();
        self.follow_family_features();
        if self.has_measurer() {
            *slot = None;
            return self.layout_live(text, style, scale);
        }
        let Some(key) = TabularKey::from_text(text, style, scale, self.font_state.family_features_hash) else {
            *slot = None;
            return self.layout_live(text, style, scale);
        };

        let tick = self.tabular.bump_tick();
        enum Action {
            First,
            SameAsFirst,
            WidthCheck { first_width_bits: u32 },
            Hit(Rc<TabularTemplate>),
            Skip,
        }
        let action = match self.tabular.entries.get_mut(&key) {
            None => Action::First,
            Some(entry) => {
                entry.used = tick;
                match &entry.state {
                    EntryState::Verified(tpl) => Action::Hit(tpl.clone()),
                    EntryState::Ineligible => Action::Skip,
                    EntryState::Observed { first_width_bits, first_bytes, len } => {
                        if text.as_bytes() == &first_bytes[..*len as usize] {
                            Action::SameAsFirst
                        } else {
                            Action::WidthCheck { first_width_bits: *first_width_bits }
                        }
                    }
                }
            }
        };

        match action {
            Action::Hit(tpl) => {
                let updated = slot
                    .as_mut()
                    .and_then(Rc::get_mut)
                    .is_some_and(|cur| cur.update_if_same_template(&tpl, text.as_bytes()));
                if !updated {
                    *slot = Some(Rc::new(tpl.instantiate(text)));
                }
                tpl.layout.clone()
            }
            Action::Skip | Action::SameAsFirst => {
                *slot = None;
                self.layout_live(text, style, scale)
            }
            Action::First => {
                *slot = None;
                let layout = self.layout_live(text, style, scale);
                let mut first_bytes = [0u8; MAX_TABULAR_LEN];
                let bytes = text.as_bytes();
                first_bytes[..bytes.len()].copy_from_slice(bytes);
                self.tabular.insert(
                    key,
                    EntryState::Observed {
                        first_width_bits: layout.full_width().to_bits(),
                        first_bytes,
                        len: bytes.len() as u8,
                    },
                );
                layout
            }
            Action::WidthCheck { first_width_bits } => {
                let layout = self.layout_live(text, style, scale);
                if layout.full_width().to_bits() != first_width_bits {
                    self.tabular.insert(key, EntryState::Ineligible);
                    *slot = None;
                    return layout;
                }
                match self.verify_tabular_mask(key.mask_bytes(), style, scale) {
                    Some(tpl) => {
                        self.tabular.insert(key, EntryState::Verified(tpl.clone()));
                        let tab = tpl.instantiate(text);
                        *slot = Some(Rc::new(tab));
                        tpl.layout.clone()
                    }
                    None => {
                        self.tabular.insert(key, EntryState::Ineligible);
                        *slot = None;
                        layout
                    }
                }
            }
        }
    }

    /// Shapes `text` for probing without polluting `self.layouts` or `self.shapes`.
    fn shape_probe(&mut self, text: &str, style: TextStyle, scale: f32) -> Rc<BrokenParagraph> {
        self.layout_keyed(
            None,
            text,
            &[],
            &[],
            0.0,
            &[],
            &[],
            &[],
            style,
            scale,
            None,
            Alignment::Start,
            false,
            false,
            Keep::Owned,
            BaseDirection::Auto,
        )
    }

    /// Proves tabular-digit invariance for `mask` in `style` at `scale` directly from Parley's
    /// output and the font's OpenType tables. Returns `None` on any discrepancy.
    fn verify_tabular_mask(
        &mut self,
        mask: &[u8],
        style: TextStyle,
        scale: f32,
    ) -> Option<Rc<TabularTemplate>> {
        let len = mask.len();
        let mut digit_positions = Vec::new();
        let mut byte_to_digit_slot = [u8::MAX; MAX_TABULAR_LEN];
        for (i, &b) in mask.iter().enumerate() {
            if b.is_ascii_digit() {
                byte_to_digit_slot[i] = digit_positions.len() as u8;
                digit_positions.push(i as u8);
            }
        }
        if digit_positions.is_empty() {
            return None;
        }

        // 1. Shape all 10 uniform fills ('0'..='9') and verify bit-identical geometry.
        let mut buf = [0u8; MAX_TABULAR_LEN];
        buf[..len].copy_from_slice(mask);

        let template_str = std::str::from_utf8(&buf[..len]).ok()?;
        let template_layout = self.shape_probe(template_str, style, scale);
        let base = extract_snapshot(&template_layout, len)?;

        let mut digit_glyphs = vec![[0u32; 10]; digit_positions.len()];
        for (ds, &pos) in digit_positions.iter().enumerate() {
            digit_glyphs[ds][0] = base.glyphs[pos as usize].id;
        }

        for d in 1..10u8 {
            let ch = b'0' + d;
            for &pos in &digit_positions {
                buf[pos as usize] = ch;
            }
            let s = std::str::from_utf8(&buf[..len]).ok()?;
            let laid = self.shape_probe(s, style, scale);
            let snap = extract_snapshot(&laid, len)?;
            if snap.full_width_bits != base.full_width_bits
                || snap.width_bits != base.width_bits
                || snap.height_bits != base.height_bits
                || snap.line_metrics != base.line_metrics
                || snap.runs != base.runs
                || snap.clusters != base.clusters
            {
                return None;
            }
            for ((&a, &b), &ds) in base.glyphs.iter().zip(&snap.glyphs).zip(&byte_to_digit_slot[..len]) {
                if a.face != b.face
                    || a.rel.to_bits() != b.rel.to_bits()
                    || a.x.to_bits() != b.x.to_bits()
                    || a.y.to_bits() != b.y.to_bits()
                    || a.advance.to_bits() != b.advance.to_bits()
                    || a.byte != b.byte
                {
                    return None;
                }
                if ds == u8::MAX {
                    if a.id != b.id {
                        return None;
                    }
                } else {
                    digit_glyphs[ds as usize][d as usize] = b.id;
                }
            }
        }

        // 2. If any two digit slots are adjacent, shape the 102-byte order-2 De Bruijn sequence
        // covering all 100 ordered digit pairs (a, b) strictly interior to prove zero digit-pair
        // kerning, ligatures, or pairwise GPOS adjustments.
        let has_adjacent_digits = digit_positions.windows(2).any(|w| w[1] == w[0] + 1);
        if has_adjacent_digits {
            let first_adj_pos = digit_positions.windows(2).find(|w| w[1] == w[0] + 1)?[0] as usize;
            let ref_ds = byte_to_digit_slot[first_adj_pos] as usize;
            let ref_g = base.glyphs[first_adj_pos];
            let ref_run = &base.runs[ref_g.face as usize];
            let ref_digits = digit_glyphs[ref_ds];

            for w in digit_positions.windows(2) {
                if w[1] != w[0] + 1 {
                    continue;
                }
                let (p0, p1) = (w[0] as usize, w[1] as usize);
                let (g0, g1) = (base.glyphs[p0], base.glyphs[p1]);
                let (ds0, ds1) = (byte_to_digit_slot[p0] as usize, byte_to_digit_slot[p1] as usize);
                if g0.face != ref_g.face
                    || g1.face != ref_g.face
                    || digit_glyphs[ds0] != ref_digits
                    || digit_glyphs[ds1] != ref_digits
                    || g0.advance.to_bits() != ref_g.advance.to_bits()
                    || g0.x.to_bits() != ref_g.x.to_bits()
                    || g0.y.to_bits() != ref_g.y.to_bits()
                    || g1.x.to_bits() != ref_g.x.to_bits()
                    || g1.y.to_bits() != ref_g.y.to_bits()
                {
                    return None;
                }
                if p1 + 1 < len && g1.advance.to_bits() != ref_g.advance.to_bits() {
                    return None;
                }
            }

            let db_layout = self.shape_probe(DE_BRUIJN_DIGITS, style, scale);
            let db = extract_snapshot(&db_layout, DE_BRUIJN_DIGITS.len())?;
            if db.runs.len() != 1 {
                return None;
            }
            let db_run = &db.runs[0];
            if db_run.font_id != ref_run.font_id
                || db_run.font_index != ref_run.font_index
                || db_run.font_size_bits != ref_run.font_size_bits
                || db_run.synthesis_skew_bits != ref_run.synthesis_skew_bits
                || db_run.synthesis_embolden != ref_run.synthesis_embolden
                || db_run.coords != ref_run.coords
                || db_run.brush != ref_run.brush
            {
                return None;
            }
            let db_bytes = DE_BRUIJN_DIGITS.as_bytes();
            let last_idx = db_bytes.len() - 1;
            for (k, &b) in db_bytes.iter().enumerate() {
                let d = (b - b'0') as usize;
                let g = db.glyphs[k];
                if g.id != ref_digits[d]
                    || g.x.to_bits() != ref_g.x.to_bits()
                    || g.y.to_bits() != ref_g.y.to_bits()
                {
                    return None;
                }
                // All 100 ordered pairs (a, b) occur strictly inside indices 0..last_idx.
                if k < last_idx && g.advance.to_bits() != ref_g.advance.to_bits() {
                    return None;
                }
            }
        }

        // 3. Fail-closed OpenType table check for every run that contains at least one digit slot.
        for (ri, run) in base.runs.iter().enumerate() {
            let range = run.text_start..run.text_end;
            if !range.clone().any(|p| byte_to_digit_slot[p] != u8::MAX) {
                continue;
            }
            let mut run_digit_gids = Vec::new();
            let mut run_fixed_gids = Vec::new();
            for p in range.clone() {
                let ds = byte_to_digit_slot[p];
                if ds != u8::MAX {
                    run_digit_gids.push(digit_glyphs[ds as usize]);
                } else {
                    run_fixed_gids.push((p - range.start, base.glyphs[p].id));
                }
            }
            let face = &base.faces[ri].face;
            let fam_feats = self.face_family_features(&face.font.data, face.font.index);
            if !tables::verify_run_tables(
                face.font.data.as_ref(),
                face.font.index,
                &mask[range],
                style,
                fam_feats.as_deref().unwrap_or(&[]),
                &run_digit_gids,
                &run_fixed_gids,
            ) {
                return None;
            }
        }

        let slots: Vec<TabularSlot> = base
            .glyphs
            .into_iter()
            .enumerate()
            .map(|(i, g)| TabularSlot {
                face: g.face,
                glyph_id: g.id,
                rel: g.rel,
                x: g.x,
                y: g.y,
                byte: g.byte,
                digit_slot: byte_to_digit_slot[i],
            })
            .collect();

        let coords_bytes: usize = base
            .faces
            .iter()
            .map(|f| f.coords.capacity().saturating_mul(size_of::<i16>()))
            .sum();
        let bytes = size_of::<TabularTemplate>()
            .saturating_add(crate::layout::cache::layout_heap_bytes(&template_layout))
            .saturating_add(base.faces.capacity().saturating_mul(size_of::<TabularFace>()))
            .saturating_add(coords_bytes)
            .saturating_add(slots.capacity().saturating_mul(size_of::<TabularSlot>()))
            .saturating_add(digit_glyphs.capacity().saturating_mul(size_of::<[u32; 10]>()))
            .saturating_add(digit_positions.capacity().saturating_mul(size_of::<u8>()));

        Some(Rc::new(TabularTemplate {
            layout: template_layout,
            block_min: base.block_min,
            block_max: base.block_max,
            faces: base.faces,
            slots,
            digit_glyphs,
            digit_positions,
            bytes,
        }))
    }

    #[doc(hidden)]
    pub fn tabular_template_count(&self) -> usize {
        self.tabular.len()
    }

    #[doc(hidden)]
    pub fn tabular_template_bytes(&self) -> usize {
        self.tabular.bytes()
    }
}
