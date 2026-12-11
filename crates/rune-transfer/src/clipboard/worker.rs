#![forbid(unsafe_code)]

//! Restartable native clipboard worker slot, idle keep-alive retirement, and shared Linux
//! selection-ownership wake tracking.

use std::sync::Condvar;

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

struct RunningWorker {
    id: u64,
    sender: mpsc::Sender<Request>,
    handle: std::thread::JoinHandle<()>,
    completed: mpsc::Receiver<()>,
}

struct SlotState {
    worker: Option<RunningWorker>,
    keep_alive: Option<Duration>,
    next_id: u64,
    latest_write: Arc<AtomicU64>,
    active_threads: usize,
    #[cfg(test)]
    spawn_count: u64,
}

struct SlotInner {
    state: Mutex<SlotState>,
    exited: Condvar,
}

struct ExitGuard(Arc<SlotInner>);
impl Drop for ExitGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.active_threads = state.active_threads.saturating_sub(1);
        if state.active_threads == 0 {
            self.0.exited.notify_all();
        }
    }
}

#[allow(clippy::large_enum_variant, reason = "consumed immediately on the clipboard worker thread")]
enum RetireOutcome {
    Exit,
    Stay,
    Request(Request),
}

struct RetireContext {
    id: u64,
    inner: Arc<SlotInner>,
    wake_sender: mpsc::Sender<Request>,
}

impl RetireContext {
    fn keep_alive(&self) -> Option<Duration> { lock(&self.inner.state).keep_alive }

    /// Atomically checks the queue and keep-alive under the slot lock, detaching our own
    /// `JoinHandle` on retirement so exiting threads release OS resources immediately.
    fn try_retire(&self, recv: &mpsc::Receiver<Request>, idle_since: Instant) -> RetireOutcome {
        let mut state = lock(&self.inner.state);
        loop {
            match recv.try_recv() {
                Ok(Request::Wake) => continue,
                Ok(Request::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                    return RetireOutcome::Exit;
                }
                Ok(req) => return RetireOutcome::Request(req),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if state.worker.as_ref().is_none_or(|w| w.id != self.id) {
            return RetireOutcome::Exit;
        }
        let Some(due) = state.keep_alive.and_then(|d| idle_since.checked_add(d)) else {
            return RetireOutcome::Stay;
        };
        if rune_core::time::now() < due {
            return RetireOutcome::Stay;
        }
        let retired = state.worker.take();
        drop(state);
        // Dropping `RunningWorker` detaches our `JoinHandle` so thread resources reclaim on exit.
        drop(retired);
        RetireOutcome::Exit
    }
}

pub(super) struct WorkerSlot {
    inner: Arc<SlotInner>,
    run: Arc<dyn Fn(mpsc::Receiver<Request>, RetireContext) + Send + Sync>,
    forbid_in_test: bool,
}

impl WorkerSlot {
    pub(super) fn with_open<B: Backend + 'static>(
        open: impl Fn() -> Option<B> + Send + Sync + 'static,
        forbid_in_test: bool,
    ) -> Self {
        let open = Arc::new(open);
        Self {
            inner: Arc::new(SlotInner {
                state: Mutex::new(SlotState {
                    worker: None,
                    keep_alive: None,
                    next_id: 1,
                    latest_write: Arc::new(AtomicU64::new(0)),
                    active_threads: 0,
                    #[cfg(test)]
                    spawn_count: 0,
                }),
                exited: Condvar::new(),
            }),
            run: Arc::new(move |recv, ctx| {
                let open = Arc::clone(&open);
                run_worker(recv, move || open(), Some(ctx));
            }),
            forbid_in_test,
        }
    }

    #[cfg(test)]
    pub(super) fn new<B: Backend + 'static>(open: impl Fn() -> Option<B> + Send + Sync + 'static) -> Self {
        Self::with_open(open, false)
    }

    fn ensure_worker_locked(&self, state: &mut SlotState) -> mpsc::Sender<Request> {
        if let Some(worker) = &state.worker {
            return worker.sender.clone();
        }
        if self.forbid_in_test && cfg!(test) {
            panic!("unit test reached the OS clipboard; install a test clipboard (`rt.use_clipboard` or `Client::use_memory`)");
        }
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1).max(1);
        state.active_threads += 1;
        #[cfg(test)]
        { state.spawn_count += 1; }
        let (sender, recv) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let run = Arc::clone(&self.run);
        let wake_sender = sender.clone();
        #[allow(clippy::expect_used, reason = "clipboard worker thread spawn")]
        let handle = std::thread::Builder::new()
            .name("rune-clipboard".into())
            .spawn(move || {
                let _exit = ExitGuard(Arc::clone(&inner));
                run(recv, RetireContext { id, inner: Arc::clone(&inner), wake_sender });
                // Backend dropped (including Linux handoff / disconnect) before acknowledging completion.
                done.send(()).ok();
            })
            .expect("clipboard worker");
        let tx = sender.clone();
        state.worker = Some(RunningWorker { id, sender, handle, completed });
        tx
    }

    pub(super) fn send(&self, request: Request) -> bool {
        let mut state = lock(&self.inner.state);
        self.ensure_worker_locked(&mut state).send(request).is_ok()
    }

    pub(super) fn send_if_running(&self, request: Request) {
        let state = lock(&self.inner.state);
        if let Some(worker) = &state.worker {
            worker.sender.send(request).ok();
        }
    }

    pub(super) fn send_write(&self, mut copy: ClipboardWrite, notify: Option<Notify>, revision_before: Option<u64>) {
        let mut state = lock(&self.inner.state);
        let sender = self.ensure_worker_locked(&mut state);
        copy.bind(Route::System(sender.clone()));
        let generation = state.latest_write.fetch_add(1, Ordering::AcqRel) + 1;
        copy.stamp(generation, Arc::clone(&state.latest_write), revision_before);
        sender.send(Request::Write(copy, notify)).ok();
    }

    pub(super) fn send_write_direct(&self, offer: ClipboardOffer, reply: mpsc::Sender<Result<(), CopyError>>) -> bool {
        let mut state = lock(&self.inner.state);
        let sender = self.ensure_worker_locked(&mut state);
        let _ = state.latest_write.fetch_add(1, Ordering::AcqRel);
        sender.send(Request::WriteDirect { offer, reply }).is_ok()
    }

    /// Advances the write generation after a direct UI-thread write (Wayland focused
    /// `wl_data_device`) so any in-flight encode is superseded and, if the worker is already
    /// running, its secret hold / lost notice / pill state is released without spawning a thread.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    pub(super) fn note_external_write(&self) {
        let state = lock(&self.inner.state);
        state.latest_write.fetch_add(1, Ordering::AcqRel);
        if let Some(worker) = &state.worker {
            worker.sender.send(Request::SupersedeWrite).ok();
        }
    }

    pub(super) fn set_keep_alive(&self, keep_alive: Option<Duration>) {
        let mut state = lock(&self.inner.state);
        if state.keep_alive == keep_alive {
            return;
        }
        state.keep_alive = keep_alive;
        if let Some(worker) = &state.worker {
            worker.sender.send(Request::Wake).ok();
        }
    }

    pub(super) fn keep_alive(&self) -> Option<Duration> { lock(&self.inner.state).keep_alive }

    pub(super) fn shutdown(&self) {
        let running = lock(&self.inner.state).worker.take();
        if let Some(worker) = running {
            worker.sender.send(Request::Shutdown).ok();
            // A hung clipboard owner must not hang application exit. Join only after completion.
            if worker.completed.recv_timeout(Duration::from_millis(250)).is_ok() {
                worker.handle.join().ok();
            }
            return;
        }
        let deadline = rune_core::time::now() + Duration::from_millis(250);
        let mut state = lock(&self.inner.state);
        while state.active_threads > 0 {
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                break;
            }
            state = self.inner.exited.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android")))))]
    pub(super) fn is_running(&self) -> bool { lock(&self.inner.state).worker.is_some() }

    #[cfg(test)]
    pub(super) fn active_threads(&self) -> usize { lock(&self.inner.state).active_threads }

    #[cfg(test)]
    pub(super) fn spawn_count(&self) -> u64 { lock(&self.inner.state).spawn_count }

    #[cfg(test)]
    pub(super) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = rune_core::time::now() + timeout;
        let mut state = lock(&self.inner.state);
        while state.active_threads > 0 {
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                return false;
            }
            state = self.inner.exited.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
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
    retire: Option<RetireContext>,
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
                match ctx.try_retire(&recv, idle_since.unwrap_or(now)) {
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
                let wake_tx = ctx.wake_sender.clone();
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