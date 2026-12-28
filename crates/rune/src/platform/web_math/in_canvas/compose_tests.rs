use rune_paint::{ColorFilter, LayerRenderEffectDraw, RenderEffect, RenderEffectChain};

use crate::render::{Instance, NO_CLIP};

use super::TITLEBAR_HEIGHT;
use super::compose::{ChromeStyle, build_window_instances, shift_window_render_effects};

#[test]
fn shift_window_render_effects_tracks_chrome_prefix_and_origin() {
    let chain = RenderEffectChain::new().then(RenderEffect::ColorFilter(ColorFilter::Matrix(
        crate::ColorMatrix::grayscale(1.0),
    )));
    let draw = LayerRenderEffectDraw::new(0, [4.0, 6.0, 16.0, 16.0], chain).unwrap();
    let mut begin = Instance::begin_layer([4.0, 6.0, 16.0, 16.0], NO_CLIP, Default::default());
    draw.tag_marker(&mut begin);
    let content = [begin, Instance::end_layer()];
    let style = ChromeStyle {
        outer: [10.0, 20.0, 100.0, 80.0],
        content: [10.0, 20.0 + TITLEBAR_HEIGHT, 100.0, 80.0 - TITLEBAR_HEIGHT],
        scale: 1.0,
        titled: true,
        shadow: true,
        transparent: false,
        focused: true,
        dark: true,
        srgb_blend: true,
        close_hovered: false,
        close_pressed: false,
        clear_color: [0.0, 0.0, 0.0, 1.0],
    };
    let mut staged = Vec::new();
    build_window_instances(&content, style, &mut staged);
    let draws = [draw];
    let shifted = shift_window_render_effects(&draws, staged.len(), content.len(), style);
    assert_eq!(shifted.len(), 1);
    let idx = shifted[0].layer_instance as usize;
    assert_eq!(staged[idx].params[3], rune_paint::LAYER_RENDER_EFFECT_PARAM);
    assert_eq!(shifted[0].box_rect, [14.0, 26.0 + TITLEBAR_HEIGHT, 16.0, 16.0]);
    assert!(matches!(
        shift_window_render_effects(&[], staged.len(), content.len(), style),
        std::borrow::Cow::Borrowed(_),
    ));
}
