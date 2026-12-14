//! Deterministic 7,300-item catalog and procedural RGBA image tile pool.

use rune::{Color, Pixels, oklch};

/// Total number of items in the reproducible shelf catalog.
pub const ITEM_COUNT: usize = 7_300;

/// Number of distinct procedural RGBA artwork tiles shared across the catalog.
pub const TILE_POOL_SIZE: usize = 128;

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
    "Alpine", "Amber", "Basalt", "Cinder", "Cobalt", "Dusk", "Glacier", "Harbor",
    "Indigo", "Juniper", "Limestone", "Misty", "Nordic", "Ochre", "Quartz", "Solstice",
];

const NOUNS: [&str; 16] = [
    "Atrium", "Canyon", "Courtyard", "Dune", "Facade", "Gallery", "Horizon", "Lantern",
    "Meadow", "Pavilion", "Promenade", "Ridge", "Sanctuary", "Studio", "Terrace", "Vista",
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

/// Metadata for one item in the 7,300-item image shelf.
#[derive(Clone, Debug)]
pub struct CatalogItem {
    pub id: usize,
    pub title: String,
    pub subtitle: &'static str,
    pub tag: &'static str,
    pub tag_index: u8,
    pub aspect_ratio: f32,
    pub palette_seed: u32,
    pub tile_index: usize,
    pub accent: Color,
}

/// Deterministic catalog paired with its cached procedural RGBA `Pixels` pool.
pub struct Catalog {
    pub items: Vec<CatalogItem>,
    pub tiles: Vec<Pixels>,
}

impl Catalog {
    /// Builds all 128 procedural RGBA image tiles and all 7,300 deterministic catalog items.
    pub fn build() -> Self {
        let tiles: Vec<Pixels> = (0..TILE_POOL_SIZE).map(generate_tile).collect();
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

            let adj = ADJECTIVES[(id + h1) % ADJECTIVES.len()];
            let noun = NOUNS[(id / ADJECTIVES.len() + h2) % NOUNS.len()];
            let title = format!("{adj} {noun} #{:04}", id + 1);
            let subtitle = SUBTITLES[(h1 + h3) % SUBTITLES.len()];
            let palette_seed = (state ^ (state >> 32)) as u32;
            let hue = ((palette_seed % 360) as f32) * 0.85 + 20.0;

            items.push(CatalogItem {
                id,
                title,
                subtitle,
                tag: TAGS[usize::from(tag_index)],
                tag_index,
                aspect_ratio: tw as f32 / th as f32,
                palette_seed,
                tile_index,
                accent: oklch(0.72, 0.13, hue % 360.0),
            });
        }

        Self { items, tiles }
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
                    || item.title.to_ascii_lowercase().contains(&needle)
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

/// Generates one crisp procedural gradient + geometric artwork tile as `rune::Pixels`.
fn generate_tile(index: usize) -> Pixels {
    let (w, h) = ASPECT_BUCKETS[index % ASPECT_BUCKETS.len()];
    let seed = splitmix64((index as u64).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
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
                    if xf > cx - radius * 0.7 && xf < cx + radius * 0.7 && yf > cy - radius * 0.8 && yf < cy + radius * 0.8 {
                        r = lerp(r, accent[0], 0.58);
                        g = lerp(g, accent[1], 0.58);
                        b = lerp(b, accent[2], 0.58);
                    }
                }
                _ => {
                    // Split duotone arch with luminous crown.
                    let arch_y = cy + radius * 0.4;
                    let in_arch = (yf >= arch_y && (xf - cx).abs() < radius) || (yf < arch_y && d2 < r2);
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

    Pixels::from_rgba(w, h, rgba)
}

fn tile_palette(seed: u64) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
    const PALETTES: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 10] = [
        ([28.0, 44.0, 74.0], [16.0, 24.0, 42.0], [82.0, 152.0, 214.0], [238.0, 198.0, 134.0]),
        ([54.0, 36.0, 58.0], [22.0, 18.0, 32.0], [192.0, 102.0, 118.0], [244.0, 206.0, 168.0]),
        ([24.0, 56.0, 52.0], [14.0, 28.0, 30.0], [72.0, 174.0, 148.0], [218.0, 236.0, 194.0]),
        ([68.0, 44.0, 32.0], [28.0, 20.0, 18.0], [210.0, 126.0, 74.0], [248.0, 222.0, 178.0]),
        ([38.0, 44.0, 56.0], [18.0, 20.0, 28.0], [122.0, 146.0, 182.0], [226.0, 234.0, 242.0]),
        ([34.0, 52.0, 68.0], [18.0, 24.0, 36.0], [92.0, 182.0, 198.0], [242.0, 232.0, 204.0]),
        ([64.0, 34.0, 46.0], [24.0, 16.0, 24.0], [212.0, 98.0, 126.0], [246.0, 214.0, 188.0]),
        ([44.0, 54.0, 34.0], [20.0, 26.0, 18.0], [142.0, 176.0, 96.0], [238.0, 234.0, 188.0]),
        ([42.0, 36.0, 72.0], [18.0, 16.0, 36.0], [144.0, 118.0, 218.0], [236.0, 202.0, 226.0]),
        ([58.0, 50.0, 42.0], [24.0, 22.0, 20.0], [184.0, 152.0, 116.0], [244.0, 234.0, 218.0]),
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

    #[test]
    fn catalog_is_deterministic_with_7300_items_and_128_tiles() {
        let a = Catalog::build();
        let b = Catalog::build();
        assert_eq!(a.items.len(), ITEM_COUNT);
        assert_eq!(a.tiles.len(), TILE_POOL_SIZE);
        assert_eq!(a.items[0].title, b.items[0].title);
        assert_eq!(a.items[7_299].title, b.items[7_299].title);
        assert_eq!(a.items[42].palette_seed, b.items[42].palette_seed);
        assert!(a.tiles.iter().all(|p| p.with_rgba(|w, h, bytes| w > 0 && h > 0 && !bytes.is_empty()).unwrap_or(false)));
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
}