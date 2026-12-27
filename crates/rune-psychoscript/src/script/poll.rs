//! Polling and multi-overlay surface routing for [`Script`].

use std::time::Duration;

use rune::Tx;

use super::{ClockSync, Inner, Script};
use crate::task;

impl Script {
    /// Registers an additional waker without replacing existing ones, for hosts sharing one
    /// [`Script`] across multiple overlays or windows.
    ///
    /// [`Script::set_waker`] replaces all registered wakers with a single waker.
    pub fn add_waker(&self, waker: rune::Waker) {
        self.inner.shared.add_waker(waker);
    }

    /// Like [`Script::poll`], but routes queued `scrollToIndex` targets and `onScroll` events only
    /// for `surface` into `tx`, leaving other surfaces' scroll work queued for their own overlay.
    ///
    /// Also arms `tx` for any pending timer deadline and returns `true` when the script's version
    /// changed since `surface` was last polled (for example, when a sibling overlay drained a due
    /// timer or async completion first).
    pub fn poll_for(&self, surface: &str, now: f64, tx: &mut Tx) -> bool {
        self.inner.poll_inner(now, tx, Some(&[surface]))
    }

    /// Like [`Script::poll_for`], for an overlay that renders zero or more named `surfaces`.
    ///
    /// Pass `&[]` from an overlay that renders no script surface so it never consumes another
    /// overlay's queued scroll targets or `onScroll` events.
    pub fn poll_surfaces(&self, surfaces: &[&str], now: f64, tx: &mut Tx) -> bool {
        self.inner.poll_inner(now, tx, Some(surfaces))
    }
}

impl Inner {
    pub(super) fn poll_inner(&self, now: f64, tx: &mut Tx, surfaces: Option<&[&str]>) -> bool {
        self.clock.set(now);
        self.clock_sync.set(match self.clock_sync.get() {
            ClockSync::WallClean | ClockSync::WallDirty { .. } => {
                ClockSync::WallDirty { at: rune::time::now() }
            }
            ClockSync::HostClean | ClockSync::HostDirty => ClockSync::HostDirty,
        });
        #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
        let reloaded = crate::watch::apply(self);
        #[cfg(not(all(feature = "watch", not(target_arch = "wasm32"))))]
        let reloaded = false;

        let scroll_to = self.scroll.borrow_mut().take_scroll_to_for(surfaces);
        for target in scroll_to {
            tx.instant();
            if target.inline {
                tx.scroll_into_view(format!("{}/{}", target.list_key, target.row_key));
            } else {
                tx.scroll_into_view_in(target.list_key, target.row_key);
            }
        }

        let arrived = self.shared.take_dirty();
        let pending_scroll = self.scroll.borrow_mut().take_pending_for(surfaces);
        let task_due = arrived || now >= self.deadline.get();
        let (scrolled, resumed) = if !task_due && pending_scroll.is_empty() {
            if surfaces.is_some() {
                let deadline = self.deadline.get();
                if deadline.is_finite()
                    && let Ok(wait) = Duration::try_from_secs_f64((deadline - now).max(0.0))
                {
                    tx.wake_after(wait);
                }
            }
            (false, 0)
        } else if let Some(vm) = self.vm() {
            let scrolled = if pending_scroll.is_empty() {
                false
            } else {
                self.deliver_scroll(&vm, pending_scroll, tx)
            };
            let resumed = if task_due {
                let resumed =
                    self.timed(&vm, |_, session| task::poll(session, now, self.options.poll_budget));
                self.settle(&vm, Some(tx), resumed > 0);
                resumed
            } else {
                0
            };
            (scrolled, resumed)
        } else {
            (false, 0)
        };

        let version_changed = match surfaces {
            Some(names) if !names.is_empty() => {
                self.scroll.borrow_mut().note_seen_version(names, self.version.get())
            }
            _ => false,
        };
        reloaded || scrolled || resumed > 0 || version_changed
    }
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rune::{Cx, Env, Runtime, el};

    use crate::{Script, Sources};

    #[test]
    fn poll_for_keeps_scroll_to_index_on_owning_overlay() {
        const SRC: &str = r#"
import * as ui from "@rune/ui";
let y = 0;
export function list() {
  return <col key="root">{ui.virtualList({
    key: "list", w: 100, h: 100, count: 100, estimatedRowHeight: 20,
    scrollToIndex: 50, onScroll: e => { y = e.y; }, renderRow: _i => ui.box({ h: 20 }),
  })}</col>;
}
export function offset() { return y; }
"#;
        let script = Rc::new(Script::new("shared", Sources::new().with("init.tsx", SRC)));
        assert!(script.error().is_none(), "{:?}", script.error());
        let mut a = Runtime::new(
            Rc::clone(&script),
            |s: &Rc<Script>, cx: &mut Cx<Rc<Script>>| s.surface(cx, "list"),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        let mut b = Runtime::new(
            Rc::clone(&script),
            |_: &Rc<Script>, _: &mut Cx<Rc<Script>>| el(),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        a.poll = Some(|s, now, tx| s.poll_for("list", now, tx));
        b.poll = Some(|s, now, tx| s.poll_surfaces(&[], now, tx));
        a.frame(0.0);
        for _ in 0..10 {
            b.frame(0.016);
            a.frame(0.016);
        }
        assert!(script.log().is_empty(), "{:?}", script.log());
        let y = script.query("offset", []).unwrap().as_f64().unwrap();
        assert!((y - 920.0).abs() < 1e-2, "expected y=920, got {y}");
    }

    #[test]
    fn add_waker_fans_out_to_all_registered_wakers() {
        let script = Script::new("wakers", Sources::new().with("init.js", "export const x = 1;"));
        let a = Arc::new(AtomicUsize::new(0));
        let b = Arc::new(AtomicUsize::new(0));
        let (a1, b1) = (Arc::clone(&a), Arc::clone(&b));
        script.add_waker(Arc::new(move || { a1.fetch_add(1, Ordering::SeqCst); }));
        script.add_waker(Arc::new(move || { b1.fetch_add(1, Ordering::SeqCst); }));
        script.inner.shared.wake();
        assert_eq!(a.load(Ordering::SeqCst), 1);
        assert_eq!(b.load(Ordering::SeqCst), 1);
    }
}