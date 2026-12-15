//! Verifies that `El` visual/motion/scroll/backdrop/shader/effect/handler modifiers register their
//! corresponding `rune-render` lazy `OnceLock` hook tables.

use crate::{
    ActionHandler, BackdropBlur, BlendMode, Color, ElementShader, GrowthSpec, KeyHandler,
    MotionBlur, ScrollFade, ShaderSpec, Tx, col, el,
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

#[test]
fn el_effect_sibling_setters_and_interactive_entry_points_register_layer_effects() {
    let effect_setters: [(&str, fn(crate::El) -> crate::El); 9] = [
        ("effect_bleed", |e| e.effect_bleed(4.0)),
        ("effect_backdrop", |e| e.effect_backdrop(true)),
        ("effect_backdrop_bounded", |e| e.effect_backdrop_bounded(true)),
        ("effect_backdrop_rect", |e| e.effect_backdrop_rect([0.0, 0.0, 32.0, 32.0])),
        ("effect_backdrop_coalesce", |e| e.effect_backdrop_coalesce(true)),
        ("effect_applies_opacity", |e| e.effect_applies_opacity(true)),
        ("effect_data", |e| e.effect_data([1.0, 2.0, 3.0, 4.0])),
        ("effect_fallback", |e| e.effect_fallback(Color::WHITE)),
        ("effect_fallback_border", |e| e.effect_fallback_border(1.0, Color::BLACK)),
    ];
    for (name, apply) in effect_setters {
        let _built = apply(el());
        assert!(
            rune_render::layers::layer_effects_registered(),
            "El::{name} must register LAYER_EFFECTS_HOOK"
        );
    }

    let _press = el().on_press(|s: &mut bool| *s = !*s);
    assert!(
        rune_render::layers::layer_effects_registered(),
        "El::on_press must register LAYER_EFFECTS_HOOK"
    );

    let _key = KeyHandler::new(|_: &mut (), _, _: &mut Tx| false);
    assert!(
        rune_render::layers::layer_effects_registered(),
        "KeyHandler::new must register LAYER_EFFECTS_HOOK"
    );

    let _action = ActionHandler::new(|_: &mut (), _: &mut Tx| false);
    assert!(
        rune_render::layers::layer_effects_registered(),
        "ActionHandler::new must register LAYER_EFFECTS_HOOK"
    );

    let _growth = col().growth(GrowthSpec::default());
    assert!(
        rune_render::layers::layer_effects_registered(),
        "El::growth must register LAYER_EFFECTS_HOOK"
    );
}
