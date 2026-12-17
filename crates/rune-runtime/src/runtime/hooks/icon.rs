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
        &paint::state::LeafBox,
        &crate::text::IconSource,
        f32,
        Color,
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

fn paint_leaf_icon_dispatch(
    rt: &mut RuntimeCore,
    i: usize,
    b: &paint::state::LeafBox,
    ic: &crate::text::IconSource,
    group: f32,
    text_color: Color,
) {
    (super::paint::icon_paint().paint_leaf_icon)(rt, i, b, ic, group, text_color);
}

fn icon_slots_ready_dispatch(rt: &RuntimeCore) -> bool {
    (super::paint::icon_paint().icon_slots_ready)(rt)
}

fn predict_icon_slots_dispatch(rt: &mut RuntimeCore, t: f64, predicted: &mut [Instance]) {
    (super::paint::icon_paint().predict_icon_slots)(rt, t, predicted);
}

fn sample_icon_slots_dispatch(rt: &mut RuntimeCore, patched: &mut Vec<u32>) -> Option<f64> {
    (super::paint::icon_paint().sample_icon_slots)(rt, patched)
}

fn node_has_live_animated_icon_dispatch(
    text: &mut crate::text::TextSystem,
    scene: &rune_motion::Scene,
    paint: &paint::state::PaintState,
    t: f64,
    n: &types::Node,
) -> bool {
    (super::paint::icon_paint().node_has_live_animated_icon)(text, scene, paint, t, n)
}

#[cold]
#[inline(never)]
fn register_icon_cold() {
    // Warm the companion table before publishing `ICON_HOOK` when its bootstrap is already
    // installed; dispatch through wrappers so late registration replaces fallback pointers.
    let _ = super::paint::icon_paint();
    ICON_HOOK.register(IconHooks {
        paint_leaf_icon: paint_leaf_icon_dispatch,
        draw_tip_icon: RuntimeCore::draw_tip_icon_impl,
        icon_slots_ready: icon_slots_ready_dispatch,
        predict_icon_slots: predict_icon_slots_dispatch,
        sample_icon_slots: sample_icon_slots_dispatch,
        node_has_live_animated_icon: node_has_live_animated_icon_dispatch,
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
    b: &paint::state::LeafBox,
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