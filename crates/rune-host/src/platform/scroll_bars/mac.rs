use super::{SystemScrollBars, parse_show_scroll_bars};
use rune_objc::app_kit::{
    NSApplication, NSPreferredScrollerStyleDidChangeNotification, NSScroller, NSScrollerStyle,
    NSWindow,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread, NSUserDefaults};
use rune_objc::{NSString, RcBlock};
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

#[doc(hidden)] pub fn generation() -> u64 {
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

#[doc(hidden)] pub fn current() -> SystemScrollBars {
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
    if !NSThread::is_main_thread() {
        return SystemScrollBars::DEFAULT;
    }
    ensure_watched();
    let state = read();
    store(state);
    state
}

#[doc(hidden)] pub fn reread() -> SystemScrollBars {
    if !NSThread::is_main_thread() {
        return current();
    }
    let state = read();
    store(state);
    state
}

fn read() -> SystemScrollBars {
    let defaults = NSUserDefaults::standard_user_defaults();
    let pref = defaults
        .string_for_key(&NSString::from_str("AppleShowScrollBars"))
        .map(|s| s.to_string_utf8());
    // SAFETY: callers verify `NSThread::is_main_thread()`.
    let style = unsafe { NSScroller::preferred_scroller_style() };
    let jump_to_click = defaults.bool_for_key(&NSString::from_str("AppleScrollerPagingBehavior"));
    SystemScrollBars {
        bars: parse_show_scroll_bars(pref.as_deref()),
        scroller_overlay: style == NSScrollerStyle::Overlay,
        jump_to_click,
    }
}

fn ensure_watched() {
    thread_local! { static WATCHING: Cell<bool> = const { Cell::new(false) }; }
    if WATCHING.replace(true) {
        return;
    }
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        if !NSThread::is_main_thread() {
            return;
        }
        store(read());
        // SAFETY: verified main thread above.
        let windows = unsafe { NSApplication::shared_application() }.windows();
        for i in 0..windows.count() {
            if let Some(win_obj) = windows.object_at_index(i) {
                // SAFETY: `NSApplication.windows` contains live `NSWindow` instances kept alive by `win_obj`.
                let window = unsafe { &*win_obj.as_ptr().cast::<NSWindow>() };
                if let Some(view) = window.content_view() {
                    view.set_needs_display(true);
                }
            }
        }
    });
    let center = NSNotificationCenter::default_center();
    // SAFETY: `NSPreferredScrollerStyleDidChangeNotification` is an immutable AppKit constant.
    let Some(name) = (unsafe { NSString::retain_ptr(NSPreferredScrollerStyleDidChangeNotification) })
    else {
        return;
    };
    // SAFETY: `name` is the immutable AppKit notification constant; nil object/queue observes
    // synchronously and `block` checks `NSThread::is_main_thread()` and owns no non-`Send` state.
    // The observer lives for the process, so its token is leaked.
    let token = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
    std::mem::forget(token);
}

#[doc(hidden)] pub fn watch() {
    if !NSThread::is_main_thread() {
        return;
    }
    ensure_watched();
    if GENERATION.load(Ordering::Acquire) == 0 {
        store(read());
    }
}
