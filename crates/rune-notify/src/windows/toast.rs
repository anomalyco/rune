//! Post, track, list, and remove this process's WinRT toast notifications.

use std::sync::Mutex;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{DateTime, IReference, PropertyValue, TypedEventHandler};
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::core::{HSTRING, IInspectable, Interface, Ref};

use super::{
    CallbackGuard, SCHEME, app_id, decode, notifier_permission, run_in_winrt_mta,
    try_run_in_winrt_mta_async, try_run_in_winrt_mta_sync, xml_with_images,
};
use crate::windows_format::{
    self, ActivationGate, EventToken, HISTORY_OPEN_MAX_RETRIES, PostedTracker,
    PrebootHistoryTracker, REMOVAL_QUEUE_CAP, RemovalEffect, RemovalEvent, TrackedToast,
};
use crate::{Click, DeliveredNotification, Notification};

struct ToastHandle {
    /// Held so its `Activated` handler stays wired until detached.
    toast: ToastNotification,
    /// Event registration token returned by `ToastNotification::Activated`.
    activated: EventToken,
    /// Shared liveness flag checked by the `Activated` closure to drop late clicks after removal.
    gate: ActivationGate,
}

impl ToastHandle {
    fn new(toast: ToastNotification, token: i64, gate: ActivationGate) -> Self {
        Self {
            toast,
            activated: EventToken::new(token),
            gate,
        }
    }

    fn cancel(&self) {
        self.gate.cancel();
    }

    fn detach(&mut self) {
        self.gate.cancel();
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

fn cancel_all(entries: &[TrackedToast<ToastHandle>]) {
    for entry in entries {
        entry.handle.cancel();
    }
}

fn detach_all(entries: Vec<TrackedToast<ToastHandle>>) {
    for mut entry in entries {
        entry.handle.detach();
    }
}

fn detach_sync(entries: Vec<TrackedToast<ToastHandle>>) {
    if entries.is_empty() {
        return;
    }
    if let Err(failed_task) = try_run_in_winrt_mta_sync(Box::new(move || {
        detach_all(entries);
    })) {
        // The persistent MTA worker is unavailable; avoid invoking `RemoveActivated` / COM
        // `Release` on the caller thread outside a live MTA apartment.
        std::mem::forget(failed_task);
    }
}

fn detach_async(entries: Vec<TrackedToast<ToastHandle>>) {
    if entries.is_empty() {
        return;
    }
    if let Err(failed_task) = try_run_in_winrt_mta_async(Box::new(move || {
        detach_all(entries);
    })) {
        // The persistent MTA worker is unavailable; avoid invoking `RemoveActivated` / COM
        // `Release` on the caller thread outside a live MTA apartment.
        std::mem::forget(failed_task);
    }
}

struct RemovalQueueState {
    pending: Vec<RemovalEvent>,
    scheduled: bool,
    tracker: PrebootHistoryTracker,
    history_failures: u8,
}

impl RemovalQueueState {
    const fn new() -> Self {
        Self {
            pending: Vec::new(),
            scheduled: false,
            tracker: PrebootHistoryTracker::new(),
            history_failures: 0,
        }
    }
}

/// All WinRT toast operations (`post`, `delivered`, `detach_all`, and Action Center history
/// removals) run on the single persistent WinRT MTA dispatcher (`WINRT_MTA`), so `Show` and
/// `Remove*` are strictly serialized without holding any mutex across WinRT COM calls or user
/// activation callbacks.
static POSTED: Mutex<PostedTracker<ToastHandle>> = Mutex::new(PostedTracker::new());
static REMOVAL_QUEUE: Mutex<RemovalQueueState> = Mutex::new(RemovalQueueState::new());

fn enqueue_removal(cmd: RemovalEvent) {
    let should_schedule = {
        let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        windows_format::coalesce_queued_event(&mut queue.pending, cmd, REMOVAL_QUEUE_CAP);
        if queue.scheduled {
            false
        } else {
            queue.scheduled = true;
            true
        }
    };
    if should_schedule && try_run_in_winrt_mta_async(Box::new(drain_removal_batch)).is_err() {
        let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.scheduled = false;
    }
}

struct RemovalDrainGuard {
    finished: bool,
}

impl Drop for RemovalDrainGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let reschedule = {
            let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if queue.pending.is_empty() {
                queue.scheduled = false;
                false
            } else {
                true
            }
        };
        if reschedule && try_run_in_winrt_mta_async(Box::new(drain_removal_batch)).is_err() {
            let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            queue.scheduled = false;
        }
    }
}

fn drain_removal_batch() {
    let mut guard = RemovalDrainGuard { finished: false };
    let (mut batch, mut tracker, mut history_failures) = {
        let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if queue.pending.is_empty() {
            queue.scheduled = false;
            guard.finished = true;
            return;
        }
        (
            std::mem::take(&mut queue.pending),
            std::mem::take(&mut queue.tracker),
            queue.history_failures,
        )
    };

    let mut retry_batch = false;
    crate::caught("a toast removal", (), || {
        let Ok(history) = ToastNotificationManager::History() else {
            history_failures = history_failures.saturating_add(1);
            if history_failures >= HISTORY_OPEN_MAX_RETRIES {
                batch.clear();
                history_failures = 0;
            } else {
                retry_batch = true;
            }
            return;
        };
        history_failures = 0;

        let mut effects: Vec<RemovalEffect> = Vec::new();
        for event in batch.drain(..) {
            windows_format::coalesce_removal_effects(
                &mut effects,
                0,
                windows_format::step_preboot_history(&mut tracker, event),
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
                    let (superseded, stale) = {
                        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                        let superseded = posted.has_tag_posted_after(&tag, &group, seq);
                        let stale = if superseded {
                            Vec::new()
                        } else {
                            let stale = posted.remove_tag_in_group(&tag, &group);
                            cancel_all(&stale);
                            stale
                        };
                        (superseded, stale)
                    };
                    if !stale.is_empty() {
                        detach_all(stale);
                    }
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
                    let (superseded, stale) = {
                        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                        let superseded = posted.has_group_posted_after(&group, seq);
                        let stale = if superseded {
                            Vec::new()
                        } else {
                            let stale = posted.remove_group(&group);
                            cancel_all(&stale);
                            stale
                        };
                        (superseded, stale)
                    };
                    if !stale.is_empty() {
                        detach_all(stale);
                    }
                    let app_h = HSTRING::from(&app);
                    let group_h = HSTRING::from(&group);
                    if !superseded {
                        history.RemoveGroupWithId(&group_h, &app_h).ok();
                    } else {
                        for tag in &detached_tags {
                            let (tag_superseded, stale_tag) = {
                                let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                                let tag_superseded =
                                    posted.has_tag_posted_after(tag, &group, seq);
                                let stale_tag = if tag_superseded {
                                    Vec::new()
                                } else {
                                    let stale_tag = posted.remove_tag_in_group(tag, &group);
                                    cancel_all(&stale_tag);
                                    stale_tag
                                };
                                (tag_superseded, stale_tag)
                            };
                            if !stale_tag.is_empty() {
                                detach_all(stale_tag);
                            }
                            if !tag_superseded {
                                history
                                    .RemoveGroupedTagWithId(
                                        &HSTRING::from(tag),
                                        &group_h,
                                        &app_h,
                                    )
                                    .ok();
                            }
                        }
                        windows_format::coalesce_removal_effects(
                            &mut effects,
                            idx,
                            windows_format::step_preboot_history(
                                &mut tracker,
                                RemovalEvent::ResolveSupersededGroup { app, seq, group },
                            ),
                        );
                    }
                }
                RemovalEffect::QueryHistory { app } => {
                    let read_complete = || -> Option<Vec<(String, String)>> {
                        let list = history.GetHistoryWithId(&HSTRING::from(&app)).ok()?;
                        let count = list.Size().ok()?;
                        let mut entries = Vec::with_capacity(count as usize);
                        for i in 0..count {
                            let toast = list.GetAt(i).ok()?;
                            let tag = toast.Tag().ok()?.to_string_lossy();
                            let group = toast.Group().ok()?.to_string_lossy();
                            entries.push((tag, group));
                        }
                        Some(entries)
                    };
                    let follow_up = match read_complete() {
                        Some(entries) => RemovalEvent::HistoryLoaded { app, entries },
                        None => RemovalEvent::HistoryLoadFailed { app },
                    };
                    windows_format::coalesce_removal_effects(
                        &mut effects,
                        idx,
                        windows_format::step_preboot_history(&mut tracker, follow_up),
                    );
                }
            }
        }
    });

    let reschedule = {
        let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.tracker = tracker;
        queue.history_failures = history_failures;
        if retry_batch {
            let newer = std::mem::take(&mut queue.pending);
            for ev in batch {
                windows_format::coalesce_queued_event(&mut queue.pending, ev, REMOVAL_QUEUE_CAP);
            }
            for ev in newer {
                windows_format::coalesce_queued_event(&mut queue.pending, ev, REMOVAL_QUEUE_CAP);
            }
        }
        if queue.pending.is_empty() {
            queue.scheduled = false;
            false
        } else {
            true
        }
    };
    guard.finished = true;
    if reschedule && try_run_in_winrt_mta_async(Box::new(drain_removal_batch)).is_err() {
        let mut queue = REMOVAL_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.scheduled = false;
    }
}

pub(crate) fn set_click_retention(max: usize) -> usize {
    let (applied, evicted) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        let (applied, evicted) = posted.set_limit(max);
        cancel_all(&evicted);
        (applied, evicted)
    };
    if !evicted.is_empty() {
        detach_sync(evicted);
    }
    applied
}

pub(crate) fn post(n: &Notification) -> bool {
    let Some(app) = app_id() else { return false };
    let notification = n.clone();
    run_in_winrt_mta(move || post_on_mta(&app, &notification)).unwrap_or(false)
}

fn post_on_mta(app: &str, n: &Notification) -> bool {
    let tag = windows_format::toast_key(&n.id);
    let group = windows_format::toast_group(n.group.as_deref());
    let Ok(Some((notifier, mut handle))) = prepare_toast(app, n, &tag, &group) else {
        return false;
    };
    // Release `POSTED` before `notifier.Show` so no toast lock is held across WinRT COM calls or
    // any reentrant activation callback.
    let post_seq = POSTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reserve_post_seq(&tag, &group);
    let (shown, displaced) = if notifier.Show(&handle.toast).is_ok() {
        let displaced = {
            let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
            let displaced = posted.commit_post(post_seq, n.id.clone(), tag, group, handle);
            cancel_all(&displaced);
            displaced
        };
        (true, displaced)
    } else {
        handle.cancel();
        POSTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_reserved_post(post_seq, &tag, &group);
        handle.detach();
        (false, Vec::new())
    };
    if !displaced.is_empty() {
        detach_all(displaced);
    }
    shown
}

fn prepare_toast(
    app: &str,
    n: &Notification,
    tag: &str,
    group: &str,
) -> windows::core::Result<Option<(windows::UI::Notifications::ToastNotifier, ToastHandle)>> {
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
    let gate = ActivationGate::new();
    let click_gate = gate.clone();
    let click_id = n.id.clone();
    let token = toast.Activated(&TypedEventHandler::new(
        move |_sender: Ref<ToastNotification>, args: Ref<IInspectable>| {
            // A WinRT event runs on COM's thread: a panic must not unwind through it, so it is
            // logged and this one click is dropped.
            crate::caught("a toast click", Ok(()), || -> windows::core::Result<()> {
                if !click_gate.is_live() {
                    return Ok(());
                }
                let args = args.ok()?.cast::<ToastActivatedEventArgs>()?;
                let mut info = decode(&args.Arguments()?.to_string_lossy());
                if links && !info.iter().any(|(k, _)| k == crate::ACTION) {
                    return Ok(());
                }
                info.extend(typed(&args));
                if !click_gate.is_live() {
                    return Ok(());
                }
                // Dispatch with zero toast locks held so reentrant `post()`/`remove()` calls from
                // the user's `on_click` handler cannot deadlock.
                crate::deliver(Click {
                    id: click_id.clone(),
                    info,
                });
                Ok(())
            })
        },
    ))?;
    Ok(Some((notifier, ToastHandle::new(toast, token, gate))))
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
        let planned = posted.plan_remove(ids);
        cancel_all(&planned.1);
        planned
    };
    if !removed.is_empty() {
        detach_async(removed);
    }
    if known_pairs.is_empty() && unresolved_tags.is_empty() {
        return;
    }
    enqueue_removal(RemovalEvent::Remove {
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
        let planned = posted.plan_remove_group(&group_key);
        cancel_all(&planned.1);
        planned
    };
    if !removed.is_empty() {
        detach_async(removed);
    }
    enqueue_removal(RemovalEvent::RemoveGroup {
        app,
        seq,
        group: group_key,
        detached_tags,
    });
}

pub(crate) fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    let Some(app) = app_id() else {
        cb(Vec::new());
        return;
    };
    delivered_for_app(app, cb);
}

pub(crate) fn delivered_for_app(
    app: String,
    cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static,
) {
    let guard = CallbackGuard::new(cb, Vec::new());
    let _ = try_run_in_winrt_mta_async(Box::new(move || {
        let list = delivered_on_mta(&app);
        guard.deliver(list);
    }));
}

fn delivered_on_mta(app: &str) -> Vec<DeliveredNotification> {
    let Ok(history) = ToastNotificationManager::History() else {
        return Vec::new();
    };
    let Ok(list) = history.GetHistoryWithId(&HSTRING::from(app)) else {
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
