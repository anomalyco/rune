//! Keyboard modifier and key-symbol font stack resolution (`Route::Keyboard`).
//!
//! Some monospace fonts map keyboard glyphs (`⌘`, `⇧`, `⌥`, `⌃`, `⏎`, `⌫`, `⎋`, `⇥`, `⇪`)
//! into narrow cell-fitted boxes that draw tall, thin, and off the baseline. Routing dedicated
//! keyboard symbol clusters in proportional UI text and inline code spans through the platform's
//! UI symbol face (`.SF NS` / `.SF UI` on Apple platforms) followed by proportional UI sans
//! families (`Inter`) and non-emoji symbol fallbacks gives prose, keycaps, and inline code one
//! consistent, baseline-matched glyph set.

use parley::{FontFamilyName, fontique::FamilyId};

use crate::{TextSystem, family_list};

#[cfg(target_vendor = "apple")]
use super::SLOT_FALLBACK_FAMILIES;

/// Whether Apple's UI font (`.SF NS` / `.SF UI`) defines `ch`, so loading `SYMBOL_FAMILIES`
/// upgrades it over bundled `Inter`. Glyphs SF Pro lacks (`↩ ↵ ⇥ ⇤ ⇞ ⇟`) stay on `Inter` on
/// frame 0 without waking system fallbacks.
#[cfg(target_vendor = "apple")]
pub(super) fn prefers_apple_ui_symbol(ch: char) -> bool {
    matches!(ch, '⌘' | '⇧' | '⌥' | '⌃' | '⏎' | '⌫' | '⌦' | '⎋' | '⇪' | '⌧' | '⏏')
}
use super::coverage::push_named_ids;

impl TextSystem {
    /// Whether family `id`'s default (or first) face is marked fixed-pitch in its `post` or `OS/2`
    /// table, cached per `FamilyId` and read through `source_cache`.
    pub(super) fn is_monospace_family(&mut self, id: FamilyId) -> bool {
        if let Some(&cached) = self.fallbacks.monospace_families.get(&id) {
            return cached;
        }
        let font = self
            .font_cx
            .collection
            .family(id)
            .and_then(|f| f.default_font().or_else(|| f.fonts().first()).cloned());
        let is_mono = font.is_some_and(|font| {
            font.load(Some(&mut self.font_cx.source_cache)).is_some_and(|blob| {
                super::installed::reader_is_monospace(
                    &mut std::io::Cursor::new(blob.as_ref()),
                    font.index(),
                )
            })
        });
        self.fallbacks.monospace_families.insert(id, is_mono);
        is_mono
    }

    fn push_proportional_text_id(&mut self, id: FamilyId, out: &mut Vec<FamilyId>) {
        if !out.contains(&id) && !self.is_color_family(id) && !self.is_monospace_family(id) {
            out.push(id);
        }
    }

    /// Preferred proportional non-colour `FamilyId`s for `Route::Keyboard` in shaping order:
    /// Apple's UI system font (`.SF NS` / `.SF UI`) first on Apple platforms, then proportional
    /// `sans` families (plus bundled `Inter` when `sans` was set to a monospace face), then
    /// non-emoji proportional `symbol_families`.
    pub(crate) fn keyboard_family_ids(&mut self) -> Vec<FamilyId> {
        let mut out = Vec::new();

        #[cfg(target_vendor = "apple")]
        {
            let mut apple_ui = Vec::new();
            push_named_ids(
                &mut self.font_cx.collection,
                &self.family_aliases,
                SLOT_FALLBACK_FAMILIES.iter().copied(),
                &mut apple_ui,
            );
            for id in apple_ui {
                self.push_proportional_text_id(id, &mut out);
            }
        }

        let sans_candidates: Vec<FamilyId> = {
            let system = self.system_mono.as_deref().unwrap_or_default();
            let list = family_list(&self.sans, system, self.sans.as_str());
            let mut ids = Vec::new();
            for entry in list {
                if let FontFamilyName::Named(name) = entry
                    && let Some(id) = self.family_aliases.resolve_id(&mut self.font_cx.collection, &name)
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            if let Some(inter_id) = self.family_aliases.resolve_id(&mut self.font_cx.collection, "Inter")
                && !ids.contains(&inter_id)
            {
                ids.push(inter_id);
            }
            ids
        };
        for id in sans_candidates {
            self.push_proportional_text_id(id, &mut out);
        }

        let symbol_candidates: Vec<FamilyId> = {
            let mut ids = Vec::new();
            let names = self
                .symbol_families
                .iter()
                .copied()
                .filter(|f| self.emoji != Some(*f) && !f.contains("Emoji"));
            push_named_ids(&mut self.font_cx.collection, &self.family_aliases, names, &mut ids);
            ids
        };
        for id in symbol_candidates {
            self.push_proportional_text_id(id, &mut out);
        }

        out
    }

    /// `FamilyId`s counted as already covering a `Route::Keyboard` character during
    /// `load_fallbacks`.
    ///
    /// On Apple platforms, when `prefer_apple_ui` is true and `SYMBOL_FAMILIES` has not loaded
    /// yet, only `.SF NS` / `.SF UI` satisfies coverage so glyphs SF Pro defines load it instead
    /// of short-circuiting on bundled `Inter`. Glyphs SF Pro lacks (`↩ ↵ ⇥ ⇤ ⇞ ⇟`) pass
    /// `prefer_apple_ui = false` so `Inter` covers them without eager fallback loading.
    ///
    /// Once `SYMBOL_FAMILIES` is loaded, non-emoji `symbol_families` (including fixed-pitch
    /// last-resort families such as `DejaVu Sans Mono` or `Menlo`) also count as covered because
    /// `Route::Keyboard` chains the run's base stack after `keyboard_families`, preventing a
    /// repeated `TextStage::SystemFallback` loop on every shape call.
    pub(super) fn keyboard_coverage_ids(&mut self, prefer_apple_ui: bool) -> Vec<FamilyId> {
        #[cfg(target_vendor = "apple")]
        if prefer_apple_ui && !self.fallbacks.symbols {
            #[cfg(all(test, not(target_arch = "wasm32")))]
            let apple_mode = self.windows_fast_path_dir().is_none();
            #[cfg(not(all(test, not(target_arch = "wasm32"))))]
            let apple_mode = true;
            if apple_mode {
                let mut apple_ui = Vec::new();
                push_named_ids(
                    &mut self.font_cx.collection,
                    &self.family_aliases,
                    SLOT_FALLBACK_FAMILIES.iter().copied(),
                    &mut apple_ui,
                );
                let mut out = Vec::new();
                for id in apple_ui {
                    self.push_proportional_text_id(id, &mut out);
                }
                return out;
            }
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = prefer_apple_ui;

        let mut out = self.keyboard_family_ids();
        if self.fallbacks.symbols {
            let mut extra = Vec::new();
            let names = self
                .symbol_families
                .iter()
                .copied()
                .filter(|f| self.emoji != Some(*f) && !f.contains("Emoji"));
            push_named_ids(&mut self.font_cx.collection, &self.family_aliases, names, &mut extra);
            for id in extra {
                if !out.contains(&id) && !self.is_color_family(id) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Resolved family names for `Route::Keyboard`, in shaping order.
    pub(crate) fn keyboard_family_names(&mut self) -> Vec<String> {
        self.keyboard_family_ids()
            .into_iter()
            .filter_map(|id| self.font_cx.collection.family_name(id).map(str::to_owned))
            .collect()
    }
}