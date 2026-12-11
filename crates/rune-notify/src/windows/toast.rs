//! Post, track, list, and remove this process's WinRT toast notifications.

use std::sync::{Mutex, mpsc};

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{DateTime, IReference, PropertyValue, TypedEventHandler};
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::core::{HSTRING, IInspectable, Interface, Ref};

use super::{SCHEME, app_id, decode, enter_winrt_apartment, notifier_permission, xml_with_images};
use crate::windows_format::{
    self, EventToken, PostedTracker, PrebootHistoryState, RemovalEffect, RemovalEvent, TrackedToast,
};
use crate::{Click, DeliveredNotification, Notification};

const REMOVAL_BATCH_CAP: usize = 64;

struct ToastHandle {
    /// Held so its `Activated` handler stays wired until detached.
    toast: ToastNotification,
    /// Event registration token returned by `ToastNotification::Activated`.
    activated: EventToken,
}

impl ToastHandle {
    fn new(toast: ToastNotification, token: i64) -> Self {
        Self {
            toast,
            activated: EventToken::new(token),
        }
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
static REMOVAL_WORKER: Mutex<Option<mpsc::Sender<RemovalEvent>>> = Mutex::new(None);

fn send_removal(mut cmd: RemovalEvent) {
    let mut slot = REMOVAL_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = slot.as_ref() {
        match tx.send(cmd) {
            Ok(()) => return,
            Err(err) => {
                cmd = err.0;
                *slot = None;
            }
        }
    }
    let (tx, rx) = mpsc::channel::<RemovalEvent>();
    if tx.send(cmd).is_err() {
        return;
    }
    if std::thread::Builder::new()
        .name("rune-toast-remove".into())
        .spawn(move || run_removal_worker(rx))
        .is_ok()
    {
        *slot = Some(tx);
    }
}

fn run_removal_worker(rx: mpsc::Receiver<RemovalEvent>) {
    let Some(_apartment) = enter_winrt_apartment() else {
        return;
    };
    let mut state = PrebootHistoryState::default();
    let mut batch = Vec::new();
    let mut effects = Vec::new();
    while let Ok(first) = rx.recv() {
        batch.clear();
        batch.push(first);
        while batch.len() < REMOVAL_BATCH_CAP {
            match rx.try_recv() {
                Ok(next) => batch.push(next),
                Err(_) => break,
            }
        }
        let Ok(history) = ToastNotificationManager::History() else {
            continue;
        };
        effects.clear();
        for event in batch.drain(..) {
            windows_format::coalesce_removal_effects(
                &mut effects,
                0,
                windows_format::step_preboot_history(&mut state, event),
            );
        }
        let mut idx = 0;
        while idx < effects.len() {
            let effect = effects[idx].clone();
            idx += 1;
            match effect {
                RemovalEffect::RemoveGroupedTag {
                    app,
                    seq,
                    tag,
                    group,
                } => {
                    let superseded = POSTED
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .has_tag_posted_after(&tag, &group, seq);
                    if !superseded {
                        history
                            .RemoveGroupedTagWithId(
                                &HSTRING::from(&tag),
                                &HSTRING::from(&group),
                                &HSTRING::from(&app),
                            )
                            .ok();
                    }
                }
                RemovalEffect::RemoveGroup {
                    app,
                    seq,
                    group,
                    detached_tags,
                } => {
                    let group_superseded = POSTED
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .has_group_posted_after(&group, seq);
                    let app_h = HSTRING::from(&app);
                    let group_h = HSTRING::from(&group);
                    if !group_superseded {
                        history.RemoveGroupWithId(&group_h, &app_h).ok();
                    } else {
                        for tag in &detached_tags {
                            let tag_superseded = POSTED
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .has_tag_posted_after(tag, &group, seq);
                            if !tag_superseded {
                                history
                                    .RemoveGroupedTagWithId(&HSTRING::from(tag), &group_h, &app_h)
                                    .ok();
                            }
                        }
                    }
                }
                RemovalEffect::QueryHistory { app } => {
                    let follow_up = match history.GetHistoryWithId(&HSTRING::from(&app)) {
                        Ok(list) => {
                            let count = list.Size().unwrap_or(0);
                            let mut entries = Vec::with_capacity(count as usize);
                            for i in 0..count {
                                let Ok(toast) = list.GetAt(i) else { continue };
                                let Ok(tag) = toast.Tag() else { continue };
                                let Ok(group) = toast.Group() else { continue };
                                entries.push((tag.to_string_lossy(), group.to_string_lossy()));
                            }
                            RemovalEvent::HistoryLoaded { app, entries }
                        }
                        Err(_) => RemovalEvent::HistoryLoadFailed { app },
                    };
                    windows_format::coalesce_removal_effects(
                        &mut effects,
                        idx,
                        windows_format::step_preboot_history(&mut state, follow_up),
                    );
                }
            }
        }
    }
}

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
    let Some(_apartment) = enter_winrt_apartment() else {
        return false;
    };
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

fn show(
    app: &str,
    n: &Notification,
    tag: &str,
    group: &str,
) -> windows::core::Result<Option<ToastHandle>> {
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
        && let Ok(boxed) = PropertyValue::CreateDateTime(DateTime {
            UniversalTime: universal_time,
        })
        && let Ok(iref) = boxed.cast::<IReference<DateTime>>()
    {
        toast.SetExpirationTime(&iref).ok();
    }
    // With a scheme the body's click comes back as a link; a button's still comes here, unless
    // the install's activator takes it (`serve`).
    let links = scheme.is_some();
    let token = toast.Activated(&TypedEventHandler::new(
        move |sender: Ref<ToastNotification>, args: Ref<IInspectable>| {
            // A WinRT event runs on COM's thread: a panic must not unwind through it, so it is logged
            // and this one click is dropped.
            crate::caught("a toast click", Ok(()), || -> windows::core::Result<()> {
                let tag = sender.ok()?.Tag()?.to_string_lossy();
                let args = args.ok()?.cast::<ToastActivatedEventArgs>()?;
                let mut info = decode(&args.Arguments()?.to_string_lossy());
                if links && !info.iter().any(|(k, _)| k == crate::ACTION) {
                    return Ok(());
                }
                info.extend(typed(&args));
                let id = POSTED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .id_for_tag(&tag)
                    .map_or(tag, str::to_owned);
                crate::deliver(Click { id, info });
                Ok(())
            })
        },
    ))?;
    let mut handle = ToastHandle::new(toast, token);
    if let Err(err) = notifier.Show(&handle.toast) {
        handle.detach();
        return Err(err);
    }
    Ok(Some(handle))
}

/// What the toast's text boxes held, under `rune.input.<id>`.
fn typed(args: &ToastActivatedEventArgs) -> Vec<(String, String)> {
    let Ok(set) = args.UserInput() else {
        return Vec::new();
    };
    let Ok(all) = set.First() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while all.HasCurrent().unwrap_or(false) {
        if let Ok(pair) = all.Current()
            && let (Ok(key), Ok(value)) = (pair.Key(), pair.Value())
            && let Ok(text) = value
                .cast::<windows::Foundation::IPropertyValue>()
                .and_then(|v| v.GetString())
        {
            out.push((
                [crate::INPUT, key.to_string_lossy().as_str()].concat(),
                text.to_string_lossy(),
            ));
        }
        if !all.MoveNext().unwrap_or(false) {
            break;
        }
    }
    out
}

pub(crate) fn remove(ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    let Some(app) = app_id() else { return };
    let (seq, removed, known_pairs, unresolved_tags) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.plan_remove(ids)
    };
    if !removed.is_empty() {
        let _apartment = enter_winrt_apartment();
        detach_all(removed);
    }
    if known_pairs.is_empty() && unresolved_tags.is_empty() {
        return;
    }
    send_removal(RemovalEvent::Remove {
        app,
        seq,
        known_pairs,
        unresolved_tags,
    });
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
    let group_key = windows_format::toast_group(Some(group));
    let (seq, removed, detached_tags) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.plan_remove_group(&group_key)
    };
    if !removed.is_empty() {
        let _apartment = enter_winrt_apartment();
        detach_all(removed);
    }
    send_removal(RemovalEvent::RemoveGroup {
        app,
        seq,
        group: group_key,
        detached_tags,
    });
}

pub(crate) fn delivered() -> Vec<DeliveredNotification> {
    let Some(app) = app_id() else {
        return Vec::new();
    };
    let Some(_apartment) = enter_winrt_apartment() else {
        return Vec::new();
    };
    let Ok(history) = ToastNotificationManager::History() else {
        return Vec::new();
    };
    let Ok(list) = history.GetHistoryWithId(&HSTRING::from(&app)) else {
        return Vec::new();
    };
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
        let raw_group = toast
            .Group()
            .map(|h| h.to_string_lossy())
            .unwrap_or_default();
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
