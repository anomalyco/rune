//! Semantic comparison and first-differing field details for [`ElCold`] and [`ElRare`].

use crate::cold::Cold;
use crate::el::{ElCold, ElRare};

use super::{field_opt_changed, field_opt_dbg, opt_box_eq};

macro_rules! cmp_opt_presence {
    ($a:expr, $b:expr, $name:literal) => {
        if $a.is_some() != $b.is_some() {
            return Some(field_opt_changed($name, $a.is_some(), $b.is_some()));
        }
    };
}

pub(super) fn diff_el_cold_other(a: &ElCold, b: &ElCold, is_secure: bool) -> Option<String> {
    let ElCold {
        rare,
        focus: _,
        memo: _,
        input: _,
        a11y: _,
        label: _,
        help: _,
        trace_name,
        trace_namespace,
        time_scale,
        scroll,
        scroll_axes,
        help_cut: _,
        help_open: _,
        help_side: _,
        selection_enabled,
        trailing_space_on_double_click,
        freeze_while_selected,
    } = b;
    cmp_opt_str!(a.trace_name, trace_name, "trace_name", is_secure);
    cmp_opt_eq!(a.trace_namespace, trace_namespace, "trace_namespace", is_secure);
    cmp_opt_eq!(a.scroll, scroll, "scroll");
    cmp_eq!(a.scroll_axes, scroll_axes, "scroll_axes");
    cmp_f32!(a.time_scale, time_scale, "time_scale");
    cmp_opt_eq!(a.selection_enabled, selection_enabled, "selection_enabled");
    cmp_opt_eq!(
        a.trailing_space_on_double_click,
        trailing_space_on_double_click,
        "trailing_space_on_double_click"
    );
    cmp_opt_eq!(a.freeze_while_selected, freeze_while_selected, "freeze_while_selected");
    if Cold::ptr_eq(&a.rare, rare) {
        None
    } else {
        diff_el_rare_other(&a.rare, rare, is_secure)
    }
}

fn diff_el_rare_other(a: &ElRare, b: &ElRare, is_secure: bool) -> Option<String> {
    let ElRare {
        looping,
        loop_times,
        transition,
        motion,
        ride_bottom,
        role: _,
        live: _,
        above,
        above_boundary,
        portal: _,
        span_y_of,
        frame_motion,
        opacity_motion,
        lead,
        animated_changes,
        unmirrored,
        lang,
        text_wrap,
        font_synthesis,
        calibrate_baseline,
        width_leads,
        instant_entrances,
        mount_whole,
        modal_exempt,
        contents,
        option_as_alt,
        ime_purpose,
        private_input,
        window_drag_cold,
        transition_motion,
        transition_opacity_motion,
        enter_in_instant,
        opacity_in_unprompted,
        matched,
        matched_motion,
        sticky,
        scroll_edges,
        growth,
        virtual_estimate,
        virtual_axis,
        virtual_grid,
        virtual_grid_full_rows,
        virtual_rows,
        virtual_rows_version,
        virtual_rows_prefix_version,
        virtual_rows_append_only,
        virtual_selection_skip_eager,
        virtual_overscan,
        virtual_keep_mounted_up_to,
        virtual_initial_quiet_prefix,
        virtual_fill,
        virtual_row_heights,
        virtual_row_heights_version,
        virtual_row_estimates,
        virtual_row_estimates_version,
        virtual_row_set_pos,
        virtual_row_labels,
        virtual_sticky_headers,
        virtual_visible_inset,
        virtual_items,
        retained,
        glide,
        help_icons: _,
        help_cut_target: _,
        help_cut_rest: _,
        help_delay: _,
        help_anchor: _,
        large_content,
        material,
        native_view,
        aspect_fit,
        list_disc,
        wheel_scrolls,
        stick_bottom_stop,
        maintain_visible,
        scroll_snap,
        scroll_physics,
        key_scroll,
        focus_reveal,
        on_path,
        data,
        expanded_memo: _,
        memo_identity: _,
        virtual_flat: _,
        scroll_source: _,
        virtual_source: _,
        virtual_append_source: _,
        virtual_items_source: _,
    } = b;
    cmp_opt_box!(a.looping, looping, "looping");
    cmp_opt_eq!(a.loop_times, loop_times, "loop_times");
    cmp_opt_box!(a.transition, transition, "transition");
    cmp_opt_eq!(a.motion, motion, "motion");
    if a.ride_bottom != *ride_bottom {
        return Some(field_opt_changed(
            "ride_bottom",
            a.ride_bottom.is_some(),
            ride_bottom.is_some(),
        ));
    }
    cmp_opt_eq!(a.above, above, "above", is_secure);
    cmp_opt_str!(a.above_boundary, above_boundary, "above_boundary", is_secure);
    cmp_opt_str!(a.span_y_of, span_y_of, "span_y_of", is_secure);
    cmp_opt_box!(a.frame_motion, frame_motion, "frame_motion");
    cmp_opt_box!(a.opacity_motion, opacity_motion, "opacity_motion");
    cmp_opt_eq!(a.lead, lead, "lead");
    cmp_eq!(a.animated_changes, animated_changes, "animated_changes");
    cmp_eq!(a.unmirrored, unmirrored, "unmirrored");
    cmp_opt_eq!(a.lang, lang, "lang", is_secure);
    cmp_opt_eq!(a.text_wrap, text_wrap, "text_wrap");
    cmp_opt_eq!(a.font_synthesis, font_synthesis, "font_synthesis");
    cmp_opt_eq!(a.calibrate_baseline, calibrate_baseline, "calibrate_baseline");
    cmp_eq!(a.width_leads, width_leads, "width_leads");
    cmp_eq!(a.instant_entrances, instant_entrances, "instant_entrances");
    cmp_eq!(a.mount_whole, mount_whole, "mount_whole");
    cmp_eq!(a.modal_exempt, modal_exempt, "modal_exempt");
    cmp_eq!(a.contents, contents, "contents");
    cmp_eq!(a.option_as_alt, option_as_alt, "option_as_alt");
    cmp_eq!(a.ime_purpose, ime_purpose, "ime_purpose");
    cmp_eq!(a.private_input, private_input, "private_input");
    cmp_eq!(a.window_drag_cold, window_drag_cold, "window_drag_cold");
    cmp_opt_box!(a.transition_motion, transition_motion, "transition_motion");
    cmp_opt_box!(
        a.transition_opacity_motion,
        transition_opacity_motion,
        "transition_opacity_motion"
    );
    cmp_eq!(a.enter_in_instant, enter_in_instant, "enter_in_instant");
    cmp_eq!(a.opacity_in_unprompted, opacity_in_unprompted, "opacity_in_unprompted");
    cmp_opt_str!(a.matched, matched, "matched", is_secure);
    cmp_opt_box!(a.matched_motion, matched_motion, "matched_motion");
    cmp_opt_box!(a.sticky, sticky, "sticky");
    cmp_eq!(a.scroll_edges, scroll_edges, "scroll_edges");
    cmp_opt_box!(a.growth, growth, "growth");
    cmp_opt_f32!(a.virtual_estimate, virtual_estimate, "virtual_estimate");
    cmp_opt_eq!(a.virtual_axis, virtual_axis, "virtual_axis");
    cmp_opt_eq!(a.virtual_grid, virtual_grid, "virtual_grid");
    cmp_opt_eq!(a.virtual_grid_full_rows, virtual_grid_full_rows, "virtual_grid_full_rows");
    cmp_opt_eq!(a.virtual_rows_version, virtual_rows_version, "virtual_rows_version");
    cmp_opt_eq!(
        a.virtual_rows_prefix_version,
        virtual_rows_prefix_version,
        "virtual_rows_prefix_version"
    );
    cmp_opt_eq!(
        a.virtual_rows.as_ref().and_then(|r| r.evicted),
        &virtual_rows.as_ref().and_then(|r| r.evicted),
        "virtual_rows_evicted"
    );
    cmp_eq!(
        a.virtual_rows.as_ref().and_then(|r| r.plain_text.as_ref()).map(|p| (p.child_path, p.leaf_key)),
        &virtual_rows.as_ref().and_then(|r| r.plain_text.as_ref()).map(|p| (p.child_path, p.leaf_key)),
        "virtual_rows_plain_text"
    );
    cmp_eq!(a.virtual_rows_append_only, virtual_rows_append_only, "virtual_rows_append_only");
    cmp_eq!(
        a.virtual_selection_skip_eager,
        virtual_selection_skip_eager,
        "virtual_selection_skip_eager"
    );
    cmp_opt_eq!(a.virtual_overscan, virtual_overscan, "virtual_overscan");
    cmp_eq!(
        a.virtual_keep_mounted_up_to,
        virtual_keep_mounted_up_to,
        "virtual_keep_mounted_up_to"
    );
    cmp_eq!(a.virtual_initial_quiet_prefix, virtual_initial_quiet_prefix, "virtual_initial_quiet_prefix");
    cmp_eq!(a.virtual_fill, virtual_fill, "virtual_fill");
    cmp_opt_presence!(a.virtual_row_heights, virtual_row_heights, "virtual_row_heights");
    cmp_opt_eq!(
        a.virtual_row_heights_version,
        virtual_row_heights_version,
        "virtual_row_heights_version"
    );
    cmp_opt_presence!(a.virtual_row_estimates, virtual_row_estimates, "virtual_row_estimates");
    cmp_opt_eq!(
        a.virtual_row_estimates_version,
        virtual_row_estimates_version,
        "virtual_row_estimates_version"
    );
    cmp_opt_presence!(a.virtual_row_set_pos, virtual_row_set_pos, "virtual_row_set_pos");
    cmp_opt_presence!(a.virtual_row_labels, virtual_row_labels, "virtual_row_labels");
    cmp_opt_eq!(a.virtual_sticky_headers, virtual_sticky_headers, "virtual_sticky_headers");
    cmp_opt_eq!(a.virtual_visible_inset, virtual_visible_inset, "virtual_visible_inset");
    cmp_opt_presence!(a.virtual_items, virtual_items, "virtual_items");
    cmp_opt_presence!(a.retained, retained, "retained");
    cmp_opt_eq!(a.glide, glide, "glide");
    if !opt_box_eq(&a.large_content, large_content) {
        return Some(if is_secure {
            "large_content [redacted] -> [redacted]".to_owned()
        } else {
            field_opt_dbg("large_content", &a.large_content, large_content)
        });
    }
    cmp_opt_eq!(a.material, material, "material");
    if a.native_view != *native_view {
        return Some(field_opt_changed(
            "native_view",
            a.native_view.is_some(),
            native_view.is_some(),
        ));
    }
    cmp_f32!(a.aspect_fit, aspect_fit, "aspect_fit");
    cmp_opt_eq!(a.list_disc, list_disc, "list_disc");
    cmp_opt_str!(a.wheel_scrolls, wheel_scrolls, "wheel_scrolls", is_secure);
    cmp_opt_eq!(a.stick_bottom_stop, stick_bottom_stop, "stick_bottom_stop", is_secure);
    cmp_opt_eq!(a.maintain_visible, maintain_visible, "maintain_visible");
    cmp_opt_box!(a.scroll_snap, scroll_snap, "scroll_snap");
    cmp_opt_presence!(a.scroll_physics, scroll_physics, "scroll_physics");
    cmp_opt_eq!(a.key_scroll, key_scroll, "key_scroll");
    cmp_opt_eq!(a.focus_reveal, focus_reveal, "focus_reveal");
    cmp_opt_presence!(a.on_path, on_path, "on_path");
    if !crate::el::data::same_internal_el_data(&a.data, data) {
        return Some("data changed".to_owned());
    }
    None
}
