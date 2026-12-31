//! Element-source-independent entry prefix and node-push suffix for [`super::enter_node`].
//!
//! Outlined out of generic `enter_node<E: FlattenEl>` so both `El` and `&El` monomorphizations
//! share one compiled copy of memo and virtual-list reuse, portal path resolution, inherited flag
//! and element-metadata resolution, `on_path` binding, `ColdMeta` gating, `NodeFlags` packing, and
//! `Node` / `NodeExit` construction.

#![forbid(unsafe_code)]

use crate::el::ElFlags;

use super::node_prep::{inherit_lang, mint_transient_id, resolve_path_and_id_hinted};
use super::source::{DoneNode, merge_path_handlers};
use super::*;

pub(super) type FrozenLiveState = (Option<Box<types::LivePlaceholder>>, Option<u128>);

/// Inherited and path-resolution state computed before touching `FlattenEl` scratch storage and
/// forwarded unchanged into [`push_flattened_node`].
pub(super) struct NodeHeader {
    pub(super) prev_len: usize,
    pub(super) saved_path: Option<String>,
    pub(super) me: usize,
    pub(super) slot: SlotId,
    pub(super) had_old: bool,
    pub(super) path: types::NodePath,
    pub(super) id: NodeId,
    pub(super) motion: Spring,
    pub(super) parent_is_stack: bool,
    pub(super) flags: ElFlags,
    pub(super) animate_layout: bool,
    pub(super) in_row: RowLayout,
    pub(super) animated_changes: bool,
    pub(super) width_leads: bool,
    pub(super) instant_changes: bool,
    pub(super) instant_entrances: bool,
    pub(super) flow: crate::el::Flow,
    pub(super) directed: bool,
    pub(super) hidden: bool,
    pub(super) inert: bool,
    pub(super) selection_off: bool,
    pub(super) in_secure: bool,
    pub(super) lang_idx: u8,
    pub(super) inline_cold_bits: u8,
    pub(super) freeze_while_selected: bool,
    pub(super) inherited_whole_rows: bool,
    pub(super) pin: crate::el::Pin,
    pub(super) frozen_before: usize,
    pub(super) trace_namespace: Option<(&'static str, &'static str)>,
    pub(super) text_wrap: Option<crate::text::TextWrap>,
    pub(super) memo: Option<(Rc<str>, u64)>,
    pub(super) lang_overflow: Option<crate::text::Language>,
    pub(super) font_synthesis: crate::text::FontSynthesis, pub(super) calibrate_baseline: bool,
    pub(super) mirror: bool,
    pub(super) mirror_shadows: bool,
    pub(super) role: crate::el::RoleTag,
    pub(super) custom_role: Option<&'static str>,
    pub(super) vis_flags: crate::el::VisualFlags,
    pub(super) static_scale: f32,
    pub(super) time_scale: f32,
    pub(super) option_as_alt: crate::el::OptionAsAlt,
    pub(super) ime_purpose: crate::ImePurpose, pub(super) private_input: bool,
    pub(super) window_drag: crate::el::WindowDrag,
    pub(super) virtual_list: bool,
    pub(super) virtual_items: bool,
    pub(super) focus: crate::cold::Cold<crate::el::FocusSpec>,
    pub(super) on_path: Option<Rc<dyn Fn(&str, &mut crate::el::PathBind)>>,
    pub(super) child_count: usize,
}

/// Output of [`enter_node_prefix`] when the node did not hit memo or virtual-list reuse.
pub(super) struct PrefixState {
    pub(super) memo_record: Option<MemoRecord>,
    pub(super) old_slot: Option<types::NodeSlot>,
    pub(super) lang: Option<crate::text::Language>,
    pub(super) header: NodeHeader,
}

/// Finished, source-independent node payload consumed by [`push_flattened_node`].
pub(super) struct PushNode {
    pub(super) header: NodeHeader,
    pub(super) parent: Option<usize>,
    pub(super) key: types::NodeKey,
    pub(super) handlers: crate::cold::Cold<crate::el::Handlers>,
    pub(super) text: Option<crate::cold::SharedBox<TextSpec>>,
    pub(super) vis: Visual,
    pub(super) cold_is_empty: bool,
    pub(super) style: CompactStyle,
    pub(super) demoted: bool,
    pub(super) input: Option<Box<InputSpec>>,
    pub(super) pixel_aspect: Option<f32>,
    pub(super) aspect_fit: Option<Box<(f32, CompactStyle)>>,
    pub(super) hover_within_idx: u8,
    pub(super) hover_within_overflow: Option<Box<(Anim, Anim)>>,
    pub(super) measure: Option<u64>,
    pub(super) secure_measure: bool,
    pub(super) frozen_live_state: Option<FrozenLiveState>,
    pub(super) child_sx: Option<ScrollXChild>,
}

#[inline]
fn reused_subtree_count(
    committed: &HashMap<u64, memo_reuse::FlattenedMemo>,
    key_id: u64,
    parked_key: memo_reuse::ParkedKey,
    slot: SlotId,
    dirty: bool,
    t: &FlattenTarget<'_, '_>,
) -> usize {
    if !dirty
        && let Some(flat) = committed.get(&key_id)
    {
        return flat.node_count;
    }
    if dirty
        && let Some((deck, _)) = t.memo_ctx.parked
        && let Some(parked) = deck.get(parked_key)
    {
        return parked.core.node_count as usize;
    }
    t.tree.walk_present_from(slot.0 as usize).count()
}

/// Runs memo/virtual-list reuse, portal/path resolution, and inherited-flag derivation for
/// [`super::enter_node`]. Returns `Err(done)` when an existing or parked subtree was reused.
#[inline(never)]
pub(super) fn enter_node_prefix(
    el_ref: &El,
    at: Place,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<PrefixState, DoneNode> {
    let Place {
        parent,
        index,
        motion,
        in_row,
        parent_row: _,
        parent_sx,
    } = at;
    let scale = t.scale;
    let sx_eligible = el_ref.cold.list_disc.is_none()
        && el_ref.vis.pixels.is_none()
        && el_ref.cold.live.is_empty();
    let can_memo_sx = parent_sx.is_none() || sx_eligible;
    let sx_expect = sx_eligible.then(|| match parent_sx {
        None => memo_reuse::ScrollXRootExpect::from_style(&el_ref.style),
        Some(sx) => {
            let mut st = el_ref.style.clone();
            apply_scroll_x_child(&mut st, sx);
            memo_reuse::ScrollXRootExpect::from_style(&st)
        }
    });
    if can_memo_sx && let Some(built_id) = el_ref.memo_built().map(|b| b.id) {
        let delta_before = (t.delta.inserted.len(), t.delta.updated.len(), t.delta.topo_changed.len());
        if let Some((slot, dirty)) = memo_reuse::try_reuse_memo(
            el_ref,
            parent,
            t.path_buf,
            index,
            motion,
            in_row,
            scale,
            sx_expect,
            t.taffy,
            t.tree,
            t.delta,
            t.undo,
            t.memo_ctx,
        ) {
            let count = reused_subtree_count(
                t.memo_ctx.committed,
                built_id,
                memo_reuse::ParkedKey::Memo(built_id),
                slot,
                dirty,
                t,
            );
            let reused = !dirty
                && (t.delta.inserted.len(), t.delta.updated.len(), t.delta.topo_changed.len())
                    == delta_before;
            return Err(DoneNode { slot, dirty, count, reused, contents: false });
        }
    }
    if let crate::el::VirtualFlat::Reuse(list_id) = el_ref.cold.virtual_flat {
        if can_memo_sx {
            let delta_before = (t.delta.inserted.len(), t.delta.updated.len(), t.delta.topo_changed.len());
            if let Some((slot, dirty)) = memo_reuse::try_reuse_virtual_list(
                el_ref,
                list_id.get(),
                parent,
                t.path_buf,
                index,
                motion,
                in_row,
                scale,
                sx_expect,
                t.taffy,
                t.tree,
                t.delta,
                t.undo,
                t.memo_ctx,
            ) {
                let id_u64 = list_id.get();
                let count = reused_subtree_count(
                    t.memo_ctx.committed_lists,
                    id_u64,
                    memo_reuse::ParkedKey::List(id_u64),
                    slot,
                    dirty,
                    t,
                );
                let reused = !dirty
                    && (t.delta.inserted.len(), t.delta.updated.len(), t.delta.topo_changed.len())
                        == delta_before;
                return Err(DoneNode { slot, dirty, count, reused, contents: false });
            }
        }
        t.memo_ctx.missed_virtual_memo = true;
    }
    if el_ref.flags.has(ElFlags::HAS_VIRTUAL) && el_ref.cold.has_memo() {
        t.memo_ctx.missed_virtual_memo = true;
    }
    let memo_record = if can_memo_sx {
        let built_pair = el_ref
            .memo_built()
            .filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, false))
            .map(|b| (b.id, false))
            .or_else(|| {
                el_ref
                    .cold
                    .expanded_memo
                    .as_ref()
                    .filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, true))
                    .map(|b| (b.id, true))
            });
        let list_id = match el_ref.cold.virtual_flat {
            crate::el::VirtualFlat::Record(id) => Some(id.get()),
            _ => None,
        };
        (built_pair.is_some() || list_id.is_some()).then(|| {
            let (inherited, hover_within) = memo_reuse::inherited_for(
                parent,
                t.tree.slots_slice(),
                &t.tree.tables,
                motion,
                in_row,
                scale,
                t.memo_ctx.foreground,
            );
            MemoRecord { built: built_pair, list: list_id, inherited, hover_within }
        })
    } else {
        None
    };
    let portal_meta = el_ref
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.meta.as_ref());
    let prev_len = t.path_buf.len();
    let saved_path = if let Some(meta) = portal_meta {
        let saved = std::mem::take(t.path_buf);
        super::super::path::push_portal_root(
            t.path_buf,
            &meta.owner_path,
            meta.slot,
            el_ref.key.as_deref(),
        );
        Some(saved)
    } else {
        push_segment(t.path_buf, el_ref.key.as_deref(), index);
        None
    };
    let (path, mut id, mut old_slot) = resolve_path_and_id_hinted(
        t.path_buf,
        hint_slot.filter(|_| portal_meta.is_none()),
        t.tree,
        t.taffy,
        t.memo_ctx.committing,
        t.memo_ctx.scope_parent,
    );
    if portal_meta.is_some()
        && let Some(p) = parent
        && let Some(s) = t.taffy.slot_of_key(id.0).map(|sl| sl.0 as usize)
        && t.tree.contains_descendant(s, p)
    {
        id = mint_transient_id(t.tree);
        old_slot = None;
    }
    let slot = t.taffy.alloc_slot_for_key(id.0);
    let me = slot.0 as usize;
    t.tree.ensure_slot_len(t.taffy.slot_len());
    #[cfg(debug_assertions)]
    if t.memo_ctx.committing {
        t.tree.key_index.record_source(id.0, el_ref.key.source());
    }
    debug_assert!(old_slot.is_none_or(|os| os == me));
    let had_old = old_slot.is_some();
    let motion = el_ref
        .cold
        .motion
        .or_else(|| portal_meta.and_then(|m| m.owner_motion))
        .unwrap_or(motion);
    let parent_is_stack = parent.is_some_and(|p| t.tree.node(p).growth.is_some());
    let flags = el_ref.flags;
    let animate_layout = flags.has(ElFlags::ANIMATE_LAYOUT);
    let in_row = if (el_ref.cold.above.is_some() || portal_meta.is_some())
        && (animate_layout || in_row == RowLayout::Horizontal)
    {
        RowLayout::Free
    } else if animate_layout && in_row == RowLayout::Snaps {
        RowLayout::Horizontal
    } else {
        in_row
    };
    let animated_changes = el_ref.cold.animated_changes;
    let width_leads = el_ref.cold.width_leads;
    let instant_changes = flags.has(ElFlags::INSTANT_CHANGES)
        || ((portal_meta.is_some_and(crate::el::PortalMeta::owner_instant_changes)
            || parent.is_some_and(|p| t.tree.node(p).instant_changes()))
            && !animated_changes);
    let instant_entrances = el_ref.cold.instant_entrances
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_instant_entrances)
        || parent.is_some_and(|p| t.tree.node(p).instant_entrances());
    let inline_cold_bits = el_ref.cold.rare_get().map_or(0, |r| {
        let mut flags = types::NodeLayoutFlags::default();
        if let Some(tr) = r.transition.as_deref() {
            flags = flags.with_transition_tag(types::NodeLayoutFlags::encode_transition(tr));
        }
        flags
            .with_inline_motion(
                r.frame_motion.as_deref().is_some_and(types::NodeLayoutFlags::is_inline_instant_anim),
                r.opacity_motion.as_deref().is_some_and(types::NodeLayoutFlags::is_inline_instant_anim),
            )
            .inline_cold_bits()
    });
    let trace_namespace = el_ref
        .cold
        .trace_namespace
        .or_else(|| portal_meta.and_then(|m| m.owner_trace_namespace.as_deref().copied()))
        .or_else(|| parent.and_then(|p| t.tree.node(p).trace_namespace));
    let text_wrap = el_ref.cold.rare_get().and_then(|r| r.text_wrap).or_else(|| parent.and_then(|p| t.tree.node(p).text_wrap));
    let memo = el_ref
        .cold
        .memo_ref()
        .and_then(|b| b.identity.clone())
        .or_else(|| {
            el_ref.cold.get().and_then(|c| {
                c.expanded_memo
                    .as_ref()
                    .and_then(|b| b.identity.clone())
                    .or_else(|| c.memo_identity.clone())
            })
        });
    let parent_flow = match portal_meta {
        Some(m) if m.owner_directed() => m.owner_flow,
        _ => parent.map_or(crate::el::Flow::Ltr, |p| t.tree.node(p).flow()),
    };
    let (flow, dir_effect) =
        crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el_ref));
    let directed = flags.dir().is_some()
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_directed)
        || parent.is_some_and(|p| t.tree.node(p).directed());
    let hidden = el_ref.style.is_hidden()
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_hidden)
        || parent.is_some_and(|p| t.tree.node(p).hidden());
    let inert = hidden
        || flags.has(ElFlags::INERT)
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_inert)
        || parent.is_some_and(|p| t.tree.node(p).inert());
    let selection_off = crate::el::selection_off(
        el_ref.cold.selection_enabled,
        portal_meta.is_some_and(crate::el::PortalMeta::owner_selection_off)
            || parent.is_some_and(|p| t.tree.node(p).selection_off()),
    );
    let el_is_secure =
        el_ref.cold.get().is_some_and(|c| {
            c.a11y.secure || c.input.as_deref().is_some_and(|i| i.edit.is_secure())
        }) || el_ref.text.as_deref().is_some_and(|t| t.redacted);
    let in_secure = el_is_secure
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_in_secure)
        || parent.is_some_and(|p| {
            let pn = t.tree.node(p);
            pn.in_secure() || pn.is_secure()
        });
    let (lang_idx, lang_overflow, lang) = if in_secure {
        (types::NodeTables::NO_LANG, None, None)
    } else {
        inherit_lang(el_ref, portal_meta, parent, t.tree)
    };
    let el_rare = el_ref.cold.rare_get();
    let font_synthesis = el_rare.and_then(|r| r.font_synthesis)
        .or_else(|| portal_meta.and_then(crate::el::PortalMeta::owner_font_synthesis))
        .unwrap_or_else(|| parent.map_or(crate::text::FontSynthesis::ALL, |p| t.tree.node(p).font_synthesis()));
    let calibrate_baseline = el_rare.and_then(|r| r.calibrate_baseline)
        .or_else(|| portal_meta.and_then(crate::el::PortalMeta::owner_calibrate_baseline))
        .unwrap_or_else(|| parent.is_some_and(|p| t.tree.node(p).calibrate_baseline()));
    let freeze_while_selected = !in_secure
        && crate::el::freeze_selected(
            el_ref.cold.freeze_while_selected,
            portal_meta.is_some_and(crate::el::PortalMeta::owner_freeze_while_selected)
                || parent.is_some_and(|p| t.tree.node(p).freeze_while_selected()),
        );
    let inherited_whole_rows = el_ref.cold.above.is_none()
        && portal_meta.is_none()
        && el_ref.cold.scroll.is_none()
        && !el_ref.style.no_whole_rows()
        && parent.is_some_and(|p| t.tree.node(p).in_whole_rows());
    let mirror = dir_effect == crate::el::DirEffect::Mirror;
    let pin = crate::el::Pin::of(el_ref);
    let mirror_shadows = mirror && pin == crate::el::Pin::Flowing;
    let frozen_before = t.memo_ctx.frozen_applied;
    let role = el_ref.role;
    let custom_role = (role == crate::el::RoleTag::CUSTOM).then(|| el_ref.role_name());
    let vis_flags = el_ref.vis_flags;
    let static_scale = el_ref.scale;
    let time_scale = el_ref.cold.time_scale;
    let option_as_alt = el_ref.cold.option_as_alt;
    let (ime_purpose, private_input) = (el_ref.cold.ime_purpose, el_ref.cold.private_input);
    let window_drag = el_ref.window_drag_mode();
    let virtual_list = el_ref.cold.virtual_estimate.is_some();
    let virtual_items = el_ref.cold.virtual_items.is_some();
    #[cfg(not(any(feature = "virtual-list", test, feature = "test-helpers")))]
    if virtual_list || virtual_items {
        crate::runtime::virtual_list::warn_feature_disabled(path.as_str(), el_ref, virtual_items);
    }
    let mut focus = el_ref.cold.focus.clone();
    if (focus.disabled || focus.opt_out) && (focus.enabled || !focus.opt_out) {
        let f = &mut *focus;
        f.enabled = false;
        f.opt_out = true;
    }
    let on_path = el_ref.cold.get().and_then(|c| c.on_path.clone());
    let child_count = if on_path.is_some() {
        el_ref
            .cold
            .memo_ref()
            .map_or(0, |b| b.children.children.len())
            + el_ref.children.len()
    } else {
        0
    };
    Ok(PrefixState {
        memo_record,
        old_slot,
        lang,
        header: NodeHeader {
            prev_len,
            saved_path,
            me,
            slot,
            had_old,
            path,
            id,
            motion,
            parent_is_stack,
            flags,
            animate_layout,
            in_row,
            animated_changes,
            width_leads,
            instant_changes,
            instant_entrances,
            flow,
            directed,
            hidden,
            inert,
            selection_off,
            in_secure,
            lang_idx,
            inline_cold_bits,
            freeze_while_selected,
            inherited_whole_rows,
            pin,
            frozen_before,
            trace_namespace, text_wrap,
            memo,
            lang_overflow, font_synthesis, calibrate_baseline,
            mirror,
            mirror_shadows,
            role,
            custom_role,
            vis_flags,
            static_scale,
            time_scale,
            option_as_alt,
            ime_purpose, private_input,
            window_drag,
            virtual_list,
            virtual_items,
            focus,
            on_path,
            child_count,
        },
    })
}

/// Runs `selection_off` scrubbing, `on_path` binding, cold-metadata gating (invoking `pack_cold`
/// at most once when non-empty), packs `NodeFlags`, appends the flattened [`Node`], applies frozen
/// live-text state and caret browsing focus activation, opens its Taffy child span, and returns its
/// [`NodeExit`].
#[inline(never)]
pub(super) fn push_flattened_node(
    push: PushNode,
    pack_cold: &mut dyn FnMut(ColdMeta, bool) -> crate::cold::Cold<NodeCold>,
    t: &mut FlattenTarget<'_, '_>,
) -> NodeExit {
    let PushNode {
        header,
        parent,
        key,
        mut handlers,
        mut text,
        vis,
        cold_is_empty,
        style,
        demoted,
        input,
        pixel_aspect,
        aspect_fit,
        hover_within_idx,
        hover_within_overflow,
        measure,
        secure_measure,
        frozen_live_state,
        child_sx,
    } = push;
    let NodeHeader {
        prev_len,
        saved_path,
        me,
        slot,
        had_old,
        path,
        id,
        motion,
        parent_is_stack,
        flags,
        animate_layout,
        in_row,
        animated_changes,
        width_leads,
        instant_changes,
        instant_entrances,
        flow,
        directed,
        hidden,
        inert,
        selection_off,
        in_secure,
        lang_idx,
        inline_cold_bits,
        freeze_while_selected,
        inherited_whole_rows,
        pin,
        frozen_before,
        trace_namespace, text_wrap,
        memo,
        lang_overflow, font_synthesis, calibrate_baseline,
        mirror, mirror_shadows,
        role,
        custom_role,
        vis_flags,
        static_scale,
        time_scale,
        option_as_alt,
        ime_purpose, private_input,
        window_drag,
        virtual_list,
        virtual_items,
        focus,
        on_path,
        child_count,
    } = header;
    let (role_tag, clear_ro) = demote_input::demoted_role(role, demoted);
    if selection_off {
        crate::el::apply_selection_off(&mut text, &mut handlers);
    }
    let (mut extra_children, scroll_chrome) = if let Some(bind) = on_path {
        let mut patch = crate::el::PathBind::default();
        bind(&path, &mut patch);
        merge_path_handlers(&mut handlers, &mut patch);
        (patch.children, patch.scroll_chrome)
    } else {
        (Vec::new(), None)
    };
    if extra_children.len() > 1 {
        extra_children.reverse();
    }
    let (motion_idx, motion_overflow) = t.tree.tables.intern_motion(motion);
    let mut cold = if cold_is_empty
        && custom_role.is_none()
        && trace_namespace.is_none() && text_wrap.is_none()
        && memo.is_none()
        && window_drag == crate::el::WindowDrag::None
        && ime_purpose == crate::ImePurpose::Normal && !private_input
        && motion_overflow.is_none()
        && hover_within_overflow.is_none()
        && lang_overflow.is_none() && font_synthesis.is_all() && !calibrate_baseline
        && pixel_aspect.is_none()
        && aspect_fit.is_none()
        && input.is_none()
        && scroll_chrome.is_none()
        && focus.is_empty()
        && static_scale.to_bits() == 1.0f32.to_bits()
        && time_scale.to_bits() == 1.0f32.to_bits()
    {
        crate::cold::Cold::default()
    } else {
        let allow_cold_recycle = !in_secure
            && input
                .as_deref()
                .is_none_or(|i| !i.secure && !i.edit.is_secure())
            && text
                .as_deref()
                .is_none_or(|t| !types::node_pack::text_is_secure(t));
        pack_cold(
            ColdMeta {
                custom_role,
                trace_namespace, text_wrap,
                memo,
                window_drag,
                ime_purpose, private_input,
                motion_overflow,
                hover_within_overflow,
                lang_overflow, font_synthesis, calibrate_baseline,
                mirror,
                mirror_shadows,
                pixel_aspect,
                aspect_fit,
                input,
                focus,
                static_scale,
                time_scale,
                scroll_chrome,
            },
            allow_cold_recycle,
        )
    };
    if clear_ro {
        demote_input::clear_cold_read_only(&mut cold);
    }
    let in_flow = !matches!(style.position(), Position::Absolute | Position::Fixed)
        && style.display() != Display::None;
    let in_whole_rows = inherited_whole_rows || style.whole_rows_column();
    let no_hard_break = text.as_deref().is_some_and(|t| {
        t.collapses_hard_breaks()
            && !t.redacted
            && !t.is_input_plain_content()
            && t.cold.get().is_none()
            && t.spans.is_empty()
            && t.flags.case().is_none()
            && !rune_el::text::CaseSource::contains_hard_line_break_bytes(t.content.as_bytes())
    });
    let layout_flags = types::NodeLayoutFlags::from_style(&style)
        .with_inline_cold_bits(inline_cold_bits)
        .with_text_no_hard_break(no_hard_break);
    let mut node_flags = types::NodeFlags::default();
    node_flags.set_in_row(in_row);
    node_flags.set(types::NodeFlags::WIDTH_LEADS, width_leads);
    node_flags.set(types::NodeFlags::INSTANT_CHANGES, instant_changes);
    node_flags.set(types::NodeFlags::ANIMATED_CHANGES, animated_changes);
    node_flags.set(types::NodeFlags::INSTANT_ENTRANCES, instant_entrances);
    node_flags.set(types::NodeFlags::STREAMING, flags.has(ElFlags::STREAMING));
    node_flags.set(types::NodeFlags::WHOLE, flags.has(ElFlags::WHOLE));
    node_flags.set(types::NodeFlags::DIRECTED, directed);
    node_flags.set_pin(pin);
    node_flags.set(
        types::NodeFlags::VIRTUAL_MOUNT,
        flags.has(ElFlags::VIRTUAL_MOUNT),
    );
    node_flags.set(types::NodeFlags::VIRTUAL_LIST, virtual_list);
    node_flags.set(types::NodeFlags::VIRTUAL_ITEMS, virtual_items);
    node_flags.set(
        types::NodeFlags::SELECTION_GROUP,
        flags.has(ElFlags::SELECTION_GROUP),
    );
    node_flags.set(types::NodeFlags::HIDDEN, hidden);
    node_flags.set(types::NodeFlags::INERT, inert);
    node_flags.set_flow(flow);
    node_flags.set(types::NodeFlags::IN_WHOLE_ROWS, in_whole_rows);
    node_flags.set(types::NodeFlags::IME_CURSOR, flags.has(ElFlags::IME_CURSOR));
    node_flags.set_ime_option_as_alt(option_as_alt);
    node_flags.set(types::NodeFlags::SELECTION_OFF, selection_off);
    node_flags.set(types::NodeFlags::IN_FLOW, in_flow);
    node_flags.set(types::NodeFlags::REBUILT, true);
    node_flags.set(types::NodeFlags::REPAINTED, true);
    node_flags.set(
        types::NodeFlags::FREEZE_WHILE_SELECTED,
        freeze_while_selected,
    );
    node_flags.set(types::NodeFlags::IN_SECURE, in_secure);
    debug_assert!(
        !layout_flags.has_inline_frame_motion()
            || cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.frame_motion.is_none()),
        "flattened Node must not store instant frame_motion in both layout_flags and NodeRare",
    );
    debug_assert!(
        !layout_flags.has_inline_opacity_motion()
            || cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.opacity_motion.is_none()),
        "flattened Node must not store instant opacity_motion in both layout_flags and NodeRare",
    );
    let mut node = Node {
        id,
        path,
        key,
        handlers,
        cold: types::NodeColdSlot::from_parts(text.map(types::NodeText::new), cold),
        vis,
        taffy: slot,
        epoch: crate::runtime::paint::state::next_epoch(),
        flags: node_flags,
        parent_idx: types::ParentIdx::from_option(parent),
        role_tag,
        vis_flags,
        hover_within_idx,
        motion_idx,
        geom_flags: types::NodeGeomFlags::ZERO,
        layout_flags,
        lang_idx,
    };
    if let Some((live_placeholder, live_text_seen)) = frozen_live_state
        && (live_placeholder.is_some() || live_text_seen.is_some())
    {
        let rare = node.cold_mut().rare_mut();
        rare.live_placeholder = live_placeholder;
        rare.live_text_seen = live_text_seen;
    }
    if node.focus.caret_browsing
        && !node.focus.opt_out
        && !selection_off
        && node.input.is_none()
        && (node.selection_group() || node.text().is_some_and(|t| t.selectable && !t.redacted))
    {
        node.cold_mut().focus.enabled = true;
    }
    let attach_taffy = !node.is_contents_active() && node.text().is_none_or(|t| {
        t.cold.inline_boxes.is_empty()
            && t.cold.trailing_last_line.is_none()
            && t.cold.ellipsis_el.is_none()
            && t.cold.line_widgets.is_empty()
    });
    if t.tree.is_exiting(me) {
        t.tree.revive_exiting_slot(me, t.undo);
    }
    if t.tree.is_alive(me) {
        if t.tree.parent_of(me) != parent {
            t.tree.detach_slot(me, t.undo, t.delta);
        }
        t.tree.update_slot(me, node, t.undo, t.delta);
    } else {
        t.tree.insert_slot(me, node, parent, t.undo, t.delta);
    }
    let next_old_child = had_old.then(|| t.tree.first_present_child(me)).flatten();
    let child_in_row = match in_row {
        RowLayout::Free if parent_is_stack => {
            if animate_layout {
                RowLayout::Horizontal
            } else {
                RowLayout::Snaps
            }
        }
        r => r,
    };
    let row = matches!(
        style.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let child_mark = t.taffy.begin_children();
    let env = ChildEnv {
        me,
        motion,
        in_row: child_in_row,
        row,
        sx: child_sx,
        attach_taffy,
    };
    NodeExit {
        id,
        slot,
        me,
        style,
        measure,
        secure_measure,
        has_memo_record: false,
        children_dirty: false,
        child_mark,
        child_slots_mark: 0,
        node_count: 1,
        next_old_child,
        saved_path,
        prev_len,
        frozen_before,
        env,
        child_count,
        extra_children,
    }
}
