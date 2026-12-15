use super::{SystemScrollBars, parse_show_scroll_bars};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSPreferredScrollerStyleDidChangeNotification, NSScroller, NSScrollerStyle,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString, NSUserDefaults};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

static CURRENT: Mutex<Option<SystemScrollBars>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static CACHE: Cell<(u64, SystemScrollBars)> =
        const { Cell::new((0, SystemScrollBars::DEFAULT)) };
}

pub(super) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn store(state: SystemScrollBars) {
    let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    *cur = Some(state);
    let next = GENERATION.fetch_add(1, Ordering::Release).wrapping_add(1);
    drop(cur);
    if next != 0 {
        CACHE.with(|c| c.set((next, state)));
    }
}

pub(super) fn current() -> SystemScrollBars {
    let stamp = GENERATION.load(Ordering::Acquire);
    if stamp != 0 {
        let (cached_stamp, cached) = CACHE.with(Cell::get);
        if cached_stamp == stamp {
            return cached;
        }
    }
    let existing = {
        let cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        cur.map(|state| (GENERATION.load(Ordering::Acquire), state))
    };
    if let Some((settled, state)) = existing {
        if settled != 0 {
            CACHE.with(|c| c.set((settled, state)));
        }
        return state;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return SystemScrollBars::DEFAULT;
    };
    ensure_watched(mtm);
    let state = read(mtm);
    store(state);
    state
}

pub(super) fn reread() -> SystemScrollBars {
    let Some(mtm) = MainThreadMarker::new() else {
        return current();
    };
    let state = read(mtm);
    store(state);
    state
}

fn read(mtm: MainThreadMarker) -> SystemScrollBars {
    let defaults = NSUserDefaults::standardUserDefaults();
    let pref = defaults
        .stringForKey(&NSString::from_str("AppleShowScrollBars"))
        .map(|s| s.to_string());
    let style = NSScroller::preferredScrollerStyle(mtm);
    let jump_to_click = defaults.boolForKey(&NSString::from_str("AppleScrollerPagingBehavior"));
    SystemScrollBars {
        bars: parse_show_scroll_bars(pref.as_deref()),
        scroller_overlay: style == NSScrollerStyle::Overlay,
        jump_to_click,
    }
}

fn ensure_watched(_mtm: MainThreadMarker) {
    thread_local! { static WATCHING: Cell<bool> = const { Cell::new(false) }; }
    if WATCHING.replace(true) {
        return;
    }
    let block = block2::RcBlock::new(|_: NonNull<NSNotification>| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        store(read(mtm));
        for window in NSApplication::sharedApplication(mtm).windows().iter() {
            if let Some(view) = window.contentView() {
                view.setNeedsDisplay(true);
            }
        }
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: `NSPreferredScrollerStyleDidChangeNotification` is an immutable AppKit constant;
    // nil object/queue observes synchronously and `block` checks `MainThreadMarker` and owns
    // no non-`Send` state. The observer lives for the process, so its token is leaked.
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSPreferredScrollerStyleDidChangeNotification),
            None,
            None,
            &block,
        )
    };
    std::mem::forget(token);
}

pub(super) fn watch() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    ensure_watched(mtm);
    if GENERATION.load(Ordering::Acquire) == 0 {
        store(read(mtm));
    }
}
