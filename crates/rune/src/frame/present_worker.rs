//! A thread that finishes, submits and presents a surface's frames, so the event loop's thread
//! records a frame and moves on: wgpu-core encodes the recorded passes at `finish`, and
//! `finish`, `submit` and `present` are most of a simple frame's CPU time.
//!
//! One job is in flight at most. The owner calls `wait` before it next touches the surface
//! (acquire, configure, drop), because wgpu lends a surface one texture at a time.

use std::sync::mpsc;
use std::thread::JoinHandle;

use crate::machine::Effects;

type Job = Box<dyn FnOnce() + Send>;

pub(crate) struct PresentWorker {
    state: State,
    done: mpsc::Receiver<std::thread::Result<()>>,
    thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "android")]
    tid: std::sync::Arc<std::sync::atomic::AtomicI32>,
}

/// Where jobs run.
enum State {
    /// On the thread, which has finished the job before.
    Idle(mpsc::Sender<Job>),
    /// On the thread, which may still be running the last job sent.
    Busy(mpsc::Sender<Job>),
    /// On the owner's thread: a job panicked, or the worker is closing.
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// The owner waits for the job in flight.
    Wait,
    /// The thread took a job.
    Sent,
    /// The job waited for panicked.
    Panicked,
    /// The worker drops.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    /// Block for the job in flight's result.
    Recv,
}

fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    *state = match (std::mem::replace(state, State::Inline), event) {
        (State::Busy(jobs), Event::Wait) => {
            effects.push(Effect::Recv);
            State::Idle(jobs)
        }
        (State::Idle(jobs), Event::Sent) => State::Busy(jobs),
        (_, Event::Panicked | Event::Close) => State::Inline,
        (state, _) => state,
    };
    effects
}

impl PresentWorker {
    /// `None` when the thread can't be made; the caller presents on its own thread.
    pub(crate) fn spawn() -> Option<PresentWorker> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (finished, done) = mpsc::channel();
        #[cfg(target_os = "android")]
        let tid = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        #[cfg(target_os = "android")]
        let worker_tid = std::sync::Arc::clone(&tid);
        let thread = std::thread::Builder::new().name("rune present".into()).spawn(move || {
            #[cfg(any(target_os = "macos", target_os = "android"))]
            interactive();
            #[cfg(target_os = "android")]
            worker_tid.store(current_android_tid(), std::sync::atomic::Ordering::Release);
            while let Ok(job) = inbox.recv() {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                if finished.send(result).is_err() { break; }
            }
        }).ok()?;
        Some(PresentWorker {
            state: State::Idle(jobs),
            done,
            thread: Some(thread),
            #[cfg(target_os = "android")]
            tid,
        })
    }

    /// Returns the Android Linux thread ID (`gettid`) of the worker once started, for ADPF
    /// `APerformanceHintSession` registration.
    #[cfg(target_os = "android")]
    #[inline]
    pub(crate) fn android_tid(&self) -> Option<i32> {
        let id = self.tid.load(std::sync::atomic::Ordering::Acquire);
        (id > 0).then_some(id)
    }

    /// Runs `job` on the thread once the job before it has finished.
    pub(crate) fn run(&mut self, job: impl FnOnce() + Send + 'static) {
        self.wait();
        let State::Idle(jobs) = &self.state else { return job() };
        match jobs.send(Box::new(job)) {
            Ok(()) => { step(&mut self.state, Event::Sent); }
            Err(mpsc::SendError(job)) => job(),
        }
    }

    /// Blocks until the job in flight, if any, has finished. A job that panicked panics here,
    /// on the owner's thread, as it would have without the worker.
    pub(crate) fn wait(&mut self) {
        for Effect::Recv in step(&mut self.state, Event::Wait) {
            if let Ok(Err(panic)) = self.done.recv() {
                step(&mut self.state, Event::Panicked);
                std::panic::resume_unwind(panic);
            }
        }
    }
}

impl Drop for PresentWorker {
    fn drop(&mut self) {
        if matches!(self.state, State::Busy(_)) && !std::thread::panicking() { self.wait(); }
        step(&mut self.state, Event::Close);
        if let Some(thread) = self.thread.take() { thread.join().ok(); }
    }
}

/// Presents keep pace with the display only at the main thread's priority.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn interactive() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// Android `Process.THREAD_PRIORITY_URGENT_DISPLAY` (`-8`) and `THREAD_PRIORITY_DISPLAY` (`-4`).
#[cfg(any(target_os = "android", test))]
const ANDROID_PRIORITY_URGENT_DISPLAY: i32 = -8;
#[cfg(any(target_os = "android", test))]
const ANDROID_PRIORITY_DISPLAY: i32 = -4;

/// Raises an Android present worker thread's Linux nice value toward display priority without
/// downgrading a thread that already inherited a higher priority (lower nice value, such as
/// `THREAD_PRIORITY_TOP_APP_BOOST` at `-10`).
///
/// Tries `ANDROID_PRIORITY_URGENT_DISPLAY` (`-8`) first, then falls back to
/// `ANDROID_PRIORITY_DISPLAY` (`-4`) if the kernel or `RLIMIT_NICE` refuses `-8` (`EACCES` /
/// `EPERM`). Permission errors are ignored so worker startup never fails.
#[cfg(any(target_os = "android", test))]
fn raise_android_priority(
    current: Option<i32>,
    mut set_nice: impl FnMut(i32) -> bool,
) -> Option<i32> {
    for target in [ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY] {
        if current.is_some_and(|nice| nice <= target) {
            return None;
        }
        if set_nice(target) {
            return Some(target);
        }
    }
    None
}

/// Presents keep pace with the display only at display-thread priority: without a boost,
/// Android's EAS/CFS scheduler can place the periodic present worker on a LITTLE core or
/// preempt it behind lower-priority work on 120 Hz big.LITTLE SoCs.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn interactive() {
    let current = {
        // SAFETY: clears and reads the calling thread's own errno and Linux nice value
        // (`PRIO_PROCESS` with `who = 0` targets the calling thread on Android/Linux).
        unsafe {
            *libc::__errno() = 0;
            let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
            if nice == -1 && *libc::__errno() != 0 {
                None
            } else {
                Some(nice)
            }
        }
    };
    let _ = raise_android_priority(current, |target| {
        // SAFETY: updates only the calling thread's own nice value (`PRIO_PROCESS`, `who = 0`);
        // permission errors (`EACCES` / `EPERM`) return non-zero and are ignored.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, target) == 0 }
    });
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn current_android_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

#[cfg(test)]
#[path = "present_worker_tests.rs"]
mod tests;
