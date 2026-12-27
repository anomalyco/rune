//! Glyphs drawn from their outlines on the GPU, by Windfoil's closed-form box filter
//! (DesLauriers 2026) over quadratic pieces, with CoreText's outline dilation applied per pixel.
//! The store holds each glyph once for every size; a glyph quad names its record, pen, scale and
//! dilation radius, and the uber shader integrates its coverage.

#[doc(hidden)]
pub mod build;
#[doc(hidden)]
pub mod cover;
mod diagram;
#[doc(hidden)]
pub mod fill;
#[doc(hidden)]
pub mod lanes;
mod path;
#[doc(hidden)]
pub mod store;

#[doc(hidden)]
pub use path::{Emit, PathEffect};
#[doc(hidden)] pub use path::{Frame, Paths};
// `coverage` is also the CPU renderer's, for glyphs it draws straight from outlines.
#[doc(hidden)]
pub use build::DiagramBuildStats;
#[doc(hidden)]
pub use cover::coverage;
#[doc(hidden)]
pub use diagram::{
    CompiledDiagramPath, DEFAULT_DIAGRAM_CACHE_MAX_BYTES, DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES,
    DEFAULT_DIAGRAM_MAX_RESIDENTS, DEFAULT_MAX_DIAGRAM_STORE_TEXELS, DiagramPathCache,
    DiagramPathResolution, ResolvedAnalyticPath, classify_diagram_path, compile_diagram_path,
};
pub use fill::Census;
#[doc(hidden)] pub use fill::fill_mask;
#[doc(hidden)]
pub use fill::{RowGroupsScratch, fill_shared, fill_shared_arena, share_rows, share_rows_into};
#[doc(hidden)]
pub use lanes::{F4, F8, Lanes, Portable};
#[doc(hidden)] pub use store::{Found, Glyph, Key};
#[doc(hidden)]
pub use store::{OutlineBacking, OutlineStore, Support, WIDTH};

use rune_font::{
    F2Dot14, FontRef, GlyphId, GlyphScratch, HintInstance, HintMode, OutlineSink,
    outline_glyph_hinted, tags,
};

/// What the uber shader needs to draw a glyph from its outline: a `KIND_GLYPH` instance with
/// `radii = [pen x, pen y, scale, zoom]` and `border = [record, hint, radius, coverage]`.
///
/// Coverage is computed in rest pixels, the glyph's own raster, and a device pixel spans
/// `1 / zoom` of them: a zoomed glyph is its resting outline magnified, so it never changes
/// shape when the zoom lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    /// Where the baseline origin sits, in device px.
    pub pen: [f32; 2],
    /// Rest px per font unit.
    pub scale: f32,
    /// Device px per rest px.
    pub zoom: f32,
    /// The glyph's record in the outline store.
    pub record: u32,
    /// Its CoreGraphics hint transform's record, 0 for none.
    pub hint: u32,
    /// The dilation radius, rest px.
    pub radius: f32,
    /// The coverage function (`coretext_match::Coverage`): 0 Windfoil's box, 1 Slug's rays, 2 RGB subpixel, 4 BGR subpixel.
    #[doc(hidden)]
    pub coverage: u32,
}

/// What fits a glyph's outline to the pixel grid before it's stored, at a ppem.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Hinting {
    None,
    /// The font's own TrueType hints (horizontal LCD v40 target).
    TrueType(f32),
    /// Light vertical autohint (`rune_font::HintMode::AutoLight`): heights to the grid, widths kept.
    Auto(f32),
    /// The font's own TrueType hints in the vertical direction only, as DirectWrite's natural
    /// modes run them for Chromium (FreeType's v40 interpreter, which skips horizontal moves):
    /// heights and horizontal stems on the grid, widths and advances as designed.
    Vertical(f32),
    /// The font's own TrueType hints along both X and Y axes (`rune_font::HintMode::Mono`,
    /// without v40 backward compatibility), keeping vertical stems crisp in grayscale masks.
    Mono(f32),
}

impl Hinting {
    /// The store key's part for it: 0, or a ppem's bits tagged by the kind in the top half.
    #[doc(hidden)] pub fn key(self) -> u64 {
        match self {
            Hinting::None => 0,
            Hinting::TrueType(ppem) => u64::from(ppem.to_bits()),
            Hinting::Auto(ppem) => 1 << 32 | u64::from(ppem.to_bits()),
            Hinting::Vertical(ppem) => 2 << 32 | u64::from(ppem.to_bits()),
            Hinting::Mono(ppem) => 3 << 32 | u64::from(ppem.to_bits()),
        }
    }

    /// Reconstructs the [`Hinting`] value previously encoded by [`Self::key`].
    #[doc(hidden)] pub fn from_key(bits: u64) -> Self {
        if bits == 0 {
            return Hinting::None;
        }
        let ppem = f32::from_bits(bits as u32);
        match bits >> 32 {
            0 => Hinting::TrueType(ppem),
            1 => Hinting::Auto(ppem),
            2 => Hinting::Vertical(ppem),
            3 => Hinting::Mono(ppem),
            _ => Hinting::None,
        }
    }
}

/// The text weight of `FontSmoothing::Windfoil`: CoreText's dilation radius times this. CoreText
/// flattens curves into chords before its coverage, which takes ink off every curve; Windfoil
/// integrates the curves exactly, so the same radius draws heavier: 0.93 puts its ink within 1% of
/// CoreText's for Inter at 1x, 1.5x and 2x, light and dark (`examples/text_gpu.rs`).
#[doc(hidden)] pub const TEXT_WEIGHT: f64 = 0.93;

/// Rest px the hint transform moves a point at most, which the shader looks past
/// (`OUTLINE_HINT_REACH` in shader.wgsl).
#[doc(hidden)] pub const HINT_REACH: f32 = 1.5;

impl Outline {
    /// The device px rect `[x, y, w, h]` that holds every pixel the glyph touches, from its ink
    /// box in font units.
    #[doc(hidden)] pub fn rect(&self, bbox: [f32; 4]) -> [f32; 4] {
        let (s, r, z) = (self.scale, self.radius, self.zoom);
        let reach = if self.hint != 0 { HINT_REACH } else { 0.0 };
        // Rest px, y up: sides grow by r, tops by 2r, and a pixel's reach either side.
        let x0 = bbox[0] * s - r - 1.0;
        let x1 = bbox[2] * s + r + 1.0;
        let y0 = bbox[1] * s - reach - 1.0;
        let y1 = bbox[3] * s + 2.0 * r + reach + 1.0;
        [self.pen[0] + x0 * z, self.pen[1] - y1 * z, (x1 - x0) * z, (y1 - y0) * z]
    }
}

/// Metadata returned alongside texels written into a caller-reused scratch buffer by
/// [`extract_into`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct ExtractedMeta {
    pub bbox: [f32; 4],
    pub upem: f32,
}

/// Post-call outlier byte caps on thread-local outline extraction scratch buffers so one dense
/// decorative glyph does not pin peak heap capacity on the layout thread.
#[doc(hidden)]
pub const EXTRACT_COMMANDS_MAX_BYTES: usize = 32 * 1024;
#[doc(hidden)]
pub const EXTRACT_TEXELS_MAX_BYTES: usize = 32 * 1024;
#[doc(hidden)]
pub const EXTRACT_BUILD_MAX_BYTES: usize = 64 * 1024;

struct ExtractScratch {
    commands: Vec<rune_svg::Command>,
    location: Vec<F2Dot14>,
    texels: Vec<[u32; 4]>,
    glyph: GlyphScratch,
    build: build::BuildScratch,
    gauge: procwatch::Lease,
}

impl ExtractScratch {
    fn new() -> Self {
        Self {
            commands: Vec::new(),
            location: Vec::new(),
            texels: Vec::new(),
            glyph: GlyphScratch::new(),
            build: build::BuildScratch::new(),
            gauge: procwatch::Lease::empty(&store::OUTLINE_GAUGE),
        }
    }

    fn heap_bytes(&self) -> usize {
        self.commands
            .capacity()
            .saturating_mul(std::mem::size_of::<rune_svg::Command>())
            .saturating_add(
                self.location
                    .capacity()
                    .saturating_mul(std::mem::size_of::<F2Dot14>()),
            )
            .saturating_add(
                self.texels
                    .capacity()
                    .saturating_mul(std::mem::size_of::<[u32; 4]>()),
            )
            .saturating_add(self.glyph.allocated_bytes())
            .saturating_add(self.build.heap_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        let bytes = self.heap_bytes();
        self.gauge.set(bytes);
    }

    fn finish_call(&mut self) {
        self.commands.clear();
        self.location.clear();
        self.texels.clear();
        self.build.clear_active();
        if self.commands.capacity().saturating_mul(std::mem::size_of::<rune_svg::Command>())
            > EXTRACT_COMMANDS_MAX_BYTES
        {
            self.commands = Vec::new();
        }
        if self.texels.capacity().saturating_mul(std::mem::size_of::<[u32; 4]>())
            > EXTRACT_TEXELS_MAX_BYTES
        {
            self.texels = Vec::new();
        }
        if self.build.heap_bytes() > EXTRACT_BUILD_MAX_BYTES {
            self.build = build::BuildScratch::new();
        }
        self.sync_gauge();
    }
}

/// `glyph`'s outline in font units leaning by `skew` degrees, built into a store record: the
/// design outline, or the one its TrueType hints fit to the pixel grid at `hinted` ppem. `id` is
/// the font blob's, which names the font for as long as the process runs. Reuses thread-local
/// `commands`, `location`, and `build` scratch buffers to avoid per-glyph temporary allocations.
#[allow(dead_code, clippy::too_many_arguments)]
#[doc(hidden)] pub fn extract(font: &FontRef<'_>, id: u64, index: u32, coords: &[i16], glyph: u16, skew: u8, hinting: Hinting) -> Option<build::Built> {
    let upem = font.head().ok()?.units_per_em;
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let out = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location, &mut scratch.glyph)?;
            let mut texels = Vec::new();
            let bbox = build::build_into_with_scratch(scratch.commands.iter().copied(), unit, lean, &mut scratch.build, &mut texels)?;
            Some(build::Built { texels, bbox, upem: upem as f32 })
        })();
        scratch.finish_call();
        out
    })
}

/// Like [`extract`], writing the built texels directly into caller-provided `out_texels` via
/// [`build::build_into_with_scratch`] so repeated glyph re-extractions reuse one `Vec<[u32; 4]>`
/// buffer and thread-local build scratch without temporary allocations or clones.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn extract_into(
    font: &FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    skew: u8,
    hinting: Hinting,
    out_texels: &mut Vec<[u32; 4]>,
) -> Option<ExtractedMeta> {
    let upem = font.head().ok()?.units_per_em;
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let out = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location, &mut scratch.glyph)?;
            let bbox = build::build_into_with_scratch(scratch.commands.iter().copied(), unit, lean, &mut scratch.build, out_texels)?;
            Some(ExtractedMeta { bbox, upem: upem as f32 })
        })();
        scratch.finish_call();
        out
    })
}

/// Looks up `key` in `store`, extracting and building directly into `store` on a miss via
/// thread-local `EXTRACT_SCRATCH` with zero per-glyph heap allocations once warmed.
///
/// Cache hits return before touching `EXTRACT_SCRATCH` or invoking `on_miss`. The guard returned
/// by `on_miss` stays alive across extraction and build.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn extract_into_store<G>(
    store: &mut OutlineStore,
    key: Key,
    font: &FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    skew: u8,
    hinting: Hinting,
    on_miss: impl FnOnce() -> G,
) -> Found {
    if let Some(found) = store.cached_glyph(&key) {
        return found;
    }
    let _miss_guard = on_miss();
    let Ok(head) = font.head() else {
        store.record_empty(key);
        return Found::Empty;
    };
    let upem = head.units_per_em;
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let found = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location, &mut scratch.glyph)?;
            let bbox = build::build_into_with_scratch(scratch.commands.iter().copied(), unit, lean, &mut scratch.build, &mut scratch.texels)?;
            Some(store.insert_glyph_texels(key, &scratch.texels, bbox, upem as f32))
        })();
        scratch.finish_call();
        match found {
            Some(found) => found,
            None => {
                store.record_empty(key);
                Found::Empty
            }
        }
    })
}

/// Runs `f` with a thread-local reusable `Vec<[u32; 4]>` scratch buffer for zero-alloc glyph
/// extraction into [`OutlineStore::glyph_with`].
#[doc(hidden)] pub fn with_texel_scratch<R>(f: impl FnOnce(&mut Vec<[u32; 4]>) -> R) -> R {
    let mut buf = EXTRACT_SCRATCH.with_borrow_mut(|s| {
        let buf = std::mem::take(&mut s.texels);
        s.sync_gauge();
        buf
    });
    let out = f(&mut buf);
    buf.clear();
    EXTRACT_SCRATCH.with_borrow_mut(|s| {
        let bytes = buf.capacity().saturating_mul(std::mem::size_of::<[u32; 4]>());
        if bytes <= EXTRACT_TEXELS_MAX_BYTES && buf.capacity() > s.texels.capacity() {
            s.texels = buf;
        }
        s.sync_gauge();
    });
    out
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn extract_commands_into(
    font: &FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    upem: u16,
    hinting: Hinting,
    commands: &mut Vec<rune_svg::Command>,
    location: &mut Vec<F2Dot14>,
    glyph_scratch: &mut GlyphScratch,
) -> Option<f64> {
    commands.clear();
    glyph_scratch.with_font_id(id, index, |glyph_scratch| match hinting {
        Hinting::None => {
            location.clear();
            location.extend(coords.iter().map(|&c| F2Dot14::from_raw(c)));
            let mut pen = Pen(commands);
            font.outline_glyph(GlyphId::new(glyph), location, glyph_scratch, &mut pen).ok()?;
            Some(1.0)
        }
        Hinting::TrueType(ppem) => {
            hinted_into(font, id, index, coords, glyph, ppem, HintKind::TrueType, commands, location, glyph_scratch)?;
            Some(upem as f64 / ppem as f64)
        }
        Hinting::Auto(ppem) => {
            hinted_into(font, id, index, coords, glyph, ppem, HintKind::Auto, commands, location, glyph_scratch)?;
            Some(upem as f64 / ppem as f64)
        }
        Hinting::Vertical(ppem) => {
            hinted_into(font, id, index, coords, glyph, ppem, HintKind::Vertical, commands, location, glyph_scratch)?;
            Some(upem as f64 / ppem as f64)
        }
        Hinting::Mono(ppem) => {
            hinted_into(font, id, index, coords, glyph, ppem, HintKind::Mono, commands, location, glyph_scratch)?;
            Some(upem as f64 / ppem as f64)
        }
    })
}

/// How many hinting instances a thread keeps: a screen's text is a few faces at a few sizes.
#[doc(hidden)]
pub const HINTERS_KEPT: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum HintKind {
    /// Full smooth hinting (horizontal LCD target with linear metrics preserved).
    TrueType,
    /// FreeType's light autohint.
    Auto,
    /// TrueType v40 interpreter, vertical-only (DirectWrite natural mode).
    Vertical,
    /// Full X and Y TrueType hinting (`rune_font::HintMode::Mono`) for grayscale masks.
    Mono,
}

/// What a hinting instance was made for.
#[derive(Clone, PartialEq)]
struct HinterKey {
    font: u64,
    index: u32,
    ppem: u32,
    kind: HintKind,
    coords: Box<[i16]>,
}

impl HinterKey {
    /// Whether this key was made for these inputs, compared field by field so a hit builds no key.
    #[inline]
    fn is(&self, font: u64, index: u32, ppem: u32, kind: HintKind, coords: &[i16]) -> bool {
        self.font == font
            && self.index == index
            && self.ppem == ppem
            && self.kind == kind
            && *self.coords == *coords
    }
}

rune_core::tls::thread_local! {
    /// The hinting instances this thread made last, the latest used at the end. Making one runs
    /// the font's own set-up programs (`fpgm`, then `prep` at the size), which for the built-in
    /// Inter took as long as a dozen glyphs' outlines; a glyph only reads it, so every glyph of a
    /// face at one size draws with the same one.
    static HINTERS: std::cell::RefCell<Vec<(HinterKey, HintInstance)>> = const { std::cell::RefCell::new(Vec::new()) };
    static EXTRACT_SCRATCH: std::cell::RefCell<ExtractScratch> = std::cell::RefCell::new(ExtractScratch::new());
    /// How many hinting instances this thread has made.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub static HINTERS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Browser `wasm32` hinting policy: never selects `HintMode::AutoLight` /
/// `HintMode::AutoFallback`. Uses the TrueType bytecode interpreter (`SmoothLcd` / `Mono` /
/// `Vertical`) for hinted TrueType (`glyf` with bytecode) and returns `None` (unhinted outlines)
/// for `HintKind::Auto`, CFF/CFF2, or unhinted WOFF2 fonts.
#[cfg(any(test, feature = "test-hooks", all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn web_hinting_options(kind: HintKind, has_glyf: bool, has_hinting: bool) -> Option<HintMode> {
    if !has_glyf || !has_hinting {
        return None;
    }
    match kind {
        HintKind::TrueType => Some(HintMode::SmoothLcd),
        HintKind::Mono => Some(HintMode::Mono),
        HintKind::Vertical => Some(HintMode::Vertical),
        HintKind::Auto => None,
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn hinting_options(kind: HintKind, font: &FontRef<'_>, has_glyf: bool) -> Option<HintMode> {
    Some(match kind {
        // Match the prior `AutoFallback` + `SmoothMode::Lcd` behavior: use the requested bytecode
        // target (`SmoothLcd` clearing `GETINFO` grayscale ClearType, or `Mono` for full X+Y
        // grayscale grid-fit) for hinted TrueType (e.g. CJK <= 24 ppem) and for CFF/CFF2 (which
        // bypasses `AutoLight` and emits scaled outlines in `outline_glyph_hinted`); only unhinted
        // TrueType falls back to `AutoLight`.
        HintKind::TrueType | HintKind::Mono => {
            if !has_glyf || font.has_cff() || font.has_hinting() {
                if kind == HintKind::Mono {
                    HintMode::Mono
                } else {
                    HintMode::SmoothLcd
                }
            } else {
                HintMode::AutoLight
            }
        }
        HintKind::Vertical => HintMode::Vertical,
        HintKind::Auto => HintMode::AutoLight,
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn hinting_options(kind: HintKind, font: &FontRef<'_>, has_glyf: bool) -> Option<HintMode> {
    web_hinting_options(kind, has_glyf, font.has_hinting())
}

/// `glyph`'s outline at `ppem` px, y up, hinted with `kind`: light vertical autohint
/// (`Auto`), the TrueType v40 interpreter vertically only (`Vertical`), or TrueType bytecode
/// (`TrueType` LCD or `Mono` X+Y grayscale) with light autohint fallback. On browser `wasm32`,
/// uses the TrueType interpreter for hinted TrueType and unhinted outlines for CFF/unhinted fonts
/// and `Auto`. `id` names the font (its blob's id): the hinting instance is kept under it.
#[allow(clippy::too_many_arguments)]
fn hinted_into(
    font: &FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    kind: HintKind,
    commands: &mut Vec<rune_svg::Command>,
    location: &mut Vec<F2Dot14>,
    glyph_scratch: &mut GlyphScratch,
) -> Option<()> {
    let has_glyf = font.table_record(tags::GLYF).is_some() && font.table_record(tags::LOCA).is_some();
    if (!has_glyf && !font.has_cff()) || font.maxp().ok().is_none_or(|m| glyph >= m.num_glyphs) {
        return None;
    }
    let gid = GlyphId::new(glyph);
    let Some(mode) = hinting_options(kind, font, has_glyf) else {
        let upem = font.head().ok()?.units_per_em;
        location.clear();
        location.extend(coords.iter().map(|&c| F2Dot14::from_raw(c)));
        let mut pen = Pen(commands);
        font.outline_glyph_scaled(gid, location, ppem / f32::from(upem), glyph_scratch, &mut pen).ok()?;
        return Some(());
    };
    let ppem_bits = ppem.to_bits();
    HINTERS.with_borrow_mut(|kept| {
        // Hit first: compare in place; only a miss copies `coords` into a new key.
        let hit = kept
            .iter()
            .position(|(k, _)| k.is(id, index, ppem_bits, kind, coords));
        let at = match hit {
            Some(at) => at,
            None => {
                let key = HinterKey {
                    font: id,
                    index,
                    ppem: ppem_bits,
                    kind,
                    coords: coords.into(),
                };
                location.clear();
                location.extend(coords.iter().map(|&c| F2Dot14::from_raw(c)));
                let instance = HintInstance::new(font, ppem, location, mode).ok()?;
                #[cfg(any(test, feature = "test-hooks"))]
                HINTERS_MADE.set(HINTERS_MADE.get() + 1);
                if kept.len() == HINTERS_KEPT {
                    kept[0] = (key, instance);
                    0
                } else {
                    kept.push((key, instance));
                    kept.len() - 1
                }
            }
        };
        // The one in use goes last, so the one dropped for a new face or size is the stalest.
        let last = kept.len() - 1;
        kept[at..].rotate_left(1);
        let mut pen = Pen(commands);
        outline_glyph_hinted(font, &kept[last].1, gid, glyph_scratch, &mut pen).ok()?;
        Some(())
    })
}

/// Collects `rune_font`'s outline into a caller-reused command buffer.
struct Pen<'a>(&'a mut Vec<rune_svg::Command>);

impl OutlineSink for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) { self.0.push(rune_svg::Command::MoveTo([x, y].into())); }
    fn line_to(&mut self, x: f32, y: f32) { self.0.push(rune_svg::Command::LineTo([x, y].into())); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) { self.0.push(rune_svg::Command::QuadTo([cx0, cy0].into(), [x, y].into())); }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.push(rune_svg::Command::CurveTo([cx0, cy0].into(), [cx1, cy1].into(), [x, y].into()));
    }
    fn close(&mut self) { self.0.push(rune_svg::Command::Close); }
}

/// Shrinks this thread's outline-fill and outline-extract scratch buffers and, on `idle_rest`,
/// clears cached thread-local hinting instances. Production idle-rest callers clear `measure::ink`
/// separately.
#[doc(hidden)] pub fn trim_thread_scratch(idle_rest: bool) {
    if crate::fonts::WEB_PLATFORM_TEXT { return; }
    fill::trim_scratch(idle_rest);
    EXTRACT_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                if idle_rest {
                    s.commands = Vec::new();
                    s.location = Vec::new();
                    s.texels = Vec::new();
                    s.glyph = GlyphScratch::new();
                    s.build = build::BuildScratch::new();
                } else {
                    if s.commands.capacity() > 512 {
                        s.commands.clear();
                        s.commands.shrink_to(256);
                    }
                    if s.location.capacity() > 32 {
                        s.location.clear();
                        s.location.shrink_to(16);
                    }
                    if s.texels.capacity() > 1024 {
                        s.texels.clear();
                        s.texels.shrink_to(512);
                    }
                    s.build.trim_soft();
                }
                s.sync_gauge();
            }
        })
        .ok();
    if idle_rest {
        HINTERS.try_with(|cell| {
            if let Ok(mut kept) = cell.try_borrow_mut() {
                kept.clear();
                kept.shrink_to(0);
            }
        }).ok();
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn hinted(
    font: &FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    kind: HintKind,
) -> Option<Vec<rune_svg::Command>> {
    let mut commands = Vec::new();
    let mut location = Vec::new();
    let mut glyph_scratch = GlyphScratch::new();
    hinted_into(font, id, index, coords, glyph, ppem, kind, &mut commands, &mut location, &mut glyph_scratch)?;
    Some(commands)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn hinters_len_for_test() -> usize {
    HINTERS.with_borrow(Vec::len)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn extract_scratch_caps_for_test() -> ([usize; 3], [usize; 6]) {
    EXTRACT_SCRATCH.with_borrow(|s| {
        ([s.commands.capacity(), s.location.capacity(), s.texels.capacity()], s.build.capacities_for_test())
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn extract_scratch_lens_for_test() -> ([usize; 3], [usize; 5]) {
    EXTRACT_SCRATCH.with_borrow(|s| {
        ([s.commands.len(), s.location.len(), s.texels.len()], s.build.active_lens_for_test())
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn extract_scratch_bytes_for_test() -> (usize, usize, usize) {
    EXTRACT_SCRATCH.with_borrow(|s| (s.heap_bytes(), s.build.heap_bytes(), s.gauge.bytes()))
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn inflate_extract_scratch_for_test(
    commands: usize,
    location: usize,
    texels: usize,
    quads: usize,
    buckets: usize,
    per_bucket: usize,
) {
    EXTRACT_SCRATCH.with_borrow_mut(|s| {
        s.commands.reserve(commands);
        s.location.reserve(location);
        s.texels.reserve(texels);
        s.build.inflate_for_test(quads, buckets, per_bucket);
        s.sync_gauge();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hinting_key_round_trips_and_separates_mono() {
        let cases = [
            Hinting::None,
            Hinting::TrueType(13.0),
            Hinting::Auto(13.0),
            Hinting::Vertical(13.0),
            Hinting::Mono(13.0),
            Hinting::Mono(12.5),
            Hinting::Mono(24.0),
        ];
        for (i, &h) in cases.iter().enumerate() {
            let key = h.key();
            assert_eq!(Hinting::from_key(key), h);
            for &other in &cases[..i] {
                assert_ne!(key, other.key(), "{h:?} collided with {other:?}");
            }
        }
        assert_eq!(Hinting::from_key((99u64 << 32) | 1), Hinting::None);
    }

    #[test]
    fn web_hinting_options_maps_mono_only_for_hinted_truetype() {
        assert_eq!(
            web_hinting_options(HintKind::Mono, true, true),
            Some(HintMode::Mono)
        );
        assert_eq!(web_hinting_options(HintKind::Mono, true, false), None);
        assert_eq!(web_hinting_options(HintKind::Mono, false, true), None);
        assert_eq!(
            web_hinting_options(HintKind::TrueType, true, true),
            Some(HintMode::SmoothLcd)
        );
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[test]
    fn mono_hinting_options_match_truetype_fallback_contract() {
        fn make_sfnt(version: [u8; 4], tables: &mut [([u8; 4], &[u8])]) -> Vec<u8> {
            tables.sort_by_key(|(tag, _)| *tag);
            let count = tables.len() as u16;
            let mut out = Vec::new();
            out.extend_from_slice(&version);
            out.extend_from_slice(&count.to_be_bytes());
            out.extend_from_slice(&[0u8; 6]);
            let mut offset = 12usize + tables.len() * 16;
            for (tag, data) in tables.iter() {
                out.extend_from_slice(tag);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&(offset as u32).to_be_bytes());
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                offset += data.len();
            }
            for (_, data) in tables.iter() {
                out.extend_from_slice(data);
            }
            out
        }

        const BYTE: &[u8] = &[0];
        let tt_ver = [0x00, 0x01, 0x00, 0x00];

        let hinted_bytes = make_sfnt(
            tt_ver,
            &mut [(*b"glyf", BYTE), (*b"loca", BYTE), (*b"fpgm", BYTE)],
        );
        let hinted_font = FontRef::from_data(&hinted_bytes).expect("valid hinted SFNT");
        assert_eq!(
            hinting_options(HintKind::Mono, &hinted_font, true),
            Some(HintMode::Mono)
        );
        assert_eq!(
            hinting_options(HintKind::TrueType, &hinted_font, true),
            Some(HintMode::SmoothLcd)
        );

        let unhinted_bytes = make_sfnt(tt_ver, &mut [(*b"glyf", BYTE), (*b"loca", BYTE)]);
        let unhinted_font = FontRef::from_data(&unhinted_bytes).expect("valid unhinted SFNT");
        assert_eq!(
            hinting_options(HintKind::Mono, &unhinted_font, true),
            Some(HintMode::AutoLight)
        );
        assert_eq!(
            hinting_options(HintKind::TrueType, &unhinted_font, true),
            Some(HintMode::AutoLight)
        );

        let cff_bytes = make_sfnt(*b"OTTO", &mut [(*b"CFF ", BYTE)]);
        let cff_font = FontRef::from_data(&cff_bytes).expect("valid CFF SFNT");
        assert_eq!(
            hinting_options(HintKind::Mono, &cff_font, false),
            Some(HintMode::Mono)
        );
        assert_eq!(
            hinting_options(HintKind::TrueType, &cff_font, false),
            Some(HintMode::SmoothLcd)
        );
    }
}
