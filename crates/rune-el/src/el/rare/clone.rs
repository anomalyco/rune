//! Out-of-line [`Clone`] implementations for [`ElCold`] and [`ElRare`].
//!
//! Keeping these behind `#[inline(never)]` avoids duplicating multi-field clone bodies across
//! downstream codegen units while preserving exact field-by-field copy-on-write semantics.

use super::{ElCold, ElRare};

impl Clone for ElCold {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            rare: self.rare.clone(),
            focus: self.focus.clone(),
            memo: self.memo.clone(),
            input: self.input.clone(),
            a11y: self.a11y.clone(),
            label: self.label.clone(),
            help: self.help.clone(),
            trace_name: self.trace_name,
            trace_namespace: self.trace_namespace,
            time_scale: self.time_scale,
            scroll: self.scroll,
            scroll_axes: self.scroll_axes,
            help_cut: self.help_cut,
            help_open: self.help_open,
            help_side: self.help_side,
            selection_enabled: self.selection_enabled,
            trailing_space_on_double_click: self.trailing_space_on_double_click,
            freeze_while_selected: self.freeze_while_selected,
        }
    }
}

impl Clone for ElRare {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            looping: self.looping.clone(),
            loop_times: self.loop_times,
            transition: self.transition.clone(),
            motion: self.motion,
            ride_bottom: self.ride_bottom,
            role: self.role,
            live: self.live.clone(),
            above: self.above.clone(),
            above_boundary: self.above_boundary.clone(),
            portal: self.portal.clone(),
            span_y_of: self.span_y_of.clone(),
            frame_motion: self.frame_motion.clone(),
            opacity_motion: self.opacity_motion.clone(),
            lead: self.lead,
            animated_changes: self.animated_changes,
            unmirrored: self.unmirrored,
            lang: self.lang,
            text_wrap: self.text_wrap,
            font_synthesis: self.font_synthesis,
            calibrate_baseline: self.calibrate_baseline,
            width_leads: self.width_leads,
            instant_entrances: self.instant_entrances,
            mount_whole: self.mount_whole,
            modal_exempt: self.modal_exempt,
            contents: self.contents,
            option_as_alt: self.option_as_alt,
            ime_purpose: self.ime_purpose,
            private_input: self.private_input,
            window_drag_cold: self.window_drag_cold,
            transition_motion: self.transition_motion.clone(),
            transition_opacity_motion: self.transition_opacity_motion.clone(),
            enter_in_instant: self.enter_in_instant,
            opacity_in_unprompted: self.opacity_in_unprompted,
            matched: self.matched.clone(),
            matched_motion: self.matched_motion.clone(),
            wheel_scrolls: self.wheel_scrolls.clone(),
            stick_bottom_stop: self.stick_bottom_stop.clone(),
            maintain_visible: self.maintain_visible,
            scroll_snap: self.scroll_snap.clone(),
            scroll_physics: self.scroll_physics.clone(),
            key_scroll: self.key_scroll,
            focus_reveal: self.focus_reveal,
            on_path: self.on_path.clone(),
            sticky: self.sticky.clone(),
            scroll_edges: self.scroll_edges,
            growth: self.growth.clone(),
            virtual_estimate: self.virtual_estimate,
            virtual_axis: self.virtual_axis,
            virtual_grid: self.virtual_grid,
            virtual_grid_full_rows: self.virtual_grid_full_rows.clone(),
            virtual_rows: self.virtual_rows.clone(),
            virtual_rows_version: self.virtual_rows_version,
            virtual_rows_prefix_version: self.virtual_rows_prefix_version,
            virtual_rows_append_only: self.virtual_rows_append_only,
            virtual_selection_skip_eager: self.virtual_selection_skip_eager,
            virtual_overscan: self.virtual_overscan,
            virtual_keep_mounted_up_to: self.virtual_keep_mounted_up_to,
            virtual_initial_quiet_prefix: self.virtual_initial_quiet_prefix,
            virtual_fill: self.virtual_fill,
            virtual_row_heights: self.virtual_row_heights.clone(),
            virtual_row_heights_version: self.virtual_row_heights_version,
            virtual_row_estimates: self.virtual_row_estimates.clone(),
            virtual_row_estimates_version: self.virtual_row_estimates_version,
            virtual_row_set_pos: self.virtual_row_set_pos.clone(),
            virtual_row_labels: self.virtual_row_labels.clone(),
            virtual_sticky_headers: self.virtual_sticky_headers.clone(),
            virtual_visible_inset: self.virtual_visible_inset,
            virtual_items: self.virtual_items.clone(),
            retained: self.retained.clone(),
            expanded_memo: self.expanded_memo.clone(),
            memo_identity: self.memo_identity.clone(),
            virtual_flat: self.virtual_flat,
            glide: self.glide,
            help_icons: self.help_icons.clone(),
            help_cut_target: self.help_cut_target.clone(),
            help_cut_rest: self.help_cut_rest,
            help_delay: self.help_delay,
            help_anchor: self.help_anchor.clone(),
            large_content: self.large_content.clone(),
            material: self.material,
            native_view: self.native_view.clone(),
            aspect_fit: self.aspect_fit,
            list_disc: self.list_disc,
            data: self.data.clone(),
            #[cfg(debug_assertions)]
            scroll_source: self.scroll_source,
            #[cfg(debug_assertions)]
            virtual_source: self.virtual_source,
            #[cfg(debug_assertions)]
            virtual_append_source: self.virtual_append_source,
            #[cfg(debug_assertions)]
            virtual_items_source: self.virtual_items_source,
        }
    }
}
