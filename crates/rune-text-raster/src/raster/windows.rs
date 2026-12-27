//! Windows glyph rasterisation: DirectWrite driven as Chromium's Skia drives it, with Skia's text
//! gamma ([`FontSmoothing::DirectWrite`](crate::FontSmoothing::DirectWrite)).

#[cfg(target_os = "windows")]
pub mod direct_write;
#[cfg(target_os = "windows")]
mod owner;
// Its tables are DirectWrite's alone; elsewhere only the luminance buckets key glyphs.
pub mod skia_gamma;

use rune_core::color::Color;
use crate::{ColorSpan, Span};
#[cfg(target_os = "windows")]
use crate::{Atlas, Rasterized};

#[cfg(target_os = "windows")]
pub use direct_write::Job;

/// Skia's pen x for a glyph at `x` device px: a quarter-pixel phase, the nearest quarter
/// (`SkGlyphPositionRoundingSpec`), as whole pixel and phase in sixtieths.
pub fn glyph_x(x: f32) -> (f32, u8) {
    // Parley's pens are whole 1/256 px; snapping drops the f32 noise of summing advances.
    let q = (((x * 256.0).round() / 256.0 + 0.125) * 4.0).floor();
    let fx = (q / 4.0).floor();
    (fx, ((q - fx * 4.0) * 15.0) as u8)
}

/// The rasteriser and the luminance bucket of each ink of the glyphs placed next.
pub struct Rasterizer {
    /// The DirectWrite factory, made at the first glyph; `Some(None)` where it can't be.
    #[cfg(target_os = "windows")]
    direct_write: Option<Option<direct_write::DirectWrite>>,
    /// Skia's luminance bucket per `Ink`: 0 is the element's colour, n is `spans[n - 1]`'s.
    inks: Vec<u8>,
    /// Skia mask contrast baked into DirectWrite / ClearType masks.
    contrast: f32,
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            direct_write: None,
            inks: Vec::new(),
            contrast: skia_gamma::DEFAULT_CONTRAST,
        }
    }
}

impl Rasterizer {
    /// Whether DirectWrite rasterises here: on Windows, once its factory exists.
    pub fn available(&mut self) -> bool {
        #[cfg(target_os = "windows")]
        {
            let contrast = self.contrast;
            self.direct_write
                .get_or_insert_with(|| {
                    let mut dw = direct_write::DirectWrite::new()?;
                    dw.set_contrast(contrast);
                    Some(dw)
                })
                .is_some()
        }
        #[cfg(not(target_os = "windows"))]
        false
    }

    /// Active Skia mask contrast for DirectWrite / ClearType masks.
    #[inline]
    pub fn contrast(&self) -> f32 {
        self.contrast
    }

    /// Updates the Skia mask contrast for DirectWrite / ClearType masks.
    pub fn set_contrast(&mut self, contrast: f32) {
        self.contrast = contrast;
        #[cfg(target_os = "windows")]
        if let Some(Some(dw)) = self.direct_write.as_mut() {
            dw.set_contrast(contrast);
        }
    }

    pub fn set_inks(&mut self, element: Color, spans: &[Span]) {
        let base = skia_gamma::bucket(element);
        self.inks.clear();
        self.inks.push(base);
        self.inks.extend(spans.iter().map(|s| s.color.map_or(base, skia_gamma::bucket)));
    }

    pub fn set_color_inks(&mut self, element: Color, spans: &[ColorSpan]) {
        let base = skia_gamma::bucket(element);
        self.inks.clear();
        self.inks.push(base);
        self.inks.extend(spans.iter().map(|s| skia_gamma::bucket(s.color)));
    }

    pub fn inks(&self) -> &[u8] { &self.inks }

    pub fn trim(&mut self, idle_rest: bool) {
        let cap = self.inks.len().saturating_mul(2).max(16);
        if self.inks.capacity() > cap {
            self.inks.shrink_to(cap);
        }
        #[cfg(target_os = "windows")]
        if let Some(Some(dw)) = self.direct_write.as_mut() {
            dw.trim(idle_rest);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = idle_rest;
    }

    /// Frees per-ink luminance buckets and unconditionally retires cached DirectWrite faces,
    /// sources, and the registered in-memory font file loader (`TextSystem::release_hidden`).
    pub fn release(&mut self) {
        self.inks = Vec::new();
        #[cfg(target_os = "windows")]
        if let Some(Some(dw)) = self.direct_write.as_mut() {
            dw.clear();
        }
    }

    /// The luminance bucket glyphs in `ink` rasterise for.
    pub fn bucket(&self, ink: u32) -> u8 {
        self.inks.get(ink as usize).or(self.inks.first()).copied().unwrap_or(0)
    }

    /// Rasterises `job` with DirectWrite; None when it can't (the caller falls back).
    #[cfg(target_os = "windows")]
    pub fn rasterize(&mut self, atlas: &mut Atlas, job: &Job<'_>) -> Option<Rasterized> {
        self.direct_write.as_mut()?.as_mut()?.rasterize(atlas, job)
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    pub fn direct_write_cached_counts(&self) -> (usize, usize) {
        self.direct_write.as_ref().and_then(Option::as_ref).map_or((0, 0), |dw| dw.cached_counts())
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    pub fn direct_write_loader_file_count(&self) -> u32 {
        self.direct_write.as_ref().and_then(Option::as_ref).map_or(0, |dw| dw.loader_file_count())
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    pub fn direct_write_insert_dummy_faces_for_test(&mut self, count: usize) {
        if let Some(Some(dw)) = self.direct_write.as_mut() {
            dw.insert_dummy_faces_for_test(count);
        }
    }
}
