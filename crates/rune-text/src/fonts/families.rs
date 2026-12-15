//! The families behind the sans and mono slots, and changing them while text is cached.

use std::cell::RefCell;

use parley::{FontFamilyName, Layout, PositionedLayoutItem};
use rune_core::tok::Family;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

use crate::{Ink, TextLayout, TextSystem, family_list, is_hidden_size, measure, named_list, named_list_uses_system_mono, names_system_mono};

#[derive(Default)]
struct Chosen {
    epoch: u64,
    families: Option<(String, String)>,
    emoji: Option<Option<String>>,
}

thread_local! {
    /// The families and emoji family last chosen for every window (`Tx::set_font_families`,
    /// `Tx::set_emoji_family`), numbered by change. Windows and overlays share the main thread;
    /// each text system follows on its next frame.
    static CHOSEN: RefCell<Chosen> = const { RefCell::new(Chosen { epoch: 0, families: None, emoji: None }) };
}

/// Normalizes an optional emoji family name: trims surrounding whitespace and turns empty strings
/// into `None`.
#[doc(hidden)]
pub fn normalize_emoji_family(family: Option<&str>) -> Option<String> {
    family.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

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
pub(crate) fn slots(sans: &str, mono: &str) -> (String, String) {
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

impl TextSystem {
    /// A window's or overlay's text system: in the families chosen for every window when the
    /// app has chosen, else in `families`. Opening one after a switch then never sends
    /// [`measure`](super::measure) back to the launch families.
    #[doc(hidden)]
    pub fn for_window(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        CHOSEN.with_borrow(|chosen| {
            let families = chosen.families.as_ref().map_or(families, |(sans, mono)| (sans.as_str(), mono.as_str()));
            let emoji = chosen.emoji.as_ref().and_then(|e| e.as_deref());
            let (_, scripts) = super::script_fonts::chosen_snapshot();
            let (_, family_feats) = super::family_features::chosen_snapshot();
            measure::note_fonts_with_emoji(fonts, families, emoji, &scripts, &family_feats);
            let mut text = TextSystem::new_local(fonts, families);
            text.apply_emoji_family(emoji);
            text.chosen = chosen.epoch;
            text
        })
    }

    /// Builds a child-surface [`TextSystem`] (such as an anchored popup owned by a parent window)
    /// inheriting the app's currently registered fonts, families, and emoji preference without
    /// calling `measure::note_fonts*`, so opening a child surface never overwrites custom fonts or
    /// bumps [`measure::font_epoch`].
    #[doc(hidden)]
    pub fn for_child_surface() -> Self {
        let (fonts, snap_families, snap_emoji) = measure::active_fonts_snapshot();
        CHOSEN.with_borrow(|chosen| {
            let families = chosen.families.as_ref().map_or(
                (snap_families.0.as_str(), snap_families.1.as_str()),
                |(sans, mono)| (sans.as_str(), mono.as_str()),
            );
            let emoji = match chosen.emoji.as_ref() {
                Some(explicit) => explicit.as_deref(),
                None => snap_emoji.as_deref(),
            };
            let mut text = TextSystem::new_local(&fonts, families);
            text.apply_emoji_family(emoji);
            text.chosen = chosen.epoch;
            text
        })
    }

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
            measure::note_emoji_family(next.as_deref());
        }
        self.apply_emoji_family(next.as_deref());
        true
    }

    /// Updates this text system's preferred emoji family without touching measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn apply_emoji_family(&mut self, family: Option<&str>) {
        let next = normalize_emoji_family(family);
        if self.preferred_emoji == next {
            return;
        }
        self.preferred_emoji = next;
        self.drop_shaped();
    }

    /// Puts `sans` and `mono` (CSS lists, as `AppSpec::families` takes them) behind the slots.
    /// Styles name slots, not families, so every `Family::Sans` and `Family::Mono` text follows.
    /// Every layout shaped in the old families goes, and [`measure`] follows
    /// too. Glyphs stay in the atlas under their own font's key until they age out. A family
    /// that isn't registered or installed falls back as it would at launch. Returns false,
    /// dropping nothing, when the slots already hold these families.
    pub fn set_families(&mut self, sans: &str, mono: &str) -> bool {
        if self.families.0 == sans && self.families.1 == mono {
            return false;
        }
        if !self.isolated {
            measure::note_families(sans, mono);
        }
        self.apply_families(sans, mono);
        true
    }

    /// Updates this text system's slots without touching measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn apply_families(&mut self, sans: &str, mono: &str) {
        if self.families.0 == sans && self.families.1 == mono {
            return;
        }
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);
        self.load_installed(sans);
        self.load_installed(mono);
        self.families = (sans.to_owned(), mono.to_owned());
        (self.sans, self.mono) = slots(sans, mono);
        self.slot_system_mono = [names_system_mono(sans), names_system_mono(mono)];
        self.sync_cjk_fallbacks();
        self.load_slot_fallbacks();
        self.drop_shaped();
    }

    /// Whether shaping `family` (with `has_mono_span` inline mono spans) can resolve
    /// `ui-monospace` and therefore needs the platform's system monospace families loaded.
    pub(crate) fn needs_system_mono(&self, family: rune_core::tok::Family, has_mono_span: bool) -> bool {
        family == rune_core::tok::Family::SystemMono
            || (self.slot_system_mono[1] && (family == rune_core::tok::Family::Mono || has_mono_span))
            || (self.slot_system_mono[0] && matches!(family, rune_core::tok::Family::Sans | rune_core::tok::Family::Named(_)))
            || matches!(family, rune_core::tok::Family::Named(list) if named_list_uses_system_mono(list))
    }

    /// Generation counter incremented whenever [`Self::drop_shaped`] clears shaped caches (font
    /// families, runtime faces, async fallbacks, script fallbacks, emoji family, or language
    /// changes). Retained text layouts from an older epoch must be re-shaped.
    #[doc(hidden)]
    #[inline]
    pub fn text_epoch(&self) -> u64 {
        self.shaped_epoch
    }

    /// Synchronizes global language and script-fallback changes before layout checks
    /// [`Self::text_epoch`], so commits that reuse every text node still observe updates made
    /// through [`crate::set_language`] or [`crate::set_script_fonts`].
    #[doc(hidden)]
    pub fn sync_external_fonts(&mut self) {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
    }

    /// Composite single-branch check across all global font/language/feature/fallback epochs,
    /// collapsing five per-call `follow_*` checks into one predicted-not-taken branch on the warm
    /// layout path.
    #[inline(always)]
    pub(crate) fn follow_global_epochs(&mut self) {
        if self.isolated {
            return;
        }
        let diff = (super::language::epoch() ^ self.language_epoch)
            | (super::script_fonts::chosen_epoch() ^ self.script_fonts_epoch)
            | (super::family_features::chosen_epoch() ^ self.family_features_epoch)
            | (super::lazy_pua::reg_epoch() ^ self.lazy_pua_reg_epoch)
            | (super::on_demand::reg_epoch() ^ self.on_demand_reg_epoch)
            | (super::on_demand::fallback_epoch() ^ self.on_demand_fallback_epoch);
        if diff != 0 {
            self.follow_global_epochs_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn follow_global_epochs_cold(&mut self) {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        self.follow_lazy_pua_registration();
        self.follow_on_demand();
    }

    fn clear_non_paragraph_shaped_caches(&mut self) {
        self.has_unresolved_fallback = false;
        self.layouts.clear();
        self.grid_layouts.clear();
        self.shapes.clear();
        self.superseded.clear();
        self.elisions.clear();
        self.runs.clear();
        self.ascii.clear();
        self.tabular.clear();
        self.last_paragraphs = None;
        self.primary_traks.clear();
        self.primary_axes.clear();
        self.primary_family_features.clear();
        self.family_feature_blobs.clear();
        self.glyph_cache.clear();
    }

    /// Drops every layout, run and measurement shaped so far, for new families or a new
    /// language. Glyphs stay in the atlas under their own font's key until they age out.
    pub(crate) fn drop_shaped(&mut self) {
        self.shaped_epoch = self.shaped_epoch.wrapping_add(1);
        self.fallback_chain = (self.shaped_epoch, self.shaped_epoch);
        self.clear_non_paragraph_shaped_caches();
        self.paragraphs.clear();
    }

    /// Advances `shaped_epoch` and clears non-paragraph shaped caches after an additive system
    /// fallback font registration, retaining `self.paragraphs` and extending `fallback_chain` so
    /// unaffected paragraphs can be promoted or partially refreshed instead of rebuilt.
    pub(crate) fn invalidate_for_system_fallback(&mut self) {
        let prev = self.shaped_epoch;
        let next = prev.wrapping_add(1);
        self.shaped_epoch = next;
        if next > prev {
            if self.fallback_chain.1 == prev {
                self.fallback_chain.1 = next;
            } else {
                self.fallback_chain = (prev, next);
            }
        } else {
            self.fallback_chain = (next, next);
        }
        self.clear_non_paragraph_shaped_caches();
    }

    /// Whether `epoch` is strictly older than `self.shaped_epoch` and separated from it solely by
    /// consecutive additive system fallback registrations (`invalidate_for_system_fallback`).
    #[inline]
    pub(crate) fn is_system_fallback_epoch(&self, epoch: u64) -> bool {
        let (base, head) = self.fallback_chain;
        head == self.shaped_epoch && base < head && epoch >= base && epoch < head
    }

    /// Drops shaped caches after synchronous fallback registration only when an earlier layout in
    /// this epoch produced `.notdef` glyphs or deferred an async fallback lookup.
    pub(crate) fn drop_shaped_if_unresolved(&mut self) {
        if self.has_unresolved_fallback {
            self.invalidate_for_system_fallback();
        }
        self.sync_fonts_gauge();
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
            || self.full_faces_behind()
            || (self.lazy_pua_behind() && self.has_unresolved_fallback)
            || self.on_demand_behind()
            || self.async_fallbacks_ready()
    }

    /// Takes up the families and emoji family chosen since it last looked; true when either
    /// changed.
    #[doc(hidden)]
    pub fn follow_chosen(&mut self) -> bool {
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
                c |= self.set_families(sans, mono);
            }
            if let Some(emoji) = chosen.emoji.as_ref() {
                c |= self.set_emoji_family(emoji.as_deref());
            }
            c
        });
        changed |= self.follow_script_fonts();
        changed |= self.follow_family_features();
        changed |= self.follow_lazy_pua_registration();
        changed |= self.follow_on_demand();
        changed
    }

    /// The first available family name in the collection that `family` resolves to, following the
    /// same `named_list` / `family_list` fallback stack shaping uses. Used when a text node has no
    /// shaped glyph runs (empty text) or is secure.
    pub fn resolved_family(&self, family: Family) -> Option<String> {
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mut collection = self.font_cx.collection.clone();
        let mut find = |f: FontFamilyName<'_>| -> Option<String> {
            let id = match f {
                FontFamilyName::Named(name) => self.family_aliases.resolve_id(&mut collection, &name),
                FontFamilyName::Generic(generic) => collection.generic_families(generic).next(),
            }?;
            collection.family_name(id).map(str::to_owned)
        };
        let resolved = match family {
            Family::Sans => family_list(&self.sans, system, &self.sans).into_iter().find_map(&mut find),
            Family::Mono => family_list(&self.mono, system, &self.sans).into_iter().find_map(&mut find),
            Family::Named(list) => named_list(list, system)
                .into_iter()
                .chain(family_list(&self.sans, system, &self.sans))
                .find_map(&mut find),
            Family::SystemMono => system
                .iter()
                .map(|name| FontFamilyName::named(name.as_str()))
                .chain(family_list(&self.mono, system, &self.sans))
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
pub fn resolved_family_of(layout: &TextLayout) -> Option<String> {
    match layout {
        TextLayout::Single(l) => layout_resolved_family(l),
        TextLayout::Columns(c) => layout_resolved_family(&c.layout),
        TextLayout::Custom(_) => None,
        TextLayout::Paragraphs(p) => p
            .paragraphs
            .iter()
            .filter(|para| para.is_shaped())
            .find_map(|para| layout_resolved_family(&para.layout)),
    }
}

fn layout_resolved_family(layout: &Layout<Ink>) -> Option<String> {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            if is_hidden_size(gr.run().font_size()) {
                continue;
            }
            let font = gr.run().font();
            if let Some(name) = FontRef::from_index(font.data.as_ref(), font.index).ok().and_then(|f| font_family_name(&f)) {
                return Some(name);
            }
        }
    }
    None
}

fn font_family_name(font: &FontRef<'_>) -> Option<String> {
    let pick = |id| {
        font.localized_strings(id)
            .english_or_first()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    };
    pick(StringId::TYPOGRAPHIC_FAMILY_NAME).or_else(|| pick(StringId::FAMILY_NAME))
}
