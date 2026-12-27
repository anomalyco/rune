//! Per-node stamp, relation, scroll, geometry-hash, inheritance, and summary-flag evaluation for
//! Stage 2 of [`super::MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::hash::{Hash, Hasher};

use rune_core::fx::FxHasher;

use super::super::super::helpers::{core_is_elided_inline_child, takes_pointer};
use super::super::{IdKeyCounts, app_scroll_value};
use super::super::pose::MirrorPose;
#[cfg(any(test, feature = "test-helpers"))]
use super::buf::MirrorWalkStats;
use super::buf::{
    CachedBuf, CachedWebNode, F_CARET_BROWSABLE, F_CARET_MAYBE, F_DESC_CARET, F_DESC_DYNAMIC,
    F_DESC_FORCE_DRAWN, F_DESC_GROWTH, F_DESC_GROWTH_OR_SCALE, F_DESC_REL, F_DESC_SCROLLER,
    F_DESC_STICKY, F_DESC_VIRTUAL, F_DYNAMIC, F_FLOW_WORD, F_HAS_RELATION, F_ID_COLLIDES,
    F_POSITIONED_TEXT,
    F_SCROLLER, F_SUBTREE_GONE, F_VIRTUAL, F_VIRTUAL_LIST, GlobalStamp, INH_A11Y_DISABLED,
    INH_CARET_GROUP, INH_DELEGATED_A11Y, INH_FOCUS_DISABLED, INH_IN_CONTROL, INH_IN_TABLIST, INH_PAGE_SELECT,
    INH_PARENT_INLINE_WIDGETS, INH_PARENT_UNKEYED, INH_PRESS_DISABLED, INH_READ_ONLY, INH_SECURE,
    NO_SCROLL, WebInh,
};
use super::stage::StageBuf;
use crate::a11y::Role;
use crate::a11y::node::A11yModalMask;
use crate::el::ScrollAxes;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{Node, RuntimeCore};
use crate::text::Language;

#[doc(hidden)] pub struct NodeEval {
    #[doc(hidden)] pub gone: bool,
    #[doc(hidden)] pub own_flags: u32,
    #[doc(hidden)] pub own_desc_flags: u32,
    #[doc(hidden)] pub is_scroll_sub: bool,
    #[doc(hidden)] pub page_select: bool,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub rect_bits: [u32; 4],
    #[doc(hidden)] pub scroll_bits: [u32; 2],
    #[doc(hidden)] pub child_pose: MirrorPose,
    #[doc(hidden)] pub geom_hash: u64,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct EvalEnv<'a> {
    #[doc(hidden)] pub zoom: f32,
    #[doc(hidden)] pub is_page: bool,
    #[doc(hidden)] pub has_portal: bool,
    #[doc(hidden)] pub has_exiting: bool,
    #[doc(hidden)] pub has_virtuals: bool,
    #[doc(hidden)] pub has_loops: bool,
    #[doc(hidden)] pub has_growth: bool,
    #[doc(hidden)] pub has_scale: bool,
    #[doc(hidden)] pub modal_mask: Option<&'a A11yModalMask>,
    #[doc(hidden)] pub id_counts: &'a IdKeyCounts,
    #[doc(hidden)] pub same_topology: bool,
    #[doc(hidden)] pub layout_changed: bool,
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yTreeCacheEvalCoreExt {
    fn node_has_mirror_relation(&self, i: usize, n: &Node, has_portal: bool) -> bool;
    fn scroll_step(&self, i: usize, n: &Node, is_page: bool, zoom: f32, entering: [f64; 2], pushed: bool) -> ([u32; 2], [f64; 2]);
    fn step_web_child_inh(&self, n: &Node, up: WebInh, own_role: Option<Role>, pushed_container: bool, root_lang: Option<Language>) -> WebInh;
    fn eval_web_node(
        &self,
        i: usize,
        contiguous: bool,
        cur_in_control: bool,
        entering: WebInh,
        up_pose: MirrorPose,
        cur_shift: [f64; 2],
        parent_is_virtual_list: bool,
        prev_r: Option<CachedWebNode>,
        env: &EvalEnv<'_>,
        #[cfg(any(test, feature = "test-helpers"))] stats: &mut MirrorWalkStats,
    ) -> NodeEval;
    fn push_collapsed_placeholders(
        &self,
        dfs: crate::dirty::DfsMap<'_>,
        ends: &[usize],
        strict_preorder: bool,
        start: usize,
        next_i: usize,
        gone: bool,
        modal_active: bool,
        has_portal: bool,
        id_counts: &IdKeyCounts,
        child_pose: MirrorPose,
        staged_idx: u32,
        stage: &mut StageBuf,
    );
}

impl WebA11yTreeCacheEvalCoreExt for RuntimeCore {
    #[inline]
    fn node_has_mirror_relation(&self, i: usize, n: &Node, has_portal: bool) -> bool {
        n.owns_portal()
            || n.a11y.more.as_deref().is_some_and(|m| m.labelled_by.is_some() || m.described_by.is_some() || m.controls.is_some() || m.owns.is_some())
            || (has_portal && n.key.is_some() && self.enclosing_portal_owner_index(i).is_some())
    }

    #[inline]
    fn scroll_step(&self, i: usize, n: &Node, is_page: bool, zoom: f32, entering: [f64; 2], pushed: bool) -> ([u32; 2], [f64; 2]) {
        if is_page && n.scroll_axes == ScrollAxes::X {
            let next = if pushed {
                let sh = self.node_scroll_shift(i, true);
                [entering[0] + sh[0], entering[1] + sh[1]]
            } else { entering };
            (NO_SCROLL, next)
        } else if !is_page && n.scroll.is_some() && n.input.is_none() {
            let has_st = self.scroll.scrolls.contains_key(&n.id);
            let sh = if has_st { self.node_scroll_shift(i, false) } else { [0.0, 0.0] };
            let bits = if has_st { app_scroll_value(sh, zoom).map(f32::to_bits) } else { NO_SCROLL };
            let next = if pushed { [entering[0] + sh[0], entering[1] + sh[1]] } else { entering };
            (bits, next)
        } else { (NO_SCROLL, entering) }
    }

    fn step_web_child_inh(&self, n: &Node, up: WebInh, own_role: Option<Role>, pushed_container: bool, root_lang: Option<Language>) -> WebInh {
        let mut bits = up.bits & !(INH_IN_CONTROL | INH_PARENT_INLINE_WIDGETS | INH_PARENT_UNKEYED);
        if (bits & INH_PAGE_SELECT) != 0 && (n.a11y.unselectable || n.selection_off() || takes_pointer(n)) {
            bits &= !INH_PAGE_SELECT;
        }
        if n.a11y.disabled { bits |= INH_A11Y_DISABLED; }
        if n.focus.disabled { bits |= INH_FOCUS_DISABLED; }
        if n.focus.disabled || (n.a11y.disabled && !n.a11y.disabled_pressable()) { bits |= INH_PRESS_DISABLED; }
        let has_line_widgets = n.text().is_some_and(|t| !t.cold.line_widgets.is_empty());
        if !has_line_widgets && n.a11y.more.as_ref().is_some_and(|m| m.read_only()) { bits |= INH_READ_ONLY; }
        if n.is_secure() { bits |= INH_SECURE; }
        if !n.a11y.disabled && n.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) { bits |= INH_DELEGATED_A11Y; }
        if n.selection_group() {
            if self.is_caret_browsing_node(n) { bits |= INH_CARET_GROUP; } else { bits &= !INH_CARET_GROUP; }
        }
        if n.text().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty()) { bits |= INH_PARENT_INLINE_WIDGETS; }
        if n.key.is_none() { bits |= INH_PARENT_UNKEYED; }
        if n.role() == "tablist" {
            bits |= INH_IN_TABLIST;
        } else if pushed_container && n.scroll_axes != ScrollAxes::X && crate::a11y::roles::container_aria(n.role()).is_some() {
            bits &= !INH_IN_TABLIST;
        }
        let parent_lang = if pushed_container {
            (!n.is_secure() && !n.in_secure()).then(|| self.tree.tables.node_lang(n)).flatten().or(root_lang)
        } else {
            up.parent_lang
        };
        WebInh { bits, parent_flow: if pushed_container { n.flow() } else { up.parent_flow }, parent_lang, anc_semantic_role: own_role.or(up.anc_semantic_role) }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_web_node(
        &self,
        i: usize,
        contiguous: bool,
        cur_in_control: bool,
        entering: WebInh,
        up_pose: MirrorPose,
        cur_shift: [f64; 2],
        parent_is_virtual_list: bool,
        prev_r: Option<CachedWebNode>,
        env: &EvalEnv<'_>,
        #[cfg(any(test, feature = "test-helpers"))] stats: &mut MirrorWalkStats,
    ) -> NodeEval {
        let n = self.tree.node(i);
        let is_exiting = env.has_exiting && self.subtree_exiting(i);
        let gone = n.inert() || n.hidden() || is_exiting || n.vis.opacity <= 0.01 || n.a11y.hidden || (n.is_secure() && n.input.is_none());
        let page_select = env.is_page && (entering.bits & INH_PAGE_SELECT) != 0
            && !n.a11y.unselectable && !n.selection_off() && !takes_pointer(n);
        let mut own_flags = if gone { F_SUBTREE_GONE } else { 0 };
        let tspec = n.text_spec();
        if n.input.is_some() || n.has_help_cut_target() || n.has_live_range() || tspec.is_some_and(|t| t.cold.live.is_some()) {
            own_flags |= F_DYNAMIC;
        }
        if tspec.is_some_and(|t| t.positioned().is_some()) { own_flags |= F_POSITIONED_TEXT; }
        if self.node_has_mirror_relation(i, n, env.has_portal) { own_flags |= F_HAS_RELATION; }
        if env.has_virtuals {
            if self.commit.virtuals.contains_key(n.path.as_str()) { own_flags |= F_VIRTUAL_LIST; }
            if parent_is_virtual_list
                && !matches!(n.role(), "group" | "text")
                && n.a11y.set().is_none()
            {
                own_flags |= F_VIRTUAL;
            }
        }
        if tspec.is_some() && n.key.as_deref().is_some_and(|k| k.starts_with("flow-")) {
            own_flags |= F_FLOW_WORD;
        }
        let is_scroll_x = env.is_page && n.scroll_axes == ScrollAxes::X;
        if is_scroll_x || (!env.is_page && n.scroll.is_some() && n.input.is_none()) {
            own_flags |= F_SCROLLER;
        }
        if (entering.bits & INH_CARET_GROUP) != 0 || n.focus.caret_browsing {
            own_flags |= F_CARET_MAYBE;
        }
        if gone {
            return NodeEval {
                gone: true, own_flags, own_desc_flags: 0, is_scroll_sub: false, page_select,
                rect: [0.0; 4], rect_bits: [0; 4], scroll_bits: NO_SCROLL, child_pose: up_pose, geom_hash: 0,
            };
        }
        if let Some(k) = n.key.as_deref()
            && env.id_counts.collides(k)
            && self.node_mirror_id_key(i, n).is_some()
        {
            own_flags |= F_ID_COLLIDES;
        }
        let pushed = (own_flags & F_SCROLLER) != 0 && self.is_mirrored_scroller(i, env.is_page, cur_in_control, env.modal_mask);
        let (rect, child_pose) = self.step_mirror_pose(i, up_pose, contiguous, cur_shift, pushed, env.zoom, is_scroll_x);
        #[cfg(any(test, feature = "test-helpers"))] { stats.pose_steps += 1; }
        let rect_bits = rect.map(f32::to_bits);
        let scroll_bits = if (own_flags & F_SCROLLER) != 0 {
            self.scroll_step(i, n, env.is_page, env.zoom, cur_shift, pushed).0
        } else { NO_SCROLL };
        if (own_flags & F_CARET_MAYBE) != 0 && tspec.is_some() && self.caret_browsing_host_of(i).is_some() {
            own_flags |= F_CARET_BROWSABLE;
        }
        let in_scene = self.scene_contains_at(i, n.id);
        let is_resting = in_scene && (self.scene_is_all_resting() || self.scene_is_pose_settled(n.id));
        let geom_hash = if env.same_topology && !env.layout_changed && (own_flags & F_POSITIONED_TEXT) == 0
            && let Some(pr) = prev_r
            && (pr.flags & F_SUBTREE_GONE) == 0
        {
            pr.geom_hash
        } else {
            let elided = core_is_elided_inline_child(self, i);
            #[cfg(any(test, feature = "test-helpers"))] { stats.geom_hashes += 1; }
            self.web_node_geom_hash(i, n, env.is_page, page_select, is_exiting, in_scene, elided)
        };
        let is_sticky = self.tree.has_sticky
            && (n.sticky.is_some() || self.sticky_of(i).is_some()
                || self.scroll.stuck.get(i).is_some_and(|&s| s[0] != 0.0 || s[1] != 0.0));
        let is_above_or_screen = (self.tree.has_above && n.above.is_some()) || n.vis.screen_box();
        let mut own_desc_flags = 0u32;
        if (own_flags & F_SCROLLER) != 0 { own_desc_flags |= F_DESC_SCROLLER; }
        if is_sticky { own_desc_flags |= F_DESC_STICKY; }
        if is_above_or_screen || child_pose.force_drawn || !in_scene || !is_resting { own_desc_flags |= F_DESC_FORCE_DRAWN; }
        if (own_flags & (F_DYNAMIC | F_POSITIONED_TEXT)) != 0
            || n.has_live_geometry()
            || (env.has_loops && self.motion.has_loop(n.id))
            || n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        {
            own_desc_flags |= F_DESC_DYNAMIC;
        }
        if (own_flags & F_HAS_RELATION) != 0 { own_desc_flags |= F_DESC_REL; }
        if (own_flags & F_CARET_MAYBE) != 0 { own_desc_flags |= F_DESC_CARET; }
        if (own_flags & F_VIRTUAL) != 0 { own_desc_flags |= F_DESC_VIRTUAL; }
        if n.growth.is_some() { own_desc_flags |= F_DESC_GROWTH; }
        if (env.has_virtuals && ((n.virtual_list() && n.growth.is_some()) || self.virtual_child_sub_err(i) != 0.0))
            || n.ride_bottom.is_some()
            || n.static_scale != 1.0
            || (env.has_scale && self.paint.drawn_scale_at(i) != 1.0)
            || (env.has_growth && (self.paint.row_dy_at(i) != 0.0 || self.paint.row_dy_exact_at(i) != 0.0 || self.paint.row_h_at(i) >= 0.0))
        {
            own_desc_flags |= F_DESC_GROWTH_OR_SCALE;
        }
        let is_scroll_sub = is_sticky || is_above_or_screen || child_pose.force_drawn;
        NodeEval {
            gone: false, own_flags, own_desc_flags, is_scroll_sub, page_select,
            rect, rect_bits, scroll_bits, child_pose, geom_hash,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_collapsed_placeholders(
        &self,
        dfs: crate::dirty::DfsMap<'_>,
        ends: &[usize],
        strict_preorder: bool,
        start: usize,
        next_i: usize,
        gone: bool,
        modal_active: bool,
        has_portal: bool,
        id_counts: &IdKeyCounts,
        child_pose: MirrorPose,
        staged_idx: u32,
        stage: &mut StageBuf,
    ) {
        let fold_desc = !gone && !modal_active;
        let mut extra_desc = 0u32;
        for jd in start..next_i {
            let j = dfs.slot(jd);
            let nj = self.tree.node(j);
            let j_up = dfs.parent_dfs(nj.parent()).map_or(0, |p| jd.saturating_sub(p) as u32);
            let j_end = if !strict_preorder { ends[jd] as u32 } else { (jd + 1) as u32 };
            let mut j_flags = if gone { F_SUBTREE_GONE } else { 0 };
            if fold_desc {
                let ts = nj.text_spec();
                if nj.input.is_some() || nj.has_help_cut_target() || nj.has_live_range() || nj.has_live_geometry()
                    || ts.is_some_and(|t| t.cold.live.is_some())
                {
                    j_flags |= F_DYNAMIC;
                    extra_desc |= F_DESC_DYNAMIC;
                }
                if self.node_has_mirror_relation(j, nj, has_portal) {
                    j_flags |= F_HAS_RELATION;
                    extra_desc |= F_DESC_REL;
                }
                if let Some(k) = nj.key.as_deref()
                    && id_counts.collides(k)
                    && self.node_mirror_id_key(j, nj).is_some()
                {
                    j_flags |= F_ID_COLLIDES;
                }
            }
            stage.push_fresh_node(
                CachedWebNode::new_p1(nj.id, nj.epoch(), j_up, j_end, j_flags, [0; 4], NO_SCROLL, 0),
                child_pose,
            );
        }
        if extra_desc != 0 { stage.staged_nodes[staged_idx as usize].flags |= extra_desc; }
    }
}

trait WebA11yTreeCacheEvalHelpers {
    fn web_node_geom_hash(&self, i: usize, n: &Node, is_page: bool, selectable: bool, is_exiting: bool, in_scene: bool, elided: bool) -> u64;
}

impl WebA11yTreeCacheEvalHelpers for RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    fn web_node_geom_hash(&self, i: usize, n: &Node, is_page: bool, selectable: bool, is_exiting: bool, in_scene: bool, elided: bool) -> u64 {
        let mut h = FxHasher::default();
        let tl_addr = n.text_layout().map_or(0usize, crate::text::TextLayout::address);
        let waiting = match n.text_layout() {
            Some(crate::text::TextLayout::Paragraphs(p)) => u8::from(p.waiting()),
            _ => 0,
        };
        let positioned = n.text_spec().and_then(crate::el::TextSpec::positioned);
        (tl_addr, waiting, positioned.map_or(0, |p| p.id()), n.text_epoch(), n.elided.map(|e| (e.head, e.tail, e.ellipsis_len))).hash(&mut h);
        let (w, h_dim) = self.node_size(n);
        ([w.to_bits(), h_dim.to_bits()], self.node_target(i).map(f32::to_bits), self.node_inset(n).map(f32::to_bits)).hash(&mut h);
        if positioned.is_some() { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).to_bits().hash(&mut h); }
        let text_cut = n.help_cut && n.text_cut(self.geom(), self.env.scale);
        let bits = u8::from(is_page && selectable) | (u8::from(is_exiting) << 1) | (u8::from(in_scene) << 2)
            | (u8::from(elided) << 4) | (u8::from(text_cut) << 5) | (u8::from(self.allowed(i)) << 6);
        bits.hash(&mut h);
        h.finish()
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn stamp_buf_meta(
    cur: &mut CachedBuf, build_id: u64, global: GlobalStamp, commits: u64, nodes_gen: u64,
    live_text_gen: u64, live_layout_gen: u64, text_fill_gen: u64, caret_sel_rev: u64,
    retained_count: usize, modal_active: bool, has_exiting: bool, has_non_contig: bool,
    root_pose: MirrorPose, focused_idx: Option<usize>, live_spatial_digest: u64, positioned_digest: u64,
) {
    cur.build_id = build_id;
    cur.global = global;
    cur.commits = commits;
    cur.nodes_gen = nodes_gen;
    cur.live_text_gen = live_text_gen;
    cur.live_layout_gen = live_layout_gen;
    cur.text_fill_gen = text_fill_gen;
    cur.caret_sel_rev = caret_sel_rev;
    cur.retained_count = retained_count;
    cur.modal_active = modal_active;
    cur.has_exiting = has_exiting;
    cur.has_non_contig = has_non_contig;
    cur.root_pose = root_pose;
    cur.focused_idx = focused_idx;
    cur.live_spatial_digest = live_spatial_digest;
    cur.positioned_digest = positioned_digest;
}
