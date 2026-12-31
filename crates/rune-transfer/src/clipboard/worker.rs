#![forbid(unsafe_code)]

//! Restartable native clipboard worker slot, idle keep-alive retirement, and shared Linux
//! selection-ownership wake tracking.

#[cfg(any(target_os = "ios", test))]
use rune_core::Waker;

use super::request::{InFlightWriteGuard, TrackedRequest};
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

fn classify_request(msg: &TrackedRequest) -> ControlMsg {
    match msg.request {
        Request::Wake => ControlMsg::Wake,
        Request::Shutdown => ControlMsg::Shutdown,
        _ => ControlMsg::Work,
    }
}

struct WorkerRetire {
    ctx: RetireContext<TrackedRequest>,
    in_flight_writes: Arc<AtomicU64>,
    initial_mutation_gen: u64,
}

pub(super) struct WorkerSlot {
    slot: RetireSlot<TrackedRequest>,
    /// Write-only generation for `WriteStamp::superseded()` (never advanced by `Request::Clear`).
    latest_write: Arc<AtomicU64>,
    /// Mutation generation advanced by every write, clear, or supersede for `ReadPrefetched`.
    mutation_gen: Arc<AtomicU64>,
    in_flight_writes: Arc<AtomicU64>,
}

impl WorkerSlot {
    pub(super) fn with_open<B: Backend + 'static>(
        open: impl Fn() -> Option<B> + Send + Sync + 'static,
        forbid_in_test: bool,
    ) -> Self {
        let open = Arc::new(open);
        let latest_write = Arc::new(AtomicU64::new(0));
        let mutation_gen = Arc::new(AtomicU64::new(0));
        let in_flight_writes = Arc::new(AtomicU64::new(0));
        let slot = {
            let mutation_gen = Arc::clone(&mutation_gen);
            let in_flight_writes = Arc::clone(&in_flight_writes);
            RetireSlot::with_factory(
                "rune-clipboard",
                (forbid_in_test && cfg!(test)).then_some(FORBID_TEST_MSG),
                move || {
                    let open = Arc::clone(&open);
                    let initial_mutation_gen = mutation_gen.load(Ordering::Acquire);
                    let in_flight_writes = Arc::clone(&in_flight_writes);
                    move |recv, ctx| {
                        run_worker(
                            WorkerInbox::Tracked {
                                recv,
                                retire: WorkerRetire { ctx, in_flight_writes, initial_mutation_gen },
                            },
                            move || open(),
                        );
                    }
                },
            )
        };
        Self { slot, latest_write, mutation_gen, in_flight_writes }
    }

    #[cfg(test)]
    pub(super) fn new<B: Backend + 'static>(open: impl Fn() -> Option<B> + Send + Sync + 'static) -> Self {
        Self::with_open(open, false)
    }

    fn send_tracked(
        sender: &mpsc::Sender<TrackedRequest>,
        latest_write: &AtomicU64,
        mutation_gen: &AtomicU64,
        in_flight_writes: &Arc<AtomicU64>,
        request: Request,
    ) -> Option<Request> {
        let is_write = matches!(request, Request::Write(..) | Request::WriteDirect { .. });
        let is_mutating = request.is_mutating();
        if is_write {
            latest_write.fetch_add(1, Ordering::AcqRel);
        }
        let guard = if is_mutating {
            mutation_gen.fetch_add(1, Ordering::AcqRel);
            Some(InFlightWriteGuard::acquire(in_flight_writes))
        } else {
            None
        };
        match sender.send(TrackedRequest { request, _guard: guard }) {
            Ok(()) => None,
            Err(err) => Some(err.0.into_parts().0),
        }
    }

    pub(super) fn send(&self, request: Request) -> bool {
        let rejected = self.slot.with_sender(|sender| match sender {
            Some(tx) => Self::send_tracked(
                tx,
                &self.latest_write,
                &self.mutation_gen,
                &self.in_flight_writes,
                request,
            ),
            None => Some(request),
        });
        if let Some(rejected) = rejected {
            reply_no_clipboard(rejected);
            return false;
        }
        true
    }

    pub(super) fn send_if_running(&self, request: Request) {
        let rejected = self.slot.with_existing_sender(|sender| {
            sender.and_then(|tx| {
                Self::send_tracked(
                    tx,
                    &self.latest_write,
                    &self.mutation_gen,
                    &self.in_flight_writes,
                    request,
                )
            })
        });
        drop(rejected);
    }

    pub(super) fn send_write(&self, mut copy: ClipboardWrite, notify: Option<Notify>, revision_before: Option<u64>) {
        let rejected = self.slot.with_sender(|sender| {
            let Some(sender) = sender else {
                return Some(Request::Write(copy, notify));
            };
            copy.bind(Route::SystemTracked {
                sender: sender.clone(),
                in_flight_writes: Arc::clone(&self.in_flight_writes),
                mutation_gen: Arc::clone(&self.mutation_gen),
            });
            let generation = self.latest_write.fetch_add(1, Ordering::AcqRel) + 1;
            copy.stamp(generation, Arc::clone(&self.latest_write), revision_before);
            self.mutation_gen.fetch_add(1, Ordering::AcqRel);
            let guard = Some(InFlightWriteGuard::acquire(&self.in_flight_writes));
            match sender.send(TrackedRequest { request: Request::Write(copy, notify), _guard: guard }) {
                Ok(()) => None,
                Err(err) => Some(err.0.into_parts().0),
            }
        });
        if let Some(rejected) = rejected {
            reply_no_clipboard(rejected);
        }
    }

    pub(super) fn send_write_direct(
        &self,
        offer: ClipboardOffer,
        token: ClipboardOfferToken,
        reply: mpsc::Sender<Result<(), CopyError>>,
    ) -> bool {
        let rejected = self.slot.with_sender(|sender| match sender {
            Some(tx) => Self::send_tracked(
                tx,
                &self.latest_write,
                &self.mutation_gen,
                &self.in_flight_writes,
                Request::WriteDirect { offer, token, reply },
            ),
            None => Some(Request::WriteDirect { offer, token, reply }),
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
            self.mutation_gen.fetch_add(1, Ordering::AcqRel);
            if let Some(tx) = sender {
                tx.send(TrackedRequest::untracked(Request::SupersedeWrite)).ok();
            }
        });
    }

    pub(super) fn set_keep_alive(&self, keep_alive: Option<Duration>) {
        self.slot.set_keep_alive(keep_alive, TrackedRequest::untracked(Request::Wake));
    }

    pub(super) fn keep_alive(&self) -> Option<Duration> {
        self.slot.keep_alive()
    }

    pub(super) fn save_targets(&self, timeout: Duration) -> ClipboardHandoffOutcome {
        if timeout.is_zero() {
            return ClipboardHandoffOutcome::Skipped;
        }
        let (reply, rx) = mpsc::channel();
        let sent = self.slot.with_existing_sender(|sender| {
            sender.is_some_and(|tx| {
                tx.send(TrackedRequest::untracked(Request::SaveTargets { timeout, reply })).is_ok()
            })
        });
        if !sent {
            return ClipboardHandoffOutcome::Skipped;
        }
        let wait = super::process::clamp_handoff_timeout(timeout)
            .saturating_add(Duration::from_millis(150));
        #[cfg(target_os = "macos")]
        let received = super::macos::recv_pumping(&rx, wait);
        #[cfg(not(target_os = "macos"))]
        let received = rx.recv_timeout(wait);
        match received {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => ClipboardHandoffOutcome::TimedOut,
            Err(mpsc::RecvTimeoutError::Disconnected) => ClipboardHandoffOutcome::Skipped,
        }
    }

    pub(super) fn shutdown(&self) {
        let msg = TrackedRequest::untracked(Request::Shutdown);
        let bound = super::process::shutdown_join_bound();
        #[cfg(target_os = "macos")]
        if super::macos::is_main_thread() {
            let _waiter = super::macos::enter_main_waiter();
            self.slot.shutdown_with_pump(msg, bound, super::macos::drain_pending);
            return;
        }
        self.slot.shutdown_with_timeout(msg, bound);
    }

    #[cfg(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "android"))))]
    pub(super) fn is_running(&self) -> bool {
        self.slot.is_running()
    }

    #[cfg(test)]
    pub(super) fn ios_write_snapshot(&self) -> (u64, u64) {
        self.slot.with_existing_sender(|_| {
            (
                self.in_flight_writes.load(Ordering::Acquire),
                self.mutation_gen.load(Ordering::Acquire),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn latest_write_gen(&self) -> u64 {
        self.slot.with_existing_sender(|_| self.latest_write.load(Ordering::Acquire))
    }

    #[cfg(any(target_os = "ios", test))]
    fn queue_read(&self, purpose: Purpose, reply: mpsc::Sender<Reply>, wake: Waker) -> bool {
        self.slot.with_sender(|sender| {
            sender.is_some_and(|tx| {
                tx.send(TrackedRequest::untracked(Request::Read { purpose, reply, wake })).is_ok()
            })
        })
    }

    #[cfg(any(target_os = "ios", test))]
    fn finish_prefetched_read(
        &self,
        purpose: Purpose,
        content: Option<ClipboardContent>,
        revision: Option<u64>,
        write_gen: u64,
        reply: mpsc::Sender<Reply>,
        wake: Waker,
    ) -> Option<Option<ClipboardContent>> {
        enum Decision {
            Queued,
            Immediate(Option<ClipboardContent>),
            SpawnRead(Purpose, mpsc::Sender<Reply>, Waker),
        }
        let decision = self.slot.with_existing_sender(|sender| {
            let in_flight = self.in_flight_writes.load(Ordering::Acquire);
            let latest = self.mutation_gen.load(Ordering::Acquire);
            if in_flight > 0 || latest != write_gen {
                if let Some(tx) = sender {
                    return match tx.send(TrackedRequest::untracked(Request::Read { purpose, reply, wake })) {
                        Ok(()) => Decision::Queued,
                        Err(_) => Decision::Immediate(None),
                    };
                }
                return Decision::SpawnRead(purpose, reply, wake);
            }
            if let Some(tx) = sender {
                match tx.send(TrackedRequest::untracked(Request::ReadPrefetched {
                    purpose,
                    content,
                    revision,
                    write_gen,
                    reply,
                    wake,
                })) {
                    Ok(()) => return Decision::Queued,
                    Err(mpsc::SendError(tracked)) => match tracked.request {
                        Request::ReadPrefetched { content, .. } => return Decision::Immediate(content),
                        _ => return Decision::Immediate(None),
                    },
                }
            }
            Decision::Immediate(content)
        });
        match decision {
            Decision::Queued => None,
            Decision::Immediate(immediate) => Some(immediate),
            Decision::SpawnRead(purpose, reply, wake) => {
                if self.queue_read(purpose, reply, wake) { None } else { Some(None) }
            }
        }
    }

    /// Reads synchronously on the calling UIKit main thread when no writes are in flight,
    /// returning `Immediate` when the worker is not running or queuing `Request::ReadPrefetched`
    /// when running so `Core` reconciles `own_pills` without off-thread `UIPasteboard` reads.
    /// Falls back to queuing FIFO `Request::Read` whenever `in_flight_writes > 0`.
    #[cfg(any(target_os = "ios", test))]
    pub(super) fn try_read_sync_with(
        &self,
        purpose: Purpose,
        reply: mpsc::Sender<Reply>,
        wake: Waker,
        read_sync: impl FnOnce(Forms) -> (Option<ClipboardContent>, Option<u64>),
    ) -> native::IosSyncPaste {
        enum PreCheck {
            Proceed {
                running: bool,
                write_gen: u64,
                purpose: Purpose,
                reply: mpsc::Sender<Reply>,
                wake: Waker,
            },
            Done(native::IosSyncPaste),
            SpawnRead(Purpose, mpsc::Sender<Reply>, Waker),
        }
        let pre = self.slot.with_existing_sender(|sender| {
            if self.in_flight_writes.load(Ordering::Acquire) > 0 {
                if let Some(tx) = sender {
                    return PreCheck::Done(
                        match tx.send(TrackedRequest::untracked(Request::Read { purpose, reply, wake })) {
                            Ok(()) => native::IosSyncPaste::Queued,
                            Err(_) => native::IosSyncPaste::Immediate(None),
                        },
                    );
                }
                return PreCheck::SpawnRead(purpose, reply, wake);
            }
            PreCheck::Proceed {
                running: sender.is_some(),
                write_gen: self.mutation_gen.load(Ordering::Acquire),
                purpose,
                reply,
                wake,
            }
        });
        let (running, write_gen, purpose, reply, wake) = match pre {
            PreCheck::Proceed { running, write_gen, purpose, reply, wake } => {
                (running, write_gen, purpose, reply, wake)
            }
            PreCheck::Done(outcome) => return outcome,
            PreCheck::SpawnRead(purpose, reply, wake) => {
                return if self.queue_read(purpose, reply, wake) {
                    native::IosSyncPaste::Queued
                } else {
                    native::IosSyncPaste::Immediate(None)
                };
            }
        };
        let (content, revision) = read_sync(purpose.forms());
        if !running {
            let still_idle = self.slot.with_existing_sender(|sender| {
                self.in_flight_writes.load(Ordering::Acquire) == 0 && sender.is_none()
            });
            if still_idle {
                return native::IosSyncPaste::Immediate(content);
            }
        }
        match self.finish_prefetched_read(purpose, content, revision, write_gen, reply, wake) {
            Some(immediate) => native::IosSyncPaste::Immediate(immediate),
            None => native::IosSyncPaste::Queued,
        }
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
            run_worker(WorkerInbox::Untracked(recv), open);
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
        Request::WriteDirect { offer, reply, .. } => {
            offer.fire_lost();
            reply.send(Err(CopyError::Failed("no clipboard".into()))).ok();
        }
        Request::SaveTargets { reply, .. } => {
            reply.send(ClipboardHandoffOutcome::Skipped).ok();
        }
        Request::Read { purpose, reply, wake } => {
            if let Some(answer) = purpose.reply(None) && reply.send(answer).is_ok() { wake(); }
        }
        Request::ReadPrefetched { purpose, content, reply, wake, .. } => {
            if let Some(answer) = purpose.reply(content) && reply.send(answer).is_ok() { wake(); }
        }
        Request::Formats { id, reply, wake } => {
            if reply.send(Reply::Formats { id, formats: Vec::new() }).is_ok() { wake(); }
        }
        Request::FormatsDirect { reply } => { reply.send(Vec::new()).ok(); }
        Request::ReadFormat { id, reply, wake, .. } => {
            if reply.send(Reply::FormatData { id, data: None }).is_ok() { wake(); }
        }
        Request::ReadFormatWith { id, reply, wake, .. } => {
            if reply.send(Reply::FormatResult { id, result: Err(super::ClipboardReadError::Unavailable) }).is_ok() { wake(); }
        }
        Request::ReadFormatDirect { reply, .. } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryFormat { id, reply, wake, .. } => {
            if reply.send(Reply::FormatData { id, data: None }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryFormatWith { id, reply, wake, .. } => {
            if reply.send(Reply::FormatResult { id, result: Err(super::ClipboardReadError::Unavailable) }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryFormatDirect { reply, .. } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimary { id, reply, wake } => {
            if reply.send(Reply::PrimaryText { id, text: None }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "linux", test))]
        Request::ReadPrimaryDirect { reply } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "macos", test))]
        Request::ReadFind { id, reply, wake } => {
            if reply.send(Reply::PrimaryText { id, text: None }).is_ok() { wake(); }
        }
        #[cfg(any(target_os = "macos", test))]
        Request::ReadFindDirect { reply } => { reply.send(None).ok(); }
        #[cfg(any(target_os = "macos", test))]
        Request::WriteFind { .. } => {}
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        Request::SupersedeWrite => {}
        Request::Clear(_) | Request::ClearOffer(_) | Request::Shutdown | Request::Wake => {}
    }
}

enum WorkerInbox {
    Tracked { recv: mpsc::Receiver<TrackedRequest>, retire: WorkerRetire },
    #[cfg(test)]
    Untracked(mpsc::Receiver<Request>),
}

impl WorkerInbox {
    fn initial_mutation_gen(&self) -> u64 {
        match self {
            Self::Tracked { retire, .. } => retire.initial_mutation_gen,
            #[cfg(test)]
            Self::Untracked(_) => 0,
        }
    }

    fn retire(&self) -> Option<&WorkerRetire> {
        match self {
            Self::Tracked { retire, .. } => Some(retire),
            #[cfg(test)]
            Self::Untracked(_) => None,
        }
    }

    fn try_retire(&self, idle_since: Instant) -> Option<RetireOutcome<TrackedRequest>> {
        match self {
            Self::Tracked { recv, retire } => Some(retire.ctx.try_retire(
                recv,
                idle_since,
                |slot_ka| slot_ka.filter(|_| retire.in_flight_writes.load(Ordering::Acquire) == 0),
                classify_request,
            )),
            #[cfg(test)]
            Self::Untracked(_) => None,
        }
    }

    fn recv(&self, deadline: Option<Instant>) -> Result<TrackedRequest, mpsc::RecvTimeoutError> {
        fn wait<T>(rx: &mpsc::Receiver<T>, deadline: Option<Instant>) -> Result<T, mpsc::RecvTimeoutError> {
            match deadline {
                Some(at) => rx.recv_timeout(at.saturating_duration_since(rune_core::time::now())),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            }
        }
        match self {
            Self::Tracked { recv, .. } => wait(recv, deadline),
            #[cfg(test)]
            Self::Untracked(recv) => wait(recv, deadline).map(TrackedRequest::untracked),
        }
    }
}

fn run_worker<B: Backend>(
    inbox: WorkerInbox,
    mut open: impl FnMut() -> Option<B>,
) {
    let mut clipboard: Option<B> = None;
    let mut core = Core::with_mutation_gen(inbox.initial_mutation_gen());
    let mut idle_since: Option<Instant> = None;
    let mut pending: Option<TrackedRequest> = None;
    loop {
        let tracked = if let Some(req) = pending.take() {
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
                    let keep_alive = inbox.retire()?.ctx.keep_alive()?;
                    idle_since.unwrap_or(now).checked_add(keep_alive)
                })
                .flatten();
            if let Some(at) = retire_at
                && now >= at
                && let Some(outcome) = inbox.try_retire(idle_since.unwrap_or(now))
            {
                match outcome {
                    RetireOutcome::Exit => break,
                    RetireOutcome::Request(req) => { pending = Some(req); continue; }
                    RetireOutcome::Stay => continue,
                }
            }
            let deadline = match (core.next_check(), retire_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let received = inbox.recv(deadline);
            if let Some(cb) = &mut clipboard {
                core.tick(cb);
            }
            match received {
                Ok(tracked) => match &tracked.request {
                    Request::Shutdown => break,
                    Request::Wake => {
                        if clipboard.as_ref().is_some_and(|cb| !cb.is_alive()) {
                            clipboard = None;
                        }
                        continue;
                    }
                    _ => tracked,
                },
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if clipboard.as_ref().is_some_and(|cb| !cb.is_alive()) {
                        clipboard = None;
                    }
                    continue;
                }
            }
        };
        let (request, _write_guard) = tracked.into_parts();
        if matches!(request, Request::Shutdown) { break; }
        if matches!(request, Request::Wake) { continue; }
        let is_mutating = request.is_mutating();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        if matches!(request, Request::SupersedeWrite) && clipboard.is_none() && core.is_idle() {
            core.mutation_gen = core.mutation_gen.wrapping_add(1);
            idle_since = Some(rune_core::time::now());
            continue;
        }
        if let Request::SaveTargets { reply, .. } = &request && clipboard.is_none() {
            reply.send(ClipboardHandoffOutcome::Skipped).ok();
            continue;
        }
        if (matches!(request, Request::Clear(_)) && core.hold.is_free())
            || matches!(request, Request::ClearOffer(expected) if !core.matches_offer(expected))
        {
            core.mutation_gen = core.mutation_gen.wrapping_add(1);
            if !clipboard.as_ref().is_some_and(Backend::holds_selection) {
                idle_since = Some(rune_core::time::now());
            }
            continue;
        }
        if clipboard.as_ref().is_some_and(|cb| !cb.is_alive()) { clipboard = None; }
        if clipboard.is_none() {
            clipboard = open();
            if let (Some(cb), Some(r)) = (&mut clipboard, inbox.retire()) {
                let wake_tx = r.ctx.wake_sender();
                cb.set_ownership_wake(Arc::new(move || {
                    wake_tx.send(TrackedRequest::untracked(Request::Wake)).ok();
                }));
            }
        }
        let Some(cb) = &mut clipboard else {
            if is_mutating {
                core.mutation_gen = core.mutation_gen.wrapping_add(1);
            }
            reply_no_clipboard(request);
            idle_since = Some(rune_core::time::now());
            continue;
        };
        let is_write = matches!(request, Request::Write(..) | Request::WriteDirect { .. });
        let is_clear = matches!(request, Request::Clear(..) | Request::ClearOffer(_));
        core.handle(cb, request);
        if is_write {
            super::watch::note_own_revision(cb.revision());
        } else if is_clear {
            super::watch::note_own_revision(None);
        }
        if !core.is_idle() || cb.holds_selection() {
            idle_since = None;
        } else {
            idle_since = Some(rune_core::time::now());
        }
    }
    // Dropping `pending` and `inbox` releases every unconsumed `InFlightWriteGuard` and closes the
    // channel before backend teardown so concurrent callers also drop their guards on send failure.
    drop(pending);
    drop(inbox);
    if let Some(cb) = clipboard.as_mut() { core.clear(cb, None); }
    drop(clipboard);
}