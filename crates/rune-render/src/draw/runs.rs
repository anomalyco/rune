//! Per-instance pipeline classification, short-triangle island coalescing, run splitting, and
//! disjoint `Rect`/`Glyph` draw-run hoisting for frame-pass draw dispatch.

pub mod hoist;

pub use hoist::{
    BoundsSource, DisjointHoistScheduler, HOIST_AA_APRON_PX, HOIST_LOOKAHEAD, HoistKey, RunBound,
    ScheduledDraw, ScheduledDrawPayload, boxes_strictly_disjoint, build_run_bounds,
    hoist_instance_bounds,
};

use super::super::variant;
use super::super::{Instance, Kind, shader_consts, unpack_clip_radii};

/// Most runs a non-Vulkan span is split into (`few_pipeline_runs`), and fewest instances per run.
pub const MAX_RUNS: usize = 64;
pub const MIN_RUN: usize = 8;
/// Minimum contiguous `Kind::Triangle` run length required to dispatch the pinned triangle
/// fragment pipeline instead of coalescing into `RunPipeline::General`. Short triangle islands
/// interleaved with segments or other `General` primitives stay merged in one `General` draw
/// instead of fragmenting the span into alternating draws.
pub const MIN_TRIANGLE_PINNED_RUN: usize = 16;
/// Minimum contiguous small (`< LARGE_IMAGE_MIN_AREA`) `RunKind::RectOpaqueFlat` run length
/// required to dispatch the write-only `PinnedRectOpaque` pipeline instead of coalescing into
/// `PinnedRectFast` / `PinnedRect` / `General`. Any run containing at least one
/// `RunKind::RectOpaqueFlatLarge` always keeps `PinnedRectOpaque`.
pub const MIN_OPAQUE_RECT_RUN: usize = MIN_RUN;
/// Upper bound on runs for Vulkan tile/overlay spans, run budget per large tile, and minimum
/// average instances per run for Vulkan atlas-glyph overlay spans without large tile backgrounds.
pub const MAX_IMAGE_SPAN_RUNS: usize = 256;
const IMAGE_RUN_BUDGET: usize = 10;
const MIN_VULKAN_RUN: usize = 2;
/// Minimum device-pixel area (`64 × 64 px`) for a `Kind::Image` or `Kind::Rect` instance to
/// qualify as a fill-rate-heavy tile (excludes tiny inline emoji/icons and small overlay chips).
pub const LARGE_IMAGE_MIN_AREA: f32 = 4096.0;
const MAX_FAST_IMAGE_UV: f32 = 1_048_576.0;
/// Maximum finite integer coordinate magnitude (`2^20`, covering `NO_CLIP = ±1e6`) for
/// write-only `RectOpaqueFlat`, keeping `rect.xy + rect.zw`, `half`, and `center` bit-exact in `f32`.
const MAX_OPAQUE_RECT_COORD: f32 = 1_048_576.0;

/// Backend-specific draw-run splitting policy for [`few_pipeline_runs`] and [`emit_span_draws`].
///
/// Replaces the former implicit `pinned[PINNED_SLOT_GLYPH_ATLAS]` heuristic so DX12 and other
/// non-Vulkan backends stay strictly capped at [`MAX_RUNS`] (`64`) / [`MIN_RUN`] (`8`) even when
/// outline-free atlas-glyph pipelines are ready.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpanRunPolicy {
    /// Non-Vulkan backends (DX12, Metal, GL, WebGPU, Noop): cap both [`few_pipeline_runs`] and
    /// hybrid tiers at [`MAX_RUNS`] (`64`) with [`MIN_RUN`] (`8`) instances per run.
    #[default]
    Standard,
    /// Vulkan backend: allow up to [`MAX_IMAGE_SPAN_RUNS`] (`256`) runs and [`MIN_VULKAN_RUN`]
    /// (`2`) instances per run when `PINNED_SLOT_GLYPH_ATLAS` or large tiles are active.
    VulkanWide,
}

impl SpanRunPolicy {
    /// Selects [`Self::VulkanWide`] strictly for [`wgpu::Backend::Vulkan`] and [`Self::Standard`]
    /// for all other backends.
    #[inline]
    pub const fn for_backend(backend: rune_gpu::Backend) -> Self {
        match backend {
            rune_gpu::Backend::Vulkan => Self::VulkanWide,
            _ => Self::Standard,
        }
    }
}

/// Per-instance pipeline-selection key recorded during batching (`Renderer::batch`), 1 B/instance.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// Small (`< LARGE_IMAGE_MIN_AREA`) general `Kind::Rect` (`variant::PINNED_SLOT_RECT`:
    /// slanted, continuous corners, per-side borders, or `fade != [0; 4]`).
    Rect,
    /// Large (`>= LARGE_IMAGE_MIN_AREA`) general `Kind::Rect`.
    RectLarge,
    /// Small (`< LARGE_IMAGE_MIN_AREA`) plain/circular-rounded `Kind::Rect` eligible for
    /// `rect_fast.wgsl` (`variant::PINNED_SLOT_RECT_FAST`).
    RectFast,
    /// Large (`>= LARGE_IMAGE_MIN_AREA`) `Kind::Rect` eligible for `rect_fast.wgsl`.
    RectFastLarge,
    /// Small (`< LARGE_IMAGE_MIN_AREA`) integer-aligned opaque flat `Kind::Rect` eligible for
    /// write-only `rect_opaque.wgsl` (`variant::PINNED_SLOT_RECT_OPAQUE`, `blend: None`).
    RectOpaqueFlat,
    /// Large (`>= LARGE_IMAGE_MIN_AREA`) integer-aligned opaque flat `Kind::Rect` eligible for
    /// write-only `rect_opaque.wgsl` (`blend: None`).
    RectOpaqueFlatLarge,
    /// `Kind::Shadow` (`variant::PINNED_SLOT_SHADOW`).
    Shadow,
    /// Atlas-backed non-LCD `Kind::Glyph` (`radii[3] <= 0.0`, grayscale/filtered/rotated):
    /// routes to outline-free `PINNED_SLOT_GLYPH_ATLAS` when built, else `PINNED_SLOT_GLYPH`.
    AtlasGlyph,
    /// Non-RGB outline `Kind::Glyph` (`radii[3] > 0.0`): routes to Windfoil `PINNED_SLOT_GLYPH`.
    OutlineGlyph,
    /// Atlas-backed LCD `Kind::Glyph` (`lcd_mask`, non-outline, non-negative finite gamma):
    /// routes to outline-free `glyph_lcd_atlas` when `lcd_frame` is active and built, else
    /// dual-source uber; uses Windfoil `PINNED_SLOT_GLYPH` on non-LCD passes.
    LcdGlyph,
    /// Outline RGB/BGR LCD `Kind::Glyph` (`radii[3] > 0`, `OUTLINE_MODE_RGB/BGR`) or edge-case
    /// LCD glyph requiring the full dual-source uber pipeline on LCD passes.
    LcdOutlineGlyph,
    /// Small (`< LARGE_IMAGE_MIN_AREA`) `Kind::Image` eligible for `image_fast.wgsl`.
    FastImage,
    /// Large (`>= LARGE_IMAGE_MIN_AREA`) `Kind::Image` eligible for `image_fast.wgsl`.
    FastImageLarge,
    /// Small general `Kind::Image`: routes to `PINNED_SLOT_IMAGE` when built.
    Image,
    /// Large (`>= LARGE_IMAGE_MIN_AREA`) general `Kind::Image`.
    ImageLarge,
    /// `Kind::Triangle` (`variant::PINNED_SLOT_TRIANGLE`): routes to `PinnedTriangle` when built
    /// and the contiguous triangle run reaches [`MIN_TRIANGLE_PINNED_RUN`].
    Triangle,
    /// Any other known non-glyph `Kind` (never writes `lcd_cov`): uses single-source `self.pipeline`.
    Other,
    /// Unrecognised / non-integer `params[1]`: conservatively routes to the pass's fallback pipeline.
    Unknown,
}

/// Logical pipeline selected for a contiguous draw run in the window frame pass.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPipeline {
    PinnedRect,
    PinnedRectFast,
    PinnedRectOpaque,
    PinnedShadow,
    PinnedGlyph,
    PinnedGlyphAtlas,
    PinnedImage,
    PinnedImageFast,
    PinnedTriangle,
    General,
    Lcd,
}

const _: () = {
    assert!(std::mem::size_of::<RunKind>() == 1);
    assert!(
        variant::PINNED[0] == Kind::Rect.as_u32()
            && variant::PINNED[1] == Kind::Shadow.as_u32()
            && variant::PINNED[2] == Kind::Glyph.as_u32()
    );
};

/// Whether `inst` is a clamped, premultiplied, linear-filtered sRGB `Kind::Image` with
/// non-negative (circular or square) corners, positive finite dimensions, no soft clip fade
/// (`fade[0..3] == 0`), and absent or non-negative circular clip radii (`fade[3]`) — eligible
/// for the specialized `image_fast.wgsl` pipeline.
#[inline]
pub fn is_fast_image(inst: &Instance) -> bool {
    if inst.kind() != Some(Kind::Image) {
        return false;
    }
    let flags_f = inst.params[2];
    let wrap_f = inst.params[3];
    if !flags_f.is_finite() || !wrap_f.is_finite() || flags_f < 0.0 || wrap_f < 0.0 {
        return false;
    }
    let flags = (flags_f + 0.5) as u32;
    if (flags & !shader_consts::IMAGE_FLAG_OPAQUE) != shader_consts::IMAGE_FLAG_PREMULTIPLIED {
        return false;
    }
    if (wrap_f + 0.5) as u32 > 1 {
        return false;
    }
    if inst.fade[0] != 0 || inst.fade[1] != 0 || inst.fade[2] != 0 {
        return false;
    }
    if !(inst.rect[0].is_finite()
        && inst.rect[1].is_finite()
        && inst.rect[2].is_finite()
        && inst.rect[3].is_finite()
        && inst.rect[2] > 0.0
        && inst.rect[3] > 0.0)
    {
        return false;
    }
    if !inst.radii.iter().all(|&r| r.is_finite() && r >= 0.0) {
        return false;
    }
    if !inst.uv.iter().all(|v| (0.0..=MAX_FAST_IMAGE_UV).contains(v)) {
        return false;
    }
    if !inst.clip.iter().all(|v| v.is_finite()) {
        return false;
    }
    if inst.fade[3] != 0 {
        let cw = inst.clip[2] - inst.clip[0];
        let ch = inst.clip[3] - inst.clip[1];
        if !(cw.is_finite() && ch.is_finite() && cw > 0.0 && ch > 0.0) {
            return false;
        }
        if !unpack_clip_radii(inst.fade[3]).iter().all(|&r| r.is_finite() && r >= 0.0) {
            return false;
        }
    }
    inst.fill[3].is_finite() && inst.fill[3] >= 0.0
}

#[inline]
fn is_exact_int_coord(v: f32) -> bool {
    v.is_finite() && v.fract() == 0.0 && v.abs() <= MAX_OPAQUE_RECT_COORD
}

/// Whether `inst` is a plain solid or circular-rounded `Kind::Rect` (with optional uniform
/// border, feather `params[2]`, or banded ring `uv[2] < 0`) with no continuous corners
/// (`radii < 0`), no slant, no per-side border widths, and no soft fade / rounded clip
/// (`fade == [0; 4]`) — eligible for `rect_fast.wgsl`.
#[inline]
pub fn is_fast_rect(inst: &Instance) -> bool {
    if inst.kind() != Some(Kind::Rect) || inst.fade != [0; 4] {
        return false;
    }
    if !inst.radii.iter().all(|&r| r.is_finite() && r >= 0.0) {
        return false;
    }
    if !inst.uv.iter().all(|&v| v.is_finite()) {
        return false;
    }
    // Reject slanted rects (`uv[2] == 0 && uv[3] < 0`) and per-side borders (`uv != 0 && uv[2] >= 0`).
    // Plain/uniform-border rects (`uv == [0; 4]`) and banded rings (`uv[2] < 0.0`) stay eligible.
    if inst.uv != [0.0; 4] && inst.uv[2] >= 0.0 {
        return false;
    }
    inst.rect.iter().all(|&v| v.is_finite())
        && inst.rect[2] >= 0.0
        && inst.rect[3] >= 0.0
        && inst.fill.iter().all(|&v| v.is_finite())
        && inst.border.iter().all(|&v| v.is_finite())
        && inst.params.iter().all(|&v| v.is_finite())
        && inst.params[0] >= 0.0
        && inst.params[2] >= 0.0
        && inst.clip.iter().all(|&v| v.is_finite())
}

/// Tail check for [`is_opaque_flat_rect`] assuming [`is_fast_rect`] already holds.
#[inline]
fn is_opaque_flat_rect_tail(inst: &Instance) -> bool {
    // Strictly `fill[3] == 1.0` (not `> 1.0`, which yields negative `1 - src.a` under blending on
    // unclamped `Rgba16Float` targets), unrounded, borderless, unfeathered, unbanded, integer-aligned.
    if inst.fill[3] != 1.0
        || inst.radii != [0.0; 4]
        || inst.border != [0.0; 4]
        || inst.params[0] != 0.0
        || inst.params[2] != 0.0
        || inst.uv != [0.0; 4]
    {
        return false;
    }
    let [rx, ry, rw, rh] = inst.rect;
    rw > 0.0
        && rh > 0.0
        && is_exact_int_coord(rx)
        && is_exact_int_coord(ry)
        && is_exact_int_coord(rw)
        && is_exact_int_coord(rh)
        && inst.clip.iter().all(|&c| is_exact_int_coord(c))
}

/// Whether `kinds[span]` contains any glyph instance (`Kind::Glyph`).
#[inline]
pub(crate) fn span_has_glyph(kinds: &[RunKind], span: std::ops::Range<u32>) -> bool {
    kinds
        .get(span.start as usize..span.end as usize)
        .is_some_and(|ks| ks.iter().any(|k| k.is_glyph()))
}

/// Resolves a `BatchBind::Glyph(page)` bind group safely: returns `Some(bind)` when bound,
/// `Some(base)` when `has_glyph` is `false` (non-glyph primitives inheriting a preceding glyph
/// batch do not sample the glyph atlas), or emits a `debug_assert!` and returns `None` so callers
/// skip a stale glyph batch instead of silently binding page 0.
#[inline]
pub(crate) fn resolve_glyph_bind<'a>(
    bound: Option<&'a rune_gpu::BindGroup>,
    base: &'a rune_gpu::BindGroup,
    has_glyph: bool,
    page: usize,
) -> Option<&'a rune_gpu::BindGroup> {
    if let Some(bind) = bound {
        Some(bind)
    } else if has_glyph {
        debug_assert!(false, "missing glyph atlas bind group for page {}", page + 1);
        None
    } else {
        Some(base)
    }
}

/// Whether `inst` is an integer-aligned, fully opaque (`fill[3] == 1.0`), unrounded, borderless,
/// non-feathered, plain, hard-clipped `Kind::Rect` whose edge AA coverage is strictly `1.0`
/// inside and `0.0` outside — eligible for write-only `rect_opaque.wgsl` (`blend: None`).
#[inline]
pub fn is_opaque_flat_rect(inst: &Instance) -> bool {
    is_fast_rect(inst) && is_opaque_flat_rect_tail(inst)
}

#[inline]
fn is_large_tile(inst: &Instance) -> bool {
    let (w, h) = (inst.rect[2], inst.rect[3]);
    w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && w * h >= LARGE_IMAGE_MIN_AREA
}

impl RunKind {
    /// Whether this instance class represents any `Kind::Rect` variant.
    #[inline]
    pub const fn is_rect(self) -> bool {
        matches!(
            self,
            Self::Rect
                | Self::RectLarge
                | Self::RectFast
                | Self::RectFastLarge
                | Self::RectOpaqueFlat
                | Self::RectOpaqueFlatLarge
        )
    }

    /// Whether this instance class represents any `Kind::Glyph` variant.
    #[inline]
    pub(crate) const fn is_glyph(self) -> bool {
        matches!(
            self,
            Self::AtlasGlyph | Self::OutlineGlyph | Self::LcdGlyph | Self::LcdOutlineGlyph
        )
    }

    /// Whether this instance class represents a large (`>= LARGE_IMAGE_MIN_AREA`) `Kind::Rect`.
    #[inline]
    const fn is_large_rect(self) -> bool {
        matches!(self, Self::RectLarge | Self::RectFastLarge | Self::RectOpaqueFlatLarge)
    }

    /// Classifies an instance for pinned vs dual-source pipeline dispatch.
    /// Every `Kind` variant is matched explicitly with no wildcard arm.
    #[inline]
    pub fn of(instance: &Instance) -> Self {
        match instance.kind() {
            Some(Kind::Rect) => {
                let large = is_large_tile(instance);
                if !is_fast_rect(instance) {
                    if large { Self::RectLarge } else { Self::Rect }
                } else if is_opaque_flat_rect_tail(instance) {
                    if large { Self::RectOpaqueFlatLarge } else { Self::RectOpaqueFlat }
                } else if large {
                    Self::RectFastLarge
                } else {
                    Self::RectFast
                }
            }
            Some(Kind::Shadow) => Self::Shadow,
            Some(Kind::Glyph) => {
                if instance.is_lcd_glyph() {
                    if instance.radii[3] > 0.0
                        || !instance.params[3].is_finite()
                        || instance.params[3] < 0.0
                    {
                        Self::LcdOutlineGlyph
                    } else {
                        Self::LcdGlyph
                    }
                } else if instance.radii[3] > 0.0 {
                    Self::OutlineGlyph
                } else {
                    Self::AtlasGlyph
                }
            }
            Some(Kind::Image) => match (is_fast_image(instance), is_large_tile(instance)) {
                (true, true) => Self::FastImageLarge,
                (true, false) => Self::FastImage,
                (false, true) => Self::ImageLarge,
                (false, false) => Self::Image,
            },
            Some(Kind::Triangle) => Self::Triangle,
            Some(
                Kind::Inset
                | Kind::Gradient
                | Kind::Segment
                | Kind::Layer
                | Kind::LayerEnd
                | Kind::Dashed
                | Kind::Radial
                | Kind::Effect
                | Kind::BackdropBlur,
            ) => Self::Other,
            None => Self::Unknown,
        }
    }

    /// Maps this instance class to its pipeline slot for the active frame pass.
    #[inline]
    pub const fn pipeline(self, pinned: [bool; variant::PINNED_SLOTS], lcd_pass: bool) -> RunPipeline {
        match self {
            Self::Rect | Self::RectLarge => if pinned[variant::PINNED_SLOT_RECT] { RunPipeline::PinnedRect } else { RunPipeline::General },
            Self::RectFast | Self::RectFastLarge => if pinned[variant::PINNED_SLOT_RECT_FAST] {
                RunPipeline::PinnedRectFast
            } else if pinned[variant::PINNED_SLOT_RECT] {
                RunPipeline::PinnedRect
            } else {
                RunPipeline::General
            },
            Self::RectOpaqueFlat | Self::RectOpaqueFlatLarge => if pinned[variant::PINNED_SLOT_RECT_OPAQUE] {
                RunPipeline::PinnedRectOpaque
            } else if pinned[variant::PINNED_SLOT_RECT_FAST] {
                RunPipeline::PinnedRectFast
            } else if pinned[variant::PINNED_SLOT_RECT] {
                RunPipeline::PinnedRect
            } else {
                RunPipeline::General
            },
            Self::Shadow => if pinned[variant::PINNED_SLOT_SHADOW] { RunPipeline::PinnedShadow } else { RunPipeline::General },
            Self::AtlasGlyph => if pinned[variant::PINNED_SLOT_GLYPH_ATLAS] {
                RunPipeline::PinnedGlyphAtlas
            } else if pinned[variant::PINNED_SLOT_GLYPH] {
                RunPipeline::PinnedGlyph
            } else {
                RunPipeline::General
            },
            Self::OutlineGlyph => if pinned[variant::PINNED_SLOT_GLYPH] { RunPipeline::PinnedGlyph } else { RunPipeline::General },
            Self::LcdGlyph | Self::LcdOutlineGlyph => if lcd_pass {
                RunPipeline::Lcd
            } else if pinned[variant::PINNED_SLOT_GLYPH] {
                RunPipeline::PinnedGlyph
            } else {
                RunPipeline::General
            },
            Self::FastImage | Self::FastImageLarge => if pinned[variant::PINNED_SLOT_IMAGE_FAST] {
                RunPipeline::PinnedImageFast
            } else if pinned[variant::PINNED_SLOT_IMAGE] {
                RunPipeline::PinnedImage
            } else {
                RunPipeline::General
            },
            Self::Image | Self::ImageLarge => if pinned[variant::PINNED_SLOT_IMAGE] { RunPipeline::PinnedImage } else { RunPipeline::General },
            Self::Triangle => if pinned[variant::PINNED_SLOT_TRIANGLE] { RunPipeline::PinnedTriangle } else { RunPipeline::General },
            Self::Other => RunPipeline::General,
            Self::Unknown => fallback_pipeline(lcd_pass),
        }
    }

    /// Whether this instance is a large (`>= LARGE_IMAGE_MIN_AREA`) tile resolving to a
    /// specialized pinned pipeline under `pinned` (including large tile rects when Vulkan's
    /// outline-free atlas-glyph pipeline is active).
    #[inline]
    const fn is_large_pinned_tile(self, pinned: [bool; variant::PINNED_SLOTS], count_rects: bool) -> bool {
        match self {
            Self::FastImageLarge => pinned[variant::PINNED_SLOT_IMAGE_FAST] || pinned[variant::PINNED_SLOT_IMAGE],
            Self::ImageLarge => pinned[variant::PINNED_SLOT_IMAGE],
            Self::RectLarge => count_rects && pinned[variant::PINNED_SLOT_RECT],
            Self::RectFastLarge => count_rects && (pinned[variant::PINNED_SLOT_RECT_FAST] || pinned[variant::PINNED_SLOT_RECT]),
            Self::RectOpaqueFlatLarge => count_rects && (
                pinned[variant::PINNED_SLOT_RECT_OPAQUE]
                    || pinned[variant::PINNED_SLOT_RECT_FAST]
                    || pinned[variant::PINNED_SLOT_RECT]
            ),
            _ => false,
        }
    }
}

#[inline]
const fn fallback_pipeline(lcd_pass: bool) -> RunPipeline {
    if lcd_pass { RunPipeline::Lcd } else { RunPipeline::General }
}

/// Fallback pipeline for an unsplit or hybrid-merged span: avoids dual-source `Lcd` when `span`
/// contains no `LcdGlyph`, `Unknown`, or out-of-bounds instances.
#[inline]
fn span_fallback(kinds: &[RunKind], span: std::ops::Range<u32>, lcd_pass: bool) -> RunPipeline {
    if !lcd_pass {
        return RunPipeline::General;
    }
    let end = span.end as usize;
    if end > kinds.len() {
        return RunPipeline::Lcd;
    }
    let start = (span.start as usize).min(end);
    if kinds[start..end].iter().any(|k| matches!(k, RunKind::LcdGlyph | RunKind::LcdOutlineGlyph | RunKind::Unknown)) {
        RunPipeline::Lcd
    } else {
        RunPipeline::General
    }
}

/// Whether the current pass may split spans across specialized `PINNED` pipelines (plain
/// `SourceOver` passes matching `self.format` — including SDR isolated layers — and window LCD).
#[inline]
pub const fn can_use_pinned(
    is_plain_frame: bool,
    is_lcd_frame: bool,
    is_window_target: bool,
    same_format: bool,
) -> bool {
    (is_plain_frame || (is_lcd_frame && is_window_target)) && same_format
}

#[inline]
pub fn pinned_mask(pinned: &[Option<rune_gpu::RenderPipeline>]) -> [bool; variant::PINNED_SLOTS] {
    std::array::from_fn(|i| pinned.get(i).and_then(Option::as_ref).is_some())
}

#[inline]
pub fn has_draw_pinned(ready: [bool; variant::PINNED_SLOTS]) -> bool {
    ready.iter().enumerate().any(|(slot, &on)| on && slot != variant::PINNED_SLOT_LAYER)
}

/// Splits `span` into contiguous runs that resolve to the same [`RunPipeline`], preserving exact
/// painter order. Out-of-bounds indices conservatively map to [`RunKind::Unknown`].
pub fn pipeline_runs(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: [bool; variant::PINNED_SLOTS],
    lcd_pass: bool,
) -> impl Iterator<Item = (std::ops::Range<u32>, RunPipeline)> + '_ {
    let mut at = span.start as usize;
    let end = span.end as usize;
    let slice = &kinds[..end.min(kinds.len())];
    let oob = fallback_pipeline(lcd_pass);
    std::iter::from_fn(move || {
        if at >= end { return None; }
        let start = at;
        let Some(&first_kind) = slice.get(at) else {
            at = end;
            return Some((start as u32..end as u32, oob));
        };
        let first = first_kind.pipeline(pinned, lcd_pass);
        let mut cur = at + 1;
        while let Some(&k) = slice.get(cur) && k.pipeline(pinned, lcd_pass) == first {
            cur += 1;
        }
        if cur == slice.len() && cur < end && first == oob {
            cur = end;
        }
        at = cur;
        Some((start as u32..cur as u32, first))
    })
}

/// Fallback pipeline for coalesced short small `RunKind::RectOpaqueFlat` islands (merges
/// seamlessly into adjacent `PinnedRectFast` / `PinnedRect` runs without splitting draws).
#[inline]
const fn rect_opaque_coalesce_target(pinned: [bool; variant::PINNED_SLOTS]) -> RunPipeline {
    if pinned[variant::PINNED_SLOT_RECT_FAST] {
        RunPipeline::PinnedRectFast
    } else if pinned[variant::PINNED_SLOT_RECT] {
        RunPipeline::PinnedRect
    } else {
        RunPipeline::General
    }
}

/// Like [`pipeline_runs`], except:
/// - short contiguous `RunPipeline::PinnedTriangle` islands (`len < MIN_TRIANGLE_PINNED_RUN`)
///   coalesce into [`RunPipeline::General`];
/// - short contiguous small `RunPipeline::PinnedRectOpaque` islands (`len < MIN_OPAQUE_RECT_RUN`
///   with no `RunKind::RectOpaqueFlatLarge`) coalesce into the blended fast-rect fallback
///   (`PinnedRectFast` / `PinnedRect` / `General`),
///
/// and adjacent runs with identical slots merge before run counting or draw emission.
pub fn coalesced_pipeline_runs(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: [bool; variant::PINNED_SLOTS],
    lcd_pass: bool,
) -> impl Iterator<Item = (std::ops::Range<u32>, RunPipeline)> + '_ {
    let opaque_fallback = rect_opaque_coalesce_target(pinned);
    let mut raw = pipeline_runs(kinds, span, pinned, lcd_pass).map(move |(run, slot)| {
        let slot = if slot == RunPipeline::PinnedTriangle && run.len() < MIN_TRIANGLE_PINNED_RUN {
            RunPipeline::General
        } else if slot == RunPipeline::PinnedRectOpaque && run.len() < MIN_OPAQUE_RECT_RUN {
            let start = (run.start as usize).min(kinds.len());
            let end = (run.end as usize).min(kinds.len());
            if kinds[start..end].contains(&RunKind::RectOpaqueFlatLarge) {
                slot
            } else {
                opaque_fallback
            }
        } else {
            slot
        };
        (run, slot)
    });
    let mut pending = raw.next();
    std::iter::from_fn(move || {
        let (mut run, slot) = pending.take()?;
        loop {
            match raw.next() {
                Some((next_run, next_slot)) if next_slot == slot => run.end = next_run.end,
                next => {
                    pending = next;
                    return Some((run, slot));
                }
            }
        }
    })
}

/// Whether `span` splits into few enough pipeline runs to draw them with pinned pipelines:
/// `<= MAX_RUNS` of `MIN_RUN` instances under [`SpanRunPolicy::Standard`], or under
/// [`SpanRunPolicy::VulkanWide`] up to `MAX_IMAGE_SPAN_RUNS` bounded by `IMAGE_RUN_BUDGET` per
/// large tile plus `len / min_run` (`MIN_VULKAN_RUN` with outline-free `PinnedGlyphAtlas`, else
/// `MIN_RUN`).
pub fn few_pipeline_runs(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: [bool; variant::PINNED_SLOTS],
    lcd_pass: bool,
    policy: SpanRunPolicy,
) -> bool {
    let len = span.len();
    let (start, end) = ((span.start as usize).min(kinds.len()), (span.end as usize).min(kinds.len()));
    match policy {
        SpanRunPolicy::Standard => {
            let runs = coalesced_pipeline_runs(kinds, span, pinned, lcd_pass)
                .take(MAX_RUNS + 1)
                .count();
            runs <= 1 || (runs <= MAX_RUNS && runs * MIN_RUN <= len)
        }
        SpanRunPolicy::VulkanWide => {
            let has_image_pinned =
                pinned[variant::PINNED_SLOT_IMAGE] || pinned[variant::PINNED_SLOT_IMAGE_FAST];
            let has_atlas_glyph = pinned[variant::PINNED_SLOT_GLYPH_ATLAS];
            let large_tiles = if has_image_pinned || has_atlas_glyph {
                kinds[start..end]
                    .iter()
                    .filter(|k| k.is_large_pinned_tile(pinned, has_atlas_glyph))
                    .count()
            } else {
                0
            };
            if large_tiles > 0 {
                let runs = coalesced_pipeline_runs(kinds, span, pinned, lcd_pass)
                    .take(MAX_IMAGE_SPAN_RUNS + 1)
                    .count();
                let min_run = if has_atlas_glyph { MIN_VULKAN_RUN } else { MIN_RUN };
                let budget = large_tiles
                    .saturating_mul(IMAGE_RUN_BUDGET)
                    .saturating_add(len / min_run);
                return runs <= 1 || (runs <= MAX_IMAGE_SPAN_RUNS && runs <= budget);
            }
            if has_atlas_glyph {
                let runs = coalesced_pipeline_runs(kinds, span, pinned, lcd_pass)
                    .take(MAX_IMAGE_SPAN_RUNS + 1)
                    .count();
                return runs <= 1 || (runs <= MAX_IMAGE_SPAN_RUNS && runs * MIN_VULKAN_RUN <= len);
            }
            let runs = coalesced_pipeline_runs(kinds, span, pinned, lcd_pass)
                .take(MAX_RUNS + 1)
                .count();
            runs <= 1 || (runs <= MAX_RUNS && runs * MIN_RUN <= len)
        }
    }
}

#[derive(Clone, Copy)]
enum HybridTier { Full, LongGlyphs, FillHeavy, ImagesOnly }

#[allow(clippy::too_many_arguments)]
fn for_each_hybrid_run(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: [bool; variant::PINNED_SLOTS],
    lcd_pass: bool,
    policy: SpanRunPolicy,
    fallback: RunPipeline,
    tier: HybridTier,
    mut emit: impl FnMut(std::ops::Range<u32>, RunPipeline),
) {
    let glyph_min = if policy == SpanRunPolicy::VulkanWide && pinned[variant::PINNED_SLOT_GLYPH_ATLAS] {
        MIN_VULKAN_RUN
    } else {
        MIN_RUN
    };
    // Unmerged solo runs keep their original specialized slot instead of `fallback` (zero extra draws).
    let mut open: Option<(std::ops::Range<u32>, RunPipeline, Option<RunPipeline>)> = None;
    for (run, slot) in coalesced_pipeline_runs(kinds, span, pinned, lcd_pass) {
        let slice = &kinds[(run.start as usize).min(kinds.len())..(run.end as usize).min(kinds.len())];
        let promoted = match (tier, slot) {
            (_, RunPipeline::PinnedImageFast | RunPipeline::PinnedImage) => slice.iter().any(|k| k.is_large_pinned_tile(pinned, false)),
            (HybridTier::Full | HybridTier::LongGlyphs | HybridTier::FillHeavy, RunPipeline::PinnedRectOpaque) => true,
            (
                HybridTier::Full | HybridTier::LongGlyphs | HybridTier::FillHeavy,
                RunPipeline::PinnedRect | RunPipeline::PinnedRectFast,
            ) => slice.iter().any(|k| k.is_large_rect()),
            (HybridTier::Full | HybridTier::LongGlyphs | HybridTier::FillHeavy, RunPipeline::PinnedShadow) => true,
            (HybridTier::Full, RunPipeline::PinnedGlyph | RunPipeline::PinnedGlyphAtlas) => run.len() >= glyph_min,
            (HybridTier::LongGlyphs, RunPipeline::PinnedGlyph | RunPipeline::PinnedGlyphAtlas) => run.len() >= MIN_RUN,
            _ => false,
        };
        let eff = if promoted { slot } else { fallback };
        let solo = (!promoted && slot != fallback).then_some(slot);
        match &mut open {
            Some((r, s, o_solo)) if *s == eff => { r.end = run.end; *o_solo = None; }
            _ => if let Some((r, s, o_solo)) = open.replace((run, eff, solo)) { emit(r, o_solo.unwrap_or(s)); },
        }
    }
    if let Some((r, s, o_solo)) = open { emit(r, o_solo.unwrap_or(s)); }
}

/// Visits the exact `(instance_range, pipeline_slot)` draws for `span` in painter order.
/// Returns `true` when `span` was split into per-pipeline runs, `false` when drawn unsplit on
/// the span's fallback pipeline (or when `span` is empty).
pub fn emit_span_draws(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: Option<[bool; variant::PINNED_SLOTS]>,
    lcd_pass: bool,
    force_split: bool,
    policy: SpanRunPolicy,
    mut emit: impl FnMut(std::ops::Range<u32>, RunPipeline),
) -> bool {
    if span.is_empty() { return false; }
    let Some(ready) = pinned.filter(|&r| has_draw_pinned(r)) else {
        let fallback = span_fallback(kinds, span.clone(), lcd_pass);
        emit(span, fallback);
        return false;
    };
    if force_split {
        for (run, slot) in pipeline_runs(kinds, span, ready, lcd_pass) { emit(run, slot); }
        return true;
    }
    if few_pipeline_runs(kinds, span.clone(), ready, lcd_pass, policy) {
        for (run, slot) in coalesced_pipeline_runs(kinds, span, ready, lcd_pass) { emit(run, slot); }
        return true;
    }
    let max_draws = match policy {
        SpanRunPolicy::Standard => MAX_RUNS,
        SpanRunPolicy::VulkanWide => MAX_IMAGE_SPAN_RUNS,
    };
    let fallback = span_fallback(kinds, span.clone(), lcd_pass);
    for tier in [HybridTier::Full, HybridTier::LongGlyphs, HybridTier::FillHeavy, HybridTier::ImagesOnly] {
        if matches!(tier, HybridTier::LongGlyphs)
            && !(policy == SpanRunPolicy::VulkanWide && ready[variant::PINNED_SLOT_GLYPH_ATLAS])
        {
            continue;
        }
        let (mut draws, mut promoted) = (0usize, 0usize);
        for_each_hybrid_run(kinds, span.clone(), ready, lcd_pass, policy, fallback, tier, |_, s| {
            draws += 1;
            if s != fallback { promoted += 1; }
        });
        if promoted == 0 { break; }
        if draws <= max_draws {
            for_each_hybrid_run(kinds, span, ready, lcd_pass, policy, fallback, tier, emit);
            return true;
        }
    }
    emit(span, fallback);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask_with_glyph_atlas() -> [bool; variant::PINNED_SLOTS] {
        let mut mask = [false; variant::PINNED_SLOTS];
        mask[variant::PINNED_SLOT_RECT] = true;
        mask[variant::PINNED_SLOT_SHADOW] = true;
        mask[variant::PINNED_SLOT_GLYPH] = true;
        mask[variant::PINNED_SLOT_IMAGE] = true;
        mask[variant::PINNED_SLOT_IMAGE_FAST] = true;
        mask[variant::PINNED_SLOT_GLYPH_ATLAS] = true;
        mask[variant::PINNED_SLOT_RECT_FAST] = true;
        mask[variant::PINNED_SLOT_RECT_OPAQUE] = true;
        mask
    }

    fn collect(
        kinds: &[RunKind],
        pinned: [bool; variant::PINNED_SLOTS],
        policy: SpanRunPolicy,
    ) -> (bool, Vec<(std::ops::Range<u32>, RunPipeline)>) {
        let span = 0..kinds.len() as u32;
        let mut out = Vec::new();
        let split = emit_span_draws(kinds, span.clone(), Some(pinned), false, false, policy, |r, p| {
            out.push((r, p));
        });
        assert_eq!(out.first().map(|(r, _)| r.start), Some(span.start));
        assert_eq!(out.last().map(|(r, _)| r.end), Some(span.end));
        for pair in out.windows(2) {
            assert_eq!(pair[0].0.end, pair[1].0.start);
            assert!(!pair[0].0.is_empty() && !pair[1].0.is_empty());
        }
        (split, out)
    }

    #[test]
    fn span_run_policy_selects_vulkan_wide_only_for_vulkan() {
        assert_eq!(SpanRunPolicy::default(), SpanRunPolicy::Standard);
        assert_eq!(
            SpanRunPolicy::for_backend(rune_gpu::Backend::Vulkan),
            SpanRunPolicy::VulkanWide
        );
        for backend in [
            rune_gpu::Backend::Dx12,
            rune_gpu::Backend::Metal,
            rune_gpu::Backend::Gl,
            rune_gpu::Backend::BrowserWebGpu,
            rune_gpu::Backend::Noop,
        ] {
            assert_eq!(
                SpanRunPolicy::for_backend(backend),
                SpanRunPolicy::Standard,
                "backend {backend:?} must use SpanRunPolicy::Standard"
            );
        }
    }

    #[test]
    fn standard_policy_enforces_max_runs_and_min_run_even_with_glyph_atlas_pinned() {
        let mask = mask_with_glyph_atlas();

        // 1. 30 floating chips ([Rect, AtlasGlyph*3] * 30 = 60 runs <= MAX_RUNS, 120 instances):
        //    average 2 instances/run satisfies VulkanWide (MIN_VULKAN_RUN = 2) but fails
        //    Standard (MIN_RUN = 8 -> 60 * 8 = 480 > 120), even with PINNED_SLOT_GLYPH_ATLAS ready.
        let mut chips = Vec::new();
        for _ in 0..30 {
            chips.push(RunKind::Rect);
            chips.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
        }
        let chips_span = 0..chips.len() as u32;
        assert!(!few_pipeline_runs(&chips, chips_span.clone(), mask, false, SpanRunPolicy::Standard));
        assert!(few_pipeline_runs(&chips, chips_span, mask, false, SpanRunPolicy::VulkanWide));
        let (std_chips_split, std_chips_draws) = collect(&chips, mask, SpanRunPolicy::Standard);
        assert!(!std_chips_split);
        assert_eq!(std_chips_draws, vec![(0..chips.len() as u32, RunPipeline::General)]);
        let (vk_chips_split, vk_chips_draws) = collect(&chips, mask, SpanRunPolicy::VulkanWide);
        assert!(vk_chips_split);
        assert_eq!(vk_chips_draws.len(), 60);

        // 2. HybridTier::Full with 32 short 3-glyph labels + large card + dense tiny tail:
        //    Standard enforces MIN_RUN (8) so 3-glyph runs are NOT promoted onto PinnedGlyphAtlas,
        //    whereas VulkanWide enforces MIN_VULKAN_RUN (2) and promotes all 32 3-glyph runs
        //    (1 + 31*2 + 1 + 1 = 65 draws > MAX_RUNS).
        let mut hybrid_short = vec![RunKind::RectLarge];
        for _ in 0..32 {
            hybrid_short.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
            hybrid_short.push(RunKind::Rect);
        }
        for _ in 0..200 {
            hybrid_short.push(RunKind::Rect);
            hybrid_short.push(RunKind::AtlasGlyph);
        }
        let (std_hs_split, std_hs_draws) = collect(&hybrid_short, mask, SpanRunPolicy::Standard);
        assert!(std_hs_split);
        assert!(std_hs_draws.len() <= MAX_RUNS);
        assert_eq!(
            std_hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(),
            0,
            "Standard HybridTier::Full must require MIN_RUN (8), not MIN_VULKAN_RUN (2)"
        );
        assert_eq!(
            std_hs_draws,
            vec![
                (0..1, RunPipeline::PinnedRect),
                (1..hybrid_short.len() as u32, RunPipeline::General),
            ]
        );
        let (vk_hs_split, vk_hs_draws) = collect(&hybrid_short, mask, SpanRunPolicy::VulkanWide);
        assert!(vk_hs_split);
        assert_eq!(vk_hs_draws.len(), 65);
        assert!(vk_hs_draws.len() > MAX_RUNS && vk_hs_draws.len() <= MAX_IMAGE_SPAN_RUNS);
        assert_eq!(
            vk_hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(),
            32
        );

        // 3. Code-diff workload: 1 large background + 50 alternating [Rect, AtlasGlyph*10] rows.
        //    The leading RectLarge and first Rect coalesce into (0..2, PinnedRect), leaving 100
        //    coalesced runs (> MAX_RUNS (64), <= MAX_IMAGE_SPAN_RUNS (256), each glyph run >= 8).
        //    Standard rejects both few_pipeline_runs and HybridTier::Full at MAX_RUNS (64) and
        //    falls back to FillHeavy (2 draws: 0..2 PinnedRect + 2..551 General); VulkanWide
        //    splits all 100 runs (<= 256).
        let mut diff_rows = vec![RunKind::RectLarge];
        for _ in 0..50 {
            diff_rows.push(RunKind::Rect);
            diff_rows.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 10));
        }
        let diff_span = 0..diff_rows.len() as u32;
        assert!(!few_pipeline_runs(&diff_rows, diff_span.clone(), mask, false, SpanRunPolicy::Standard));
        assert!(few_pipeline_runs(&diff_rows, diff_span, mask, false, SpanRunPolicy::VulkanWide));
        let (std_diff_split, std_diff_draws) = collect(&diff_rows, mask, SpanRunPolicy::Standard);
        assert!(std_diff_split);
        assert!(std_diff_draws.len() <= MAX_RUNS);
        assert_eq!(
            std_diff_draws,
            vec![
                (0..2, RunPipeline::PinnedRect),
                (2..diff_rows.len() as u32, RunPipeline::General),
            ]
        );
        let (vk_diff_split, vk_diff_draws) = collect(&diff_rows, mask, SpanRunPolicy::VulkanWide);
        assert!(vk_diff_split);
        assert_eq!(vk_diff_draws.len(), 100);
        assert!(vk_diff_draws.len() <= MAX_IMAGE_SPAN_RUNS);
    }
}
