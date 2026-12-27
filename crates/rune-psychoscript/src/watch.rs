//! [`Script::watch`]: watches `.js`, `.jsx`, `.ts`, `.tsx` (excluding `.d.ts`), and `.json` files under a script
//! folder on a background thread with a 40 ms debounce and swaps the VM cleanly on the next
//! [`Script::poll`].

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_fs_watch::{RecursiveMode, WatchConfig, Watcher};

use crate::script::{Inner, LogLevel, Reload};
use crate::sources::{Compiled, Sources};
use crate::{Script, ScriptError};

/// Quiet window after a filesystem write before recompiling, coalescing multi-file saves.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(40);

/// Maximum time a continuous burst of writes may defer a reload.
const MAX_DEBOUNCE: Duration = Duration::from_millis(500);

type Ready = Arc<Mutex<WatchSlot>>;
type WatchOutcome = Result<(Sources, Compiled, Duration), ScriptError>;

#[derive(Default)]
pub(crate) enum WatchSlot {
    #[default]
    Idle,
    Saving,
    Ready(WatchOutcome),
}

enum WatchEvent {
    BeginSave,
    FinishSave(WatchOutcome),
    Poll,
}

enum WatchEffect {
    None,
    Prewarm,
    Apply(WatchOutcome),
}

impl WatchSlot {
    fn step(&mut self, event: WatchEvent) -> (WatchEffect, WatchSlot) {
        match event {
            WatchEvent::BeginSave => (
                WatchEffect::None,
                std::mem::replace(self, WatchSlot::Saving),
            ),
            WatchEvent::FinishSave(result) => (
                WatchEffect::None,
                std::mem::replace(self, WatchSlot::Ready(result)),
            ),
            WatchEvent::Poll => match std::mem::take(self) {
                WatchSlot::Idle => (WatchEffect::None, WatchSlot::Idle),
                WatchSlot::Saving => {
                    *self = WatchSlot::Saving;
                    (WatchEffect::Prewarm, WatchSlot::Idle)
                }
                WatchSlot::Ready(result) => (WatchEffect::Apply(result), WatchSlot::Idle),
            },
        }
    }
}

const MAX_PENDING_WATCH_ERRORS: usize = 16;

pub(crate) struct Watch {
    // Dropping `_watcher` drops the channel sender, waking and terminating the debounce worker.
    _watcher: rune_fs_watch::RecommendedWatcher,
    ready: Ready,
    errors: Arc<Mutex<Vec<String>>>,
}

pub(crate) fn is_watched_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if name.ends_with(".d.ts") {
        return false;
    }
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "jsx" | "ts" | "tsx" | "json")
    )
}

impl Script {
    /// Reloads from `dir` whenever a `.js`, `.jsx`, `.ts`, `.tsx` (excluding `.d.ts`), or `.json`
    /// file changes, debouncing bursts by 40 ms (capped at 500 ms) so multi-file saves trigger
    /// a single reload.
    #[inline]
    pub fn watch(&self, dir: impl AsRef<Path>) -> rune_fs_watch::Result<()> {
        self.watch_inner(dir.as_ref())
    }

    fn watch_inner(&self, dir: &Path) -> rune_fs_watch::Result<()> {
        let ready: Ready = Arc::default();
        let errors: Arc<Mutex<Vec<String>>> = Arc::default();
        let shared = self.inner().shared.clone();
        let cb_shared = shared.clone();
        let cb_errors = Arc::clone(&errors);
        let slot = ready.clone();
        // Only the worker thread needs an owned path; the watcher below borrows `dir`.
        let root: PathBuf = dir.to_owned();
        let explicit_entry = self
            .inner()
            .sources
            .borrow()
            .explicit_entry()
            .map(str::to_owned);
        let initial_sources = self.inner().sources.borrow().clone();
        let (tx, rx) = mpsc::channel::<()>();

        std::thread::Builder::new()
            .name("psychoscript-watch".to_owned())
            .spawn(move || {
                let mut last: Option<(Sources, Option<Compiled>)> = Some((initial_sources, None));
                while rx.recv().is_ok() {
                    // Coalesce bursts until 40 ms of quiet elapses (capped at 500 ms).
                    let burst_start = rune::time::now();
                    loop {
                        let remaining = MAX_DEBOUNCE.saturating_sub(burst_start.elapsed());
                        if remaining.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(DEBOUNCE.min(remaining)) {
                            Ok(()) => continue,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    let sources = Sources::from_dir(&root)
                        .map(|s| match &explicit_entry {
                            Some(e) => s.entry(e),
                            None => s,
                        })
                        .map_err(|e| ScriptError::new(crate::ErrorKind::Missing, e.to_string()));
                    if let (Ok(sources), Some((seen, _))) = (&sources, &last)
                        && sources == seen
                    {
                        continue;
                    }
                    let prev = slot
                        .lock()
                        .ok()
                        .map(|mut s| s.step(WatchEvent::BeginSave).1);
                    drop(prev);
                    shared.mark();
                    shared.wake();
                    let start = rune::time::now();
                    let result = sources.and_then(|sources| {
                        let compiled = match &last {
                            Some((_, Some(previous))) => sources.compile_from(previous),
                            _ => sources.compile(),
                        }?;
                        last = Some((sources.clone(), Some(compiled.clone())));
                        Ok((sources, compiled, start.elapsed()))
                    });
                    let prev = slot
                        .lock()
                        .ok()
                        .map(|mut s| s.step(WatchEvent::FinishSave(result)).1);
                    drop(prev);
                    shared.mark();
                    shared.wake();
                }
            })
            .map_err(rune_fs_watch::Error::io)?;

        let mut watcher = Watcher::with_config(
            move |event: rune_fs_watch::Result<rune_fs_watch::Event>| {
                let event = match event {
                    Ok(event) => event,
                    Err(err) => {
                        let msg = format!("file watcher error: {err}");
                        if let Ok(mut list) = cb_errors.lock()
                            && list.len() < MAX_PENDING_WATCH_ERRORS
                            && list.last() != Some(&msg)
                        {
                            list.push(msg);
                        }
                        cb_shared.mark();
                        cb_shared.wake();
                        return;
                    }
                };
                if !event.need_rescan() {
                    if !event.kind.is_modify() && !event.kind.is_create() && !event.kind.is_remove()
                    {
                        return;
                    }
                    if !event.paths.is_empty() && !event.paths.iter().any(|p| is_watched_path(p)) {
                        return;
                    }
                }
                tx.send(()).ok();
            },
            WatchConfig::new().follow_symlinks(false),
        )?;
        watcher.watch(dir, RecursiveMode::Recursive)?;
        *self.inner().watch.borrow_mut() = Some(Watch {
            _watcher: watcher,
            ready,
            errors,
        });
        Ok(())
    }
}

/// Returns `true` while a watched reload is actively compiling or already compiled and waiting
/// for the next `poll()` to swap it in.
pub(crate) fn has_pending_reload(inner: &Inner) -> bool {
    inner
        .watch
        .try_borrow()
        .ok()
        .and_then(|w| {
            w.as_ref().map(|w| {
                w.ready
                    .lock()
                    .is_ok_and(|s| matches!(*s, WatchSlot::Saving | WatchSlot::Ready(Ok(_))))
            })
        })
        .unwrap_or(false)
}

pub(crate) fn apply(inner: &Inner) -> bool {
    let (pending_errors, effect) = inner
        .watch
        .borrow()
        .as_ref()
        .map(|w| {
            let errs = w
                .errors
                .lock()
                .map(|mut list| std::mem::take(&mut *list))
                .unwrap_or_default();
            let effect = w
                .ready
                .lock()
                .ok()
                .map(|mut s| s.step(WatchEvent::Poll).0)
                .unwrap_or(WatchEffect::None);
            (errs, effect)
        })
        .unwrap_or((Vec::new(), WatchEffect::None));
    for err in pending_errors {
        inner.log(LogLevel::Error, &err);
    }
    match effect {
        WatchEffect::None => false,
        WatchEffect::Prewarm => {
            inner.prewarm();
            false
        }
        WatchEffect::Apply(Err(err)) => {
            inner.drop_spare();
            inner.log(LogLevel::Error, &err.message);
            false
        }
        WatchEffect::Apply(Ok((sources, compiled, compile))) => match inner.swap(compiled) {
            Ok(report) => {
                inner.set_sources(sources);
                inner.note_reload(Reload { compile, ..report });
                true
            }
            Err(err) => {
                inner.log(LogLevel::Error, &err.message);
                false
            }
        },
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
