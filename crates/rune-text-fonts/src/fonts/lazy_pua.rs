#![forbid(unsafe_code)]

//! Deferred zero-copy registration of static Private Use Area (PUA) fonts (such as Nerd Font
//! icon faces) on first shaped PUA codepoint (`U+E000..=U+F8FF`, `U+F0000..=U+FFFFD`, or
//! `U+100000..=U+10FFFD`).
//!
//! Apps that bundle one or more PUA icon fonts can register them via [`register_lazy_pua_fonts`]
//! (or `App::lazy_pua_fonts` / `FontConfig::lazy_pua_fonts`) instead of eagerly parsing them at
//! launch. Sessions that never shape a PUA codepoint pay zero font parsing, zero
//! `FontCollection` metadata, and zero heap copies; the first cold shaping pass that
//! observes a PUA codepoint materializes the deferred slices synchronously and additively via
//! zero-copy [`super::full_faces::add_static_font_additive_checked`] before running Parley, so
//! frame 1 renders the real icon with zero `.notdef` flash.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fonts::css::FontFamilyName;

use super::web_fallback::PLATFORM_FAMILY_NAME;
use super::FontState;
use rune_text_types::span::map::SpanMap;

/// Returns `true` when `ch` is a Unicode Private Use Area codepoint (`U+E000..=U+F8FF` BMP PUA,
/// `U+F0000..=U+FFFFD` Supplementary PUA-A, or `U+100000..=U+10FFFD` Supplementary PUA-B;
/// excludes the four plane-end noncharacters `U+FFFFE`, `U+FFFFF`, `U+10FFFE`, `U+10FFFF`).
#[inline]
pub fn is_pua(ch: char) -> bool {
    matches!(
        ch,
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}'
    )
}

/// Returns `true` when `text` contains any Private Use Area codepoint, skipping pure ASCII in
/// one branch.
#[inline]
pub fn contains_pua(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(is_pua)
}

/// Coalesced UTF-8 byte ranges of Private Use Area codepoints in `text`.
pub fn pua_ranges(text: &str) -> Vec<Range<usize>> {
    if text.is_ascii() {
        return Vec::new();
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (idx, ch) in text.char_indices() {
        if is_pua(ch) {
            let end = idx + ch.len_utf8();
            match ranges.last_mut() {
                Some(last) if last.end == idx => last.end = end,
                _ => ranges.push(idx..end),
            }
        }
    }
    ranges
}

#[inline]
fn slice_id(bytes: &'static [u8]) -> (usize, usize) {
    (bytes.as_ptr().addr(), bytes.len())
}

fn collect_new(
    slices: &[&'static [u8]],
    seen: &mut Vec<(usize, usize)>,
    pending: &mut Vec<&'static [u8]>,
) -> bool {
    let before = pending.len();
    for &bytes in slices {
        if bytes.is_empty() {
            continue;
        }
        let id = slice_id(bytes);
        if !seen.contains(&id) {
            seen.push(id);
            pending.push(bytes);
        }
    }
    pending.len() > before
}

/// Explicit lifecycle state of deferred Private Use Area (PUA) static font slices.
#[derive(Default)]
pub enum LazyPuaState {
    /// No lazy PUA fonts are registered.
    #[default]
    Idle,
    /// Deferred static font slices awaiting the first shaped PUA codepoint.
    Pending {
        pending: Vec<&'static [u8]>,
        seen: Vec<(usize, usize)>,
        families: Vec<String>,
        /// Lazily peeked lowercased `name`-table family names for `pending[..peeked_len]`.
        /// Populated only when an OS font lookup misses; dropped on exit from `Pending`.
        peeked_families: Vec<String>,
        peeked_len: usize,
    },
    /// Pending slices have been taken for synchronous materialization under the state lock.
    Materializing {
        seen: Vec<(usize, usize)>,
        families: Vec<String>,
    },
    /// All registered lazy PUA slices have been materialized into the font collection.
    Materialized {
        seen: Vec<(usize, usize)>,
        families: Vec<String>,
    },
}

/// Input events driving [`LazyPuaState`] transitions.
pub enum LazyPuaEvent<'a> {
    /// Register one or more deferred static font slices.
    Register(&'a [&'static [u8]]),
    /// Shaping observed a PUA codepoint and needs any pending slices materialized.
    PuaObserved,
    /// Materialization completed with the registered family names.
    Materialized(Vec<String>),
}

/// Pure effects emitted by [`step`] for the caller to execute.
#[derive(Debug, PartialEq, Eq)]
pub enum LazyPuaEffect {
    None,
    UpdateMirrors {
        pending: bool,
        has_families: bool,
        bump_reg_epoch: bool,
    },
    Materialize(Vec<&'static [u8]>),
}

/// Pure transition function for [`LazyPuaState`].
pub fn step(state: &mut LazyPuaState, event: LazyPuaEvent<'_>) -> LazyPuaEffect {
    match event {
        LazyPuaEvent::Register(slices) => match state {
            LazyPuaState::Idle => {
                let mut seen = Vec::new();
                let mut pending = Vec::new();
                if !collect_new(slices, &mut seen, &mut pending) {
                    return LazyPuaEffect::None;
                }
                *state = LazyPuaState::Pending {
                    pending,
                    seen,
                    families: Vec::new(),
                    peeked_families: Vec::new(),
                    peeked_len: 0,
                };
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families: false,
                    bump_reg_epoch: true,
                }
            }
            LazyPuaState::Pending { pending, seen, families, .. } => {
                if !collect_new(slices, seen, pending) {
                    return LazyPuaEffect::None;
                }
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families: !families.is_empty(),
                    bump_reg_epoch: true,
                }
            }
            LazyPuaState::Materializing { seen, families }
            | LazyPuaState::Materialized { seen, families } => {
                let mut pending = Vec::new();
                if !collect_new(slices, seen, &mut pending) {
                    return LazyPuaEffect::None;
                }
                let seen = std::mem::take(seen);
                let families = std::mem::take(families);
                let has_families = !families.is_empty();
                *state = LazyPuaState::Pending {
                    pending,
                    seen,
                    families,
                    peeked_families: Vec::new(),
                    peeked_len: 0,
                };
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families,
                    bump_reg_epoch: true,
                }
            }
        },
        LazyPuaEvent::PuaObserved => match state {
            LazyPuaState::Pending { pending, seen, families, .. } => {
                let slices = std::mem::take(pending);
                let seen = std::mem::take(seen);
                let families = std::mem::take(families);
                *state = LazyPuaState::Materializing { seen, families };
                LazyPuaEffect::Materialize(slices)
            }
            LazyPuaState::Idle
            | LazyPuaState::Materializing { .. }
            | LazyPuaState::Materialized { .. } => LazyPuaEffect::None,
        },
        LazyPuaEvent::Materialized(added_families) => match state {
            LazyPuaState::Materializing { seen, families } => {
                for name in added_families {
                    if !families.contains(&name) {
                        families.push(name);
                    }
                }
                let seen = std::mem::take(seen);
                let families = std::mem::take(families);
                let has_families = !families.is_empty();
                *state = LazyPuaState::Materialized { seen, families };
                LazyPuaEffect::UpdateMirrors {
                    pending: false,
                    has_families,
                    bump_reg_epoch: false,
                }
            }
            LazyPuaState::Pending { families, .. } => {
                for name in added_families {
                    if !families.contains(&name) {
                        families.push(name);
                    }
                }
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families: !families.is_empty(),
                    bump_reg_epoch: false,
                }
            }
            LazyPuaState::Idle | LazyPuaState::Materialized { .. } => LazyPuaEffect::None,
        },
    }
}

impl LazyPuaState {
    #[inline]
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    #[inline]
    pub fn has_families(&self) -> bool {
        !self.families().is_empty()
    }

    #[inline]
    pub fn families(&self) -> &[String] {
        match self {
            Self::Idle => &[],
            Self::Pending { families, .. }
            | Self::Materializing { families, .. }
            | Self::Materialized { families, .. } => families,
        }
    }

    /// Returns `true` when any pending unmaterialized slice declares `lower` (already Unicode-
    /// lowercased) as a canonical or `FamilyAliases`-visible family name in its SFNT `name` table.
    ///
    /// Peeks each pending slice at most once on demand, reading only its header, table directory,
    /// and `name` table without hashing or materializing it.
    pub fn matches_pending_family(&mut self, lower: &str) -> bool {
        let Self::Pending { pending, peeked_families, peeked_len, .. } = self else {
            return false;
        };
        if *peeked_len < pending.len() {
            for &slice in &pending[*peeked_len..] {
                for name in super::collection::scan::peek_family_names(slice) {
                    if !peeked_families.contains(&name) {
                        peeked_families.push(name);
                    }
                }
            }
            *peeked_len = pending.len();
        }
        peeked_families.iter().any(|existing| existing.as_str() == lower)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn pending_len(&self) -> usize {
        match self {
            Self::Pending { pending, .. } => pending.len(),
            Self::Idle | Self::Materializing { .. } | Self::Materialized { .. } => 0,
        }
    }

    #[cfg(test)]
    pub fn peeked_len(&self) -> usize {
        match self {
            Self::Pending { peeked_len, .. } => *peeked_len,
            Self::Idle | Self::Materializing { .. } | Self::Materialized { .. } => 0,
        }
    }
}

struct GlobalLazyPua {
    state: LazyPuaState,
    /// Lowercased non-canonical `name`-table aliases (e.g. WWS ID 21 and localized names) for
    /// global slices that materialized successfully, so sibling `FontState`s still behind
    /// `full_faces` skip OS lookups for aliases before `follow_full_faces` runs. Stays empty
    /// (zero heap allocation) when materialized fonts declare only their canonical family name.
    materialized_aliases: Vec<String>,
}

impl GlobalLazyPua {
    const fn new() -> Self {
        Self {
            state: LazyPuaState::Idle,
            materialized_aliases: Vec::new(),
        }
    }

    fn record_materialized_aliases(&mut self, slice: &[u8], canonical: &[String]) {
        let families = self.state.families();
        for alias in super::collection::scan::peek_family_names(slice) {
            let known = canonical.iter().chain(families.iter()).any(|fam| {
                super::aliases::with_lowercase(fam, |fam_lower| fam_lower == alias.as_str())
            });
            if !known && !self.materialized_aliases.contains(&alias) {
                self.materialized_aliases.push(alias);
            }
        }
    }

    fn matches_materialized_family(&self, lower: &str) -> bool {
        self.state
            .families()
            .iter()
            .any(|fam| super::aliases::with_lowercase(fam, |fam_lower| fam_lower == lower))
            || self.materialized_aliases.iter().any(|alias| alias.as_str() == lower)
    }
}

static GLOBAL: Mutex<GlobalLazyPua> = Mutex::new(GlobalLazyPua::new());
/// Lock-free mirror of `GLOBAL.is_pending()` updated strictly from [`step`] transitions.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of `GLOBAL.has_families()` updated strictly from [`step`] transitions.
static HAS_FAMILIES: AtomicBool = AtomicBool::new(false);
/// Monotonic counter incremented whenever [`register_lazy_pua_fonts`] adds at least one new slice.
static REG_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Monotonic counter incremented whenever [`materialize_global`] registers new lazy PUA families.
static MATERIALIZED_EPOCH: AtomicU64 = AtomicU64::new(0);

fn apply_global_mirrors(pending: bool, has_families: bool, bump_reg_epoch: bool) {
    // Publish `HAS_FAMILIES` BEFORE clearing `PENDING`, and publish `PENDING` BEFORE advancing
    // `REG_EPOCH`, so Acquire readers observing `PENDING == false` always observe the published
    // `HAS_FAMILIES` and Acquire readers observing a new `REG_EPOCH` always observe `PENDING`.
    HAS_FAMILIES.store(has_families, Ordering::Release);
    PENDING.store(pending, Ordering::Release);
    if bump_reg_epoch {
        REG_EPOCH.fetch_add(1, Ordering::Release);
        super::families::bump_global_font_epoch();
    }
}

/// Defers static embedded Private Use Area (PUA) font slices (such as Nerd Font icon faces)
/// until text shaping first encounters a PUA codepoint (`U+E000..=U+F8FF`, `U+F0000..=U+FFFFD`,
/// or `U+100000..=U+10FFFD`).
///
/// Deferred slices remain unparsed and unloaded (zero heap copy, zero collection metadata) while
/// text contains only non-PUA codepoints (ASCII, Latin, CJK, emoji, symbols). An OS family lookup
/// miss (`load_installed`) may lazily peek only each pending slice's SFNT `name` table (without
/// hashing, copying, or registering it) to skip OS font catalog queries for bundled deferred fonts.
/// When shaping first encounters a PUA codepoint, all pending slices are registered synchronously
/// and additively via zero-copy static blobs and applied before Parley runs so frame 1 renders
/// with zero `.notdef` flash.
///
/// Duplicate slices (matching pointer and length) and empty slices are ignored.
pub fn register_lazy_pua_fonts(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        return;
    }
    let mut global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    if let LazyPuaEffect::UpdateMirrors { pending, has_families, bump_reg_epoch } =
        step(&mut global.state, LazyPuaEvent::Register(fonts))
    {
        apply_global_mirrors(pending, has_families, bump_reg_epoch);
    }
}

#[inline]
pub fn has_pending() -> bool {
    PENDING.load(Ordering::Acquire)
}

#[inline]
pub fn has_families() -> bool {
    HAS_FAMILIES.load(Ordering::Acquire)
}

#[inline]
pub fn reg_epoch() -> u64 {
    REG_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub fn materialized_epoch() -> u64 {
    MATERIALIZED_EPOCH.load(Ordering::Acquire)
}

/// Materializes all pending global lazy PUA font slices additively via zero-copy
/// `add_static_font_additive_checked`. Holds `GLOBAL` across registration (strict lock order
/// `GLOBAL -> ARRIVED`) so concurrent callers wait until every face is registered before shaping.
pub fn materialize_global() {
    if !has_pending() {
        return;
    }
    let mut global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let LazyPuaEffect::Materialize(slices) = step(&mut global.state, LazyPuaEvent::PuaObserved)
    else {
        return;
    };
    let mut collected = Vec::new();
    for slice in slices {
        let (names, _) = super::full_faces::add_static_font_additive_checked(slice);
        if names.is_empty() {
            continue;
        }
        global.record_materialized_aliases(slice, &names);
        for name in names {
            if !collected.contains(&name) {
                collected.push(name);
            }
        }
    }
    let added_any = !collected.is_empty();
    if let LazyPuaEffect::UpdateMirrors { pending, has_families, bump_reg_epoch } =
        step(&mut global.state, LazyPuaEvent::Materialized(collected))
    {
        if added_any {
            MATERIALIZED_EPOCH.fetch_add(1, Ordering::Release);
        }
        apply_global_mirrors(pending, has_families, bump_reg_epoch);
    }
}

pub fn materialized_families() -> Vec<String> {
    if !has_families() {
        return Vec::new();
    }
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner()).state.families().to_vec()
}

/// Appends materialized `pua_families` after `base`, inserting immediately before any trailing
/// `"Rune Platform"` (`wasm32`) sentinel and skipping families already present in `base`
/// (case-insensitively) so web builds reach the PUA font instead of being shadowed by the
/// browser fallback sentinel.
pub fn append_pua<'a>(
    base: &[FontFamilyName<'static>],
    pua_families: &'a [String],
) -> Vec<FontFamilyName<'a>> {
    let split = base
        .iter()
        .rposition(|f| {
            !matches!(f, FontFamilyName::Named(name) if name.eq_ignore_ascii_case(PLATFORM_FAMILY_NAME))
        })
        .map_or(0, |last| last + 1);
    let mut out: Vec<FontFamilyName<'a>> = Vec::with_capacity(base.len() + pua_families.len());
    for family in &base[..split] {
        out.push(family.clone());
    }
    for name in pua_families {
        let already_in_base = base[..split].iter().any(|f| {
            matches!(f, FontFamilyName::Named(existing) if existing.eq_ignore_ascii_case(name))
        });
        if !already_in_base {
            out.push(FontFamilyName::named(name.as_str()));
        }
    }
    for trailing in &base[split..] {
        out.push(trailing.clone());
    }
    out
}

/// Builds deduplicated fallback family stacks appending materialized lazy PUA families after each
/// sub-range's own stack (splitting coalesced PUA ranges across `span_families` and `mono_spans`
/// boundaries and using last-pushed precedence for overlapping `span_families`).
pub fn build_pua_stacks<'a, S: AsRef<[FontFamilyName<'static>]>>(
    ranges: &[Range<usize>],
    pua_families: &'a [String],
    sans: &[FontFamilyName<'static>],
    mono: &[FontFamilyName<'static>],
    has_mono_span: bool,
    mono_spans: &SpanMap<()>,
    span_families: &[(Range<usize>, S)],
) -> (Vec<Vec<FontFamilyName<'a>>>, Vec<(Range<usize>, usize)>) {
    if ranges.is_empty() || pua_families.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let check_mono = has_mono_span && !mono_spans.is_empty();
    let check_spans = !span_families.is_empty();
    let mut stacks: Vec<Vec<FontFamilyName<'a>>> = Vec::new();
    let mut routed: Vec<(Range<usize>, usize)> = Vec::with_capacity(ranges.len());
    let mut sans_idx: Option<usize> = None;
    let mut mono_idx: Option<usize> = None;
    let mut splits: Vec<usize> = Vec::new();

    let mut push_sub = |sub: Range<usize>| {
        let stack_idx = if check_spans
            && let Some((_, span_stack)) = span_families
                .iter()
                .rfind(|(r, _)| r.start <= sub.start && sub.end <= r.end)
        {
            let idx = stacks.len();
            stacks.push(append_pua(span_stack.as_ref(), pua_families));
            idx
        } else if check_mono && mono_spans.get(sub.start).is_some() {
            *mono_idx.get_or_insert_with(|| {
                let idx = stacks.len();
                stacks.push(append_pua(mono, pua_families));
                idx
            })
        } else {
            *sans_idx.get_or_insert_with(|| {
                let idx = stacks.len();
                stacks.push(append_pua(sans, pua_families));
                idx
            })
        };
        routed.push((sub, stack_idx));
    };

    for range in ranges {
        if !check_mono && !check_spans {
            push_sub(range.clone());
            continue;
        }
        splits.clear();
        if check_spans {
            for (r, _) in span_families {
                if r.start < range.end && range.start < r.end {
                    if r.start > range.start {
                        splits.push(r.start);
                    }
                    if r.end < range.end {
                        splits.push(r.end);
                    }
                }
            }
        }
        if check_mono {
            mono_spans.for_each_in(range.clone(), |sub, _| {
                if sub.start > range.start {
                    splits.push(sub.start);
                }
                if sub.end < range.end {
                    splits.push(sub.end);
                }
            });
        }
        if splits.is_empty() {
            push_sub(range.clone());
            continue;
        }
        rune_core::sort::sort_usize(&mut splits);
        splits.dedup();
        let mut pos = range.start;
        for &cut in &splits {
            if cut > pos {
                push_sub(pos..cut);
                pos = cut;
            }
        }
        if pos < range.end {
            push_sub(pos..range.end);
        }
    }
    (stacks, routed)
}

impl FontState {
    /// Whether a new global lazy PUA font batch was registered since this `TextSystem` last
    /// synchronized its registration epoch.
    #[inline]
    pub fn lazy_pua_behind(&self) -> bool {
        !self.isolated && reg_epoch() != self.lazy_pua_reg_epoch
    }

    /// Synchronizes late `register_lazy_pua_fonts` calls with a single atomic load; drops shaped
    /// caches only when an earlier layout in this epoch had `.notdef` glyphs so PUA-free sessions
    /// keep all cached layouts and memos warm.
    pub fn follow_lazy_pua_registration(&mut self) -> bool {
        if self.isolated {
            return false;
        }
        let epoch = reg_epoch();
        if epoch == self.lazy_pua_reg_epoch {
            return false;
        }
        self.lazy_pua_reg_epoch = epoch;
        if self.has_unresolved_fallback {
            self.drop_shaped();
            return true;
        }
        false
    }

    /// Materializes and adopts any pending lazy PUA fonts when `text` contains a PUA codepoint,
    /// before Parley shapes a cold run so frame 1 renders without `.notdef`. Checks feature state
    /// before scanning `text` so opt-out apps pay zero text scans.
    pub fn ensure_lazy_pua_fonts(&mut self, slot: (&str, &str), text: &str) {
        if self.isolated {
            let needs = self.local_lazy_pua.as_deref().is_some_and(LazyPuaState::is_pending);
            if !needs || !contains_pua(text) {
                return;
            }
            let slices = {
                let Some(local) = self.local_lazy_pua.as_deref_mut() else {
                    return;
                };
                match step(local, LazyPuaEvent::PuaObserved) {
                    LazyPuaEffect::Materialize(slices) => slices,
                    _ => return,
                }
            };
            let mut names = Vec::new();
            for slice in slices {
                for name in self.add_static_font_bytes(slot, slice) {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            if let Some(local) = self.local_lazy_pua.as_deref_mut() {
                let _effect = step(local, LazyPuaEvent::Materialized(names));
            }
            return;
        }
        let pending = has_pending();
        let behind = self.full_faces_behind();
        if !pending && !(behind && has_families()) {
            return;
        }
        if !contains_pua(text) {
            return;
        }
        if pending {
            materialize_global();
        }
        if self.full_faces_behind() {
            self.follow_full_faces(slot);
        }
    }

    /// Materialized lazy PUA family names currently active on this `TextSystem` (empty with zero
    /// allocations when none have materialized yet).
    pub fn active_lazy_pua_families(&self) -> Vec<String> {
        if self.isolated {
            self.local_lazy_pua
                .as_deref()
                .map(|s| s.families().to_vec())
                .unwrap_or_default()
        } else if has_families() {
            materialized_families()
        } else {
            Vec::new()
        }
    }

    /// Returns PUA byte ranges in `text` alongside materialized lazy PUA family names active on
    /// this `TextSystem` (checks feature state first so opt-out apps pay zero text scans).
    pub fn lazy_pua_families_for(&self, text: &str) -> (Vec<Range<usize>>, Vec<String>) {
        let has_any = if self.isolated {
            self.local_lazy_pua.as_deref().is_some_and(LazyPuaState::has_families)
        } else {
            has_families()
        };
        if !has_any || text.is_ascii() {
            return (Vec::new(), Vec::new());
        }
        let ranges = pua_ranges(text);
        if ranges.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let families = if self.isolated {
            self.local_lazy_pua
                .as_deref()
                .map(|s| s.families().to_vec())
                .unwrap_or_default()
        } else {
            materialized_families()
        };
        (ranges, families)
    }

    /// Returns `true` when `lower` (already Unicode-lowercased) matches a family declared by a
    /// pending deferred lazy PUA slice — or a freshly materialized global lazy PUA family not yet
    /// adopted into this `FontState` — so `load_installed` can skip an OS font catalog lookup.
    pub fn matches_deferred_lazy_pua_family(&mut self, lower: &str) -> bool {
        if self.isolated {
            return self
                .local_lazy_pua
                .as_deref_mut()
                .is_some_and(|local| local.matches_pending_family(lower));
        }
        let pending = has_pending();
        let behind_materialized = self.full_faces_behind() && has_families();
        if !pending && !behind_materialized {
            return false;
        }
        let mut global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        if global.state.matches_pending_family(lower) {
            return true;
        }
        self.full_faces_behind() && global.matches_materialized_family(lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type NameEntry<'a> = (u16, u16, u16, u16, &'a str);

    const PLEX_MONO: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
    const INTER_SEMIBOLD: &[u8] = include_bytes!("../../assets/Inter-SemiBold.ttf");

    fn build_name_table(entries: &[NameEntry<'_>]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut records = Vec::with_capacity(entries.len());
        for &(platform, encoding, lang, name_id, value) in entries {
            let offset = strings.len() as u16;
            for unit in value.encode_utf16() {
                strings.extend_from_slice(&unit.to_be_bytes());
            }
            let len = (strings.len() as u16) - offset;
            records.push((platform, encoding, lang, name_id, len, offset));
        }
        let storage_off = (6 + records.len() * 12) as u16;
        let mut table = Vec::with_capacity(usize::from(storage_off) + strings.len());
        table.extend_from_slice(&0u16.to_be_bytes());
        table.extend_from_slice(&(records.len() as u16).to_be_bytes());
        table.extend_from_slice(&storage_off.to_be_bytes());
        for (platform, encoding, lang, name_id, len, offset) in records {
            table.extend_from_slice(&platform.to_be_bytes());
            table.extend_from_slice(&encoding.to_be_bytes());
            table.extend_from_slice(&lang.to_be_bytes());
            table.extend_from_slice(&name_id.to_be_bytes());
            table.extend_from_slice(&len.to_be_bytes());
            table.extend_from_slice(&offset.to_be_bytes());
        }
        table.extend_from_slice(&strings);
        table
    }

    fn push_single_table_sfnt_header(out: &mut Vec<u8>, name_offset: u32, name_len: u32) {
        out.extend_from_slice(&[0, 1, 0, 0]);
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&16u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(b"name");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&name_offset.to_be_bytes());
        out.extend_from_slice(&name_len.to_be_bytes());
    }

    fn build_name_only_sfnt(entries: &[NameEntry<'_>]) -> Vec<u8> {
        let name = build_name_table(entries);
        let mut out = Vec::with_capacity(28 + name.len() + 3);
        push_single_table_sfnt_header(&mut out, 28, name.len() as u32);
        out.extend_from_slice(&name);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    fn build_name_only_ttc(faces: &[&[NameEntry<'_>]]) -> Vec<u8> {
        let tables: Vec<Vec<u8>> = faces.iter().map(|e| build_name_table(e)).collect();
        let headers_start = 12 + faces.len() * 4;
        let data_start = headers_start + faces.len() * 28;
        let mut out = Vec::new();
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
        for i in 0..faces.len() {
            out.extend_from_slice(&((headers_start + i * 28) as u32).to_be_bytes());
        }
        let mut off = data_start;
        for table in &tables {
            push_single_table_sfnt_header(&mut out, off as u32, table.len() as u32);
            off += (table.len() + 3) & !3;
        }
        for table in tables {
            out.extend_from_slice(&table);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn peek_family_names_reads_name_table_for_sfnt_ttc_and_ignores_non_sfnt() {
        let peek = crate::fonts::collection::scan::peek_family_names;
        assert_eq!(peek(PLEX_MONO), vec!["ibm plex mono"]);
        assert_eq!(peek(INTER_SEMIBOLD), vec!["inter"]);

        let legacy = build_name_only_sfnt(&[(3, 1, 0x0409, 1, "Legacy Icons")]);
        assert_eq!(peek(&legacy), vec!["legacy icons"]);

        let localized = build_name_only_sfnt(&[
            (3, 1, 0x0409, 16, "OpenMono Icons"),
            (3, 1, 0x0409, 21, "OpenMono Icons WWS"),
            (3, 1, 0x0409, 1, "OpenMono Icons"),
            (3, 1, 0x0804, 1, "\u{5F00}\u{6E90}\u{7B49}\u{5BBD}\u{56FE}\u{6807}"),
        ]);
        assert_eq!(
            peek(&localized),
            vec![
                "openmono icons",
                "openmono icons wws",
                "\u{5F00}\u{6E90}\u{7B49}\u{5BBD}\u{56FE}\u{6807}",
            ],
        );

        let suffixed = build_name_only_sfnt(&[
            (3, 1, 0x0409, 16, "Mono Icons"),
            (3, 1, 0x0409, 1, "Mono Icons Bold"),
        ]);
        assert_eq!(peek(&suffixed), vec!["mono icons"]);

        let ttc = build_name_only_ttc(&[
            &[(3, 1, 0x0409, 16, "Pack One"), (3, 1, 0x0409, 1, "Pack One")],
            &[(3, 1, 0x0409, 1, "Pack Two")],
        ]);
        assert_eq!(peek(&ttc), vec!["pack one", "pack two"]);

        assert!(peek(&[]).is_empty());
        assert!(peek(&[0, 1, 0, 0]).is_empty());
        assert!(peek(b"wOF2\x00\x01\x00\x00\x00\x00\x00\x20").is_empty());
    }

    #[test]
    fn pending_family_peek_is_lazy_incremental_and_cleared_on_materialize() {
        let minimal: &'static [u8] = Box::leak(
            build_name_only_sfnt(&[(3, 1, 0x0409, 16, "Header Only Icons")]).into_boxed_slice(),
        );
        let mut state = LazyPuaState::default();
        assert!(!state.matches_pending_family("header only icons"));

        let _ = step(&mut state, LazyPuaEvent::Register(&[minimal]));
        assert!(state.is_pending());
        assert_eq!(state.pending_len(), 1);
        assert_eq!(state.peeked_len(), 0, "register must not touch pending font bytes");

        assert!(state.matches_pending_family("header only icons"));
        assert!(!state.matches_pending_family("unrelated family"));
        assert!(state.is_pending(), "peeking must not materialize pending slices");
        assert_eq!(state.peeked_len(), 1);

        let _ = step(&mut state, LazyPuaEvent::Register(&[minimal, PLEX_MONO]));
        assert_eq!(state.pending_len(), 2);
        assert_eq!(state.peeked_len(), 1);
        assert!(state.matches_pending_family("ibm plex mono"));
        assert!(state.matches_pending_family("header only icons"));
        assert_eq!(state.peeked_len(), 2);

        assert!(matches!(
            step(&mut state, LazyPuaEvent::PuaObserved),
            LazyPuaEffect::Materialize(_),
        ));
        assert_eq!(state.peeked_len(), 0);
        assert!(!state.matches_pending_family("header only icons"));

        let _ = step(&mut state, LazyPuaEvent::Materialized(vec!["IBM Plex Mono".to_owned()]));
        assert_eq!(state.peeked_len(), 0);
        assert!(!state.matches_pending_family("ibm plex mono"));
    }

    #[test]
    fn load_installed_skips_deferred_lazy_pua_family_without_poisoning_or_skipping_others() {
        let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
        if !crate::fonts::system_fonts::system_fonts_enabled() {
            return;
        }
        const LIST: &str = "ibm plex mono, RuneMissingLazyPuaProbe";
        let mut fs = FontState::empty();
        fs.isolated = true;
        let mut state = LazyPuaState::Idle;
        let _ = step(&mut state, LazyPuaEvent::Register(&[PLEX_MONO]));
        fs.local_lazy_pua = Some(Box::new(state));
        assert_eq!(fs.local_lazy_pua.as_deref().unwrap().peeked_len(), 0);

        fs.load_installed(("Inter", "Inter"), LIST);
        assert!(
            !fs.installed.contains("ibm plex mono"),
            "deferred lazy PUA family must skip OS lookup case-insensitively",
        );
        assert!(
            fs.installed.contains("runemissinglazypuaprobe"),
            "unrelated missing family must still run OS lookup",
        );
        assert!(
            !fs.installed_lists.contains(LIST),
            "list containing a skipped deferred family must not be cached in installed_lists",
        );
        assert!(
            fs.fonts.family_id("IBM Plex Mono").is_none(),
            "skipping OS lookup must not materialize the deferred font",
        );
        assert!(fs.local_lazy_pua.as_deref().is_some_and(LazyPuaState::is_pending));
        assert_eq!(fs.local_lazy_pua.as_deref().unwrap().peeked_len(), 1);
        assert_eq!(fs.installed_list_parses, 1);

        // Repeating the list while still pending re-checks without re-peeking or querying OS.
        fs.load_installed(("Inter", "Inter"), LIST);
        assert_eq!(fs.installed_list_parses, 2);
        assert!(!fs.installed.contains("ibm plex mono"));
        assert!(!fs.installed_lists.contains(LIST));
        assert!(fs.fonts.family_id("IBM Plex Mono").is_none());

        fs.ensure_lazy_pua_fonts(("Inter", "Inter"), "plain ascii");
        assert!(fs.fonts.family_id("IBM Plex Mono").is_none());
        fs.ensure_lazy_pua_fonts(("Inter", "Inter"), "\u{E0A0}");
        let id = fs.fonts.family_id("IBM Plex Mono").expect("deferred font must materialize");
        assert!(!fs.local_lazy_pua.as_deref().unwrap().is_pending());
        assert_eq!(fs.local_lazy_pua.as_deref().unwrap().peeked_len(), 0);
        assert!(!fs.matches_deferred_lazy_pua_family("ibm plex mono"));

        // Repeating the exact original list after materialization resolves and caches it cleanly.
        fs.load_installed(("Inter", "Inter"), LIST);
        assert_eq!(fs.family_aliases.resolve_id(&fs.fonts, "ibm plex mono"), Some(id));
        assert!(!fs.installed.contains("ibm plex mono"));
        assert!(fs.installed_lists.contains(LIST));
        let parses_after = fs.installed_list_parses;
        fs.load_installed(("Inter", "Inter"), LIST);
        assert_eq!(fs.installed_list_parses, parses_after);
    }

    #[test]
    fn load_installed_falls_back_when_deferred_lazy_pua_fails_to_materialize() {
        let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
        if !crate::fonts::system_fonts::system_fonts_enabled() {
            return;
        }
        const LIST: &str = "runebrokenlazypuaicons, RuneMissingLazyPuaProbeBroken";
        let broken: &'static [u8] = Box::leak(
            build_name_only_sfnt(&[(3, 1, 0x0409, 16, "RuneBrokenLazyPuaIcons")])
                .into_boxed_slice(),
        );
        let mut fs = FontState::empty();
        fs.isolated = true;
        let mut state = LazyPuaState::Idle;
        let _ = step(&mut state, LazyPuaEvent::Register(&[broken]));
        fs.local_lazy_pua = Some(Box::new(state));

        fs.load_installed(("Inter", "Inter"), LIST);
        assert!(!fs.installed.contains("runebrokenlazypuaicons"));
        assert!(fs.installed.contains("runemissinglazypuaprobebroken"));
        assert!(!fs.installed_lists.contains(LIST));

        // Missing `cmap` causes materialization to register zero families.
        fs.ensure_lazy_pua_fonts(("Inter", "Inter"), "\u{E0A0}");
        assert!(!fs.local_lazy_pua.as_deref().unwrap().is_pending());
        assert!(fs.fonts.family_id("RuneBrokenLazyPuaIcons").is_none());
        assert!(!fs.matches_deferred_lazy_pua_family("runebrokenlazypuaicons"));

        // Repeating the identical list must not be poisoned and now queries the OS catalog.
        fs.load_installed(("Inter", "Inter"), LIST);
        assert!(fs.installed.contains("runebrokenlazypuaicons"));
        assert!(fs.installed_lists.contains(LIST));
    }

    #[test]
    fn global_materialized_aliases_match_wws_and_localized_names_without_extra_alloc() {
        let mut global = GlobalLazyPua::new();
        let _ = step(&mut global.state, LazyPuaEvent::Register(&[PLEX_MONO]));
        let _ = step(&mut global.state, LazyPuaEvent::PuaObserved);
        global.record_materialized_aliases(PLEX_MONO, &["IBM Plex Mono".to_owned()]);
        let _ = step(&mut global.state, LazyPuaEvent::Materialized(vec!["IBM Plex Mono".to_owned()]));
        assert!(global.materialized_aliases.is_empty());
        assert!(global.matches_materialized_family("ibm plex mono"));
        assert!(!global.matches_materialized_family("unrelated family"));

        let aliased: &'static [u8] = Box::leak(
            build_name_only_sfnt(&[
                (3, 1, 0x0409, 16, "OpenMono Icons"),
                (3, 1, 0x0409, 21, "OpenMono Icons WWS"),
                (3, 1, 0x0409, 1, "OpenMono Icons"),
                (3, 1, 0x0804, 1, "\u{5F00}\u{6E90}\u{7B49}\u{5BBD}\u{56FE}\u{6807}"),
            ])
            .into_boxed_slice(),
        );
        let _ = step(&mut global.state, LazyPuaEvent::Register(&[aliased]));
        assert_eq!(global.state.peeked_len(), 0);
        let _ = step(&mut global.state, LazyPuaEvent::PuaObserved);
        global.record_materialized_aliases(aliased, &["OpenMono Icons".to_owned()]);
        let _ = step(&mut global.state, LazyPuaEvent::Materialized(vec!["OpenMono Icons".to_owned()]));
        assert_eq!(
            global.materialized_aliases,
            vec!["openmono icons wws", "\u{5F00}\u{6E90}\u{7B49}\u{5BBD}\u{56FE}\u{6807}"],
        );
        assert!(global.matches_materialized_family("openmono icons"));
        assert!(global.matches_materialized_family("openmono icons wws"));
        assert!(global.matches_materialized_family("\u{5F00}\u{6E90}\u{7B49}\u{5BBD}\u{56FE}\u{6807}"));
        assert!(!global.matches_materialized_family("runebrokenlazypuaicons"));
    }
}
