//! What Chinese text falls back to on Apple platforms, worked out once and kept. CoreText's
//! Chinese font is PingFang, which Rune can't draw (`hvgl` outlines), so a family is picked in
//! its place. That happens the first time a text has a Chinese character; what is found is kept
//! here, so later characters ask CoreText for no family or cascade list again.

use std::collections::VecDeque;
use std::path::PathBuf;

/// The locales whose cascade is kept. A ninth replaces the one kept longest.
pub const MAX_LOCALES: usize = 8;
/// The fonts kept of one cascade list; CoreText's has about forty.
pub const MAX_CASCADE: usize = 64;

/// The answers kept: `F` is a font of CoreText's cascade list.
pub struct ChineseFallbacks<F> {
    /// By first candidate (one entry for Simplified, one for Traditional): the files of the
    /// candidate family chosen, or `None` when the system has no candidate Rune can draw.
    families: Vec<(&'static str, Option<Vec<PathBuf>>)>,
    /// By locale: the cascade list's fonts, at most `MAX_LOCALES` lists of `MAX_CASCADE`.
    cascades: VecDeque<(Option<String>, Vec<F>)>,
}

impl<F> Default for ChineseFallbacks<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F> ChineseFallbacks<F> {
    pub const fn new() -> Self {
        ChineseFallbacks { families: Vec::new(), cascades: VecDeque::new() }
    }

    /// Whether no candidate families, locale cascades, or backing allocations are retained.
    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
            && self.cascades.is_empty()
            && self.families.capacity() == 0
            && self.cascades.capacity() == 0
    }
}

impl<F: Clone> ChineseFallbacks<F> {
    /// Cached answer for `candidates`, or `None` if this candidate list has not been resolved yet.
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub fn cached_family(&self, candidates: &'static [&'static str]) -> Option<Option<Vec<PathBuf>>> {
        let key = *candidates.first()?;
        self.families.iter().find(|(first, _)| *first == key).map(|(_, files)| files.clone())
    }

    /// Stores the resolved candidate family files (or `None` when none matched) for `candidates`.
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub fn store_family(&mut self, candidates: &'static [&'static str], chosen: Option<Vec<PathBuf>>) {
        let Some(&key) = candidates.first() else { return };
        if !self.families.iter().any(|(first, _)| *first == key) {
            self.families.push((key, chosen));
        }
    }

    /// The files of the first of `candidates` the system can draw Chinese in: `files_of` gives
    /// a family's files, none when it isn't installed or isn't a font Rune draws. `None` when no
    /// candidate has any. Worked out the first time a list is asked about; the answer, `None`
    /// too, is kept.
    #[cfg_attr(not(any(target_vendor = "apple", test)), allow(dead_code))]
    pub fn family(
        &mut self,
        candidates: &'static [&'static str],
        mut files_of: impl FnMut(&str) -> Vec<PathBuf>,
    ) -> Option<&[PathBuf]> {
        let key = *candidates.first()?;
        if !self.families.iter().any(|(first, _)| *first == key) {
            let chosen = candidates.iter().map(|name| files_of(name)).find(|files| !files.is_empty());
            self.families.push((key, chosen));
        }
        self.families.iter().find(|(first, _)| *first == key).and_then(|(_, files)| files.as_deref())
    }

    /// Cached cascade list for `locale`, if already built.
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub fn cached_cascade(&self, locale: Option<&str>) -> Option<Vec<F>> {
        self.cascades.iter().find(|(l, _)| l.as_deref() == locale).map(|(_, fonts)| fonts.clone())
    }

    /// Stores a newly built cascade list for `locale` (bounded to `MAX_CASCADE` fonts and
    /// `MAX_LOCALES` locales) and returns the stored list.
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub fn store_cascade(&mut self, locale: Option<&str>, mut fonts: Vec<F>) -> Vec<F> {
        if let Some((_, existing)) = self.cascades.iter().find(|(l, _)| l.as_deref() == locale) {
            return existing.clone();
        }
        fonts.truncate(MAX_CASCADE);
        if self.cascades.len() == MAX_LOCALES {
            self.cascades.pop_front();
        }
        self.cascades.push_back((locale.map(str::to_owned), fonts.clone()));
        fonts
    }

    /// The cascade list's fonts for `locale`: `build` lists them, the first time only.
    #[cfg_attr(not(any(target_vendor = "apple", test)), allow(dead_code))]
    pub fn cascade(&mut self, locale: Option<&str>, build: impl FnOnce() -> Vec<F>) -> Vec<F> {
        if let Some(fonts) = self.cached_cascade(locale) {
            return fonts;
        }
        self.store_cascade(locale, build())
    }
}
