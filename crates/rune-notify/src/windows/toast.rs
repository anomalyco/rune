//! Post, track, list, and remove this process's WinRT toast notifications.

use std::sync::{Mutex, mpsc};
use std::time::Duration;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{DateTime, IReference, PropertyValue, TypedEventHandler};
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::core::{HSTRING, IInspectable, Interface, Ref};

use super::{
    SCHEME, app_id, decode, enter_winrt_apartment, notifier_permission, run_in_winrt_mta,
    try_run_in_winrt_mta_async, try_run_in_winrt_mta_sync, xml_with_images,
};
use crate::windows_format::{
    self, EventToken, HISTORY_OPEN_MAX_RETRIES, PostedTracker, PrebootHistoryTracker,
    REMOVAL_QUEUE_CAP, RemovalEffect, RemovalEvent, TrackedToast, WorkerGateDecision,
    WorkerGateEvent, WorkerGateState,
};
use crate::{Click, DeliveredNotification, Notification};

const REMOVAL_BATCH_CAP: usize = 64;
const HISTORY_RETRY_WAIT: Duration = Duration::from_millis(50);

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

struct RemovalWorkerSlot {
    gate: WorkerGateState,
    tx: Option<mpsc::SyncSender<RemovalEvent>>,
    overflow: Vec<RemovalEvent>,
    prior_failures: u8,
}

impl RemovalWorkerSlot {
    const fn new() -> Self {
        Self {
            gate: WorkerGateState::Unstarted,
            tx: None,
            overflow: Vec::new(),
            prior_failures: 0,
        }
    }
}

/// Serializes `post()`'s `reserve_post_seq + notifier.Show + commit_post` against the background
/// worker's `has_*_posted_after + Remove*` WinRT calls so `Show` and `Remove*` are strictly
/// linearizable without ever blocking UI-thread `remove()` or `remove_group()`.
///
/// Lock order when nested: always `WINRT_MUTEX` before `POSTED`.
static WINRT_MUTEX: Mutex<()> = Mutex::new(());
static POSTED: Mutex<PostedTracker<ToastHandle>> = Mutex::new(PostedTracker::new());
static REMOVAL_WORKER: Mutex<RemovalWorkerSlot> = Mutex::new(RemovalWorkerSlot::new());

struct WorkerExitGuard {
    clean_exit: bool,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        if self.clean_exit {
            return;
        }
        let mut slot = REMOVAL_WORKER.lock().unwrap_or_else(|e| e.into_inner());
        let prior = slot.prior_failures;
        slot.tx = None;
        windows_format::step_worker_gate(
            &mut slot.gate,
            WorkerGateEvent::ChannelDisconnected {
                prior_failures: prior,
            },
        );
        slot.prior_failures = prior.saturating_add(1);
    }
}

fn send_removal(cmd: RemovalEvent) {
    let mut slot = REMOVAL_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let decision =
        windows_format::step_worker_gate(&mut slot.gate, WorkerGateEvent::AcquireForSend);
    let mut spawn_prior = match decision {
        WorkerGateDecision::DropDisabled => return,
        WorkerGateDecision::SpawnNow { prior_failures } => Some(prior_failures),
        WorkerGateDecision::UseRunning => None,
    };

    if spawn_prior.is_none() {
        if let Some(tx) = slot.tx.as_ref() {
            match tx.try_send(cmd) {
                Ok(()) => return,
                Err(mpsc::TrySendError::Full(full_cmd)) => {
                    windows_format::coalesce_queued_event(
                        &mut slot.overflow,
                        full_cmd,
                        REMOVAL_QUEUE_CAP,
                    );
                    return;
                }
                Err(mpsc::TrySendError::Disconnected(disconnected_cmd)) => {
                    windows_format::coalesce_queued_event(
                        &mut slot.overflow,
                        disconnected_cmd,
                        REMOVAL_QUEUE_CAP,
                    );
                    slot.tx = None;
                    let prior = slot.prior_failures;
                    windows_format::step_worker_gate(
                        &mut slot.gate,
                        WorkerGateEvent::ChannelDisconnected {
                            prior_failures: prior,
                        },
                    );
                    slot.prior_failures = prior.saturating_add(1);
                    return;
                }
            }
        } else {
            spawn_prior = Some(slot.prior_failures);
        }
    }

    let prior_failures = spawn_prior.unwrap_or(0);
    let (tx, rx) = mpsc::sync_channel::<RemovalEvent>(REMOVAL_QUEUE_CAP);
    if tx.try_send(cmd).is_err() {
        return;
    }
    if std::thread::Builder::new()
        .name("rune-toast-remove".into())
        .spawn(move || run_removal_worker(rx))
        .is_ok()
    {
        windows_format::step_worker_gate(&mut slot.gate, WorkerGateEvent::SpawnSucceeded);
        slot.prior_failures = 0;
        slot.tx = Some(tx);
    } else {
        windows_format::step_worker_gate(
            &mut slot.gate,
            WorkerGateEvent::SpawnFailed { prior_failures },
        );
        slot.prior_failures = prior_failures.saturating_add(1);
    }
}

fn take_overflow_events(target: &mut Vec<RemovalEvent>) {
    let drained = {
        let mut slot = REMOVAL_WORKER.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut slot.overflow)
    };
    for ev in drained {
        windows_format::coalesce_queued_event(target, ev, REMOVAL_QUEUE_CAP);
    }
}

fn run_removal_worker(rx: mpsc::Receiver<RemovalEvent>) {
    let mut exit_guard = WorkerExitGuard { clean_exit: false };
    let Some(_apartment) = enter_winrt_apartment() else {
        let mut slot = REMOVAL_WORKER.lock().unwrap_or_else(|e| e.into_inner());
        slot.tx = None;
        slot.overflow.clear();
        windows_format::step_worker_gate(&mut slot.gate, WorkerGateEvent::ApartmentFailed);
        exit_guard.clean_exit = true;
        return;
    };

    let mut tracker = PrebootHistoryTracker::default();
    let mut pending_events: Vec<RemovalEvent> = Vec::new();
    let mut effects: Vec<RemovalEffect> = Vec::new();
    let mut history_failures: u8 = 0;

    loop {
        if pending_events.is_empty() {
            take_overflow_events(&mut pending_events);
        }
        if pending_events.is_empty() {
            let Ok(first) = rx.recv() else {
                exit_guard.clean_exit = true;
                return;
            };
            windows_format::coalesce_queued_event(&mut pending_events, first, REMOVAL_QUEUE_CAP);
        } else if history_failures > 0 {
            match rx.recv_timeout(HISTORY_RETRY_WAIT) {
                Ok(next) => {
                    windows_format::coalesce_queued_event(
                        &mut pending_events,
                        next,
                        REMOVAL_QUEUE_CAP,
                    );
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    exit_guard.clean_exit = true;
                    return;
                }
            }
        }

        for _ in 0..REMOVAL_BATCH_CAP {
            match rx.try_recv() {
                Ok(next) => {
                    windows_format::coalesce_queued_event(
                        &mut pending_events,
                        next,
                        REMOVAL_QUEUE_CAP,
                    );
                }
                Err(_) => break,
            }
        }
        take_overflow_events(&mut pending_events);

        crate::caught("a toast removal", (), || {
            let Ok(history) = ToastNotificationManager::History() else {
                history_failures = history_failures.saturating_add(1);
                if history_failures >= HISTORY_OPEN_MAX_RETRIES {
                    pending_events.clear();
                    history_failures = 0;
                }
                return;
            };
            history_failures = 0;

            effects.clear();
            for event in pending_events.drain(..) {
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
                        let _winrt = WINRT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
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
                        let group_superseded = {
                            let _winrt = WINRT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
                            let superseded = POSTED
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .has_group_posted_after(&group, seq);
                            let app_h = HSTRING::from(&app);
                            let group_h = HSTRING::from(&group);
                            if !superseded {
                                history.RemoveGroupWithId(&group_h, &app_h).ok();
                            } else {
                                for tag in &detached_tags {
                                    let tag_superseded = POSTED
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .has_tag_posted_after(tag, &group, seq);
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
                            }
                            superseded
                        };
                        if group_superseded {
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
    }
}

pub(crate) fn set_click_retention(max: usize) -> usize {
    let (applied, evicted) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.set_limit(max)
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
    let (shown, displaced) = {
        let _winrt = WINRT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let post_seq = POSTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve_post_seq(&tag, &group);
        if notifier.Show(&handle.toast).is_ok() {
            let displaced = POSTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .commit_post(post_seq, n.id.clone(), tag, group, handle);
            (true, displaced)
        } else {
            POSTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel_reserved_post(post_seq, &tag, &group);
            handle.detach();
            (false, Vec::new())
        }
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
    Ok(Some((notifier, ToastHandle::new(toast, token))))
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
        detach_async(removed);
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
        detach_async(removed);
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
    run_in_winrt_mta(move || delivered_on_mta(&app)).unwrap_or_default()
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
