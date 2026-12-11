//! Post, track and remove this process's WinRT toast notifications.

use std::sync::Mutex;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, IInspectable, Interface, Ref};

use super::{SCHEME, app_id, decode, enter_winrt_apartment, notifier_permission, xml};
use crate::windows_format::{self, EventToken, PostedTracker, TrackedToast};
use crate::{Click, Notification};

/// Every toast this process posts goes in one group, so `remove` finds it by its tag.
const GROUP: &str = "rune";
/// Windows caps a toast's tag at 64 characters.
const TAG_MAX: usize = 64;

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
    let tag = tag(&n.id);
    match show(&app, n, &tag) {
        Ok(Some(handle)) => {
            let displaced = {
                let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                posted.insert(n.id.clone(), tag, handle)
            };
            detach_all(displaced);
            true
        }
        Ok(None) | Err(_) => false,
    }
}

fn show(app: &str, n: &Notification, tag: &str) -> windows::core::Result<Option<ToastHandle>> {
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app))?;
    if !windows_format::should_post_for_permission(notifier_permission(&notifier)) {
        return Ok(None);
    }
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml(n, scheme.as_deref())))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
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
    let group = HSTRING::from(GROUP);
    let app_h = HSTRING::from(&app);
    let removed = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for id in ids {
            let tag = tag(id);
            history.RemoveGroupedTagWithId(&HSTRING::from(&tag), &group, &app_h).ok();
            out.extend(posted.remove_tag(&tag));
        }
        out
    };
    detach_all(removed);
}

/// A tag Windows accepts for `id`: the id itself, or a hash of a longer one.
fn tag(id: &str) -> String {
    // At most `TAG_MAX` bytes is at most `TAG_MAX` chars; past that, stop counting at the first
    // char beyond the limit instead of walking the whole id.
    if id.len() <= TAG_MAX || id.chars().nth(TAG_MAX).is_none() {
        return id.to_owned();
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    format!("{:016x}", h.finish())
}
