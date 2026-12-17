//! Lazy `OnceLock` dispatch table for SVG icon rasterization, animated icon sampling, and icon
//! kind classification (`icon()`, `InlineIcon::glyph`, `PillStyle::icon`, `El::pill_icon`,
//! `HelpKey::icon` / modifier icons, `HelpLook::keycap_icon`).
//!
//! When an application never constructs an icon, Thin LTO folds `ICON_HOOK.get()` to `None` and
//! dead-strips `TextSystem` icon rasterization (`rune-svg` icon stroking, animated SVG icon
//! sampling, and `color_icon*` -> `rune-svg` /
//! `roxmltree`) automatically with zero feature-flag friction.

use super::HookSlot;
use crate::color::Color;
use crate::render::Instance;
use crate::runtime::{RuntimeCore, paint, types};

/// Dispatch table for standalone, inline, pill, tooltip-keycap, animated, and snapshot icon paths.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct IconHooks {
    #[doc(hidden)] pub paint_leaf_icon: fn(
        &mut RuntimeCore,
        usize,
        &paint::content::LeafBox,
        &crate::text::IconSource,
        f32,
        Color,
    ),
    #[doc(hidden)] pub paint_inline_icon: fn(
        paint::content::icon::IconPaint<'_>,
        &'static crate::text::Icon,
        u32,
        f32,
        [f32; 2],
        Color,
        crate::AnimRate,
        crate::AnimPlayback,
        u64,
    ),
    #[doc(hidden)] pub draw_tip_icon:
        fn(&mut RuntimeCore, &'static crate::Icon, f32, [f32; 2], f32, Color, f32),
    #[doc(hidden)] pub icon_slots_ready: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub predict_icon_slots: fn(&mut RuntimeCore, f64, &mut [Instance]),
    #[doc(hidden)] pub sample_icon_slots: fn(&mut RuntimeCore, &mut Vec<u32>) -> Option<f64>,
    #[doc(hidden)] pub node_has_live_animated_icon: fn(
        &mut crate::text::TextSystem,
        &rune_motion::Scene,
        &paint::state::PaintState,
        f64,
        &types::Node,
    ) -> bool,
    #[doc(hidden)] pub icon_kind_source:
        fn(&mut crate::text::TextSystem, &crate::text::IconSource) -> crate::text::IconKind,
    #[doc(hidden)] pub icon_kind:
        fn(&mut crate::text::TextSystem, &'static crate::text::Icon) -> crate::text::IconKind,
}

static ICON_HOOK: HookSlot<IconHooks> = HookSlot::new();

#[allow(clippy::too_many_arguments)]
fn paint_inline_icon_impl(
    mut paint: paint::content::icon::IconPaint<'_>,
    icon: &'static crate::text::Icon,
    px: u32,
    drawn: f32,
    at: [f32; 2],
    fg: Color,
    rate: crate::AnimRate,
    playback: crate::AnimPlayback,
    scope_id: u64,
) {
    paint.inline(icon, px, drawn, at, fg, rate, playback, scope_id);
}

#[cold]
#[inline(never)]
fn register_icon_cold() {
    ICON_HOOK.register(IconHooks {
        paint_leaf_icon: RuntimeCore::paint_leaf_icon,
        paint_inline_icon: paint_inline_icon_impl,
        draw_tip_icon: RuntimeCore::draw_tip_icon_impl,
        icon_slots_ready: RuntimeCore::icon_slots_ready_impl,
        predict_icon_slots: RuntimeCore::predict_icon_slots_impl,
        sample_icon_slots: RuntimeCore::sample_icon_slots_impl,
        node_has_live_animated_icon: RuntimeCore::node_has_live_animated_icon_impl,
        icon_kind_source: crate::text::TextSystem::icon_kind_source,
        icon_kind: crate::text::TextSystem::icon_kind,
    });
}

/// Returns the registered SVG icon hooks, or `None` if no icon has been constructed in this
/// process.
#[inline(always)]
#[doc(hidden)] pub fn icon() -> Option<&'static IconHooks> {
    if let Some(h) = ICON_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_ICON.load(std::sync::atomic::Ordering::Relaxed) {
        register_icon_cold();
        return ICON_HOOK.get();
    }
    None
}

#[inline]
#[doc(hidden)] pub fn paint_leaf_icon(
    rt: &mut RuntimeCore,
    i: usize,
    b: &paint::content::LeafBox,
    ic: &crate::text::IconSource,
    group: f32,
    text_color: Color,
) {
    let Some(h) = icon() else {
        debug_assert!(false, "paint_leaf_icon dispatched without icon hook registered");
        return;
    };
    (h.paint_leaf_icon)(rt, i, b, ic, group, text_color);
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn paint_inline_icon(
    paint: paint::content::icon::IconPaint<'_>,
    ic: &'static crate::text::Icon,
    px: u32,
    drawn: f32,
    at: [f32; 2],
    fg: Color,
    rate: crate::AnimRate,
    playback: crate::AnimPlayback,
    scope_id: u64,
) {
    let Some(h) = icon() else {
        debug_assert!(false, "paint_inline_icon dispatched without icon hook registered");
        return;
    };
    (h.paint_inline_icon)(paint, ic, px, drawn, at, fg, rate, playback, scope_id);
}

#[inline]
#[doc(hidden)] pub fn draw_tip_icon(
    rt: &mut RuntimeCore,
    ic: &'static crate::Icon,
    exact: f32,
    pos: [f32; 2],
    k: f32,
    ink: Color,
    alpha: f32,
) {
    let Some(h) = icon() else {
        debug_assert!(false, "draw_tip_icon dispatched without icon hook registered");
        return;
    };
    (h.draw_tip_icon)(rt, ic, exact, pos, k, ink, alpha);
}

#[inline]
#[doc(hidden)] pub fn icon_slots_ready(rt: &RuntimeCore) -> bool {
    let Some(h) = icon() else {
        debug_assert!(
            false,
            "icon_slots_ready dispatched with active icons without icon hook registered"
        );
        return true;
    };
    (h.icon_slots_ready)(rt)
}

#[inline]
#[doc(hidden)] pub fn predict_icon_slots(
    rt: &mut RuntimeCore,
    t: f64,
    predicted: &mut [Instance],
) {
    let Some(h) = icon() else {
        debug_assert!(
            false,
            "predict_icon_slots dispatched with active icons without icon hook registered"
        );
        return;
    };
    (h.predict_icon_slots)(rt, t, predicted);
}

#[inline]
#[doc(hidden)] pub fn sample_icon_slots(
    rt: &mut RuntimeCore,
    patched: &mut Vec<u32>,
) -> Option<f64> {
    let Some(h) = icon() else {
        debug_assert!(
            false,
            "sample_icon_slots dispatched with active icons without icon hook registered"
        );
        return None;
    };
    (h.sample_icon_slots)(rt, patched)
}

#[inline]
#[doc(hidden)] pub fn node_has_live_animated_icon(
    text: &mut crate::text::TextSystem,
    scene: &rune_motion::Scene,
    paint: &paint::state::PaintState,
    t: f64,
    n: &types::Node,
) -> bool {
    let Some(h) = icon() else {
        return false;
    };
    (h.node_has_live_animated_icon)(text, scene, paint, t, n)
}

#[inline]
#[doc(hidden)] pub fn icon_kind_source(
    text: &mut crate::text::TextSystem,
    ic: &crate::text::IconSource,
) -> crate::text::IconKind {
    let Some(h) = icon() else {
        debug_assert!(false, "icon_kind_source dispatched without icon hook registered");
        return crate::text::IconKind::Mono;
    };
    (h.icon_kind_source)(text, ic)
}

#[inline]
#[doc(hidden)] pub fn icon_kind(
    text: &mut crate::text::TextSystem,
    ic: &'static crate::text::Icon,
) -> crate::text::IconKind {
    let Some(h) = icon() else {
        debug_assert!(false, "icon_kind dispatched without icon hook registered");
        return crate::text::IconKind::Mono;
    };
    (h.icon_kind)(text, ic)
}