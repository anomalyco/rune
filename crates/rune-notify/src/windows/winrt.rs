//! Thin, safe call wrappers around [`super::vtbl`] WinRT toast and XML interfaces.

use core::ffi::c_void;
use core::ptr;

use rune_core::com::winrt::{HString, ro_activate_instance, ro_get_activation_factory, with_hstring_ref};
use rune_core::com::{ComInterface, ComPtr, ComResult, HResult, IInspectable};

use super::com::{
    AgileTypedEventHandler, DateTime, IID_TYPED_EVENT_HANDLER_TOAST_INSPECTABLE,
    NotificationSetting,
};
use super::vtbl::{
    IIterableKvp, IIteratorKvp, IKeyValuePair, IPropertyValue, IPropertyValueStatics,
    IReferenceDateTime, IToastActivatedEventArgs, IToastActivatedEventArgs2, IToastNotification,
    IToastNotification2, IToastNotificationFactory, IToastNotificationHistory,
    IToastNotificationHistory2, IToastNotificationManagerStatics,
    IToastNotificationManagerStatics2, IToastNotifier, IVectorViewToast, IXmlDocument,
    IXmlDocumentIO, IXmlNodeList, IXmlNodeSerializer,
};

unsafe fn take_ptr<I: ComInterface>(hr: HResult, raw: *mut c_void) -> ComResult<ComPtr<I>> {
    hr.ok()?;
    // SAFETY: Caller passes an owned raw COM out-pointer populated on `hr.is_ok()`.
    unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_POINTER)
}

pub(super) fn create_toast_notifier_with_id(app_id: &str) -> ComResult<ComPtr<IToastNotifier>> {
    let statics: ComPtr<IToastNotificationManagerStatics> =
        ro_get_activation_factory("Windows.UI.Notifications.ToastNotificationManager")?;
    with_hstring_ref(app_id, |id| {
        let mut out = ptr::null_mut();
        // SAFETY: `statics` is live; `id` is a valid fast-pass `HSTRING`; `out` is writable.
        let hr =
            unsafe { (statics.vtbl().CreateToastNotifierWithId)(statics.as_raw(), id, &mut out) };
        // SAFETY: `out` is an owned `IToastNotifier` on success.
        unsafe { take_ptr(hr, out) }
    })
}

pub(super) fn toast_history() -> ComResult<ComPtr<IToastNotificationHistory>> {
    let statics: ComPtr<IToastNotificationManagerStatics2> =
        ro_get_activation_factory("Windows.UI.Notifications.ToastNotificationManager")?;
    let mut out = ptr::null_mut();
    // SAFETY: `statics` is live; `out` receives an owned `IToastNotificationHistory`.
    let hr = unsafe { (statics.vtbl().History)(statics.as_raw(), &mut out) };
    // SAFETY: `out` is an owned `IToastNotificationHistory` on success.
    unsafe { take_ptr(hr, out) }
}

pub(crate) fn new_xml_document() -> ComResult<ComPtr<IXmlDocument>> {
    ro_activate_instance("Windows.Data.Xml.Dom.XmlDocument")
}

pub(crate) fn load_xml(doc: &ComPtr<IXmlDocument>, xml: &str) -> ComResult<()> {
    let io: ComPtr<IXmlDocumentIO> = doc.cast()?;
    // SAFETY: `io` is live and `h` is a valid fast-pass `HSTRING`.
    with_hstring_ref(xml, |h| unsafe { (io.vtbl().LoadXml)(io.as_raw(), h) }.ok())
}

pub(crate) fn create_toast_notification(
    doc: &ComPtr<IXmlDocument>,
) -> ComResult<ComPtr<IToastNotification>> {
    let factory: ComPtr<IToastNotificationFactory> =
        ro_get_activation_factory("Windows.UI.Notifications.ToastNotification")?;
    let mut out = ptr::null_mut();
    // SAFETY: `factory` and `doc` are live; `out` receives an owned `IToastNotification`.
    let hr = unsafe {
        (factory.vtbl().CreateToastNotification)(factory.as_raw(), doc.as_raw(), &mut out)
    };
    // SAFETY: `out` is an owned `IToastNotification` on success.
    unsafe { take_ptr(hr, out) }
}

pub(crate) fn set_toast_tag(toast: &ComPtr<IToastNotification>, tag: &str) -> ComResult<()> {
    let t2: ComPtr<IToastNotification2> = toast.cast()?;
    // SAFETY: `t2` is live and `h` is a valid fast-pass `HSTRING`.
    with_hstring_ref(tag, |h| unsafe { (t2.vtbl().SetTag)(t2.as_raw(), h) }.ok())
}

pub(crate) fn toast_tag(toast: &ComPtr<IToastNotification>) -> ComResult<String> {
    let t2: ComPtr<IToastNotification2> = toast.cast()?;
    let mut raw = ptr::null_mut();
    // SAFETY: `t2` is live and `raw` receives an owned `HSTRING`.
    unsafe { (t2.vtbl().Tag)(t2.as_raw(), &mut raw) }.ok()?;
    // SAFETY: `raw` is an owned `HSTRING` returned by `Tag`.
    Ok(unsafe { HString::from_raw(raw) }.to_string_lossy())
}

pub(crate) fn set_toast_group(toast: &ComPtr<IToastNotification>, group: &str) -> ComResult<()> {
    let t2: ComPtr<IToastNotification2> = toast.cast()?;
    // SAFETY: `t2` is live and `h` is a valid fast-pass `HSTRING`.
    with_hstring_ref(group, |h| unsafe { (t2.vtbl().SetGroup)(t2.as_raw(), h) }.ok())
}

pub(crate) fn toast_group(toast: &ComPtr<IToastNotification>) -> ComResult<String> {
    let t2: ComPtr<IToastNotification2> = toast.cast()?;
    let mut raw = ptr::null_mut();
    // SAFETY: `t2` is live and `raw` receives an owned `HSTRING`.
    unsafe { (t2.vtbl().Group)(t2.as_raw(), &mut raw) }.ok()?;
    // SAFETY: `raw` is an owned `HSTRING` returned by `Group`.
    Ok(unsafe { HString::from_raw(raw) }.to_string_lossy())
}

pub(crate) fn on_toast_activated<F>(toast: &ComPtr<IToastNotification>, f: F) -> ComResult<i64>
where
    F: Fn(Option<&ComPtr<IInspectable>>) -> ComResult<()> + Send + Sync + 'static,
{
    // SAFETY: `IID_TYPED_EVENT_HANDLER_TOAST_INSPECTABLE` is the exact parameterized UUIDv5 IID
    // for 4-slot `TypedEventHandler<ToastNotification, IInspectable>`.
    let handler = unsafe {
        AgileTypedEventHandler::create(IID_TYPED_EVENT_HANDLER_TOAST_INSPECTABLE, move |_s, args| {
            let borrowed = ComPtr::<IInspectable>::from_raw_borrowed(&args);
            f(borrowed)
        })
    };
    let mut token = 0i64;
    // SAFETY: `toast` and `handler` are live; `token` receives the registration cookie.
    unsafe { (toast.vtbl().Activated)(toast.as_raw(), handler.as_raw(), &mut token) }.ok()?;
    Ok(token)
}

pub(crate) fn remove_toast_activated(
    toast: &ComPtr<IToastNotification>,
    token: i64,
) -> ComResult<()> {
    // SAFETY: `toast` is live and `token` came from `on_toast_activated`.
    unsafe { (toast.vtbl().RemoveActivated)(toast.as_raw(), token) }.ok()
}

pub(super) fn set_expiration_time(
    toast: &ComPtr<IToastNotification>,
    universal_time: i64,
) -> ComResult<()> {
    let statics: ComPtr<IPropertyValueStatics> =
        ro_get_activation_factory("Windows.Foundation.PropertyValue")?;
    let mut out = ptr::null_mut();
    // SAFETY: `statics` is live; `out` receives an owned `IInspectable` boxing `DateTime`.
    let hr = unsafe {
        (statics.vtbl().CreateDateTime)(statics.as_raw(), DateTime { universal_time }, &mut out)
    };
    // SAFETY: `out` is owned on success.
    let boxed: ComPtr<IInspectable> = unsafe { take_ptr(hr, out) }?;
    let iref: ComPtr<IReferenceDateTime> = boxed.cast()?;
    // SAFETY: `toast` and `iref` are live.
    unsafe { (toast.vtbl().SetExpirationTime)(toast.as_raw(), iref.as_raw()) }.ok()
}

pub(super) fn notifier_show(
    notifier: &ComPtr<IToastNotifier>,
    toast: &ComPtr<IToastNotification>,
) -> ComResult<()> {
    // SAFETY: `notifier` and `toast` are live.
    unsafe { (notifier.vtbl().Show)(notifier.as_raw(), toast.as_raw()) }.ok()
}

pub(super) fn notifier_setting(
    notifier: &ComPtr<IToastNotifier>,
) -> ComResult<NotificationSetting> {
    let mut out = NotificationSetting(0);
    // SAFETY: `notifier` is live and `out` is writable.
    unsafe { (notifier.vtbl().Setting)(notifier.as_raw(), &mut out) }.ok()?;
    Ok(out)
}

pub(super) fn history_remove_group_with_id(
    history: &ComPtr<IToastNotificationHistory>,
    group: &str,
    app: &str,
) -> ComResult<()> {
    with_hstring_ref(group, |g| {
        with_hstring_ref(app, |a| {
            // SAFETY: `history`, `g`, and `a` are valid for the call.
            unsafe { (history.vtbl().RemoveGroupWithId)(history.as_raw(), g, a) }.ok()
        })
    })
}

pub(super) fn history_remove_grouped_tag_with_id(
    history: &ComPtr<IToastNotificationHistory>,
    tag: &str,
    group: &str,
    app: &str,
) -> ComResult<()> {
    with_hstring_ref(tag, |t| {
        with_hstring_ref(group, |g| {
            with_hstring_ref(app, |a| {
                // SAFETY: `history`, `t`, `g`, and `a` are valid for the call.
                unsafe { (history.vtbl().RemoveGroupedTagWithId)(history.as_raw(), t, g, a) }.ok()
            })
        })
    })
}

pub(super) fn history_get_with_id(
    history: &ComPtr<IToastNotificationHistory>,
    app: &str,
) -> ComResult<ComPtr<IVectorViewToast>> {
    let h2: ComPtr<IToastNotificationHistory2> = history.cast()?;
    with_hstring_ref(app, |a| {
        let mut out = ptr::null_mut();
        // SAFETY: `h2` and `a` are valid; `out` receives an owned `IVectorView<ToastNotification>`.
        let hr = unsafe { (h2.vtbl().GetHistoryWithId)(h2.as_raw(), a, &mut out) };
        // SAFETY: `out` is owned on success.
        unsafe { take_ptr(hr, out) }
    })
}

pub(super) fn vector_view_len(list: &ComPtr<IVectorViewToast>) -> ComResult<u32> {
    let mut len = 0u32;
    // SAFETY: `list` is live and `len` is writable.
    unsafe { (list.vtbl().Size)(list.as_raw(), &mut len) }.ok()?;
    Ok(len)
}

pub(super) fn vector_view_get(
    list: &ComPtr<IVectorViewToast>,
    index: u32,
) -> ComResult<ComPtr<IToastNotification>> {
    let mut out = ptr::null_mut();
    // SAFETY: `list` is live; `out` receives an owned `IToastNotification`.
    let hr = unsafe { (list.vtbl().GetAt)(list.as_raw(), index, &mut out) };
    // SAFETY: `out` is owned on success.
    unsafe { take_ptr(hr, out) }
}

pub(super) fn toast_first_text(toast: &ComPtr<IToastNotification>) -> Option<String> {
    let mut doc_raw = ptr::null_mut();
    // SAFETY: `toast` is live; `doc_raw` receives an owned `IXmlDocument`.
    let doc: ComPtr<IXmlDocument> =
        unsafe { take_ptr((toast.vtbl().Content)(toast.as_raw(), &mut doc_raw), doc_raw) }.ok()?;
    let nodes: ComPtr<IXmlNodeList> = with_hstring_ref("text", |tag| {
        let mut raw = ptr::null_mut();
        // SAFETY: `doc` and `tag` are live; `raw` receives an owned `IXmlNodeList`.
        let hr = unsafe { (doc.vtbl().GetElementsByTagName)(doc.as_raw(), tag, &mut raw) };
        // SAFETY: `raw` is owned on success.
        unsafe { take_ptr(hr, raw) }
    })
    .ok()?;
    let mut node_raw = ptr::null_mut();
    // SAFETY: `nodes` is live; `node_raw` receives an owned `IXmlNode` (`IInspectable`).
    let node: ComPtr<IInspectable> =
        unsafe { take_ptr((nodes.vtbl().Item)(nodes.as_raw(), 0, &mut node_raw), node_raw) }
            .ok()?;
    let ser: ComPtr<IXmlNodeSerializer> = node.cast().ok()?;
    let mut text_raw = ptr::null_mut();
    // SAFETY: `ser` is live; `text_raw` receives an owned `HSTRING`.
    unsafe { (ser.vtbl().InnerText)(ser.as_raw(), &mut text_raw) }.ok().ok()?;
    // SAFETY: `text_raw` is an owned `HSTRING` returned by `InnerText`.
    Some(unsafe { HString::from_raw(text_raw) }.to_string_lossy())
}

pub(super) fn activated_arguments(args: &ComPtr<IInspectable>) -> ComResult<String> {
    let ev: ComPtr<IToastActivatedEventArgs> = args.cast()?;
    let mut raw = ptr::null_mut();
    // SAFETY: `ev` is live; `raw` receives an owned `HSTRING`.
    unsafe { (ev.vtbl().Arguments)(ev.as_raw(), &mut raw) }.ok()?;
    // SAFETY: `raw` is an owned `HSTRING` returned by `Arguments`.
    Ok(unsafe { HString::from_raw(raw) }.to_string_lossy())
}

pub(super) fn activated_user_inputs(
    args: &ComPtr<IInspectable>,
    prefix: &str,
) -> Vec<(String, String)> {
    let Ok(ev2) = args.cast::<IToastActivatedEventArgs2>() else { return Vec::new() };
    let mut map_raw = ptr::null_mut();
    // SAFETY: `ev2` is live; `map_raw` receives an owned `IPropertySet`.
    let Ok(map) = (unsafe {
        take_ptr::<IInspectable>((ev2.vtbl().UserInput)(ev2.as_raw(), &mut map_raw), map_raw)
    }) else {
        return Vec::new();
    };
    let Ok(iterable) = map.cast::<IIterableKvp>() else { return Vec::new() };
    let mut it_raw = ptr::null_mut();
    // SAFETY: `iterable` is live; `it_raw` receives an owned `IIterator`.
    let Ok(it) = (unsafe {
        take_ptr::<IIteratorKvp>((iterable.vtbl().First)(iterable.as_raw(), &mut it_raw), it_raw)
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    loop {
        let mut has = 0u8;
        // SAFETY: `it` is live; `has` is a `u8` receiving WinRT `boolean` (0 or 1).
        if unsafe { (it.vtbl().HasCurrent)(it.as_raw(), &mut has) }.is_err() || has == 0 {
            break;
        }
        let mut pair_raw = ptr::null_mut();
        // SAFETY: `it` is live and `HasCurrent` returned non-zero.
        if let Ok(pair) = unsafe {
            take_ptr::<IKeyValuePair>((it.vtbl().Current)(it.as_raw(), &mut pair_raw), pair_raw)
        } {
            let mut k_raw = ptr::null_mut();
            // SAFETY: `pair` is live; `k_raw` receives an owned `HSTRING` on success.
            if unsafe { (pair.vtbl().Key)(pair.as_raw(), &mut k_raw) }.is_ok() {
                // SAFETY: `k_raw` is an owned `HSTRING` freed when `key` drops.
                let key = unsafe { HString::from_raw(k_raw) };
                let mut v_raw = ptr::null_mut();
                // SAFETY: `pair` is live; `v_raw` receives an owned `IInspectable`.
                if let Ok(val) = unsafe {
                    take_ptr::<IInspectable>((pair.vtbl().Value)(pair.as_raw(), &mut v_raw), v_raw)
                } && let Ok(pv) = val.cast::<IPropertyValue>()
                {
                    let mut s_raw = ptr::null_mut();
                    // SAFETY: `pv` is live; `s_raw` receives an owned `HSTRING`.
                    if unsafe { (pv.vtbl().GetString)(pv.as_raw(), &mut s_raw) }.is_ok() {
                        // SAFETY: `s_raw` is an owned `HSTRING` freed when `text` drops.
                        let text = unsafe { HString::from_raw(s_raw) };
                        out.push((
                            [prefix, key.to_string_lossy().as_str()].concat(),
                            text.to_string_lossy(),
                        ));
                    }
                }
            }
        }
        let mut moved = 0u8;
        // SAFETY: `it` is live; `moved` receives WinRT `boolean`.
        if unsafe { (it.vtbl().MoveNext)(it.as_raw(), &mut moved) }.is_err() || moved == 0 {
            break;
        }
    }
    out
}
