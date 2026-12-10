//! Deferred zero-copy registration of static Private Use Area (PUA) fonts (such as Nerd Font
//! icon faces) on first shaped PUA codepoint (`U+E000..=U+F8FF` or `U+F0000..=U+10FFFF`).
//!
//! Apps that bundle a large PUA icon font can register it via [`register_lazy_pua_fonts`] (or
//! `App::lazy_pua_fonts` / `FontConfig::lazy_pua_fonts`) instead of eagerly parsing it at launch.
//! Sessions that never shape a PUA codepoint pay zero font parsing, zero `fontique::Collection`
//! metadata, and zero heap copies; the first shaping pass that observes a PUA codepoint
//! materializes the deferred slices synchronously via zero-copy
//! [`super::full_faces::add_static_font_checked`] before running Parley, so frame 1 renders the
//! real icon with zero `.notdef` flash.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use parley::FontFamilyName;

use crate::TextSystem;
use crate::layout::span_map::SpanMap;

/// Returns `true` when `ch` is in Unicode's Private Use Areas (`U+E000..=U+F8FF` BMP PUA or
/// `U+F0000..=U+10FFFF` Supplementary PUA-A/B).
#[inline]
pub(crate) fn is_pua(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFF}')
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
) {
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
    PendingChanged(bool),
    Materialize(Vec<&'static [u8]>),
    FamiliesUpdated { has_families: bool },
}

/// Pure transition function for [`LazyPuaState`].
pub(crate) fn step(state: &mut LazyPuaState, event: LazyPuaEvent<'_>) -> LazyPuaEffect {
    match event {
        LazyPuaEvent::Register(slices) => match state {
            LazyPuaState::Idle => {
                let mut seen = Vec::new();
                let mut pending = Vec::new();
                collect_new(slices, &mut seen, &mut pending);
                if pending.is_empty() {
                    return LazyPuaEffect::None;
                }
                *state = LazyPuaState::Pending { pending, seen, families: Vec::new() };
                LazyPuaEffect::PendingChanged(true)
            }
            LazyPuaState::Pending { pending, seen, .. } => {
                collect_new(slices, seen, pending);
                LazyPuaEffect::None
            }
            LazyPuaState::Materialized { seen, families } => {
                let mut pending = Vec::new();
                collect_new(slices, seen, &mut pending);
                if pending.is_empty() {
                    return LazyPuaEffect::None;
                }
                let seen = std::mem::take(seen);
                let families = std::mem::take(families);
                *state = LazyPuaState::Pending { pending, seen, families };
                LazyPuaEffect::PendingChanged(true)
            }
        },
        LazyPuaEvent::PuaObserved => match state {
            LazyPuaState::Pending { pending, seen, families } => {
                let slices = std::mem::take(pending);
                let seen = std::mem::take(seen);
                let families = std::mem::take(families);
                *state = LazyPuaState::Materialized { seen, families };
                LazyPuaEffect::Materialize(slices)
            }
            LazyPuaState::Idle | LazyPuaState::Materialized { .. } => LazyPuaEffect::None,
        },
        LazyPuaEvent::Materialized(added_families) => match state {
            LazyPuaState::Pending { families, .. } | LazyPuaState::Materialized { families, .. } => {
                for name in added_families {
                    if !families.contains(&name) {
                        families.push(name);
                    }
                }
                LazyPuaEffect::FamiliesUpdated { has_families: !families.is_empty() }
            }
            LazyPuaState::Idle => LazyPuaEffect::None,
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
            Self::Pending { families, .. } | Self::Materialized { families, .. } => families,
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        match self {
            Self::Pending { pending, .. } => pending.len(),
            Self::Idle | Self::Materialized { .. } => 0,
        }
    }
}

static GLOBAL: Mutex<LazyPuaState> = Mutex::new(LazyPuaState::Idle);
/// Lock-free mirror of `GLOBAL.is_pending()` updated strictly from [`step`] transitions.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of `GLOBAL.has_families()` updated strictly from [`step`] transitions.
static HAS_FAMILIES: AtomicBool = AtomicBool::new(false);

/// Defers static embedded Private Use Area (PUA) font slices (such as Nerd Font icon faces)
/// until text shaping first encounters a PUA codepoint (`U+E000..=U+F8FF` or
/// `U+F0000..=U+10FFFF`).
///
/// Deferred slices remain completely unparsed and unloaded (zero heap copy, zero fontique
/// metadata) while text contains only non-PUA codepoints (ASCII, Latin, CJK, emoji, symbols).
/// When shaping first encounters a PUA codepoint, all pending slices are registered synchronously
/// via zero-copy [`crate::add_static_font`] and applied before Parley runs so frame 1 renders
/// with zero `.notdef` flash.
///
/// Duplicate slices (matching pointer and length) and empty slices are ignored.
pub fn register_lazy_pua_fonts(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        return;
    }
    let Ok(mut state) = GLOBAL.lock() else {
        return;
    };
    if let LazyPuaEffect::PendingChanged(pending) = step(&mut state, LazyPuaEvent::Register(fonts)) {
        PENDING.store(pending, Ordering::Release);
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

/// Materializes all pending global lazy PUA font slices via zero-copy `add_static_font_checked`.
/// Holds `GLOBAL` across registration (strict lock order `GLOBAL -> ARRIVED`) so concurrent
/// callers wait until every face is registered before shaping.
pub(crate) fn materialize_global() {
    if !has_pending() {
        return;
    }
    let Ok(mut state) = GLOBAL.lock() else {
        return;
    };
    let LazyPuaEffect::Materialize(slices) = step(&mut state, LazyPuaEvent::PuaObserved) else {
        return;
    };
    let mut collected = Vec::new();
    for slice in slices {
        let (names, _) = super::full_faces::add_static_font_checked(slice);
        for name in names {
            if !collected.contains(&name) {
                collected.push(name);
            }
        }
    }
    let effect = step(&mut state, LazyPuaEvent::Materialized(collected));
    PENDING.store(state.is_pending(), Ordering::Release);
    if let LazyPuaEffect::FamiliesUpdated { has_families } = effect {
        HAS_FAMILIES.store(has_families, Ordering::Release);
    }
}

pub(crate) fn materialized_families() -> Vec<String> {
    if !has_families() {
        return Vec::new();
    }
    GLOBAL
        .lock()
        .map_or_else(|_| Vec::new(), |state| state.families().to_vec())
}

fn append_pua<'a>(
    base: &[FontFamilyName<'static>],
    pua_families: &'a [String],
) -> Vec<FontFamilyName<'a>> {
    let mut out: Vec<FontFamilyName<'a>> = Vec::with_capacity(base.len() + pua_families.len());
    for family in base {
        out.push(family.clone());
    }
    for name in pua_families {
        out.push(FontFamilyName::named(name.as_str()));
    }
    out
}

/// Builds deduplicated fallback family stacks appending materialized lazy PUA families after each
/// range's own stack (preserving explicit app family priority while ensuring PUA glyphs resolve
/// even when the PUA family is not listed in `sans`/`mono`).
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
    let mut stacks: Vec<Vec<FontFamilyName<'a>>> = Vec::new();
    let mut routed: Vec<(Range<usize>, usize)> = Vec::with_capacity(ranges.len());
    let mut sans_idx: Option<usize> = None;
    let mut mono_idx: Option<usize> = None;
    for range in ranges {
        let stack_idx = if let Some((_, span_stack)) = span_families
            .iter()
            .find(|(r, _)| r.start <= range.start && range.end <= r.end)
        {
            let idx = stacks.len();
            stacks.push(append_pua(span_stack, pua_families));
            idx
        } else if has_mono_span && mono_spans.overlaps(range.clone()) {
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
        routed.push((range.clone(), stack_idx));
    }
    (stacks, routed)
}

impl TextSystem {
    /// Materializes and adopts any pending lazy PUA fonts when `text` contains a PUA codepoint,
    /// before Parley shapes the run so frame 1 renders without `.notdef`.
    pub(crate) fn ensure_lazy_pua_fonts(&mut self, text: &str) {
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
                for name in self.add_static_font_bytes(slice) {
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
            self.follow_full_faces();
        }
    }

    /// Returns PUA byte ranges in `text` alongside materialized lazy PUA family names active on
    /// this `TextSystem` (both empty with zero locking on ASCII or non-PUA text).
    pub(crate) fn lazy_pua_families_for(&self, text: &str) -> (Vec<Range<usize>>, Vec<String>) {
        if text.is_ascii() {
            return (Vec::new(), Vec::new());
        }
        let has_any = if self.isolated {
            self.local_lazy_pua.as_deref().is_some_and(LazyPuaState::has_families)
        } else {
            has_families()
        };
        if !has_any {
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
