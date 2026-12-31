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
#[doc(hidden)] pub struct NodeCold {
    /// Rarely set bindings, overlays, portals, native views, and motion/scroll/help extras.
    #[doc(hidden)] pub rare: crate::cold::Cold<NodeRare>,
    /// Where `text_layout` cut the text for `El::truncate` and its kin.
    #[doc(hidden)] pub elided: Option<Elision>,
    pub label: Option<std::borrow::Cow<'static, str>>,
    #[doc(hidden)] pub a11y: crate::el::A11y,
    /// Public `memo` / `region` `(path, version)` identity stamped on a memo root node.
    #[doc(hidden)] pub memo: Option<(Rc<str>, u64)>,
    /// `El::help`.
    #[doc(hidden)] pub help: Option<Box<str>>,
    #[doc(hidden)] pub focus: crate::cold::Cold<crate::el::FocusSpec>,
    /// Non-preset `El::transition` (zero-argument presets live inline in `Node::layout_flags`).
    #[doc(hidden)] pub transition: Option<Box<Transition>>,
    /// `El::scale`: a factor on the element's own scale, springing on `P_SCALE`.
    #[doc(hidden)] pub static_scale: f32,
    /// `El::time_scale`: this element's own factor; the scene multiplies ancestors' in.
    #[doc(hidden)] pub time_scale: f32,
    #[doc(hidden)] pub scroll: Option<ScrollSpec>,
    #[doc(hidden)] pub scroll_axes: crate::el::ScrollAxes,
    /// `El::help_when_truncated`.
    #[doc(hidden)] pub help_cut: bool,
    /// `El::help_open`.
    #[doc(hidden)] pub help_open: bool,
    /// `El::help_side`.
    #[doc(hidden)] pub help_side: Option<crate::Side>,
    /// `El::trailing_space_on_double_click`.
    #[doc(hidden)] pub trailing_space_on_double_click: Option<bool>,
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
    #[doc(hidden)] pub fn rare_mut(&mut self) -> &mut NodeRare {
        &mut self.rare
    }

    #[inline]
    fn is_secure(&self) -> bool {
        self.a11y.secure
            || self
                .rare
                .get()
                .and_then(|r| r.input.as_deref())
                .is_some_and(|i| i.secure || i.edit.is_secure())
    }
}

/// Rarely set per-node bindings, motion overrides, overlays, portals, scroll extras, native
/// views, materials, and debug metadata, allocated behind `NodeCold::rare` only when populated.
#[derive(Clone)]
#[doc(hidden)] pub struct NodeRare {
    /// Non-canonical role name read when `Node::role_tag == RoleTag::CUSTOM`.
    #[doc(hidden)] pub custom_role: Option<&'static str>,
    #[doc(hidden)] pub input: Option<Box<InputSpec>>,
    pub trace_name: Option<&'static str>,
    pub trace_namespace: Option<(&'static str, &'static str)>,
    #[doc(hidden)] pub text_wrap: Option<crate::text::TextWrap>,
    #[doc(hidden)] pub ride_bottom: Option<crate::el::RowBottom>,
    #[doc(hidden)] pub live: Vec<crate::live::Bound>,
    /// Bitmask of `live_w_frac` / `live_h_frac` tracks kept readable after `retire_removed_nodes`
    /// clears `live` on an exiting node (`Self::RETIRED_W_FRAC` / `Self::RETIRED_H_FRAC`).
    #[doc(hidden)] pub retired_size_frac: u8,
    /// The run a cell measures and draws from (see `El::advance_in`).
    #[doc(hidden)] pub run_layout: Option<Rc<crate::text::RunLayout>>,
    /// Verified tabular-digit glyph substitution for a single-line `LiveText` node.
    #[doc(hidden)] pub tabular_layout: Option<Rc<crate::text::TabularGlyphs>>,
    #[doc(hidden)] pub live_text_seen: Option<u128>,
    /// Authored placeholder preserved once `LiveText` overwrites `TextSpec::content`, so layout
    /// re-measures keep the reserved placeholder size.
    #[doc(hidden)] pub live_placeholder: Option<Box<LivePlaceholder>>,
    #[doc(hidden)] pub looping: Option<Box<rune_motion::LoopSpec>>,
    #[doc(hidden)] pub loop_times: Option<u32>,
    #[doc(hidden)] pub frame_motion: Option<Box<rune_motion::Anim>>,
    #[doc(hidden)] pub opacity_motion: Option<Box<rune_motion::Anim>>,
    #[doc(hidden)] pub lead: Option<(Spring, Spring)>,
    #[doc(hidden)] pub transition_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    #[doc(hidden)] pub transition_opacity_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    #[doc(hidden)] pub enter_in_instant: bool,
    /// `El::opacity_in_unprompted`: animate `opacity_motion` in a `Commit::Unprompted` commit.
    #[doc(hidden)] pub opacity_in_unprompted: bool,
    /// `El::mount_whole`: mount this subtree whole on its mounting commit only.
    #[doc(hidden)] pub mount_whole: bool,
    /// `El::modal_exempt`: keep this subtree live outside active modal isolation.
    #[doc(hidden)] pub modal_exempt: bool,
    /// `El::contents`: drop this element's own layout box (CSS `display: contents`).
    #[doc(hidden)] pub contents: bool,
    /// `El::matched` id, with the element's own (not inherited) layout spring.
    #[doc(hidden)] pub matched: Option<(Rc<str>, Option<Spring>)>,
    #[doc(hidden)] pub matched_motion: Option<Box<rune_motion::Anim>>,
    #[doc(hidden)] pub above: Option<crate::el::Anchor>,
    #[doc(hidden)] pub above_boundary: Option<String>,
    #[doc(hidden)] pub portal: Option<Box<crate::el::NodePortalCold>>,
    #[doc(hidden)] pub span_y_of: Option<Rc<str>>,
    #[doc(hidden)] pub resolved_anchor: Option<(crate::Side, crate::Align)>,
    #[doc(hidden)] pub scroll_edges: crate::el::ScrollEdges,
    /// `El::wheel_scrolls`: the viewport a wheel over this node scrolls, in place of what it
    /// starts on.
    #[doc(hidden)] pub wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard that detaches `stick_bottom`
    /// before clamping to the bottom pushes `target_key` above `viewport.top + top_offset`.
    #[doc(hidden)] pub stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// `El::maintain_visible_content_position` configuration.
    #[doc(hidden)] pub maintain_visible: Option<crate::el::MaintainVisibleContentPosition>,
    /// Cold CSS Scroll Snap viewport and/or item spec (`El::scroll_snap_*`, `scroll_padding*`).
    #[doc(hidden)] pub scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::scroll_physics`: per-viewport touch and phased-trackpad physics override.
    #[doc(hidden)] pub scroll_physics: Option<crate::el::SharedScrollPhysics>,
    /// `El::key_scroll`: per-viewport keyboard scrolling and `Tx::scroll_page` override.
    #[doc(hidden)] pub key_scroll: Option<crate::el::KeyScroll>,
    /// `El::focus_reveal`: per-viewport focus-reveal scrolling override.
    #[doc(hidden)] pub focus_reveal: Option<crate::el::FocusReveal>,
    /// `El::sticky_top`, `El::sticky_bottom` and `El::stuck_shadow`.
    #[doc(hidden)] pub sticky: Option<Box<crate::el::Sticky>>,
    #[doc(hidden)] pub growth: Option<Box<GrowthSpec>>,
    #[doc(hidden)] pub glide: Option<crate::growth::FoldGlide>,
    /// The image ratio this picture's layout took, when it sizes one side from its pixels.
    #[doc(hidden)] pub pixel_aspect: Option<f32>,
    /// `El::aspect_fit`: the ratio and the element's own style, which the fitted size replaces.
    #[doc(hidden)] pub aspect_fit: Option<Box<(f32, CompactStyle)>>,
    #[doc(hidden)] pub material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    #[doc(hidden)] pub native_view: Option<rune_el::el::HostedNativeView>,
    /// Per-keycap icons for `El::help_keys`.
    #[doc(hidden)] pub help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// Relative descendant key path whose visible text node gates `help_cut`.
    #[doc(hidden)] pub help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows kept visible when untruncated (`0` = none).
    #[doc(hidden)] pub help_cut_rest: usize,
    /// `El::help_delay`.
    #[doc(hidden)] pub help_delay: Option<f64>,
    /// `El::help_anchor`.
    #[doc(hidden)] pub help_anchor: Option<String>,
    /// `El::large_content`.
    #[doc(hidden)] pub large_content: Option<Box<crate::el::LargeContentSpec>>,
    /// `El::data`.
    #[doc(hidden)] pub data: Vec<crate::el::data::ElData>,
    /// `El::window_drag` / `El::no_window_drag` / `El::window_resize` region mode.
    #[doc(hidden)] pub window_drag: crate::el::WindowDrag,
    /// `El::ime_purpose` content purpose hint (default `ImePurpose::Normal`).
    #[doc(hidden)] pub ime_purpose: crate::ImePurpose,
    /// `El::private_input` no-personalized-learning hint (default `false`).
    #[doc(hidden)] pub private_input: bool,
    /// Overflow layout spring when `Node::motion_idx == NodeTables::OVERFLOW`.
    #[doc(hidden)] pub motion_overflow: Option<Spring>,
    /// Overflow `hover_motion_within` pair when `Node::hover_within_idx == NodeTables::OVERFLOW`.
    #[doc(hidden)] pub hover_within_overflow: Option<Box<(Anim, Anim)>>,
    /// Overflow language when `Node::lang_idx == NodeTables::OVERFLOW`.
    #[doc(hidden)] pub lang_overflow: Option<crate::text::Language>,
    /// Resolved inherited `El::font_synthesis` policy (default `FontSynthesis::ALL`).
    #[doc(hidden)] pub font_synthesis: crate::text::FontSynthesis,
    /// Resolved inherited `El::calibrate_baseline` flag (default `false`).
    #[doc(hidden)] pub calibrate_baseline: bool,
    /// Declarative native scroll-chrome driver registered via `PathBind::native_scroll_chrome`.
    #[doc(hidden)] pub scroll_chrome: Option<Rc<dyn crate::present::ScrollChromeDriver>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub scroll_source: Option<&'static std::panic::Location<'static>>,
}

/// Maximum recycled `Rc<NodeCold>` allocations retained in TLS (`<= 160 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `<= 184 B`, `<= 736 KiB` on 64-bit; drained to `0 B` on idle
/// `rest()`).
const MAX_NODE_COLD_POOL_LEN: usize = 4_096;

/// Warm floor kept on active `trim_unused` (`register_thread_trim_hook`), matching `NodeExtraPool`.
const TRIM_KEEP_NODE_COLD: usize = 64;

struct NodeColdPool {
    items: Vec<Rc<NodeCold>>,
    hooks_registered: bool,
    lease: procwatch::Lease,
}

impl NodeColdPool {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            hooks_registered: false,
            lease: procwatch::Lease::empty(&super::tree_state::NODES_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let rc_bytes = size_of::<NodeCold>().saturating_add(2 * size_of::<usize>());
        self.items
            .len()
            .saturating_mul(rc_bytes)
            .saturating_add(self.items.capacity().saturating_mul(size_of::<Rc<NodeCold>>()))
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }
}

rune_core::tls::thread_local! {
    static NODE_COLD_POOL: std::cell::RefCell<NodeColdPool> =
        const { std::cell::RefCell::new(NodeColdPool::new()) };
}

#[cold]
#[inline(never)]
fn register_node_cold_hooks_cold() {
    crate::runtime::rest::register_thread_rest_hook(clear_node_cold_pool);
    crate::runtime::rest::register_thread_trim_hook(trim_node_cold_pool);
}

fn trim_node_cold_pool() {
    let drained = NODE_COLD_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let excess = if pool.items.len() > TRIM_KEEP_NODE_COLD {
                pool.items.split_off(TRIM_KEEP_NODE_COLD)
            } else {
                Vec::new()
            };
            if pool.items.capacity() > TRIM_KEEP_NODE_COLD.saturating_mul(2) {
                pool.items.shrink_to(TRIM_KEEP_NODE_COLD);
            }
            pool.sync_gauge();
            Some(excess)
        })
        .ok()
        .flatten();
    drop(drained);
}

fn clear_node_cold_pool() {
    let drained = NODE_COLD_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let items = std::mem::take(&mut pool.items);
            pool.sync_gauge();
            Some(items)
        })
        .ok()
        .flatten();
    drop(drained);
}

#[inline]
fn pop_node_cold_rc() -> Option<Rc<NodeCold>> {
    NODE_COLD_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let rc = pool.items.pop()?;
            pool.sync_gauge();
            Some(rc)
        })
        .ok()
        .flatten()
}

#[inline]
fn park_node_cold_rc(rc: Rc<NodeCold>) {
    let mut need_hooks = false;
    let mut rc = Some(rc);
    NODE_COLD_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                if !pool.hooks_registered {
                    pool.hooks_registered = true;
                    need_hooks = true;
                }
                if pool.items.len() < MAX_NODE_COLD_POOL_LEN
                    && let Some(item) = rc.take()
                {
                    pool.items.push(item);
                    pool.sync_gauge();
                }
            }
        })
        .ok();
    drop(rc);
    if need_hooks {
        register_node_cold_hooks_cold();
    }
}

#[cfg(test)]
fn node_cold_pool_stats() -> (usize, usize, usize) {
    NODE_COLD_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or((0, 0, 0), |p| (p.items.len(), p.retained_bytes(), p.lease.bytes()))
        })
        .unwrap_or((0, 0, 0))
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

    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_node_cold_rc().unwrap_or_else(|| Rc::new(Self::EMPTY.clone()))
    }

    #[inline]
    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        if slot.is_secure() {
            return;
        }
        *slot = Self::EMPTY.clone();
        park_node_cold_rc(rc);
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

impl crate::cold::Empty for NodeRare {
    const EMPTY: &'static Self = &NodeRare {
        custom_role: None,
        input: None,
        trace_name: None,
        trace_namespace: None,
        text_wrap: None,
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
        maintain_visible: None,
        scroll_snap: None,
        scroll_physics: None,
        key_scroll: None,
        focus_reveal: None,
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
        window_drag: crate::el::WindowDrag::None,
        ime_purpose: crate::ImePurpose::Normal,
        private_input: false,
        motion_overflow: None,
        hover_within_overflow: None,
        lang_overflow: None,
        font_synthesis: crate::text::FontSynthesis::ALL,
        calibrate_baseline: false,
        scroll_chrome: None,
        #[cfg(debug_assertions)]
        scroll_source: None,
    };

    #[cold]
    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        drop(rc);
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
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
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut HashSet<usize>, memo_active: bool) -> usize {
        let rc_hdr = 2 * size_of::<usize>();
        let mut bytes = rc_hdr
            .saturating_add(size_of::<Self>())
            .saturating_add(cow_owned_bytes(self.label.as_ref()))
            .saturating_add(self.help.as_deref().map_or(0, str::len))
            .saturating_add(opt_box_bytes(&self.transition));
        if let Some(m) = self.a11y.more.as_ref()
            && (m.strong_count() == 1 || (!memo_active && seen.insert(m.rc_addr())))
        {
            bytes = bytes.saturating_add(m.heap_bytes());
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
    #[doc(hidden)] pub const RETIRED_W_FRAC: u8 = 1 << 0;
    /// Bit in `retired_size_frac` marking a retained `P_H_FRAC` track on an exiting node.
    #[doc(hidden)] pub const RETIRED_H_FRAC: u8 = 1 << 1;

    /// Retained heap bytes owned by this `NodeRare` box (excluding the enclosing `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut HashSet<usize>) -> usize {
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
                .saturating_add(vec_cap_bytes(&inp.decoration_span_boxes))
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

#[cfg(test)]
mod pool_tests {
    use std::borrow::Cow;
    use std::sync::Arc;

    use super::*;
    use crate::cold::{Cold, Empty};
    use crate::edit::TextEdit;
    use crate::el::{A11y, InputModelFlags, InputSpec, ScrollAxes};

    struct OnDrop<F: Fn() + Send + Sync>(F);
    impl<F: Fn() + Send + Sync> Drop for OnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    #[test]
    fn node_cold_recycles_pointer_and_resets_every_field() {
        clear_node_cold_pool();

        let addr = {
            let mut c: Cold<NodeCold> = Cold::NONE;
            c.rare_mut().custom_role = Some("custom");
            c.elided = Some(Elision::new(1, 3, 3));
            c.label = Some(Cow::Owned("lbl".into()));
            c.a11y.level = Some(3);
            c.a11y.hidden = true;
            c.memo = Some((Rc::from("m"), 9));
            c.help = Some("tip".into());
            c.focus.enabled = true;
            c.static_scale = 1.5;
            c.time_scale = 0.5;
            c.scroll = Some(ScrollSpec::stick_bottom());
            c.scroll_axes = ScrollAxes::X;
            c.help_cut = true;
            c.help_open = true;
            c.help_side = Some(crate::Side::Bottom);
            c.trailing_space_on_double_click = Some(false);
            std::ptr::from_ref(c.get().unwrap()).addr()
        };
        assert_eq!(node_cold_pool_stats().0, 1);

        let mut reused: Cold<NodeCold> = Cold::NONE;
        {
            let r = &mut *reused;
            assert_eq!(std::ptr::from_ref(r).addr(), addr);
            assert!(r.rare.is_empty());
            assert_eq!(r.elided, None);
            assert_eq!(r.label, None);
            assert_eq!(r.a11y, A11y::EMPTY);
            assert_eq!(r.memo, None);
            assert_eq!(r.help, None);
            assert!(r.focus.is_empty());
            assert!(r.transition.is_none());
            assert_eq!(r.static_scale, 1.0);
            assert_eq!(r.time_scale, 1.0);
            assert_eq!(r.scroll, None);
            assert_eq!(r.scroll_axes, ScrollAxes::Y);
            assert!(!r.help_cut);
            assert!(!r.help_open);
            assert_eq!(r.help_side, None);
            assert_eq!(r.trailing_space_on_double_click, None);
        }
        drop(reused);

        let mut owned = NodeCold::EMPTY.clone();
        owned.label = Some(Cow::Borrowed("from-owned"));
        let from_owned = Cold::from_owned(owned);
        assert_eq!(std::ptr::from_ref(from_owned.get().unwrap()).addr(), addr);
        assert_eq!(from_owned.label.as_deref(), Some("from-owned"));
        drop(from_owned);

        clear_node_cold_pool();
    }

    #[test]
    fn secure_and_shared_node_cold_are_never_recycled() {
        clear_node_cold_pool();

        for kind in 0..3u8 {
            let mut c: Cold<NodeCold> = Cold::NONE;
            match kind {
                0 => c.a11y.secure = true,
                1 => {
                    c.rare_mut().input = Some(Box::new(InputSpec::new(
                        TextEdit::new("pw").secure(),
                        InputModelFlags::default(),
                    )));
                }
                _ => {
                    let mut inp = InputSpec::new(TextEdit::new("pw"), InputModelFlags::default());
                    inp.secure = true;
                    c.rare_mut().input = Some(Box::new(inp));
                }
            }
            drop(c);
            assert_eq!(node_cold_pool_stats(), (0, 0, 0), "NodeCold secure kind={kind}");
        }

        let mut shared: Cold<NodeCold> = Cold::NONE;
        shared.help_cut = true;
        let clone = shared.clone();
        drop(shared);
        assert_eq!(node_cold_pool_stats(), (0, 0, 0));
        assert!(clone.help_cut);
        drop(clone);
        assert_eq!(node_cold_pool_stats().0, 1);

        clear_node_cold_pool();
    }

    #[test]
    fn inherited_secure_and_redacted_node_are_never_recycled() {
        use crate::cold::SharedBox;
        use crate::el::{TextSpec, TextStr};

        fn bare_node() -> Node {
            Node {
                id: NodeId(1),
                path: NodePath::empty(),
                key: NodeKey::NONE,
                handlers: Default::default(),
                cold: NodeColdSlot::NONE,
                vis: Visual::default(),
                taffy: rune_layout::SlotId::default(),
                epoch: 1,
                flags: NodeFlags::default(),
                parent_idx: ParentIdx::from_option(None),
                role_tag: crate::el::RoleTag::GROUP,
                vis_flags: crate::el::VisualFlags::default(),
                hover_within_idx: NodeTables::NO_HOVER_WITHIN,
                motion_idx: NodeTables::DEFAULT_MOTION,
                geom_flags: NodeGeomFlags::ZERO,
                layout_flags: NodeLayoutFlags::default(),
                lang_idx: NodeTables::NO_LANG,
            }
        }

        clear_node_cold_pool();

        // Inherited `IN_SECURE` flag on `Node` with plain `NodeCold` (`a11y.secure == false`).
        let mut inherited = bare_node();
        inherited.flags.set(NodeFlags::IN_SECURE, true);
        inherited.cold.label = Some(Cow::Borrowed("inherited-secret"));
        drop(inherited);
        assert_eq!(node_cold_pool_stats(), (0, 0, 0));

        // Redacted / secure-flagged `TextSpec` sibling on `NodeExtra` without `IN_SECURE`.
        for kind in 0..3u8 {
            let mut spec = TextSpec::new(TextStr::from_static("secret"));
            match kind {
                0 => spec.redacted = true,
                1 => spec.cold.secure_revealed = true,
                _ => spec.cold.secure_concealed = true,
            }
            let mut cold: Cold<NodeCold> = Cold::NONE;
            cold.label = Some(Cow::Borrowed("redacted-node"));
            let mut node = bare_node();
            node.cold = NodeColdSlot::from_parts(Some(NodeText::new(SharedBox::new(spec))), cold);
            drop(node);
            assert_eq!(node_cold_pool_stats(), (0, 0, 0), "Node redacted text kind={kind}");
        }

        // Positive control: plain non-secure `Node` recycles `NodeCold`.
        let mut plain = bare_node();
        plain.cold.label = Some(Cow::Borrowed("plain"));
        drop(plain);
        assert_eq!(node_cold_pool_stats().0, 1);

        clear_node_cold_pool();
        NodeColdSlot::clear_extra_pool();
    }

    #[test]
    fn nested_node_cold_drop_does_not_reenter_pool_borrow() {
        clear_node_cold_pool();

        let mut outer: Cold<NodeCold> = Cold::NONE;
        outer.rare_mut().data.push(Arc::new(OnDrop(|| {
            let mut inner: Cold<NodeCold> = Cold::NONE;
            inner.label = Some(Cow::Borrowed("inner"));
            drop(inner);
        })));
        drop(outer);
        assert_eq!(node_cold_pool_stats().0, 2);

        clear_node_cold_pool();
    }

    #[test]
    fn node_cold_pool_enforces_cap_and_drains_on_hooks() {
        clear_node_cold_pool();

        let mut burst: Vec<Cold<NodeCold>> = Vec::with_capacity(MAX_NODE_COLD_POOL_LEN + 8);
        for _ in 0..(MAX_NODE_COLD_POOL_LEN + 8) {
            let mut c: Cold<NodeCold> = Cold::NONE;
            c.help_cut = true;
            burst.push(c);
        }
        drop(burst);
        let (len, retained, lease) = node_cold_pool_stats();
        assert_eq!(len, MAX_NODE_COLD_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(retained <= 1024 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (len, retained, lease) = node_cold_pool_stats();
        assert_eq!(len, TRIM_KEEP_NODE_COLD);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(node_cold_pool_stats(), (0, 0, 0));
    }

    #[test]
    fn retained_bytes_deduplicates_shared_a11y_more() {
        let base = NodeCold::EMPTY.clone();
        let mut seen = HashSet::default();
        let base_bytes = base.retained_bytes(&mut seen, false);

        let el_item = crate::el::el().position_in_set(2, 9);
        let a11y_bytes = el_item.cold.a11y.heap_bytes();
        assert!(a11y_bytes > 0 && a11y_bytes <= 64);
        let addr = el_item.cold.a11y.more.as_ref().unwrap().rc_addr();

        let mut nc_a = NodeCold::EMPTY.clone();
        nc_a.a11y = el_item.cold.a11y.clone();
        let mut nc_b = NodeCold::EMPTY.clone();
        nc_b.a11y = el_item.cold.a11y.clone();
        assert_eq!(nc_a.a11y.more.as_ref().unwrap().strong_count(), 3);

        // Unseeded `seen` counts shared `a11y.more` once across two `NodeCold`s.
        seen.clear();
        assert_eq!(
            nc_a.retained_bytes(&mut seen, false),
            base_bytes + a11y_bytes
        );
        assert_eq!(nc_b.retained_bytes(&mut seen, false), base_bytes);

        // Pre-seeded `seen` (memo-owned) skips the shared `a11y.more`.
        seen.clear();
        seen.insert(addr);
        assert_eq!(nc_a.retained_bytes(&mut seen, false), base_bytes);

        // `memo_active = true` fallback skips shared `a11y.more`.
        seen.clear();
        assert_eq!(nc_a.retained_bytes(&mut seen, true), base_bytes);

        // Dropping sibling owners drops strong count to 1 and counts it even when `memo_active`.
        drop(el_item);
        drop(nc_b);
        assert_eq!(nc_a.a11y.more.as_ref().unwrap().strong_count(), 1);
        seen.clear();
        assert_eq!(
            nc_a.retained_bytes(&mut seen, true),
            base_bytes + a11y_bytes
        );
    }
}
