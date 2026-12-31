//! Re-exports the resolved 128-byte device-pixel GPU ABI from [`rune_paint`], alongside the
//! cross-crate outline texture width assertion and `end_layer` scope folding (which touches
//! `SurfaceDraw` from `rune-image`).

pub use rune_paint::ClipCurve;
pub use rune_paint::Globals;
pub use rune_paint::INSTANCE_WORDS;
pub use rune_paint::Instance;
pub use rune_paint::KIND_BACKDROP_BLUR;
pub use rune_paint::KIND_DASHED;
pub use rune_paint::KIND_EFFECT;
pub use rune_paint::KIND_GLYPH;
pub use rune_paint::KIND_GRADIENT;
pub use rune_paint::KIND_IMAGE;
pub use rune_paint::KIND_INSET;
pub use rune_paint::KIND_LAYER;
pub use rune_paint::KIND_LAYER_END;
pub use rune_paint::KIND_RADIAL;
pub use rune_paint::KIND_RECT;
pub use rune_paint::KIND_SEGMENT;
pub use rune_paint::KIND_SHADOW;
pub use rune_paint::KIND_TRIANGLE;
pub use rune_paint::Kind;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::LAYER_AFFINE_PARAM;
pub use rune_paint::LAYER_FADE_STOPS_PARAM;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::LAYER_PERSPECTIVE_PARAM;
pub use rune_paint::LayerFilter;
pub use rune_paint::LayerSpec;
pub use rune_paint::LayerTransform;
pub use rune_paint::NO_CLIP;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::OpacityFields;
pub use rune_paint::Points;
pub use rune_paint::STOP_FADE_BIAS;
pub use rune_paint::layer_mip_level_count;
pub use rune_paint::affine_bounds;
pub use rune_paint::effect_mark;
pub use rune_paint::f16_bits_to_f32;
pub use rune_paint::homography_bounds_f64;
pub use rune_paint::homography_jacobian_2x2;
pub use rune_paint::invert_affine_2x3;
pub use rune_paint::invert_homography_3x3;
pub use rune_paint::mul_homography_3x3;
pub use rune_paint::pack_clip_radii;
pub use rune_paint::pack_fade;
pub use rune_paint::pack_u64_f32;
pub use rune_paint::perspective_approx_affine;
pub use rune_paint::perspective_bounds;
pub use rune_paint::push_blended_draw;
pub use rune_paint::push_blended_draw_in_clip;
pub use rune_paint::shader_consts;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::translate_homography_3x3;
pub use rune_paint::unpack_clip_radii;
pub use rune_paint::unpack_fade;
pub use rune_paint::unpack_u64_f32;
pub use rune_paint::unturn_point_2x3;
pub use rune_paint::unturn_point_3x3;
pub use rune_paint::word;

const _: () = {
    assert!(shader_consts::OUTLINE_TEX_WIDTH == rune_paint::atlas::OUTLINE_WIDTH);
};

/// Maximum pairwise-disjoint leaf primitives eligible for inline clip/fade/opacity folding in
/// [`end_layer`] (`8 * 7 / 2 = 28` pairwise box checks on the stack, zero heap allocations).
const MAX_DISJOINT_FOLD_PRIMITIVES: usize = 8;

/// Conservative device-pixel antialiasing apron added to every child's shader quad bounds so
/// pairwise-disjoint folding guarantees zero overlapping fragments under `SourceOver` blending.
const DISJOINT_AA_APRON_PX: f32 = 1.0;

/// Internal surface-draw element type threaded through paint layer scopes: resolves to
/// `rune_image::place::SurfaceDraw` when `media` is enabled, and an uninhabited zero-sized
/// type when `media` is disabled so empty `Vec<PaintSurfaceDraw>` slices carry zero allocation
/// and zero codegen cost.
#[cfg(feature = "media")]
pub type PaintSurfaceDraw = rune_image::place::SurfaceDraw<crate::surface_hooks::DefaultSurface>;

#[cfg(not(feature = "media"))]
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum PaintSurfaceDraw {}

#[inline]
const fn is_direct_leaf_kind(kind: Kind) -> bool {
    match kind {
        Kind::Rect
        | Kind::Shadow
        | Kind::Glyph
        | Kind::Inset
        | Kind::Gradient
        | Kind::Segment
        | Kind::Triangle
        | Kind::Image
        | Kind::Dashed
        | Kind::Radial => true,
        Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur => false,
    }
}

#[inline]
fn is_whole_clip(c: [f32; 4]) -> bool {
    c.iter().all(|v| v.is_finite() && v.fract() == 0.0)
}

#[inline]
fn compose_hard_clip(child_clip: [f32; 4], scope_clip: [f32; 4]) -> Option<[f32; 4]> {
    if !child_clip.iter().all(|v| v.is_finite()) || !scope_clip.iter().all(|v| v.is_finite()) {
        return None;
    }
    if child_clip == NO_CLIP {
        return Some(scope_clip);
    }
    if scope_clip == NO_CLIP {
        return Some(child_clip);
    }
    let out = [
        child_clip[0].max(scope_clip[0]),
        child_clip[1].max(scope_clip[1]),
        child_clip[2].min(scope_clip[2]),
        child_clip[3].min(scope_clip[3]),
    ];
    // Whole device-pixel hard clips evaluate to exact `{0, 1}` at every half-integer pixel centre,
    // so `clip_alpha(child) * clip_alpha(scope) == clip_alpha(intersect(child, scope))`.
    if is_whole_clip(child_clip) && is_whole_clip(scope_clip) {
        return Some(out);
    }
    let axis_ok = |c0: f32, c1: f32, s0: f32, s1: f32, o0: f32, o1: f32| -> bool {
        if c1 <= c0 || s1 <= s0 {
            return true;
        }
        if o1 <= o0 {
            return c1 <= s0 - 1.0 || s1 <= c0 - 1.0;
        }
        let lo_ok = (c0 - s0).abs() >= 1.0 || (c0.fract() == 0.0 && s0.fract() == 0.0);
        let hi_ok = (c1 - s1).abs() >= 1.0 || (c1.fract() == 0.0 && s1.fract() == 0.0);
        lo_ok && hi_ok && (o1 - o0) >= 1.0
    };
    if axis_ok(
        child_clip[0],
        child_clip[2],
        scope_clip[0],
        scope_clip[2],
        out[0],
        out[2],
    ) && axis_ok(
        child_clip[1],
        child_clip[3],
        scope_clip[1],
        scope_clip[3],
        out[1],
        out[3],
    ) {
        Some(out)
    } else {
        None
    }
}

/// Conservative device-pixel screen bounds `[x0, y0, x1, y1]` for one direct leaf primitive
/// (shader `quad_bounds` including shadow `3 * sigma + 1` extent, plus [`DISJOINT_AA_APRON_PX`]
/// on all four sides), or `None` for rotated, non-finite, or non-leaf records.
#[inline]
fn disjoint_leaf_bounds(inst: &Instance) -> Option<[f32; 4]> {
    let kind = inst.kind()?;
    if !is_direct_leaf_kind(kind) {
        return None;
    }
    // Rotated glyphs (`params[0]` radians) and LCD subpixel glyphs (which isolated layers
    // rasterize grayscale while the window pass uses dual-source RGB/BGR coverage) fail closed.
    if kind == Kind::Glyph
        && (inst.params[0] != 0.0
            || inst.radii[0] > shader_consts::FLAG_ON_THRESHOLD
            || inst.is_lcd_glyph())
    {
        return None;
    }
    if !inst.rect.iter().all(|v| v.is_finite()) || inst.rect[2] < 0.0 || inst.rect[3] < 0.0 {
        return None;
    }
    if !inst.clip.iter().all(|v| v.is_finite()) {
        return None;
    }
    if matches!(
        kind,
        Kind::Rect | Kind::Shadow | Kind::Gradient | Kind::Dashed | Kind::Radial
    ) && (!inst.params[2].is_finite() || inst.params[2] < 0.0)
    {
        return None;
    }
    if matches!(kind, Kind::Rect | Kind::Shadow)
        && inst.uv[2] < 0.0
        && !inst.uv.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let [x0, y0, x1, y1] = inst.quad_bounds()?;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return None;
    }
    let mut lo_x = x0 - DISJOINT_AA_APRON_PX;
    let mut lo_y = y0 - DISJOINT_AA_APRON_PX;
    let mut hi_x = x1 + DISJOINT_AA_APRON_PX;
    let mut hi_y = y1 + DISJOINT_AA_APRON_PX;
    if inst.clip != NO_CLIP {
        if inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
            return Some([0.0; 4]);
        }
        lo_x = lo_x.max(inst.clip[0] - DISJOINT_AA_APRON_PX);
        lo_y = lo_y.max(inst.clip[1] - DISJOINT_AA_APRON_PX);
        hi_x = hi_x.min(inst.clip[2] + DISJOINT_AA_APRON_PX);
        hi_y = hi_y.min(inst.clip[3] + DISJOINT_AA_APRON_PX);
        if hi_x <= lo_x || hi_y <= lo_y {
            return Some([0.0; 4]);
        }
    }
    Some([lo_x, lo_y, hi_x, hi_y])
}

#[inline]
fn boxes_strictly_disjoint(a: [f32; 4], b: [f32; 4]) -> bool {
    if a[2] <= a[0] || a[3] <= a[1] || b[2] <= b[0] || b[3] <= b[1] {
        return true;
    }
    a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]
}

fn try_fold_disjoint_layer(
    instances: &mut Vec<Instance>,
    marks: &mut Vec<u32>,
    start: usize,
    primitives: usize,
    scope: Instance,
) -> bool {
    if !matches!(scope.kind(), Some(Kind::Layer))
        || !(2..=MAX_DISJOINT_FOLD_PRIMITIVES).contains(&primitives)
        || scope.border[1] != 0.0
        || scope.radii != [0.0; 4]
        || scope.params[0] != 0.0
        || scope.params[2] != 0.0
        || scope.params[3] != 0.0
        || scope.fade[3] != 0
        || !scope.clip.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let scope_has_fade = scope.fade != [0; 4];
    let mut bounds = [[0.0f32; 4]; MAX_DISJOINT_FOLD_PRIMITIVES];
    let mut clips = [NO_CLIP; MAX_DISJOINT_FOLD_PRIMITIVES];
    for (idx, c) in instances[start + 1..start + 1 + primitives]
        .iter()
        .enumerate()
    {
        if c.fade != [0; 4] {
            return false;
        }
        clips[idx] = if scope_has_fade {
            if c.clip != NO_CLIP {
                return false;
            }
            scope.clip
        } else {
            let Some(composed) = compose_hard_clip(c.clip, scope.clip) else {
                return false;
            };
            composed
        };
        let Some(b) = disjoint_leaf_bounds(c) else {
            return false;
        };
        for &prev in &bounds[..idx] {
            if !boxes_strictly_disjoint(prev, b) {
                return false;
            }
        }
        bounds[idx] = b;
    }
    let opacity = if scope.fill[3].is_finite() && scope.fill[3] > 0.0 {
        scope.fill[3].min(1.0)
    } else {
        0.0
    };
    for (c, &clip) in instances[start + 1..start + 1 + primitives]
        .iter_mut()
        .zip(&clips[..primitives])
    {
        c.clip = clip;
        if scope_has_fade {
            c.fade = scope.fade;
        }
        if opacity != 1.0 {
            c.scale_opacity(opacity);
        }
    }
    instances.remove(start);
    if marks.len() > start {
        marks.remove(start);
    }
    true
}

/// Close a runtime scope, folding empty, single-draw, or small (`2..=8`) pairwise-disjoint
/// clip/fade/opacity non-LCD leaf groups back into the direct path. Only the
/// trailing scope records move, so video insertions before this scope keep their indices.
#[inline]
pub fn end_layer(
    instances: &mut Vec<Instance>,
    surfaces: &mut [PaintSurfaceDraw],
    marks: &mut Vec<u32>,
    start: usize,
    surface_start: usize,
) {
    #[cfg(feature = "media")]
    end_layer_generic(instances, surfaces, marks, start, surface_start);
    #[cfg(not(feature = "media"))]
    {
        let _ = (surfaces, surface_start);
        end_layer_generic::<PaintSurfaceDraw>(instances, &mut [], marks, start, 0);
    }
}

/// Generic counterpart to [`end_layer`] for hosts supplying custom `SurfaceDraw<S>` handles.
#[doc(hidden)]
pub fn end_layer_generic<S>(
    instances: &mut Vec<Instance>,
    surfaces: &mut [rune_image::place::SurfaceDraw<S>],
    marks: &mut Vec<u32>,
    start: usize,
    surface_start: usize,
) {
    if start >= instances.len() || surface_start > surfaces.len() {
        return;
    }
    let primitives = instances.len() - start - 1;
    let videos = surfaces.len() - surface_start;
    let empty = primitives == 0 && videos == 0;
    let scope = instances[start];
    let unmasked = if primitives == 1 {
        instances[start + 1].clip == NO_CLIP && instances[start + 1].fade == [0; 4]
    } else if videos == 1 {
        surfaces[surface_start].clip == NO_CLIP && surfaces[surface_start].fade == [0; 4]
    } else {
        true
    };
    let transfer_clip = scope.fade[3] == 0 && unmasked;
    // A lone effect slot or backdrop blur keeps a faded scope: an effect compositor can't take
    // the opacity, and an ancestor with opacity < 1 is a backdrop root whose blur sees only that
    // layer, as in CSS Filter Effects 2.
    let faded_effect = primitives == 1
        && matches!(
            instances[start + 1].kind(),
            Some(Kind::Effect | Kind::BackdropBlur)
        )
        && scope.fill[3] != 1.0;
    // A layer's `radii` hold its hole (`El::cutout_circle`), which only its composite can cut.
    // An empty scope has no child to receive its clip or fade, so rounded clips (`fade[3] != 0`)
    // fold away too when blend/isolation (`params[0]`), blur (`params[2]`), and cache/shader or
    // side-table effects (`params[3]`) are absent.
    if !faded_effect
        && primitives + videos <= 1
        && (empty || (scope.border[1] == 0.0 && scope.radii == [0.0; 4]))
        && scope.params[0] == 0.0
        && scope.params[2] == 0.0
        && (scope.params[3] == 0.0
            || (empty
                && (scope.is_affine_layer()
                    || scope.is_perspective_layer()
                    || scope.layer_fade_stops().is_some())))
        && (empty || transfer_clip || (scope.clip == NO_CLIP && scope.fade == [0; 4]))
    {
        let opacity = if scope.fill[3].is_finite() && scope.fill[3] > 0.0 {
            scope.fill[3].min(1.0)
        } else {
            0.0
        };
        if primitives == 1 {
            let i = &mut instances[start + 1];
            if transfer_clip {
                i.clip = scope.clip;
                i.fade = scope.fade;
            }
            i.scale_opacity(opacity);
        }
        if videos == 1 {
            let surface = &mut surfaces[surface_start];
            if transfer_clip {
                surface.clip = scope.clip;
                surface.fade = scope.fade;
            }
            // Preserve the sign-bit Smart Invert flag stored on `SurfaceDraw::opacity`, clamp its
            // magnitude to `0.0..=1.0`, and collapse non-finite opacities to `0.0` so `Inf * 0.0`
            // never produces `NaN`.
            let prev = surface.opacity;
            let mag = if prev.is_finite() { prev.abs().min(1.0) } else { 0.0 };
            surface.opacity = (mag * opacity).copysign(prev);
            surface.before_instance = surface.before_instance.saturating_sub(1);
        }
        instances.remove(start);
        if marks.len() > start {
            marks.remove(start);
        }
    } else if videos == 0
        && (2..=MAX_DISJOINT_FOLD_PRIMITIVES).contains(&primitives)
        && try_fold_disjoint_layer(instances, marks, start, primitives, scope)
    {
        // Folded inline onto pairwise-disjoint direct non-LCD leaf primitives: avoids intermediate
        // layer quantization (same behavior as existing `primitives == 1` folding; verified to
        // 0 LSB on `Rgba8Unorm` non-fade interior pixels, <= 1 LSB on `Rgba8Unorm` soft-fade
        // ramps, and <= 1e-3 on `Rgba16Float`).
    } else {
        instances.push(Instance::end_layer());
        if let Some(&mark) = marks.get(start) {
            marks.push(mark);
        }
    }
}

#[cfg(test)]
#[path = "instance_tests.rs"]
mod tests;
