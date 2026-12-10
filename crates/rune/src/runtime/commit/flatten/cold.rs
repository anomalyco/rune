//! Packing [`crate::el::ElCold`] + [`ColdMeta`] into compact [`NodeCold`] and optional
//! boxed [`NodeRare`], allocating neither box unless at least one field in that tier is populated.

use super::source::ColdMeta;
use super::*;
use crate::runtime::types::NodeRare;

#[inline]
fn needs_node_rare_meta(meta: &ColdMeta) -> bool {
    meta.custom_role.is_some()
        || meta.trace_namespace.is_some()
        || meta.window_drag != crate::el::WindowDrag::None
        || meta.ime_purpose != crate::ImePurpose::Normal
        || meta.motion_overflow.is_some()
        || meta.hover_within_overflow.is_some()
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
        || c.transition.is_some()
        || c.scroll.is_some()
        || c.scroll_axes != crate::el::ScrollAxes::Y
        || c.help_cut
        || c.help_open
        || c.help_side.is_some()
        || c.trailing_space_on_double_click.is_some()
}

#[inline]
fn needs_node_rare(c: &crate::el::ElCold, meta: &ColdMeta) -> bool {
    let base = needs_node_rare_meta(meta)
        || c.trace_name.is_some()
        || c.ride_bottom.is_some()
        || !c.live.is_empty()
        || c.looping.is_some()
        || c.loop_times.is_some()
        || c.frame_motion.is_some()
        || c.opacity_motion.is_some()
        || c.lead.is_some()
        || c.transition_motion.is_some()
        || c.transition_opacity_motion.is_some()
        || c.enter_in_instant
        || c.matched.is_some()
        || c.matched_motion.is_some()
        || c.above.is_some()
        || c.above_boundary.is_some()
        || c.portal.as_deref().is_some_and(|p| p.overlay_target.is_some() || p.meta.is_some() || p.escape_band.is_some() || p.owns_portal)
        || c.span_y_of.is_some()
        || c.scroll_edges != crate::el::ScrollEdges::default()
        || c.wheel_scrolls.is_some()
        || c.stick_bottom_stop.is_some()
        || c.scroll_snap.is_some()
        || c.sticky.is_some()
        || c.growth.is_some()
        || c.glide.is_some()
        || c.material.is_some()
        || c.native_view.is_some()
        || !c.help_icons.is_empty()
        || c.help_cut_target.is_some()
        || c.help_cut_rest != 0
        || c.help_delay.is_some()
        || c.help_anchor.is_some()
        || !c.data.is_empty()
        || c.retained_layer.is_some();
    #[cfg(debug_assertions)]
    let base = base || c.scroll_source.is_some();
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
            ride_bottom: None,
            live: Vec::new(),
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
            scroll_snap: None,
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
            data: Vec::new(),
            retained_layer: None,
            window_drag: meta.window_drag,
            ime_purpose: meta.ime_purpose,
            motion_overflow: meta.motion_overflow,
            hover_within_overflow: meta.hover_within_overflow,
            inset_overflow: None,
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
    (move, $e:expr) => { $e.map(String::into_boxed_str) };
    (clone, $e:expr) => { $e.as_deref().map(Box::<str>::from) };
}

macro_rules! take_portal {
    (move, $e:expr) => { $e.and_then(|p| (*p).into_node()) };
    (clone, $e:expr) => { $e.as_deref().and_then(crate::el::ElPortalCold::to_node) };
}

macro_rules! node_cold_from {
    ($mode:ident, $c:ident, $m:ident, $has_rare:ident) => {{
        let help_side = if $m.mirror { $c.help_side.map(crate::el::mirror_side) } else { $c.help_side };
        let rare = if $has_rare {
            let mut above = take_field!($mode, $c.above);
            if $m.mirror && let Some(a) = &mut above { crate::el::mirror_anchor(a); }
            let mut sticky = take_field!($mode, $c.sticky);
            if $m.mirror_shadows && let Some(st) = &mut sticky {
                crate::el::mirror_shadows(&mut st.shadows);
            }
            let matched = take_field!($mode, $c.matched).map(|id| (id, $c.motion));
            crate::cold::Cold::from_owned(NodeRare {
                custom_role: $m.custom_role,
                input: $m.input,
                trace_name: $c.trace_name,
                trace_namespace: $m.trace_namespace,
                ride_bottom: $c.ride_bottom,
                live: take_field!($mode, $c.live),
                run_layout: None,
                tabular_layout: None,
                live_text_seen: None,
                live_placeholder: None,
                looping: take_field!($mode, $c.looping),
                loop_times: $c.loop_times,
                frame_motion: take_field!($mode, $c.frame_motion),
                opacity_motion: take_field!($mode, $c.opacity_motion),
                lead: $c.lead,
                transition_motion: take_field!($mode, $c.transition_motion),
                transition_opacity_motion: take_field!($mode, $c.transition_opacity_motion),
                enter_in_instant: $c.enter_in_instant,
                matched,
                matched_motion: take_field!($mode, $c.matched_motion),
                above,
                above_boundary: take_field!($mode, $c.above_boundary),
                portal: take_portal!($mode, $c.portal),
                span_y_of: take_field!($mode, $c.span_y_of),
                resolved_anchor: None,
                scroll_edges: $c.scroll_edges,
                wheel_scrolls: take_field!($mode, $c.wheel_scrolls),
                stick_bottom_stop: take_field!($mode, $c.stick_bottom_stop),
                scroll_snap: take_field!($mode, $c.scroll_snap),
                sticky,
                growth: take_field!($mode, $c.growth),
                glide: $c.glide,
                pixel_aspect: $m.pixel_aspect,
                aspect_fit: $m.aspect_fit,
                material: $c.material,
                native_view: take_field!($mode, $c.native_view),
                help_icons: take_field!($mode, $c.help_icons),
                help_cut_target: take_field!($mode, $c.help_cut_target),
                help_cut_rest: $c.help_cut_rest,
                help_delay: $c.help_delay,
                help_anchor: take_field!($mode, $c.help_anchor),
                data: take_field!($mode, $c.data),
                retained_layer: take_field!($mode, $c.retained_layer),
                window_drag: $m.window_drag,
                ime_purpose: $m.ime_purpose,
                motion_overflow: $m.motion_overflow,
                hover_within_overflow: $m.hover_within_overflow,
                inset_overflow: None,
                scroll_chrome: $m.scroll_chrome,
                #[cfg(debug_assertions)]
                scroll_source: $c.scroll_source,
            })
        } else {
            crate::cold::Cold::NONE
        };
        NodeCold {
            rare,
            elided: None,
            label: take_field!($mode, $c.label),
            a11y: take_field!($mode, $c.a11y),
            memo: $m.memo,
            help: take_help!($mode, $c.help),
            focus: $m.focus,
            transition: take_field!($mode, $c.transition),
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
pub(super) fn pack_cold_owned(cold: crate::cold::Cold<crate::el::ElCold>, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    let Some(c_ref) = cold.get() else { return crate::cold::Cold::from_owned(node_cold_meta_only(meta)); };
    let rare = needs_node_rare(c_ref, &meta);
    if !rare && !needs_node_cold_core(c_ref, &meta) { return crate::cold::Cold::default(); }
    let c = cold.into_owned();
    crate::cold::Cold::from_owned(node_cold_from!(move, c, meta, rare))
}

#[cold]
#[inline(never)]
pub(super) fn pack_cold_ref(c: Option<&crate::el::ElCold>, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    let Some(c) = c else { return crate::cold::Cold::from_owned(node_cold_meta_only(meta)); };
    let rare = needs_node_rare(c, &meta);
    if !rare && !needs_node_cold_core(c, &meta) { return crate::cold::Cold::default(); }
    crate::cold::Cold::from_owned(node_cold_from!(clone, c, meta, rare))
}
