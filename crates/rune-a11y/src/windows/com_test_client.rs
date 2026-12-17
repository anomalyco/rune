//! In-process COM client wrappers used by Windows UIA unit tests.

use super::*;
use core::ptr;
use rune_core::com::{BStr, ComPtr, ComResult, IUnknown, Variant};

pub(crate) struct IAgileObject;
// SAFETY: `IAgileObject` is a zero-method marker interface derived from `IUnknown`.
unsafe impl ComInterface for IAgileObject {
    type Vtbl = IUnknownVtbl;
    const IID: Guid = IID_IAGILE_OBJECT;
}

pub(crate) struct IMarshal;
// SAFETY: `IMarshal` begins with `IUnknownVtbl` at offset 0 (tests only inspect QI/identity/refcount).
unsafe impl ComInterface for IMarshal {
    type Vtbl = IUnknownVtbl;
    const IID: Guid = IID_IMARSHAL;
}

pub(crate) unsafe fn value_set_value(el: &ComPtr<IValueProvider>, raw: PCWSTR) -> ComResult<()> {
    unsafe { (el.vtbl().SetValue)(el.as_raw(), raw) }.ok()
}

pub(crate) unsafe fn provider_options(
    el: &ComPtr<IRawElementProviderSimple>,
) -> ComResult<ProviderOptions> {
    let mut out = 0;
    unsafe { (el.vtbl().ProviderOptions)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn get_pattern_provider(
    el: &ComPtr<IRawElementProviderSimple>,
    id: UIA_PATTERN_ID,
) -> ComResult<Option<ComPtr<IUnknown>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetPatternProvider)(el.as_raw(), id, &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn get_property_value(
    el: &ComPtr<IRawElementProviderSimple>,
    id: UIA_PROPERTY_ID,
) -> ComResult<Variant> {
    let mut out = Variant::empty();
    unsafe { (el.vtbl().GetPropertyValue)(el.as_raw(), id, out.out_ptr()) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn navigate(
    el: &ComPtr<IRawElementProviderFragment>,
    dir: NavigateDirection,
) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().Navigate)(el.as_raw(), dir, &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn bounding_rectangle(
    el: &ComPtr<IRawElementProviderFragment>,
) -> ComResult<UiaRect> {
    let mut out = UiaRect::default();
    unsafe { (el.vtbl().BoundingRectangle)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn element_provider_from_point(
    el: &ComPtr<IRawElementProviderFragmentRoot>,
    x: f64,
    y: f64,
) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().ElementProviderFromPoint)(el.as_raw(), x, y, &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn get_focus(
    el: &ComPtr<IRawElementProviderFragmentRoot>,
) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetFocus)(el.as_raw(), &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn scroll(
    el: &ComPtr<IScrollProvider>,
    h: ScrollAmount,
    v: ScrollAmount,
) -> ComResult<()> {
    unsafe { (el.vtbl().Scroll)(el.as_raw(), h, v) }.ok()
}

pub(crate) unsafe fn set_scroll_percent(
    el: &ComPtr<IScrollProvider>,
    h: f64,
    v: f64,
) -> ComResult<()> {
    unsafe { (el.vtbl().SetScrollPercent)(el.as_raw(), h, v) }.ok()
}

pub(crate) unsafe fn horizontal_scroll_percent(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
    let mut out = 0.0;
    unsafe { (el.vtbl().HorizontalScrollPercent)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn vertical_scroll_percent(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
    let mut out = 0.0;
    unsafe { (el.vtbl().VerticalScrollPercent)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn horizontal_view_size(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
    let mut out = 0.0;
    unsafe { (el.vtbl().HorizontalViewSize)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn vertical_view_size(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
    let mut out = 0.0;
    unsafe { (el.vtbl().VerticalViewSize)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn horizontally_scrollable(el: &ComPtr<IScrollProvider>) -> ComResult<bool> {
    let mut out = 0;
    unsafe { (el.vtbl().HorizontallyScrollable)(el.as_raw(), &mut out) }.ok()?;
    Ok(out != 0)
}

pub(crate) unsafe fn vertically_scrollable(el: &ComPtr<IScrollProvider>) -> ComResult<bool> {
    let mut out = 0;
    unsafe { (el.vtbl().VerticallyScrollable)(el.as_raw(), &mut out) }.ok()?;
    Ok(out != 0)
}

pub(crate) unsafe fn row_or_column_major(
    el: &ComPtr<ITableProvider>,
) -> ComResult<RowOrColumnMajor> {
    let mut out = 0;
    unsafe { (el.vtbl().RowOrColumnMajor)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn get_column_headers(
    el: &ComPtr<ITableProvider>,
) -> ComResult<*mut SAFEARRAY> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetColumnHeaders)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn get_row_headers(el: &ComPtr<ITableProvider>) -> ComResult<*mut SAFEARRAY> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetRowHeaders)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn get_column_header_items(
    el: &ComPtr<ITableItemProvider>,
) -> ComResult<*mut SAFEARRAY> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetColumnHeaderItems)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn get_row_header_items(
    el: &ComPtr<ITableItemProvider>,
) -> ComResult<*mut SAFEARRAY> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetRowHeaderItems)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_row(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().Row)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_column(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().Column)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_row_span(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().RowSpan)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_column_span(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().ColumnSpan)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_row_count(el: &ComPtr<IGridProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().RowCount)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_column_count(el: &ComPtr<IGridProvider>) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().ColumnCount)(el.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn grid_get_item(
    el: &ComPtr<IGridProvider>,
    row: i32,
    col: i32,
) -> ComResult<Option<ComPtr<IRawElementProviderSimple>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().GetItem)(el.as_raw(), row, col, &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn document_range(
    el: &ComPtr<ITextProvider>,
) -> ComResult<ComPtr<ITextRangeProvider>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().DocumentRange)(el.as_raw(), &mut out) }.ok()?;
    unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_FAIL)
}

pub(crate) unsafe fn range_compare(
    el: &ComPtr<ITextRangeProvider>,
    other: &ComPtr<ITextRangeProvider>,
) -> ComResult<bool> {
    let mut out = 0;
    unsafe { (el.vtbl().Compare)(el.as_raw(), other.as_raw(), &mut out) }.ok()?;
    Ok(out != 0)
}

pub(crate) unsafe fn range_compare_endpoints(
    el: &ComPtr<ITextRangeProvider>,
    ep: TextPatternRangeEndpoint,
    other: &ComPtr<ITextRangeProvider>,
    other_ep: TextPatternRangeEndpoint,
) -> ComResult<i32> {
    let mut out = 0;
    unsafe { (el.vtbl().CompareEndpoints)(el.as_raw(), ep, other.as_raw(), other_ep, &mut out) }
        .ok()?;
    Ok(out)
}

pub(crate) unsafe fn range_move_endpoint_by_range(
    el: &ComPtr<ITextRangeProvider>,
    ep: TextPatternRangeEndpoint,
    other: &ComPtr<ITextRangeProvider>,
    other_ep: TextPatternRangeEndpoint,
) -> ComResult<()> {
    unsafe { (el.vtbl().MoveEndpointByRange)(el.as_raw(), ep, other.as_raw(), other_ep) }.ok()
}

pub(crate) unsafe fn range_expand_to_enclosing_unit(
    el: &ComPtr<ITextRangeProvider>,
    unit: TextUnit,
) -> ComResult<()> {
    unsafe { (el.vtbl().ExpandToEnclosingUnit)(el.as_raw(), unit) }.ok()
}

pub(crate) unsafe fn range_get_attribute_value(
    el: &ComPtr<ITextRangeProvider>,
    id: UIA_TEXTATTRIBUTE_ID,
) -> ComResult<Variant> {
    let mut out = Variant::empty();
    unsafe { (el.vtbl().GetAttributeValue)(el.as_raw(), id, out.out_ptr()) }.ok()?;
    Ok(out)
}

pub(crate) unsafe fn range_get_text(
    el: &ComPtr<ITextRangeProvider>,
    max_len: i32,
) -> ComResult<BStr> {
    let mut out = ptr::null();
    unsafe { (el.vtbl().GetText)(el.as_raw(), max_len, &mut out) }.ok()?;
    Ok(unsafe { BStr::from_raw(out) })
}

pub(crate) unsafe fn text_child_container(
    el: &ComPtr<ITextChildProvider>,
) -> ComResult<Option<ComPtr<IRawElementProviderSimple>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().TextContainer)(el.as_raw(), &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn text_child_range(
    el: &ComPtr<ITextChildProvider>,
) -> ComResult<Option<ComPtr<ITextRangeProvider>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().TextRange)(el.as_raw(), &mut out) }.ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn range_find_attribute(
    el: &ComPtr<ITextRangeProvider>,
    id: UIA_TEXTATTRIBUTE_ID,
    val: VARIANT,
    backward: bool,
) -> ComResult<Option<ComPtr<ITextRangeProvider>>> {
    let mut out = ptr::null_mut();
    unsafe { (el.vtbl().FindAttribute)(el.as_raw(), id, val, i32::from(backward), &mut out) }
        .ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}

pub(crate) unsafe fn range_find_text(
    el: &ComPtr<ITextRangeProvider>,
    text: BSTR,
    backward: bool,
    ignore_case: bool,
) -> ComResult<Option<ComPtr<ITextRangeProvider>>> {
    let mut out = ptr::null_mut();
    unsafe {
        (el.vtbl().FindText)(
            el.as_raw(),
            text,
            i32::from(backward),
            i32::from(ignore_case),
            &mut out,
        )
    }
    .ok()?;
    Ok(unsafe { ComPtr::from_raw(out) })
}
