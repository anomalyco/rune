//! Re-exports the resolved 128-byte device-pixel GPU ABI from [`rune_paint`], alongside the
//! cross-crate outline texture width assertion and `end_layer` scope folding (which touches
//! `SurfaceDraw` from `rune-media`).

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
pub use rune_paint::LayerSpec;
pub use rune_paint::LayerTransform;
pub use rune_paint::NO_CLIP;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::OpacityFields;
#[cfg(any(test, feature = "test-hooks"))]
pub use rune_paint::Points;
pub use rune_paint::STOP_FADE_BIAS;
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
    assert!(shader_consts::OUTLINE_TEX_WIDTH == rune_text::outline::WIDTH);
};

/// Internal surface-draw element type threaded through paint layer scopes: resolves to
/// `rune_media::native_surface::SurfaceDraw` when `media` is enabled, and an uninhabited
/// zero-sized type when `media` is disabled so empty `Vec<PaintSurfaceDraw>` slices carry
/// zero allocation and zero codegen cost.
#[cfg(feature = "media")]
pub type PaintSurfaceDraw = rune_media::native_surface::SurfaceDraw;

#[cfg(not(feature = "media"))]
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum PaintSurfaceDraw {}

/// Close a runtime scope, folding empty/single-draw groups back into the direct path. Only the
/// last one or two records move, so video insertions before this scope keep their indices.
pub fn end_layer(instances: &mut Vec<Instance>, surfaces: &mut [PaintSurfaceDraw], marks: &mut Vec<u32>, start: usize, surface_start: usize) {
    let primitives = instances.len() - start - 1;
    #[cfg(feature = "media")]
    let videos = surfaces.len() - surface_start;
    #[cfg(not(feature = "media"))]
    let videos = {
        let _ = (surfaces, surface_start);
        0usize
    };
    let scope = instances[start];
    let unmasked = if primitives == 1 {
        instances[start + 1].clip == NO_CLIP && instances[start + 1].fade == [0; 4]
    } else {
        #[cfg(feature = "media")]
        if videos == 1 {
            surfaces[surface_start].clip == NO_CLIP && surfaces[surface_start].fade == [0; 4]
        } else { true }
        #[cfg(not(feature = "media"))]
        { true }
    };
    let transfer_clip = scope.fade[3] == 0 && unmasked;
    // A lone effect slot or backdrop blur keeps a faded scope: an effect compositor can't take
    // the opacity, and an ancestor with opacity < 1 is a backdrop root whose blur sees only that
    // layer, as in CSS Filter Effects 2.
    let faded_effect = primitives == 1
        && matches!(instances[start + 1].kind(), Some(Kind::Effect | Kind::BackdropBlur))
        && scope.fill[3] != 1.0;
    // A layer's `radii` hold its hole (`El::cutout_circle`), which only its composite can cut.
    if !faded_effect && primitives + videos <= 1 && (primitives + videos == 0 || (scope.border[1] == 0.0 && scope.radii == [0.0; 4])) && scope.params[0] == 0.0 && scope.params[2] == 0.0 && (scope.params[3] == 0.0 || (primitives + videos == 0 && (scope.is_affine_layer() || scope.is_perspective_layer() || scope.layer_fade_stops().is_some())))
        && (transfer_clip || (scope.clip == NO_CLIP && scope.fade == [0; 4])) {
        let opacity = scope.fill[3];
        if primitives == 1 {
            let i = &mut instances[start + 1];
            if transfer_clip { i.clip = scope.clip; i.fade = scope.fade; }
            i.scale_opacity(opacity);
        }
        #[cfg(feature = "media")]
        if videos == 1 {
            if transfer_clip { surfaces[surface_start].clip = scope.clip; surfaces[surface_start].fade = scope.fade; }
            surfaces[surface_start].opacity *= opacity;
            surfaces[surface_start].before_instance -= 1;
        }
        instances.remove(start);
        if marks.len() > start { marks.remove(start); }
    } else {
        instances.push(Instance::end_layer());
        if let Some(&mark) = marks.get(start) { marks.push(mark); }
    }
}
