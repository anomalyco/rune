//! The families behind the sans and mono slots, and changing them while text is cached.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::tok::Family;
use rune_font::{FontRef, name_id};

use super::FontState;
use super::measure_scope;
use super::shaped_runs::ShapedLayoutRuns;
use crate::fonts::css::FontFamilyName;
use crate::fonts::system_fonts::{family_list, named_list, named_list_uses_system_mono, names_system_mono};

/// Cache-line-isolated counter packing the monotonic global font epoch (low 48 bits, starting at
/// `1`) and active scoped thread-local override count (high 16 bits).
///
/// When no TLS override is active, `TextSystem::follow_global_epochs` validates all global font,
/// language, script, feature, lazy-PUA, and on-demand epochs with one `Relaxed` load and compare
/// against `self.layouts.last_global_epoch()` (whose high 16 bits are always `0`). While any TLS
/// override is active, the high 16 bits are non-zero so every call enters the cold sync path.
#[repr(align(64))]
struct AlignedAtomicU64(AtomicU64);

pub const TLS_OVERRIDE_SHIFT: u32 = 48;
pub const EPOCH_MASK: u64 = (1u64 << TLS_OVERRIDE_SHIFT) - 1;
static GLOBAL_FONT_EPOCH: AlignedAtomicU64 = AlignedAtomicU64(AtomicU64::new(1));

/// Advances the low 48-bit epoch in place, skipping `0` on wrap so `0` remains reserved as the
/// dirty sentinel and increments can never carry into the high 16-bit TLS override count.
#[inline]
pub const fn next_epoch_low(cur: u64) -> u64 {
    let next = (cur & EPOCH_MASK).wrapping_add(1) & EPOCH_MASK;
    if next == 0 { 1 } else { next }
}

#[inline(always)]
pub fn global_font_epoch_relaxed() -> u64 {
    GLOBAL_FONT_EPOCH.0.load(Ordering::Relaxed)
}

#[inline]
pub fn bump_global_font_epoch() {
    GLOBAL_FONT_EPOCH
        .0
        .try_update(Ordering::Release, Ordering::Relaxed, |cur| {
            Some((cur & !EPOCH_MASK) | next_epoch_low(cur))
        })
        .ok();
}

#[inline]
pub fn enter_tls_font_override() {
    GLOBAL_FONT_EPOCH
        .0
        .try_update(Ordering::Release, Ordering::Relaxed, |cur| {
            let count = ((cur >> TLS_OVERRIDE_SHIFT) as u16).saturating_add(1);
            Some((u64::from(count) << TLS_OVERRIDE_SHIFT) | (cur & EPOCH_MASK))
        })
        .ok();
}

#[inline]
pub fn exit_tls_font_override() {
    // Decrement the active TLS override count (staying fail-closed at `u16::MAX` if saturated so
    // it can never wrap or falsely clear to `0`) and advance the low 48-bit epoch atomically.
    GLOBAL_FONT_EPOCH
        .0
        .try_update(Ordering::Release, Ordering::Relaxed, |cur| {
            let count = (cur >> TLS_OVERRIDE_SHIFT) as u16;
            let next_count = if count == u16::MAX {
                u16::MAX
            } else {
                count.saturating_sub(1)
            };
            Some((u64::from(next_count) << TLS_OVERRIDE_SHIFT) | next_epoch_low(cur))
        })
        .ok();
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn tls_font_override_count() -> u32 {
    (GLOBAL_FONT_EPOCH.0.load(Ordering::Relaxed) >> TLS_OVERRIDE_SHIFT) as u32
}

#[derive(Default)]
struct Chosen {
    epoch: u64,
    families: Option<(String, String)>,
    emoji: Option<Option<String>>,
}

rune_core::tls::thread_local! {
    /// The families and emoji family last chosen for every window (`Tx::set_font_families`,
    /// `Tx::set_emoji_family`), numbered by change. Windows and overlays share the main thread;
    /// each text system follows on its next frame.
    static CHOSEN: RefCell<Chosen> = const { RefCell::new(Chosen { epoch: 0, families: None, emoji: None }) };
}

pub use rune_text_types::font_types::normalize_emoji_family;

/// Chooses `sans` and `mono` for every window on this thread. Choosing the families already
/// chosen changes nothing.
#[doc(hidden)]
pub fn choose_families(sans: &str, mono: &str) {
    CHOSEN.with_borrow_mut(|chosen| {
        if chosen.families.as_ref().is_none_or(|(s, m)| s != sans || m != mono) {
            chosen.epoch += 1;
            chosen.families = Some((sans.to_owned(), mono.to_owned()));
        }
    });
}

/// Chooses the preferred emoji family for every window on this thread. Passing `None` or an empty
/// string restores the system emoji fallback. Choosing the value already chosen changes nothing.
#[doc(hidden)]
pub fn choose_emoji_family(family: Option<&str>) {
    let next = normalize_emoji_family(family);
    CHOSEN.with_borrow_mut(|chosen| {
        if chosen.emoji.as_ref().is_none_or(|current| *current != next) {
            chosen.epoch += 1;
            chosen.emoji = Some(next);
        }
    });
}

/// The slot strings for `sans` and `mono`. On web, slots end in whichever bundled faces
/// (`embedded-sans` / `embedded-mono`) are enabled before falling through to browser/system
/// fonts; omitted bundled families pass straight through to browser/system fallback.
pub fn slots(sans: &str, mono: &str) -> (String, String) {
    if cfg!(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")) {
        super::web_fallback::web_slot_families(
            sans,
            mono,
            cfg!(feature = "embedded-sans"),
            cfg!(feature = "embedded-mono"),
        )
    } else {
        (sans.to_owned(), mono.to_owned())
    }
}

/// Resolves the active chosen families and emoji override for a new window/overlay and notifies
/// `measure_scope`, returning `((sans, mono), emoji, chosen_epoch)`.
pub fn chosen_for_window(
    fonts: &[&'static [u8]],
    families: (&str, &str),
) -> ((String, String), Option<String>, u64) {
    CHOSEN.with_borrow(|chosen| {
        let families = chosen
            .families
            .as_ref()
            .map_or(families, |(sans, mono)| (sans.as_str(), mono.as_str()));
        let emoji = chosen.emoji.as_ref().and_then(|e| e.as_deref());
        let (_, scripts) = super::script_fonts::chosen_snapshot();
        let (_, family_feats) = super::family_features::chosen_snapshot();
        let (_, family_sizes) = super::family_size_adjust::chosen_snapshot();
        measure_scope::note_fonts_with_emoji(fonts, families, emoji, &scripts, &family_feats, &family_sizes);
        (
            (families.0.to_owned(), families.1.to_owned()),
            emoji.map(str::to_owned),
            chosen.epoch,
        )
    })
}

/// Resolves the active fonts, chosen families, and emoji override for a child surface without
/// calling `measure_scope::note_fonts*`.
pub fn chosen_for_child_surface(
) -> (Vec<&'static [u8]>, (String, String), Option<String>, u64) {
    let (fonts, snap_families, snap_emoji) = measure_scope::active_fonts_snapshot();
    CHOSEN.with_borrow(|chosen| {
        let families = chosen.families.as_ref().map_or(
            (snap_families.0.as_str(), snap_families.1.as_str()),
            |(sans, mono)| (sans.as_str(), mono.as_str()),
        );
        let emoji = match chosen.emoji.as_ref() {
            Some(explicit) => explicit.as_deref(),
            None => snap_emoji.as_deref(),
        };
        (
            fonts,
            (families.0.to_owned(), families.1.to_owned()),
            emoji.map(str::to_owned),
            chosen.epoch,
        )
    })
}

impl FontState {

    /// The sans and mono slots' families (CSS lists), as [`TextSystem::new`] or
    /// [`Self::set_families`] named them.
    pub fn families(&self) -> (&str, &str) {
        (&self.families.0, &self.families.1)
    }

    /// The opt-in preferred emoji font family ([`Self::set_emoji_family`]), or `None` when
    /// emoji fall back to selected colour fonts in the active stack and the system emoji font.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert_eq!(text.emoji_family(), None);
    /// text.set_emoji_family(Some("Twemoji"));
    /// assert_eq!(text.emoji_family(), Some("Twemoji"));
    /// ```
    pub fn emoji_family(&self) -> Option<&str> {
        self.preferred_emoji.as_deref()
    }

    /// Sets an opt-in preferred emoji font family (or comma-separated CSS family list) tried first
    /// for emoji graphemes (`Emoji_Presentation`, `U+FE0F`, ZWJ sequences, keycaps, skin tones,
    /// and regional-indicator flags) across every text slot (`Family::Sans`, `Family::Mono`,
    /// `Family::SystemMono`, `Family::Named`, and inline mono spans).
    ///
    /// Precedence for emoji graphemes is: this explicit `emoji_family` first, then any colour
    /// emoji font explicitly named in the active family stack, then the lazily loaded system emoji
    /// font, then the active text stack. Plain text symbols without `U+FE0F` (such as `❤` or
    /// `☺\u{FE0E}`) never use `emoji_family` and keep their monochrome text faces. When
    /// `emoji_family` covers every emoji in a string, the system emoji font is not loaded.
    ///
    /// Pass `None` or an empty / whitespace-only string to clear the override and restore default
    /// emoji fallback. Drops shaped layouts and advances [`crate::font_epoch`] and
    /// [`crate::measure`] only when the normalized value changes; returns `false` when unchanged.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert!(text.set_emoji_family(Some("Twemoji")));
    /// assert!(!text.set_emoji_family(Some("Twemoji")));
    /// assert!(text.set_emoji_family(None));
    /// assert_eq!(text.emoji_family(), None);
    /// ```
    pub fn set_emoji_family(&mut self, family: Option<&str>) -> bool {
        let next = normalize_emoji_family(family);
        if self.preferred_emoji == next {
            return false;
        }
        if !self.isolated {
            measure_scope::note_emoji_family(next.as_deref());
        }
        self.apply_emoji_family(next.as_deref());
        true
    }

    /// Updates this text system's preferred emoji family without touching measurement state, for
    /// `measure::with_text`'s thread-local measurer.
    pub fn apply_emoji_family(&mut self, family: Option<&str>) {
        let next = normalize_emoji_family(family);
        if self.preferred_emoji == next {
            return;
        }
        self.preferred_emoji = next;
        self.drop_shaped();
    }

    /// Puts `sans` and `mono` (CSS lists, as `AppSpec::families` takes them) behind the slots.
    /// Styles name slots, not families, so every `Family::Sans` and `Family::Mono` text follows.
    /// Every layout shaped in the old families goes, and [`crate::measure`] follows
    /// too. Glyphs stay in the atlas under their own font's key until they age out. A family
    /// that isn't registered or installed falls back as it would at launch. Returns false,
    /// dropping nothing, when the slots already hold these families.
    pub fn set_families(&mut self, slot_sans: &mut String, slot_mono: &mut String, sans: &str, mono: &str) -> bool {
        if self.families.0 == sans && self.families.1 == mono {
            return false;
        }
        if !self.isolated {
            measure_scope::note_families(sans, mono);
        }
        self.apply_families(slot_sans, slot_mono, sans, mono);
        true
    }

    /// Updates this text system's slots without touching measurement state, for
    /// `measure::with_text`'s thread-local measurer.
    pub fn apply_families(&mut self, slot_sans: &mut String, slot_mono: &mut String, sans: &str, mono: &str) {
        if self.families.0 == sans && self.families.1 == mono {
            return;
        }
        let _warm = rune_text_types::profile::TextStageScope::enter(rune_text_types::profile::TextStage::Warm);
        self.load_installed((slot_sans.as_str(), slot_mono.as_str()), sans);
        self.load_installed((slot_sans.as_str(), slot_mono.as_str()), mono);
        self.families = (sans.to_owned(), mono.to_owned());
        (*slot_sans, *slot_mono) = slots(sans, mono);
        self.slot_system_mono = [names_system_mono(sans), names_system_mono(mono)];
        self.sync_cjk_fallbacks((slot_sans.as_str(), slot_mono.as_str()));
        self.load_slot_fallbacks((slot_sans.as_str(), slot_mono.as_str()));
        self.drop_shaped();
    }

    /// Whether shaping `family` (with `has_mono_span` inline mono spans) can resolve
    /// `ui-monospace` and therefore needs the platform's system monospace families loaded.
    pub fn needs_system_mono(&self, family: rune_core::tok::Family, has_mono_span: bool) -> bool {
        family == rune_core::tok::Family::SystemMono
            || (self.slot_system_mono[1] && (family == rune_core::tok::Family::Mono || has_mono_span))
            || (self.slot_system_mono[0] && matches!(family, rune_core::tok::Family::Sans | rune_core::tok::Family::Named(_)))
            || matches!(family, rune_core::tok::Family::Named(list) if named_list_uses_system_mono(list))
    }

    /// Synchronizes global language and script-fallback changes before layout checks
    /// [`Self::text_epoch`], so commits that reuse every text node still observe updates made
    /// through [`crate::set_language`] or [`crate::set_script_fonts`].
    #[doc(hidden)]
    pub fn sync_external_fonts(&mut self) {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        self.follow_family_size_adjust();
    }

    /// Single-load check across all global font/language/feature/fallback epochs and active TLS
    /// overrides, collapsing five per-call `follow_*` checks into one `Relaxed` load and
    /// predicted-not-taken branch on the warm layout path.
    #[inline(always)]
    pub fn follow_global_epochs(&mut self, last_global_epoch: u64) -> Option<u64> {
        if self.isolated || last_global_epoch == global_font_epoch_relaxed() {
            return None;
        }
        Some(self.follow_global_epochs_cold())
    }

    #[cold]
    #[inline(never)]
    fn follow_global_epochs_cold(&mut self) -> u64 {
        // Acquire-load before syncing so any mutation whose Release bump preceded this load is
        // observed, while any concurrent bump after this load stays > `raw` for the next call.
        let raw = GLOBAL_FONT_EPOCH.0.load(Ordering::Acquire);
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        self.follow_family_size_adjust();
        self.follow_lazy_pua_registration();
        self.follow_on_demand();
        // Only cache `raw` when no scoped TLS override was active (high 16 bits == 0); otherwise
        // reset to `0` so the warm fast path stays bypassed until all overrides drop.
        if (raw >> TLS_OVERRIDE_SHIFT) == 0 { raw } else { 0 }
    }

    /// Whether families, the emoji family, or runtime faces changed since this text system last
    /// followed them.
    #[doc(hidden)]
    pub fn families_behind(&self) -> bool {
        if self.isolated {
            return self.full_faces_behind() || self.async_fallbacks_ready();
        }
        CHOSEN.with_borrow(|chosen| chosen.epoch != self.chosen)
            || self.script_fonts_behind()
            || self.family_features_behind()
            || self.family_size_adjust_behind()
            || self.full_faces_behind()
            || (self.lazy_pua_behind() && self.has_unresolved_fallback)
            || self.on_demand_behind()
            || self.async_fallbacks_ready()
    }

    /// Takes up the families and emoji family chosen since it last looked; true when either
    /// changed.
    #[doc(hidden)]
    pub fn follow_chosen(&mut self, slot_sans: &mut String, slot_mono: &mut String) -> bool {
        if self.isolated {
            return false;
        }
        let mut changed = CHOSEN.with_borrow(|chosen| {
            if chosen.epoch == self.chosen {
                return false;
            }
            self.chosen = chosen.epoch;
            let mut c = false;
            if let Some((sans, mono)) = chosen.families.as_ref() {
                c |= self.set_families(slot_sans, slot_mono, sans, mono);
            }
            if let Some(emoji) = chosen.emoji.as_ref() {
                c |= self.set_emoji_family(emoji.as_deref());
            }
            c
        });
        changed |= self.follow_script_fonts();
        changed |= self.follow_family_features();
        changed |= self.follow_family_size_adjust();
        changed |= self.follow_lazy_pua_registration();
        changed |= self.follow_on_demand();
        changed
    }

    /// The first available family name in the collection that `family` resolves to, following the
    /// same `named_list` / `family_list` fallback stack shaping uses. Used when a text node has no
    /// shaped glyph runs (empty text) or is secure.
    pub fn resolved_family(&self, slot: (&str, &str), family: Family) -> Option<String> {
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mut find = |f: FontFamilyName<'_>| -> Option<String> {
            let id = match f {
                FontFamilyName::Named(name) => self.family_aliases.resolve_id(&self.fonts, &name),
                FontFamilyName::Generic(generic) => self.fonts.generic_families(generic).into_iter().next(),
            }?;
            self.fonts.family_name(id).map(|s| s.to_string())
        };
        let resolved = match family {
            Family::Sans => family_list(slot.0, system, slot.0).into_iter().find_map(&mut find),
            Family::Mono => family_list(slot.1, system, slot.0).into_iter().find_map(&mut find),
            Family::Named(list) => named_list(list, system)
                .into_iter()
                .chain(family_list(slot.0, system, slot.0))
                .find_map(&mut find),
            Family::SystemMono => system
                .iter()
                .map(|name| FontFamilyName::named(name.as_str()))
                .chain(family_list(slot.1, system, slot.0))
                .find_map(&mut find),
        };
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        if resolved.is_none() {
            return super::platform_face::FAMILY
                .iter()
                .copied()
                .map(FontFamilyName::named)
                .find_map(&mut find);
        }
        resolved
    }
}

/// The OpenType family name of the first visible shaped run in `layout` (`TypographicFamily`,
/// falling back to `Family`), or `None` when `layout` has no visible glyph runs.
pub fn layout_resolved_family(layout: &impl ShapedLayoutRuns) -> Option<String> {
    if crate::fonts::WEB_PLATFORM_TEXT {
        let mut any = false;
        layout.for_each_visible_run(|_, _, _, _| {
            any = true;
            ControlFlow::Break(())
        });
        return any.then(|| super::web_fallback::PLATFORM_FAMILY_NAME.to_owned());
    }
    let mut resolved = None;
    layout.for_each_visible_run(|_, _, blob, index| {
        if let Some(name) = FontRef::from_index(blob.as_ref(), index).ok().and_then(|f| font_family_name(&f)) {
            resolved = Some(name);
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    resolved
}

fn font_family_name(font: &FontRef<'_>) -> Option<String> {
    let names = font.name().ok()?;
    let pick = |id| {
        names
            .localized_strings(id)
            .english_or_first()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    };
    pick(name_id::TYPO_FAMILY).or_else(|| pick(name_id::FAMILY))
}
