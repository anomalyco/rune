//! Measuring text from a view or setup callback, for code that places things itself (table
//! columns, diagram nodes). While a window's or overlay's `setup` or view runs, its measures use
//! the window's own text system (`lend`).
//! Elsewhere each thread keeps one of its own, resolved in order: an active [`with_families`] or
//! [`with_fonts`] guard on this thread, else the fonts and families this thread's own most recent
//! [`TextSystem`] was given, else the process-wide ones from the latest unguarded [`TextSystem`]
//! (so worker threads that never build a [`TextSystem`] still inherit the app's `AppSpec::fonts`
//! and follow `Tx::set_font_families`). Same shaper, same fonts, same numbers.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::fonts::script_fonts::ScriptFallbackMap;
use super::{InlineBox, InlineBoxRun, RichLayoutOptions, Span, SpanStyle, TextSystem};

pub(crate) mod ink;
mod middle;
pub use ink::{TextInk, ink};
pub use middle::{MiddleFit, MiddleTruncate, fit_middle};
use rune_core::tok::TextStyle;

/// The primary font's `(ascent, descent)` per em for `style`, or `None` if unavailable.
#[doc(hidden)]
pub fn primary_extents(style: TextStyle) -> Option<(f32, f32)> {
    with_text(|t| t.primary_extents(style.family, style.weight, style.italic))
}

/// Printable-ASCII (`0x20..0x7f`) glyph advances in points at `scale = 1.0`, the widest advance,
/// and whether the resolved font face is fixed-pitch; `None` if printable ASCII spans more than
/// one font face. Reuses the lent window `TextSystem`'s cached `AsciiLine`.
#[doc(hidden)]
pub fn ascii_metrics(style: TextStyle) -> Option<([f32; 95], f32, bool)> {
    with_text(|t| t.ascii_line(style, 1.0, false).map(|a| (a.advance, a.widest, a.fixed_pitch)))
}

struct Fonts {
    /// Bumped by any change, of fonts, families, or preferred emoji family.
    generation: u64,
    /// The `generation` that last changed the fonts.
    fonts_generation: u64,
    fonts: Vec<&'static [u8]>,
    families: (String, String),
    emoji_family: Option<String>,
    script_fallbacks: ScriptFallbackMap,
    /// Zero for the process-wide state; a thread's own [`THREAD_FONTS`] or a [`with_families`] /
    /// [`with_fonts`] scope's own non-zero number otherwise.
    scope: u64,
}

static FONTS: Mutex<Option<Fonts>> = Mutex::new(None);
/// Lock-free mirror of the global (non-overridden, non-thread-local) font epoch so [`font_epoch`]
/// never acquires `FONTS` on the render hot path.
static GLOBAL_EPOCH: AtomicU64 = AtomicU64::new(0);
static SCOPES: AtomicU64 = AtomicU64::new(1);
/// Process-wide counter for `Fonts::fonts_generation` so a [`with_families`] or [`with_fonts`]
/// scope (or another thread's `TextSystem`) that loads different fonts never collides with the
/// global state's or another scope's font generation.
static FONTS_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_fonts_generation() -> u64 {
    FONTS_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Layouts kept between evictions (`end_commit`) and calls between worker `trim_unused` passes.
const EVICT_EVERY: u32 = 64;
const TRIM_EVERY: u16 = 256;

struct Measurer {
    generation: u64,
    fonts_generation: u64,
    text: TextSystem,
    calls: u32,
    trim_calls: Cell<u16>,
}

thread_local! {
    static MEASURER: RefCell<Option<Measurer>> = const { RefCell::new(None) };
    /// This thread's [`with_families`] or [`with_fonts`] state: a private copy that notes land in.
    static OVERRIDE: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    /// The fonts and families this thread's own [`TextSystem`]s were built or updated with.
    static THREAD_FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    /// The text system of the window or overlay whose setup or view is running on this thread (`lend`), if any.
    static LENT: RefCell<Option<TextSystem>> = const { RefCell::new(None) };
}

/// Drops this thread's fallback measurement `TextSystem` (when one was created) at rest.
/// The underlying font collection stays `Arc`-shared in `SharedDefaultFonts`, so a subsequent
/// out-of-view measurement rebuilds cheaply without re-parsing font files.
pub(crate) fn rest() {
    let dropped = MEASURER
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(dropped);
}

/// Runs `f` (a window's or overlay's `setup` or view) with [`measure`] and the rest using
/// `text`, the runtime's own text system, rather than this thread's copy. The copy loads every
/// font and fallback again (a title with one Arabic or emoji character costs 6-30 ms its first
/// time), and its shapes aren't the ones the window lays out. Moves `text` into thread-local
/// storage for the duration of `f` and restores it on return or unwind.
#[doc(hidden)]
pub fn lend<R>(text: &mut TextSystem, f: impl FnOnce() -> R) -> R {
    struct Restore<'a> {
        dest: &'a mut TextSystem,
        previous: Option<TextSystem>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let previous = self.previous.take();
            let returned = LENT.with_borrow_mut(|slot| std::mem::replace(slot, previous));
            if let Some(lent) = returned {
                *self.dest = lent;
            }
        }
    }
    let previous = LENT.with_borrow_mut(|slot| slot.replace(std::mem::replace(text, TextSystem::empty())));
    let _restore = Restore { dest: text, previous };
    f()
}

fn with_global<R>(f: impl FnOnce(&mut Option<Fonts>) -> R) -> R {
    match FONTS.lock() {
        Ok(mut slot) => {
            let before = slot.as_ref().map(epoch_of);
            let r = f(&mut slot);
            if let Some(after) = slot.as_ref().map(epoch_of) && Some(after) != before {
                GLOBAL_EPOCH.store(after, Ordering::Release);
            }
            r
        }
        Err(_) => f(&mut None),
    }
}

/// Runs `f` on the effective state this thread measures with: its override when a
/// [`with_families`] or [`with_fonts`] guard is alive, else this thread's own [`TextSystem`]
/// state once it has built one, else the process-wide one.
fn with_state<R>(f: impl FnOnce(&mut Option<Fonts>) -> R) -> R {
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
        scope: 0,
    })
}

fn apply_fonts(
    slot: &mut Option<Fonts>,
    fonts: &[&'static [u8]],
    families: (&str, &str),
    emoji_family: Option<&str>,
    script_fallbacks: &ScriptFallbackMap,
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
        })
    {
        return slot.as_ref().expect("same_fonts implies Some").fonts_generation;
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
        scope,
    });
    fonts_generation
}

/// Returns a read-only snapshot of `(fonts, (sans, mono), emoji_family)` currently active on
/// this thread (override -> thread-local -> process-wide), falling back to default families
/// without mutating global or thread-local state or bumping [`font_epoch`].
pub(crate) fn active_fonts_snapshot() -> (Vec<&'static [u8]>, (String, String), Option<String>) {
    with_state(|slot| match slot.as_ref() {
        Some(f) => (f.fonts.clone(), f.families.clone(), f.emoji_family.clone()),
        None => (Vec::new(), ("Inter".to_owned(), "ui-monospace".to_owned()), None),
    })
}

/// Called by every [`TextSystem::new`]; the next measurement uses these fonts.
pub(crate) fn note_fonts(fonts: &[&'static [u8]], families: (&str, &str)) {
    let (_, scripts) = super::fonts::script_fonts::chosen_snapshot();
    note_fonts_with_emoji(fonts, families, None, &scripts);
}

/// Called by [`TextSystem::for_window`]; the next measurement uses these fonts, families,
/// chosen emoji family, and script fallbacks without double-bumping `font_epoch`.
pub(crate) fn note_fonts_with_emoji(
    fonts: &[&'static [u8]],
    families: (&str, &str),
    emoji_family: Option<&str>,
    script_fallbacks: &ScriptFallbackMap,
) {
    if OVERRIDE.with_borrow(Option::is_some) {
        OVERRIDE.with_borrow_mut(|slot| {
            apply_fonts(slot, fonts, families, emoji_family, script_fallbacks, None, || 0);
        });
        return;
    }
    let global_fg = with_global(|slot| apply_fonts(slot, fonts, families, emoji_family, script_fallbacks, None, || 0));
    THREAD_FONTS.with_borrow_mut(|slot| {
        apply_fonts(slot, fonts, families, emoji_family, script_fallbacks, Some(global_fg), || SCOPES.fetch_add(1, Ordering::Relaxed));
    });
}

fn apply_families(slot: &mut Option<Fonts>, sans: &str, mono: &str) {
    let Some(f) = slot.as_mut() else { return };
    if f.families.0 != sans || f.families.1 != mono {
        f.generation += 1;
        f.families = (sans.to_owned(), mono.to_owned());
    }
}

/// Called by [`TextSystem::set_families`]; the next measurement uses these families.
pub(crate) fn note_families(sans: &str, mono: &str) {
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

/// Called by [`TextSystem::set_emoji_family`]; the next measurement uses this emoji family.
pub(crate) fn note_emoji_family(emoji_family: Option<&str>) {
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

/// Called by [`TextSystem::set_script_fallback`] / [`crate::set_script_fonts`]; the next
/// measurement uses these per-script fallback families.
pub(crate) fn note_script_fallbacks(map: &ScriptFallbackMap) {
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

/// Changes whenever the fonts, families, or preferred emoji family [`measure`] uses on this thread
/// change, as when an app calls [`crate::add_font`], `Tx::add_font`, `Tx::set_font_families`,
/// `Tx::set_emoji_family`, or this thread builds a [`TextSystem`] with different fonts. A cache of
/// measured sizes mixes it into its key.
///
/// A thread that has built its own [`TextSystem`] or holds a [`with_families`] or [`with_fonts`]
/// guard has an epoch in its own scope, distinct from the process-wide epoch and from other
/// guards, so caches keyed on it never mix scopes or invalidate on another thread's `TextSystem`.
pub fn font_epoch() -> u64 {
    if OVERRIDE.with_borrow(Option::is_none)
        && let Some(lent_epoch) = LENT.with(|cell| {
            cell.try_borrow().ok().and_then(|slot| {
                let t = slot.as_ref()?;
                (t.is_isolated() || t.has_measurer()).then(|| {
                    (3u64 << 62) | ((t.instance_id & 0x3FFF_FFFF) << 32) | (t.text_epoch() & 0xFFFF_FFFF)
                })
            })
        })
    {
        return lent_epoch;
    }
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

/// Cache stamp for [`ink`], combining [`font_epoch`] with the active lent [`TextSystem`]'s
/// identity and `text_epoch` so async fallback arrival invalidates live non-isolated windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct InkEpoch {
    font: u64,
    instance: u64,
    text: u64,
}

pub(super) fn ink_epoch() -> InkEpoch {
    let font = font_epoch();
    let (instance, text) = if OVERRIDE.with_borrow(Option::is_none) {
        LENT.with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|slot| slot.as_ref().map(|t| (t.instance_id, t.text_epoch())))
                .unwrap_or((0, 0))
        })
    } else {
        (0, 0)
    };
    InkEpoch { font, instance, text }
}

fn epoch_of(f: &Fonts) -> u64 {
    if f.scope == 0 { f.generation } else { 1 << 63 | f.scope << 32 | (f.generation & 0xFFFF_FFFF) }
}

/// Mixes the process-wide runtime face count into `base` without colliding across scopes.
fn combine_face_epoch(base: u64, faces: u64) -> u64 {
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

/// Makes [`measure`], [`advance`], [`ink`] and [`font_epoch`] on this thread use `sans` and
/// `mono` (CSS family lists, as `Tx::set_font_families` takes them) for as long as the returned
/// guard lives, whatever the rest of the process has chosen. It is for tests: ones that switch
/// families run in parallel threads without seeing each other's.
///
/// ```
/// # use rune_core::tok::TextStyle;
/// # let style = TextStyle::new(14.0, 400.0);
/// let _families = rune_text::with_families("Inter", "IBM Plex Mono");
/// let (w, _) = rune_text::measure("let x = 1;", &[], style.mono(), None);
/// # assert!(w > 0.0);
/// ```
///
/// - The fonts are this thread's current ones (its active guard, else its own [`TextSystem`]'s
///   fonts, else the process-wide ones); only the families are replaced. Use [`with_fonts`] to
///   replace the fonts as well.
/// - Dropping the guard restores what was in force before it, so guards nest with each other and
///   with [`with_fonts`]. Drop them in the reverse order they were made.
/// - While it lives, anything on this thread that would change what `measure` uses lands in the
///   override and nowhere else: a headless window's `Tx::set_font_families` (or a
///   `TextSystem::new` or `set_families`) moves this thread's `measure` and `font_epoch`, and
///   touches neither this thread's unscoped `TextSystem` state nor any other thread's. The window
///   itself follows the families chosen for windows as it always does. Outside a guard, a switch
///   updates this thread and the process-wide fallback seen by threads that never built a
///   [`TextSystem`].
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
            scope,
        }
    });
    let previous = OVERRIDE.with_borrow_mut(|o| o.replace(seeded));
    FamiliesGuard { previous, _not_send: PhantomData }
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

/// Makes [`measure`], [`advance`], [`ink`] and [`font_epoch`] on this thread use `fonts` and
/// `families` (the same arguments [`TextSystem::new`] takes: font slices replacing the built-in
/// Inter when non-empty, and CSS family lists for the sans and mono slots) for as long as the
/// returned guard lives, whatever the rest of the process has built. It is for tests and tools
/// that measure without building a [`TextSystem`], or that want a temporary font scope that
/// restores on return or panic.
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
/// - `font_epoch` differs from the unscoped epoch and from every other guard's, so caches keyed
///   on it stay apart.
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
        scope,
    };
    let previous = OVERRIDE.with_borrow_mut(|o| o.replace(seeded));
    FontsGuard { previous, _not_send: PhantomData }
}

/// The size in points of `text` (with `spans`, as `rune::rich` takes them) set in `style`,
/// wrapped at `max_width` points when given, as the runtime will lay it out. Widths round up
/// to a 64th of a point, as Chromium keeps a text run's width; heights are the lines' own, as a text lays out unless it asks for
/// `El::rounded_lines`. `max_width: Some(0.0)` gives the widest unbreakable run (CSS min-content).
///
/// The first call on a thread loads the fonts (a few milliseconds); later calls cost a hash
/// lookup when the same text was measured recently, or one shaping pass when not.
pub fn measure(text: &str, spans: &[Span], style: TextStyle, max_width: Option<f32>) -> (f32, f32) {
    measure_with(text, spans, style, max_width, RichLayoutOptions::default())
}

/// Visual lines of `text` laid out in `style` at `max_width` points: each line's UTF-8 byte
/// range (without trailing line-break characters) and its baseline offset from the top in points.
#[doc(hidden)]
pub fn measure_lines(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
) -> Vec<(std::ops::Range<usize>, f32)> {
    measure_lines_with(text, style, max_width, RichLayoutOptions::default())
}

/// Like [`measure_lines`], laid out with [`RichLayoutOptions`] (such as
/// [`RichLayoutOptions::wrap_anywhere`]).
#[doc(hidden)]
pub fn measure_lines_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<(std::ops::Range<usize>, f32)> {
    if text.is_empty() {
        return Vec::new();
    }
    with_text(|t| {
        if t.has_measurer() {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text, style, width, wrap, options.alignment(),
                options.line_height_mode_value(), true, options.mono_tab_columns_value(), 1.0,
            ) {
                let bytes = text.as_bytes();
                return m.lines.into_iter().map(|line| {
                    let mut r = line.bytes;
                    while r.end > r.start && matches!(bytes.get(r.end - 1), Some(b'\n' | b'\r')) {
                        r.end -= 1;
                    }
                    (r, line.baseline)
                }).collect();
            }
        }
        let l = t.layout_rich_with(text, &[], style, 1.0, max_width, options);
        l.lines()
            .map(|line| {
                let mut r = line.text_range();
                let bytes = text.as_bytes();
                while r.end > r.start && matches!(bytes.get(r.end - 1), Some(b'\n' | b'\r')) {
                    r.end -= 1;
                }
                (r, line.metrics().baseline)
            })
            .collect()
    })
}

/// [`measure`] laid out with [`RichLayoutOptions`], so text that an `El` draws with
/// `wrap_anywhere` measures to the lines it will actually take:
/// `measure_with(text, &[], style, Some(w), RichLayoutOptions::new().wrap_anywhere())`.
pub fn measure_with(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    measure_styled(text, spans, &[], style, max_width, options)
}

/// Like [`measure_with`], applying per-range [`SpanStyle`] font family and OpenType feature
/// overrides (matching `El::span_family` / `El::span_features` / `El::span_style`).
fn custom_width_wrap(max_width: Option<f32>, wrap_anywhere: bool) -> (crate::TextWidth, crate::PlainWrap) {
    match max_width {
        None => (crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap),
        Some(w) if w <= 0.0 => (
            crate::TextWidth::MinContent,
            if wrap_anywhere { crate::PlainWrap::Anywhere } else { crate::PlainWrap::Word },
        ),
        Some(w) => (
            crate::TextWidth::AtMost(w),
            if wrap_anywhere { crate::PlainWrap::Anywhere } else { crate::PlainWrap::Word },
        ),
    }
}

pub fn measure_styled(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    with_text(|t| {
        if t.has_measurer() && spans.is_empty() && span_styles.is_empty() {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text, style, width, wrap, options.alignment(),
                options.line_height_mode_value(), true, options.mono_tab_columns_value(), 1.0,
            ) {
                let w = if max_width.is_some() { m.width() } else { m.full_width() };
                return (crate::text_width(w), m.spec_height_px(style, 1.0, true, options.line_height_mode_value()));
            }
        }
        let l = t.layout_rich_styled(text, spans, span_styles, style, 1.0, max_width, options);
        // Spaces hanging past a wrapped line's end take no room, as the runtime measures them.
        let w = if max_width.is_some() { l.width() } else { l.full_width() };
        (crate::text_width(w), super::line_metrics::spec_height_with_mode(&l, style, 1.0, true, options.line_height_mode_value()))
    })
}

/// Like [`measure`], reserving fixed-size in-flow [`InlineBox`] slots at UTF-8 byte offsets
/// `boxes`, matching `El::inline`.
///
/// ```
/// use rune_core::tok::TextStyle;
/// use rune_text::{InlineAlign, InlineBox, measure_inline};
///
/// let style = TextStyle::new(14.0, 400.0);
/// let slot = InlineBox::new(40.0, 16.0).align(InlineAlign::TextCenter);
/// let (w, h) = measure_inline("Open  and edit it.", &[], &[(5, slot)], style, Some(240.0));
/// assert!(w > 40.0 && h >= 16.0);
/// ```
pub fn measure_inline(
    text: &str,
    spans: &[Span],
    boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
) -> (f32, f32) {
    measure_inline_with(text, spans, boxes, style, max_width, RichLayoutOptions::default())
}

/// Like [`measure_inline`], laid out with [`RichLayoutOptions`] (alignment, `wrap_anywhere`,
/// base direction).
///
/// ```
/// use rune_core::tok::TextStyle;
/// use rune_text::{InlineBox, RichLayoutOptions, measure_inline_with};
///
/// let style = TextStyle::new(14.0, 400.0);
/// let slot = InlineBox::new(32.0, 16.0);
/// let (w, h) = measure_inline_with(
///     "Open  now",
///     &[],
///     &[(5, slot)],
///     style,
///     Some(120.0),
///     RichLayoutOptions::new().wrap_anywhere(),
/// );
/// assert!(w > 0.0 && h >= 16.0);
/// ```
pub fn measure_inline_with(
    text: &str,
    spans: &[Span],
    boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    if boxes.is_empty() {
        return measure_with(text, spans, style, max_width, options);
    }
    let runs: Vec<InlineBoxRun> = boxes
        .iter()
        .map(|&(at, slot)| InlineBoxRun {
            at: at.min(u32::MAX as usize) as u32,
            slot,
            child: 0,
        })
        .collect();
    with_text(|t| {
        let l = t.layout_inline_with(text, spans, &runs, style, 1.0, max_width, options);
        let w = if max_width.is_some() { l.width() } else { l.full_width() };
        (crate::text_width(w), super::line_metrics::spec_height_with_mode(&l, style, 1.0, true, options.line_height_mode_value()))
    })
}

/// CSS's min-content and max-content widths of `text` (with `spans`) in `style`, in points and
/// unrounded, as a browser's automatic table layout reads a cell: its widest unbreakable run,
/// and its width on one line, neither counting the spaces that end a line.
pub fn content_widths(text: &str, spans: &[Span], style: TextStyle) -> (f32, f32) {
    with_text(|t| t.content_widths(text, spans, style))
}

/// Like [`content_widths`], laid out with [`RichLayoutOptions`] (for example `wrap_anywhere`,
/// `direction`, or `mono_tab_columns`).
pub fn content_widths_with(text: &str, spans: &[Span], style: TextStyle, options: RichLayoutOptions) -> (f32, f32) {
    with_text(|t| t.content_widths_with(text, spans, style, options))
}

/// Like [`content_widths_with`], applying per-range [`SpanStyle`] overrides.
pub fn content_widths_styled(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    style: TextStyle,
    options: RichLayoutOptions,
) -> (f32, f32) {
    with_text(|t| t.content_widths_styled(text, spans, span_styles, style, options))
}

/// The advance in points of `text` set on one line in `style`, unrounded: how much wider a row
/// of `El::advance_in` cells gets for it, to within a device pixel.
pub fn advance(text: &str, style: TextStyle) -> f32 {
    with_text(|t| {
        if let Some(m) = t.try_measure_custom(
            text, style, crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap,
            parley::Alignment::Start, crate::LineHeightMode::Relative, true,
            crate::DEFAULT_MONO_TAB_COLUMNS, 1.0,
        ) {
            return m.full_width();
        }
        t.layout_rich(text, &[], style, 1.0, None).full_width()
    })
}

/// Where each line of `text` starts (byte offsets), set in the sans family at `size` points and
/// `weight` and wrapped at `width` points, as the runtime lays it out: for a page's harness to
/// compare with the browser's own lines (`platform/web.rs`, `__runeLines`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn line_starts(text: &str, size: f32, weight: f32, width: f32) -> Vec<usize> {
    with_text(|t| {
        let l = t.layout_rich_with(text, &[], TextStyle::new(size, weight), 1.0, Some(width), RichLayoutOptions::default());
        l.lines().map(|line| line.text_range().start).collect()
    })
}

/// Runs `f` on this thread's text system, built from the fonts the app was given.
pub(super) fn with_text<R>(f: impl FnOnce(&mut TextSystem) -> R) -> R {
    // A view's measures use its window's text system, unless a `with_families` or `with_fonts`
    // guard asks for different ones. Borrowed in place; a re-entrant call sees the active borrow
    // and falls through to `MEASURER` instead of aliasing.
    let f = if OVERRIDE.with_borrow(Option::is_none) {
        match LENT.with(|cell| match cell.try_borrow_mut() {
            Ok(mut slot) => match slot.as_mut() {
                Some(text) => {
                    text.follow_full_faces();
                    Ok(f(text))
                }
                None => Err(f),
            },
            Err(_) => Err(f),
        }) {
            Ok(result) => return result,
            Err(f) => f,
        }
    } else {
        f
    };
    MEASURER.with_borrow_mut(|m| {
        let current = font_epoch();
        if m.as_ref().is_none_or(|m| m.generation != current) {
            let faces = crate::fonts::full_faces::count() as u64;
            let (base_epoch, fonts_generation, fonts, (sans, mono), emoji_family, script_fallbacks) = with_state(|slot| {
                let f = ensure_fonts(slot);
                (epoch_of(f), f.fonts_generation, f.fonts.clone(), f.families.clone(), f.emoji_family.clone(), f.script_fallbacks.clone())
            });
            let epoch = combine_face_epoch(base_epoch, faces);
            match m.as_mut() {
                // Only the families, emoji family, script fallbacks, or runtime-added faces changed: the loaded fonts stay.
                Some(m) if m.fonts_generation == fonts_generation => {
                    m.text.follow_full_faces();
                    m.text.apply_families(&sans, &mono);
                    m.text.apply_emoji_family(emoji_family.as_deref());
                    m.text.apply_script_fallbacks(&script_fallbacks);
                    m.generation = epoch;
                }
                _ => {
                    let mut text = TextSystem::new_local(&fonts, (&sans, &mono));
                    text.apply_emoji_family(emoji_family.as_deref());
                    text.apply_script_fallbacks(&script_fallbacks);
                    *m = Some(Measurer { generation: epoch, fonts_generation, text, calls: 0, trim_calls: Cell::new(0) });
                }
            }
        }
        let m = m.as_mut().expect("set above");
        m.calls = m.calls.wrapping_add(1);
        if m.calls.is_multiple_of(EVICT_EVERY) { m.text.end_commit(); }
        let trim_next = m.trim_calls.get().wrapping_add(1);
        let do_trim = trim_next >= TRIM_EVERY;
        m.trim_calls.set(if do_trim { 0 } else { trim_next });
        if do_trim { m.text.trim_unused(); }
        f(&mut m.text)
    })
}

#[cfg(test)]
mod tests;
