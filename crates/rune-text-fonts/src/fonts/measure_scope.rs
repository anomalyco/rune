//! Process-wide and thread-local font-scope state for text measurement (`with_families`,
//! `with_fonts`, and `note_*` notifications).
//!
//! Kept free of `TextSystem` and layout types so font-scope tracking can live alongside `fonts/`
//! while `measure` owns the lent and fallback `TextSystem` instances.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_text_types::font_types::{FamilyFeatureMap, FamilySizeAdjustMap, ScriptFallbackMap};

pub struct Fonts {
    /// Bumped by any change, of fonts, families, or preferred emoji family.
    generation: u64,
    /// The `generation` that last changed the fonts.
    pub fonts_generation: u64,
    pub fonts: Vec<&'static [u8]>,
    families: (String, String),
    emoji_family: Option<String>,
    script_fallbacks: ScriptFallbackMap,
    family_features: FamilyFeatureMap,
    family_size_adjust: FamilySizeAdjustMap,
    /// Zero for the process-wide state; a thread's own [`THREAD_FONTS`] or a [`with_families`] /
    /// [`with_fonts`] scope's own non-zero number otherwise.
    pub scope: u64,
}

static FONTS: Mutex<Option<Fonts>> = Mutex::new(None);
/// Lock-free mirror of the global (non-overridden, non-thread-local) font epoch so
/// [`crate::font_epoch`] never acquires `FONTS` on the render hot path.
pub static GLOBAL_EPOCH: AtomicU64 = AtomicU64::new(0);
static SCOPES: AtomicU64 = AtomicU64::new(1);
/// Process-wide counter for `Fonts::fonts_generation` so a [`with_families`] or [`with_fonts`]
/// scope (or another thread's `TextSystem`) that loads different fonts never collides with the
/// global state's or another scope's font generation.
static FONTS_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_fonts_generation() -> u64 {
    FONTS_GENERATION.fetch_add(1, Ordering::Relaxed)
}

rune_core::tls::thread_local! {
    /// This thread's [`with_families`] or [`with_fonts`] state: a private copy that notes land in.
    pub static OVERRIDE: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    /// The fonts and families this thread's own [`crate::TextSystem`]s were built or updated with.
    pub static THREAD_FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
}

/// Snapshot of the active thread's measurement font state, including the combined face epoch.
pub struct MeasurerSnapshot {
    pub epoch: u64,
    pub fonts_generation: u64,
    pub fonts: Vec<&'static [u8]>,
    pub families: (String, String),
    pub emoji_family: Option<String>,
    pub script_fallbacks: ScriptFallbackMap,
    pub family_features: FamilyFeatureMap,
    pub family_size_adjust: FamilySizeAdjustMap,
}

pub fn with_global<R>(f: impl FnOnce(&mut Option<Fonts>) -> R) -> R {
    match FONTS.lock() {
        Ok(mut slot) => {
            let before = slot.as_ref().map(epoch_of);
            let r = f(&mut slot);
            if let Some(after) = slot.as_ref().map(epoch_of)
                && Some(after) != before
            {
                GLOBAL_EPOCH.store(after, Ordering::Release);
            }
            r
        }
        Err(_) => f(&mut None),
    }
}

/// Runs `f` on the effective state this thread measures with: its override when a
/// [`with_families`] or [`with_fonts`] guard is alive, else this thread's own
/// [`crate::TextSystem`] state once it has built one, else the process-wide one.
pub fn with_state<R>(f: impl FnOnce(&mut Option<Fonts>) -> R) -> R {
    if OVERRIDE.with_borrow(Option::is_some) {
        return OVERRIDE.with_borrow_mut(|slot| f(slot));
    }
    if THREAD_FONTS.with_borrow(Option::is_some) {
        return THREAD_FONTS.with_borrow_mut(|slot| f(slot));
    }
    with_global(f)
}

fn ensure_fonts(slot: &mut Option<Fonts>) -> &mut Fonts {
    slot.get_or_insert_with(|| Fonts {
        generation: 1,
        fonts_generation: next_fonts_generation(),
        fonts: Vec::new(),
        families: ("Inter".to_owned(), "ui-monospace".to_owned()),
        emoji_family: None,
        script_fallbacks: ScriptFallbackMap::new(),
        family_features: FamilyFeatureMap::new(),
        family_size_adjust: FamilySizeAdjustMap::new(),
        scope: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_fonts(
    slot: &mut Option<Fonts>,
    fonts: &[&'static [u8]],
    families: (&str, &str),
    emoji_family: Option<&str>,
    script_fallbacks: &ScriptFallbackMap,
    family_features: &FamilyFeatureMap,
    family_size_adjust: &FamilySizeAdjustMap,
    preferred_fg: Option<u64>,
    new_scope: impl FnOnce() -> u64,
) -> u64 {
    let same_fonts = slot.as_ref().is_some_and(|f| f.fonts == fonts);
    if same_fonts
        && slot.as_ref().is_some_and(|f| {
            f.families.0 == families.0
                && f.families.1 == families.1
                && f.emoji_family.as_deref() == emoji_family
                && f.script_fallbacks == *script_fallbacks
                && f.family_features == *family_features
                && f.family_size_adjust == *family_size_adjust
        })
    {
        return slot
            .as_ref()
            .expect("same_fonts implies Some")
            .fonts_generation;
    }
    let generation = slot.as_ref().map_or(1, |f| f.generation + 1);
    let fonts_generation = match slot.as_ref() {
        Some(f) if same_fonts => f.fonts_generation,
        _ => preferred_fg.unwrap_or_else(next_fonts_generation),
    };
    let scope = slot.as_ref().map_or_else(new_scope, |f| f.scope);
    let families = (families.0.to_owned(), families.1.to_owned());
    let emoji_family = emoji_family.map(str::to_owned);
    *slot = Some(Fonts {
        generation,
        fonts_generation,
        fonts: fonts.to_vec(),
        families,
        emoji_family,
        script_fallbacks: script_fallbacks.clone(),
        family_features: family_features.clone(),
        family_size_adjust: family_size_adjust.clone(),
        scope,
    });
    fonts_generation
}

/// Returns whether a thread-local [`with_families`] or [`with_fonts`] override is currently active.
#[inline]
pub fn has_override() -> bool {
    OVERRIDE.with_borrow(Option::is_some)
}

/// Returns a read-only snapshot of `(fonts, (sans, mono), emoji_family)` currently active on
/// this thread (override -> thread-local -> process-wide), falling back to default families
/// without mutating global or thread-local state or bumping [`crate::font_epoch`].
pub fn active_fonts_snapshot() -> (Vec<&'static [u8]>, (String, String), Option<String>) {
    with_state(|slot| match slot.as_ref() {
        Some(f) => (f.fonts.clone(), f.families.clone(), f.emoji_family.clone()),
        None => (
            Vec::new(),
            ("Inter".to_owned(), "ui-monospace".to_owned()),
            None,
        ),
    })
}

/// Returns this thread's font epoch outside any lent [`crate::TextSystem`] (override ->
/// thread-local -> process-wide), mixed with the runtime-added face count.
pub fn scoped_font_epoch() -> u64 {
    let faces = crate::fonts::full_faces::count() as u64;
    let base = OVERRIDE.with_borrow(|o| match o {
        Some(f) => epoch_of(f),
        None => THREAD_FONTS.with_borrow(|t| match t {
            Some(f) => epoch_of(f),
            None => GLOBAL_EPOCH.load(Ordering::Acquire),
        }),
    });
    combine_face_epoch(base, faces)
}

/// Snapshots the active font scope for rebuilding or updating a fallback measurer, seeding default
/// state when unset.
pub fn measurer_snapshot() -> MeasurerSnapshot {
    let faces = crate::fonts::full_faces::count() as u64;
    let (
        base_epoch,
        fonts_generation,
        fonts,
        families,
        emoji_family,
        script_fallbacks,
        family_features,
        family_size_adjust,
    ) = with_state(|slot| {
        let f = ensure_fonts(slot);
        (
            epoch_of(f),
            f.fonts_generation,
            f.fonts.clone(),
            f.families.clone(),
            f.emoji_family.clone(),
            f.script_fallbacks.clone(),
            f.family_features.clone(),
            f.family_size_adjust.clone(),
        )
    });
    MeasurerSnapshot {
        epoch: combine_face_epoch(base_epoch, faces),
        fonts_generation,
        fonts,
        families,
        emoji_family,
        script_fallbacks,
        family_features,
        family_size_adjust,
    }
}

/// Called by every [`crate::TextSystem::new`]; the next measurement uses these fonts.
pub fn note_fonts(fonts: &[&'static [u8]], families: (&str, &str)) {
    let (_, scripts) = crate::fonts::script_fonts::chosen_snapshot();
    let (_, family_feats) = crate::fonts::family_features::chosen_snapshot();
    let (_, family_sizes) = crate::fonts::family_size_adjust::chosen_snapshot();
    note_fonts_with_emoji(fonts, families, None, &scripts, &family_feats, &family_sizes);
}

/// Called by [`crate::TextSystem::for_window`]; the next measurement uses these fonts, families,
/// chosen emoji family, script fallbacks, and per-family default features without double-bumping
/// `font_epoch`.
pub fn note_fonts_with_emoji(
    fonts: &[&'static [u8]],
    families: (&str, &str),
    emoji_family: Option<&str>,
    script_fallbacks: &ScriptFallbackMap,
    family_features: &FamilyFeatureMap,
    family_size_adjust: &FamilySizeAdjustMap,
) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| {
            apply_fonts(
                slot,
                fonts,
                families,
                emoji_family,
                script_fallbacks,
                family_features,
                family_size_adjust,
                None,
                || 0,
            );
        });
        return;
    }
    let global_fg = with_global(|slot| {
        apply_fonts(
            slot,
            fonts,
            families,
            emoji_family,
            script_fallbacks,
            family_features,
            family_size_adjust,
            None,
            || 0,
        )
    });
    THREAD_FONTS.with_borrow_mut(|slot| {
        apply_fonts(
            slot,
            fonts,
            families,
            emoji_family,
            script_fallbacks,
            family_features,
            family_size_adjust,
            Some(global_fg),
            || SCOPES.fetch_add(1, Ordering::Relaxed),
        );
    });
}

fn apply_families(slot: &mut Option<Fonts>, sans: &str, mono: &str) {
    let Some(f) = slot.as_mut() else { return };
    if f.families.0 != sans || f.families.1 != mono {
        f.generation += 1;
        f.families = (sans.to_owned(), mono.to_owned());
    }
}

/// Called by [`crate::TextSystem::set_families`]; the next measurement uses these families.
pub fn note_families(sans: &str, mono: &str) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| apply_families(slot, sans, mono));
        return;
    }
    THREAD_FONTS.with_borrow_mut(|slot| apply_families(slot, sans, mono));
    with_global(|slot| apply_families(slot, sans, mono));
}

fn apply_emoji_family(slot: &mut Option<Fonts>, emoji_family: Option<&str>) {
    let Some(f) = slot.as_mut() else { return };
    if f.emoji_family.as_deref() != emoji_family {
        f.generation += 1;
        f.emoji_family = emoji_family.map(str::to_owned);
    }
}

/// Called by [`crate::TextSystem::set_emoji_family`]; the next measurement uses this emoji family.
pub fn note_emoji_family(emoji_family: Option<&str>) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| apply_emoji_family(slot, emoji_family));
        return;
    }
    THREAD_FONTS.with_borrow_mut(|slot| apply_emoji_family(slot, emoji_family));
    with_global(|slot| {
        let f = ensure_fonts(slot);
        if f.emoji_family.as_deref() != emoji_family {
            f.generation += 1;
            f.emoji_family = emoji_family.map(str::to_owned);
        }
    });
}

fn apply_script_fallbacks_slot(slot: &mut Option<Fonts>, map: &ScriptFallbackMap) {
    let Some(f) = slot.as_mut() else { return };
    if f.script_fallbacks != *map {
        f.generation += 1;
        f.script_fallbacks = map.clone();
    }
}

/// Called by [`crate::TextSystem::set_script_fallback`] / [`crate::set_script_fonts`]; the next
/// measurement uses these per-script fallback families.
pub fn note_script_fallbacks(map: &ScriptFallbackMap) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| apply_script_fallbacks_slot(slot, map));
        return;
    }
    THREAD_FONTS.with_borrow_mut(|slot| apply_script_fallbacks_slot(slot, map));
    with_global(|slot| {
        let f = ensure_fonts(slot);
        if f.script_fallbacks != *map {
            f.generation += 1;
            f.script_fallbacks = map.clone();
        }
    });
}

fn apply_family_features_slot(slot: &mut Option<Fonts>, map: &FamilyFeatureMap) {
    let Some(f) = slot.as_mut() else { return };
    if f.family_features != *map {
        f.generation += 1;
        f.family_features = map.clone();
    }
}

/// Called by [`crate::TextSystem::set_family_features`] / [`crate::set_family_features`]; the next
/// measurement uses these per-family default OpenType features.
pub fn note_family_features(map: &FamilyFeatureMap) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| apply_family_features_slot(slot, map));
        return;
    }
    THREAD_FONTS.with_borrow_mut(|slot| apply_family_features_slot(slot, map));
    with_global(|slot| {
        let f = ensure_fonts(slot);
        if f.family_features != *map {
            f.generation += 1;
            f.family_features = map.clone();
        }
    });
}

fn apply_family_size_adjust_slot(slot: &mut Option<Fonts>, map: &FamilySizeAdjustMap) {
    let Some(f) = slot.as_mut() else { return };
    if f.family_size_adjust != *map {
        f.generation += 1;
        f.family_size_adjust = map.clone();
    }
}

/// Called by `TextSystem::set_family_size_adjust` / `set_family_size_adjust`; the next
/// measurement uses these per-family size adjustments.
pub fn note_family_size_adjust(map: &FamilySizeAdjustMap) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| apply_family_size_adjust_slot(slot, map));
        return;
    }
    THREAD_FONTS.with_borrow_mut(|slot| apply_family_size_adjust_slot(slot, map));
    with_global(|slot| {
        let f = ensure_fonts(slot);
        if f.family_size_adjust != *map {
            f.generation += 1;
            f.family_size_adjust = map.clone();
        }
    });
}

fn epoch_of(f: &Fonts) -> u64 {
    if f.scope == 0 {
        f.generation
    } else {
        1 << 63 | f.scope << 32 | (f.generation & 0xFFFF_FFFF)
    }
}

/// Mixes the process-wide runtime face count into `base` without colliding across scopes.
pub fn combine_face_epoch(base: u64, faces: u64) -> u64 {
    if base & (1 << 63) == 0 {
        base.wrapping_add(faces) & 0x7FFF_FFFF_FFFF_FFFF
    } else {
        (base & 0xFFFF_FFFF_0000_0000) | (base.wrapping_add(faces) & 0xFFFF_FFFF)
    }
}

/// Holds a thread-scoped family override; see [`with_families`].
#[must_use = "the override ends when the guard is dropped"]
pub struct FamiliesGuard {
    previous: Option<Fonts>,
    /// The override lives on one thread, so the guard must drop there.
    _not_send: PhantomData<*const ()>,
}

impl Drop for FamiliesGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        // Fails only while this thread's locals are torn down: no measure can read the
        // override after that, so there is nothing to restore.
        OVERRIDE.try_with(|o| *o.borrow_mut() = previous).ok();
    }
}

/// Makes [`crate::measure`], [`crate::advance`], [`crate::ink`] and [`crate::font_epoch`] on this
/// thread use `sans` and `mono` (CSS family lists, as `Tx::set_font_families` takes them) for as
/// long as the returned guard lives, whatever the rest of the process has chosen. It is for tests:
/// ones that switch families run in parallel threads without seeing each other's.
///
/// ```
/// # use rune_core::tok::TextStyle;
/// # let style = TextStyle::new(14.0, 400.0);
/// let _families = rune_text::with_families("Inter", "IBM Plex Mono");
/// let (w, _) = rune_text::measure("let x = 1;", &[], style.mono(), None);
/// # assert!(w > 0.0);
/// ```
///
/// - The fonts are this thread's current ones (its active guard, else its own
///   [`crate::TextSystem`]'s fonts, else the process-wide ones); only the families are replaced.
///   Use [`with_fonts`] to replace the fonts as well.
/// - Dropping the guard restores what was in force before it, so guards nest with each other and
///   with [`with_fonts`]. Drop them in the reverse order they were made.
/// - While it lives, anything on this thread that would change what `measure` uses lands in the
///   override and nowhere else: a headless window's `Tx::set_font_families` (or a
///   `TextSystem::new` or `set_families`) moves this thread's `measure` and `font_epoch`, and
///   touches neither this thread's unscoped `TextSystem` state nor any other thread's. The window
///   itself follows the families chosen for windows as it always does. Outside a guard, a switch
///   updates this thread and the process-wide fallback seen by threads that never built a
///   [`crate::TextSystem`].
/// - `font_epoch` differs from the unscoped epoch, and from that of every other guard, so
///   caches keyed on it stay apart.
///
/// Prefer a guard over a closure so a test can hold it for its whole body, and it restores on
/// a panic.
pub fn with_families(sans: &str, mono: &str) -> FamiliesGuard {
    let scope = SCOPES.fetch_add(1, Ordering::Relaxed);
    let seeded = with_state(|slot| {
        let f = ensure_fonts(slot);
        Fonts {
            generation: f.generation + 1,
            fonts_generation: f.fonts_generation,
            fonts: f.fonts.clone(),
            families: (sans.to_owned(), mono.to_owned()),
            emoji_family: f.emoji_family.clone(),
            script_fallbacks: f.script_fallbacks.clone(),
            family_features: f.family_features.clone(),
            family_size_adjust: f.family_size_adjust.clone(),
            scope,
        }
    });
    let previous = OVERRIDE.with_borrow_mut(|o| o.replace(seeded));
    FamiliesGuard {
        previous,
        _not_send: PhantomData,
    }
}

/// Holds a thread-scoped font and family override; see [`with_fonts`].
#[must_use = "the override ends when the guard is dropped"]
pub struct FontsGuard {
    previous: Option<Fonts>,
    /// The override lives on one thread, so the guard must drop there.
    _not_send: PhantomData<*const ()>,
}

impl Drop for FontsGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        // Fails only while this thread's locals are torn down: no measure can read the
        // override after that, so there is nothing to restore.
        OVERRIDE.try_with(|o| *o.borrow_mut() = previous).ok();
    }
}

/// Makes [`crate::measure`], [`crate::advance`], [`crate::ink`] and [`crate::font_epoch`] on this
/// thread use `fonts` and `families` (the same arguments [`crate::TextSystem::new`] takes: font
/// slices replacing the built-in Inter when non-empty, and CSS family lists for the sans and mono
/// slots) for as long as the returned guard lives, whatever the rest of the process has built. It
/// is for tests and tools that measure without building a [`crate::TextSystem`], or that want a
/// temporary font scope that restores on return or panic.
///
/// ```
/// # use rune_core::tok::TextStyle;
/// # const MY_SANS: &[u8] = &[];
/// # const MY_MONO: &[u8] = &[];
/// # let style = TextStyle::new(14.0, 400.0);
/// let _fonts = rune_text::with_fonts(&[MY_SANS, MY_MONO], ("My Sans", "My Mono"));
/// let (w, _) = rune_text::measure("Hello", &[], style, None);
/// # assert!(w >= 0.0);
/// ```
///
/// - Dropping the guard restores what was in force before it, so guards nest with each other and
///   with [`with_families`]. Drop them in the reverse order they were made.
/// - While it lives, anything on this thread that would change what `measure` uses lands in the
///   override and nowhere else: a `TextSystem::new`, `set_families`, or headless window's
///   `Tx::set_font_families` moves this thread's `measure` and `font_epoch`, and touches neither
///   this thread's unscoped `TextSystem` state nor any other thread's.
/// - `font_epoch` differs from the unscoped epoch and from that of every other guard's, so caches
///   keyed on it stay apart.
pub fn with_fonts(fonts: &[&'static [u8]], families: (&str, &str)) -> FontsGuard {
    let scope = SCOPES.fetch_add(1, Ordering::Relaxed);
    let fonts_generation = with_state(|slot| match slot.as_ref() {
        Some(f) if f.fonts == fonts => f.fonts_generation,
        _ => next_fonts_generation(),
    });
    let seeded = Fonts {
        generation: 1,
        fonts_generation,
        fonts: fonts.to_vec(),
        families: (families.0.to_owned(), families.1.to_owned()),
        emoji_family: None,
        script_fallbacks: ScriptFallbackMap::new(),
        family_features: FamilyFeatureMap::new(),
        family_size_adjust: FamilySizeAdjustMap::new(),
        scope,
    };
    let previous = OVERRIDE.with_borrow_mut(|o| o.replace(seeded));
    FontsGuard {
        previous,
        _not_send: PhantomData,
    }
}
