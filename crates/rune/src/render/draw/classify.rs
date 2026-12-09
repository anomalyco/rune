//! Pure per-instance `24 B` compact gray-glyph eligibility classifier matching `shader.wgsl`'s
//! `gray_mask` predicate and omitted-field defaults.

use crate::text::ATLAS_SIZE;

use crate::render::{Instance, Kind};

/// Size of one wide [`Instance`] record in bytes (`size_of::<Instance>() == 128`).
pub const WIDE_INSTANCE_BYTES: u64 = std::mem::size_of::<Instance>() as u64;
/// Hypothetical packed gray-glyph vertex record size:
/// `rect: [f32; 4]` @ 0 (16 B) + `uv_origin: [u16; 2]` @ 16 (4 B) + `style_index: u32` @ 20 (4 B).
pub const COMPACT_GLYPH_BYTES: u64 = 24;
/// Gross vertex-byte reduction per replaced gray-glyph instance (`128 - 24 = 104`).
pub const GLYPH_PACK_SAVED_BYTES_PER_GLYPH: u64 = WIDE_INSTANCE_BYTES - COMPACT_GLYPH_BYTES;
/// Size of one deduplicated uniform style-table entry (`fill`, `clip`, `fade`, `gamma_and_pad`).
pub const COMPACT_STYLE_ENTRY_BYTES: u64 = 64;
/// Maximum unique deduplicated style entries per compact draw (`64 × 64 B = 4 KiB` uniform block).
pub const COMPACT_MAX_STYLES: usize = 64;

const _: () = {
    assert!(WIDE_INSTANCE_BYTES == 128);
    assert!(COMPACT_GLYPH_BYTES == 24);
    assert!(GLYPH_PACK_SAVED_BYTES_PER_GLYPH == 104);
    assert!(COMPACT_STYLE_ENTRY_BYTES == 64);
    assert!(COMPACT_MAX_STYLES == 64);
    assert!(ATLAS_SIZE <= u16::MAX as u32);
};

/// Bit-exact deduplication key for a compact gray-glyph draw's uniform style entry
/// (`fill`, `clip`, `fade`, `gamma`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GlyphStyleKey {
    fill: [u32; 4],
    clip: [u32; 4],
    fade: [u32; 4],
    gamma: u32,
}

impl GlyphStyleKey {
    pub(super) const ZERO: Self = Self {
        fill: [0; 4],
        clip: [0; 4],
        fade: [0; 4],
        gamma: 0,
    };

    #[inline]
    fn from_instance(inst: &Instance) -> Self {
        Self {
            fill: inst.fill.map(f32::to_bits),
            clip: inst.clip.map(f32::to_bits),
            fade: inst.fade,
            gamma: inst.params[3].to_bits(),
        }
    }
}

/// Per-instance classification used by the compact gray-glyph eligibility gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GlyphInstanceClass {
    /// Plain gray atlas mask eligible for `24 B` packing + 64 B style-table entry.
    EligibleGrayGlyph(GlyphStyleKey),
    /// Subpixel / dual-source LCD glyph (`radii[0] != 0` atlas mask or `OUTLINE_MODE_RGB` outline).
    SubpixelLcd,
    /// Rotated (`params[0] != 0`), scaled/filtered (`uv[2..4] != 0`), or non-RGB outline
    /// (`radii[3] != 0`) glyph.
    RotatedOrTransformed,
    /// Gray atlas glyph with soft clip-fade or rounded-clip radius (`fade != [0; 4]`).
    ClipFade,
    /// Other ineligible `Kind::Glyph` (negative-gamma atlas fill, non-finite inputs, non-integral
    /// or out-of-range UV origin, mismatched atlas page, or non-zero omitted fields).
    InvalidOrOtherGlyph,
    /// Non-`Kind::Glyph` instance.
    NonGlyph(Option<Kind>),
}

/// Classifies one [`Instance`] against the exact `24 B` gray-glyph eligibility predicate matching
/// `shader.wgsl`'s `gray_mask` branch and omitted-field defaults.
///
/// When `expected_page` is `Some(page)`, also verifies `params[2]` matches the bound glyph atlas
/// page (`0` for `BatchBind::Image(_)`, `page + 1` for `BatchBind::Glyph(page)`).
#[inline]
pub(super) fn classify_glyph_instance(
    inst: &Instance,
    expected_page: Option<u32>,
) -> GlyphInstanceClass {
    let kind = inst.kind();
    if kind != Some(Kind::Glyph) {
        return GlyphInstanceClass::NonGlyph(kind);
    }

    // 1. Subpixel / dual-source LCD glyphs (atlas `lcd_mask` or outline `OUTLINE_MODE_RGB`).
    if inst.is_lcd_glyph() {
        return GlyphInstanceClass::SubpixelLcd;
    }

    // 2. Rotated (`params[0] != 0`), scaled/filtered (`uv[2..4] != 0`), or non-RGB outline
    //    (`radii[3] != 0`) glyphs. Checked before `radii[0] != 0` because rotated/filtered atlas
    //    glyphs bypass `lcd_mask` in `shader.wgsl`.
    if (inst.params[0] != 0.0 && inst.params[0].is_finite())
        || (inst.uv[2] != 0.0 && inst.uv[2].is_finite())
        || (inst.uv[3] != 0.0 && inst.uv[3].is_finite())
        || (inst.radii[3] != 0.0 && inst.radii[3].is_finite())
    {
        return GlyphInstanceClass::RotatedOrTransformed;
    }

    // Sub-threshold non-zero `radii[0]` violates `shader.wgsl`'s `gray_mask` (`i.radii.x == 0.0`).
    if inst.radii[0] != 0.0 && inst.radii[0].is_finite() {
        return GlyphInstanceClass::SubpixelLcd;
    }

    // 3. Finite inputs, non-negative gamma (`params[3] >= 0.0`, excluding atlas-fill passes),
    //    plain omitted-field defaults (`radii == [0; 4]`, `border == [0; 4]`), integral in-range
    //    `u16` atlas texel origin (`0..ATLAS_SIZE`), and matching bound glyph atlas page.
    let finite_core = inst.rect.iter().all(|v| v.is_finite())
        && inst.fill.iter().all(|v| v.is_finite())
        && inst.clip.iter().all(|v| v.is_finite())
        && inst.params.iter().all(|v| v.is_finite())
        && inst.uv.iter().all(|v| v.is_finite())
        && inst.radii.iter().all(|v| v.is_finite())
        && inst.border.iter().all(|v| v.is_finite());
    if !finite_core {
        return GlyphInstanceClass::InvalidOrOtherGlyph;
    }

    if inst.radii != [0.0; 4] || inst.border != [0.0; 4] || inst.params[3] < 0.0 {
        return GlyphInstanceClass::InvalidOrOtherGlyph;
    }

    let max_uv = ATLAS_SIZE as f32;
    let valid_uv = inst.uv[0] >= 0.0
        && inst.uv[1] >= 0.0
        && inst.uv[0] < max_uv
        && inst.uv[1] < max_uv
        && inst.uv[0].fract() == 0.0
        && inst.uv[1].fract() == 0.0;
    if !valid_uv {
        return GlyphInstanceClass::InvalidOrOtherGlyph;
    }

    if inst.params[2] < 0.0 || inst.params[2].fract() != 0.0 || inst.params[2] >= u32::MAX as f32 {
        return GlyphInstanceClass::InvalidOrOtherGlyph;
    }
    if let Some(page) = expected_page
        && inst.params[2] as u32 != page
    {
        return GlyphInstanceClass::InvalidOrOtherGlyph;
    }

    // 4. Soft clip-fade or rounded-clip radii (`fade != [0; 4]`): requires `clip_alpha_stops`
    //    instead of plain rectangular clipping.
    if inst.fade != [0; 4] {
        return GlyphInstanceClass::ClipFade;
    }

    GlyphInstanceClass::EligibleGrayGlyph(GlyphStyleKey::from_instance(inst))
}

/// Logical (pre-cull, pre-draw) instance counts, kept separate from draw-weighted emitted counts
/// because spans may be occlusion-culled or redrawn across multiple damaged rectangles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogicalGlyphStats {
    pub instances: u64,
    pub glyph_instances: u64,
    pub eligible_gray_glyph_instances: u64,
}

impl LogicalGlyphStats {
    pub const fn new() -> Self {
        Self {
            instances: 0,
            glyph_instances: 0,
            eligible_gray_glyph_instances: 0,
        }
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.instances += other.instances;
        self.glyph_instances += other.glyph_instances;
        self.eligible_gray_glyph_instances += other.eligible_gray_glyph_instances;
    }
}

/// Classifies a logical (pre-cull, pre-draw) slice of painter [`Instance`]s.
pub fn classify_logical_instances(instances: &[Instance]) -> LogicalGlyphStats {
    let mut out = LogicalGlyphStats {
        instances: instances.len() as u64,
        glyph_instances: 0,
        eligible_gray_glyph_instances: 0,
    };
    for inst in instances {
        match classify_glyph_instance(inst, None) {
            GlyphInstanceClass::EligibleGrayGlyph(_) => {
                out.glyph_instances += 1;
                out.eligible_gray_glyph_instances += 1;
            }
            GlyphInstanceClass::SubpixelLcd
            | GlyphInstanceClass::RotatedOrTransformed
            | GlyphInstanceClass::ClipFade
            | GlyphInstanceClass::InvalidOrOtherGlyph => {
                out.glyph_instances += 1;
            }
            GlyphInstanceClass::NonGlyph(_) => {}
        }
    }
    out
}
