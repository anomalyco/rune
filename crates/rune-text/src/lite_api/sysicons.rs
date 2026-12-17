//! Dynamic, static, colour, and animated icon query stubs on `TextSystem`.

use std::sync::Arc;

use rune_core::color::Color;
use rune_image::SvgLimits;
use rune_image::pixels::Pixels;
use rune_motion::{AnimPlayback, AnimRate};

use super::atlas::GlyphQuad;
use super::dynicon::{DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconSource, OwnedIcon};
use super::icon::{AnimatedQuad, Facing, Icon, IconKind, PlaybackInput};
use super::system::TextSystem;

impl TextSystem {
    pub fn dynamic_icons(&self) -> &DynamicIconCache { &self.dynamic_icons }
    pub fn dynamic_icons_mut(&mut self) -> &mut DynamicIconCache { &mut self.dynamic_icons }
    pub fn evict_dynamic_icon_caches(&mut self, _icon_id: u64) {}
    pub fn set_dynamic_icon_limits(&mut self, limits: DynamicIconLimits) { self.dynamic_icons.set_limits(limits); }
    pub fn register_dynamic_icon_svg(&mut self, name: impl Into<Arc<str>>, raw_svg: &str) -> Result<DynamicIconId, DynamicIconError> {
        self.dynamic_icons.register_svg(name, raw_svg)
    }
    pub fn register_dynamic_icon_svg_with_limits(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.dynamic_icons.register_svg_with_limits(name, raw_svg, svg_limits)
    }
    pub fn register_dynamic_icon(&mut self, icon: OwnedIcon) -> Result<DynamicIconId, DynamicIconError> {
        self.dynamic_icons.register_owned(icon)
    }
    pub fn dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> { self.dynamic_icons.get(id) }
    pub fn remove_dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> { self.dynamic_icons.remove(id) }
    pub fn retain_dynamic_icons(&mut self, keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
        self.dynamic_icons.retain(keep);
    }
    pub fn clear_dynamic_icons(&mut self) { self.dynamic_icons.clear(); }

    pub fn icon_kind(&mut self, _icon: &'static Icon) -> IconKind { IconKind::Mono }
    pub fn icon_kind_source(&mut self, _icon: &IconSource) -> IconKind { IconKind::Mono }
    pub fn color_icon(&mut self, _icon: &'static Icon, _px: u32, _color: Color, _one: bool) -> Option<&Pixels> { None }
    pub fn color_icon_source(&mut self, _icon: &IconSource, _px: u32, _color: Color, _one: bool) -> Option<&Pixels> { None }
    pub fn color_icon_scaled(&mut self, _icon: &'static Icon, _px: u32, _color: Color, _one: bool, _stroke_scale: f32) -> Option<&Pixels> { None }
    pub fn color_icon_scaled_source(&mut self, _icon: &IconSource, _px: u32, _color: Color, _one: bool, _stroke_scale: f32) -> Option<&Pixels> { None }

    pub fn has_animated_icons(&self) -> bool { false }
    pub fn icon_anim_is_finite(&mut self, _icon: &'static Icon) -> bool { false }
    pub fn icon_anim_is_finite_source(&mut self, _icon: &IconSource) -> bool { false }
    pub fn icon_anim_clip_info(&mut self, _icon: &'static Icon) -> Option<(f64, bool)> { None }
    pub fn icon_anim_clip_info_source(&mut self, _icon: &IconSource) -> Option<(f64, bool)> { None }
    pub fn icon_anim_live(&mut self, _icon: &'static Icon, _t: f64, _mount_t: f64) -> bool { false }
    pub fn icon_anim_live_with_playback(&mut self, _icon: &'static Icon, _t: f64, _input: PlaybackInput) -> bool { false }
    pub fn icon_anim_live_with_playback_source(&mut self, _icon: &IconSource, _t: f64, _input: PlaybackInput) -> bool { false }
    pub fn icon_anim_slots_ready(&self, _icon: &'static Icon, _sized: (u32, f32), _facing: Facing, _scope_id: u64) -> bool { false }
    pub fn icon_anim_slots_ready_scaled(&self, _icon: &'static Icon, _sized: (u32, f32), _facing: Facing, _stroke_scale: f32, _scope_id: u64) -> bool { false }
    pub fn icon_anim_slots_ready_with_rate(&self, _icon: &'static Icon, _sized: (u32, f32), _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _scope_id: u64) -> bool { false }
    #[allow(clippy::too_many_arguments)]
    pub fn icon_anim_slots_ready_with_playback(&self, _icon: &'static Icon, _sized: (u32, f32), _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _playback: AnimPlayback, _scope_id: u64) -> bool { false }
    #[allow(clippy::too_many_arguments)]
    pub fn icon_anim_slots_ready_with_playback_source(&self, _icon: &IconSource, _sized: (u32, f32), _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _playback: AnimPlayback, _scope_id: u64) -> bool { false }

    pub fn icon_quad(&mut self, _icon: &'static Icon, _px: u32, _origin: [f32; 2]) -> Option<GlyphQuad> { None }
    pub fn icon_quad_source(&mut self, _icon: &IconSource, _px: u32, _origin: [f32; 2]) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_facing(&mut self, _icon: &'static Icon, _px: u32, _origin: [f32; 2], _facing: Facing) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_facing_scaled(&mut self, _icon: &'static Icon, _px: u32, _origin: [f32; 2], _facing: Facing, _stroke_scale: f32) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_facing_scaled_source(&mut self, _icon: &IconSource, _px: u32, _origin: [f32; 2], _facing: Facing, _stroke_scale: f32) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_sized(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_sized_scaled(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32) -> Option<GlyphQuad> { None }
    #[doc(hidden)]
    pub fn icon_quad_sized_scaled_source(&mut self, _icon: &IconSource, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32) -> Option<GlyphQuad> { None }
}

macro_rules! impl_noop_anim_quad_ladder {
    ($base:ident, $scaled:ident, $with_rate:ident, $with_playback:ident, $with_playback_source:ident) => {
        impl TextSystem {
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            pub fn $base(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _t: f64, _mount_t: f64, _scope_id: u64) -> Option<AnimatedQuad> { None }
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            pub fn $scaled(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32, _t: f64, _mount_t: f64, _scope_id: u64) -> Option<AnimatedQuad> { None }
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            pub fn $with_rate(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _t: f64, _mount_t: f64, _scope_id: u64) -> Option<AnimatedQuad> { None }
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            pub fn $with_playback(&mut self, _icon: &'static Icon, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _t: f64, _mount_t: f64, _input: PlaybackInput, _scope_id: u64) -> Option<AnimatedQuad> { None }
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            pub fn $with_playback_source(&mut self, _icon: &IconSource, _sized: (u32, f32), _origin: [f32; 2], _facing: Facing, _stroke_scale: f32, _rate: AnimRate, _t: f64, _mount_t: f64, _input: PlaybackInput, _scope_id: u64) -> Option<AnimatedQuad> { None }
        }
    };
}

impl_noop_anim_quad_ladder!(
    animated_icon_quad,
    animated_icon_quad_scaled,
    animated_icon_quad_with_rate,
    animated_icon_quad_with_playback,
    animated_icon_quad_with_playback_source
);
impl_noop_anim_quad_ladder!(
    animated_icon_quad_in_place,
    animated_icon_quad_in_place_scaled,
    animated_icon_quad_in_place_with_rate,
    animated_icon_quad_in_place_with_playback,
    animated_icon_quad_in_place_with_playback_source
);
