//! Packing [`crate::el::ElCold`] + [`ColdMeta`] into compact [`NodeCold`] and optional
//! boxed [`NodeRare`], allocating neither box unless at least one field in that tier is populated.

use super::source::ColdMeta;
use super::*;
use crate::runtime::types::{NodeLayoutFlags, NodeRare};

#[inline]
fn needs_node_rare_meta(meta: &ColdMeta) -> bool {
    meta.custom_role.is_some()
        || meta.trace_namespace.is_some()
        || meta.text_wrap.is_some()
        || meta.window_drag != crate::el::WindowDrag::None
        || meta.ime_purpose != crate::ImePurpose::Normal
        || meta.private_input
        || meta.motion_overflow.is_some()
        || meta.hover_within_overflow.is_some()
        || meta.lang_overflow.is_some()
        || !meta.font_synthesis.is_all()
        || meta.calibrate_baseline
        || meta.pixel_aspect.is_some()
        || meta.aspect_fit.is_some()
        || meta.input.is_some()
        || meta.scroll_chrome.is_some()
}

#[inline]
fn needs_node_cold_core(c: &crate::el::ElCold, meta: &ColdMeta) -> bool {
    meta.memo.is_some()
        || !meta.focus.is_empty()
        || meta.static_scale.to_bits() != 1.0f32.to_bits()
        || meta.time_scale.to_bits() != 1.0f32.to_bits()
        || c.label.is_some()
        || c.a11y != crate::el::A11y::default()
        || c.help.is_some()
        || c.transition.as_deref().is_some_and(|t| !NodeLayoutFlags::is_inline_transition(t))
        || c.scroll.is_some()
        || c.scroll_axes != crate::el::ScrollAxes::Y
        || c.help_cut
        || c.help_open
        || c.help_side.is_some()
        || c.trailing_space_on_double_click.is_some()
}

#[inline]
fn needs_node_rare(c: &crate::el::ElCold, meta: &ColdMeta) -> bool {
    if needs_node_rare_meta(meta) || c.trace_name.is_some() {
        return true;
    }
    let Some(r) = c.rare.get() else {
        return false;
    };
    let base = r.ride_bottom.is_some()
        || !r.live.is_empty()
        || r.looping.is_some()
        || r.loop_times.is_some()
        || r.frame_motion.as_deref().is_some_and(|a| !NodeLayoutFlags::is_inline_instant_anim(a))
        || r.opacity_motion.as_deref().is_some_and(|a| !NodeLayoutFlags::is_inline_instant_anim(a))
        || r.lead.is_some()
        || r.transition_motion.is_some()
        || r.transition_opacity_motion.is_some()
        || r.enter_in_instant
        || r.opacity_in_unprompted
        || r.mount_whole
        || r.modal_exempt
        || r.contents
        || r.matched.is_some()
        || r.matched_motion.is_some()
        || r.above.is_some()
        || r.above_boundary.is_some()
        || r.portal.as_deref().is_some_and(|p| p.overlay_target.is_some() || p.meta.is_some() || p.escape_band.is_some() || p.owns_portal)
        || r.span_y_of.is_some()
        || r.scroll_edges != crate::el::ScrollEdges::default()
        || r.wheel_scrolls.is_some()
        || r.stick_bottom_stop.is_some()
        || r.maintain_visible.is_some()
        || r.scroll_snap.is_some()
        || r.scroll_physics.is_some()
        || r.key_scroll.is_some()
        || r.focus_reveal.is_some()
        || r.sticky.is_some()
        || r.growth.is_some()
        || r.glide.is_some()
        || r.material.is_some()
        || r.native_view.is_some()
        || !r.help_icons.is_empty()
        || r.help_cut_target.is_some()
        || r.help_cut_rest != 0
        || r.help_delay.is_some()
        || r.help_anchor.is_some()
        || r.large_content.is_some()
        || !r.data.is_empty();
    #[cfg(debug_assertions)]
    let base = base || r.scroll_source.is_some();
    base
}

#[cold]
#[inline(never)]
fn node_cold_meta_only(meta: ColdMeta) -> NodeCold {
    let rare = if needs_node_rare_meta(&meta) {
        crate::cold::Cold::from_owned(NodeRare {
            custom_role: meta.custom_role,
            input: meta.input,
            trace_name: None,
            trace_namespace: meta.trace_namespace,
            text_wrap: meta.text_wrap,
            ride_bottom: None,
            live: Vec::new(),
            retired_size_frac: 0,
            run_layout: None,
            tabular_layout: None,
            live_text_seen: None,
            live_placeholder: None,
            looping: None,
            loop_times: None,
            frame_motion: None,
            opacity_motion: None,
            lead: None,
            transition_motion: None,
            transition_opacity_motion: None,
            enter_in_instant: false,
            opacity_in_unprompted: false,
            mount_whole: false,
            modal_exempt: false,
            contents: false,
            matched: None,
            matched_motion: None,
            above: None,
            above_boundary: None,
            portal: None,
            span_y_of: None,
            resolved_anchor: None,
            scroll_edges: crate::el::ScrollEdges::default(),
            wheel_scrolls: None,
            stick_bottom_stop: None,
            maintain_visible: None,
            scroll_snap: None,
            scroll_physics: None,
            key_scroll: None,
            focus_reveal: None,
            sticky: None,
            growth: None,
            glide: None,
            pixel_aspect: meta.pixel_aspect,
            aspect_fit: meta.aspect_fit,
            material: None,
            native_view: None,
            help_icons: Vec::new(),
            help_cut_target: None,
            help_cut_rest: 0,
            help_delay: None,
            help_anchor: None,
            large_content: None,
            data: Vec::new(),
            window_drag: meta.window_drag,
            ime_purpose: meta.ime_purpose,
            private_input: meta.private_input,
            motion_overflow: meta.motion_overflow,
            hover_within_overflow: meta.hover_within_overflow,
            lang_overflow: meta.lang_overflow,
            font_synthesis: meta.font_synthesis,
            calibrate_baseline: meta.calibrate_baseline,
            scroll_chrome: meta.scroll_chrome,
            #[cfg(debug_assertions)]
            scroll_source: None,
        })
    } else {
        crate::cold::Cold::NONE
    };
    NodeCold {
        rare,
        elided: None,
        label: None,
        a11y: crate::el::A11y::EMPTY,
        memo: meta.memo,
        help: None,
        focus: meta.focus,
        transition: None,
        static_scale: meta.static_scale,
        time_scale: meta.time_scale,
        scroll: None,
        scroll_axes: crate::el::ScrollAxes::Y,
        help_cut: false,
        help_open: false,
        help_side: None,
        trailing_space_on_double_click: None,
    }
}

macro_rules! take_field {
    (move, $e:expr) => { $e };
    (clone, $e:expr) => { $e.clone() };
}

macro_rules! take_help {
    (move, $e:expr) => { $e };
    (clone, $e:expr) => { $e.clone() };
}

macro_rules! take_rare_transition {
    (move, $e:expr) => {{
        let custom = $e
            .get()
            .and_then(|r| r.transition.as_deref())
            .filter(|t| !NodeLayoutFlags::is_inline_transition(t))
            .copied();
        match custom {
            Some(_) if $e.strong_count() == 1 => $e.into_owned().transition,
            Some(t) => Some(Box::new(t)),
            None => None,
        }
    }};
    (clone, $e:expr) => {
        $e.get().and_then(|r| r.transition.as_deref()).filter(|t| !NodeLayoutFlags::is_inline_transition(t)).map(|t| Box::new(*t))
    };
}

macro_rules! take_cold_transition {
    (move, $e:expr) => { $e.filter(|t| !NodeLayoutFlags::is_inline_transition(t)) };
    (clone, $e:expr) => { $e.as_deref().filter(|t| !NodeLayoutFlags::is_inline_transition(t)).map(|t| Box::new(*t)) };
}

macro_rules! take_cold_motion {
    (move, $e:expr) => { $e.filter(|a| !NodeLayoutFlags::is_inline_instant_anim(a)) };
    (clone, $e:expr) => { $e.as_deref().filter(|a| !NodeLayoutFlags::is_inline_instant_anim(a)).map(|a| Box::new(*a)) };
}

macro_rules! take_portal {
    (move, $e:expr) => { $e.and_then(|p| (*p).into_node()) };
    (clone, $e:expr) => { $e.as_deref().and_then(crate::el::ElPortalCold::to_node) };
}

macro_rules! build_node_rare {
    ($mode:ident, $r:ident, $trace_name:expr, $m:ident) => {{
        let mut above = take_field!($mode, $r.above);
        if $m.mirror && let Some(a) = &mut above { crate::el::mirror_anchor(a); }
        let mut sticky = take_field!($mode, $r.sticky);
        if $m.mirror_shadows && let Some(st) = &mut sticky {
            crate::el::mirror_shadows(&mut st.shadows);
        }
        let matched = take_field!($mode, $r.matched).map(|id| (id, $r.motion));
        let transition = take_cold_transition!($mode, $r.transition);
        (crate::cold::Cold::from_owned(NodeRare {
            custom_role: $m.custom_role,
            input: $m.input,
            trace_name: $trace_name,
            trace_namespace: $m.trace_namespace,
            text_wrap: $m.text_wrap,
            ride_bottom: $r.ride_bottom,
            live: take_field!($mode, $r.live),
            retired_size_frac: 0,
            run_layout: None,
            tabular_layout: None,
            live_text_seen: None,
            live_placeholder: None,
            looping: take_field!($mode, $r.looping),
            loop_times: $r.loop_times,
            frame_motion: take_cold_motion!($mode, $r.frame_motion),
            opacity_motion: take_cold_motion!($mode, $r.opacity_motion),
            lead: $r.lead,
            transition_motion: take_field!($mode, $r.transition_motion),
            transition_opacity_motion: take_field!($mode, $r.transition_opacity_motion),
            enter_in_instant: $r.enter_in_instant,
            opacity_in_unprompted: $r.opacity_in_unprompted,
            mount_whole: $r.mount_whole,
            modal_exempt: $r.modal_exempt,
            contents: $r.contents,
            matched,
            matched_motion: take_field!($mode, $r.matched_motion),
            above,
            above_boundary: take_field!($mode, $r.above_boundary),
            portal: take_portal!($mode, $r.portal),
            span_y_of: take_field!($mode, $r.span_y_of),
            resolved_anchor: None,
            scroll_edges: $r.scroll_edges,
            wheel_scrolls: take_field!($mode, $r.wheel_scrolls),
            stick_bottom_stop: take_field!($mode, $r.stick_bottom_stop),
            maintain_visible: $r.maintain_visible,
            scroll_snap: take_field!($mode, $r.scroll_snap),
            scroll_physics: take_field!($mode, $r.scroll_physics),
            key_scroll: $r.key_scroll,
            focus_reveal: $r.focus_reveal,
            sticky,
            growth: take_field!($mode, $r.growth),
            glide: $r.glide,
            pixel_aspect: $m.pixel_aspect,
            aspect_fit: $m.aspect_fit,
            material: $r.material,
            native_view: take_field!($mode, $r.native_view),
            help_icons: take_field!($mode, $r.help_icons),
            help_cut_target: take_field!($mode, $r.help_cut_target),
            help_cut_rest: $r.help_cut_rest,
            help_delay: $r.help_delay,
            help_anchor: take_field!($mode, $r.help_anchor),
            large_content: take_field!($mode, $r.large_content),
            data: take_field!($mode, $r.data),
            window_drag: $m.window_drag,
            ime_purpose: $m.ime_purpose,
            private_input: $m.private_input,
            motion_overflow: $m.motion_overflow,
            hover_within_overflow: $m.hover_within_overflow,
            lang_overflow: $m.lang_overflow,
            font_synthesis: $m.font_synthesis,
            calibrate_baseline: $m.calibrate_baseline,
            scroll_chrome: $m.scroll_chrome,
            #[cfg(debug_assertions)]
            scroll_source: $r.scroll_source,
        }), transition)
    }};
}

macro_rules! pack_node_rare {
    (move, $rare:expr, $trace_name:expr, $m:ident) => {
        if $rare.strong_count() == 1 {
            let r = $rare.into_owned();
            build_node_rare!(move, r, $trace_name, $m)
        } else {
            let r = &*$rare;
            build_node_rare!(clone, r, $trace_name, $m)
        }
    };
    (clone, $rare:expr, $trace_name:expr, $m:ident) => {{
        let r = &*$rare;
        build_node_rare!(clone, r, $trace_name, $m)
    }};
}

macro_rules! node_cold_from {
    ($mode:ident, $c:ident, $m:ident, $has_rare:ident) => {{
        let help_side = if $m.mirror { $c.help_side.map(crate::el::mirror_side) } else { $c.help_side };
        let (rare, transition) = if $has_rare {
            pack_node_rare!($mode, $c.rare, $c.trace_name, $m)
        } else {
            (crate::cold::Cold::NONE, take_rare_transition!($mode, $c.rare))
        };
        NodeCold {
            rare,
            elided: None,
            label: take_field!($mode, $c.label),
            a11y: take_field!($mode, $c.a11y),
            memo: $m.memo,
            help: take_help!($mode, $c.help),
            focus: $m.focus,
            transition,
            static_scale: $m.static_scale,
            time_scale: $m.time_scale,
            scroll: $c.scroll,
            scroll_axes: $c.scroll_axes,
            help_cut: $c.help_cut,
            help_open: $c.help_open,
            help_side,
            trailing_space_on_double_click: $c.trailing_space_on_double_click,
        }
    }};
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn pack_cold_owned(cold: crate::el::ElColdSlot, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    pack_cold_owned_with(cold, meta, true)
}

#[cold]
#[inline(never)]
pub(super) fn pack_cold_owned_with(
    mut cold: crate::el::ElColdSlot,
    meta: ColdMeta,
    allow_recycle: bool,
) -> crate::cold::Cold<NodeCold> {
    let Some(c_ref) = cold.get() else {
        if !allow_recycle {
            cold.discard();
        }
        return crate::cold::Cold::from_owned(node_cold_meta_only(meta));
    };
    let rare = needs_node_rare(c_ref, &meta);
    if !rare && !needs_node_cold_core(c_ref, &meta) {
        if !allow_recycle {
            cold.discard();
        }
        return crate::cold::Cold::default();
    }
    let c = if allow_recycle { cold.into_owned() } else { cold.into_owned_unpooled() };
    crate::cold::Cold::from_owned(node_cold_from!(move, c, meta, rare))
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn pack_cold_ref(c: Option<&crate::el::ElCold>, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    let Some(c) = c else { return crate::cold::Cold::from_owned(node_cold_meta_only(meta)); };
    let rare = needs_node_rare(c, &meta);
    if !rare && !needs_node_cold_core(c, &meta) { return crate::cold::Cold::default(); }
    crate::cold::Cold::from_owned(node_cold_from!(clone, c, meta, rare))
}
