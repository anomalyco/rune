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
pub(crate) fn is_pua(ch: char) -> bool {
    matches!(
        ch,
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}'
    )
}

/// Returns `true` when `text` contains any Private Use Area codepoint, skipping pure ASCII in
/// one branch.
#[inline]
pub(crate) fn contains_pua(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(is_pua)
}

/// Coalesced UTF-8 byte ranges of Private Use Area codepoints in `text`.
pub(crate) fn pua_ranges(text: &str) -> Vec<Range<usize>> {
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
pub(crate) enum LazyPuaState {
    /// No lazy PUA fonts are registered.
    #[default]
    Idle,
    /// Deferred static font slices awaiting the first shaped PUA codepoint.
    Pending {
        pending: Vec<&'static [u8]>,
        seen: Vec<(usize, usize)>,
        families: Vec<String>,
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
pub(crate) enum LazyPuaEvent<'a> {
    /// Register one or more deferred static font slices.
    Register(&'a [&'static [u8]]),
    /// Shaping observed a PUA codepoint and needs any pending slices materialized.
    PuaObserved,
    /// Materialization completed with the registered family names.
    Materialized(Vec<String>),
}

/// Pure effects emitted by [`step`] for the caller to execute.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LazyPuaEffect {
    None,
    UpdateMirrors {
        pending: bool,
        has_families: bool,
        bump_reg_epoch: bool,
    },
    Materialize(Vec<&'static [u8]>),
}

/// Pure transition function for [`LazyPuaState`].
pub(crate) fn step(state: &mut LazyPuaState, event: LazyPuaEvent<'_>) -> LazyPuaEffect {
    match event {
        LazyPuaEvent::Register(slices) => match state {
            LazyPuaState::Idle => {
                let mut seen = Vec::new();
                let mut pending = Vec::new();
                if !collect_new(slices, &mut seen, &mut pending) {
                    return LazyPuaEffect::None;
                }
                *state = LazyPuaState::Pending { pending, seen, families: Vec::new() };
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families: false,
                    bump_reg_epoch: true,
                }
            }
            LazyPuaState::Pending { pending, seen, families } => {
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
                *state = LazyPuaState::Pending { pending, seen, families };
                LazyPuaEffect::UpdateMirrors {
                    pending: true,
                    has_families,
                    bump_reg_epoch: true,
                }
            }
        },
        LazyPuaEvent::PuaObserved => match state {
            LazyPuaState::Pending { pending, seen, families } => {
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
    pub(crate) fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    #[inline]
    pub(crate) fn has_families(&self) -> bool {
        !self.families().is_empty()
    }

    #[inline]
    pub(crate) fn families(&self) -> &[String] {
        match self {
            Self::Idle => &[],
            Self::Pending { families, .. }
            | Self::Materializing { families, .. }
            | Self::Materialized { families, .. } => families,
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        match self {
            Self::Pending { pending, .. } => pending.len(),
            Self::Idle | Self::Materializing { .. } | Self::Materialized { .. } => 0,
        }
    }
}

static GLOBAL: Mutex<LazyPuaState> = Mutex::new(LazyPuaState::Idle);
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
/// Deferred slices remain completely unparsed and unloaded (zero heap copy, zero collection
/// metadata) while text contains only non-PUA codepoints (ASCII, Latin, CJK, emoji, symbols).
/// When shaping first encounters a PUA codepoint, all pending slices are registered synchronously
/// and additively via zero-copy static blobs and applied before Parley runs so frame 1 renders
/// with zero `.notdef` flash.
///
/// Duplicate slices (matching pointer and length) and empty slices are ignored.
pub fn register_lazy_pua_fonts(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        return;
    }
    let mut state = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    if let LazyPuaEffect::UpdateMirrors { pending, has_families, bump_reg_epoch } =
        step(&mut state, LazyPuaEvent::Register(fonts))
    {
        apply_global_mirrors(pending, has_families, bump_reg_epoch);
    }
}

#[inline]
pub(crate) fn has_pending() -> bool {
    PENDING.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn has_families() -> bool {
    HAS_FAMILIES.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn reg_epoch() -> u64 {
    REG_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn materialized_epoch() -> u64 {
    MATERIALIZED_EPOCH.load(Ordering::Acquire)
}

/// Materializes all pending global lazy PUA font slices additively via zero-copy
/// `add_static_font_additive_checked`. Holds `GLOBAL` across registration (strict lock order
/// `GLOBAL -> ARRIVED`) so concurrent callers wait until every face is registered before shaping.
pub(crate) fn materialize_global() {
    if !has_pending() {
        return;
    }
    let mut state = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let LazyPuaEffect::Materialize(slices) = step(&mut state, LazyPuaEvent::PuaObserved) else {
        return;
    };
    let mut collected = Vec::new();
    for slice in slices {
        let (names, _) = super::full_faces::add_static_font_additive_checked(slice);
        for name in names {
            if !collected.contains(&name) {
                collected.push(name);
            }
        }
    }
    let added_any = !collected.is_empty();
    if let LazyPuaEffect::UpdateMirrors { pending, has_families, bump_reg_epoch } =
        step(&mut state, LazyPuaEvent::Materialized(collected))
    {
        if added_any {
            MATERIALIZED_EPOCH.fetch_add(1, Ordering::Release);
        }
        apply_global_mirrors(pending, has_families, bump_reg_epoch);
    }
}

pub(crate) fn materialized_families() -> Vec<String> {
    if !has_families() {
        return Vec::new();
    }
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner()).families().to_vec()
}

/// Appends materialized `pua_families` after `base`, inserting immediately before any trailing
/// `"Rune Platform"` (`wasm32`) sentinel and skipping families already present in `base`
/// (case-insensitively) so web builds reach the PUA font instead of being shadowed by the
/// browser fallback sentinel.
pub(crate) fn append_pua<'a>(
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
pub(crate) fn build_pua_stacks<'a>(
    ranges: &[Range<usize>],
    pua_families: &'a [String],
    sans: &[FontFamilyName<'static>],
    mono: &[FontFamilyName<'static>],
    has_mono_span: bool,
    mono_spans: &SpanMap<()>,
    span_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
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
            stacks.push(append_pua(span_stack, pua_families));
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
    pub(crate) fn lazy_pua_behind(&self) -> bool {
        !self.isolated && reg_epoch() != self.lazy_pua_reg_epoch
    }

    /// Synchronizes late `register_lazy_pua_fonts` calls with a single atomic load; drops shaped
    /// caches only when an earlier layout in this epoch had `.notdef` glyphs so PUA-free sessions
    /// keep all cached layouts and memos warm.
    pub(crate) fn follow_lazy_pua_registration(&mut self) -> bool {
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
    pub(crate) fn ensure_lazy_pua_fonts(&mut self, slot: (&str, &str), text: &str) {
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
    pub(crate) fn active_lazy_pua_families(&self) -> Vec<String> {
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
    pub(crate) fn lazy_pua_families_for(&self, text: &str) -> (Vec<Range<usize>>, Vec<String>) {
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
}

#[cfg(test)]
#[path = "lazy_pua_tests.rs"]
mod tests;
