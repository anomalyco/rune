//! Post, track, list, and remove this process's WinRT toast notifications.

use std::sync::Mutex;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{DateTime, IReference, PropertyValue, TypedEventHandler};
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::core::{HSTRING, IInspectable, Interface, Ref};

use super::{SCHEME, app_id, decode, enter_winrt_apartment, notifier_permission, xml_with_images};
use crate::windows_format::{self, DEFAULT_GROUP, EventToken, PostedTracker, TrackedToast};
use crate::{Click, DeliveredNotification, Notification};

struct ToastHandle {
    /// Held so its `Activated` handler stays wired until detached.
    toast: ToastNotification,
    /// Event registration token returned by `ToastNotification::Activated`.
    activated: EventToken,
}

impl ToastHandle {
    fn new(toast: ToastNotification, token: i64) -> Self {
        Self { toast, activated: EventToken::new(token) }
    }

    fn detach(&mut self) {
        let toast = &self.toast;
        self.activated.detach_with(|token| {
            toast.RemoveActivated(token).ok();
        });
    }
}

impl Drop for ToastHandle {
    fn drop(&mut self) {
        self.detach();
    }
}

fn detach_all(entries: Vec<TrackedToast<ToastHandle>>) {
    for mut entry in entries {
        entry.handle.detach();
    }
}

static POSTED: Mutex<PostedTracker<ToastHandle>> = Mutex::new(PostedTracker::new());

pub(crate) fn set_click_retention(max: usize) -> usize {
    let (applied, evicted) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.set_limit(max)
    };
    if !evicted.is_empty() {
        let _apartment = enter_winrt_apartment();
        detach_all(evicted);
    }
    applied
}

pub(crate) fn post(n: &Notification) -> bool {
    let Some(app) = app_id() else { return false };
    let Some(_apartment) = enter_winrt_apartment() else { return false };
    let tag = windows_format::toast_key(&n.id);
    let group = windows_format::toast_group(n.group.as_deref());
    match show(&app, n, &tag, &group) {
        Ok(Some(handle)) => {
            let displaced = {
                let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                posted.insert_grouped(n.id.clone(), tag, group, handle)
            };
            detach_all(displaced);
            true
        }
        Ok(None) | Err(_) => false,
    }
}

fn show(app: &str, n: &Notification, tag: &str, group: &str) -> windows::core::Result<Option<ToastHandle>> {
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app))?;
    if !windows_format::should_post_for_permission(notifier_permission(&notifier)) {
        return Ok(None);
    }
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let avatar_uri = resolve_toast_image_uri(n.avatar.as_ref());
    let image_uri = resolve_toast_image_uri(n.image.as_ref());
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml_with_images(
        n,
        scheme.as_deref(),
        avatar_uri.as_deref(),
        image_uri.as_deref(),
    )))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(group))?;
    if let Some(universal_time) =
        windows_format::expiration_universal_time(now_filetime_100ns(), n.expires_after)
        && let Ok(boxed) = PropertyValue::CreateDateTime(DateTime { UniversalTime: universal_time })
        && let Ok(iref) = boxed.cast::<IReference<DateTime>>()
    {
        toast.SetExpirationTime(&iref).ok();
    }
    // With a scheme the body's click comes back as a link; a button's still comes here, unless
    // the install's activator takes it (`serve`).
    let links = scheme.is_some();
    let token = toast.Activated(&TypedEventHandler::new(move |sender: Ref<ToastNotification>, args: Ref<IInspectable>| {
        // A WinRT event runs on COM's thread: a panic must not unwind through it, so it is logged
        // and this one click is dropped.
        crate::caught("a toast click", Ok(()), || -> windows::core::Result<()> {
            let tag = sender.ok()?.Tag()?.to_string_lossy();
            let args = args.ok()?.cast::<ToastActivatedEventArgs>()?;
            let mut info = decode(&args.Arguments()?.to_string_lossy());
            if links && !info.iter().any(|(k, _)| k == crate::ACTION) { return Ok(()); }
            info.extend(typed(&args));
            let id = POSTED.lock().unwrap_or_else(|e| e.into_inner()).id_for_tag(&tag).map_or(tag, str::to_owned);
            crate::deliver(Click { id, info });
            Ok(())
        })
    }))?;
    let mut handle = ToastHandle::new(toast, token);
    if let Err(err) = notifier.Show(&handle.toast) {
        handle.detach();
        return Err(err);
    }
    Ok(Some(handle))
}

/// What the toast's text boxes held, under `rune.input.<id>`.
fn typed(args: &ToastActivatedEventArgs) -> Vec<(String, String)> {
    let Ok(set) = args.UserInput() else { return Vec::new() };
    let Ok(all) = set.First() else { return Vec::new() };
    let mut out = Vec::new();
    while all.HasCurrent().unwrap_or(false) {
        if let Ok(pair) = all.Current()
            && let (Ok(key), Ok(value)) = (pair.Key(), pair.Value())
            && let Ok(text) = value.cast::<windows::Foundation::IPropertyValue>().and_then(|v| v.GetString())
        {
            out.push(([crate::INPUT, key.to_string_lossy().as_str()].concat(), text.to_string_lossy()));
        }
        if !all.MoveNext().unwrap_or(false) { break; }
    }
    out
}

pub(crate) fn remove(ids: &[&str]) {
    let Some(app) = app_id() else { return };
    let Some(_apartment) = enter_winrt_apartment() else { return };
    let Ok(history) = ToastNotificationManager::History() else { return };
    let app_h = HSTRING::from(&app);
    let mut known_pairs: Vec<(String, String)> = Vec::new();
    let mut unresolved_tags: Vec<String> = Vec::new();
    let removed = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for id in ids {
            let tag = windows_format::toast_key(id);
            let entries = posted.remove_tag(&tag);
            if entries.is_empty() {
                unresolved_tags.push(tag);
            } else {
                for entry in &entries {
                    known_pairs.push((entry.tag.clone(), entry.group.clone()));
                }
                out.extend(entries);
            }
        }
        out
    };
    detach_all(removed);

    for (tag, group) in &known_pairs {
        history
            .RemoveGroupedTagWithId(&HSTRING::from(tag), &HSTRING::from(group), &app_h)
            .ok();
    }

    if !unresolved_tags.is_empty() {
        let default_group = HSTRING::from(DEFAULT_GROUP);
        for tag in &unresolved_tags {
            history
                .RemoveGroupedTagWithId(&HSTRING::from(tag), &default_group, &app_h)
                .ok();
        }
        // Toasts posted with a custom group before a process restart are not in `POSTED`; scan
        // `ToastNotificationHistory` once to find their actual Windows group.
        if let Ok(list) = history.GetHistoryWithId(&app_h) {
            let count = list.Size().unwrap_or(0);
            for i in 0..count {
                let Ok(toast) = list.GetAt(i) else { continue };
                let Ok(tag) = toast.Tag() else { continue };
                let tag_str = tag.to_string_lossy();
                if unresolved_tags.iter().any(|target| target == &tag_str)
                    && let Ok(group) = toast.Group()
                {
                    history.RemoveGroupedTagWithId(&tag, &group, &app_h).ok();
                }
            }
        }
    }
}

fn resolve_toast_image_uri(img: Option<&crate::NotificationImage>) -> Option<String> {
    let path = crate::image::resolve_local_file_path(img?)?;
    crate::image::path_to_file_uri(&path)
}

fn now_filetime_100ns() -> i64 {
    // SAFETY: `GetSystemTimeAsFileTime` reads the OS UTC wall clock into a `FILETIME` value.
    let ft = unsafe { GetSystemTimeAsFileTime() };
    (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
}

pub(crate) fn remove_group(group: &str) {
    if group.is_empty() {
        return;
    }
    let Some(app) = app_id() else { return };
    let Some(_apartment) = enter_winrt_apartment() else { return };
    let group_key = windows_format::toast_group(Some(group));
    if let Ok(history) = ToastNotificationManager::History() {
        history
            .RemoveGroupWithId(&HSTRING::from(&group_key), &HSTRING::from(&app))
            .ok();
    }
    let removed = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.remove_group(&group_key)
    };
    detach_all(removed);
}

pub(crate) fn delivered() -> Vec<DeliveredNotification> {
    let Some(app) = app_id() else { return Vec::new() };
    let Some(_apartment) = enter_winrt_apartment() else { return Vec::new() };
    let Ok(history) = ToastNotificationManager::History() else { return Vec::new() };
    let Ok(list) = history.GetHistoryWithId(&HSTRING::from(&app)) else { return Vec::new() };
    let count = list.Size().unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    let text_tag = HSTRING::from("text");
    for i in 0..count {
        let Ok(toast) = list.GetAt(i) else { continue };
        let tag = toast.Tag().map(|h| h.to_string_lossy()).unwrap_or_default();
        let id = POSTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .id_for_tag(&tag)
            .map_or(tag, str::to_owned);
        let raw_group = toast.Group().map(|h| h.to_string_lossy()).unwrap_or_default();
        let group = windows_format::group_from_toast(&raw_group);
        let title = toast
            .Content()
            .ok()
            .and_then(|doc| doc.GetElementsByTagName(&text_tag).ok())
            .and_then(|nodes| nodes.Item(0).ok())
            .and_then(|node| node.InnerText().ok())
            .map(|h| h.to_string_lossy())
            .unwrap_or_default();
        out.push(DeliveredNotification { id, group, title });
    }
    out
}
