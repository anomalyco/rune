//! The AAT `trak` table: tracking that depends on the point size. Core Text applies it at track 0
//! to fonts that also have a `STAT` table (the macOS system font among them), and so does
//! HarfRust, but Parley hands HarfRust the font size in device pixels as the point size, so on a
//! 2x display 14 pt text was tracked as 28 pt text. [`Trak::spacing`] corrects for that.

use std::rc::Rc;

use rune_font::{FontRef, Tag, tags};

use super::blob::BlobBytes;

/// A font's horizontal track-0 tracking, in font units, at each point size its table lists.
pub struct Trak {
    sizes: Vec<(f32, f32)>,
    units_per_em: f32,
}

impl Trak {
    /// The table of a font HarfRust tracks: one with both `trak` and `STAT`.
    pub fn of(font: &FontRef<'_>) -> Option<Trak> {
        font.table_data(tags::STAT)?;
        let trak = font.table_data(Tag::new(*b"trak"))?;
        let upem = font.head().ok()?.units_per_em;
        Trak::parse(trak, upem)
    }

    /// Track 0 of a `trak` table, or the interpolation between the tracks around it, read the way
    /// HarfRust reads it: a table it can't read tracks nothing, and a track whose values it can't
    /// read tracks by 0. Fonts can be untrusted, so every offset is checked.
    fn parse(data: &[u8], units_per_em: u16) -> Option<Trak> {
        if units_per_em == 0 {
            return None;
        }
        let bytes = |at: usize, len: usize| data.get(at..at.checked_add(len)?);
        let u16_at = |at: usize| Some(u16::from_be_bytes(bytes(at, 2)?.try_into().ok()?));
        let fixed = |b: &[u8]| i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65536.0;
        let horizontal = u16_at(6)? as usize;
        if horizontal == 0 {
            return None;
        }
        let (tracks, sizes) = (u16_at(horizontal)? as usize, u16_at(horizontal.checked_add(2)?)? as usize);
        let size_table = u32::from_be_bytes(bytes(horizontal.checked_add(4)?, 4)?.try_into().ok()?);
        let entries = bytes(horizontal.checked_add(8)?, tracks.checked_mul(8)?)?;
        let size_values = bytes(usize::try_from(size_table).ok()?, sizes.checked_mul(4)?)?;
        if tracks == 0 || sizes == 0 {
            return None;
        }
        let entry = |i: usize| &entries[i * 8..i * 8 + 8];
        let track = |i: usize| fixed(entry(i));
        let values = |i: usize| -> Vec<f32> {
            let at = u16::from_be_bytes([entry(i)[6], entry(i)[7]]) as usize;
            match bytes(at, sizes * 2) {
                Some(b) => b.as_chunks::<2>().0.iter().map(|&v| i16::from_be_bytes(v) as f32).collect(),
                None => vec![0.0; sizes],
            }
        };
        let mut i = 0;
        while i + 1 < tracks && track(i + 1) <= 0.0 {
            i += 1;
        }
        let mut j = tracks - 1;
        while j > 0 && track(j - 1) >= 0.0 {
            j -= 1;
        }
        let (a, b) = (values(i), if i == j { Vec::new() } else { values(j) });
        let (t0, t1) = (track(i), track(j));
        let t = if i == j || (t1 - t0).abs() < f32::EPSILON { 0.0 } else { -t0 / (t1 - t0) };
        let sizes = size_values
            .as_chunks::<4>()
            .0
            .iter()
            .zip(&a)
            .enumerate()
            .map(|(s, (size, &a))| (fixed(size), b.get(s).map_or(a, |&b| a + t * (b - a))))
            .collect();
        Some(Trak { sizes, units_per_em: units_per_em as f32 })
    }

    /// Tracking at `points`, in font units: interpolated between the listed sizes and held
    /// beyond them.
    fn units(&self, points: f32) -> f32 {
        let Some(i) = self.sizes.iter().position(|&(size, _)| size >= points) else {
            return self.sizes.last().map_or(0.0, |s| s.1);
        };
        if i == 0 {
            return self.sizes[0].1;
        }
        let ((s0, v0), (s1, v1)) = (self.sizes[i - 1], self.sizes[i]);
        if (s1 - s0).abs() < f32::EPSILON {
            return (v0 + v1) / 2.0;
        }
        v0 + (points - s0) / (s1 - s0) * (v1 - v0)
    }

    /// Letter spacing, in device px, that turns the tracking HarfRust applied to a run at `px`
    /// device pixels into Core Text's tracking for `points`-point text (its point size, or the
    /// size an explicit optical size stands for) scaled to the run, or removes it when `on` is
    /// false. HarfRust rounds tracking to whole font units; Core Text truncates.
    pub fn spacing(&self, px: f32, points: f32, on: bool) -> f32 {
        let applied = self.units(px).round();
        let wanted = if on { self.units(points).trunc() } else { 0.0 };
        (wanted - applied) * px / self.units_per_em
    }
}

/// Fonts' `trak` tables (`None` for an untracked font), by `(blob_id, face_index)`, fronted by a
/// 4-slot inline MRU cache so alternating faces avoid repeated map lookups.
#[derive(Default)]
pub struct Traks {
    mru: [Option<((u64, u32), Option<Rc<Trak>>)>; 4],
    map: rune_core::HashMap<(u64, u32), Option<Rc<Trak>>>,
    #[cfg(any(test, feature = "test-hooks"))]
    mru_hits: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    mru_misses: u32,
}

impl Traks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.mru = Default::default();
        self.map = rune_core::HashMap::default();
    }

    pub fn retained_bytes(&self) -> usize {
        traks_heap_bytes(self)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn mru_hits(&self) -> u32 {
        self.mru_hits
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn mru_misses(&self) -> u32 {
        self.mru_misses
    }

    #[inline]
    fn resolve(&mut self, data: &(impl BlobBytes + ?Sized), index: u32) -> &Option<Rc<Trak>> {
        let key = (data.blob_id(), index);
        if let Some(pos) = self.mru.iter().position(|e| e.as_ref().is_some_and(|(k, _)| *k == key)) {
            if pos != 0 {
                self.mru[..=pos].rotate_right(1);
            }
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.mru_hits = self.mru_hits.saturating_add(1);
            }
            return &self.mru[0].as_ref().unwrap().1;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.mru_misses = self.mru_misses.saturating_add(1);
        }
        let resolved = if let Some(cached) = self.map.get(&key) {
            cached.clone()
        } else {
            let parsed = if crate::fonts::WEB_PLATFORM_TEXT {
                None
            } else {
                FontRef::from_index(data.blob_bytes(), index)
                    .ok()
                    .and_then(|f| Trak::of(&f))
                    .map(Rc::new)
            };
            self.map.insert(key, parsed.clone());
            parsed
        };
        self.mru.rotate_right(1);
        self.mru[0] = Some((key, resolved));
        &self.mru[0].as_ref().unwrap().1
    }

    /// Returns whether `(data, index)` has an AAT `trak` table without cloning `Rc<Trak>`.
    #[inline]
    pub fn has_trak(&mut self, data: &(impl BlobBytes + ?Sized), index: u32) -> bool {
        self.resolve(data, index).is_some()
    }
}

pub fn font_trak(traks: &mut Traks, data: &(impl BlobBytes + ?Sized), index: u32) -> Option<Rc<Trak>> {
    traks.resolve(data, index).clone()
}

pub fn traks_heap_bytes(traks: &Traks) -> usize {
    let table = traks.map.capacity() * (std::mem::size_of::<((u64, u32), Option<Rc<Trak>>)>() + 1);
    let inner: usize = traks
        .map
        .values()
        .filter_map(|t| t.as_ref())
        .map(|t| std::mem::size_of::<Trak>() + t.sizes.capacity() * std::mem::size_of::<(f32, f32)>())
        .sum();
    table + inner
}

#[cfg(test)]
#[path = "trak_tests.rs"]
mod tests;
