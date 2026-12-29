//! Uniform block encoders translating typed grading stage parameters into 80-byte [`PassUniforms`].

use super::params::{
    AscCdl, FilmGrain, GradingSpace, LutStage, PreviewBlur, PrimaryGrade, WipeComposite, WipeMode,
    sanitize_clamped, sanitize_finite,
};
use super::shader::PassUniforms;
use crate::native_surface::{ColorGamut, Format, ImportedSurface, Matrix, Transfer};

pub(crate) fn primary_uniforms(p: &PrimaryGrade) -> PassUniforms {
    let wb = p.white_balance_rgb();
    PassUniforms {
        v0: [
            sanitize_finite(p.lift[0], 0.0),
            sanitize_finite(p.lift[1], 0.0),
            sanitize_finite(p.lift[2], 0.0),
            sanitize_clamped(p.exposure, -16.0, 16.0, 0.0).exp2(),
        ],
        v1: [
            1.0 / sanitize_finite(p.gamma[0], 1.0).max(0.01),
            1.0 / sanitize_finite(p.gamma[1], 1.0).max(0.01),
            1.0 / sanitize_finite(p.gamma[2], 1.0).max(0.01),
            sanitize_finite(p.contrast, 1.0),
        ],
        v2: [
            sanitize_finite(p.gain[0], 1.0),
            sanitize_finite(p.gain[1], 1.0),
            sanitize_finite(p.gain[2], 1.0),
            sanitize_finite(p.pivot, 0.18),
        ],
        v3: [wb[0], wb[1], wb[2], sanitize_finite(p.saturation, 1.0).max(0.0)],
        u0: [0; 4],
    }
}

pub(crate) fn cdl_uniforms(c: &AscCdl) -> PassUniforms {
    PassUniforms {
        v0: [
            sanitize_finite(c.slope[0], 1.0).max(0.0),
            sanitize_finite(c.slope[1], 1.0).max(0.0),
            sanitize_finite(c.slope[2], 1.0).max(0.0),
            sanitize_finite(c.saturation, 1.0).max(0.0),
        ],
        v1: [
            sanitize_finite(c.offset[0], 0.0),
            sanitize_finite(c.offset[1], 0.0),
            sanitize_finite(c.offset[2], 0.0),
            0.0,
        ],
        v2: [
            sanitize_finite(c.power[0], 1.0).max(0.001),
            sanitize_finite(c.power[1], 1.0).max(0.001),
            sanitize_finite(c.power[2], 1.0).max(0.001),
            0.0,
        ],
        v3: [0.0; 4],
        u0: [0; 4],
    }
}

pub(crate) fn lut_uniforms(stage: &LutStage) -> PassUniforms {
    let dmin = stage.lut.domain_min();
    let dmax = stage.lut.domain_max();
    let n = stage.lut.size();
    PassUniforms {
        v0: [dmin[0], dmin[1], dmin[2], sanitize_clamped(stage.intensity, 0.0, 1.0, 1.0)],
        v1: [
            1.0 / (dmax[0] - dmin[0]),
            1.0 / (dmax[1] - dmin[1]),
            1.0 / (dmax[2] - dmin[2]),
            n as f32,
        ],
        v2: [0.0; 4],
        v3: [0.0; 4],
        u0: [n, 0, 0, 0],
    }
}

pub(crate) fn grain_uniforms(g: &FilmGrain, size: [u32; 2]) -> PassUniforms {
    PassUniforms {
        v0: [
            sanitize_clamped(g.amount, 0.0, 1.0, 0.0),
            1.0 / sanitize_clamped(g.size, 0.5, 8.0, 1.0),
            sanitize_clamped(g.roughness, 0.0, 1.0, 0.5),
            0.0,
        ],
        v1: [0.0; 4],
        v2: [0.0; 4],
        v3: [0.0; 4],
        u0: [g.seed, u32::from(g.monochrome), size[0], size[1]],
    }
}

pub(crate) fn blur_uniforms(b: &PreviewBlur, size: [u32; 2], horizontal: bool) -> PassUniforms {
    let (sigma, k) = b.kernel_params();
    let w = size[0].max(1) as f32;
    let h = size[1].max(1) as f32;
    let (dx, dy) = if horizontal { (1.0 / w, 0.0) } else { (0.0, 1.0 / h) };
    let half_x = 0.5 / w;
    let half_y = 0.5 / h;
    PassUniforms {
        v0: [dx, dy, 0.5 / (sigma * sigma), 0.0],
        v1: [half_x, half_y, 1.0 - half_x, 1.0 - half_y],
        v2: [0.0; 4],
        v3: [0.0; 4],
        u0: [k, 0, 0, 0],
    }
}

pub(crate) fn wipe_uniforms(w: &WipeComposite) -> PassUniforms {
    let (mode_id, angle_rad) = match w.mode {
        WipeMode::Vertical => (0u32, 0.0f32),
        WipeMode::Horizontal => (1u32, 0.0f32),
        WipeMode::Diagonal { angle_rad } => (2u32, sanitize_finite(angle_rad, 0.0)),
        WipeMode::Blend => (3u32, 0.0f32),
        WipeMode::Difference => (4u32, 0.0f32),
    };
    PassUniforms {
        v0: [
            sanitize_clamped(w.position, 0.0, 1.0, 0.5),
            sanitize_clamped(w.feather, 0.0, 0.5, 0.0),
            sanitize_clamped(w.divider_width, 0.0, 0.05, 0.0),
            sanitize_clamped(w.difference_gain, 0.0, 64.0, 1.0),
        ],
        v1: {
            let (sin, cos) = angle_rad.sin_cos();
            [cos, sin, 0.0, 0.0]
        },
        v2: [
            sanitize_finite(w.divider_color[0], 1.0),
            sanitize_finite(w.divider_color[1], 1.0),
            sanitize_finite(w.divider_color[2], 1.0),
            sanitize_clamped(w.divider_color[3], 0.0, 1.0, 0.85),
        ],
        v3: [0.0; 4],
        u0: [mode_id, u32::from(w.swap_ab), 0, 0],
    }
}

pub(crate) fn ingest_uniforms(imported: &ImportedSurface, space: GradingSpace) -> PassUniforms {
    let [bw, bh] = imported.size();
    let crop = imported.crop();
    let bw_f = bw.max(1) as f32;
    let bh_f = bh.max(1) as f32;
    let orient = imported.orient().0;
    let fmt_code: u32 = match imported.format() {
        Format::Bgra | Format::Rgbx | Format::Bgrx | Format::Rgba16Float => 0,
        Format::Nv12Video => 1,
        Format::Nv12Full => 2,
        Format::P010Video => 3,
        Format::P010Full => 4,
        Format::AyuvVideo => 5,
        Format::AyuvFull => 6,
        Format::Y410Video => 7,
        Format::Y410Full => 8,
        _ => 0,
    };
    let color = imported.color();
    let matrix_flags: u32 = match color.matrix {
        Matrix::Bt601 => 0,
        Matrix::Bt709 => 1,
        Matrix::Bt2020 => 4,
    };
    let gamut_flags: u32 = match color.gamut {
        ColorGamut::DisplayP3 => 2,
        ColorGamut::Bt2020 => 8,
        _ => 0,
    };
    let transfer_mode: u32 = match color.transfer {
        Transfer::Srgb => 0,
        Transfer::Bt709 => 1,
        Transfer::Linear => 2,
        Transfer::Pq => 3,
        Transfer::Hlg => 4,
    };
    let source_encoded = u32::from(space == GradingSpace::SourceEncoded);
    PassUniforms {
        v0: [f32::from(orient[0]), f32::from(orient[1]), f32::from(orient[2]), f32::from(orient[3])],
        v1: [
            crop.x as f32 / bw_f,
            crop.y as f32 / bh_f,
            crop.width as f32 / bw_f,
            crop.height as f32 / bh_f,
        ],
        v2: [if imported.mirrored() { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        v3: [0.0; 4],
        u0: [fmt_code, matrix_flags | gamut_flags, transfer_mode, source_encoded],
    }
}