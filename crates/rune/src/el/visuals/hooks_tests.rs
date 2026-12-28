//! Verifies that `El` visual/motion/scroll/backdrop/shader/effect/handler modifiers register their
//! corresponding `rune-render` lazy `OnceLock` hook tables.
//!
//! Because `OnceLock` stays registered for the lifetime of a test process, per-entry-point
//! fresh-process isolation coverage lives in `crates/rune/tests/layer_hook_unregistered.rs`.

use crate::{
    ActionHandler, BackdropBlur, BlendMode, Color, DragItem, ElementShader, GrowthSpec,
    KeyHandler, MotionBlur, PasteContentHandler, PasteHandler, PopupMenu, ScrollFade, ShaderSpec,
    TextEdit, TextStyle, Tx, a11y, col, el, text, text_input,
};

#[test]
fn el_effect_modifiers_register_rune_render_lazy_hooks() {
    let _bb = el().backdrop_blur(BackdropBlur::new(8.0));
    assert!(
        rune_render_fx::backdrop_blur::backdrop_blur_registered(),
        "El::backdrop_blur must register BACKDROP_BLUR_HOOK"
    );
    assert!(
        rune_render_fx::effect_warm::effect_warm_registered(),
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
        rune_render_fx::layers::layer_effects_registered(),
        "layer effect modifiers must register LAYER_EFFECTS_HOOK"
    );

    let spec = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
    );
    let _sh = el().shader(ElementShader::new(spec));
    assert!(
        rune_render_core::element_shader::element_shader_render_registered(),
        "El::shader / ElementShader::new must register ELEMENT_SHADER_RENDER_HOOK"
    );
}

#[test]
fn el_effect_sibling_setters_and_interactive_entry_points_register_layer_effects() {
    let effect_setters: [(&str, fn(crate::El) -> crate::El); 10] = [
        ("effect_bleed", |e| e.effect_bleed(4.0)),
        ("effect_backdrop", |e| e.effect_backdrop(true)),
        ("effect_backdrop_bounded", |e| e.effect_backdrop_bounded(true)),
        ("effect_backdrop_rect", |e| e.effect_backdrop_rect([0.0, 0.0, 32.0, 32.0])),
        ("effect_backdrop_coalesce", |e| e.effect_backdrop_coalesce(true)),
        ("effect_applies_opacity", |e| e.effect_applies_opacity(true)),
        ("effect_data", |e| e.effect_data([1.0, 2.0, 3.0, 4.0])),
        ("live_effect_data", |e| e.live_effect_data(0, &crate::Live::new(1.0))),
        ("effect_fallback", |e| e.effect_fallback(Color::WHITE)),
        ("effect_fallback_border", |e| e.effect_fallback_border(1.0, Color::BLACK)),
    ];
    for (name, apply) in effect_setters {
        let _built = apply(el());
        assert!(
            rune_render_fx::layers::layer_effects_registered(),
            "El::{name} must register LAYER_EFFECTS_HOOK"
        );
    }

    let _press = el().on_press(|s: &mut bool| *s = !*s);
    assert!(
        rune_render_fx::layers::layer_effects_registered(),
        "El::on_press must register LAYER_EFFECTS_HOOK"
    );

    let _key = KeyHandler::new(|_: &mut (), _, _: &mut Tx| false);
    assert!(
        rune_render_fx::layers::layer_effects_registered(),
        "KeyHandler::new must register LAYER_EFFECTS_HOOK"
    );

    let _action = ActionHandler::new(|_: &mut (), _: &mut Tx| false);
    assert!(
        rune_render_fx::layers::layer_effects_registered(),
        "ActionHandler::new must register LAYER_EFFECTS_HOOK"
    );

    let _growth = col().growth(GrowthSpec::default());
    assert!(
        rune_render_fx::layers::layer_effects_registered(),
        "El::growth must register LAYER_EFFECTS_HOOK"
    );

    let edit = TextEdit::new("");
    let _field = text_input(&edit, TextStyle::new(14.0, 400.0))
        .on_submit(|_: &mut (), _: &mut Tx| {})
        .on_spellcheck(true, |_: &mut (), _, _: &mut Tx| {})
        .chain_on_input_key(|_: &mut (), _, _: &mut Tx| false)
        .chain_on_submit(|_: &mut (), _: &mut Tx| {});
    let _paste = PasteHandler::new(|_: &mut (), _, _: &mut Tx| {});
    let _paste_any = PasteHandler::any(|_, _: &mut Tx| {});
    let _paste_erased = PasteHandler::from_erased(|_, _, _| {});
    let _paste_content = PasteContentHandler::new(|_: &mut (), _, _: &mut Tx| {});
    let _paste_content_any = PasteContentHandler::any(|_, _| {});
    let _paste_content_erased = PasteContentHandler::from_erased(|_, _, _| {});
    let _handlers = el()
        .on_paste(|_: &mut (), _, _: &mut Tx| {})
        .on_paste_content(|_: &mut (), _, _: &mut Tx| {})
        .chain_on_key(|_: &mut (), _, _: &mut Tx| false)
        .chain_on_key_preview(|_: &mut (), _, _: &mut Tx| false)
        .chain_on_key_up(|_: &mut (), _, _: &mut Tx| false)
        .chain_on_focus_change(|_: &mut (), _, _: &mut Tx| {})
        .chain_on_focus_within_change(|_: &mut (), _, _: &mut Tx| {})
        .on_step(|_: &mut (), _, _: &mut Tx| {})
        .modal(true, |_: &mut ()| {})
        .on_escape(|_: &mut (), _: &mut Tx| {})
        .chain_on_escape(|_: &mut (), _: &mut Tx| {})
        .key_layer(|_: &mut (), _, _: &mut Tx| false)
        .key_layer_up(|_: &mut (), _, _: &mut Tx| false)
        .on_focus_group_move(|_: &mut (), _, _: &mut Tx| {})
        .on_focus_group_move_handler(|_, _, _| {})
        .on_a11y_action(|_: &mut (), _, _: a11y::Action, _: &mut Tx| false)
        .on_a11y_text_action(|_: &mut (), _: a11y::A11yTextAction, _: &mut Tx| false)
        .on_magic_tap(|_: &mut (), _: &mut Tx| false)
        .on_at_bottom(|_: &mut (), _| {})
        .on_growth_settled(|_: &mut ()| {})
        .on_far_from_bottom(40.0, |_: &mut (), _| {})
        .on_scroll_tail_gap(40.0, |_: &mut (), _| {})
        .on_near_top(40.0, |_: &mut (), _| {})
        .on_scroll_snap(|_: &mut (), _| {});
    let _selectable = text("copyable").selectable(true);
    let _virtual = col().virtual_rows(1, 24.0, |_: &(), _| "r0".into(), |_: &(), _| el());
    let mut tx = Tx::default();
    tx.focus("field", false);
    tx.focus_in("scope", "field", false);
    tx.focus_when_shown("field", false);
    tx.focus_when_shown_in("scope", "field", false);
    tx.focus_next_in("scope", true);
    tx.focus_previous_in("scope", true);
    tx.return_focus("field", false);
    tx.blur();
    tx.restore_menu_return_focus();
    tx.handoff_drag_out(DragItem::new().text("drag"));
    tx.popup_menu(PopupMenu::new(), "trigger", |_: &mut (), _, _| {});
    assert!(
        rune_render_fx::layers::layer_effects_registered(),
        "text input, focus, selection, paste, modal, scroll, popup menu, and virtual entry points must register LAYER_EFFECTS_HOOK"
    );
}
