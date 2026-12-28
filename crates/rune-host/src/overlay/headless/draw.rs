//! Isolated opacity-layer UI rendering for fading headless overlays.

use crate::frame::host_step::draw_ui;
use crate::render::{Gpu, Instance, LayerSpec, Renderer};
use crate::runtime::RuntimeCore;

use super::ALPHA_EPS;

/// Draws `rt`'s UI into `target`, wrapping the frame in an isolated `Kind::Layer` group when
/// `0.0 < opacity < 1.0` so whole-overlay `fade_in`/`fade_out` interpolates smoothly without
/// bleeding overlapping children or changing desktop shader compositing.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn draw_ui_faded(
    renderer: &mut Renderer,
    gpu: &Gpu,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
    opacity: f32,
) {
    if opacity >= 1.0 - ALPHA_EPS {
        draw_ui(renderer, gpu, encoder, target, rt, size, clear);
        return;
    }
    renderer.set_fade_stops(rt.fade_stops());
    renderer.set_dither(rt.dither());
    if opacity <= ALPHA_EPS || rt.instances.is_empty() {
        renderer.set_element_shaders(&[]);
        renderer.set_layer_masks(&[]);
        renderer.set_layer_motion_blurs(&[]);
        renderer.set_layer_scroll_fade_blurs(&[]);
        renderer.set_layer_drop_shadows(&[]);
        renderer.set_layer_render_effects(&[]);
        renderer.set_backdrop_filters(&[]);
        renderer.set_effect_backdrops(&[]);
        renderer.set_spatial_nodes(&[]);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &[], size);
        renderer.draw(encoder, target, clear);
        return;
    }
    rune_core::render_used::mark_layer_isolation();
    let bounds = [0.0, 0.0, size.0 as f32, size.1 as f32];
    let mut wrapped = Vec::with_capacity(rt.instances.len() + 2);
    wrapped.push(Instance::begin_layer(
        bounds,
        bounds,
        LayerSpec { opacity: opacity.clamp(0.0, 1.0), ..LayerSpec::default() },
    ));
    wrapped.extend_from_slice(&rt.instances);
    wrapped.push(Instance::end_layer());
    if rt.element_shaders().is_empty() {
        renderer.set_element_shaders(&[]);
    } else {
        let shifted: Vec<_> = rt.element_shaders().iter().cloned().map(|mut s| { s.layer_instance = s.layer_instance.saturating_add(1); s }).collect();
        renderer.set_element_shaders(&shifted);
    }
    if rt.layer_masks().is_empty() {
        renderer.set_layer_masks(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_masks().iter().cloned().map(|mut m| { m.layer_instance = m.layer_instance.saturating_add(1); m }).collect();
        renderer.set_layer_masks(&shifted);
    }
    if rt.layer_motion_blurs().is_empty() {
        renderer.set_layer_motion_blurs(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_motion_blurs().iter().cloned().map(|mut m| { m.layer_instance = m.layer_instance.saturating_add(1); m }).collect();
        renderer.set_layer_motion_blurs(&shifted);
    }
    if rt.layer_scroll_fade_blurs().is_empty() {
        renderer.set_layer_scroll_fade_blurs(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_scroll_fade_blurs().iter().cloned().map(|mut m| { m.shift_instances_from(0, 1); m }).collect();
        renderer.set_layer_scroll_fade_blurs(&shifted);
    }
    if rt.layer_drop_shadows().is_empty() {
        renderer.set_layer_drop_shadows(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_drop_shadows().iter().cloned().map(|mut d| { d.shift_instances_from(0, 1); d }).collect();
        renderer.set_layer_drop_shadows(&shifted);
    }
    if rt.layer_render_effects().is_empty() {
        renderer.set_layer_render_effects(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_render_effects().iter().cloned().map(|mut d| { d.shift_instances_from(0, 1); d }).collect();
        renderer.set_layer_render_effects(&shifted);
    }
    if rt.backdrop_filters().is_empty() {
        renderer.set_backdrop_filters(&[]);
    } else {
        let shifted: Vec<_> = rt.backdrop_filters().iter().copied().map(|mut f| { f.instance = f.instance.saturating_add(1); f }).collect();
        renderer.set_backdrop_filters(&shifted);
    }
    if rt.effect_backdrops().is_empty() {
        renderer.set_effect_backdrops(&[]);
    } else {
        let shifted: Vec<_> = rt.effect_backdrops().iter().copied().map(|mut e| { e.at = e.at.saturating_add(1); e }).collect();
        renderer.set_effect_backdrops(&shifted);
    }
    renderer.set_spatial_nodes(rt.spatial_nodes());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &wrapped, size);
    renderer.draw(encoder, target, clear);
}
