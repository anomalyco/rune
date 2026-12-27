//! A frame's draw data as bytes (`--cpu-boot`): what `paint` reads, so a tool can paint it again
//! away from the app. Little-endian: `RCB1`, width, height, clear (4 × f32), flags (bit 0 lcd),
//! the instance count and instances, the glyph page count and pages (`ATLAS_SIZE`² bytes each),
//! then the image page count and each page's width, height and RGBA bytes.

use super::{Image, Scene};
use rune_paint::{ATLAS_SIZE, Instance, SpatialNode};

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;

const MAGIC: &[u8; 4] = b"RCB1";
const RGBA_BYTES_PER_PIXEL: usize = 4;
const IMAGE_HEADER_BYTES: usize = 8;
const COUNT_BYTES: usize = 4;
const INSTANCE_BYTES: usize = std::mem::size_of::<Instance>();
const _: () = assert!(INSTANCE_BYTES > 0);

/// Maximum encoded `RCB1` input and decoded payload bytes accepted by [`Recording::decode`] (512 MiB).
const MAX_RECORDING_BYTES: usize = 512 * 1024 * 1024;
/// Maximum frame target side in device pixels (matches 16K GPU 2D texture limits).
const MAX_FRAME_DIM: u32 = 16_384;
/// Maximum frame target RGBA8 byte footprint (`8192 × 8192 × 4` = 256 MiB).
const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
/// Maximum draw instances in a single decoded recording (128 MiB at 128 bytes each).
const MAX_INSTANCES: usize = 1_000_000;
/// Maximum glyph atlas pages in a single decoded recording (256 MiB at 4 MiB each).
const MAX_GLYPH_PAGES: usize = 64;
/// Maximum image atlas page entries in a single decoded recording.
const MAX_IMAGE_PAGES: usize = 256;
/// Maximum image atlas page side in pixels.
const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum single image atlas page RGBA8 byte footprint (256 MiB).
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Budget {
    max_bytes: usize,
    max_frame_dim: u32,
    max_frame_bytes: usize,
    max_instances: usize,
    max_glyph_pages: usize,
    max_image_pages: usize,
    max_image_dim: u32,
    max_image_bytes: usize,
}

impl Budget {
    const DEFAULT: Self = Self {
        max_bytes: MAX_RECORDING_BYTES,
        max_frame_dim: MAX_FRAME_DIM,
        max_frame_bytes: MAX_FRAME_BYTES,
        max_instances: MAX_INSTANCES,
        max_glyph_pages: MAX_GLYPH_PAGES,
        max_image_pages: MAX_IMAGE_PAGES,
        max_image_dim: MAX_IMAGE_DIM,
        max_image_bytes: MAX_IMAGE_BYTES,
    };
}

/// A decoded frame, owning what its [`Scene`] borrows.
pub struct Recording {
    instances: Vec<Instance>,
    glyph_pages: Vec<Vec<u8>>,
    images: Vec<(u32, Vec<u8>)>,
    size: (u32, u32),
    clear: [f32; 4],
    lcd: bool,
}

/// `scene` as bytes.
pub fn encode(scene: &Scene<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    for v in [scene.size.0, scene.size.1] { out.extend_from_slice(&v.to_le_bytes()); }
    for c in scene.clear { out.extend_from_slice(&c.to_le_bytes()); }
    out.extend_from_slice(&u32::from(scene.lcd).to_le_bytes());
    out.extend_from_slice(&(scene.instances.len() as u32).to_le_bytes());
    out.extend_from_slice(bytemuck::cast_slice(scene.instances));
    let side = (ATLAS_SIZE as usize).saturating_mul(ATLAS_SIZE as usize);
    out.extend_from_slice(&(scene.glyph_pages.len() as u32).to_le_bytes());
    for page in &scene.glyph_pages {
        let n = page.len().min(side);
        out.extend_from_slice(&page[..n]);
        if n < side { out.resize(out.len() + (side - n), 0); }
    }
    out.extend_from_slice(&(scene.images.len() as u32).to_le_bytes());
    for image in &scene.images {
        let row_bytes = (image.width as usize).checked_mul(RGBA_BYTES_PER_PIXEL).filter(|&n| n > 0);
        let height = row_bytes
            .map_or(0, |row| u32::try_from(image.data.len() / row).unwrap_or(u32::MAX));
        for v in [image.width, height] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&image.data);
    }
    out
}

impl Recording {
    /// Decodes an `RCB1` frame recording, returning `None` when the header, dimensions, counts,
    /// payload bounds, recording budget, or fallible reservations fail.
    pub fn decode(bytes: &[u8]) -> Option<Recording> {
        Self::decode_with_budget(bytes, &Budget::DEFAULT)
    }

    fn decode_with_budget(bytes: &[u8], budget: &Budget) -> Option<Recording> {
        if bytes.len() > budget.max_bytes {
            return None;
        }
        let mut r = Reader { bytes, at: 0 };
        if r.take(MAGIC.len())? != MAGIC {
            return None;
        }
        let size = (r.u32()?, r.u32()?);
        let _frame_bytes = checked_frame_bytes(size.0, size.1, budget)?;
        let clear = [
            f32::from_bits(r.u32()?),
            f32::from_bits(r.u32()?),
            f32::from_bits(r.u32()?),
            f32::from_bits(r.u32()?),
        ];
        let lcd = r.u32()? & 1 != 0;

        let mut used_bytes = 0usize;

        let instance_count = usize::try_from(r.u32()?).ok()?;
        let instance_avail = r.remaining().checked_sub(COUNT_BYTES * 2)?;
        if instance_count > budget.max_instances
            || instance_count > instance_avail / INSTANCE_BYTES
        {
            return None;
        }
        let instance_len = instance_count.checked_mul(INSTANCE_BYTES)?;
        charge_budget(&mut used_bytes, instance_len, budget.max_bytes)?;
        let raw_instances = r.take(instance_len)?;

        let glyph_count = usize::try_from(r.u32()?).ok()?;
        let page_bytes = glyph_page_bytes()?;
        let glyph_avail = r.remaining().checked_sub(COUNT_BYTES)?;
        if glyph_count > budget.max_glyph_pages || glyph_count > glyph_avail / page_bytes {
            return None;
        }
        let glyph_len = glyph_count.checked_mul(page_bytes)?;
        charge_budget(&mut used_bytes, glyph_len, budget.max_bytes)?;
        let raw_glyphs = r.take(glyph_len)?;

        let image_count = usize::try_from(r.u32()?).ok()?;
        if image_count > budget.max_image_pages
            || image_count > r.remaining() / IMAGE_HEADER_BYTES
        {
            return None;
        }
        // Validate every image header, pixel byte length, remaining bytes, and cumulative budget
        // before reserving or copying any recording buffers.
        let mut scan = r;
        for _ in 0..image_count {
            let (w, h) = (scan.u32()?, scan.u32()?);
            let len = checked_image_bytes(w, h, budget)?;
            charge_budget(&mut used_bytes, len, budget.max_bytes)?;
            let _pixels = scan.take(len)?;
        }

        let instances = try_copy_instances(instance_count, raw_instances)?;
        let mut glyph_pages = try_vec_with_capacity(glyph_count)?;
        for chunk in raw_glyphs.chunks_exact(page_bytes) {
            glyph_pages.push(try_copy_bytes(chunk)?);
        }
        let mut images = try_vec_with_capacity(image_count)?;
        for _ in 0..image_count {
            let (w, h) = (r.u32()?, r.u32()?);
            let len = checked_image_bytes(w, h, budget)?;
            images.push((w, try_copy_bytes(r.take(len)?)?));
        }

        Some(Recording { instances, glyph_pages, images, size, clear, lcd })
    }

    /// The frame, ready for `paint`.
    pub fn scene(&self) -> Scene<'_> {
        Scene {
            instances: &self.instances,
            glyph_pages: self.glyph_pages.iter().map(|p| std::borrow::Cow::Borrowed(p.as_slice())).collect(),
            outlines: None,
            images: self.images.iter().map(|(width, data)| Image::untracked(*width, std::borrow::Cow::Borrowed(data))).collect(),
            size: self.size,
            clear: self.clear,
            lcd: self.lcd,
            srgb_blend: true,
            native_surfaces: false,
            compositor: false,
            smoothing: None,
            atlas_resets: 0,
            fade_stops: [0.0; 2],
            backdrop_filters: &[],
            backdrop_filter_offset: 0,
            effect_backdrops: &[],
            root_instances: &self.instances,
            root_index_offset: 0,
            origin: [0.0; 2],
            in_layer: false,
            effects_unchanged: false,
            cpu_effects: false,
            degraded: false,
            dither: false,
            spatial_nodes: &[SpatialNode::IDENTITY],
            sw_fx: crate::software_fx::SoftwareFx::default(),
        }
    }

    pub fn instances(&self) -> &[Instance] { &self.instances }

    pub fn size(&self) -> (u32, u32) { self.size }
}

fn checked_frame_bytes(w: u32, h: u32, budget: &Budget) -> Option<usize> {
    if w == 0 || h == 0 || w > budget.max_frame_dim || h > budget.max_frame_dim {
        return None;
    }
    let w = usize::try_from(w).ok()?;
    let h = usize::try_from(h).ok()?;
    let bytes = w.checked_mul(h)?.checked_mul(RGBA_BYTES_PER_PIXEL)?;
    (bytes <= budget.max_frame_bytes).then_some(bytes)
}

fn checked_image_bytes(w: u32, h: u32, budget: &Budget) -> Option<usize> {
    // Allow `(w, 0)` within `max_image_dim` so emptied inactive `ImagePage` gaps preserve indices.
    if w > budget.max_image_dim || h > budget.max_image_dim || (w == 0 && h > 0) {
        return None;
    }
    let w = usize::try_from(w).ok()?;
    let h = usize::try_from(h).ok()?;
    let bytes = w.checked_mul(h)?.checked_mul(RGBA_BYTES_PER_PIXEL)?;
    (bytes <= budget.max_image_bytes).then_some(bytes)
}

fn glyph_page_bytes() -> Option<usize> {
    let side = usize::try_from(ATLAS_SIZE).ok()?;
    side.checked_mul(side).filter(|&n| n > 0)
}

fn charge_budget(used: &mut usize, add: usize, max: usize) -> Option<()> {
    let next = used.checked_add(add)?;
    if next > max {
        return None;
    }
    *used = next;
    Some(())
}

fn try_vec_with_capacity<T>(cap: usize) -> Option<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(cap).ok()?;
    Some(out)
}

fn try_copy_bytes(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = try_vec_with_capacity(src.len())?;
    out.extend_from_slice(src);
    Some(out)
}

fn try_copy_instances(count: usize, raw: &[u8]) -> Option<Vec<Instance>> {
    let expected = count.checked_mul(INSTANCE_BYTES)?;
    if raw.len() != expected {
        return None;
    }
    let mut out = try_vec_with_capacity(count)?;
    out.resize(count, bytemuck::Zeroable::zeroed());
    bytemuck::cast_slice_mut::<Instance, u8>(&mut out).copy_from_slice(raw);
    Some(out)
}

#[derive(Clone, Copy)]
struct Reader<'b> {
    bytes: &'b [u8],
    at: usize,
}

impl<'b> Reader<'b> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    fn take(&mut self, n: usize) -> Option<&'b [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(s)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}
