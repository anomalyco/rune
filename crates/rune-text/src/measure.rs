//! Measuring text from a view or setup callback, for code that places things itself (table
//! columns, diagram nodes). While a window's or overlay's `setup` or view runs, its measures use
//! the window's own text system (`lend`).
//! Elsewhere each thread keeps one of its own, resolved in order: an active [`with_families`] or
//! [`with_fonts`] guard on this thread, else the fonts and families this thread's own most recent
//! [`TextSystem`] was given, else the process-wide ones from the latest unguarded [`TextSystem`]
//! (so worker threads that never build a [`TextSystem`] still inherit the app's `AppSpec::fonts`
//! and follow `Tx::set_font_families`). Same shaper, same fonts, same numbers.

use std::cell::RefCell;
use std::rc::Rc;
// For `tests`, which take this module's names with `use super::*`.
#[cfg(test)]
use std::sync::atomic::Ordering;

use rune_core::tok::TextStyle;

use super::fonts::measure_scope;
pub(crate) use super::fonts::measure_scope::note_fonts;
pub use super::fonts::measure_scope::{
    FamiliesGuard, FontsGuard, with_families, with_fonts,
};
#[cfg(test)]
use super::fonts::measure_scope::{
    GLOBAL_EPOCH, OVERRIDE, THREAD_FONTS, combine_face_epoch, with_global, with_state,
};
use super::{TextMeasurer, TextSystem};
// For `tests`, which take this module's names with `use super::*`.
#[cfg(test)]
use super::{RichLayoutOptions, Span};

pub(crate) mod cache;
pub(crate) mod ink;
mod layout;
mod middle;
mod stream;
mod widths;
pub use ink::{TextInk, ink};
pub use layout::{
    MeasuredGlyph, MeasuredGlyphRun, MeasuredLayout, layout, layout_styled,
    layout_styled_no_wrap, layout_with,
};
pub use middle::{MiddleFit, MiddleTruncate, MiddleTruncateOptions, fit_middle, fit_middle_with};
pub use stream::{measure_line_heights_with, stream_line_metrics_with};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use widths::line_starts;
#[doc(hidden)]
pub use widths::{ContentWidthsBatch, with_content_widths};
pub use widths::{
    MeasuredLineMetrics, advance, content_widths, content_widths_styled, content_widths_with,
    measure, measure_byte_x_with, measure_byte_x_with_measurer, measure_inline,
    measure_inline_with, measure_line_metrics, measure_line_metrics_styled,
    measure_line_metrics_with, measure_lines, measure_lines_styled, measure_lines_with,
    measure_styled, measure_with,
};

/// The primary resolved font face's `(ascent, descent)` normalized per em for `style`, or `None`
/// if no face resolves.
///
/// Both values are positive fractions of the face's units-per-em (ascent above the baseline and
/// descent below it), matching the face that shapes `style` on this thread's active text system.
pub fn primary_extents(style: TextStyle) -> Option<(f32, f32)> {
    with_text(|t| t.primary_extents(style.family, style.weight, style.italic))
}

/// Printable-ASCII (`0x20..0x7f`) glyph advances in points at `scale = 1.0`, the widest advance,
/// and whether the resolved font face is fixed-pitch; `None` if printable ASCII spans more than
/// one font face. Reuses the lent window `TextSystem`'s cached `AsciiLine`.
#[doc(hidden)]
pub fn ascii_metrics(style: TextStyle) -> Option<([f32; 95], f32, bool)> {
    with_text(|t| {
        t.ascii_line(style, 1.0, false)
            .map(|a| (a.advance, a.widest, a.fixed_pitch))
    })
}

/// Returns a clone of the [`TextMeasurer`] attached to the currently lent [`TextSystem`], if any
/// (and no thread-local [`with_families`] / [`with_fonts`] override is active).
#[doc(hidden)]
pub fn active_measurer() -> Option<Rc<dyn TextMeasurer>> {
    if measure_scope::has_override() {
        return None;
    }
    LENT.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(|t| t.measurer().cloned()))
    })
}

/// Layouts kept between evictions (each eviction keeps those used since the one before).
const EVICT_EVERY: u32 = 64;
/// Calls between periodic `trim_unused_local` passes on the thread-local fallback `MEASURER`
/// (bounds cache growth on both worker threads and main-thread fallback calls).
const TRIM_EVERY: u32 = 256;

struct Measurer {
    generation: u64,
    fonts_generation: u64,
    text: TextSystem,
    calls: u32,
}

rune_core::tls::thread_local! {
    static MEASURER: RefCell<Option<Box<Measurer>>> = const { RefCell::new(None) };
    /// The text system of the window or overlay whose setup or view is running on this thread (`lend`), if any.
    static LENT: RefCell<Option<Box<TextSystem>>> = const { RefCell::new(None) };
    /// Recycled empty placeholder swapped into `text` during `lend` (allocated at most once per
    /// thread so steady-state `lend` does 0 allocations and 0 `SHAPER_GAUGE_LOCK` acquisitions).
    static LENT_DUMMY: RefCell<Option<Box<TextSystem>>> = const { RefCell::new(None) };
}

/// Drops this thread's fallback measurement `TextSystem` (when one was created) at rest.
/// The underlying font collection stays `Arc`-shared in `SharedDefaultFonts`, so a subsequent
/// out-of-view measurement rebuilds cheaply without re-parsing font files.
pub(crate) fn rest() {
    cache::clear_cache();
    ink::clear_cache();
    let dropped = MEASURER
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(dropped);
    let dummy = LENT_DUMMY
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(dummy);
}

struct Restore<'a> {
    dest: &'a mut TextSystem,
    previous: Option<Box<TextSystem>>,
}

impl Drop for Restore<'_> {
    #[inline]
    fn drop(&mut self) {
        lend_restore(self.dest, self.previous.take());
    }
}

#[cold]
#[inline(never)]
fn alloc_empty_text() -> Box<TextSystem> {
    Box::new(TextSystem::empty())
}

#[inline(never)]
fn lend_enter(text: &mut TextSystem) -> Option<Box<TextSystem>> {
    let mut dummy = LENT_DUMMY
        .with_borrow_mut(Option::take)
        .unwrap_or_else(alloc_empty_text);
    LENT.with_borrow_mut(|slot| {
        std::mem::swap(text, dummy.as_mut());
        slot.replace(dummy)
    })
}

#[inline(never)]
fn lend_restore(dest: &mut TextSystem, previous: Option<Box<TextSystem>>) {
    let returned = LENT.with_borrow_mut(|slot| std::mem::replace(slot, previous));
    if let Some(mut lent) = returned {
        std::mem::swap(dest, lent.as_mut());
        let _res = LENT_DUMMY.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
            {
                *slot = Some(lent);
            }
        });
    }
}

/// Runs `f` (a window's or overlay's `setup` or view) with [`measure`] and the rest using
/// `text`, the runtime's own text system, rather than this thread's copy. The copy loads every
/// font and fallback again (a title with one Arabic or emoji character costs 6-30 ms its first
/// time), and its shapes aren't the ones the window lays out. Moves `text` into thread-local
/// storage for the duration of `f` and restores it on return or unwind.
#[doc(hidden)]
#[inline]
pub fn lend<R>(text: &mut TextSystem, f: impl FnOnce() -> R) -> R {
    let previous = lend_enter(text);
    let _restore = Restore {
        dest: text,
        previous,
    };
    f()
}

/// Changes whenever the fonts, families, or preferred emoji family [`measure`] uses on this thread
/// change, as when an app calls [`crate::add_font`], `Tx::add_font`, `Tx::set_font_families`,
/// `Tx::set_emoji_family`, or this thread builds a [`TextSystem`] with different fonts. A cache of
/// measured sizes mixes it into its key.
///
/// A thread that has built its own [`TextSystem`] or holds a [`with_families`] or [`with_fonts`]
/// guard has an epoch in its own scope, distinct from the process-wide epoch and from other
/// guards, so caches keyed on it never mix scopes or invalidate on another thread's `TextSystem`.
pub fn font_epoch() -> u64 {
    if !measure_scope::has_override()
        && let Some(lent_epoch) = LENT.with(|cell| {
            cell.try_borrow().ok().and_then(|slot| {
                let t = slot.as_ref()?;
                (t.is_isolated() || t.has_measurer()).then(|| {
                    (3u64 << 62)
                        | ((t.instance_id & 0x3FFF_FFFF) << 32)
                        | (t.text_epoch() & 0xFFFF_FFFF)
                })
            })
        })
    {
        return lent_epoch;
    }
    measure_scope::scoped_font_epoch()
}

/// Returns a 128-bit stamp identifying this thread's active, synced measurement environment, or
/// `None` while the active [`TextSystem`] has an unresolved font fallback (so callers never cache
/// placeholder/tofu metrics), when called re-entrantly while the active text system is borrowed
/// (for example inside a streaming measurement callback), or during thread-local teardown.
///
/// Sibling non-isolated windows sharing a font collection and shaping configuration produce the
/// same stamp. It changes whenever the shared collection or fallback tables mutate (including
/// async fallback arrival, shared aliases/loaded files, and lazy PUA materialization), per-instance
/// shaping config changes (families, emoji family, script fallbacks, family features, language,
/// runtime faces, system-font policy, lazy PUA or on-demand epochs, and browser `document.fonts`
/// generation on `wasm32`), `pretty_wrap` flips, or an isolated or custom-measurer [`TextSystem`]
/// advances.
pub fn metrics_stamp() -> Option<(u64, u64)> {
    try_with_text(|t| {
        if t.font_state.has_unresolved_or_pending_fallback() {
            return None;
        }
        Some(cache::scope_of(t).stamp())
    })
    .flatten()
}

#[inline]
fn mix_stamp_words(seed: u64, words: &[u64]) -> u64 {
    use std::hash::Hasher;
    let mut h = crate::layout::hash::KeyHasher::from_state(seed);
    for &word in words {
        h.write_u64(word);
    }
    h.finish()
}

/// Returns a 128-bit stamp identifying this thread's active, synced measurement scope, matching
/// [`metrics_stamp`] when settled and falling back to the active [`TextSystem`]'s local
/// `(instance_id, text_epoch, pretty_wrap)` scope — plus the shared collection's pointer, epochs,
/// alias/file counts, lazy-PUA materialization epoch, and shaping config hash when backed by a
/// shared non-isolated store — while a font fallback is unresolved or pending.
/// Returns `None` only when called re-entrantly while the active text system is borrowed or during
/// thread-local teardown, and never arms `measured_unresolved_fallback`.
#[doc(hidden)]
pub fn metrics_scope_stamp() -> Option<(u64, u64)> {
    const UNRESOLVED_SHARED_LO: u64 = 0x510e_527f_ade6_82d1;
    const UNRESOLVED_SHARED_HI: u64 = 0x9b05_688c_2b3e_6c1f;
    try_with_text(|t| {
        if !t.is_isolated()
            && !t.has_measurer()
            && t.font_state.has_unresolved_or_pending_fallback()
            && let Some(shared) = t.font_state.shared_fonts.as_ref()
        {
            let shared_stamp = cache::MeasureScope::Shared {
                shared_ptr: std::sync::Arc::as_ptr(shared).addr(),
                mutation_epoch: shared.mutation_epoch(),
                collection_epoch: t.font_state.fonts.mutation_epoch(),
                aliases_len: t.font_state.family_aliases.len(),
                files_len: t.font_state.font_files.len(),
                lazy_pua_materialized: crate::fonts::lazy_pua::materialized_epoch(),
                config_hash: t.measure_config_hash(),
                pretty_wrap: crate::pretty_wrap(),
            }
            .stamp();
            let lo = mix_stamp_words(
                UNRESOLVED_SHARED_LO,
                &[t.instance_id, t.text_epoch(), shared_stamp.0, shared_stamp.1],
            ) | (1u64 << 63);
            let hi = mix_stamp_words(
                UNRESOLVED_SHARED_HI,
                &[shared_stamp.1, shared_stamp.0, t.text_epoch(), t.instance_id],
            );
            return (lo, hi);
        }
        cache::scope_of(t).stamp()
    })
}

/// Returns a 64-bit digest of the active, synced [`TextSystem`]'s non-additive invalidation state
/// (`font_epoch`, `instance_id`, full `drop_shaped` base `fallback_chain.0`,
/// `unresolved_resolved_epoch`, shaping config hash including global
/// language/script/feature/on-demand epochs, `pretty_wrap`, and — for non-isolated shared systems
/// — shared-store pointer and `non_additive_mutation_epoch`, or local `invalidation_epoch` when
/// isolated/unshared). Excludes purely additive lazy font-slot loads (`ui-monospace`, bundled Inter
/// weights, and synchronous fallback-chain extensions that cover none of the recorded `.notdef`
/// code points), while advancing whenever a synchronous fallback covers an earlier `.notdef` glyph
/// (or when unresolved tracking saturated). Returns `None` on re-entrancy or TLS teardown, and
/// never arms `measured_unresolved_fallback`.
#[doc(hidden)]
pub fn metrics_invalidation_epoch() -> Option<u64> {
    const INV_SEED: u64 = 0x6a09_e667_f3bc_c908;
    const INV_FINAL_SEED: u64 = 0xbb67_ae85_84ca_a73b;
    let local = try_with_text(|t| {
        t.flush_font_effects();
        let (shared_ptr, shared_mut) = if !t.is_isolated()
            && !t.has_measurer()
            && let Some(shared) = t.font_state.shared_fonts.as_ref()
        {
            (std::sync::Arc::as_ptr(shared).addr() as u64, shared.non_additive_mutation_epoch())
        } else {
            (0, t.font_state.invalidation_epoch)
        };
        mix_stamp_words(
            INV_SEED,
            &[
                t.instance_id,
                t.fallback_chain.0,
                t.font_state.fallbacks.unresolved_resolved_epoch,
                t.measure_config_hash(),
                u64::from(crate::pretty_wrap()),
                shared_ptr,
                shared_mut,
            ],
        )
    })?;
    Some(mix_stamp_words(INV_FINAL_SEED, &[font_epoch(), local]))
}

#[inline(never)]
fn prepare_measurer(m: &mut Option<Box<Measurer>>) -> &mut TextSystem {
    let current = font_epoch();
    if m.as_ref().is_none_or(|m| m.generation != current) {
        let measure_scope::MeasurerSnapshot {
            epoch,
            fonts_generation,
            fonts,
            families: (sans, mono),
            emoji_family,
            script_fallbacks,
            family_features,
            family_size_adjust,
        } = measure_scope::measurer_snapshot();
        match m.as_deref_mut() {
            // Only the families, emoji family, script fallbacks, family features, or runtime-added faces changed: the loaded fonts stay.
            Some(m) if m.fonts_generation == fonts_generation => {
                m.text.follow_full_faces();
                m.text.apply_families(&sans, &mono);
                m.text.apply_emoji_family(emoji_family.as_deref());
                m.text.apply_script_fallbacks(&script_fallbacks);
                m.text.apply_family_features(&family_features);
                m.text.apply_family_size_adjust(&family_size_adjust);
                m.generation = epoch;
            }
            _ => {
                let mut text = TextSystem::new_local(&fonts, (&sans, &mono));
                text.apply_emoji_family(emoji_family.as_deref());
                text.apply_script_fallbacks(&script_fallbacks);
                text.apply_family_features(&family_features);
                text.apply_family_size_adjust(&family_size_adjust);
                *m = Some(Box::new(Measurer {
                    generation: epoch,
                    fonts_generation,
                    text,
                    calls: 0,
                }));
            }
        }
    } else if let Some(m) = m.as_deref_mut() {
        m.text.follow_full_faces();
    }
    let m = m.as_deref_mut().expect("set above");
    m.text.follow_global_epochs();
    m.calls = m.calls.wrapping_add(1);
    if m.calls.is_multiple_of(EVICT_EVERY) {
        m.text.end_commit();
    }
    if m.calls.is_multiple_of(TRIM_EVERY) {
        m.text.trim_unused_local();
    }
    &mut m.text
}

/// Non-panicking, non-measuring counterpart to [`with_text`] for read-only metadata queries
/// (like [`metrics_stamp`]) that return `None` instead of aliasing or falling back to a different
/// scope when the active text system or its scope TLS is already borrowed or undergoing thread
/// teardown. Does not arm `measured_unresolved_fallback`.
fn try_with_text<R, F: FnOnce(&mut TextSystem) -> R>(f: F) -> Option<R> {
    let has_override = measure_scope::OVERRIDE
        .try_with(|cell| cell.try_borrow().ok().map(|slot| slot.is_some()))
        .ok()
        .flatten()?;
    let f = if !has_override {
        match LENT.try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut slot) => match slot.as_deref_mut() {
                Some(text) => {
                    text.follow_full_faces();
                    text.follow_global_epochs();
                    Ok(Some(f(text)))
                }
                None => Err(f),
            },
            Err(_) => Ok(None),
        }) {
            Ok(Ok(result)) => return result,
            Ok(Err(f)) => f,
            Err(_) => return None,
        }
    } else {
        f
    };
    let scope_writable = if has_override {
        measure_scope::OVERRIDE
            .try_with(|cell| cell.try_borrow_mut().is_ok())
            .unwrap_or(false)
    } else {
        measure_scope::THREAD_FONTS
            .try_with(|cell| cell.try_borrow_mut().is_ok())
            .unwrap_or(false)
    };
    if !scope_writable {
        return None;
    }
    MEASURER
        .try_with(|cell| {
            let mut m = cell.try_borrow_mut().ok()?;
            Some(f(prepare_measurer(&mut m)))
        })
        .ok()
        .flatten()
}

#[cold]
#[inline(never)]
fn missing_text_result() -> ! {
    unreachable!("with_text_dyn invokes callback once")
}

#[inline(never)]
fn with_text_dyn(f: &mut dyn FnMut(&mut TextSystem)) {
    // A view's measures use its window's text system, unless a `with_families` or `with_fonts`
    // guard asks for different ones. Borrowed in place; a re-entrant call sees the active borrow
    // and falls through to `MEASURER` instead of aliasing.
    let ran = !measure_scope::has_override()
        && LENT.with(|cell| match cell.try_borrow_mut() {
            Ok(mut slot) => match slot.as_deref_mut() {
                Some(text) => {
                    text.follow_full_faces();
                    text.follow_global_epochs();
                    f(text);
                    if text.font_state.has_unresolved_or_pending_fallback() {
                        text.font_state.measured_unresolved_fallback = true;
                    }
                    true
                }
                None => false,
            },
            Err(_) => false,
        });
    if !ran {
        MEASURER.with_borrow_mut(|m| f(prepare_measurer(m)));
    }
}

/// Runs `f` on this thread's text system, built from the fonts the app was given.
#[inline]
pub(super) fn with_text<R>(f: impl FnOnce(&mut TextSystem) -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    with_text_dyn(&mut |t: &mut TextSystem| {
        if let Some(f) = f.take() {
            out = Some(f(t));
        }
    });
    let Some(out) = out else {
        missing_text_result();
    };
    out
}

#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod tests;
