//! Verifies that `El` visual/motion/scroll/backdrop/shader modifiers register their
//! corresponding `rune-render` lazy `OnceLock` hook tables.

use crate::{
    BackdropBlur, BlendMode, Color, ElementShader, MotionBlur, ScrollFade, ShaderSpec, el,
};

#[test]
fn el_effect_modifiers_register_rune_render_lazy_hooks() {
    let _bb = el().backdrop_blur(BackdropBlur::new(8.0));
    assert!(
        rune_render::backdrop_blur::backdrop_blur_registered(),
        "El::backdrop_blur must register BACKDROP_BLUR_HOOK"
    );
    assert!(
        rune_render::effect_warm::effect_warm_registered(),
        "El::backdrop_blur must register EFFECT_WARM_HOOK"
    );

    let _ds = el().drop_shadow(0.0, 4.0, 8.0, Color::BLACK);
    let _mb = el().motion_blur(MotionBlur::shutter(6.0, 0.0));
    let _sf = el().scroll_fade(ScrollFade::strength(16.0).blur(4.0));
    let _mk = el().mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]);
    let _bl = el().blur(4.0);
    let _rot = el().rotate(0.25);
    let _op = el().opacity(0.5);
    let _bm = el().blend_mode(BlendMode::Multiply);
    let _dis = el().dissolve();
    let _c = el().cache();
    let _ce = el().child_exit(crate::Transition::opacity());
    let _ed = el().enter_delay(0.05);
    let _ef = el().effect(1);
    assert!(
        rune_render::layers::layer_effects_registered(),
        "layer effect modifiers must register LAYER_EFFECTS_HOOK"
    );

    let spec = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
    );
    let _sh = el().shader(ElementShader::new(spec));
    assert!(
        rune_render::element_shader::element_shader_render_registered(),
        "El::shader / ElementShader::new must register ELEMENT_SHADER_RENDER_HOOK"
    );
}
