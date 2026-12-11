//! Where text's ink sits inside its box. Text is placed by its line box and advance, so a symbol
//! like ↵, ⇥ or ⌘ can draw well off the middle of a keycap that centres it. [`ink`] rasterizes
//! the text as the renderer would, with the same fonts and fallbacks, and reports the ink's box
//! and its centre of mass, so a view can centre what is actually drawn.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use parley::PositionedLayoutItem;
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use zeno::{Command, Format, Mask, Origin, Placement, Scratch, Vector};

use super::super::Face;
use super::with_text;
use rune_core::tok::TextStyle;

/// Rasterizing at this many times the size puts every measurement within 1/8 pt.
const OVERSAMPLE: f32 = 8.0;
/// Inks kept per thread, and bytes of their entries and text, before the oldest go.
const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 256 << 10;

/// Where a text's ink sits, in points from the top-left of its box (the size
/// [`measure`](super::measure) gives, which is the box a `text` element lays out).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextInk {
    /// The ink's bounds as `[x, y, w, h]`.
    pub bounds: [f32; 4],
    /// The ink's centre of mass, weighting each pixel by its coverage.
    pub mass: [f32; 2],
}

impl TextInk {
    /// The middle of the ink's bounds.
    pub fn centre(&self) -> [f32; 2] {
        let [x, y, w, h] = self.bounds;
        [x + w / 2.0, y + h / 2.0]
    }

    /// The point that looks like the middle: `pull` of the way from the bounds' centre to the
    /// centre of mass. A glyph heavy on one side (an arrowhead, ⇥'s bar) reads as centred when
    /// its bounds shift a little toward the light side; about 0.3 suits keyboard symbols.
    pub fn optical(&self, pull: f32) -> [f32; 2] {
        let [cx, cy] = self.centre();
        [cx + (self.mass[0] - cx) * pull, cy + (self.mass[1] - cy) * pull]
    }
}

struct Entry {
    text: Box<str>,
    style: TextStyle,
    ink: Option<TextInk>,
}

impl Entry {
    fn bytes(&self) -> usize { size_of::<Entry>() + self.text.len() }
}

struct LastInk {
    key: u64,
    text: String,
    style: TextStyle,
    ink: Option<TextInk>,
}

/// Inks by a hash of text and style, checked against both on a hit, so a hit allocates nothing.
/// Oldest out first, bounded in entries and bytes, fronted by a 1-slot cache for repeated queries.
#[derive(Default)]
struct Cache {
    last: Option<LastInk>,
    entries: rune_core::HashMap<u64, Entry>,
    order: VecDeque<u64>,
    bytes: usize,
    /// The [`super::ink_epoch`] the entries were measured in.
    epoch: super::InkEpoch,
}

impl Cache {
    fn key(text: &str, style: TextStyle) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        (text, style).hash(&mut h);
        h.finish()
    }

    fn set_last(&mut self, key: u64, text: &str, style: TextStyle, ink: Option<TextInk>) {
        match &mut self.last {
            Some(last) => {
                last.key = key;
                last.text.clear();
                last.text.push_str(text);
                if last.text.capacity() > 256 && last.text.len() < 64 {
                    last.text.shrink_to(256);
                }
                last.style = style;
                last.ink = ink;
            }
            None => {
                self.last = Some(LastInk { key, text: text.to_owned(), style, ink });
            }
        }
    }

    fn get(&mut self, key: u64, text: &str, style: TextStyle) -> Option<Option<TextInk>> {
        if let Some(last) = &self.last
            && last.key == key
            && last.text == text
            && last.style == style
        {
            return Some(last.ink);
        }
        let ink = self.entries.get(&key).filter(|e| &*e.text == text && e.style == style)?.ink;
        self.set_last(key, text, style, ink);
        Some(ink)
    }

    fn insert(&mut self, key: u64, text: &str, style: TextStyle, ink: Option<TextInk>) {
        let entry = Entry { text: text.into(), style, ink };
        if entry.bytes() > MAX_BYTES { return; }
        self.bytes += entry.bytes();
        // A colliding text takes the slot (and its place in line).
        match self.entries.insert(key, entry) {
            Some(old) => self.bytes -= old.bytes(),
            None => self.order.push_back(key),
        }
        let mut evicted_key = false;
        while self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes -= old.bytes();
                if oldest == key {
                    evicted_key = true;
                } else if self.last.as_ref().is_some_and(|l| l.key == oldest) {
                    self.last = None;
                }
            }
        }
        if evicted_key {
            if self.last.as_ref().is_some_and(|l| l.key == key) {
                self.last = None;
            }
        } else {
            self.set_last(key, text, style, ink);
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Drops this thread's cached [`ink`] measurements on idle rest so cold strings and hash buckets
/// do not stay resident indefinitely.
pub(crate) fn clear_cache() {
    CACHE.try_with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            let epoch = c.epoch;
            *c = Cache { epoch, ..Cache::default() };
        }
    }).ok();
}

#[cfg(test)]
pub(crate) fn cache_len_for_test() -> usize {
    CACHE.with_borrow(|c| c.entries.len() + usize::from(c.last.is_some()))
}

/// Where `text` set in `style` puts its ink, or None when it draws nothing (spaces, empty).
/// Cached per text and style for the thread; the first call for each costs one shaping pass and
/// a raster of each glyph at 8× size.
pub fn ink(text: &str, style: TextStyle) -> Option<TextInk> {
    let key = Cache::key(text, style);
    let epoch = super::ink_epoch();
    let hit = CACHE.with_borrow_mut(|c| {
        if c.epoch != epoch {
            *c = Cache { epoch, ..Cache::default() };
        }
        c.get(key, text, style)
    });
    if let Some(hit) = hit {
        return hit;
    }
    let found = with_text(|t| {
        let layout = t.layout_rich(text, &[], style, OVERSAMPLE, None);
        let mut acc = Acc::default();
        let mut coords = Vec::new();
        let mut scratch = Scratch::new();
        let mut path = Vec::new();
        let mut mask = Vec::new();
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else { continue };
                let face = Face::of(&run, &mut coords);
                let shift_x = crate::layout::mono_cells::center_shift_px(run.style().brush.0, face.size);
                let Ok(font) = FontRef::from_index(face.font.data.as_ref(), face.font.index) else { continue };
                let location: Vec<NormalizedCoord> = coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
                let outlines = font.outline_glyphs();
                let mut x = run.offset();
                for g in run.glyphs() {
                    let (pen_x, pen_y) = (x + (g.x + shift_x), face.baseline + g.y);
                    let color = crate::raster::colr::rasterize_rgba(&font, g.id, face.size, &coords)
                        .or_else(|| crate::raster::bitmap::rasterize_color_rgba(&font, g.id, face.size));
                    if let Some((rgba, at)) = color {
                        accumulate(&mut acc, pen_x, pen_y, at, &rgba, 4);
                    } else if let Some(outline) = outlines.get(GlyphId::new(g.id)) {
                        path.clear();
                        let mut pen = InkPen(&mut path);
                        if outline.draw(DrawSettings::unhinted(Size::new(face.size), LocationRef::new(&location)), &mut pen).is_ok() && !path.is_empty() {
                            let offset = Vector::new(pen_x.fract(), 0.0);
                            mask.clear();
                            let at = Mask::with_scratch(&path[..], &mut scratch)
                                .format(Format::Alpha)
                                .origin(Origin::BottomLeft)
                                .offset(offset)
                                .render_offset(offset)
                                .inspect(|fmt, w, h| mask.resize(fmt.buffer_size(w, h), 0))
                                .render_into(&mut mask[..], None);
                            accumulate(&mut acc, pen_x, pen_y, at, &mask, 1);
                        }
                    }
                    x += g.advance;
                }
            }
        }
        acc.done()
    });
    let epoch_after = super::ink_epoch();
    CACHE.with_borrow_mut(|c| {
        if c.epoch != epoch_after {
            *c = Cache { epoch: epoch_after, ..Cache::default() };
        }
        c.insert(key, text, style, found);
    });
    found
}

struct InkPen<'a>(&'a mut Vec<Command>);

impl OutlinePen for InkPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) { self.0.push(Command::MoveTo([x, y].into())); }
    fn line_to(&mut self, x: f32, y: f32) { self.0.push(Command::LineTo([x, y].into())); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) { self.0.push(Command::QuadTo([cx0, cy0].into(), [x, y].into())); }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.0.push(Command::CurveTo([c0x, c0y].into(), [c1x, c1y].into(), [x, y].into()));
    }
    fn close(&mut self) { self.0.push(Command::Close); }
}

fn accumulate(acc: &mut Acc, pen_x: f32, pen_y: f32, at: Placement, data: &[u8], stride: usize) {
    if at.width == 0 || at.height == 0 {
        return;
    }
    let (left, top) = (pen_x.floor() + at.left as f32, pen_y.round() - at.top as f32);
    for (i, px) in data.chunks(stride).enumerate() {
        let a = px[stride - 1] as f32 / 255.0;
        if a > 0.0 {
            let (col, row) = ((i as u32 % at.width) as f32, (i as u32 / at.width) as f32);
            acc.add(left + col, top + row, a);
        }
    }
}

/// Covered pixels, in oversampled device pixels.
#[derive(Default)]
struct Acc {
    min: [f32; 2],
    max: [f32; 2],
    sum: [f32; 2],
    weight: f32,
}

impl Acc {
    fn add(&mut self, x: f32, y: f32, a: f32) {
        if self.weight == 0.0 {
            (self.min, self.max) = ([x, y], [x + 1.0, y + 1.0]);
        }
        self.min = [self.min[0].min(x), self.min[1].min(y)];
        self.max = [self.max[0].max(x + 1.0), self.max[1].max(y + 1.0)];
        self.sum = [self.sum[0] + (x + 0.5) * a, self.sum[1] + (y + 0.5) * a];
        self.weight += a;
    }

    fn done(&self) -> Option<TextInk> {
        (self.weight > 0.0).then(|| {
            let k = OVERSAMPLE;
            TextInk {
                bounds: [self.min[0] / k, self.min[1] / k, (self.max[0] - self.min[0]) / k, (self.max[1] - self.min[1]) / k],
                mass: [self.sum[0] / self.weight / k, self.sum[1] / self.weight / k],
            }
        })
    }
}

#[cfg(test)]
#[path = "ink_tests.rs"]
mod tests;
