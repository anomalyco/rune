//! COM [`PlatformRangeCom`] implementing UI Automation's `ITextRangeProvider` over both
//! `Role::TextRun` trees (`crate::text`) and shared long-text fields (`crate::long_text`), with
//! 1-instruction static-vtable-pointer downcast rejecting foreign `ITextRangeProvider`s cleanly.

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use core::fmt::Write as _;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, RwLock, Weak};

use rune_core::com::{
    BStr, ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, base_from_slot, ffi_guard_or,
};
use rune_win32::Win32::{
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};
use rune_win32::core::{BOOL, BSTR};

use crate::long_text::{
    Text, Unit, bounding_boxes, drawn_state, highlight_in_range, is_visual_line_end, long_text,
    spelling_in_range,
};
use crate::text::{TextRange as Range, TextRangePropertyValue, WeakPosition};
use crate::{
    A11yTree, Action, ActionData, ActionRequest, NodeId, NodeRef, Role, ScrollHint, TextSelection,
};

use super::com::{
    AgileComServer, IID_IAGILE_OBJECT, ITextRangeProvider,
    ITextRangeProviderVtbl, agile_iunknown_vtbl_for_slot, drop_ftm,
};
use super::context::Context;
use super::document_search::{style_id_for_node, style_id_for_range};
use super::node::com_out_ptr;
use super::text_move::{
    State, long_endpoint, position_from_endpoint, runs, set_long_endpoint,
    uia_catch, upgrade_range,
};
use super::util::{
    AnnotationTypes, StringBuffer, Variant, WideString, bstr_from_str_max_utf16,
    element_not_available, element_not_enabled, invalid_arg, invalid_operation,
    locale_lcid_variant, range_culture_variant, reserved_not_supported_value,
};

pub(crate) struct PlatformRange {
    pub(super) context: Weak<Context>,
    pub(super) state: RwLock<State>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformRange>();
};

/// Single-interface COM server for `ITextRangeProvider` backed by [`PlatformRange`].
#[repr(C)]
pub(crate) struct PlatformRangeCom {
    vtbl: *const ITextRangeProviderVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    inner: PlatformRange,
}

// SAFETY: `PlatformRangeCom` is `#[repr(C)]` with its single `ITextRangeProviderVtbl` pointer at
// slot 0 and is heap-allocated via `Box::into_raw` with initial refcount 1.
unsafe impl ComServer for PlatformRangeCom {
    #[inline]
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == ITextRangeProvider::IID || *iid == IID_IAGILE_OBJECT {
            Some(this.cast())
        } else {
            None
        }
    }
}

// SAFETY: `PlatformRange` is `Send + Sync`, `refs` is atomic, and `ftm` is initialized to null and
// released in `Drop` via `drop_ftm`.
unsafe impl AgileComServer for PlatformRangeCom {
    #[inline]
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl Drop for PlatformRangeCom {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

static PLATFORM_RANGE_VTBL: ITextRangeProviderVtbl = ITextRangeProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformRangeCom, 0>(),
    Clone: range_clone,
    Compare: range_compare,
    CompareEndpoints: range_compare_endpoints,
    ExpandToEnclosingUnit: range_expand_to_enclosing_unit,
    FindAttribute: range_find_attribute,
    FindText: range_find_text,
    GetAttributeValue: range_get_attribute_value,
    GetBoundingRectangles: range_get_bounding_rectangles,
    GetEnclosingElement: range_get_enclosing_element,
    GetText: range_get_text,
    Move: range_move,
    MoveEndpointByUnit: range_move_endpoint_by_unit,
    MoveEndpointByRange: range_move_endpoint_by_range,
    Select: range_select,
    AddToSelection: range_add_to_selection,
    RemoveFromSelection: range_remove_from_selection,
    ScrollIntoView: range_scroll_into_view,
    GetChildren: range_get_children,
};

impl PlatformRange {
    pub(crate) fn new(context: &Weak<Context>, range: Range<'_>) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(State::Runs(range.downgrade())),
        }
    }

    /// Bytes `start..end` of long field `node`'s value.
    pub(crate) fn new_long(
        context: &Weak<Context>,
        node: NodeId,
        start: usize,
        end: usize,
    ) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(State::Long { node, start, end }),
        }
    }

    pub(crate) fn into_com(self) -> ComPtr<ITextRangeProvider> {
        let raw = Box::into_raw(Box::new(PlatformRangeCom {
            vtbl: &PLATFORM_RANGE_VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            inner: self,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `PlatformRangeCom` starting with `ITextRangeProviderVtbl`
        // and initial refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    pub(super) fn read_state(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn is_long(&self) -> bool {
        matches!(*self.read_state(), State::Long { .. })
    }

    /// Read-only snapshot of a long-text range: never writes back endpoints, so concurrent
    /// queries (`GetText`, `GetBoundingRectangles`, `GetAttributeValue`) cannot overwrite a `Move`.
    pub(super) fn long_read<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(Text<'_>, NodeRef<'_>, &Arc<Context>, usize, usize) -> ComResult<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (node_id, start, end) = match *self.read_state() {
                State::Long { node, start, end } => (node, start, end),
                State::Runs(_) | State::Mixed { .. } => return Err(invalid_arg()),
            };
            let node = tree.node_by_id(node_id).ok_or_else(element_not_available)?;
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            let start = text.clamp(start);
            let end = text.clamp(end).max(start);
            f(text, node, &context, start, end)
        })
    }

    /// Serialized mutable operation on a long-text range, holding `read_tree()` then
    /// `write_state()` (matching `Self::write`) so concurrent endpoint moves never race.
    pub(super) fn long_write<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(Text<'_>, NodeRef<'_>, &Arc<Context>, &mut usize, &mut usize) -> ComResult<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let mut state = self.write_state();
            let State::Long { node: node_id, start, end } = &mut *state else {
                return Err(invalid_arg());
            };
            let node = tree.node_by_id(*node_id).ok_or_else(element_not_available)?;
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            *start = text.clamp(*start);
            *end = text.clamp(*end).max(*start);
            f(text, node, &context, start, end)
        })
    }

    fn long_endpoints(&self) -> Option<(NodeId, usize, usize)> {
        match *self.read_state() {
            State::Long { node, start, end } => Some((node, start, end)),
            State::Runs(_) | State::Mixed { .. } => None,
        }
    }

    fn long_action(
        &self,
        action: Action,
        data: impl FnOnce(NodeRef<'_>, usize, usize) -> Option<ActionData>,
    ) -> ComResult<()> {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(Ordering::SeqCst) { return Err(element_not_enabled()); }
            let tree = context.read_tree();
            let (id, start, end) = self.long_endpoints().ok_or_else(invalid_arg)?;
            let node = tree.node_by_id(id).ok_or_else(element_not_available)?;
            if node.is_disabled() { return Err(element_not_enabled()); }
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            let start = text.clamp(start);
            let end = text.clamp(end).max(start);
            let (target_node, target_tree) = node.locate();
            let data = data(node, start, end);
            context.submit_action(tree, ActionRequest { action, target_tree, target_node, data });
            Ok(())
        })
    }

    pub(super) fn upgrade_context(&self) -> ComResult<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    fn with_tree_and_context<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(&A11yTree, &Context) -> ComResult<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            f(&tree, &context)
        })
    }

    pub(super) fn with_tree<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(&A11yTree) -> ComResult<T>,
    {
        self.with_tree_and_context(|tree, _| f(tree))
    }

    pub(super) fn upgrade_for_read<'a>(&self, tree: &'a A11yTree) -> ComResult<Range<'a>> {
        let state = self.read_state();
        upgrade_range(runs(&state)?, tree)
    }

    fn read_with_context<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(Range<'_>, &Context) -> ComResult<T>,
    {
        self.with_tree_and_context(|tree, context| f(self.upgrade_for_read(tree)?, context))
    }

    pub(super) fn read<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(Range<'_>) -> ComResult<T>,
    {
        self.read_with_context(|range, _| f(range))
    }

    pub(super) fn write<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(&mut Range<'_>) -> ComResult<T>,
    {
        self.with_tree(|tree| {
            let mut state = self.write_state();
            let mut range = upgrade_range(runs(&state)?, tree)?;
            let result = f(&mut range);
            *state = State::Runs(range.downgrade());
            result
        })
    }

    fn do_action<F>(&self, f: F) -> ComResult<()>
    where
        for<'a> F: FnOnce(Range<'a>, &A11yTree) -> ActionRequest,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(Ordering::SeqCst) { return Err(element_not_enabled()); }
            let tree = context.read_tree();
            let (range, healed) = {
                let st = self.read_state();
                super::text_move::upgrade_range_checked(runs(&st)?, &tree)?
            };
            if healed { *self.write_state() = State::Runs(range.downgrade()); }
            if range.node().is_disabled() { return Err(element_not_enabled()); }
            let request = f(range, &tree);
            context.submit_action(tree, request);
            Ok(())
        })
    }

    fn require_same_context(&self, other: &PlatformRange) -> ComResult<()> {
        if self.context.ptr_eq(&other.context) { Ok(()) } else { Err(invalid_arg()) }
    }

    fn get_attribute_value(&self, id: UIA_TEXTATTRIBUTE_ID) -> ComResult<VARIANT> {
        if let Some(res) = self.mixed_attribute_value(id) { return res; }
        if self.is_long() {
            return self.long_read(|text, node, _, start, end| {
                let val: Variant = match id {
                    UIA_IsReadOnlyAttributeId => node.is_read_only().into(),
                    UIA_StyleIdAttributeId => style_id_for_node(&node, node.id()).into(),
                    UIA_CultureAttributeId => locale_lcid_variant(node.language()),
                    UIA_CaretPositionAttributeId => {
                        let at = start;
                        let state = drawn_state(&node, text);
                        let at_hard_end = at == text.len()
                            || text.0.as_bytes().get(at) == Some(&b'\n')
                            || text.0.as_bytes().get(at..at + 2) == Some(b"\r\n");
                        let value = if at != end {
                            CaretPosition_Unknown
                        } else if text.is_start_in(at, Unit::Line, &state) {
                            CaretPosition_BeginningOfLine
                        } else if at_hard_end || is_visual_line_end(&state.lines, at) {
                            CaretPosition_EndOfLine
                        } else {
                            CaretPosition_Unknown
                        };
                        value.into()
                    }
                    UIA_AnnotationTypesAttributeId => {
                        let state = drawn_state(&node, text);
                        let err = spelling_in_range(&state.lines, text.len(), start, end);
                        let hl = highlight_in_range(&state.lines, text.len(), start, end);
                        let value = match (err, hl) {
                            (Some(is_err), Some(is_hl)) => TextRangePropertyValue::Single(annotation_types(is_err, is_hl)),
                            _ => TextRangePropertyValue::Mixed,
                        };
                        Variant::from(value)
                    }
                    _ => reserved_not_supported_value()?.into(),
                };
                Ok(val.into_raw())
            });
        }
        self.read(|range| attribute_value_for_range(&range, id))
    }
}

fn annotation_types(is_err: bool, is_hl: bool) -> Option<AnnotationTypes> {
    AnnotationTypes::from_pair(is_err.then_some(AnnotationType_SpellingError), is_hl.then_some(AnnotationType_Highlighted))
}

pub(super) fn attribute_value_for_range(range: &Range<'_>, id: UIA_TEXTATTRIBUTE_ID) -> ComResult<VARIANT> {
    {
            let val: Variant = match id {
                UIA_IsReadOnlyAttributeId => range.node().is_read_only().into(),
                UIA_StyleIdAttributeId => Variant::from(style_id_for_range(&range)),
                UIA_CultureAttributeId => range_culture_variant(range.language()),
                UIA_CaretPositionAttributeId => {
                    let mut value = CaretPosition_Unknown;
                    if range.is_degenerate() {
                        let pos = range.start();
                        if pos.is_line_start() {
                            value = CaretPosition_BeginningOfLine;
                        } else if pos.is_line_end() {
                            value = CaretPosition_EndOfLine;
                        }
                    }
                    value.into()
                }
                UIA_AnnotationTypesAttributeId => {
                    let mut found: Option<(bool, bool)> = None;
                    let mixed = range
                        .traverse_text(|node, _| {
                            let cur = (node.data().is_spelling_error(), node.is_marked_text());
                            match found {
                                Some(prev) if prev != cur => Some(()),
                                None => { found = Some(cur); None }
                                _ => None,
                            }
                        })
                        .is_some();
                    let value = if mixed {
                        TextRangePropertyValue::Mixed
                    } else {
                        let (is_err, is_hl) = found.unwrap_or_else(|| {
                            (range.start().inner_node().data().is_spelling_error(), range.start().inner_node().is_marked_text())
                        });
                        TextRangePropertyValue::Single(annotation_types(is_err, is_hl))
                    };
                    Variant::from(value)
                }
                _ => reserved_not_supported_value()?.into(),
            };
            Ok(val.into_raw())
    }
}

impl PlatformRange {
    fn get_bounding_rectangles(&self) -> ComResult<*mut SAFEARRAY> {
        if let Some(res) = self.mixed_bounding_rects() { return res; }
        if self.is_long() {
            return self.long_read(|text, node, context, start, end| {
                super::embedded::pack_bounding_rects(bounding_boxes(&node, text, start, end), context)
            });
        }
        self.read_with_context(|range, context| {
            super::embedded::pack_bounding_rects(range.bounding_boxes(), context)
        })
    }

    fn get_text(&self, max_length: i32) -> ComResult<BStr> {
        if max_length < -1 { return Err(invalid_arg()); }
        if let Some(res) = self.mixed_get_text(max_length) { return res; }
        let mask_to_bstr = |count: usize| -> ComResult<BStr> {
            let cap = if max_length == -1 { count } else { count.min(max_length as usize) };
            let mut buffer = StringBuffer::acquire();
            buffer.clear();
            buffer.extend(core::iter::repeat_n(crate::tree::PASSWORD_MASKING_CHARACTER as u16, cap));
            BStr::from_wide(&buffer)
        };
        if self.is_long() {
            return self.long_read(|text, node, _, start, end| {
                let slice = text.slice(start, end);
                if node.is_password_input() {
                    return mask_to_bstr(slice.chars().count());
                }
                bstr_from_str_max_utf16(slice, max_length)
            });
        }
        self.read(|range| {
            if range.node().is_password_input() {
                // Mask unconditionally: `text_runs_need_masking` treats single- and repeated-char
                // passwords (e.g. "a", "aaa") as already masked, which would leak plaintext.
                let mut count = 0usize;
                if !range.is_degenerate() {
                    let (r_start, r_end) = (range.start, range.end);
                    range.traverse_text(|run, s| {
                        if !s.is_empty() {
                            let len = run.data().character_lengths().len();
                            let s_idx = if run.id() == r_start.node.id() { r_start.character_index.min(len) } else { 0 };
                            let e_idx = if run.id() == r_end.node.id() { r_end.character_index.min(len) } else { len };
                            count += e_idx.saturating_sub(s_idx);
                        }
                        None::<()>
                    });
                }
                return mask_to_bstr(count);
            }
            let mut buffer = StringBuffer::acquire();
            let mut result = WideString::new(&mut buffer);
            write_range_text(&range, &mut result);
            result.to_bstr_max(max_length)
        })
    }

    pub(super) fn move_endpoint_by_range(
        &self,
        endpoint: TextPatternRangeEndpoint,
        other: &PlatformRange,
        other_endpoint: TextPatternRangeEndpoint,
    ) -> ComResult<()> {
        self.require_same_context(other)?;
        if let Some(res) = self.mixed_move_endpoint_by_range(endpoint, other, other_endpoint) { return res; }
        if self.is_long() || other.is_long() {
            let mine_ctx = self.upgrade_context()?;
            let their_ctx = other.upgrade_context()?;
            if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                return Err(invalid_arg());
            }
            if !matches!(endpoint, TextPatternRangeEndpoint_Start | TextPatternRangeEndpoint_End) {
                return Err(invalid_arg());
            }
            let Some(mine) = self.long_endpoints() else {
                return Err(invalid_arg());
            };
            let Some((node, a, b)) =
                (if ptr::eq(self, other) { Some(mine) } else { other.long_endpoints() })
            else {
                return Err(invalid_arg());
            };
            if node != mine.0 {
                return Err(invalid_arg());
            }
            long_endpoint(a, b, other_endpoint)?;
            return self.long_write(|text, _, _, start, end| {
                let (s, e) = if ptr::eq(self, other) {
                    (*start, *end)
                } else {
                    let s = text.clamp(a);
                    (s, text.clamp(b).max(s))
                };
                set_long_endpoint(start, end, endpoint, long_endpoint(s, e, other_endpoint)?);
                Ok(())
            });
        }
        self.with_tree(|tree| {
            let other_range = other.upgrade_for_read(tree)?;
            let mut state = self.write_state();
            let range = upgrade_range(runs(&state)?, tree)?;
            if range.node().id() != other_range.node().id() {
                return Err(invalid_arg());
            }
            let pos = position_from_endpoint(&other_range, other_endpoint)?;
            *state = super::embedded::set_run_endpoint_state(tree, range, endpoint, pos)?;
            Ok(())
        })
    }

    fn select(&self) -> ComResult<()> {
        if let Some(res) = self.mixed_select() { return res; }
        if self.is_long() {
            return self.long_action(Action::SetTextSelection, |node, start, end| {
                let (id, _) = node.locate();
                let at = |character_index| WeakPosition { node: id, character_index };
                Some(ActionData::SetTextSelection(TextSelection {
                    anchor: at(start),
                    focus: at(end),
                }))
            });
        }
        self.do_action(|range, tree| {
            let (target_node, target_tree) = tree.locate_node(range.node().id()).unwrap();
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(range.to_text_selection())),
            }
        })
    }

    fn scroll_into_view(&self, align_to_top: bool) -> ComResult<()> {
        if let Some(res) = self.mixed_scroll_into_view(align_to_top) { return res; }
        if self.is_long() {
            return self.long_action(Action::ScrollIntoView, |_, _, _| None);
        }
        self.do_action(|range, tree| {
            let position = if align_to_top { range.start() } else { range.end() };
            let (target_node, target_tree) =
                tree.locate_node(position.inner_node().id()).unwrap();
            ActionRequest {
                action: Action::ScrollIntoView,
                target_tree,
                target_node,
                data: Some(ActionData::ScrollHint(if align_to_top {
                    ScrollHint::TopEdge
                } else {
                    ScrollHint::BottomEdge
                })),
            }
        })
    }
}

impl Clone for PlatformRange {
    fn clone(&self) -> Self {
        PlatformRange {
            context: self.context.clone(),
            state: RwLock::new(self.read_state().clone()),
        }
    }
}

/// # Safety
/// `*this` must be a non-null slot-0 pointer to a live `PlatformRangeCom` that remains alive for
/// the duration of the returned borrow.
#[inline]
unsafe fn range_self(this: &*mut c_void) -> &PlatformRange {
    // SAFETY: Caller verified `*this` is a non-null slot-0 `PlatformRangeCom` pointer.
    unsafe { &(*base_from_slot::<PlatformRangeCom, 0>(*this)).inner }
}

/// Checked 1-instruction static-vtable-pointer downcast rejecting null and any foreign
/// `ITextRangeProvider` implementation with `E_INVALIDARG`.
///
/// # Safety
/// If `*other` is non-null, it must point to a valid live COM interface whose first word is a
/// readable vtable pointer and remain alive for the duration of the returned borrow.
unsafe fn downcast_range(other: &*mut c_void) -> ComResult<&PlatformRange> {
    let raw = *other;
    if raw.is_null() {
        return Err(invalid_arg());
    }
    // SAFETY: Caller guarantees non-null `raw` is a live COM interface pointer.
    let vtbl = unsafe { *raw.cast::<*const ITextRangeProviderVtbl>() };
    if !ptr::eq(vtbl, &raw const PLATFORM_RANGE_VTBL) {
        return Err(invalid_arg());
    }
    // SAFETY: Matching `PLATFORM_RANGE_VTBL` proves `raw` points to a live `PlatformRangeCom`.
    Ok(unsafe { &(*raw.cast::<PlatformRangeCom>()).inner })
}

// ---------------------------------------------------------------------------
// ITextRangeProvider COM thunks (all unwind-guarded)
// ---------------------------------------------------------------------------

/// # Safety
/// Non-null `this` must be a live `PlatformRangeCom` slot-0 pointer; non-null `ret_val` must be
/// aligned and valid for writes of `T`.
#[inline]
unsafe fn range_out<T: Copy>(
    this: *mut c_void,
    ret_val: *mut T,
    init: T,
    f: impl FnOnce(&PlatformRange) -> ComResult<T>,
) -> HResult {
    let body = || {
        // SAFETY: `com_out_ptr` checked `this` non-null; caller guarantees it is live.
        f(unsafe { range_self(&this) })
    };
    // SAFETY: Caller guarantees non-null `ret_val` is aligned and writable for `T`.
    unsafe { com_out_ptr(this, ret_val, init, body) }
}

/// # Safety
/// Non-null `this` must be a live `PlatformRangeCom` slot-0 pointer.
#[inline]
unsafe fn range_void(this: *mut c_void, f: impl FnOnce(&PlatformRange) -> ComResult<()>) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` was checked non-null; caller guarantees it is live.
        f(unsafe { range_self(&this) })
    })
}

unsafe extern "system" fn range_clone(this: *mut c_void, ret_val: *mut *mut c_void) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe {
        range_out(this, ret_val, ptr::null_mut(), |me| {
            me.upgrade_context().ok();
            Ok(me.clone().into_com().into_raw())
        })
    }
}

unsafe extern "system" fn range_compare(this: *mut c_void, other: *mut c_void, ret_val: *mut BOOL) -> HResult {
    let body = |me: &PlatformRange| {
        // SAFETY: COM caller guarantees non-null `other` is a valid live `ITextRangeProvider`.
        let other = unsafe { downcast_range(&other) }?;
        Ok(i32::from(me.compare(other)?))
    };
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer and `ret_val` is writable when non-null.
    unsafe { range_out(this, ret_val, 0, body) }
}

unsafe extern "system" fn range_compare_endpoints(
    this: *mut c_void,
    endpoint: TextPatternRangeEndpoint,
    other: *mut c_void,
    other_endpoint: TextPatternRangeEndpoint,
    ret_val: *mut i32,
) -> HResult {
    let body = |me: &PlatformRange| {
        // SAFETY: COM caller guarantees non-null `other` is a valid live `ITextRangeProvider`.
        let other = unsafe { downcast_range(&other) }?;
        me.compare_endpoints(endpoint, other, other_endpoint)
    };
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer and `ret_val` is writable when non-null.
    unsafe { range_out(this, ret_val, 0, body) }
}

unsafe extern "system" fn range_expand_to_enclosing_unit(this: *mut c_void, unit: TextUnit) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_void(this, |me| me.expand_to_enclosing_unit(unit)) }
}

unsafe extern "system" fn range_find_attribute(
    this: *mut c_void, id: UIA_TEXTATTRIBUTE_ID, value: VARIANT, backward: BOOL, ret_val: *mut *mut c_void,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer; `value` is a valid caller-owned `[in] VARIANT`.
    unsafe { range_out(this, ret_val, ptr::null_mut(), |me| me.find_attribute(id, &value, backward != 0)) }
}

unsafe extern "system" fn range_find_text(
    this: *mut c_void, text: BSTR, backward: BOOL, ignore_case: BOOL, ret_val: *mut *mut c_void,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer; `text` is null or a valid caller-owned `[in] BSTR`.
    unsafe { range_out(this, ret_val, ptr::null_mut(), |me| me.find_text(text, backward != 0, ignore_case != 0)) }
}

unsafe extern "system" fn range_get_attribute_value(
    this: *mut c_void, id: UIA_TEXTATTRIBUTE_ID, ret_val: *mut VARIANT,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, VARIANT::default(), |me| me.get_attribute_value(id)) }
}

unsafe extern "system" fn range_get_bounding_rectangles(
    this: *mut c_void, ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, ptr::null_mut(), |me| me.get_bounding_rectangles()) }
}

unsafe extern "system" fn range_get_enclosing_element(
    this: *mut c_void, ret_val: *mut *mut c_void,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, ptr::null_mut(), |me| Ok(me.get_enclosing_element()?.into_raw())) }
}

pub(super) fn write_range_text(range: &Range<'_>, result: &mut WideString<'_>) {
    let root_id = range.node().id();
    let owner_of = |run: &NodeRef<'_>| {
        use Role::*;
        core::iter::successors(run.parent(), NodeRef::parent).try_fold(None, |c, n| {
            let (id, r) = (n.id(), n.role());
            if id == root_id || !matches!(r, Link | TextRun | Code) {
                let h = matches!(r, Label | Paragraph | Heading | ListItem | Cell | GridCell)
                    || matches!(r, ColumnHeader | RowHeader | Definition | Term | Link);
                return Err(c.filter(|_| !h).unwrap_or(id));
            }
            Ok(if r == Code { c.or(Some(id)) } else { c }.filter(|_| r != Link))
        })
    };
    let (mut prev_owner, mut prev_id, mut prev_next, mut ended_nl) = (None, None, None, false);
    range.traverse_text(|run, s| {
        if s.is_empty() { return None; }
        let id = run.id();
        let owner = owner_of(run).map_or_else(core::convert::identity, |c| c.unwrap_or(root_id));
        let same_line = prev_id.is_some_and(|p| prev_next == Some(id) || run.data().previous_on_line() == Some(p));
        if !same_line && prev_owner.is_some_and(|po| po != owner) && !ended_nl { result.write_char('\n').unwrap(); }
        result.write_str(s).unwrap();
        (prev_owner, prev_id, prev_next, ended_nl) = (Some(owner), Some(id), run.data().next_on_line(), s.ends_with(['\n', '\r']));
        None::<()>
    });
}

unsafe extern "system" fn range_get_text(this: *mut c_void, max_length: i32, ret_val: *mut BSTR) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, ptr::null(), |me| Ok(me.get_text(max_length)?.into_raw())) }
}

unsafe extern "system" fn range_move(
    this: *mut c_void, unit: TextUnit, count: i32, ret_val: *mut i32,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, 0, |me| me.move_unit(unit, count)) }
}

unsafe extern "system" fn range_move_endpoint_by_unit(
    this: *mut c_void, endpoint: TextPatternRangeEndpoint, unit: TextUnit, count: i32, ret_val: *mut i32,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_out(this, ret_val, 0, |me| me.move_endpoint_by_unit(endpoint, unit, count)) }
}

unsafe extern "system" fn range_move_endpoint_by_range(
    this: *mut c_void, endpoint: TextPatternRangeEndpoint, other: *mut c_void, other_endpoint: TextPatternRangeEndpoint,
) -> HResult {
    let body = |me: &PlatformRange| {
        // SAFETY: COM caller guarantees non-null `other` is a valid live `ITextRangeProvider`.
        let other = unsafe { downcast_range(&other) }?;
        me.move_endpoint_by_range(endpoint, other, other_endpoint)
    };
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_void(this, body) }
}

unsafe extern "system" fn range_select(this: *mut c_void) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_void(this, PlatformRange::select) }
}

unsafe extern "system" fn range_add_to_selection(this: *mut c_void) -> HResult {
    if this.is_null() { HResult::E_POINTER } else { invalid_operation() }
}

unsafe extern "system" fn range_remove_from_selection(this: *mut c_void) -> HResult {
    if this.is_null() { HResult::E_POINTER } else { invalid_operation() }
}

unsafe extern "system" fn range_scroll_into_view(this: *mut c_void, align_to_top: BOOL) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer.
    unsafe { range_void(this, |me| me.scroll_into_view(align_to_top != 0)) }
}

unsafe extern "system" fn range_get_children(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    // SAFETY: `this` is a COM `PlatformRangeCom` slot-0 pointer and `ret_val` is writable when non-null.
    unsafe { range_out(this, ret_val, ptr::null_mut(), PlatformRange::get_children) }
}