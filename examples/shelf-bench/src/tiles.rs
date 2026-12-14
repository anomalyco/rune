//! Deterministic 7,300-item catalog and lazy GPU-only procedural RGBA image tile pool.

use std::cell::OnceCell;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Color, Pixels, oklch};

/// Total number of items in the reproducible shelf catalog.
pub const ITEM_COUNT: usize = 7_300;

/// Number of distinct procedural RGBA artwork tiles shared across the catalog.
pub const TILE_POOL_SIZE: usize = 128;
const _: () = assert!(TILE_POOL_SIZE <= u128::BITS as usize);

/// Bitmask entry for tile `index` in `Catalog::prune_unshown_tiles`.
#[inline]
pub const fn tile_mask_bit(index: usize) -> u128 {
    if index < TILE_POOL_SIZE {
        1u128 << index
    } else {
        0
    }
}

/// Category tags assigned deterministically across the 7,300 catalog items.
pub const TAGS: [&str; 8] = [
    "Architecture",
    "Landscape",
    "Portrait",
    "Minimal",
    "Botanical",
    "Editorial",
    "Abstract",
    "Coastal",
];

/// Stable element keys paired 1:1 with `TAGS` for the category filter bar.
pub const TAG_KEYS: [&str; 8] = [
    "tag-Architecture",
    "tag-Landscape",
    "tag-Portrait",
    "tag-Minimal",
    "tag-Botanical",
    "tag-Editorial",
    "tag-Abstract",
    "tag-Coastal",
];

/// Procedural tile dimensions covering portrait, square, and landscape aspect ratios.
const ASPECT_BUCKETS: [(u32, u32); 8] = [
    (256, 384),
    (256, 340),
    (256, 300),
    (256, 256),
    (256, 214),
    (256, 192),
    (256, 170),
    (256, 156),
];

const ADJECTIVES: [&str; 16] = [
    "Alpine",
    "Amber",
    "Basalt",
    "Cinder",
    "Cobalt",
    "Dusk",
    "Glacier",
    "Harbor",
    "Indigo",
    "Juniper",
    "Limestone",
    "Misty",
    "Nordic",
    "Ochre",
    "Quartz",
    "Solstice",
];

const NOUNS: [&str; 16] = [
    "Atrium",
    "Canyon",
    "Courtyard",
    "Dune",
    "Facade",
    "Gallery",
    "Horizon",
    "Lantern",
    "Meadow",
    "Pavilion",
    "Promenade",
    "Ridge",
    "Sanctuary",
    "Studio",
    "Terrace",
    "Vista",
];

const SUBTITLES: [&str; 8] = [
    "35mm · f/2.8 · Daylight",
    "50mm · f/1.8 · Overcast",
    "28mm · f/4.0 · Golden Hour",
    "85mm · f/2.0 · Studio North",
    "40mm · f/5.6 · Crisp Air",
    "24mm · f/3.5 · Low Tide",
    "65mm · f/2.4 · Shade",
    "35mm · f/4.5 · Twilight",
];

/// Display adapter formatting one catalog item's deterministic title without an intermediate `String`.
#[derive(Clone, Copy)]
pub struct TitleDisplay {
    adj: &'static str,
    noun: &'static str,
    num: usize,
}

impl fmt::Display for TitleDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} #{:04}", self.adj, self.noun, self.num)
    }
}

/// Metadata for one item in the 7,300-item image shelf (zero per-item heap allocations).
#[derive(Clone, Copy, Debug)]
pub struct CatalogItem {
    pub id: usize,
    pub adj_index: u8,
    pub noun_index: u8,
    pub subtitle: &'static str,
    pub tag: &'static str,
    pub tag_index: u8,
    pub aspect_ratio: f32,
    pub palette_seed: u32,
    pub tile_index: usize,
    pub accent: Color,
}

impl CatalogItem {
    /// Formats this item's deterministic title (`"{adj} {noun} #{:04}"`) into a stack buffer.
    pub fn format_title_into<'a>(&self, buf: &'a mut [u8; 32]) -> &'a str {
        let len = self.write_title_bytes(buf);
        std::str::from_utf8(&buf[..len]).unwrap_or("")
    }

    /// Returns a zero-allocation `Display` adapter for this item's title.
    #[inline]
    pub fn title_display(&self) -> TitleDisplay {
        TitleDisplay {
            adj: ADJECTIVES[usize::from(self.adj_index)],
            noun: NOUNS[usize::from(self.noun_index)],
            num: self.id + 1,
        }
    }

    /// Case-insensitive ASCII substring check against this item's title with zero heap allocations.
    pub fn title_contains_ascii_ci(&self, needle_lower: &str) -> bool {
        let mut buf = [0u8; 32];
        let len = self.write_title_bytes(&mut buf);
        buf[..len].make_ascii_lowercase();
        std::str::from_utf8(&buf[..len]).is_ok_and(|s| s.contains(needle_lower))
    }

    #[cfg(test)]
    pub fn title_string(&self) -> String {
        let mut buf = [0u8; 32];
        self.format_title_into(&mut buf).to_owned()
    }

    fn write_title_bytes(&self, buf: &mut [u8; 32]) -> usize {
        let adj = ADJECTIVES[usize::from(self.adj_index)].as_bytes();
        let noun = NOUNS[usize::from(self.noun_index)].as_bytes();
        let mut len = 0usize;
        let mut push = |bytes: &[u8]| {
            let end = (len + bytes.len()).min(buf.len());
            let take = end - len;
            buf[len..end].copy_from_slice(&bytes[..take]);
            len = end;
        };
        push(adj);
        push(b" ");
        push(noun);
        push(b" #");
        let mut digits = [0u8; 20];
        let n = write_usize_digits(self.id + 1, 4, &mut digits);
        push(&digits[..n]);
        len
    }
}

/// Formats `prefix` followed by decimal `value` into a 24-byte stack buffer (zero heap allocs).
pub fn format_prefixed_usize<'a>(prefix: &[u8], value: usize, buf: &'a mut [u8; 24]) -> &'a str {
    let mut len = 0usize;
    let p_len = prefix.len().min(buf.len());
    buf[..p_len].copy_from_slice(&prefix[..p_len]);
    len += p_len;
    let mut digits = [0u8; 20];
    let n = write_usize_digits(value, 1, &mut digits);
    let end = (len + n).min(buf.len());
    buf[len..end].copy_from_slice(&digits[..end - len]);
    std::str::from_utf8(&buf[..end]).unwrap_or("")
}

fn write_usize_digits(mut value: usize, min_width: usize, out: &mut [u8; 20]) -> usize {
    let mut rev = [0u8; 20];
    let mut n = 0usize;
    loop {
        rev[n] = b'0' + (value % 10) as u8;
        n += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    while n < min_width && n < rev.len() {
        rev[n] = b'0';
        n += 1;
    }
    for (dst, &src) in out.iter_mut().zip(rev[..n].iter().rev()) {
        *dst = src;
    }
    n
}

/// Single contiguous string slab holding pre-computed item keys (2 heap allocs for all 7,300 keys).
struct KeySlab {
    bytes: Box<str>,
    offsets: Box<[u32]>,
}

impl KeySlab {
    fn build(prefix: &[u8], count: usize) -> Self {
        let mut bytes = String::with_capacity(count * (prefix.len() + 4));
        let mut offsets = Vec::with_capacity(count + 1);
        let mut scratch = [0u8; 24];
        offsets.push(0);
        for id in 0..count {
            bytes.push_str(format_prefixed_usize(prefix, id, &mut scratch));
            offsets.push(bytes.len() as u32);
        }
        Self {
            bytes: bytes.into_boxed_str(),
            offsets: offsets.into_boxed_slice(),
        }
    }

    #[inline]
    fn get(&self, id: usize) -> &str {
        let start = self.offsets[id] as usize;
        let end = self.offsets[id + 1] as usize;
        &self.bytes[start..end]
    }
}

/// Deterministic catalog paired with a lazily materialized GPU-only procedural RGBA `Pixels` pool.
pub struct Catalog {
    pub items: Vec<CatalogItem>,
    tiles: Box<[OnceCell<Pixels>]>,
    uniform_keys: OnceCell<KeySlab>,
    masonry_keys: OnceCell<KeySlab>,
}

impl Catalog {
    /// Builds all 7,300 deterministic catalog items without eagerly rasterizing off-screen tiles
    /// or building unused mode key slabs.
    pub fn build() -> Self {
        let tiles: Box<[OnceCell<Pixels>]> = (0..TILE_POOL_SIZE).map(|_| OnceCell::new()).collect();
        let mut items = Vec::with_capacity(ITEM_COUNT);
        let mut state = 0x5EED_7300_A1B2_C3D4_u64;

        for id in 0..ITEM_COUNT {
            state = splitmix64(state);
            let h1 = state as usize;
            let h2 = (state >> 21) as usize;
            let h3 = (state >> 42) as usize;

            let bucket = h1 % ASPECT_BUCKETS.len();
            let (tw, th) = ASPECT_BUCKETS[bucket];
            let variant = h2 % (TILE_POOL_SIZE / ASPECT_BUCKETS.len());
            let tile_index = variant * ASPECT_BUCKETS.len() + bucket;
            let tag_index = (h3 % TAGS.len()) as u8;
            let adj_index = ((id + h1) % ADJECTIVES.len()) as u8;
            let noun_index = ((id / ADJECTIVES.len() + h2) % NOUNS.len()) as u8;
            let subtitle = SUBTITLES[(h1 + h3) % SUBTITLES.len()];
            let palette_seed = (state ^ (state >> 32)) as u32;
            let hue = ((palette_seed % 360) as f32) * 0.85 + 20.0;

            items.push(CatalogItem {
                id,
                adj_index,
                noun_index,
                subtitle,
                tag: TAGS[usize::from(tag_index)],
                tag_index,
                aspect_ratio: tw as f32 / th as f32,
                palette_seed,
                tile_index,
                accent: oklch(0.72, 0.13, hue % 360.0),
            });
        }

        Self {
            items,
            tiles,
            uniform_keys: OnceCell::new(),
            masonry_keys: OnceCell::new(),
        }
    }

    /// Lazily generates and caches the GPU-only `Pixels` handle for `index` on first draw.
    #[inline]
    pub fn tile(&self, index: usize) -> &Pixels {
        self.tiles[index].get_or_init(|| generate_tile(index))
    }

    /// Materializes every uncached tile present in `tile_mask` across worker threads via
    /// `std::thread::scope` so Frame 0 hits warm `OnceCell<Pixels>` handles without serial
    /// UI-thread raster stalls.
    pub fn prewarm_tiles(&self, tile_mask: u128) {
        let mut todo = [0usize; TILE_POOL_SIZE];
        let mut count = 0usize;
        let mut bits = tile_mask;
        while bits != 0 {
            let index = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if index < self.tiles.len() && self.tiles[index].get().is_none() {
                todo[count] = index;
                count += 1;
            }
        }
        if count == 0 {
            return;
        }
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(count)
            .min(8);
        if workers <= 1 {
            for &index in &todo[..count] {
                let _ = self.tile(index);
            }
            return;
        }
        let todo = &todo[..count];
        let next = AtomicUsize::new(0);
        let generated = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers - 1);
            for _ in 1..workers {
                handles.push(scope.spawn(|| rasterize_worker(todo, &next)));
            }
            let main_batch = rasterize_worker(todo, &next);
            let mut batches = Vec::with_capacity(workers);
            batches.push(main_batch);
            for handle in handles {
                match handle.join() {
                    Ok(batch) => batches.push(batch),
                    Err(payload) => std::panic::resume_unwind(payload),
                }
            }
            batches
        });
        for batch in generated {
            for (index, w, h, rgba) in batch {
                let _ = self.tiles[index].get_or_init(|| pixels_from_rgba(index, w, h, rgba));
            }
        }
    }

    /// Materializes every procedural tile in the 128-tile pool ahead of steady-state measurement.
    pub fn warm_all_tiles(&self) {
        self.prewarm_tiles(u128::MAX);
    }

    /// Drops cached offscreen/unshown tile handles absent from `visible_mask` via
    /// `OnceCell::take`, keeping explicitly visible tiles warm even when their CPU RGBA bytes
    /// remain resident (such as during upload handover or CPU rendering).
    pub fn prune_unshown_tiles(&mut self, visible_mask: u128) -> usize {
        let mut pruned = 0usize;
        for (index, cell) in self.tiles.iter_mut().enumerate() {
            if (visible_mask & tile_mask_bit(index)) == 0 && cell.take().is_some() {
                pruned += 1;
            }
        }
        pruned
    }

    /// Returns the pre-computed `"u-{id}"` row key for uniform grid items, lazily building the
    /// uniform key slab only when uniform mode is first rendered.
    #[inline]
    pub fn uniform_key(&self, id: usize) -> &str {
        self.uniform_keys
            .get_or_init(|| KeySlab::build(b"u-", self.items.len()))
            .get(id)
    }

    /// Returns the pre-computed `"m-{id}"` key for masonry cards, lazily building the masonry
    /// key slab only when masonry mode is first rendered.
    #[inline]
    pub fn masonry_key(&self, id: usize) -> &str {
        self.masonry_keys
            .get_or_init(|| KeySlab::build(b"m-", self.items.len()))
            .get(id)
    }

    #[cfg(test)]
    pub fn materialized_tile_count(&self) -> usize {
        self.tiles
            .iter()
            .filter(|cell| cell.get().is_some())
            .count()
    }

    #[cfg(test)]
    pub fn has_uniform_keys(&self) -> bool {
        self.uniform_keys.get().is_some()
    }

    #[cfg(test)]
    pub fn has_masonry_keys(&self) -> bool {
        self.masonry_keys.get().is_some()
    }

    /// Returns item indices matching an optional case-insensitive query and optional tag filter.
    pub fn filter_indices(&self, query: &str, tag_filter: Option<u8>) -> Vec<usize> {
        let trimmed = query.trim();
        if trimmed.is_empty() && tag_filter.is_none() {
            return (0..self.items.len()).collect();
        }
        let needle = trimmed.to_ascii_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if let Some(tag) = tag_filter
                    && item.tag_index != tag
                {
                    return None;
                }
                if needle.is_empty()
                    || item.title_contains_ascii_ci(&needle)
                    || item.tag.to_ascii_lowercase().contains(&needle)
                    || item.subtitle.to_ascii_lowercase().contains(&needle)
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }
}

fn rasterize_worker(todo: &[usize], next: &AtomicUsize) -> Vec<(usize, u32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    loop {
        let slot = next.fetch_add(1, Ordering::Relaxed);
        let Some(&index) = todo.get(slot) else {
            break;
        };
        let (w, h, rgba) = rasterize_tile_rgba(index);
        out.push((index, w, h, rgba));
    }
    out
}

/// Wraps pre-rasterized straight RGBA8 bytes into a GPU-only `Pixels` handle with deterministic
/// `on_reload` regeneration.
fn pixels_from_rgba(index: usize, w: u32, h: u32, rgba: Vec<u8>) -> Pixels {
    let pixels = Pixels::from_rgba_gpu_only(w, h, rgba);
    pixels.on_reload(move |px| reload_tile(index, px));
    pixels
}

/// Generates one GPU-only procedural artwork tile with deterministic `on_reload` regeneration.
fn generate_tile(index: usize) -> Pixels {
    let (w, h, rgba) = rasterize_tile_rgba(index);
    pixels_from_rgba(index, w, h, rgba)
}

/// Deterministically regenerates tile `index` into `px` after GPU eviction, hide/wake, or compaction.
fn reload_tile(index: usize, px: &Pixels) {
    let (w, h, rgba) = rasterize_tile_rgba(index);
    px.set_gpu_only(w, h, rgba);
}

/// Rasterizes one crisp procedural gradient + geometric artwork tile as straight RGBA8 bytes.
fn rasterize_tile_rgba(index: usize) -> (u32, u32, Vec<u8>) {
    let (w, h) = ASPECT_BUCKETS[index % ASPECT_BUCKETS.len()];
    let seed = splitmix64(
        (index as u64)
            .wrapping_add(1)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15),
    );
    let (top, bot, accent, highlight) = tile_palette(seed);
    let motif = (index / ASPECT_BUCKETS.len()) % 5;

    let wf = w as f32;
    let hf = h as f32;
    let cx = wf * (0.28 + ((seed >> 8) & 0xFF) as f32 / 255.0 * 0.44);
    let cy = hf * (0.24 + ((seed >> 16) & 0xFF) as f32 / 255.0 * 0.46);
    let radius = wf.min(hf) * (0.20 + ((seed >> 24) & 0xFF) as f32 / 255.0 * 0.18);
    let r2 = radius * radius;
    let ring_in = (radius * 0.72) * (radius * 0.72);
    let ring_out = (radius * 1.12) * (radius * 1.12);
    let horizon = hf * (0.56 + ((seed >> 32) & 0xFF) as f32 / 255.0 * 0.18);
    let slope = (((seed >> 40) & 0xFF) as f32 / 255.0 - 0.5) * 0.65;

    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        let yf = y as f32;
        let ty = yf / hf;
        let dy = yf - cy;
        let dy2 = dy * dy;
        let base_r = lerp(top[0], bot[0], ty);
        let base_g = lerp(top[1], bot[1], ty);
        let base_b = lerp(top[2], bot[2], ty);

        let row_offset = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            let xf = x as f32;
            let tx = xf / wf;
            let dx = xf - cx;
            let d2 = dx * dx + dy2;

            let mut r = base_r + (tx - 0.5) * 18.0;
            let mut g = base_g + (0.5 - tx) * 14.0;
            let mut b = base_b + (tx - 0.5) * 22.0;

            match motif {
                0 => {
                    // Sun disc above a sloped architectural horizon.
                    if d2 < r2 {
                        let k = 1.0 - (d2 / r2) * 0.35;
                        r = lerp(r, highlight[0], k);
                        g = lerp(g, highlight[1], k);
                        b = lerp(b, highlight[2], k);
                    }
                    let ridge = horizon + (xf - wf * 0.5) * slope;
                    if yf > ridge {
                        let depth = ((yf - ridge) / (hf * 0.45)).min(1.0);
                        r = lerp(r * 0.62, accent[0] * 0.52, depth);
                        g = lerp(g * 0.62, accent[1] * 0.52, depth);
                        b = lerp(b * 0.66, accent[2] * 0.58, depth);
                    }
                }
                1 => {
                    // Diagonal layered light planes.
                    let band = xf * 0.72 + yf * (0.45 + slope.abs());
                    if band > wf * 0.52 && band < wf * 0.94 {
                        r = lerp(r, accent[0], 0.46);
                        g = lerp(g, accent[1], 0.46);
                        b = lerp(b, accent[2], 0.46);
                    }
                    if d2 < r2 * 0.55 {
                        r = lerp(r, highlight[0], 0.72);
                        g = lerp(g, highlight[1], 0.72);
                        b = lerp(b, highlight[2], 0.72);
                    }
                }
                2 => {
                    // Concentric ring poster composition.
                    if d2 >= ring_in && d2 <= ring_out {
                        r = lerp(r, highlight[0], 0.80);
                        g = lerp(g, highlight[1], 0.80);
                        b = lerp(b, highlight[2], 0.80);
                    } else if d2 < ring_in * 0.55 {
                        r = lerp(r, accent[0], 0.68);
                        g = lerp(g, accent[1], 0.68);
                        b = lerp(b, accent[2], 0.68);
                    }
                }
                3 => {
                    // Architectural window grid with warm accent block.
                    let gx = x % 32;
                    let gy = y % 32;
                    if gx < 2 || gy < 2 {
                        r = lerp(r, highlight[0], 0.22);
                        g = lerp(g, highlight[1], 0.22);
                        b = lerp(b, highlight[2], 0.22);
                    }
                    if xf > cx - radius * 0.7
                        && xf < cx + radius * 0.7
                        && yf > cy - radius * 0.8
                        && yf < cy + radius * 0.8
                    {
                        r = lerp(r, accent[0], 0.58);
                        g = lerp(g, accent[1], 0.58);
                        b = lerp(b, accent[2], 0.58);
                    }
                }
                _ => {
                    // Split duotone arch with luminous crown.
                    let arch_y = cy + radius * 0.4;
                    let in_arch =
                        (yf >= arch_y && (xf - cx).abs() < radius) || (yf < arch_y && d2 < r2);
                    if in_arch {
                        let k = 0.75 - ty * 0.25;
                        r = lerp(r, accent[0], k);
                        g = lerp(g, accent[1], k);
                        b = lerp(b, accent[2], k);
                    }
                    if (yf - horizon).abs() < 3.0 {
                        r = lerp(r, highlight[0], 0.65);
                        g = lerp(g, highlight[1], 0.65);
                        b = lerp(b, highlight[2], 0.65);
                    }
                }
            }

            // Subtle deterministic 2x2 Bayer-like grain to prevent flat banding.
            let dither = ((((x ^ y) & 1) as f32) - 0.5) * 3.0;
            let px = row_offset + (x as usize) * 4;
            rgba[px] = (r + dither).clamp(0.0, 255.0) as u8;
            rgba[px + 1] = (g + dither).clamp(0.0, 255.0) as u8;
            rgba[px + 2] = (b + dither).clamp(0.0, 255.0) as u8;
            rgba[px + 3] = 255;
        }
    }

    (w, h, rgba)
}

fn tile_palette(seed: u64) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
    const PALETTES: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 10] = [
        (
            [28.0, 44.0, 74.0],
            [16.0, 24.0, 42.0],
            [82.0, 152.0, 214.0],
            [238.0, 198.0, 134.0],
        ),
        (
            [54.0, 36.0, 58.0],
            [22.0, 18.0, 32.0],
            [192.0, 102.0, 118.0],
            [244.0, 206.0, 168.0],
        ),
        (
            [24.0, 56.0, 52.0],
            [14.0, 28.0, 30.0],
            [72.0, 174.0, 148.0],
            [218.0, 236.0, 194.0],
        ),
        (
            [68.0, 44.0, 32.0],
            [28.0, 20.0, 18.0],
            [210.0, 126.0, 74.0],
            [248.0, 222.0, 178.0],
        ),
        (
            [38.0, 44.0, 56.0],
            [18.0, 20.0, 28.0],
            [122.0, 146.0, 182.0],
            [226.0, 234.0, 242.0],
        ),
        (
            [34.0, 52.0, 68.0],
            [18.0, 24.0, 36.0],
            [92.0, 182.0, 198.0],
            [242.0, 232.0, 204.0],
        ),
        (
            [64.0, 34.0, 46.0],
            [24.0, 16.0, 24.0],
            [212.0, 98.0, 126.0],
            [246.0, 214.0, 188.0],
        ),
        (
            [44.0, 54.0, 34.0],
            [20.0, 26.0, 18.0],
            [142.0, 176.0, 96.0],
            [238.0, 234.0, 188.0],
        ),
        (
            [42.0, 36.0, 72.0],
            [18.0, 16.0, 36.0],
            [144.0, 118.0, 218.0],
            [236.0, 202.0, 226.0],
        ),
        (
            [58.0, 50.0, 42.0],
            [24.0, 22.0, 20.0],
            [184.0, 152.0, 116.0],
            [244.0, 234.0, 218.0],
        ),
    ];
    PALETTES[(seed as usize) % PALETTES.len()]
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fnv1a_rgba(w: u32, h: u32, bytes: &[u8]) -> u64 {
        let mut h_acc = 0xcbf2_9ce4_8422_2325_u64;
        for b in w.to_le_bytes().into_iter().chain(h.to_le_bytes()) {
            h_acc = (h_acc ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        for &b in bytes {
            h_acc = (h_acc ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h_acc
    }

    #[test]
    fn catalog_is_deterministic_with_7300_items_and_lazy_128_tiles() {
        let a = Catalog::build();
        let b = Catalog::build();
        assert_eq!(a.items.len(), ITEM_COUNT);
        assert_eq!(
            a.materialized_tile_count(),
            0,
            "off-screen tiles must stay unmaterialized on startup"
        );
        assert!(
            !a.has_uniform_keys() && !a.has_masonry_keys(),
            "key slabs must initialize lazily"
        );
        assert_eq!(a.items[0].title_string(), b.items[0].title_string());
        assert_eq!(a.items[7_299].title_string(), b.items[7_299].title_string());
        assert_eq!(a.items[42].palette_seed, b.items[42].palette_seed);
        assert_eq!(a.uniform_key(0), "u-0");
        assert_eq!(a.uniform_key(7_299), "u-7299");
        assert!(
            a.has_uniform_keys() && !a.has_masonry_keys(),
            "uniform mode must not build masonry keys"
        );
        assert_eq!(a.masonry_key(0), "m-0");
        assert_eq!(a.masonry_key(7_299), "m-7299");
        assert!(a.has_masonry_keys());
        a.warm_all_tiles();
        for idx in 0..TILE_POOL_SIZE {
            assert!(
                a.tile(idx)
                    .with_rgba(|w, h, bytes| w > 0 && h > 0 && !bytes.is_empty())
                    .unwrap_or(false)
            );
        }
        assert_eq!(a.materialized_tile_count(), TILE_POOL_SIZE);
    }

    #[test]
    fn gpu_only_tile_reload_preserves_exact_pixel_hashes_via_real_on_reload_dispatch() {
        let catalog = Catalog::build();
        for idx in [0usize, 1, 7, 15, 31, 63, 127] {
            let px = catalog.tile(idx);
            let initial = px
                .with_rgba(|w, h, bytes| (w, h, fnv1a_rgba(w, h, bytes)))
                .expect("pre-upload GPU-only tile keeps RGBA readable");
            let (tw, th, _) = initial;
            let sig_before = px.signature();

            // Paint the tile into a real Runtime ImageAtlas, drain + release CPU RGBA bytes,
            // then clear the atlas so Rune itself fires the registered `on_reload` callback.
            let mut rt = rune::runtime::Runtime::new(
                (px.clone(), tw as f32, th as f32),
                |(p, w, h), _| {
                    rune::el()
                        .size(*w, *h)
                        .pixels_fit(p, rune::SurfaceFit::Fill)
                },
                (tw as f32, th as f32),
                rune::Env::new(true, 1.0),
            );
            let _ = rt.frame(0.0);
            {
                let paint = rt.paint_buffers_mut();
                let mut dirty = Vec::new();
                paint.images.take_dirty_pages(&mut dirty);
                for page in dirty {
                    paint
                        .images
                        .drain_page_uploads(page, false, |_, _, _, _, _| {});
                }
                paint.images.release_cpu_pages();
                assert!(
                    px.with_rgba(|_, _, _| ()).is_none(),
                    "tile {idx} CPU RGBA bytes must release after upload",
                );
                assert!(
                    paint.images.clear(),
                    "atlas clear must evict uploaded tile {idx}"
                );
            }

            // Registered `on_reload` callback must have run synchronously and restored exact bytes.
            let reloaded = px
                .with_rgba(|w, h, bytes| (w, h, fnv1a_rgba(w, h, bytes)))
                .expect("real on_reload dispatch must restore tile RGBA bytes");
            assert_eq!(
                reloaded, initial,
                "tile {idx} hash must stay byte-identical across on_reload"
            );
            assert_ne!(
                px.signature(),
                sig_before,
                "on_reload must bump Pixels generation"
            );
        }
    }

    #[test]
    fn filter_indices_matches_tag_and_query() {
        let catalog = Catalog::build();
        let all = catalog.filter_indices("", None);
        assert_eq!(all.len(), ITEM_COUNT);
        let arch = catalog.filter_indices("", Some(0));
        assert!(!arch.is_empty() && arch.len() < ITEM_COUNT);
        assert!(arch.iter().all(|&i| catalog.items[i].tag_index == 0));
        let single = catalog.filter_indices("#0001", None);
        assert_eq!(single, vec![0]);
    }

    #[test]
    fn prune_unshown_tiles_keeps_explicitly_visible_tiles_even_with_cpu_bytes_and_drops_offscreen()
    {
        let mut catalog = Catalog::build();
        let visible_uploaded_sig = catalog.tile(0).signature();
        let visible_cpu_sig = catalog.tile(1).signature();
        let offscreen_sig = catalog.tile(2).signature();
        assert_eq!(catalog.materialized_tile_count(), 3);

        // Tile 1 still holds CPU RGBA bytes (e.g. CPU renderer or upload handover) yet stays warm
        // because it is explicitly in `visible_mask`; only offscreen tile 2 is cleared.
        assert!(catalog.tile(1).with_rgba(|_, _, _| ()).is_some());
        let visible_mask = tile_mask_bit(0) | tile_mask_bit(1);
        assert_eq!(catalog.prune_unshown_tiles(visible_mask), 1);
        assert_eq!(catalog.materialized_tile_count(), 2);
        assert_eq!(catalog.tile(0).signature(), visible_uploaded_sig);
        assert_eq!(catalog.tile(1).signature(), visible_cpu_sig);
        assert_ne!(catalog.tile(2).signature(), offscreen_sig);
    }

    #[test]
    fn prewarm_tiles_parallel_materializes_exact_subset_matching_serial_raster() {
        let mut catalog = Catalog::build();
        let mut mask = 0u128;
        for idx in [0usize, 3, 7, 15, 24, 31, 48, 63, 95, 127] {
            mask |= tile_mask_bit(idx);
        }
        catalog.prewarm_tiles(mask);
        assert_eq!(
            catalog.materialized_tile_count(),
            mask.count_ones() as usize
        );

        for idx in [0usize, 3, 7, 15, 24, 31, 48, 63, 95, 127] {
            let (ew, eh, ergba) = rasterize_tile_rgba(idx);
            let expected = (ew, eh, fnv1a_rgba(ew, eh, &ergba));
            let actual = catalog
                .tile(idx)
                .with_rgba(|w, h, bytes| (w, h, fnv1a_rgba(w, h, bytes)))
                .expect("prewarmed tile must hold pre-upload RGBA bytes");
            assert_eq!(
                actual, expected,
                "parallel prewarmed tile {idx} must match serial raster"
            );
        }

        let keep = tile_mask_bit(0) | tile_mask_bit(7);
        assert_eq!(catalog.prune_unshown_tiles(keep), 8);
        assert_eq!(catalog.materialized_tile_count(), 2);
    }
}
