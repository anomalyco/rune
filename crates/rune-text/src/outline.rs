//! Glyphs drawn from their outlines on the GPU, by Windfoil's closed-form box filter
//! (DesLauriers 2026) over quadratic pieces, with CoreText's outline dilation applied per pixel.
//! The store holds each glyph once for every size; a glyph quad names its record, pen, scale and
//! dilation radius, and the uber shader integrates its coverage.

mod build;
mod cover;
mod diagram;
mod fill;
mod lanes;
mod path;
mod store;

#[doc(hidden)]
pub use path::{Emit, PathEffect};
pub(crate) use path::{Frame, Paths};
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
pub(crate) use fill::fill_mask;
#[doc(hidden)]
pub use fill::{RowGroupsScratch, fill_shared, share_rows, share_rows_into};
#[doc(hidden)]
pub use lanes::{F4, F8, Lanes, Portable};
pub(crate) use store::{Found, Glyph, Key};
#[doc(hidden)]
pub use store::{OutlineBacking, OutlineStore, Support, WIDTH};

use skrifa::raw::TableProvider;
use skrifa::MetadataProvider;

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
pub(crate) enum Hinting {
    None,
    /// The font's own TrueType hints.
    TrueType(f32),
    /// FreeType's light autohint (skrifa's): heights to the grid, widths kept.
    Auto(f32),
    /// The font's own TrueType hints in the vertical direction only, as DirectWrite's natural
    /// modes run them for Chromium (FreeType's v40 interpreter, which skips horizontal moves):
    /// heights and horizontal stems on the grid, widths and advances as designed.
    Vertical(f32),
}

impl Hinting {
    /// The store key's part for it: 0, or a ppem's bits tagged by the kind in the top half.
    pub(crate) fn key(self) -> u64 {
        match self {
            Hinting::None => 0,
            Hinting::TrueType(ppem) => u64::from(ppem.to_bits()),
            Hinting::Auto(ppem) => 1 << 32 | u64::from(ppem.to_bits()),
            Hinting::Vertical(ppem) => 2 << 32 | u64::from(ppem.to_bits()),
        }
    }

    /// Reconstructs the [`Hinting`] value previously encoded by [`Self::key`].
    pub(crate) fn from_key(bits: u64) -> Self {
        if bits == 0 {
            return Hinting::None;
        }
        let ppem = f32::from_bits(bits as u32);
        match bits >> 32 {
            0 => Hinting::TrueType(ppem),
            1 => Hinting::Auto(ppem),
            2 => Hinting::Vertical(ppem),
            _ => Hinting::None,
        }
    }
}

/// The text weight of `FontSmoothing::Windfoil`: CoreText's dilation radius times this. CoreText
/// flattens curves into chords before its coverage, which takes ink off every curve; Windfoil
/// integrates the curves exactly, so the same radius draws heavier: 0.93 puts its ink within 1% of
/// CoreText's for Inter at 1x, 1.5x and 2x, light and dark (`examples/text_gpu.rs`).
pub(crate) const TEXT_WEIGHT: f64 = 0.93;

/// Rest px the hint transform moves a point at most, which the shader looks past
/// (`OUTLINE_HINT_REACH` in shader.wgsl).
pub(crate) const HINT_REACH: f32 = 1.5;

impl Outline {
    /// The device px rect `[x, y, w, h]` that holds every pixel the glyph touches, from its ink
    /// box in font units.
    pub(crate) fn rect(&self, bbox: [f32; 4]) -> [f32; 4] {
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
pub(crate) struct ExtractedMeta {
    pub bbox: [f32; 4],
    pub upem: f32,
}

/// Post-call outlier byte caps on thread-local outline extraction scratch buffers so one dense
/// decorative glyph does not pin peak heap capacity on the layout thread.
const EXTRACT_COMMANDS_MAX_BYTES: usize = 32 * 1024;
const EXTRACT_TEXELS_MAX_BYTES: usize = 32 * 1024;
const EXTRACT_BUILD_MAX_BYTES: usize = 64 * 1024;

struct ExtractScratch {
    commands: Vec<rune_svg::Command>,
    location: Vec<skrifa::instance::NormalizedCoord>,
    texels: Vec<[u32; 4]>,
    build: build::BuildScratch,
    gauge: procwatch::Lease,
}

impl ExtractScratch {
    fn new() -> Self {
        Self {
            commands: Vec::new(),
            location: Vec::new(),
            texels: Vec::new(),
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
                    .saturating_mul(std::mem::size_of::<skrifa::instance::NormalizedCoord>()),
            )
            .saturating_add(
                self.texels
                    .capacity()
                    .saturating_mul(std::mem::size_of::<[u32; 4]>()),
            )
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
pub(crate) fn extract(font: &skrifa::FontRef<'_>, id: u64, index: u32, coords: &[i16], glyph: u16, skew: u8, hinting: Hinting) -> Option<build::Built> {
    let upem = font.head().ok()?.units_per_em();
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let out = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location)?;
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
pub(crate) fn extract_into(
    font: &skrifa::FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    skew: u8,
    hinting: Hinting,
    out_texels: &mut Vec<[u32; 4]>,
) -> Option<ExtractedMeta> {
    let upem = font.head().ok()?.units_per_em();
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let out = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location)?;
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
pub(crate) fn extract_into_store<G>(
    store: &mut OutlineStore,
    key: Key,
    font: &skrifa::FontRef<'_>,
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
    let upem = head.units_per_em();
    let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
    EXTRACT_SCRATCH.with_borrow_mut(|scratch| {
        let found = (|| {
            let unit = extract_commands_into(font, id, index, coords, glyph, upem, hinting, &mut scratch.commands, &mut scratch.location)?;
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
pub(crate) fn with_texel_scratch<R>(f: impl FnOnce(&mut Vec<[u32; 4]>) -> R) -> R {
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
fn extract_commands_into(
    font: &skrifa::FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    upem: u16,
    hinting: Hinting,
    commands: &mut Vec<rune_svg::Command>,
    location: &mut Vec<skrifa::instance::NormalizedCoord>,
) -> Option<f64> {
    commands.clear();
    match hinting {
        Hinting::None => {
            let outlines = font.outline_glyphs();
            let g = outlines.get(skrifa::GlyphId::new(glyph as u32))?;
            location.clear();
            location.extend(coords.iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)));
            let mut pen = Pen(commands);
            g.draw(
                skrifa::outline::DrawSettings::unhinted(
                    skrifa::instance::Size::new(upem as f32),
                    skrifa::instance::LocationRef::new(location),
                ),
                &mut pen,
            )
            .ok()?;
            Some(1.0)
        }
        Hinting::TrueType(ppem) => {
            skrifa_hinted_into(font, id, index, coords, glyph, ppem, HintKind::TrueType, commands, location)?;
            Some(upem as f64 / ppem as f64)
        }
        Hinting::Auto(ppem) => {
            skrifa_hinted_into(font, id, index, coords, glyph, ppem, HintKind::Auto, commands, location)?;
            Some(upem as f64 / ppem as f64)
        }
        Hinting::Vertical(ppem) => {
            skrifa_hinted_into(font, id, index, coords, glyph, ppem, HintKind::Vertical, commands, location)?;
            Some(upem as f64 / ppem as f64)
        }
    }
}

/// How many hinting instances a thread keeps: a screen's text is a few faces at a few sizes.
const HINTERS_KEPT: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HintKind {
    /// Full smooth hinting (horizontal LCD target with linear metrics preserved).
    TrueType,
    /// FreeType's light autohint.
    Auto,
    /// TrueType v40 interpreter, vertical-only (DirectWrite natural mode).
    Vertical,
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

thread_local! {
    /// The hinting instances this thread made last, the latest used at the end. Making one runs
    /// the font's own set-up programs (`fpgm`, then `prep` at the size), which for the built-in
    /// Inter took as long as a dozen glyphs' outlines; a glyph only reads it, so every glyph of a
    /// face at one size draws with the same one.
    static HINTERS: std::cell::RefCell<Vec<(HinterKey, skrifa::outline::HintingInstance)>> = const { std::cell::RefCell::new(Vec::new()) };
    static EXTRACT_SCRATCH: std::cell::RefCell<ExtractScratch> = std::cell::RefCell::new(ExtractScratch::new());
    /// How many hinting instances this thread has made.
    #[cfg(test)]
    static HINTERS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Browser `wasm32` hinting policy: never references `Engine::Auto` / `Engine::AutoFallback`
/// so the FreeType auto-hinter stays unreachable in web builds. Uses `Engine::Interpreter`
/// for hinted TrueType (`glyf` with `fpgm`/`prep`) and returns `None` (unhinted outlines) for
/// `HintKind::Auto`, CFF/CFF2, or unhinted WOFF2 fonts.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
fn web_hinting_options(
    kind: HintKind,
    format: Option<skrifa::outline::OutlineGlyphFormat>,
    prefer_interpreter: bool,
) -> Option<skrifa::outline::HintingOptions> {
    use skrifa::outline::{Engine, HintingOptions, OutlineGlyphFormat, SmoothMode, Target};
    if format != Some(OutlineGlyphFormat::Glyf) || !prefer_interpreter {
        return None;
    }
    match kind {
        HintKind::TrueType => Some(HintingOptions {
            engine: Engine::Interpreter,
            target: Target::Smooth {
                mode: SmoothMode::Lcd,
                symmetric_rendering: true,
                preserve_linear_metrics: true,
            },
        }),
        HintKind::Vertical => Some(HintingOptions {
            engine: Engine::Interpreter,
            target: Target::Smooth {
                mode: SmoothMode::Normal,
                symmetric_rendering: true,
                preserve_linear_metrics: true,
            },
        }),
        HintKind::Auto => None,
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn hinting_options(
    kind: HintKind,
    _outlines: &skrifa::outline::OutlineGlyphCollection<'_>,
) -> Option<skrifa::outline::HintingOptions> {
    use skrifa::outline::{Engine, HintingOptions, SmoothMode, Target};
    Some(match kind {
        HintKind::TrueType => HintingOptions {
            engine: Engine::AutoFallback,
            target: Target::Smooth {
                mode: SmoothMode::Lcd,
                symmetric_rendering: true,
                preserve_linear_metrics: true,
            },
        },
        HintKind::Vertical => HintingOptions {
            engine: Engine::Interpreter,
            target: Target::Smooth {
                mode: SmoothMode::Normal,
                symmetric_rendering: true,
                preserve_linear_metrics: true,
            },
        },
        HintKind::Auto => HintingOptions {
            engine: Engine::Auto(None),
            target: Target::Smooth {
                mode: SmoothMode::Light,
                symmetric_rendering: true,
                preserve_linear_metrics: true,
            },
        },
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn hinting_options(
    kind: HintKind,
    outlines: &skrifa::outline::OutlineGlyphCollection<'_>,
) -> Option<skrifa::outline::HintingOptions> {
    web_hinting_options(kind, outlines.format(), outlines.prefer_interpreter())
}

/// `glyph`'s outline at `ppem` px, y up, hinted with `kind`: FreeType's light autohint
/// (`Auto`), the TrueType v40 interpreter vertically only (`Vertical`), or full smooth LCD-target
/// hinting (`TrueType`). On browser `wasm32`, falls back to `Engine::Interpreter` for hinted
/// TrueType or unhinted outlines for CFF/unhinted fonts and `Auto`. `id` names the font (its
/// blob's id): the hinting instance is kept under it.
#[allow(clippy::too_many_arguments)]
fn skrifa_hinted_into(
    font: &skrifa::FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    kind: HintKind,
    commands: &mut Vec<rune_svg::Command>,
    location: &mut Vec<skrifa::instance::NormalizedCoord>,
) -> Option<()> {
    use skrifa::outline::{DrawSettings, HintingInstance};
    let outlines = font.outline_glyphs();
    let g = outlines.get(skrifa::GlyphId::new(glyph as u32))?;
    let Some(options) = hinting_options(kind, &outlines) else {
        location.clear();
        location.extend(coords.iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)));
        let mut pen = Pen(commands);
        g.draw(
            DrawSettings::unhinted(
                skrifa::instance::Size::new(ppem),
                skrifa::instance::LocationRef::new(location),
            ),
            &mut pen,
        )
        .ok()?;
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
                location.extend(coords.iter().map(|&c| skrifa::instance::NormalizedCoord::from_bits(c)));
                let instance = HintingInstance::new(&outlines, skrifa::instance::Size::new(ppem), skrifa::instance::LocationRef::new(location), options).ok()?;
                #[cfg(test)]
                HINTERS_MADE.set(HINTERS_MADE.get() + 1);
                if kept.len() == HINTERS_KEPT { kept.remove(0); }
                kept.push((key, instance));
                kept.len() - 1
            }
        };
        // The one in use goes last, so the one dropped for a new face or size is the stalest.
        let last = kept.len() - 1;
        kept[at..].rotate_left(1);
        let mut pen = Pen(commands);
        g.draw(DrawSettings::hinted(&kept[last].1, false), &mut pen).ok()?;
        Some(())
    })
}

/// Collects skrifa's outline into a caller-reused command buffer.
struct Pen<'a>(&'a mut Vec<rune_svg::Command>);

impl skrifa::outline::OutlinePen for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) { self.0.push(rune_svg::Command::MoveTo([x, y].into())); }
    fn line_to(&mut self, x: f32, y: f32) { self.0.push(rune_svg::Command::LineTo([x, y].into())); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) { self.0.push(rune_svg::Command::QuadTo([cx0, cy0].into(), [x, y].into())); }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.push(rune_svg::Command::CurveTo([cx0, cy0].into(), [cx1, cy1].into(), [x, y].into()));
    }
    fn close(&mut self) { self.0.push(rune_svg::Command::Close); }
}

/// Shrinks this thread's outline-fill and outline-extract scratch buffers and, on `idle_rest`,
/// clears cached thread-local hinting instances and [`crate::measure::ink`] entries.
pub(crate) fn trim_thread_scratch(idle_rest: bool) {
    fill::trim_scratch(idle_rest);
    EXTRACT_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                if idle_rest {
                    s.commands = Vec::new();
                    s.location = Vec::new();
                    s.texels = Vec::new();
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
        crate::measure::ink::clear_cache();
    }
}

#[cfg(test)]
fn skrifa_hinted(
    font: &skrifa::FontRef<'_>,
    id: u64,
    index: u32,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    kind: HintKind,
) -> Option<Vec<rune_svg::Command>> {
    let mut commands = Vec::new();
    let mut location = Vec::new();
    skrifa_hinted_into(font, id, index, coords, glyph, ppem, kind, &mut commands, &mut location)?;
    Some(commands)
}

#[cfg(test)]
pub(super) fn hinters_len_for_test() -> usize {
    HINTERS.with_borrow(Vec::len)
}

#[cfg(test)]
fn extract_scratch_caps_for_test() -> ([usize; 3], [usize; 6]) {
    EXTRACT_SCRATCH.with_borrow(|s| {
        ([s.commands.capacity(), s.location.capacity(), s.texels.capacity()], s.build.capacities_for_test())
    })
}

#[cfg(test)]
fn extract_scratch_lens_for_test() -> ([usize; 3], [usize; 5]) {
    EXTRACT_SCRATCH.with_borrow(|s| {
        ([s.commands.len(), s.location.len(), s.texels.len()], s.build.active_lens_for_test())
    })
}

#[cfg(test)]
fn extract_scratch_bytes_for_test() -> (usize, usize, usize) {
    EXTRACT_SCRATCH.with_borrow(|s| (s.heap_bytes(), s.build.heap_bytes(), s.gauge.bytes()))
}

#[cfg(test)]
fn inflate_extract_scratch_for_test(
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
mod hinter_tests;
