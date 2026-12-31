//! `RuntimeCore` stub methods (plus retained clipboard, primary-selection, focus-preservation,
//! live-node lookup, drawn-box, caret-follow, and non-highlight reveal helpers) for
//! `runtime::selection` when the `text-selection` feature is disabled outside unit-test builds.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::too_many_arguments)]

use std::cmp::Ordering;
use std::ops::Range;
use std::rc::Rc;

use rune_el::runtime::text_selection::LazyVirtualSelection;
use rune_el::runtime::toolbar::OnPress;
use rune_el::runtime::touch_ui::TouchSelectionKind;

use self::selectable::caret_browse::TabFilterCtx;
use self::selectable::edge_scroll::EdgeLaid;
use self::selectable::phase;
use self::selectable::virtual_selection::incremental_copy::{
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyJob, SelectionCopyStep,
};
use self::selectable::{SortedSelectionRanges, TextSelection, VirtualDocumentCopyRange};
use super::blink::CaretFingerprint;
use super::caret::PendingClipboardRequests;
use super::click::Hit;
use super::field_lines::{FieldLine, FieldLinesStamp, FocusedFieldLines, TextCaretGeometry, TextLine};
use super::host::{
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange,
};
use super::links::LinkFx;
use super::lookup::LookupWord;
use super::touch_ui::{Handle, TouchHandleOp, TouchSelectionSnapshot};
use crate::color::Color;
use crate::el::{Cursor, InputVisualSnapshot, Tx};
use crate::runtime::capture::SecondaryLink;
use crate::runtime::input::focus::FocusKeyOutcome;
use crate::runtime::key_index::KeyIndex;
use crate::runtime::layout_read::{FieldSelection, FieldSelectionBounds, SelectedRange};
use crate::runtime::paint::state::LeafBox;
use crate::runtime::{
    AppDriver, ElementInfo, Node, PointerEvent, RuntimeCore, ScrollReveal, ViewDriver,
};
use crate::text::Affinity;
use crate::{ClipboardReadRequest, Link, NodeId, PointerButton, PressActivation};

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn live(&self, path: &str) -> Option<usize> {
        self.tree
            .find_path(path, |i| !self.subtree_exiting(i) && self.allowed(i))
    }

    #[inline]
    #[doc(hidden)] pub fn selection_live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| {
            !self.subtree_exiting(i)
                && (self.allowed(i)
                    || (self.tree.get_node(i).is_some_and(|n| !n.inert())
                        && self.blocked_only_by_menu_modal(i)))
        })
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_box(&self, i: usize) -> [f32; 4] {
        if let Some(d) = self.paint.drawn.get(i).filter(|d| d[2] > 0.0 || d[3] > 0.0) {
            return self.offset_rect_for_presented(i, [d[0], d[1], d[0] + d[2], d[1] + d[3]]);
        }
        self.target_box_in_window(i)
    }

    fn on_press_keeps(&self, i: usize) -> OnPress {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .take_while(|&p| self.allowed(p))
            .map(|p| self.tree.node(p).focus.preserve_on_press)
            .fold(OnPress::default(), |a, b| OnPress {
                focus: a.focus || b.focus,
                selection: a.selection || b.selection,
            })
    }

    #[inline]
    #[doc(hidden)] pub fn press_keeps_selection(&self, i: usize) -> bool {
        self.on_press_keeps(i).selection
    }

    #[inline]
    #[doc(hidden)] pub fn press_keeps_focus(&self, i: usize) -> bool {
        let keeps = self.on_press_keeps(i);
        keeps.focus || keeps.selection
    }

    #[doc(hidden)] pub fn resolve_reveal_target(
        &self,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
    ) -> Option<(usize, [f32; 4], bool)> {
        let row = if highlight.is_some() {
            self.live_named(scope, key).or_else(|| {
                let s = scope?;
                (key == s).then(|| self.live_named(None, key)).flatten()
            })?
        } else {
            self.live_named(scope, key)?
        };
        Some((row, self.node_target(row), true))
    }

    #[inline]
    #[doc(hidden)] pub fn caret_window_focused(&self) -> bool {
        self.host.nonactivating_overlay || self.host.window_focused != Some(false)
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    #[doc(hidden)] pub fn request_caret_follow(&mut self) {
        self.edit.caret_follow = true;
    }

    #[doc(hidden)] pub fn resolve_caret_follow(&mut self) {
        let Some(check) = self.edit.caret_follow_check.take() else {
            return;
        };
        if let Some(path) = self.kbd.focus.path()
            && let Some(input) = self.focused_input()
            && check.changed(path, &input.edit)
        {
            self.edit.caret_follow = true;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn use_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        crate::runtime::api::clipboard::memory::register();
        self.edit.set_clipboard(clipboard.clone());
    }

    #[inline]
    #[doc(hidden)] pub fn has_memory_clipboard(&self) -> bool {
        self.edit.has_clipboard()
    }

    #[inline]
    #[doc(hidden)] pub fn memory_clipboard(&self) -> Option<&crate::clipboard::MemoryClipboard> {
        self.edit.clipboard()
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_clipboard(&self) -> bool {
        self.copy_request.is_some()
            || self.edit.clear_secret_request || !self.edit.clear_offer_request.is_empty()
            || self.edit.find_copy_request.is_some()
            || !self.edit.clipboard_read_requests.is_empty()
            || self.edit.paste_queue.has_pending()
            || !self.edit.clipboard_reads.is_empty()
            || !self.edit.primary_reads.is_empty()
            || !self.edit.clipboard_formats_reads.is_empty()
            || !self.edit.clipboard_format_reads.is_empty()
            || !self.edit.copy_image_callbacks.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn take_clipboard_read_requests(&mut self) -> Vec<ClipboardReadRequest> {
        std::mem::take(&mut self.edit.clipboard_read_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn take_clipboard_requests(&mut self) -> PendingClipboardRequests {
        PendingClipboardRequests {
            clear_secret: std::mem::take(&mut self.edit.clear_secret_request),
            clear_offer: std::mem::take(&mut self.edit.clear_offer_request),
            find_copy: self.edit.find_copy_request.take(),
            pastes: self.edit.paste_queue.take_outbound(),
            reads: self.take_clipboard_read_requests(),
        }
    }

    #[cfg(target_os = "linux")]
    #[inline]
    #[doc(hidden)] pub fn primary_selection_wanted(&self) -> bool {
        self.edit.primary.wanted
    }

    #[cfg(target_os = "linux")]
    #[inline]
    #[doc(hidden)] pub fn primary_selection_mut(
        &mut self,
    ) -> &mut crate::runtime::primary_selection::PrimarySelection {
        &mut self.edit.primary
    }

    #[inline]
    #[doc(hidden)] pub fn mark_ranges_into(&self, out: &mut Vec<(usize, usize, usize)>) {
        out.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn painted_selection_ranges_into(
        &self,
        out: &mut Vec<(usize, usize, usize)>,
    ) {
        out.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn painted_selection_ranges_sorted_into<'a>(
        &self,
        out: &'a mut Vec<(usize, usize, usize)>,
    ) -> SortedSelectionRanges<'a> {
        out.clear();
        SortedSelectionRanges::EMPTY
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_selection_range_geometry(
        &self,
        _app: &dyn ViewDriver,
        _anchor: &VirtualSelectionEndpoint,
        _focus: &VirtualSelectionEndpoint,
    ) -> VirtualRangeGeometry {
        VirtualRangeGeometry {
            rects: Vec::new(),
            start_state: VirtualEndpointState::Missing,
            end_state: VirtualEndpointState::Missing,
            backward: false,
        }
    }

    #[inline]
    pub fn links(&self, _prefix: &str) -> Vec<crate::runtime::ShownLink> {
        Vec::new()
    }

    stub_fns! {
        #[doc(hidden)] pub fn active_link_nodes(&self) -> [Option<NodeId>; 3] = [None, None, None];
        #[doc(hidden)] pub fn ancestor_has_secondary_press(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn armed_marker_in_focused_caret_host(&self) -> bool = false;
        #[doc(hidden)] pub fn begin_selection_copy(&self) -> Option<SelectionCopyJob> = None;
        #[doc(hidden)] pub fn can_drag_selection_out(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn can_drop_text_into_input(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn can_select_all_text(&self) -> bool = false;
        #[doc(hidden)] pub fn caret_blink_alpha(&mut self, _t: CaretFingerprint, _a: bool, _p: Option<std::time::Duration>) -> f32 = 1.0;
        #[doc(hidden)] pub fn caret_blink_eligible(&self) -> bool = false;
        #[doc(hidden)] pub fn caret_browse_caret_visible(&self, _host: usize) -> bool = false;
        #[doc(hidden)] pub fn caret_browse_collapsed_on(&self, _i: usize) -> Option<(usize, Affinity)> = None;
        #[doc(hidden)] pub fn caret_browse_endpoints(&self) -> Option<(usize, usize, usize, usize, usize)> = None;
        #[doc(hidden)] pub fn selection_group_endpoints(&self) -> Option<(usize, usize, usize, usize, usize)> = None;
        #[doc(hidden)] pub fn caret_browse_focus_in(&self, _nodes: &[Node]) -> Option<(usize, usize, Affinity)> = None;
        #[doc(hidden)] pub fn caret_browse_focus_in_tree(&self) -> Option<(usize, usize, Affinity)> = None;
        #[doc(hidden)] pub fn caret_browsing_contains(&self, _host: usize, _text_node: usize) -> bool = false;
        #[doc(hidden)] pub fn caret_browsing_focused_host(&self) -> Option<usize> = None;
        #[doc(hidden)] pub fn caret_browsing_host_of(&self, _i: usize) -> Option<usize> = None;
        #[doc(hidden)] pub fn caret_browsing_selection_in(&self, _host: usize) -> bool = false;
        #[doc(hidden)] pub fn caret_moved(&mut self, _nodes: Option<&[Node]>) -> bool = false;
        #[doc(hidden)] pub fn caret_moved_in_tree(&mut self) -> bool = false;
        #[doc(hidden)] pub fn caret_rect(&self, _nodes: &[Node], _i: usize) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn caret_rect_in_tree(&self, _i: usize) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn caret_row_owner(&self, _host: usize, _node: usize) -> Option<usize> = None;
        #[doc(hidden)] pub fn caret_row_stops_host_of(&self, _i: usize) -> Option<usize> = None;
        #[doc(hidden)] pub fn caret_row_tab(&mut self, _a: &mut dyn AppDriver, _b: bool, _c: &TabFilterCtx, _tx: &mut Tx) -> FocusKeyOutcome = FocusKeyOutcome::Ignored;
        #[doc(hidden)] pub fn clear_virtual_selection(&mut self) -> bool = false;
        #[doc(hidden)] pub fn compare_virtual_endpoints(&self, _a: &VirtualSelectionEndpoint, _b: &VirtualSelectionEndpoint) -> VirtualSelectionQuery<Ordering> = VirtualSelectionQuery::Missing;
        #[doc(hidden)] pub fn compare_virtual_endpoints_with_app(&self, _app: &dyn ViewDriver, _a: &VirtualSelectionEndpoint, _b: &VirtualSelectionEndpoint) -> VirtualSelectionQuery<Ordering> = VirtualSelectionQuery::Missing;
        #[doc(hidden)] pub fn copy_content(&self, _app: &dyn ViewDriver) -> Option<(String, Option<String>)> = None;
        #[cfg(target_arch = "wasm32")]
        #[doc(hidden)] pub fn copy_text(&self, _app: &dyn ViewDriver) -> Option<String> = None;
        #[doc(hidden)] pub fn default_link_at(&self, _i: usize, _x: f32, _y: f32) -> Option<usize> = None;
        #[doc(hidden)] pub fn dispatch_link_hover(&mut self, _a: &mut dyn AppDriver, _p: &str, _u: Option<&str>, _r: Option<[f32; 4]>, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn field_selection_boxes_in(&self, _nodes: &[Node]) -> FieldSelection = None;
        #[doc(hidden)] pub fn field_selection_boxes_in_tree(&self) -> FieldSelection = None;
        #[doc(hidden)] pub fn field_selection_bounds_in(&self, _nodes: &[Node]) -> FieldSelectionBounds = None;
        #[doc(hidden)] pub fn field_selection_bounds_in_tree(&self) -> FieldSelectionBounds = None;
        #[doc(hidden)] pub fn field_selection_read_moved(&self) -> bool = false;
        #[doc(hidden)] pub fn find_highlight(&self, _key: &str) -> Option<(f32, f32)> = None;
        #[doc(hidden)] pub fn find_highlight_box(&self, _key: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn find_link(&self, _id: &str) -> Option<(f32, f32)> = None;
        #[doc(hidden)] pub fn focused_field_lines(&self) -> Option<Vec<FieldLine>> = None;
        #[doc(hidden)] pub fn focused_field_lines_with_reuse(&self, _prev: Option<(FieldLinesStamp, &[u8])>) -> FocusedFieldLines = FocusedFieldLines::None;
        #[doc(hidden)] pub fn focused_field_lines_with_reuse_or_lazy(&self, _prev: Option<(FieldLinesStamp, &[u8], bool)>) -> super::field_lines_lazy::FocusedFieldLinesOrLazy = super::field_lines_lazy::FocusedFieldLinesOrLazy::None;
        #[doc(hidden)] pub fn focused_field_lines_weak_for(&self, _stamp: FieldLinesStamp, _bytes: &[u8]) -> Option<std::rc::Weak<crate::text::ParagraphLayout>> = None;
        #[doc(hidden)] pub fn focused_input_visual_for(&self, _live: Option<&crate::edit::TextEdit>) -> Option<Rc<InputVisualSnapshot>> = None;
        #[doc(hidden)] pub fn focused_link_default_menu(&mut self, _a: &mut dyn AppDriver, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn focused_link_menu(&mut self, _a: &mut dyn AppDriver, _i: usize, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn group_texts(&self, _g: usize) -> Vec<usize> = Vec::new();
        #[doc(hidden)] pub fn has_image_menu(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn has_nonempty_selection(&self) -> bool = false;
        #[doc(hidden)] pub fn has_virtual_document_copy_selection(&self) -> bool = false;
        #[doc(hidden)] pub fn highlight_boxes_in_tree(&self, _i: usize, _r: [f32; 4], _z: f32) -> Vec<(usize, [f32; 4])> = Vec::new();
        #[doc(hidden)] pub fn highlight_inline_target_in(&self, _n: &[Node], _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn highlight_inline_target_in_tree(&self, _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn highlight_target_in(&self, _n: &[Node], _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn highlight_target_in_tree(&self, _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn highlight_target_with(&self, _n: &[Node], _idx: Option<&KeyIndex>, _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn highlight_target_with_tree(&self, _idx: Option<&KeyIndex>, _s: Option<&str>, _k: &str) -> Option<(usize, [f32; 4])> = None;
        #[doc(hidden)] pub fn hovered_link(&self) -> Option<(NodeId, usize)> = None;
        #[doc(hidden)] pub fn hovered_span_hover(&self) -> Option<(NodeId, usize)> = None;
        #[doc(hidden)] pub fn span_hover_state(&self, _i: usize) -> Option<usize> = None;
        #[doc(hidden)] pub fn input_at_visual_edge(&self, _key: &str, _top: bool) -> Option<bool> = None;
        #[doc(hidden)] pub fn input_caret(&self, _key: &str) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn input_drag_selects(&self, _i: usize, _from: (f32, f32), _to: (f32, f32)) -> bool = false;
        #[doc(hidden)] pub fn input_drop_caret_at(&mut self, _ji: usize, _x: f32, _y: f32) -> Option<(usize, Affinity)> = None;
        #[doc(hidden)] pub fn input_geometry_point(&self, _i: usize, _x: f32, _y: f32) -> Option<[f32; 2]> = None;
        #[doc(hidden)] pub fn input_hit_at(&self, _i: usize, _e: &crate::edit::TextEdit, _x: f32, _y: f32, _s: bool) -> Option<Hit> = None;
        #[doc(hidden)] pub fn input_pill_at(&self, _i: usize, _x: f32, _y: f32) -> Option<String> = None;
        #[doc(hidden)] pub fn input_pointer_cursor(&self, _i: usize, _x: f32, _y: f32) -> bool = false;
        #[doc(hidden)] pub fn input_selection_drag_cursor(&self, _i: usize, _x: f32, _y: f32) -> Option<Cursor> = None;
        #[doc(hidden)] pub fn selectable_selection_drag_cursor(&self, _i: usize, _x: f32, _y: f32) -> Option<Cursor> = None;
        #[doc(hidden)] pub fn input_text_point(&self, _i: usize, _x: f32, _y: f32) -> Option<[f32; 2]> = None;
        #[doc(hidden)] pub fn input_visual_line(&self, _key: &str) -> Option<(usize, usize)> = None;
        #[doc(hidden)] pub fn is_caret_browsing_node(&self, _n: &Node) -> bool = false;
        #[doc(hidden)] pub fn is_caret_row_stops_host(&self, _n: &Node) -> bool = false;
        #[doc(hidden)] pub fn is_selectable(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn is_selection_menu_blocked(&self, _i: usize) -> bool = false;
        #[doc(hidden)] pub fn laid_edge_scroll(&mut self, _app: &dyn ViewDriver) -> EdgeLaid = EdgeLaid::default();
        #[doc(hidden)] pub fn link_at(&self, _i: usize, _x: f32, _y: f32) -> Option<usize> = None;
        #[doc(hidden)] pub fn link_boxes(&self, _i: usize, _rect: [f32; 4]) -> Vec<(usize, [f32; 4])> = Vec::new();
        #[doc(hidden)] pub fn link_boxes_for(&self, _i: usize, _k: usize, _rect: [f32; 4]) -> Vec<(usize, [f32; 4])> = Vec::new();
        #[doc(hidden)] pub fn link_boxes_matching(&self, _i: usize, _r: [f32; 4], _p: impl FnMut(&Link) -> bool) -> Vec<(usize, [f32; 4])> = Vec::new();
        #[doc(hidden)] pub fn link_drawn_rect(&self, _i: usize, _k: usize, _at: Option<(f32, f32)>) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn link_first_rect(&self, _i: usize, _k: usize) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn link_first_rect_in_box(&self, _i: usize, _k: usize, _r: [f32; 4], _z: f32, _ti: Option<usize>) -> Option<[f32; 4]> = None;
        #[doc(hidden)] pub fn link_focus(&self) -> Option<usize> = None;
        #[doc(hidden)] pub fn link_fx(&self, _i: usize) -> LinkFx = LinkFx;
        #[doc(hidden)] pub fn link_key(&mut self, _a: &mut dyn AppDriver, _i: usize, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn link_states(&self, _i: usize) -> (Option<usize>, Option<usize>, Option<usize>) = (None, None, None);
        #[doc(hidden)] pub fn marker_anchor_at(&self, _x: f32, _y: f32) -> Option<usize> = None;
        #[doc(hidden)] pub fn open_selection_text_menu(&mut self, _a: &mut dyn AppDriver) -> bool = false;
        #[doc(hidden)] pub fn open_selection_text_menu_at(&mut self, _a: &mut dyn AppDriver, _anchor: (f32, f32)) -> bool = false;
        #[doc(hidden)] pub fn press_link(&mut self, _a: &mut dyn AppDriver, _p: &str, _k: usize, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn push_link_hits(&mut self, _i: usize, _r: [f32; 4], _c: [f32; 4]) -> bool = false;
        #[doc(hidden)] pub fn run_external_text_drop_into_input(&mut self, _a: &mut dyn AppDriver, _ji: usize, _t: &str, _at: Option<(f32, f32)>, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn secondary_link_at(&self, _i: usize, _x: f32, _y: f32) -> Option<usize> = None;
        #[doc(hidden)] pub fn secondary_link_kind_at(&self, _i: usize, _x: f32, _y: f32) -> Option<SecondaryLink> = None;
        #[doc(hidden)] pub fn secondary_press_link(&mut self, _a: &mut dyn AppDriver, _p: &str, _k: usize, _pt: PointerEvent, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn secondary_press_link_or_menu(&mut self, _a: &mut dyn AppDriver, _p: &str, _k: usize, _pt: PointerEvent, _tx: &mut Tx) -> bool = false;
        #[doc(hidden)] pub fn select_all_key(&mut self, _app: &dyn ViewDriver) -> bool = false;
        #[doc(hidden)] pub fn selected_by_drag(&self) -> bool = false;
        #[doc(hidden)] pub fn selected_text(&self, _app: &dyn ViewDriver) -> Option<String> = None;
        #[doc(hidden)] pub fn selection(&self, _app: &dyn ViewDriver) -> Option<TextSelection> = None;
        #[doc(hidden)] pub fn selection_anchor_rect(&self, fallback: (f32, f32)) -> [f32; 4] = [fallback.0, fallback.1, 0.0, 0.0];
        #[doc(hidden)] pub fn selection_boxes(&self) -> Vec<[f32; 4]> = Vec::new();
        #[doc(hidden)] pub fn selection_boxes_in(&self, _n: &[Node], _r: &[SelectedRange]) -> Vec<[f32; 4]> = Vec::new();
        #[doc(hidden)] pub fn selection_boxes_in_tree(&self, _r: &[SelectedRange]) -> Vec<[f32; 4]> = Vec::new();
        #[doc(hidden)] pub fn selection_by_path(&self) -> Vec<SelectedRange> = Vec::new();
        #[doc(hidden)] pub fn selection_drag_snapshot(&self) -> Option<(usize, usize, Option<String>)> = None;
        #[doc(hidden)] pub fn selection_holder(&self) -> Option<usize> = None;
        #[doc(hidden)] pub fn selection_menu_provider(&self, _i: usize) -> Option<usize> = None;
        #[doc(hidden)] pub fn selection_read_moved(&self) -> bool = false;
        #[doc(hidden)] pub fn selection_spans_unmounted(&self) -> bool = false;
        #[doc(hidden)] pub fn selection_state_snapshot(&self, _app: &dyn ViewDriver) -> (Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>) = (None, None);
        #[doc(hidden)] pub fn set_virtual_selection(&mut self, _app: &dyn ViewDriver, _a: VirtualSelectionEndpoint, _f: VirtualSelectionEndpoint) -> bool = false;
        #[doc(hidden)] pub fn set_virtual_selection_ui_hidden(&mut self, _g: &str, _h: bool) -> bool = false;
        #[doc(hidden)] pub fn step_selection_copy(&self, _a: &dyn ViewDriver, _j: &mut SelectionCopyJob, _b: SelectionCopyBudget) -> SelectionCopyStep = SelectionCopyStep::Invalidated(SelectionCopyInvalidated::Finished);
        #[doc(hidden)] pub fn take_unfroze_dirty(&mut self) -> bool = false;
        #[doc(hidden)] pub fn text_caret_geometry(&self, _key: &str, _byte: usize, _affinity: crate::text::Affinity) -> Option<TextCaretGeometry> = None;
        #[doc(hidden)] pub fn text_line(&self, _key: &str, _byte: usize) -> Option<TextLine> = None;
        #[doc(hidden)] pub fn text_range_rects(&self, _key: &str, _range: Range<usize>) -> Vec<[f32; 4]> = Vec::new();
        #[doc(hidden)] pub fn text_selection(&self) -> Option<(&str, Range<usize>)> = None;
        #[doc(hidden)] pub fn touch_handle_drag(&mut self, _a: &mut dyn AppDriver, _x: f32, _y: f32) -> bool = false;
        #[doc(hidden)] pub fn touch_handle_grab(&mut self, _h: Handle, _x: f32, _y: f32) -> bool = false;
        #[doc(hidden)] pub fn touch_selection_handles(&self) -> Option<TouchSelectionSnapshot> = None;
        #[doc(hidden)] pub fn touch_selection_kind_and_rev(&self) -> Option<(TouchSelectionKind, u64)> = None;
        #[doc(hidden)] pub fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> = None;
        #[doc(hidden)] pub fn stack_row_dy_in_tree(&self, _i: usize) -> f32 = 0.0;
        #[doc(hidden)] pub fn touch_selection_snapshot_in(&self, _n: &[Node], _r: Option<&[SelectedRange]>) -> Option<TouchSelectionSnapshot> = None;
        #[doc(hidden)] pub fn touch_selection_snapshot_in_tree(&self, _r: Option<&[SelectedRange]>) -> Option<TouchSelectionSnapshot> = None;
        #[doc(hidden)] pub fn try_virtual_document_copy(&self) -> Option<String> = None;
        #[doc(hidden)] pub fn virtual_document_copy_revision(&self) -> Option<u64> = None;
        #[doc(hidden)] pub fn virtual_document_selection(&self) -> Option<VirtualDocumentCopyRange> = None;
        #[doc(hidden)] pub fn virtual_selection(&self) -> Option<VirtualSelectionRange> = None;
        #[doc(hidden)] pub fn virtual_selection_edge_scroll_status(&self) -> VirtualEdgeScrollStatus = VirtualEdgeScrollStatus::default();
        #[doc(hidden)] pub fn virtual_selection_edge_scroll_update(&mut self, _g: &str, _x: f32, _y: f32) -> VirtualEdgeScrollStatus = VirtualEdgeScrollStatus::default();
        #[doc(hidden)] pub fn virtual_selection_endpoint_geometry(&self, _app: &dyn ViewDriver, _e: &VirtualSelectionEndpoint, _a: VirtualSelectionAffinity) -> VirtualSelectionQuery<VirtualEndpointGeometry> = VirtualSelectionQuery::Missing;
        #[doc(hidden)] pub fn virtual_selection_hit_test(&self, _g: &str, _x: f32, _y: f32) -> Option<VirtualSelectionHit> = None;
        #[doc(hidden)] pub fn virtual_selection_revision(&self) -> u64 = 0;
        #[doc(hidden)] pub fn virtual_selection_text(&self, _a: &dyn ViewDriver, _an: &VirtualSelectionEndpoint, _f: &VirtualSelectionEndpoint) -> Option<String> = None;
        #[doc(hidden)] pub fn virtual_selection_ui_hidden(&self, _g: &str) -> bool = false;
        #[doc(hidden)] pub fn word_at_point(&self, _x: f32, _y: f32) -> Option<LookupWord> = None;
    }

    stub_voids! {
        #[doc(hidden)] pub fn apply_touch_handle_ops(&mut self, _a: &mut dyn AppDriver, _ops: Vec<TouchHandleOp>);
        #[doc(hidden)] pub fn begin_hold_selection_drag(&mut self);
        #[doc(hidden)] pub fn cancel_pending_caret(&mut self);
        #[doc(hidden)] pub fn capture_highlight_read_anchors(&mut self, _tx: &mut Tx);
        #[doc(hidden)] pub fn capture_reflow_caret(&mut self, _tx: &Tx);
        #[doc(hidden)] pub fn capture_reflow_caret_live(&mut self);
        #[doc(hidden)] pub fn drop_caret_scroll_holds(&mut self);
        #[doc(hidden)] pub fn end_hold_selection_drag(&mut self, _a: &dyn ViewDriver, _x: f32, _y: f32, _c: bool);
        #[doc(hidden)] pub fn enter_caret_browsing_focus(&mut self, _host: usize);
        #[doc(hidden)] pub fn enter_caret_row_stops_host(&mut self, _a: &mut dyn AppDriver, _h: usize, _b: bool, _c: &TabFilterCtx, _tx: &mut Tx);
        #[doc(hidden)] pub fn finish_caret_scroll(&mut self, _a: &mut dyn AppDriver, _f: bool, _tx: Option<&Tx>);
        #[doc(hidden)] pub fn highlight_elements(&self, _elements: &mut Vec<ElementInfo>);
        #[doc(hidden)] pub fn input_tap_up(&mut self, _ji: usize, _pt: (f32, f32), _direct: bool);
        #[doc(hidden)] pub fn link_elements(&self, _elements: &mut Vec<ElementInfo>);
        #[doc(hidden)] pub fn link_up(&mut self, _p: &str, _k: usize, _x: f32, _y: f32, _b: PointerButton, _t: bool, _c: u32, _a: Option<PressActivation>);
        #[doc(hidden)] pub fn move_hold_selection_drag(&mut self, _x: f32, _y: f32);
        #[doc(hidden)] pub fn note_reflow_scroll_reveals(&mut self, _reveals: &[ScrollReveal]);
        #[doc(hidden)] pub fn paint_positioned_text(&mut self, _i: usize, _b: &LeafBox, _tc: Option<Color>, _lfx: Option<&LinkFx>, _sr: &[(usize, usize, usize)], _mr: &[(usize, usize, usize)]);
        #[doc(hidden)] pub fn paint_positioned_text_sorted(&mut self, _i: usize, _b: &LeafBox, _tc: Option<Color>, _lfx: Option<&LinkFx>, _sr: SortedSelectionRanges<'_>, _mr: &[(usize, usize, usize)]);
        #[doc(hidden)] pub fn place_caret(&mut self, _ji: usize, _x: f32, _y: f32);
        #[doc(hidden)] pub fn press_selection(&mut self, _target: Option<usize>, _x: f32, _y: f32);
        #[doc(hidden)] pub fn restore_reflow_caret(&mut self, _a: &mut dyn AppDriver, _tx: Option<&Tx>);
        #[doc(hidden)] pub fn run_post_layout_highlight_reads(&mut self, _a: &mut dyn AppDriver, _tx: &mut Tx);
        #[doc(hidden)] pub fn select_step(&mut self, _event: phase::Event<'_>);
        #[doc(hidden)] pub fn sync_selection_pins(&mut self);
        #[doc(hidden)] pub fn touch_handle_release(&mut self);
        #[doc(hidden)] pub fn virtual_selection_edge_scroll_stop(&mut self);
    }
}

#[doc(hidden)] pub mod selectable {
    use crate::render::Instance;
    use crate::runtime::element_path;
    use crate::text::TextFlow;

    pub use rune_el::runtime::text_selection::{
        SelectedText, SelectionChange, TextSelection, VirtualDocumentCopyRange,
        VirtualDocumentEndpoint,
    };

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub enum Unit {
        #[default]
        Char,
        Word,
        Paragraph,
    }

    #[doc(hidden)] pub mod caret_browse {
        #[doc(hidden)] pub mod pending {
            #[derive(Default)]
            #[doc(hidden)] pub enum State {
                #[default]
                Idle,
            }
            impl State {
                stub_fns! { #[doc(hidden)] pub fn is_seeking(&self) -> bool = false; }
            }
        }

        #[derive(Clone, Debug)]
        #[doc(hidden)] pub struct TabFilterCtx {
            pub trap_modal_path: Option<String>,
            pub layer_scope_path: Option<String>,
            pub clamp_scope_path: Option<String>,
            pub option_tab: bool,
            pub ring: bool,
        }
    }

    #[doc(hidden)] pub mod edge_scroll {
        use crate::NodeId;

        #[derive(Default)]
        #[doc(hidden)] pub struct EdgeScroll;
        impl EdgeScroll {
            stub_fns! {
                #[doc(hidden)] pub fn running(&self) -> bool = false;
                #[doc(hidden)] pub fn holds(&self, _id: NodeId, _h: bool) -> bool = false;
            }
        }

        #[derive(Clone, Copy, Default)]
        #[doc(hidden)] pub struct EdgeLaid {
            #[doc(hidden)] pub repaint: bool,
            #[doc(hidden)] pub queued: bool,
        }
    }

    #[doc(hidden)] pub mod freeze {
        use rune_core::fx::FxHashMap;

        use crate::runtime::Node;

        #[derive(Clone)]
        #[doc(hidden)] pub struct FrozenText;
        #[doc(hidden)] pub type FrozenMap = FxHashMap<String, FrozenText>;

        stub_fns! {
            #[doc(hidden)] pub fn has_frozen_live_node(_f: &FrozenMap, _n: &Node) -> bool = false;
            #[doc(hidden)] pub fn suppress_frozen_live_node(_f: &FrozenMap, _n: &Node) -> bool = false;
        }
    }

    #[doc(hidden)] pub mod phase {
        use std::marker::PhantomData;

        use super::Unit;
        use super::virtual_selection::VirtualEnd;

        #[doc(hidden)] pub struct TextSel {
            #[doc(hidden)] pub phase: Phase,
            #[doc(hidden)] pub presses: crate::runtime::press_run::PressRun,
            #[doc(hidden)] pub shift: bool,
            #[doc(hidden)] pub edge: super::edge_scroll::EdgeScroll,
            #[doc(hidden)] pub affinity: crate::text::Affinity,
            #[doc(hidden)] pub pending_move: super::caret_browse::pending::State,
            #[doc(hidden)] pub revision: u64,
            #[doc(hidden)] pub frozen_texts: super::freeze::FrozenMap,
            #[doc(hidden)] pub unfroze_dirty: bool,
            #[doc(hidden)] pub unfroze_ids: Vec<crate::NodeId>,
        }

        impl Default for TextSel {
            fn default() -> Self {
                Self {
                    phase: Phase::Empty,
                    presses: Default::default(),
                    shift: false,
                    edge: Default::default(),
                    affinity: crate::text::Affinity::Downstream,
                    pending_move: Default::default(),
                    revision: 0,
                    frozen_texts: Default::default(),
                    unfroze_dirty: false,
                    unfroze_ids: Vec::new(),
                }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[doc(hidden)] pub struct Arm;

        #[derive(Default)]
        #[doc(hidden)] pub enum Phase {
            #[default]
            Empty,
            Placed(Box<Selection>),
            Keyboard(Box<Selection>),
            Armed {
                selection: Box<Selection>,
                prior: Option<Box<Selection>>,
                arm: Arm,
            },
            Dragging {
                selection: Box<Selection>,
                unit: Unit,
            },
        }

        impl Phase {
            stub_fns! {
                #[doc(hidden)] pub fn selection(&self) -> Option<&Selection> = None;
                #[doc(hidden)] pub fn dragging(&self) -> bool = false;
                #[doc(hidden)] pub fn drag_active(&self) -> bool = false;
            }
            stub_voids! { #[doc(hidden)] pub fn window_moved(&mut self, _dx: f32, _dy: f32); }
        }

        #[doc(hidden)] pub struct Selection {
            #[doc(hidden)] pub path: String,
            #[doc(hidden)] pub content: String,
            #[doc(hidden)] pub anchor: usize,
            #[doc(hidden)] pub focus: usize,
            #[doc(hidden)] pub anchor_end: Option<VirtualEnd>,
            #[doc(hidden)] pub far: Option<Far>,
            #[doc(hidden)] pub between: u64,
        }

        #[doc(hidden)] pub struct Far {
            #[doc(hidden)] pub path: String,
            #[doc(hidden)] pub content: String,
            #[doc(hidden)] pub end: Option<VirtualEnd>,
        }

        #[doc(hidden)] pub enum Event<'a> {
            Release,
            #[doc(hidden)]
            _Marker(PhantomData<&'a ()>),
        }
    }

    #[doc(hidden)] pub mod virtual_selection {
        #[cfg(feature = "virtual-list")]
        #[doc(hidden)] pub use rune_el::runtime::pins::Source;
        #[doc(hidden)] pub use rune_el::runtime::pins::{OffscreenText, Pins, Scope};
        #[doc(hidden)] pub use rune_el::runtime::virtual_selection_host::VirtualEnd;

        stub_voids! {
            #[doc(hidden)] pub fn collect_row_into_pins_with_state(_p: &mut Pins, _r: &crate::El, _lp: &str, _rk: &str, _ri: usize, _lg: Option<&str>, _li: bool, _lso: bool, _ls: bool, _st: crate::states::StatesRef<'_>);
        }

        #[doc(hidden)] pub mod incremental_copy {
            use super::super::TextSelection;

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub struct SelectionCopyBudget {
                pub max_rows: usize,
                pub max_bytes: usize,
            }
            impl SelectionCopyBudget {
                pub const fn new(max_rows: usize, max_bytes: usize) -> Self {
                    Self {
                        max_rows,
                        max_bytes,
                    }
                }
                pub const fn rows(max_rows: usize) -> Self {
                    Self {
                        max_rows,
                        max_bytes: usize::MAX,
                    }
                }
                pub const fn bytes(max_bytes: usize) -> Self {
                    Self {
                        max_rows: usize::MAX,
                        max_bytes,
                    }
                }
            }
            impl Default for SelectionCopyBudget {
                fn default() -> Self {
                    Self {
                        max_rows: 64,
                        max_bytes: 256 * 1024,
                    }
                }
            }

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub struct SelectionCopyProgress {
                pub rows_processed: usize,
                pub total_rows: usize,
                pub unbuilt_rows_built: usize,
                pub bytes_collected: usize,
            }

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub enum SelectionCopyInvalidated {
                SelectionCleared,
                EndpointsMoved,
                VirtualKeysChanged,
                Finished,
            }

            #[derive(Clone, Debug, PartialEq, Eq)]
            pub struct SelectionCopyResult {
                text: String,
                html: Option<String>,
                selection: TextSelection,
                row_limit_reached: bool,
                byte_limit_reached: bool,
            }
            impl SelectionCopyResult {
                stub_fns! {
                    pub fn text(&self) -> &str = &self.text;
                    pub fn html(&self) -> Option<&str> = self.html.as_deref();
                    pub fn into_parts(self) -> (String, Option<String>) = (self.text, self.html);
                    pub fn selection(&self) -> &TextSelection = &self.selection;
                    pub fn truncated(&self) -> bool = self.selection.truncated();
                    pub fn row_limit_reached(&self) -> bool = self.row_limit_reached;
                    pub fn byte_limit_reached(&self) -> bool = self.byte_limit_reached;
                }
            }

            #[derive(Clone, Debug, PartialEq, Eq)]
            pub enum SelectionCopyStep {
                Pending(SelectionCopyProgress),
                Complete(SelectionCopyResult),
                Invalidated(SelectionCopyInvalidated),
            }

            pub struct SelectionCopyJob {
                max_unbuilt_rows: usize,
                max_bytes: usize,
            }
            impl std::fmt::Debug for SelectionCopyJob {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.debug_struct("SelectionCopyJob")
                        .field("progress", &self.progress())
                        .field("max_unbuilt_rows", &self.max_unbuilt_rows)
                        .field("max_bytes", &self.max_bytes)
                        .finish()
                }
            }
            impl SelectionCopyJob {
                pub fn with_max_unbuilt_rows(mut self, max_unbuilt_rows: usize) -> Self {
                    self.max_unbuilt_rows = max_unbuilt_rows;
                    self
                }
                pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
                    self.max_bytes = max_bytes;
                    self
                }
                pub fn progress(&self) -> SelectionCopyProgress {
                    SelectionCopyProgress {
                        rows_processed: 0,
                        total_rows: 0,
                        unbuilt_rows_built: 0,
                        bytes_collected: 0,
                    }
                }
            }
        }
    }

    #[doc(hidden)] pub fn same_keyed_path(a: &str, b: &str) -> bool {
        fn split(p: &str) -> Option<(&str, &str)> {
            let seg_end = |start: usize| start + p[start..].find('/').unwrap_or(p.len() - start);
            let end = p
                .rmatch_indices('/')
                .find_map(|(i, _)| {
                    let end = seg_end(i + 1);
                    (!element_path::is_unkeyed_segment(&p[i + 1..end])).then_some(end)
                })
                .or_else(|| {
                    let end = seg_end(0);
                    (!element_path::is_unkeyed_segment(&p[..end])).then_some(end)
                })?;
            Some((&p[..end], &p[end..]))
        }
        let (Some((ka, ta)), Some((kb, tb))) = (split(a), split(b)) else {
            return false;
        };
        ta == tb
            && ka
                .split('/')
                .filter(|s| !element_path::is_unkeyed_segment(s))
                .eq(kb
                    .split('/')
                    .filter(|s| !element_path::is_unkeyed_segment(s)))
    }

    #[doc(hidden)] pub use crate::runtime::selection::geom::{group_bands, pick_band_text};

    stub_fns! {
        #[doc(hidden)] pub fn range_in(ranges: &[(usize, usize, usize)], i: usize) -> Option<(usize, usize)> = ranges.iter().find(|r| r.0 == i).map(|r| (r.1, r.2));
    }
    #[inline]
    pub(crate) fn range_in_sorted(ranges: &[(usize, usize, usize)], i: usize) -> Option<(usize, usize)> {
        debug_assert!(ranges.is_sorted_by_key(|r| r.0));
        let at = ranges.partition_point(|r| r.0 < i);
        ranges.get(at).filter(|r| r.0 == i).map(|r| (r.1, r.2))
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub struct SortedSelectionRanges<'a>(&'a [(usize, usize, usize)]);
    impl<'a> SortedSelectionRanges<'a> {
        #[doc(hidden)] pub const EMPTY: Self = Self(&[]);
        #[inline] pub(crate) fn new_unchecked(ranges: &'a [(usize, usize, usize)]) -> Self { debug_assert!(ranges.is_sorted_by_key(|r| r.0)); Self(ranges) }
        #[inline] #[doc(hidden)] pub fn from_slice(ranges: &'a [(usize, usize, usize)]) -> Option<Self> { ranges.is_sorted_by_key(|r| r.0).then_some(Self(ranges)) }
        #[inline] #[doc(hidden)] pub fn as_slice(self) -> &'a [(usize, usize, usize)] { self.0 }
        #[inline] #[doc(hidden)] pub fn is_empty(self) -> bool { self.0.is_empty() }
        #[inline] #[doc(hidden)] pub fn len(self) -> usize { self.0.len() }
        #[inline] #[doc(hidden)] pub fn range_in(self, i: usize) -> Option<(usize, usize)> { range_in_sorted(self.0, i) }
    }
    stub_voids! {
        #[doc(hidden)] pub fn push_selection(_o: &mut Vec<Instance>, _sr: &mut Vec<usize>, _f: TextFlow<'_>, _a: usize, _b: usize, _or: [f32; 2], _k: f32, _fi: [f32; 4], _s: f32, _r: f32, _c: [f32; 4], _fa: [f32; 4], _j: usize);
        #[doc(hidden)] pub fn push_field_selection(_o: &mut Vec<Instance>, _sr: &mut Vec<usize>, _l: TextFlow<'_>, _a: usize, _b: usize, _or: [f32; 2], _k: f32, _fi: [f32; 4], _s: f32, _r: f32, _c: [f32; 4], _fa: [f32; 4]);
    }
}
