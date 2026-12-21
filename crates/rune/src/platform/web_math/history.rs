//! Pure-Rust web history URL origin matching and relative-URL resolution.
//!
//! Kept under `platform/web_math` so origin checks, relative-reference resolution, and
//! headless `Runtime` history updates compile and run in native tests off `wasm32`.

use std::fmt;

/// Why a programmatic history URL update (`Tx::push_url` / `Tx::replace_url`) was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum HistoryError {
    /// Target URL has a different scheme, host, or port than the current page URL.
    CrossOrigin,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CrossOrigin => f.write_str("history URL must match the page origin"),
        }
    }
}

/// Split an `http://` or `https://` URL into `(scheme, authority, path_query_frag)`.
fn split_http_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let canon = if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        return None;
    };
    let tail_start = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(tail_start);
    if authority.is_empty() {
        return None;
    }
    Some((canon, authority, tail))
}

/// Normalized `(scheme, host_lower, port_if_non_default)` for an `http:` or `https:` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Origin {
    scheme: &'static str,
    host: String,
    port: Option<u16>,
}

/// Extracts the normalized origin of an `http:` or `https:` URL.
#[doc(hidden)]
pub fn parse_origin(url: &str) -> Option<Origin> {
    let (scheme, authority, _) = split_http_url(url)?;
    let canon_scheme = if scheme == "http" { "http" } else { "https" };
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
    let (host, port_str) = if let Some(rest) = host_port.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']')?;
        if ipv6.is_empty() {
            return None;
        }
        let port = if after.is_empty() { None } else { Some(after.strip_prefix(':')?) };
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = host_port.split_once(':') {
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };
    if host.is_empty() {
        return None;
    }
    let default_port = if canon_scheme == "http" { 80 } else { 443 };
    let port = match port_str {
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed = p.parse::<u16>().ok()?;
            (parsed != default_port).then_some(parsed)
        }
        None => None,
    };
    Some(Origin { scheme: canon_scheme, host, port })
}

/// Returns whether two `http:`/`https:` URLs share the same origin (case-insensitive scheme and
/// host, with default ports `80`/`443` normalized).
#[cfg(any(test, feature = "devtools"))]
#[doc(hidden)]
pub fn origins_match(a: &str, b: &str) -> bool {
    match (parse_origin(a), parse_origin(b)) {
        (Some(oa), Some(ob)) => oa == ob,
        _ => false,
    }
}

/// Resolves dot segments (`.` and `..`) in an absolute path starting with `/`.
fn normalize_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = String::from("/");
    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Resolves a validated history target (relative path/query/fragment or `http(s)://` URL) against
/// the current page URL `base`, refusing cross-origin transitions cleanly with
/// [`HistoryError::CrossOrigin`].
#[doc(hidden)]
pub fn resolve_same_origin(base: Option<&str>, target: &str) -> Result<String, HistoryError> {
    let has_scheme = target
        .find([':', '/', '?', '#'])
        .is_some_and(|i| target.as_bytes()[i] == b':');
    if target.starts_with("//") || has_scheme {
        let Some(target_origin) = parse_origin(target) else {
            return Err(HistoryError::CrossOrigin);
        };
        if let Some(base_origin) = base.and_then(parse_origin)
            && base_origin != target_origin
        {
            return Err(HistoryError::CrossOrigin);
        }
        return Ok(target.to_owned());
    }

    let Some(base_url) = base else {
        return Ok(target.to_owned());
    };
    let Some((scheme, authority, base_tail)) = split_http_url(base_url) else {
        return Ok(target.to_owned());
    };

    let (base_before_hash, _) = match base_tail.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (base_tail, None),
    };
    let (base_path, _) = match base_before_hash.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (base_before_hash, None),
    };
    let norm_base_path = if base_path.is_empty() { "/" } else { base_path };

    if target.starts_with('#') {
        let mut out = format!("{scheme}://{authority}{norm_base_path}");
        if let Some((_, query)) = base_before_hash.split_once('?') {
            out.push('?');
            out.push_str(query);
        }
        out.push_str(target);
        return Ok(out);
    }
    if target.starts_with('?') {
        return Ok(format!("{scheme}://{authority}{norm_base_path}{target}"));
    }

    let (target_path, target_suffix) = match target.find(['?', '#']) {
        Some(idx) => target.split_at(idx),
        None => (target, ""),
    };
    let combined = if target_path.starts_with('/') {
        normalize_path(target_path)
    } else {
        let dir = match norm_base_path.rfind('/') {
            Some(idx) => &norm_base_path[..=idx],
            None => "/",
        };
        normalize_path(&format!("{dir}{target_path}"))
    };
    Ok(format!("{scheme}://{authority}{combined}{target_suffix}"))
}

thread_local! {
    static LIVE_PAGE_URL_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static LIVE_PAGE_URL: std::cell::RefCell<Option<std::rc::Rc<str>>> = const { std::cell::RefCell::new(None) };
}

/// Monotonic generation of the thread-local live browser page URL cell.
#[inline]
#[doc(hidden)]
pub fn live_page_url_gen() -> u64 {
    LIVE_PAGE_URL_GEN.get()
}

/// Cheap `Rc<str>` clone of the thread-local live browser page URL cell, if seeded.
#[doc(hidden)]
pub fn live_page_url() -> Option<std::rc::Rc<str>> {
    LIVE_PAGE_URL.with_borrow(Clone::clone)
}

/// Updates the shared live browser page URL cell synchronously (normalizing empty strings to
/// `None`) and returns the stored `Rc<str>` when non-empty.
#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
#[doc(hidden)]
pub fn set_live_page_url(url: Option<&str>) -> Option<std::rc::Rc<str>> {
    let clean = url.filter(|u| !u.is_empty());
    LIVE_PAGE_URL.with_borrow_mut(|slot| {
        if slot.as_deref() == clean {
            return slot.clone();
        }
        *slot = clean.map(std::rc::Rc::from);
        LIVE_PAGE_URL_GEN.set(LIVE_PAGE_URL_GEN.get().wrapping_add(1));
        slot.clone()
    })
}

/// Clears the shared live browser page URL cell on web event-loop exit or test cleanup.
#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
#[doc(hidden)]
pub fn clear_live_page_url() {
    LIVE_PAGE_URL.with_borrow_mut(|slot| {
        if slot.take().is_some() {
            LIVE_PAGE_URL_GEN.set(LIVE_PAGE_URL_GEN.get().wrapping_add(1));
        }
    });
}

/// Result of attempting to synchronize one live web host (`Running` primary or sibling island) to
/// a programmatic URL change.
#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum UrlSyncOutcome {
    /// Host is currently borrowed (reentrant call inside a handler); caller must schedule a
    /// deferred flush once the borrow unwinds.
    Deferred,
    /// Host was reached and synchronized (or was already up to date).
    Synced,
    /// Host was dropped/unmounted and should be pruned from the registry.
    Gone,
}

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
type UrlSyncFn = std::rc::Rc<dyn Fn(&str, bool) -> UrlSyncOutcome>;

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
const MAX_DEFERRED_POPSTATES: usize = 64;

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
struct UrlSyncHost {
    id: u64,
    sync: UrlSyncFn,
    pending_popstates: Vec<std::rc::Rc<str>>,
    flushing: bool,
}

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
struct HostFlushGuard<'a> {
    hub: &'a std::cell::RefCell<UrlSyncHub>,
    host_id: u64,
}

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
impl Drop for HostFlushGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut h) = self.hub.try_borrow_mut()
            && let Some(host) = h.hosts.iter_mut().find(|entry| entry.id == self.host_id)
        {
            host.flushing = false;
        }
    }
}

/// Multi-host URL sync registry shared across the primary web app and every mounted sibling
/// island. Programmatic and `hashchange` deferrals collapse into `pending_url`, while each host
/// queues its own deferred `popstate` URLs in FIFO order so repeated or distinct `popstate` events
/// are preserved without double-firing unborrowed sibling islands.
#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
#[derive(Default)]
#[doc(hidden)]
pub struct UrlSyncHub {
    next_id: u64,
    hosts: Vec<UrlSyncHost>,
    pending_url: Option<std::rc::Rc<str>>,
}

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
fn cap_popstates(queue: &mut Vec<std::rc::Rc<str>>) {
    if queue.len() > MAX_DEFERRED_POPSTATES {
        let drop_n = queue.len() - MAX_DEFERRED_POPSTATES;
        queue.drain(..drop_n);
    }
}

#[cfg(any(target_arch = "wasm32", test, feature = "devtools"))]
impl UrlSyncHub {
    /// Registers a live host sync hook receiving `(href, is_popstate)` and returns its
    /// registration ID for removal on drop.
    #[doc(hidden)]
    pub fn register(
        &mut self,
        sync: impl Fn(&str, bool) -> UrlSyncOutcome + 'static,
    ) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.hosts.push(UrlSyncHost {
            id,
            sync: std::rc::Rc::new(sync),
            pending_popstates: Vec::new(),
            flushing: false,
        });
        id
    }

    /// Removes a host sync hook and any queued deferred `popstate` URLs when its
    /// `LocationWatch` drops.
    #[doc(hidden)]
    pub fn unregister(&mut self, id: u64) {
        self.hosts.retain(|entry| entry.id != id);
    }

    /// Clears all host registrations and any pending deferred URLs on event-loop teardown.
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.hosts.clear();
        self.pending_url = None;
    }

    /// Updates the shared live page URL cell synchronously and fans out `url` to every registered
    /// host without holding `hub` borrowed across callbacks. Returns `true` when any host was
    /// currently borrowed (`Deferred`) and needs a follow-up wake.
    #[doc(hidden)]
    pub fn dispatch_cell(hub: &std::cell::RefCell<Self>, url: &str) -> bool {
        let Some(url_rc) = set_live_page_url(Some(url)) else {
            return false;
        };
        Self::notify_programmatic_cell(hub, url_rc)
    }

    /// Updates the shared live page URL cell and latches a deferred sync wake when a
    /// non-`popstate` location callback arrived while its `Running` cell was already borrowed.
    #[doc(hidden)]
    pub fn defer_cell(hub: &std::cell::RefCell<Self>, url: &str) -> bool {
        let Some(url_rc) = set_live_page_url(Some(url)) else {
            return false;
        };
        hub.borrow_mut().pending_url = Some(url_rc);
        true
    }

    /// Returns whether `host_id` currently has queued deferred `popstate` URLs waiting to flush.
    #[doc(hidden)]
    pub fn has_pending_popstate(&self, host_id: u64) -> bool {
        self.hosts.iter().any(|entry| {
            entry.id == host_id && (entry.flushing || !entry.pending_popstates.is_empty())
        })
    }

    /// Returns whether `host_id` currently has queued deferred `popstate` URLs waiting to flush.
    #[doc(hidden)]
    pub fn has_pending_popstate_cell(hub: &std::cell::RefCell<Self>, host_id: u64) -> bool {
        hub.borrow().has_pending_popstate(host_id)
    }

    /// Delivers an arriving `popstate` `url` via `deliver` only when `host_id` has no queued
    /// deferred `popstate` entries; otherwise appends `url` behind the queue to preserve FIFO
    /// order. Also appends `url` when `deliver` returns `false` (for example when the host is
    /// currently borrowed). Never holds `hub` borrowed across `deliver`. Returns `true` when `url`
    /// was queued and the caller should schedule a flush wake.
    #[doc(hidden)]
    pub fn deliver_or_defer_popstate_cell(
        hub: &std::cell::RefCell<Self>,
        host_id: u64,
        url: &str,
        deliver: impl FnOnce() -> bool,
    ) -> bool {
        if Self::has_pending_popstate_cell(hub, host_id) || !deliver() {
            Self::defer_popstate_cell(hub, host_id, url)
        } else {
            false
        }
    }

    /// Updates the shared live page URL cell and appends `url` to `host_id`'s deferred `popstate`
    /// queue (preserving multiplicity and order while bounded to the newest entries).
    #[doc(hidden)]
    pub fn defer_popstate_cell(
        hub: &std::cell::RefCell<Self>,
        host_id: u64,
        url: &str,
    ) -> bool {
        let Some(url_rc) = set_live_page_url(Some(url)) else {
            return false;
        };
        let mut h = hub.borrow_mut();
        let Some(host) = h.hosts.iter_mut().find(|entry| entry.id == host_id) else {
            return false;
        };
        host.pending_popstates.push(url_rc);
        cap_popstates(&mut host.pending_popstates);
        true
    }

    /// Flushes queued per-host `popstate` events in FIFO order, then any deferred programmatic URL
    /// synchronization using the latest live URL. Returns `true` if a host is still borrowed.
    #[doc(hidden)]
    pub fn flush_cell(hub: &std::cell::RefCell<Self>) -> bool {
        let (pending_url, pending_hosts) = {
            let mut h = hub.borrow_mut();
            let pending_url = h.pending_url.take();
            let pending_hosts: Vec<(u64, usize)> = h
                .hosts
                .iter()
                .filter(|host| !host.flushing && !host.pending_popstates.is_empty())
                .map(|host| (host.id, host.pending_popstates.len()))
                .collect();
            (pending_url, pending_hosts)
        };
        if pending_url.is_none() && pending_hosts.is_empty() {
            return false;
        }
        let mut deferred = false;
        for (id, mut remaining) in pending_hosts {
            let _guard = {
                let mut h = hub.borrow_mut();
                let Some(host) = h
                    .hosts
                    .iter_mut()
                    .find(|entry| entry.id == id && !entry.flushing)
                else {
                    continue;
                };
                host.flushing = true;
                HostFlushGuard { hub, host_id: id }
            };
            while remaining > 0 {
                let next = {
                    let mut h = hub.borrow_mut();
                    h.hosts
                        .iter_mut()
                        .find(|entry| entry.id == id)
                        .and_then(|host| {
                            if host.pending_popstates.is_empty() {
                                None
                            } else {
                                let url_rc = host.pending_popstates.remove(0);
                                Some((host.sync.clone(), url_rc))
                            }
                        })
                };
                let Some((sync, url_rc)) = next else {
                    break;
                };
                remaining -= 1;
                match sync(url_rc.as_ref(), true) {
                    UrlSyncOutcome::Synced => {}
                    UrlSyncOutcome::Deferred => {
                        deferred = true;
                        let mut h = hub.borrow_mut();
                        if let Some(host) = h.hosts.iter_mut().find(|entry| entry.id == id) {
                            host.pending_popstates.insert(0, url_rc);
                            cap_popstates(&mut host.pending_popstates);
                        }
                        break;
                    }
                    UrlSyncOutcome::Gone => {
                        hub.borrow_mut().hosts.retain(|entry| entry.id != id);
                        break;
                    }
                }
            }
        }
        if let Some(pending) = pending_url {
            let target = live_page_url().unwrap_or(pending);
            deferred |= Self::notify_programmatic_cell(hub, target);
        }
        deferred
    }

    fn notify_programmatic_cell(hub: &std::cell::RefCell<Self>, url_rc: std::rc::Rc<str>) -> bool {
        let snapshot: Vec<(u64, UrlSyncFn)> =
            hub.borrow().hosts.iter().map(|entry| (entry.id, entry.sync.clone())).collect();
        let mut gone = Vec::new();
        let mut deferred = false;
        for (id, sync) in snapshot {
            match sync(url_rc.as_ref(), false) {
                UrlSyncOutcome::Deferred => deferred = true,
                UrlSyncOutcome::Synced => {}
                UrlSyncOutcome::Gone => gone.push(id),
            }
        }
        let mut h = hub.borrow_mut();
        if !gone.is_empty() {
            h.hosts.retain(|entry| !gone.contains(&entry.id));
        }
        if deferred {
            h.pending_url = Some(live_page_url().unwrap_or(url_rc));
        } else if live_page_url().as_deref() == Some(url_rc.as_ref()) {
            h.pending_url = None;
        }
        deferred
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
#[path = "history_tests.rs"]
mod tests;
