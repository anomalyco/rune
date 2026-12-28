//! Win32/UIA conversion utilities, `VARIANT`/`SAFEARRAY` builders, pooled UTF-16 scratch buffers,
//! and queued UIA event payloads.

use std::{
    cell::{Cell, RefCell},
    fmt::{self, Write},
    ops::{Deref, DerefMut},
    ptr,
    sync::{Arc, Weak},
};

use rune_core::com::{
    BStr, ComPtr, ComResult, HResult, IUnknown, SafeArray, Variant as ComVariant,
};
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;
use rune_win32::Win32::{
    Foundation::POINT,
    Globalization::{LOCALE_ALLOW_NEUTRAL_NAMES, LocaleNameToLCID},
    Graphics::Gdi::ClientToScreen,
    System::{
        Com::SAFEARRAY,
        Variant::{VARIANT, VT_EMPTY, VT_I4, VT_UNKNOWN},
    },
    UI::{
        Accessibility::{
            NotificationKind, NotificationProcessing, StructureChangeType,
            UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION,
            UIA_E_NOTSUPPORTED, UIA_EVENT_ID, UIA_PROPERTY_ID, UiaGetReservedMixedAttributeValue,
            UiaGetReservedNotSupportedValue,
        },
        WindowsAndMessaging::{DefWindowProcW, WM_GETTEXT, WM_GETTEXTLENGTH},
    },
};

use crate::text::TextRangePropertyValue;
use crate::{A11yTree, Point};

use super::com::IRawElementProviderSimple;
use super::context::WindowHandle;
use super::node::RUNTIME_ID_SIZE;

thread_local! {
    pub(super) static STRING_SCRATCH: RefCell<Vec<Vec<u16>>> = const { RefCell::new(Vec::new()) };
    pub(super) static STRING_SCRATCH_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static STRING_SCRATCH_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) const MAX_RETAINED_SCRATCH_CAPACITY: usize = 4096;
pub(super) const ACTIVE_TRIM_SCRATCH_CAPACITY: usize = 64;
pub(crate) const MAX_POOLED_BUFFERS: usize = 2;

/// Clears `vec` and caps retained capacity at `cap`, replacing with `Vec::new()` if `shrink_to`
/// does not reduce capacity to at most `cap`.
#[inline]
pub(super) fn clear_and_cap_vec<T>(vec: &mut Vec<T>, cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > cap {
        vec.shrink_to(cap);
        if vec.capacity() > cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

fn take_parked_string_scratch() -> Vec<Vec<u16>> {
    STRING_SCRATCH
        .try_with(|cell| {
            cell.try_borrow_mut()
                .map(|mut pool| std::mem::take(&mut *pool))
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn park_string_buffer(buf: Vec<u16>, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(buf);
    STRING_SCRATCH
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.len() < MAX_POOLED_BUFFERS
                && STRING_SCRATCH_REST_EPOCH
                    .try_with(Cell::get)
                    .unwrap_or(stale)
                    == expected_epoch
                && let Some(buf) = incoming.take()
            {
                if pool.capacity() == 0 {
                    pool.reserve_exact(MAX_POOLED_BUFFERS);
                }
                pool.push(buf);
            }
        })
        .ok();
    drop(incoming);
}

fn park_string_scratch_pool(mut pool: Vec<Vec<u16>>, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    STRING_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_empty()
                && STRING_SCRATCH_REST_EPOCH
                    .try_with(Cell::get)
                    .unwrap_or(stale)
                    == expected_epoch
            {
                std::mem::swap(&mut *slot, &mut pool);
            }
        })
        .ok();
    drop(pool);
}

fn trim_string_scratch() {
    let epoch = STRING_SCRATCH_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let mut pool = take_parked_string_scratch();
    if pool.is_empty() {
        drop(pool);
        return;
    }
    pool.truncate(MAX_POOLED_BUFFERS);
    pool.retain_mut(|buf| clear_and_cap_vec(buf, ACTIVE_TRIM_SCRATCH_CAPACITY) > 0);
    if pool.is_empty() {
        drop(pool);
        return;
    }
    if pool.capacity() > MAX_POOLED_BUFFERS {
        pool.shrink_to(MAX_POOLED_BUFFERS);
        if pool.capacity() > MAX_POOLED_BUFFERS {
            pool = Vec::new();
        }
    }
    if let Some(epoch) = epoch
        && !pool.is_empty()
    {
        park_string_scratch_pool(pool, epoch);
    }
}

fn release_string_scratch() {
    STRING_SCRATCH_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    drop(take_parked_string_scratch());
}

#[cold]
#[inline(never)]
fn register_string_scratch_hooks() {
    register_thread_trim_hook(trim_string_scratch);
    register_thread_rest_hook(release_string_scratch);
}

/// A scratch buffer for wide-string conversion, leased from a thread-local pool.
pub(crate) struct StringBuffer {
    buf: Vec<u16>,
    /// `Some(epoch)` when checked out without TLS contention; `None` discards on drop.
    epoch: Option<u64>,
}

impl StringBuffer {
    pub(crate) fn acquire() -> Self {
        if !STRING_SCRATCH_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_string_scratch_hooks();
        }
        let (mut buf, epoch) = STRING_SCRATCH
            .try_with(|cell| {
                let Ok(mut pool) = cell.try_borrow_mut() else {
                    return (Vec::new(), None);
                };
                let buf = pool.pop().unwrap_or_default();
                let epoch = STRING_SCRATCH_REST_EPOCH.try_with(Cell::get).ok();
                (buf, epoch)
            })
            .unwrap_or_else(|_| (Vec::new(), None));
        buf.clear();
        Self { buf, epoch }
    }
}

impl Drop for StringBuffer {
    fn drop(&mut self) {
        let Some(expected_epoch) = self.epoch.take() else {
            return;
        };
        if std::thread::panicking() {
            return;
        }
        let stale = expected_epoch.wrapping_add(1);
        if STRING_SCRATCH_REST_EPOCH
            .try_with(Cell::get)
            .unwrap_or(stale)
            != expected_epoch
        {
            return;
        }
        let mut buf = std::mem::take(&mut self.buf);
        if clear_and_cap_vec(&mut buf, MAX_RETAINED_SCRATCH_CAPACITY) > 0 {
            park_string_buffer(buf, expected_epoch);
        }
    }
}

impl Deref for StringBuffer {
    type Target = Vec<u16>;
    fn deref(&self) -> &Vec<u16> {
        &self.buf
    }
}

impl DerefMut for StringBuffer {
    fn deref_mut(&mut self) -> &mut Vec<u16> {
        &mut self.buf
    }
}

pub(crate) struct WideString<'a>(&'a mut Vec<u16>);

impl<'a> WideString<'a> {
    pub(crate) fn new(buffer: &'a mut Vec<u16>) -> Self {
        buffer.clear();
        Self(buffer)
    }

    pub(crate) fn as_slice(&self) -> &[u16] {
        self.0.as_slice()
    }

    pub(crate) fn to_bstr(&self) -> ComResult<BStr> {
        BStr::from_wide(self.0)
    }

    pub(crate) fn to_bstr_max(&self, max_length: i32) -> ComResult<BStr> {
        if max_length < -1 {
            return Err(invalid_arg());
        }
        if max_length == -1 {
            return BStr::from_wide(self.0);
        }
        BStr::from_wide(truncate_wide_no_split_surrogate(self.0, max_length as usize))
    }
}

/// Truncates `wide` to at most `max_utf16` UTF-16 code units without splitting a surrogate pair.
pub(crate) fn truncate_wide_no_split_surrogate(wide: &[u16], max_utf16: usize) -> &[u16] {
    let mut n = max_utf16.min(wide.len());
    if n > 0 && n < wide.len() && (0xD800..=0xDBFF).contains(&wide[n - 1]) {
        n -= 1;
    }
    &wide[..n]
}

/// Allocates a `BStr` from `s` honoring `ITextRangeProvider::GetText`'s `maxLength` contract:
/// `E_INVALIDARG` for `< -1`, full text for `-1`, and a surrogate-safe UTF-16 limit for `>= 0`.
pub(crate) fn bstr_from_str_max_utf16(s: &str, max_length: i32) -> ComResult<BStr> {
    if max_length < -1 {
        return Err(invalid_arg());
    }
    if max_length == -1 {
        return BStr::new(s);
    }
    let limit = max_length as usize;
    if limit == 0 {
        return BStr::from_wide(&[]);
    }
    let mut utf16 = 0usize;
    let mut end = 0usize;
    for ch in s.chars() {
        let n = ch.len_utf16();
        if utf16 + n > limit {
            break;
        }
        utf16 += n;
        end += ch.len_utf8();
    }
    BStr::new(&s[..end])
}

/// Strips leading/trailing whitespace and zero-width space (`U+200B`, used by Rune's
/// `Announcement` to force a name delta on repeated identical announcements) before sending
/// `displayString` to UIA.
pub(crate) fn trim_notification_wide(wide: &[u16]) -> &[u16] {
    const ZERO_WIDTH_SPACE: u16 = 0x200B;
    let is_trim = |&u: &u16| {
        u == ZERO_WIDTH_SPACE || char::from_u32(u32::from(u)).is_some_and(char::is_whitespace)
    };
    let start = wide.iter().position(|u| !is_trim(u)).unwrap_or(wide.len());
    let end = wide[start..]
        .iter()
        .rposition(|u| !is_trim(u))
        .map_or(start, |i| start + i + 1);
    &wide[start..end]
}

impl Write for WideString<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend(s.encode_utf16());
        Ok(())
    }

    fn write_char(&mut self, c: char) -> fmt::Result {
        self.0.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        Ok(())
    }
}

impl PartialEq for WideString<'_> {
    fn eq(&self, other: &Self) -> bool {
        *self.0 == *other.0
    }
}

pub(crate) struct Variant(pub(crate) ComVariant);

impl From<Variant> for ComVariant {
    #[inline]
    fn from(variant: Variant) -> Self {
        variant.0
    }
}

impl Variant {
    #[inline]
    pub(crate) fn empty() -> Self {
        Self(ComVariant::empty())
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.vt() == VT_EMPTY
    }

    #[inline]
    pub(crate) fn into_raw(self) -> VARIANT {
        self.0.into_raw()
    }
}

impl From<BStr> for Variant {
    #[inline]
    fn from(value: BStr) -> Self {
        Self(ComVariant::from_bstr(value))
    }
}

impl From<WideString<'_>> for Variant {
    fn from(value: WideString<'_>) -> Self {
        match value.to_bstr() {
            Ok(bstr) => Self(ComVariant::from_bstr(bstr)),
            Err(_) => Self::empty(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct StrWrapper<'a> {
    value: &'a str,
    buffer: &'a mut Vec<u16>,
}

impl<'a> StrWrapper<'a> {
    pub(crate) fn new(value: &'a str, buffer: &'a mut Vec<u16>) -> Self {
        Self { value, buffer }
    }
}

impl PartialEq for StrWrapper<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl From<StrWrapper<'_>> for Variant {
    fn from(w: StrWrapper<'_>) -> Self {
        let mut result = WideString::new(w.buffer);
        result.write_str(w.value).ok();
        result.into()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LocaleName<'a>(pub(crate) &'a str);

impl From<LocaleName<'_>> for Variant {
    #[inline]
    fn from(value: LocaleName<'_>) -> Self {
        locale_lcid_variant(Some(value.0))
    }
}

pub(crate) fn locale_lcid(value: Option<&str>) -> Option<i32> {
    let tag = value?;
    if tag.is_empty() || tag.bytes().any(|b| b == 0) {
        return None;
    }
    let mut buf = StringBuffer::acquire();
    buf.clear();
    buf.extend(tag.encode_utf16());
    buf.push(0);
    // SAFETY: `buf` is a NUL-terminated UTF-16 string valid for the duration of the call.
    let lcid = unsafe { LocaleNameToLCID(buf.as_ptr(), LOCALE_ALLOW_NEUTRAL_NAMES) };
    (lcid != 0).then_some(lcid.cast_signed())
}

pub(crate) fn locale_lcid_variant(value: Option<&str>) -> Variant {
    locale_lcid(value).into()
}

pub(crate) fn range_culture_variant(value: TextRangePropertyValue<Option<&str>>) -> Variant {
    match value {
        TextRangePropertyValue::Single(tag) => locale_lcid_variant(tag),
        TextRangePropertyValue::Mixed => Variant::from(TextRangePropertyValue::<i32>::Mixed),
    }
}

impl From<ComPtr<IUnknown>> for Variant {
    #[inline]
    fn from(value: ComPtr<IUnknown>) -> Self {
        Self(ComVariant::from_unknown(value))
    }
}

impl From<i32> for Variant {
    #[inline]
    fn from(value: i32) -> Self {
        Self(ComVariant::from_i32(value))
    }
}

impl From<f64> for Variant {
    #[inline]
    fn from(value: f64) -> Self {
        Self(ComVariant::from_f64(value))
    }
}

impl From<bool> for Variant {
    #[inline]
    fn from(value: bool) -> Self {
        Self(ComVariant::from_bool(value))
    }
}

impl<T: Into<Variant>> From<Option<T>> for Variant {
    fn from(value: Option<T>) -> Self {
        value.map_or_else(Self::empty, T::into)
    }
}

pub(crate) fn reserved_mixed_attribute_value() -> ComResult<ComPtr<IUnknown>> {
    let mut raw = ptr::null_mut();
    // SAFETY: returns UIA's process-global sentinel `IUnknown` for mixed text attributes.
    HResult(unsafe { UiaGetReservedMixedAttributeValue(&mut raw) }).ok()?;
    // SAFETY: `UiaGetReservedMixedAttributeValue` succeeded and returned an owned `IUnknown`.
    unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_FAIL)
}

pub(crate) fn reserved_not_supported_value() -> ComResult<ComPtr<IUnknown>> {
    let mut raw = ptr::null_mut();
    // SAFETY: returns UIA's process-global sentinel `IUnknown` for unsupported text attributes.
    HResult(unsafe { UiaGetReservedNotSupportedValue(&mut raw) }).ok()?;
    // SAFETY: `UiaGetReservedNotSupportedValue` succeeded and returned an owned `IUnknown`.
    unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_FAIL)
}

impl<T: Into<Variant> + fmt::Debug + PartialEq> From<TextRangePropertyValue<T>> for Variant {
    fn from(value: TextRangePropertyValue<T>) -> Self {
        match value {
            TextRangePropertyValue::Single(value) => value.into(),
            TextRangePropertyValue::Mixed => reserved_mixed_attribute_value()
                .map(Self::from)
                .unwrap_or_else(|_| Self::empty()),
        }
    }
}

/// UIA `UIA_AnnotationTypesAttributeId` carries a `SAFEARRAY` of `VT_I4` annotation type IDs
/// (for example `AnnotationType_SpellingError` and `AnnotationType_Highlighted`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AnnotationTypes {
    ids: [i32; 2],
    len: u8,
}

impl AnnotationTypes {
    pub(crate) fn from_pair(first: Option<i32>, second: Option<i32>) -> Option<Self> {
        let mut ids = [0i32; 2];
        let mut len = 0u8;
        for id in [first, second].into_iter().flatten() {
            ids[usize::from(len)] = id;
            len += 1;
        }
        (len > 0).then_some(Self { ids, len })
    }
}

impl From<AnnotationTypes> for Variant {
    fn from(value: AnnotationTypes) -> Self {
        let Ok(arr) = SafeArray::from_i32_slice(&value.ids[..usize::from(value.len)]) else {
            return Self::empty();
        };
        ComVariant::from_safe_array(arr, VT_I4)
            .map(Self)
            .unwrap_or_else(|_| Self::empty())
    }
}

impl From<Vec<ComPtr<IUnknown>>> for Variant {
    fn from(value: Vec<ComPtr<IUnknown>>) -> Self {
        if value.is_empty() {
            return Self::empty();
        }
        let Ok(arr) = SafeArray::from_unknown_slice(&value) else {
            return Self::empty();
        };
        ComVariant::from_safe_array(arr, VT_UNKNOWN)
            .map(Self)
            .unwrap_or_else(|_| Self::empty())
    }
}

pub(crate) fn safe_array_from_i32_slice(slice: &[i32]) -> ComResult<*mut SAFEARRAY> {
    SafeArray::from_i32_slice(slice).map(SafeArray::into_raw)
}

pub(crate) fn safe_array_from_f64_slice(slice: &[f64]) -> ComResult<*mut SAFEARRAY> {
    SafeArray::from_f64_slice(slice).map(SafeArray::into_raw)
}

pub(crate) fn safe_array_from_com_slice(slice: &[ComPtr<IUnknown>]) -> ComResult<*mut SAFEARRAY> {
    SafeArray::from_unknown_slice(slice).map(SafeArray::into_raw)
}

pub(crate) enum QueuedEvent {
    Simple {
        element: ComPtr<IRawElementProviderSimple>,
        event_id: UIA_EVENT_ID,
    },
    PropertyChanged {
        element: ComPtr<IRawElementProviderSimple>,
        property_id: UIA_PROPERTY_ID,
        old_value: ComVariant,
        new_value: ComVariant,
    },
    Notification {
        element: ComPtr<IRawElementProviderSimple>,
        kind: NotificationKind,
        processing: NotificationProcessing,
        display_string: BStr,
        activity_id: BStr,
    },
    StructureChanged {
        element: ComPtr<IRawElementProviderSimple>,
        change_type: StructureChangeType,
        /// Child runtime ID for `ChildAdded` / `ChildRemoved`; `None` for `ChildrenInvalidated`.
        runtime_id: Option<[i32; RUNTIME_ID_SIZE]>,
    },
}

#[inline]
pub(crate) const fn not_implemented() -> HResult {
    HResult::E_NOTIMPL
}

#[inline]
pub(crate) const fn invalid_arg() -> HResult {
    HResult::E_INVALIDARG
}

#[inline]
pub(crate) const fn element_not_available() -> HResult {
    HResult(UIA_E_ELEMENTNOTAVAILABLE as i32)
}

#[inline]
pub(crate) const fn element_not_enabled() -> HResult {
    HResult(UIA_E_ELEMENTNOTENABLED as i32)
}

#[inline]
pub(crate) const fn invalid_operation() -> HResult {
    HResult(UIA_E_INVALIDOPERATION as i32)
}

#[inline]
pub(crate) const fn not_supported() -> HResult {
    HResult(UIA_E_NOTSUPPORTED as i32)
}

pub(crate) fn client_top_left(hwnd: WindowHandle) -> ComResult<Point> {
    if hwnd.0.is_null() {
        return Err(element_not_available());
    }
    let mut result = POINT::default();
    // SAFETY: converts client origin `(0, 0)` of a live `HWND` to screen coordinates.
    let ok = unsafe { ClientToScreen(hwnd.0, &mut result) };
    if ok == 0 {
        return Err(element_not_available());
    }
    Ok(Point::new(result.x.into(), result.y.into()))
}

pub(crate) fn window_title(hwnd: WindowHandle, buffer: &mut Vec<u16>) -> Option<BStr> {
    // Query the caption through `DefWindowProcW` directly rather than `SendMessageW` so cross-
    // thread UIA queries never deadlock on the window's message queue.
    // SAFETY: `DefWindowProcW(WM_GETTEXTLENGTH)` reads the window's kernel caption length.
    let result = unsafe { DefWindowProcW(hwnd.0, WM_GETTEXTLENGTH, 0, 0) };
    if result <= 0 {
        return None;
    }
    let capacity = (result as usize) + 1;
    buffer.clear();
    buffer.reserve(capacity);
    // SAFETY: `buffer` has capacity for `capacity` UTF-16 code units; `DefWindowProcW(WM_GETTEXT)`
    // writes at most `capacity - 1` code units plus a trailing null terminator.
    let result = unsafe {
        DefWindowProcW(
            hwnd.0,
            WM_GETTEXT,
            capacity,
            buffer.as_mut_ptr().expose_provenance() as isize,
        )
    };
    if result <= 0 {
        return None;
    }
    let len = (result as usize).min(capacity - 1);
    // SAFETY: `DefWindowProcW` initialized `len` UTF-16 code units in `buffer`.
    unsafe { buffer.set_len(len) };
    BStr::from_wide(buffer).ok()
}

pub(crate) fn toolkit_description<'a>(
    tree: &A11yTree,
    buffer: &'a mut Vec<u16>,
) -> WideString<'a> {
    let mut result = WideString::new(buffer);
    let info = tree.tree_info();
    if let Some(name) = info.toolkit_name {
        result.write_str(name).ok();
    }
    if let Some(version) = info.toolkit_version {
        result.write_char(' ').ok();
        result.write_str(version).ok();
    }
    result
}

pub(crate) fn upgrade<T>(weak: &Weak<T>) -> ComResult<Arc<T>> {
    match weak.upgrade() {
        Some(strong) => Ok(strong),
        None => Err(element_not_available()),
    }
}

pub(crate) struct AriaProperties<W: Write> {
    inner: W,
    need_separator: bool,
}

impl<W: Write> AriaProperties<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            need_separator: false,
        }
    }

    pub(crate) fn write_property(&mut self, name: &str, value: &str) -> fmt::Result {
        if self.need_separator {
            self.inner.write_char(';')?;
        }
        self.inner.write_str(name)?;
        self.inner.write_char('=')?;
        self.inner.write_str(value)?;
        self.need_separator = true;
        Ok(())
    }

    pub(crate) fn write_bool_property(&mut self, name: &str, value: bool) -> fmt::Result {
        self.write_property(name, if value { "true" } else { "false" })
    }

    pub(crate) fn write_usize_property(&mut self, name: &str, value: usize) -> fmt::Result {
        if self.need_separator {
            self.inner.write_char(';')?;
        }
        write!(self.inner, "{name}={value}")?;
        self.need_separator = true;
        Ok(())
    }

    pub(crate) fn has_properties(&self) -> bool {
        self.need_separator
    }
}

/// Temporary compatibility bridge (`RUNE_UIA_CHROME_DOCUMENT`, default on) reporting
/// `FrameworkId = "Chrome"` strictly on `Role::Document` / `Role::RootWebArea` subtrees (stopping
/// at `Role::Terminal`) so stock NVDA attaches `UIAWebTreeInterceptor` Browse mode until upstream
/// NVDA recognizes `"Rune"` natively. Outer controls (window, toolbar, composer, sidebar, menus,
/// dialogs) and `Role::Terminal` subtrees remain on `"Rune"`.
///
/// Disable with `RUNE_UIA_CHROME_DOCUMENT=0` (or `false`, `no`, `off`, ASCII case-insensitive,
/// trimmed).
pub(crate) fn chrome_document_framework_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_chrome_document_env(std::env::var_os("RUNE_UIA_CHROME_DOCUMENT").as_deref())
    })
}

pub(crate) fn parse_chrome_document_env(raw: Option<&std::ffi::OsStr>) -> bool {
    let Some(s) = raw.and_then(std::ffi::OsStr::to_str) else {
        return true;
    };
    let trimmed = s.trim();
    !(trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("off"))
}

pub(crate) fn framework_id_for<'a>(
    node: &crate::NodeRef<'_>,
    toolkit: &'a str,
    chrome_doc: bool,
) -> &'a str {
    if chrome_doc && in_chrome_document_subtree(node) {
        "Chrome"
    } else {
        toolkit
    }
}

fn in_chrome_document_subtree(node: &crate::NodeRef<'_>) -> bool {
    const MAX_DEPTH: usize = 4096;
    let mut cur = Some(*node);
    for _ in 0..MAX_DEPTH {
        let Some(n) = cur else {
            return false;
        };
        match n.role() {
            crate::Role::Terminal => return false,
            crate::Role::Document | crate::Role::RootWebArea => return true,
            _ => cur = n.parent(),
        }
    }
    false
}
