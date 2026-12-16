#![forbid(unsafe_code)]

//! Restartable native clipboard worker slot, idle keep-alive retirement, and shared Linux
//! selection-ownership wake tracking.

use super::retire::{ControlMsg, RetireContext, RetireOutcome, RetireSlot};
use super::*;

/// Shared ownership flag for Linux Wayland/X11 clipboard backends: tracks whether the backend
/// holds an active selection or in-flight transfer and wakes the clipboard worker on `true -> false`.
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[derive(Default)]
pub(super) struct SelectionOwnership {
    active: AtomicBool,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
impl SelectionOwnership {
    pub(super) fn is_active(&self) -> bool { self.active.load(Ordering::Acquire) }

    pub(super) fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.wake) = Some(wake);
    }

    pub(super) fn set_active(&self, now_active: bool) {
        let prev = self.active.swap(now_active, Ordering::AcqRel);
        if prev && !now_active && let Some(wake) = lock(&self.wake).clone() {
            wake();
        }
    }
}

const FORBID_TEST_MSG: &str = "unit test reached the OS clipboard; install a test clipboard (`rt.use_clipboard` or `Client::use_memory`)";

fn classify_request(req: &Request) -> ControlMsg {
    match req {
        Request::Wake => ControlMsg::Wake,
        Request::Shutdown => ControlMsg::Shutdown,
        _ => ControlMsg::Work,
    }
}

pub(super) struct WorkerSlot {
    slot: RetireSlot<Request>,
    latest_write: Arc<AtomicU64>,
}

impl WorkerSlot {
    pub(super) fn with_open<B: Backend + 'static>(
        open: impl Fn() -> Option<B> + Send + Sync + 'static,
        forbid_in_test: bool,
    ) -> Self {
        let open = Arc::new(open);
        let slot = RetireSlot::new(
            "rune-clipboard",
            (forbid_in_test && cfg!(test)).then_some(FORBID_TEST_MSG),
            move |recv, ctx| {
                let open = Arc::clone(&open);
                run_worker(recv, move || open(), Some(ctx));
            },
        );
        Self {
            slot,
            latest_write: Arc::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub(super) fn new<B: Backend + 'static>(open: impl Fn() -> Option<B> + Send + Sync + 'static) -> Self {
        Self::with_open(open, false)
    }

    pub(super) fn send(&self, request: Request) -> bool {
        match self.slot.send(request) {
            Ok(()) => true,
            Err(rejected) => {
                reply_no_clipboard(rejected);
                false
            }
        }
    }

    pub(super) fn send_if_running(&self, request: Request) {
        self.slot.send_if_running(request);
    }

    pub(super) fn send_write(&self, mut copy: ClipboardWrite, notify: Option<Notify>, revision_before: Option<u64>) {
        let rejected = self.slot.with_sender(|sender| {
            let Some(sender) = sender else {
                return Some(Request::Write(copy, notify));
            };
            copy.bind(Route::System(sender.clone()));
            let generation = self.latest_write.fetch_add(1, Ordering::AcqRel) + 1;
            copy.stamp(generation, Arc::clone(&self.latest_write), revision_before);
            sender.send(Request::Write(copy, notify)).err().map(|err| err.0)
        });
        if let Some(rejected) = rejected {
            reply_no_clipboard(rejected);
        }
    }

    pub(super) fn send_write_direct(&self, offer: ClipboardOffer, reply: mpsc::Sender<Result<(), CopyError>>) -> bool {
        let rejected = self.slot.with_sender(|sender| {
            let Some(sender) = sender else {
                return Some(Request::WriteDirect { offer, reply });
            };
            let _ = self.latest_write.fetch_add(1, Ordering::AcqRel);
            sender
                .send(Request::WriteDirect { offer, reply })
                .err()
                .map(|err| err.0)
        });
        if let Some(rejected) = rejected {
            reply_no_clipboard(rejected);
            return false;
        }
        true
    }

    /// Advances the write generation after a direct UI-thread write (Wayland focused
    /// `wl_data_device`) atomically with enqueueing `SupersedeWrite` under the slot lock so a
    /// concurrent worker write cannot interleave and have its own state cleared.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    pub(super) fn note_external_write(&self) {
        self.slot.with_existing_sender(|sender| {
            self.latest_write.fetch_add(1, Ordering::AcqRel);
            if let Some(tx) = sender {
                tx.send(Request::SupersedeWrite).ok();
            }
        });
    }

    pub(super) fn set_keep_alive(&self, keep_alive: Option<Duration>) {
        self.slot.set_keep_alive(keep_alive, Request::Wake);
    }

    pub(super) fn keep_alive(&self) -> Option<Duration> {
        self.slot.keep_alive()
    }

    pub(super) fn shutdown(&self) {
        self.slot.shutdown(Request::Shutdown);
    }

    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android")))))]
    pub(super) fn is_running(&self) -> bool {
        self.slot.is_running()
    }

    #[cfg(test)]
    pub(super) fn active_threads(&self) -> usize {
        self.slot.active_threads()
    }

    #[cfg(test)]
    pub(super) fn spawn_count(&self) -> u64 {
        self.slot.spawn_count()
    }

    #[cfg(test)]
    pub(super) fn wait_idle(&self, timeout: Duration) -> bool {
        self.slot.wait_idle(timeout)
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) { self.shutdown(); }
}

#[cfg(test)]
pub(super) struct Worker {
    pub(super) sender: mpsc::Sender<Request>,
    latest_write: Arc<AtomicU64>,
    join: Mutex<Option<(std::thread::JoinHandle<()>, mpsc::Receiver<()>)>>,
}
#[cfg(test)]
impl Worker {
    pub(super) fn spawn<B: Backend + 'static>(open: impl FnMut() -> Option<B> + Send + 'static) -> Self {
        let (sender, recv) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let handle = std::thread::Builder::new().name("rune-clipboard".into()).spawn(move || {
            run_worker(recv, open, None);
            // Backend dropped (including Linux handoff) before acknowledging completion.
            done.send(()).ok();
        }).expect("clipboard worker");
        Self { sender, latest_write: Arc::new(AtomicU64::new(0)), join: Mutex::new(Some((handle, completed))) }
    }
    pub(super) fn send_write(&self, mut copy: ClipboardWrite, notify: Option<Notify>, revision_before: Option<u64>) {
        let generation = self.latest_write.fetch_add(1, Ordering::AcqRel) + 1;
        copy.stamp(generation, self.latest_write.clone(), revision_before);
        self.sender.send(Request::Write(copy, notify)).ok();
    }
    pub(super) fn stop(&self) {
        let Some((handle, completed)) = lock(&self.join).take() else { return };
        self.sender.send(Request::Shutdown).ok();
        // A hung clipboard owner must not hang application exit. Join only after completion.
        if completed.recv_timeout(Duration::from_millis(250)).is_ok() { handle.join().ok(); }
    }
}

fn reply_no_clipboard(request: Request) {
    match request {
        Request::Write(mut copy, notify) => {
            copy.fire_lost();
            if let Some(r) = copy.take_copy_reply() { r.send(Err(CopyImageError::Failed("no clipboard".into()))); }
            if let Some(slot) = copy.slot() {
                slot.set(SecretState::Failed("no clipboard".into()));
                if let Some(n) = notify { n.send(); }
            }
        }
        Request::WriteDirect { offer, reply } => {
            offer.fire_lost();
            reply.send(Err(CopyError::Failed("no clipboard".into()))).ok();
        }
        Request::Read { purpose, reply, wake } => {
            if let Some(answer) = purpose.reply(None) && reply.send(answer).is_ok() { wake(); }
        }
        Request::Formats { id, reply, wake } => {
            if reply.send(Reply::Formats { id, formats: Vec::new() }).is_ok() { wake(); }
        }
        Request::FormatsDirect { reply } => { reply.send(Vec::new()).ok(); }
        Request::ReadFormat { id, reply, wake, .. } => {
            if reply.send(Reply::FormatData { id, data: None }).is_ok() { wake(); }
        }
        Request::ReadFormatDirect { reply, .. } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryFormat { id, reply, wake, .. } => {
            if reply.send(Reply::FormatData { id, data: None }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryFormatDirect { reply, .. } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimary { id, reply, wake } => {
            if reply.send(Reply::PrimaryText { id, text: None }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryDirect { reply } => { reply.send(None).ok(); }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        Request::SupersedeWrite => {}
        Request::Clear(_) | Request::Shutdown | Request::Wake => {}
    }
}

fn run_worker<B: Backend>(
    recv: mpsc::Receiver<Request>,
    mut open: impl FnMut() -> Option<B>,
    retire: Option<RetireContext<Request>>,
) {
    let mut clipboard: Option<B> = None;
    let mut core = Core::default();
    let mut idle_since: Option<Instant> = None;
    let mut pending: Option<Request> = None;
    loop {
        let request = if let Some(req) = pending.take() {
            req
        } else {
            let now = rune_core::time::now();
            let busy = !core.is_idle() || clipboard.as_ref().is_some_and(Backend::holds_selection);
            if busy {
                idle_since = None;
            } else if idle_since.is_none() {
                idle_since = Some(now);
            }
            let retire_at = (!busy)
                .then(|| {
                    let keep_alive = retire.as_ref()?.keep_alive()?;
                    idle_since.unwrap_or(now).checked_add(keep_alive)
                })
                .flatten();
            if let (Some(ctx), Some(at)) = (&retire, retire_at) && now >= at {
                match ctx.try_retire(&recv, idle_since.unwrap_or(now), |slot_ka| slot_ka, classify_request) {
                    RetireOutcome::Exit => break,
                    RetireOutcome::Request(req) => { pending = Some(req); continue; }
                    RetireOutcome::Stay => continue,
                }
            }
            let deadline = match (core.next_check(), retire_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let received = match deadline {
                Some(at) => recv.recv_timeout(at.saturating_duration_since(rune_core::time::now())),
                None => recv.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            if let Some(cb) = &mut clipboard {
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
                cb.refresh_ownership();
                core.tick(cb);
            }
            match received {
                Ok(Request::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Request::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {
                    if clipboard.as_ref().is_some_and(|cb| !cb.is_alive()) {
                        clipboard = None;
                    }
                    continue;
                }
                Ok(request) => request,
            }
        };
        if matches!(request, Request::Shutdown) { break; }
        if matches!(request, Request::Wake) { continue; }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        if matches!(request, Request::SupersedeWrite) && clipboard.is_none() && core.is_idle() {
            idle_since = Some(rune_core::time::now());
            continue;
        }
        if matches!(request, Request::Clear(_)) && core.hold.is_free() {
            if !clipboard.as_ref().is_some_and(Backend::holds_selection) {
                idle_since = Some(rune_core::time::now());
            }
            continue;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        if let Some(cb) = &mut clipboard {
            cb.refresh_ownership();
        }
        if clipboard.as_ref().is_some_and(|cb| !cb.is_alive()) { clipboard = None; }
        if clipboard.is_none() {
            clipboard = open();
            if let (Some(cb), Some(ctx)) = (&mut clipboard, &retire) {
                let wake_tx = ctx.wake_sender();
                cb.set_ownership_wake(Arc::new(move || { wake_tx.send(Request::Wake).ok(); }));
            }
        }
        let Some(cb) = &mut clipboard else {
            reply_no_clipboard(request);
            idle_since = Some(rune_core::time::now());
            continue;
        };
        core.handle(cb, request);
        if !core.is_idle() || cb.holds_selection() {
            idle_since = None;
        } else {
            idle_since = Some(rune_core::time::now());
        }
    }
    if let Some(cb) = clipboard.as_mut() { core.clear(cb, None); }
    drop(clipboard);
}