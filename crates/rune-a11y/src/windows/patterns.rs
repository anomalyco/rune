//! Static UIA control-pattern COM vtables (slots 3..=17 of [`super::node::PlatformNodeCom`]),
//! pattern availability dispatch, and pattern property-change diffing.

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use core::ptr;
use core::slice;

use rune_core::com::{ComPtr, ComResult, HResult, base_from_slot, ffi_guard_or};
use rune_win32::Win32::{System::Com::SAFEARRAY, UI::Accessibility::*};
use rune_win32::core::{BOOL, BSTR, PCWSTR};

use crate::{Action, ActionData, ActionRequest, Role, common_filter as filter};

use super::com::*;
use super::node::{PlatformNode, PlatformNodeCom, com_out_ptr};
use super::table_scroll::{
    cell_column_headers, cell_row_headers, containing_grid, grid_item, providers_safe_array,
    table_headers,
};
use super::util::{
    QueuedEvent, StringBuffer, element_not_available, element_not_enabled, invalid_operation,
    not_supported, safe_array_from_com_slice,
};
use super::wrapper::{NodeWrapper, enqueue_property_change, long_value_unchanged, value_pattern_forbidden};

/// # Safety
/// `*this` must be a non-null slot-`SLOT` interface pointer inside a live `PlatformNodeCom` that
/// remains alive for the duration of the returned borrow.
#[inline]
unsafe fn node_at_slot<const SLOT: usize>(this: &*mut c_void) -> &PlatformNode {
    // SAFETY: Caller verified `*this` is a non-null slot-`SLOT` pointer inside a live `PlatformNodeCom`.
    unsafe { &(*base_from_slot::<PlatformNodeCom, SLOT>(*this)).inner }
}

fn read_pattern_prop<T>(
    node: &PlatformNode,
    pattern_id: UIA_PATTERN_ID,
    get: impl FnOnce(&mut NodeWrapper<'_>) -> T,
) -> ComResult<T> {
    node.resolve_with_context(|node, context| {
        if !node.is_root() || pattern_id == UIA_ScrollPatternId { context.mark_tree_traversed(); }
        let mut buffer = StringBuffer::acquire();
        let mut wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
        Ok(get(&mut wrapper))
    })
}

macro_rules! prop_getter {
    ($fn_name:ident, $slot:literal, $pattern_id:ident, $getter:ident, bool) => {
        unsafe extern "system" fn $fn_name(this: *mut c_void, ret_val: *mut BOOL) -> HResult {
            let body = || {
                // SAFETY: `this` is non-null slot `$slot` of a live `PlatformNodeCom`.
                read_pattern_prop(unsafe { node_at_slot::<$slot>(&this) }, $pattern_id, |w| {
                    i32::from(w.$getter())
                })
            };
            // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
            unsafe { com_out_ptr(this, ret_val, 0, body) }
        }
    };
    ($fn_name:ident, $slot:literal, $pattern_id:ident, $getter:ident, $out_ty:ty) => {
        unsafe extern "system" fn $fn_name(this: *mut c_void, ret_val: *mut $out_ty) -> HResult {
            let body = || {
                // SAFETY: `this` is non-null slot `$slot` of a live `PlatformNodeCom`.
                read_pattern_prop(unsafe { node_at_slot::<$slot>(&this) }, $pattern_id, |w| {
                    w.$getter()
                })
            };
            // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
            unsafe { com_out_ptr(this, ret_val, Default::default(), body) }
        }
    };
}

macro_rules! void_thunk {
    ($fn_name:ident, $slot:literal, |$node:ident| $body:expr) => {
        unsafe extern "system" fn $fn_name(this: *mut c_void) -> HResult {
            if this.is_null() {
                return HResult::E_POINTER;
            }
            ffi_guard_or(element_not_available(), || {
                // SAFETY: `this` is non-null slot `$slot` of a live `PlatformNodeCom`.
                let $node = unsafe { node_at_slot::<$slot>(&this) };
                $body
            })
        }
    };
}

impl PlatformNode {
    pub(crate) fn pattern_supported(&self, pattern_id: UIA_PATTERN_ID) -> ComResult<bool> {
        let (supported, wake) = self.resolve_with_context(|node, context| {
            if !node.is_root() { context.mark_tree_traversed(); }
            let mut buffer = StringBuffer::acquire();
            let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
            let supported = match pattern_id {
                UIA_TableItemPatternId => wrapper.is_table_item_pattern_supported(),
                UIA_TablePatternId => wrapper.is_table_pattern_supported(),
                UIA_GridItemPatternId => wrapper.is_grid_item_pattern_supported(),
                UIA_GridPatternId => wrapper.is_grid_pattern_supported(),
                UIA_TogglePatternId => wrapper.is_toggle_pattern_supported(),
                UIA_InvokePatternId => wrapper.is_invoke_pattern_supported(),
                UIA_ValuePatternId => wrapper.is_value_pattern_supported(),
                UIA_RangeValuePatternId => wrapper.is_range_value_pattern_supported(),
                UIA_ScrollPatternId => wrapper.is_scroll_pattern_supported(),
                UIA_ScrollItemPatternId => wrapper.is_scroll_item_pattern_supported(),
                UIA_SelectionItemPatternId => wrapper.is_selection_item_pattern_supported(),
                UIA_SelectionPatternId => wrapper.is_selection_pattern_supported(),
                UIA_TextPatternId | UIA_TextPattern2Id => wrapper.is_text_pattern_supported(),
                UIA_TextChildPatternId => wrapper.is_text_child_pattern_supported(),
                UIA_ExpandCollapsePatternId => wrapper.is_expand_collapse_pattern_supported(),
                UIA_WindowPatternId => wrapper.is_window_pattern_supported(),
                _ => false,
            };
            let wake = wrapper.should_wake_text_runs(pattern_id, context).then(|| std::sync::Arc::clone(context));
            Ok((supported, wake))
        })?;
        if let Some(context) = wake { context.note_text_pattern_requested(); }
        Ok(supported)
    }

    pub(super) fn set_value(&self, text: String) -> ComResult<()> {
        self.do_complex_action(move |node, target_node, target_tree| {
            if value_pattern_forbidden(node.role()) {
                return Err(not_supported());
            }
            if node.is_disabled() || node.is_read_only() {
                return Err(element_not_enabled());
            }
            Ok(Some(ActionRequest {
                action: Action::SetValue,
                target_tree,
                target_node,
                data: Some(ActionData::Value(text.into())),
            }))
        })
    }

    pub(super) fn set_range_value(&self, value: f64) -> ComResult<()> {
        if !value.is_finite() {
            return Err(HResult::E_INVALIDARG);
        }
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() || node.is_read_only() {
                return Err(element_not_enabled());
            }
            let min = node.min_numeric_value().filter(|v| v.is_finite());
            let max = node.max_numeric_value().filter(|v| v.is_finite());
            let out_of_range = match (min, max) {
                (Some(lo), Some(hi)) => lo <= hi && (value < lo || value > hi),
                (Some(lo), None) => value < lo,
                (None, Some(hi)) => value > hi,
                (None, None) => false,
            };
            if out_of_range {
                return Err(HResult::E_INVALIDARG);
            }
            Ok(Some(ActionRequest {
                action: Action::SetValue,
                target_tree,
                target_node,
                data: Some(ActionData::NumericValue(value)),
            }))
        })
    }
}

macro_rules! diff_pattern_props {
    ($self:ident, $old:ident, $queue:ident, $element:ident, $(
        ($is_supported:ident, [ $(($prop_id:ident, $getter:ident)),* $(,)? ])
    ),* $(,)?) => {
        $(
            if $self.$is_supported() && $old.$is_supported() {
                $(
                    if !(stringify!($getter) == "value" && long_value_unchanged($self.node, $old.node)) {
                        let old_value = $old.$getter();
                        let new_value = $self.$getter();
                        if old_value != new_value {
                            enqueue_property_change(
                                $queue,
                                $element,
                                $prop_id,
                                old_value.into(),
                                new_value.into(),
                            );
                        }
                    }
                )*
            }
        )*
    };
}

impl NodeWrapper<'_> {
    pub(crate) fn enqueue_pattern_property_changes(
        &mut self,
        queue: &mut Vec<QueuedEvent>,
        element: &ComPtr<IRawElementProviderSimple>,
        old: &mut NodeWrapper<'_>,
    ) {
        diff_pattern_props!(
            self, old, queue, element,
            (is_table_pattern_supported, [(UIA_TableRowOrColumnMajorPropertyId, table_row_or_column_major)]),
            (is_grid_item_pattern_supported, [
                (UIA_GridItemRowPropertyId, grid_row),
                (UIA_GridItemColumnPropertyId, grid_column),
                (UIA_GridItemRowSpanPropertyId, grid_row_span),
                (UIA_GridItemColumnSpanPropertyId, grid_column_span),
            ]),
            (is_grid_pattern_supported, [
                (UIA_GridRowCountPropertyId, grid_row_count),
                (UIA_GridColumnCountPropertyId, grid_column_count),
            ]),
            (is_toggle_pattern_supported, [(UIA_ToggleToggleStatePropertyId, toggle_state)]),
            (is_value_pattern_supported, [
                (UIA_ValueValuePropertyId, value),
                (UIA_ValueIsReadOnlyPropertyId, is_read_only),
            ]),
            (is_range_value_pattern_supported, [
                (UIA_RangeValueValuePropertyId, numeric_value),
                (UIA_RangeValueIsReadOnlyPropertyId, is_read_only),
                (UIA_RangeValueMinimumPropertyId, min_numeric_value),
                (UIA_RangeValueMaximumPropertyId, max_numeric_value),
                (UIA_RangeValueSmallChangePropertyId, numeric_value_step),
                (UIA_RangeValueLargeChangePropertyId, numeric_value_step),
            ]),
            (is_scroll_pattern_supported, [
                (UIA_ScrollHorizontalScrollPercentPropertyId, horizontal_scroll_percent),
                (UIA_ScrollVerticalScrollPercentPropertyId, vertical_scroll_percent),
                (UIA_ScrollHorizontalViewSizePropertyId, horizontal_view_size),
                (UIA_ScrollVerticalViewSizePropertyId, vertical_view_size),
                (UIA_ScrollHorizontallyScrollablePropertyId, is_horizontally_scrollable),
                (UIA_ScrollVerticallyScrollablePropertyId, is_vertically_scrollable),
            ]),
            (is_selection_pattern_supported, [
                (UIA_SelectionCanSelectMultiplePropertyId, is_multiselectable),
                (UIA_SelectionIsSelectionRequiredPropertyId, is_required),
            ]),
            (is_expand_collapse_pattern_supported, [(UIA_ExpandCollapseExpandCollapseStatePropertyId, expand_collapse_state)]),
            (is_window_pattern_supported, [(UIA_WindowIsModalPropertyId, is_modal)]),
        );
    }
}

// Slot 3: IToggleProvider
pub(crate) static VTBL_TOGGLE: IToggleProviderVtbl = IToggleProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 3>(),
    Toggle: toggle_toggle,
    ToggleState: toggle_state,
};
void_thunk!(toggle_toggle, 3, |n| n.click());
prop_getter!(toggle_state, 3, UIA_TogglePatternId, toggle_state, ToggleState);

// Slot 4: IInvokeProvider
pub(crate) static VTBL_INVOKE: IInvokeProviderVtbl = IInvokeProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 4>(),
    Invoke: invoke_invoke,
};
void_thunk!(invoke_invoke, 4, |n| n.click());

// Slot 5: IValueProvider
pub(crate) static VTBL_VALUE: IValueProviderVtbl = IValueProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 5>(),
    SetValue: value_set_value,
    Value: value_get_value,
    IsReadOnly: value_is_read_only,
};

unsafe extern "system" fn value_set_value(this: *mut c_void, value: PCWSTR) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    if value.is_null() {
        return HResult::E_INVALIDARG;
    }
    ffi_guard_or(element_not_available(), || {
        let mut len = 0usize;
        // SAFETY: COM passes a valid NUL-terminated UTF-16 `PCWSTR` to `SetValue`.
        while unsafe { *value.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `value` points to `len` readable UTF-16 code units.
        let text = String::from_utf16(unsafe { slice::from_raw_parts(value, len) })
            .map_err(|_| HResult::E_INVALIDARG)?;
        // SAFETY: `this` is non-null slot 5 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<5>(&this) }
            .set_value(text)
    })
}

unsafe extern "system" fn value_get_value(this: *mut c_void, ret_val: *mut BSTR) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 5 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<5>(&this) }.resolve_with_context(|node, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let mut buffer = StringBuffer::acquire();
            let mut wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
            if !wrapper.is_value_pattern_supported() {
                return Err(not_supported());
            }
            Ok(wrapper.value().to_bstr()?.into_raw())
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null(), body) }
}
unsafe extern "system" fn value_is_read_only(this: *mut c_void, ret_val: *mut BOOL) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 5 of a live `PlatformNodeCom`.
        read_pattern_prop(unsafe { node_at_slot::<5>(&this) }, UIA_ValuePatternId, |w| {
            w.is_value_pattern_supported().then(|| i32::from(w.is_read_only()))
        })?
        .ok_or_else(not_supported)
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, 0, body) }
}

// Slot 6: IRangeValueProvider
pub(crate) static VTBL_RANGE_VALUE: IRangeValueProviderVtbl = IRangeValueProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 6>(),
    SetValue: range_set_value,
    Value: range_value,
    IsReadOnly: range_is_read_only,
    Maximum: range_maximum,
    Minimum: range_minimum,
    LargeChange: range_large_change,
    SmallChange: range_small_change,
};

unsafe extern "system" fn range_set_value(this: *mut c_void, value: f64) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` is non-null slot 6 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<6>(&this) }
            .set_range_value(value)
    })
}
prop_getter!(range_value, 6, UIA_RangeValuePatternId, numeric_value, f64);
prop_getter!(range_is_read_only, 6, UIA_RangeValuePatternId, is_read_only, bool);
prop_getter!(range_maximum, 6, UIA_RangeValuePatternId, max_numeric_value, f64);
prop_getter!(range_minimum, 6, UIA_RangeValuePatternId, min_numeric_value, f64);
prop_getter!(range_large_change, 6, UIA_RangeValuePatternId, numeric_value_step, f64);
prop_getter!(range_small_change, 6, UIA_RangeValuePatternId, numeric_value_step, f64);

// Slot 7: IScrollProvider
pub(crate) static VTBL_SCROLL: IScrollProviderVtbl = IScrollProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 7>(),
    Scroll: scroll_scroll,
    SetScrollPercent: scroll_set_scroll_percent,
    HorizontalScrollPercent: scroll_horizontal_scroll_percent,
    VerticalScrollPercent: scroll_vertical_scroll_percent,
    HorizontalViewSize: scroll_horizontal_view_size,
    VerticalViewSize: scroll_vertical_view_size,
    HorizontallyScrollable: scroll_horizontally_scrollable,
    VerticallyScrollable: scroll_vertically_scrollable,
};

unsafe extern "system" fn scroll_scroll(
    this: *mut c_void,
    h: ScrollAmount,
    v: ScrollAmount,
) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` is non-null slot 7 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<7>(&this) }.scroll(h, v)
    })
}

unsafe extern "system" fn scroll_set_scroll_percent(this: *mut c_void, h: f64, v: f64) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` is non-null slot 7 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<7>(&this) }.set_scroll_percent(h, v)
    })
}
prop_getter!(scroll_horizontal_scroll_percent, 7, UIA_ScrollPatternId, horizontal_scroll_percent, f64);
prop_getter!(scroll_vertical_scroll_percent, 7, UIA_ScrollPatternId, vertical_scroll_percent, f64);
prop_getter!(scroll_horizontal_view_size, 7, UIA_ScrollPatternId, horizontal_view_size, f64);
prop_getter!(scroll_vertical_view_size, 7, UIA_ScrollPatternId, vertical_view_size, f64);
prop_getter!(scroll_horizontally_scrollable, 7, UIA_ScrollPatternId, is_horizontally_scrollable, bool);
prop_getter!(scroll_vertically_scrollable, 7, UIA_ScrollPatternId, is_vertically_scrollable, bool);

// Slot 8: IScrollItemProvider
pub(crate) static VTBL_SCROLL_ITEM: IScrollItemProviderVtbl = IScrollItemProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 8>(),
    ScrollIntoView: scroll_item_scroll_into_view,
};
void_thunk!(scroll_item_scroll_into_view, 8, |n| {
    n.do_complex_action(|_node, target_node, target_tree| {
        Ok(Some(ActionRequest { action: Action::ScrollIntoView, target_tree, target_node, data: None }))
    })
});

// Slot 9: ISelectionItemProvider
pub(crate) static VTBL_SELECTION_ITEM: ISelectionItemProviderVtbl = ISelectionItemProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 9>(),
    Select: sel_item_select,
    AddToSelection: sel_item_add_to_selection,
    RemoveFromSelection: sel_item_remove_from_selection,
    IsSelected: sel_item_is_selected,
    SelectionContainer: sel_item_selection_container,
};
void_thunk!(sel_item_select, 9, |n| n.set_selected(true));
void_thunk!(sel_item_add_to_selection, 9, |n| n.set_selected(true));
void_thunk!(sel_item_remove_from_selection, 9, |n| n.set_selected(false));

unsafe extern "system" fn sel_item_is_selected(this: *mut c_void, ret_val: *mut BOOL) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 9 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<9>(&this) }.resolve(|node| {
            let mut buffer = StringBuffer::acquire();
            let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
            Ok(i32::from(wrapper.is_selected()))
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, 0, body) }
}

unsafe extern "system" fn sel_item_selection_container(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 9 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<9>(&this) }.resolve_with_context(|node, context| {
            match node.selection_container(&filter) {
                Some(c) => Ok(context.get_or_create_platform_node(c.id())?.into_simple().into_raw()),
                None => Err(HResult::E_FAIL),
            }
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

// Slot 10: ISelectionProvider
pub(crate) static VTBL_SELECTION: ISelectionProviderVtbl = ISelectionProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 10>(),
    GetSelection: sel_get_selection,
    CanSelectMultiple: sel_can_select_multiple,
    IsSelectionRequired: sel_is_selection_required,
};

unsafe extern "system" fn sel_get_selection(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 10 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<10>(&this) }.resolve_with_context(|node, context| {
            let mut selection = Vec::new();
            for item in node.items(&filter).filter(|i| i.is_selected() == Some(true)) {
                selection.push(context.get_or_create_platform_node(item.id())?.into_unknown());
            }
            safe_array_from_com_slice(&selection)
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}
prop_getter!(sel_can_select_multiple, 10, UIA_SelectionPatternId, is_multiselectable, bool);
prop_getter!(sel_is_selection_required, 10, UIA_SelectionPatternId, is_required, bool);

// Slot 11: ITextProvider2 (inherits ITextProvider; serves both IIDs)
pub(crate) static VTBL_TEXT2: ITextProvider2Vtbl = ITextProvider2Vtbl {
    base: ITextProviderVtbl {
        base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 11>(),
        GetSelection: text_get_selection,
        GetVisibleRanges: text_get_visible_ranges,
        RangeFromChild: text_range_from_child,
        RangeFromPoint: text_range_from_point,
        DocumentRange: text_document_range,
        SupportedTextSelection: text_supported_selection,
    },
    RangeFromAnnotation: text_range_from_annotation,
    GetCaretRange: text_get_caret_range,
};

unsafe extern "system" fn text_get_selection(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<11>(&this) }.text_get_selection()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_get_visible_ranges(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<11>(&this) }.text_get_visible_ranges()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_range_from_child(
    this: *mut c_void,
    child: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`, and `child` is null or a
        // live `IRawElementProviderSimple` pointer for the duration of this call.
        Ok(unsafe { node_at_slot::<11>(&this).text_range_from_child(child) }?.into_raw())
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_range_from_point(
    this: *mut c_void,
    point: UiaPoint,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        let node = unsafe { node_at_slot::<11>(&this) };
        Ok(node.text_range_from_point(&point)?.into_raw())
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_document_range(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        let node = unsafe { node_at_slot::<11>(&this) };
        Ok(node.text_document_range()?.into_raw())
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_supported_selection(
    this: *mut c_void,
    ret_val: *mut SupportedTextSelection,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<11>(&this) }.text_supported_selection()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, 0, body) }
}

unsafe extern "system" fn text_range_from_annotation(
    this: *mut c_void,
    _annotation: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), || Err(not_supported())) }
}

unsafe extern "system" fn text_get_caret_range(
    this: *mut c_void,
    is_active: *mut BOOL,
    ret_val: *mut *mut c_void,
) -> HResult {
    if !is_active.is_null() {
        // SAFETY: COM caller guarantees non-null `is_active` is aligned and writable for `BOOL`.
        unsafe { is_active.write(0) };
    }
    if !ret_val.is_null() {
        // SAFETY: COM caller guarantees non-null `ret_val` is aligned and writable for `*mut c_void`.
        unsafe { ret_val.write(ptr::null_mut()) };
    }
    if ret_val.is_null() || is_active.is_null() || this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` is non-null slot 11 of a live `PlatformNodeCom`.
        let node = unsafe { node_at_slot::<11>(&this) };
        let mut active: BOOL = 0;
        // SAFETY: `active` is a valid aligned writable local `BOOL`.
        let range = unsafe { node.text_get_caret_range(&mut active) }?;
        // SAFETY: `is_active` and `ret_val` were checked non-null and are writable per COM ABI.
        unsafe {
            is_active.write(active);
            ret_val.write(range.into_raw());
        }
        Ok(())
    })
}

// Slot 12: IExpandCollapseProvider
pub(crate) static VTBL_EXPAND_COLLAPSE: IExpandCollapseProviderVtbl =
    IExpandCollapseProviderVtbl {
        base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 12>(),
        Expand: expand_expand,
        Collapse: expand_collapse,
        ExpandCollapseState: expand_state,
    };
void_thunk!(expand_expand, 12, |n| n.set_expanded(true));
void_thunk!(expand_collapse, 12, |n| n.set_expanded(false));
prop_getter!(expand_state, 12, UIA_ExpandCollapsePatternId, expand_collapse_state, ExpandCollapseState);

// Slot 13: IWindowProvider
pub(crate) static VTBL_WINDOW: IWindowProviderVtbl = IWindowProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 13>(),
    SetVisualState: win_set_visual_state,
    Close: win_close,
    WaitForInputIdle: win_wait_for_input_idle,
    CanMaximize: win_can_maximize,
    CanMinimize: win_can_minimize,
    IsModal: win_is_modal,
    WindowVisualState: win_visual_state,
    WindowInteractionState: win_interaction_state,
    IsTopmost: win_is_topmost,
};

unsafe extern "system" fn win_set_visual_state(this: *mut c_void, _: WindowVisualState) -> HResult {
    if this.is_null() { HResult::E_POINTER } else { invalid_operation() }
}
unsafe extern "system" fn win_close(this: *mut c_void) -> HResult {
    if this.is_null() { HResult::E_POINTER } else { not_supported() }
}
unsafe extern "system" fn win_wait_for_input_idle(this: *mut c_void, _: i32, out: *mut BOOL) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Err(not_supported())) }
}
unsafe extern "system" fn win_can_maximize(this: *mut c_void, out: *mut BOOL) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Err(not_supported())) }
}
unsafe extern "system" fn win_can_minimize(this: *mut c_void, out: *mut BOOL) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Err(not_supported())) }
}
prop_getter!(win_is_modal, 13, UIA_WindowPatternId, is_modal, bool);
unsafe extern "system" fn win_visual_state(this: *mut c_void, out: *mut WindowVisualState) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Err(not_supported())) }
}
unsafe extern "system" fn win_interaction_state(this: *mut c_void, out: *mut WindowInteractionState) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Ok(WindowInteractionState_ReadyForUserInteraction)) }
}
unsafe extern "system" fn win_is_topmost(this: *mut c_void, out: *mut BOOL) -> HResult {
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, out, 0, || Err(not_supported())) }
}

// Slot 14: IGridItemProvider
pub(crate) static VTBL_GRID_ITEM: IGridItemProviderVtbl = IGridItemProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 14>(),
    Row: grid_item_row,
    Column: grid_item_column,
    RowSpan: grid_item_row_span,
    ColumnSpan: grid_item_column_span,
    ContainingGrid: grid_item_containing_grid,
};
prop_getter!(grid_item_row, 14, UIA_GridItemPatternId, grid_row, i32);
prop_getter!(grid_item_column, 14, UIA_GridItemPatternId, grid_column, i32);
prop_getter!(grid_item_row_span, 14, UIA_GridItemPatternId, grid_row_span, i32);
prop_getter!(grid_item_column_span, 14, UIA_GridItemPatternId, grid_column_span, i32);

unsafe extern "system" fn grid_item_containing_grid(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 14 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<14>(&this) }.resolve_with_context(|node, context| {
            match containing_grid(&node) {
                Some(g) => Ok(context.get_or_create_platform_node(g.id())?.into_simple().into_raw()),
                None => Err(HResult::E_FAIL),
            }
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

// Slot 15: IGridProvider
pub(crate) static VTBL_GRID: IGridProviderVtbl = IGridProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 15>(),
    GetItem: grid_get_item,
    RowCount: grid_row_count,
    ColumnCount: grid_column_count,
};

unsafe extern "system" fn grid_get_item(
    this: *mut c_void,
    row: i32,
    column: i32,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 15 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<15>(&this) }.resolve_with_context(|node, context| {
            let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                return Err(HResult::E_INVALIDARG);
            };
            match grid_item(&node, row, column) {
                Some(c) => Ok(context.get_or_create_platform_node(c.id())?.into_simple().into_raw()),
                None => Err(HResult::E_INVALIDARG),
            }
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}
prop_getter!(grid_row_count, 15, UIA_GridPatternId, grid_row_count, i32);
prop_getter!(grid_column_count, 15, UIA_GridPatternId, grid_column_count, i32);

// Slot 16: ITableItemProvider
pub(crate) static VTBL_TABLE_ITEM: ITableItemProviderVtbl = ITableItemProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 16>(),
    GetRowHeaderItems: table_item_get_row_header_items,
    GetColumnHeaderItems: table_item_get_column_header_items,
};

unsafe extern "system" fn table_item_get_row_header_items(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 16 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<16>(&this) }.resolve_with_context(|node, context| {
            providers_safe_array(context, cell_row_headers(&node).into_iter().map(|n| n.id()))
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn table_item_get_column_header_items(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 16 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<16>(&this) }.resolve_with_context(|node, context| {
            providers_safe_array(context, cell_column_headers(&node).into_iter().map(|n| n.id()))
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

// Slot 17: ITableProvider
pub(crate) static VTBL_TABLE: ITableProviderVtbl = ITableProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 17>(),
    GetRowHeaders: table_get_row_headers,
    GetColumnHeaders: table_get_column_headers,
    RowOrColumnMajor: table_row_or_column_major,
};

unsafe extern "system" fn table_get_row_headers(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 17 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<17>(&this) }.resolve_with_context(|node, context| {
            providers_safe_array(context, table_headers(&node, Role::RowHeader).into_iter().map(|n| n.id()))
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn table_get_column_headers(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 17 of a live `PlatformNodeCom`.
        unsafe { node_at_slot::<17>(&this) }.resolve_with_context(|node, context| {
            providers_safe_array(context, table_headers(&node, Role::ColumnHeader).into_iter().map(|n| n.id()))
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}
prop_getter!(table_row_or_column_major, 17, UIA_TablePatternId, table_row_or_column_major, RowOrColumnMajor);