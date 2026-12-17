//! Compact cold node metadata ([`NodeCold`]) and rare boxed tail ([`NodeRare`]).
//!
//! Common per-node metadata (`label`, `help`, `a11y`, `focus`, `elided`, `transition`,
//! `scroll`, `memo`, scales) stays inline inside the compact `NodeCold` box (`<= 160 B` on
//! 64-bit) while rare layout/motion/overlay/native-view/binding fields wait behind
//! `NodeCold::rare: Cold<NodeRare>` so nodes that only set common metadata never pay for the
//! rare tail.

use super::*;

/// Compact per-node cold metadata kept behind `Cold<NodeCold>` so `Node` stays packed at 160
/// bytes and common cold nodes (`label`, `help`, `a11y`, `focus`, `elided`, `transition`,
/// `scroll`, `memo`) fit within `<= 160` bytes on 64-bit without allocating [`NodeRare`].
#[derive(Clone)]
pub(crate) struct NodeCold {
    /// Rarely set bindings, overlays, portals, native views, and motion/scroll/help extras.
    pub(crate) rare: crate::cold::Cold<NodeRare>,
    /// Where `text_layout` cut the text for `El::truncate` and its kin.
    pub(crate) elided: Option<Elision>,
    pub label: Option<std::borrow::Cow<'static, str>>,
    pub(crate) a11y: crate::el::A11y,
    /// Public `memo` / `region` `(path, version)` identity stamped on a memo root node.
    pub(in crate::runtime) memo: Option<(Rc<str>, u64)>,
    /// `El::help`.
    pub(crate) help: Option<Box<str>>,
    pub(crate) focus: crate::cold::Cold<crate::el::FocusSpec>,
    pub(in crate::runtime) transition: Option<Box<Transition>>,
    /// `El::scale`: a factor on the element's own scale, springing on `P_SCALE`.
    pub(in crate::runtime) static_scale: f32,
    /// `El::time_scale`: this element's own factor; the scene multiplies ancestors' in.
    pub(in crate::runtime) time_scale: f32,
    pub(crate) scroll: Option<ScrollSpec>,
    pub(crate) scroll_axes: crate::el::ScrollAxes,
    /// `El::help_when_truncated`.
    pub(crate) help_cut: bool,
    /// `El::help_open`.
    pub(in crate::runtime) help_open: bool,
    /// `El::help_side`.
    pub(in crate::runtime) help_side: Option<crate::Side>,
    /// `El::trailing_space_on_double_click`.
    pub(in crate::runtime) trailing_space_on_double_click: Option<bool>,
}

impl std::ops::Deref for NodeCold {
    type Target = NodeRare;

    #[inline(always)]
    fn deref(&self) -> &NodeRare {
        &self.rare
    }
}

impl NodeCold {
    /// Allocates (or clones if shared) the boxed [`NodeRare`] tail for mutation.
    ///
    /// `NodeCold` intentionally omits `DerefMut` so clearing or inspecting rare fields on a
    /// mutable `&mut NodeCold` cannot accidentally allocate `NodeRare`.
    #[inline]
    pub(in crate::runtime) fn rare_mut(&mut self) -> &mut NodeRare {
        &mut self.rare
    }
}

/// Rarely set per-node bindings, motion overrides, overlays, portals, scroll extras, native
/// views, materials, and debug metadata, allocated behind `NodeCold::rare` only when populated.
#[derive(Clone)]
pub(crate) struct NodeRare {
    /// Non-canonical role name read when `Node::role_tag == RoleTag::CUSTOM`.
    pub(in crate::runtime) custom_role: Option<&'static str>,
    pub(crate) input: Option<Box<InputSpec>>,
    pub trace_name: Option<&'static str>,
    pub trace_namespace: Option<(&'static str, &'static str)>,
    pub(in crate::runtime) ride_bottom: Option<crate::el::RowBottom>,
    pub(in crate::runtime) live: Vec<crate::live::Bound>,
    /// Bitmask of `live_w_frac` / `live_h_frac` tracks kept readable after `retire_removed_nodes`
    /// clears `live` on an exiting node (`Self::RETIRED_W_FRAC` / `Self::RETIRED_H_FRAC`).
    pub(in crate::runtime) retired_size_frac: u8,
    /// The run a cell measures and draws from (see `El::advance_in`).
    pub(in crate::runtime) run_layout: Option<Rc<crate::text::RunLayout>>,
    /// Verified tabular-digit glyph substitution for a single-line `LiveText` node.
    pub(in crate::runtime) tabular_layout: Option<Rc<crate::text::TabularGlyphs>>,
    pub(in crate::runtime) live_text_seen: Option<u128>,
    /// Authored placeholder preserved once `LiveText` overwrites `TextSpec::content`, so layout
    /// re-measures keep the reserved placeholder size.
    pub(in crate::runtime) live_placeholder: Option<Box<LivePlaceholder>>,
    pub(in crate::runtime) looping: Option<Box<rune_motion::LoopSpec>>,
    pub(in crate::runtime) loop_times: Option<u32>,
    pub(in crate::runtime) frame_motion: Option<Box<rune_motion::Anim>>,
    pub(in crate::runtime) opacity_motion: Option<Box<rune_motion::Anim>>,
    pub(in crate::runtime) lead: Option<(Spring, Spring)>,
    pub(in crate::runtime) transition_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    pub(in crate::runtime) transition_opacity_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    pub(in crate::runtime) enter_in_instant: bool,
    /// `El::mount_whole`: mount this subtree whole on its mounting commit only.
    pub(in crate::runtime) mount_whole: bool,
    /// `El::matched` id, with the element's own (not inherited) layout spring.
    pub(in crate::runtime) matched: Option<(Rc<str>, Option<Spring>)>,
    pub(in crate::runtime) matched_motion: Option<Box<rune_motion::Anim>>,
    pub(in crate::runtime) above: Option<crate::el::Anchor>,
    pub(in crate::runtime) above_boundary: Option<String>,
    pub(crate) portal: Option<Box<crate::el::NodePortalCold>>,
    pub(in crate::runtime) span_y_of: Option<Rc<str>>,
    pub(in crate::runtime) resolved_anchor: Option<(crate::Side, crate::Align)>,
    pub(in crate::runtime) scroll_edges: crate::el::ScrollEdges,
    /// `El::wheel_scrolls`: the viewport a wheel over this node scrolls, in place of what it
    /// starts on.
    pub(in crate::runtime) wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard that detaches `stick_bottom`
    /// before clamping to the bottom pushes `target_key` above `viewport.top + top_offset`.
    pub(in crate::runtime) stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// Cold CSS Scroll Snap viewport and/or item spec (`El::scroll_snap_*`, `scroll_padding*`).
    pub(in crate::runtime) scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::sticky_top`, `El::sticky_bottom` and `El::stuck_shadow`.
    pub(in crate::runtime) sticky: Option<Box<crate::el::Sticky>>,
    pub(in crate::runtime) growth: Option<Box<GrowthSpec>>,
    pub(in crate::runtime) glide: Option<crate::growth::FoldGlide>,
    /// The image ratio this picture's layout took, when it sizes one side from its pixels.
    pub(in crate::runtime) pixel_aspect: Option<f32>,
    /// `El::aspect_fit`: the ratio and the element's own style, which the fitted size replaces.
    pub(in crate::runtime) aspect_fit: Option<Box<(f32, CompactStyle)>>,
    pub(in crate::runtime) material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    pub(crate) native_view: Option<rune_el::el::HostedNativeView>,
    /// Per-keycap icons for `El::help_keys`.
    pub(crate) help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// Relative descendant key path whose visible text node gates `help_cut`.
    pub(crate) help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows kept visible when untruncated (`0` = none).
    pub(crate) help_cut_rest: usize,
    /// `El::help_delay`.
    pub(in crate::runtime) help_delay: Option<f64>,
    /// `El::help_anchor`.
    pub(in crate::runtime) help_anchor: Option<String>,
    /// `El::large_content`.
    pub(crate) large_content: Option<Box<crate::el::LargeContentSpec>>,
    /// `El::data`.
    pub(in crate::runtime) data: Vec<crate::el::data::ElData>,
    /// Opt-in Phase 1 independently presented retained 2D layer spec (`El::retained_layer`).
    pub(crate) retained_layer: Option<Box<crate::present::RetainedLayerSpec>>,
    /// `El::window_drag` / `El::no_window_drag` / `El::window_resize` region mode.
    pub(in crate::runtime) window_drag: crate::el::WindowDrag,
    /// `El::ime_purpose` content purpose hint (default `ImePurpose::Normal`).
    pub(in crate::runtime) ime_purpose: crate::ImePurpose,
    /// Overflow layout spring when `Node::motion_idx == NodeTables::OVERFLOW`.
    pub(in crate::runtime) motion_overflow: Option<Spring>,
    /// Overflow `hover_motion_within` pair when `Node::hover_within_idx == NodeTables::OVERFLOW`.
    pub(in crate::runtime) hover_within_overflow: Option<Box<(Anim, Anim)>>,
    /// Overflow inset when `Node::inset_idx == NodeTables::OVERFLOW`.
    pub(in crate::runtime) inset_overflow: Option<[f32; 4]>,
    /// Overflow language when `Node::lang_idx == NodeTables::OVERFLOW`.
    pub(in crate::runtime) lang_overflow: Option<crate::text::Language>,
    /// Declarative native scroll-chrome driver registered via `PathBind::native_scroll_chrome`.
    pub(crate) scroll_chrome: Option<Rc<dyn crate::present::ScrollChromeDriver>>,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) scroll_source: Option<&'static std::panic::Location<'static>>,
}

impl crate::cold::Empty for NodeCold {
    const EMPTY: &'static Self = &NodeCold {
        rare: crate::cold::Cold::NONE,
        elided: None,
        label: None,
        a11y: crate::el::A11y::EMPTY,
        memo: None,
        help: None,
        focus: crate::cold::Cold::NONE,
        transition: None,
        static_scale: 1.0,
        time_scale: 1.0,
        scroll: None,
        scroll_axes: crate::el::ScrollAxes::Y,
        help_cut: false,
        help_open: false,
        help_side: None,
        trailing_space_on_double_click: None,
    };
}

impl crate::cold::Empty for NodeRare {
    const EMPTY: &'static Self = &NodeRare {
        custom_role: None,
        input: None,
        trace_name: None,
        trace_namespace: None,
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
        mount_whole: false,
        matched: None,
        matched_motion: None,
        above: None,
        above_boundary: None,
        portal: None,
        span_y_of: None,
        resolved_anchor: None,
        scroll_edges: crate::el::ScrollEdges {
            fade: 0.0,
            fade_style: crate::el::FadeStyle::SMOOTH,
            margin: 0.0,
            anchor: 0,
            no_anchor: false,
            resize_proportion: false,
            x_wheel: false,
            drag_auto_scroll: None,
            overscroll_x: crate::el::OverscrollBehavior::Auto,
            overscroll_y: crate::el::OverscrollBehavior::Auto,
            keyboard_dismiss: crate::el::KeyboardDismissMode::None,
            always_bounce: 0,
        },
        wheel_scrolls: None,
        stick_bottom_stop: None,
        scroll_snap: None,
        sticky: None,
        growth: None,
        glide: None,
        pixel_aspect: None,
        aspect_fit: None,
        material: None,
        native_view: None,
        help_icons: Vec::new(),
        help_cut_target: None,
        help_cut_rest: 0,
        help_delay: None,
        help_anchor: None,
        large_content: None,
        data: Vec::new(),
        retained_layer: None,
        window_drag: crate::el::WindowDrag::None,
        ime_purpose: crate::ImePurpose::Normal,
        motion_overflow: None,
        hover_within_overflow: None,
        inset_overflow: None,
        lang_overflow: None,
        scroll_chrome: None,
        #[cfg(debug_assertions)]
        scroll_source: None,
    };
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { size_of::<T>() } else { 0 }
}

#[inline]
fn cow_owned_bytes(c: Option<&std::borrow::Cow<'_, str>>) -> usize {
    match c {
        Some(std::borrow::Cow::Owned(s)) => s.capacity(),
        _ => 0,
    }
}

impl NodeCold {
    /// Retained heap bytes owned by this `NodeCold` box (including its `Rc` header) and any
    /// attached `NodeRare`, `A11yMore`, `FocusSpec`, and owned string/box fields. Strictly
    /// read-only: never allocates `Cold` tails, and inserts into `seen` only when `strong_count() > 1`.
    pub(in crate::runtime) fn retained_bytes(&self, seen: &mut HashSet<usize>, memo_active: bool) -> usize {
        let rc_hdr = 2 * size_of::<usize>();
        let mut bytes = rc_hdr
            .saturating_add(size_of::<Self>())
            .saturating_add(cow_owned_bytes(self.label.as_ref()))
            .saturating_add(self.help.as_deref().map_or(0, str::len))
            .saturating_add(opt_box_bytes(&self.transition));
        if let Some(m) = self.a11y.more.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(m))
                .saturating_add(cow_owned_bytes(m.description.as_ref()))
                .saturating_add(cow_owned_bytes(m.role_description.as_ref()))
                .saturating_add(cow_owned_bytes(m.labelled_by.as_ref()))
                .saturating_add(cow_owned_bytes(m.described_by.as_ref()))
                .saturating_add(m.value.as_ref().map_or(0, String::capacity))
                .saturating_add(m.shortcut.as_ref().map_or(0, String::capacity))
                .saturating_add(m.active.as_ref().map_or(0, String::capacity))
                .saturating_add(m.href.as_ref().map_or(0, String::capacity))
                .saturating_add(m.controls.as_deref().map_or(0, str::len))
                .saturating_add(m.owns.as_deref().map_or(0, str::len))
                .saturating_add(m.test_id.as_deref().map_or(0, str::len))
                .saturating_add(
                    m.settle_announce
                        .as_deref()
                        .map_or(0, |a| size_of_val(a).saturating_add(a.text.capacity())),
                );
        }
        if let Some(f) = self.focus.get()
            && (self.focus.strong_count() == 1
                || (!memo_active && seen.insert(std::ptr::from_ref(f).addr())))
        {
            bytes = bytes
                .saturating_add(rc_hdr)
                .saturating_add(size_of_val(f))
                .saturating_add(vec_cap_bytes(&f.ring_except))
                .saturating_add(f.return_to.as_ref().map_or(0, String::capacity));
        }
        if let Some(r) = self.rare.get()
            && (self.rare.strong_count() == 1 || seen.insert(std::ptr::from_ref(r).addr()))
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(r.retained_bytes(seen));
        }
        bytes
    }
}

impl NodeRare {
    /// Bit in `retired_size_frac` marking a retained `P_W_FRAC` track on an exiting node.
    pub(in crate::runtime) const RETIRED_W_FRAC: u8 = 1 << 0;
    /// Bit in `retired_size_frac` marking a retained `P_H_FRAC` track on an exiting node.
    pub(in crate::runtime) const RETIRED_H_FRAC: u8 = 1 << 1;

    /// Retained heap bytes owned by this `NodeRare` box (excluding the enclosing `Rc` header).
    pub(in crate::runtime) fn retained_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let mut bytes = size_of::<Self>()
            .saturating_add(vec_cap_bytes(&self.live))
            .saturating_add(opt_box_bytes(&self.looping))
            .saturating_add(opt_box_bytes(&self.frame_motion))
            .saturating_add(opt_box_bytes(&self.opacity_motion))
            .saturating_add(opt_box_bytes(&self.transition_motion))
            .saturating_add(opt_box_bytes(&self.transition_opacity_motion))
            .saturating_add(opt_box_bytes(&self.matched_motion))
            .saturating_add(self.above_boundary.as_ref().map_or(0, String::capacity))
            .saturating_add(opt_box_bytes(&self.portal))
            .saturating_add(self.wheel_scrolls.as_deref().map_or(0, str::len))
            .saturating_add(opt_box_bytes(&self.scroll_snap))
            .saturating_add(opt_box_bytes(&self.sticky))
            .saturating_add(opt_box_bytes(&self.growth))
            .saturating_add(opt_box_bytes(&self.aspect_fit))
            .saturating_add(vec_cap_bytes(&self.help_icons))
            .saturating_add(self.help_cut_target.as_ref().map_or(0, String::capacity))
            .saturating_add(self.help_anchor.as_ref().map_or(0, String::capacity))
            .saturating_add(self.large_content.as_deref().map_or(0, crate::el::LargeContentSpec::heap_bytes))
            .saturating_add(vec_cap_bytes(&self.data))
            .saturating_add(opt_box_bytes(&self.retained_layer))
            .saturating_add(opt_box_bytes(&self.hover_within_overflow));
        if let Some(lp) = self.live_placeholder.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(lp))
                .saturating_add(lp.content.capacity())
                .saturating_add(vec_cap_bytes(&lp.inline_boxes));
        }
        if let Some(inp) = self.input.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(inp))
                .saturating_add(inp.edit.text.capacity())
                .saturating_add(inp.placeholder.capacity())
                .saturating_add(inp.decorations.retained_bytes(seen))
                .saturating_add(vec_cap_bytes(&inp.decoration_strikes))
                .saturating_add(vec_cap_bytes(&inp.decoration_double_strikes))
                .saturating_add(vec_cap_bytes(&inp.decoration_double_underlines))
                .saturating_add(vec_cap_bytes(&inp.decoration_overlines))
                .saturating_add(vec_cap_bytes(&inp.decoration_lines))
                .saturating_add(vec_cap_bytes(&inp.highlights))
                .saturating_add(vec_cap_bytes(&inp.line_fills))
                .saturating_add(vec_cap_bytes(&inp.line_widgets))
                .saturating_add(vec_cap_bytes(&inp.line_layouts))
                .saturating_add(vec_cap_bytes(&inp.no_wrap_ranges))
                .saturating_add(vec_cap_bytes(&inp.span_styles))
                .saturating_add(inp.span_styles.iter().map(crate::text::SpanStyle::heap_bytes).sum::<usize>())
                .saturating_add(vec_cap_bytes(&inp.spellcheck_skip))
                .saturating_add(inp.concealed_override.as_ref().map_or(0, vec_cap_bytes))
                .saturating_add(inp.replacements_override.as_ref().map_or(0, |v| {
                    vec_cap_bytes(v).saturating_add(v.iter().map(|(_, s)| s.capacity()).sum::<usize>())
                }));
        }
        bytes
    }
}

// Keep `NodeCold` compact so common cold nodes (`label`, `help`, `a11y`, `focus`, `elided`,
// `transition`, `scroll`, `memo`) never pay for the rare tail.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NodeCold>() <= 160);
