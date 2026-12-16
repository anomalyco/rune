//! Overlay pointer sampling, hit testing, and native mouse monitors.

use std::{cell::{Cell, RefCell}, ptr::NonNull, time::{Duration, Instant}};
use rune_objc::app_kit::{NSEvent, NSEventMask, NSEventType, NSPanel, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, BOOL, NSPoint, RcBlock, Retained, autoreleasepool, from_objc_bool, msg_send};
use crate::input::pointer_observer::FollowMode;
use crate::{OverlayInput, OverlaySupport};
use super::{Panel, cursor::set_ns_cursor, geometry::{contains_pointer, follow_rect_in_appkit_screen, overlay_rect_on_sized_with, resolve_follow_screen_id, rune_screen_id, rune_screens}, hold::{self, Effect, Event, Hold, Point}};

// TODO(rune-objc): Remove once `Panel` in `platform/macos.rs` uses `rune_objc` types.
#[allow(unsafe_code)]
fn borrow_objc2_panel(panel: &objc2_app_kit::NSPanel) -> &NSPanel {
    // SAFETY: Both `NSPanel` types are align-1 zero-sized opaque wrappers around `NSPanel *`.
    unsafe { &*std::ptr::from_ref(panel).cast::<NSPanel>() }
}

// TODO(rune-objc): Remove once `Panel` in `platform/macos.rs` uses `rune_objc` types.
#[allow(unsafe_code)]
fn borrow_objc2_window(window: &objc2_app_kit::NSWindow) -> &NSWindow {
    // SAFETY: Both `NSWindow` types are align-1 zero-sized opaque wrappers around `NSWindow *`.
    unsafe { &*std::ptr::from_ref(window).cast::<NSWindow>() }
}

// TODO(rune-objc): Remove once `Panel` in `platform/macos.rs` uses `rune_objc` types.
#[allow(unsafe_code)]
fn retain_objc2_panel(panel: &objc2_app_kit::NSPanel) -> Retained<NSPanel> {
    let raw = std::ptr::from_ref(panel).cast_mut().cast::<NSPanel>();
    // SAFETY: `panel` is a live `NSPanel`; `retain_raw` adds a balanced `+1` retain count.
    unsafe { Retained::retain_raw(raw) }.expect("live NSPanel pointer was null")
}

// TODO(rune-objc): Remove once `Panel` in `platform/macos.rs` uses `rune_objc` types.
#[allow(unsafe_code)]
fn retain_objc2_window(window: &objc2_app_kit::NSWindow) -> Retained<NSWindow> {
    let raw = std::ptr::from_ref(window).cast_mut().cast::<NSWindow>();
    // SAFETY: `window` is a live `NSWindow`; `retain_raw` adds a balanced `+1` retain count.
    unsafe { Retained::retain_raw(raw) }.expect("live NSWindow pointer was null")
}

#[allow(unsafe_code)]
fn ignores_mouse_events(panel: &NSPanel) -> bool {
    // SAFETY: `panel` is a live `NSPanel` on the main thread; `ignoresMouseEvents` returns `BOOL`.
    let ignores: BOOL = unsafe { msg_send![panel, ignoresMouseEvents] };
    from_objc_bool(ignores)
}

/// Event-time continuous follow parameters shared with the main-thread `NSEvent` monitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FollowTrack {
    pub offset: (f32, f32),
    pub policy: crate::PointerEdgePolicy,
    pub cross_display: bool,
    pub managed: bool,
}

impl FollowTrack {
    pub(crate) fn from_options(
        options: &crate::OverlayOptions,
        policy: crate::PointerEdgePolicy,
        managed: bool,
    ) -> Option<Self> {
        match options.placement {
            Some(crate::OverlayPlacement::FollowPointer { offset }) => Some(Self {
                offset,
                policy,
                cross_display: options.follow_pointer
                    && options.display == crate::DisplayTarget::UnderPointer,
                managed,
            }),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct PointerState {
    input: Cell<OverlayInput>,
    regions: RefCell<Vec<[f32; 4]>>,
    pending: Cell<Option<(f32, f32)>>,
    hold: RefCell<Hold>,
    /// The last press winit dispatched was the only click the hold had queued, so what the hold
    /// learns about the button after it is about the press the runtime holds. With anything else
    /// queued, a stale click could be taken for it, so the hold claims nothing.
    matched: Cell<bool>,
    last: Cell<Option<(f32, f32)>>,
    inside: Cell<bool>,
    display: Cell<Option<u32>>,
    /// Originally resolved display id pinned while shown under `follow_pointer == false`,
    /// independent of AppKit's `panel.screen()` when `AllowOverflow` crosses monitor borders.
    pinned_screen: Cell<Option<u32>>,
    follow: Cell<FollowMode>,
    follow_track: Cell<Option<FollowTrack>>,
    origin_dirty: Cell<bool>,
    display_changed: Cell<bool>,
    /// A lost release the host hasn't given the runtime yet.
    recovered_release: Cell<Option<(f32, f32)>>,
    /// The cursor the overlay shows while the pointer is over its hit area.
    cursor: Cell<Option<crate::el::Cursor>>,
    poll: Cell<Option<Instant>>,
}

impl PointerState {
    #[cfg(test)]
    pub(crate) fn new(input: OverlayInput, follow: bool) -> Self {
        let mode = if follow { FollowMode::DisplayChange } else { FollowMode::None };
        Self::with_follow(input, mode, None)
    }

    pub(crate) fn with_follow(input: OverlayInput, follow: FollowMode, follow_track: Option<FollowTrack>) -> Self {
        Self {
            input: Cell::new(input),
            follow: Cell::new(follow),
            follow_track: Cell::new(follow_track),
            ..Default::default()
        }
    }

    fn trace(&self, panel: &NSPanel, source: &str, event: Option<&NSEvent>) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var_os("RUNE_OVERLAY_TRACE_INPUT").is_some()) { return; }
        let cursor = NSEvent::mouse_location();
        let frame = panel.frame();
        let local = (cursor.x - frame.origin.x, frame.origin.y + frame.size.height - cursor.y);
        let kind = event.map_or(0, |event| event.event_type().0);
        let event_point = event.map_or(NSPoint::new(0.0, 0.0), NSEvent::location_in_window);
        let buttons = NSEvent::pressed_mouse_buttons();
        eprintln!("overlay-input source={source} window={} kind={kind} event={event_point:?} cursor={cursor:?} local={local:?} frame={frame:?} input={:?} buttons={buttons} captured={} ignore={} regions={:?}",
            panel.window_number(), self.input.get(), self.captured(), ignores_mouse_events(panel), self.regions.borrow());
    }
    /// Carries a transition out; the point of a click winit dispatched.
    fn step(&self, event: Event) -> Option<Point> {
        let mut delivered = None;
        for effect in hold::step(&mut self.hold.borrow_mut(), event) {
            match effect {
                Effect::Deliver(at) => delivered = Some(at),
                // The first is the press the runtime holds; later ones have nothing left to end.
                Effect::ReleaseLost(at) => if self.recovered_release.get().is_none() { self.recovered_release.set(Some(at)); },
            }
        }
        delivered
    }
    pub(crate) fn captured(&self) -> bool { self.hold.borrow().captured() }
    /// When the loop must sample next. Covered, the recurring `poll` rests; a lost release's
    /// one-shot deadline doesn't, or nothing would end its press.
    pub(crate) fn deadline(&self, poll: Option<Instant>, occluded: bool) -> Option<Instant> {
        poll.filter(|_| !occluded).into_iter().chain(self.hold.borrow().deadline()).min()
    }
    fn over(&self, x: f32, y: f32) -> bool {
        match self.input.get() {
            OverlayInput::All => true,
            OverlayInput::Regions => self.regions.borrow().iter().any(|r| crate::overlay::options::contains(*r, x, y)),
            _ => false,
        }
    }
    pub(crate) fn hit(&self, x: f32, y: f32) -> bool { self.captured() || self.over(x, y) }
    pub(crate) fn record_click(&self, down: bool, x: f32, y: f32) {
        self.step(Event::Seen { down, at: (x, y), over: self.over(x, y) });
    }
    /// winit dispatched a press or release: a lost release to land before it, and its point.
    pub(crate) fn take_edge(&self, down: bool) -> (Option<Point>, Option<Point>) {
        let point = self.step(Event::Dispatched { down });
        if down { self.matched.set(point.is_some() && !self.hold.borrow().queued()); }
        (self.recovered_release.take(), point)
    }
    /// A lost release to land before a position winit or a sample is about to report.
    pub(crate) fn take_lost_before_position(&self) -> Option<Point> {
        self.step(Event::Positioning);
        self.recovered_release.take()
    }
    /// The sampled position to report, unless a click it's newer than is still on its way.
    pub(crate) fn take_position(&self) -> Option<Point> {
        if self.hold.borrow().ahead_of_clicks() { None } else { self.pending.take() }
    }
    /// One reading of the button and pointer. True if the position is new.
    pub(crate) fn read(&self, buttons: usize, now: Instant, at: Point, inside: bool, display_changed: bool) -> bool {
        self.observe_release(buttons, now, at);
        let was_inside = self.inside.replace(inside);
        if !(inside || was_inside || self.captured() || display_changed) || self.last.replace(Some(at)) == Some(at) { return false; }
        self.pending.set(Some(at));
        true
    }
    pub(crate) fn released(&self) { self.step(Event::Released); }
    /// Whether the button is known to be up for the press the runtime holds. Not for a press the
    /// hold didn't match: a stale Up ahead of it in the queue belongs to an earlier press.
    pub(crate) fn button_up(&self) -> bool { self.matched.get() && self.hold.borrow().button_up() }
    fn observe_release(&self, buttons: usize, now: Instant, at: (f32, f32)) {
        self.step(Event::Sampled { button_down: buttons & 1 != 0, now, at });
    }
    /// winit's view was out of the panel, so the clicks recorded meanwhile never reached it.
    pub(crate) fn view_lost(&self) { self.step(Event::ViewLost { last: self.last.get() }); }
    /// Sets the cursor again after a mouse event, which may have let another window's cursor
    /// rects replace it. The arrow once the pointer is off the hit area.
    fn reapply_cursor(&self, panel: &NSPanel) {
        let Some(cursor) = self.cursor.get() else { return };
        let pointer = NSEvent::mouse_location();
        let frame = panel.frame();
        let (x, y) = ((pointer.x - frame.origin.x) as f32, (frame.origin.y + frame.size.height - pointer.y) as f32);
        let inside = x >= 0.0 && y >= 0.0 && x < frame.size.width as f32 && y < frame.size.height as f32;
        if inside && self.hit(x, y) { set_ns_cursor(cursor); }
        else { self.cursor.set(None); set_ns_cursor(crate::el::Cursor::Default); }
    }
    /// Whether a sample can tell the overlay anything: one passing every click through, holding
    /// no press, showing no cursor and following nothing never reads the pointer.
    fn wanted(&self) -> bool {
        self.input.get() != OverlayInput::None || self.follow.get().is_active() || self.captured() || self.cursor.get().is_some()
    }
    /// Whether a visible overlay needs the 120 Hz pointer poll. Only `OverlayInput::Regions`
    /// polls to flip `ignoresMouseEvents` as the pointer crosses hit regions; without any hit
    /// region, held press or active cursor, the `NSEvent` monitors alone handle hover and
    /// pointer following, so an idle overlay can sleep.
    pub(crate) fn needs_poll(&self) -> bool {
        self.input.get() == OverlayInput::Regions
            && (!self.regions.borrow().is_empty() || self.captured() || self.cursor.get().is_some())
    }
    /// Arms the poll when visible and needed; disarms it otherwise.
    pub(crate) fn sync_poll(&self, visible: bool, now: Instant) {
        if visible && self.needs_poll() {
            if self.poll.get().is_none() { self.poll.set(Some(now)); }
        } else {
            self.poll.set(None);
        }
    }
    /// Replaces the hit regions and updates the poll state; true if the regions changed.
    pub(crate) fn set_regions(&self, regions: &[[f32; 4]], visible: bool, now: Instant) -> bool {
        {
            let mut cur = self.regions.borrow_mut();
            if cur.as_slice() == regions { return false; }
            cur.clear();
            cur.extend_from_slice(regions);
        }
        self.sync_poll(visible, now);
        true
    }
    pub(crate) fn poll_due(&self, now: Instant) -> bool { self.poll.get().is_some_and(|at| at <= now) }
    /// Schedules the next poll tick if still needed, or disarms it.
    pub(crate) fn rearm_poll(&self, now: Instant) {
        self.poll.set(self.needs_poll().then(|| now + Duration::from_secs_f64(1.0 / 120.0)));
    }
    pub(crate) fn poll_deadline(&self, occluded: bool) -> Option<Instant> { self.deadline(self.poll.get(), occluded) }
    /// Direct event-time repositioning on the AppKit main thread when `FollowPointer` is active,
    /// managed, and staying on the same screen. Sets `display_changed` instead when crossing onto
    /// a new screen under `DisplayTarget::UnderPointer` + `follow_pointer: true`.
    fn follow_event(&self, panel: &NSPanel, window: &NSWindow, ev: &NSEvent) {
        let Some(track) = self.follow_track.get() else { return };
        if !track.managed { return; }
        match ev.event_type() {
            NSEventType::MouseMoved
            | NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged => {}
            _ => return,
        }
        if !NSThread::is_main_thread() { return; }
        autoreleasepool(|| {
            let pt = ev.window().map_or_else(
                || ev.location_in_window(),
                |w| w.convert_point_to_screen(ev.location_in_window()),
            );
            let screens = rune_screens();
            let screen_ids: Vec<u32> = screens.iter().map(|s| rune_screen_id(s)).collect();
            let panel_id = panel.screen().map(|s| rune_screen_id(&s));
            let Some(current_id) = resolve_follow_screen_id(&screen_ids, self.pinned_screen.get(), panel_id) else { return };
            let Some(current_screen) = screens.iter().find(|s| rune_screen_id(s) == current_id) else { return };
            self.pinned_screen.set(Some(current_id));
            if track.cross_display
                && let Some(target) = screens.iter().find(|s| contains_pointer(s, pt))
                && rune_screen_id(target) != current_id
            {
                self.display.set(Some(rune_screen_id(target)));
                self.display_changed.set(true);
                return;
            }
            let current_frame = panel.frame();
            let next_frame = follow_rect_in_appkit_screen(
                current_screen.frame(),
                current_frame.size,
                track.offset,
                pt,
                track.policy,
            );
            if current_frame != next_frame {
                window.set_frame(next_frame, false);
                panel.set_frame(next_frame, false);
                self.origin_dirty.set(true);
            }
        });
    }
    // TODO(rune-objc): Take `&rune_objc::app_kit::NSPanel` once `platform/macos.rs` migrates.
    pub(super) fn observe(&self, panel: &objc2_app_kit::NSPanel, wake: Option<&crate::Waker>) {
        self.observe_rune(borrow_objc2_panel(panel), wake);
    }
    fn observe_rune(&self, panel: &NSPanel, wake: Option<&crate::Waker>) {
        let pointer = NSEvent::mouse_location();
        let buttons = NSEvent::pressed_mouse_buttons();
        let frame = panel.frame();
        let (x, y) = ((pointer.x - frame.origin.x) as f32, (frame.origin.y + frame.size.height - pointer.y) as f32);
        let inside = x >= 0.0 && y >= 0.0 && x < frame.size.width as f32 && y < frame.size.height as f32;
        let display_changed = self.follow.get().is_active() && NSThread::is_main_thread() && autoreleasepool(|| {
            rune_screens().iter().find(|s| contains_pointer(s, pointer)).is_some_and(|s| {
                let id = Some(rune_screen_id(s));
                self.display.replace(id) != id
            })
        });
        if display_changed {
            self.display_changed.set(true);
        }
        let moved = self.read(buttons, crate::time::now(), (x, y), inside, display_changed);
        let ignore = !self.hit(x, y);
        if ignores_mouse_events(panel) != ignore {
            panel.set_ignores_mouse_events(ignore);
            self.trace(panel, "flip", None);
        }
        if moved && let Some(wake) = wake { wake(); }
    }
}

pub(crate) struct MouseMonitors { tokens: Vec<Retained<AnyObject>> }

impl MouseMonitors {
    /// Installs a non-consuming global + local `NSEvent` monitor pair for `mask` on the AppKit
    /// main thread. `on_local` observes events targeted at this process without swallowing them
    /// (the local monitor always returns the incoming event pointer unchanged).
    // TODO(rune-objc): Take `rune_objc` types once `desktop_pointer/macos.rs` migrates.
    #[allow(unsafe_code)]
    pub(crate) fn install(
        mask: objc2_app_kit::NSEventMask,
        on_global: impl Fn(&objc2_app_kit::NSEvent) + 'static,
        on_local: impl Fn(&objc2_app_kit::NSEvent) + 'static,
    ) -> Self {
        Self::install_rune(
            NSEventMask::from_bits_retain(mask.bits()),
            move |ev| {
                // SAFETY: Both `NSEvent` types are align-1 opaque wrappers around `NSEvent *`.
                let objc_ev = unsafe { &*std::ptr::from_ref(ev).cast::<objc2_app_kit::NSEvent>() };
                on_global(objc_ev);
            },
            move |ev| {
                // SAFETY: Both `NSEvent` types are align-1 opaque wrappers around `NSEvent *`.
                let objc_ev = unsafe { &*std::ptr::from_ref(ev).cast::<objc2_app_kit::NSEvent>() };
                on_local(objc_ev);
            },
        )
    }

    #[allow(unsafe_code)]
    fn install_rune(
        mask: NSEventMask,
        on_global: impl Fn(&NSEvent) + 'static,
        on_local: impl Fn(&NSEvent) + 'static,
    ) -> Self {
        let on_global: Box<dyn Fn(&NSEvent)> = Box::new(on_global);
        let on_local: Box<dyn Fn(&NSEvent)> = Box::new(on_local);
        let global = RcBlock::new(move |event: NonNull<NSEvent>| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit passes a live `NSEvent` for the monitor callback on the main thread.
                on_global(unsafe { event.as_ref() });
            }))
            .ok();
        });
        let local = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit passes a live `NSEvent` for the monitor callback on the main thread.
                on_local(unsafe { event.as_ref() });
            }))
            .ok();
            event.as_ptr()
        });
        let mut tokens = Vec::with_capacity(2);
        // SAFETY: `global` boxes its handler (align <= 16), catches panics, and is removed in `Drop`.
        let global_token = unsafe { NSEvent::add_global_monitor(mask, &global) };
        tokens.extend(global_token);
        // SAFETY: `local` returns the live incoming `event` pointer; AppKit copies the block and
        // `MouseMonitors::drop` removes the returned token.
        let local_token = unsafe { NSEvent::add_local_monitor(mask, &local) };
        tokens.extend(local_token);
        Self { tokens }
    }

    /// Returns `true` when both the global and local `NSEvent` monitors were installed.
    pub(crate) fn both_installed(&self) -> bool {
        self.tokens.len() == 2
    }
}

impl Drop for MouseMonitors {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        for token in &self.tokens {
            // SAFETY: each token was returned by NSEvent and is removed exactly once on main.
            unsafe { NSEvent::remove_monitor(token) };
        }
    }
}

impl Panel {
    pub fn global_pointer(&self) -> OverlaySupport {
        if (self.follow_mode.get().is_active() || self.pointer.input.get() == OverlayInput::Regions)
            && self.monitors.borrow().as_ref().is_none_or(|m| !m.both_installed()) { OverlaySupport::Failed }
        else { OverlaySupport::Supported }
    }
    pub fn take_origin_dirty(&self) -> bool { self.pointer.origin_dirty.replace(false) }
    pub fn take_display_changed(&self) -> bool { self.pointer.display_changed.replace(false) }
    pub fn clear_pinned_screen(&self) { self.pointer.pinned_screen.set(None); }
    pub(super) fn pinned_or_panel_screen(&self) -> Option<u32> {
        let panel = borrow_objc2_panel(&self.panel);
        self.pointer.pinned_screen.get().or_else(|| panel.screen().map(|s| rune_screen_id(&s)))
    }
    pub(super) fn record_pinned_screen(&self, sid: u32) { self.pointer.pinned_screen.set(Some(sid)); }
    pub fn place_follow(&self, at: crate::overlay::Placement, options: &crate::OverlayOptions, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) {
        let prefer_previous = !options.follow_pointer;
        let Some((rect, sid)) = overlay_rect_on_sized_with(
            at,
            options,
            self.pinned_or_panel_screen(),
            sizing,
            prefer_previous,
            policy,
        ) else { return };
        self.record_pinned_screen(sid);
        let panel = borrow_objc2_panel(&self.panel);
        if panel.frame() != rect {
            borrow_objc2_window(&self.window).set_frame(rect, false);
            panel.set_frame(rect, false);
            if self.presence.get().visible() { self.pointer.observe_rune(panel, self.wake.as_ref()); }
        }
    }
    pub fn place_sized_live(&self, at: crate::overlay::Placement, options: &crate::OverlayOptions, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) {
        let pinned = self.pointer.pinned_screen.get();
        let prefer_previous = self.presence.get().visible()
            && !options.follow_pointer
            && options.placement.is_some_and(|p| p.pointer_offset().is_some())
            && pinned.is_some();
        let panel = borrow_objc2_panel(&self.panel);
        let Some((rect, sid)) = overlay_rect_on_sized_with(
            at,
            options,
            pinned.or_else(|| panel.screen().map(|s| rune_screen_id(&s))),
            sizing,
            prefer_previous,
            policy,
        ) else { return };
        self.record_pinned_screen(sid);
        if panel.frame() != rect {
            borrow_objc2_window(&self.window).set_frame(rect, false);
            panel.set_frame(rect, true);
            if self.presence.get().visible() { self.pointer.observe_rune(panel, self.wake.as_ref()); }
        }
    }
    pub(crate) fn pointer_state(&self) -> std::rc::Rc<PointerState> { self.pointer.clone() }
    pub fn pointer_captured(&self) -> bool { self.pointer.captured() }
    pub fn pointer_released(&self) {
        self.pointer.released();
        self.refresh_monitors();
        if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
    }
    pub fn pointer_deadline(&self, occluded: bool) -> Option<Instant> { self.pointer.poll_deadline(occluded) }
    /// Samples the pointer if its poll is due; true if it did.
    fn poll_pointer(&self, now: Instant) -> bool {
        if self.pointer.poll_due(now) {
            let panel = borrow_objc2_panel(&self.panel);
            self.pointer.trace(panel, "poll", None);
            self.pointer.observe_rune(panel, None);
            self.pointer.rearm_poll(now);
            return true;
        }
        false
    }
    /// Once per event-loop turn: keeps the view (it hosts the layer the overlay draws into) and
    /// samples the pointer, through the timed poll when it is due and `poll` allows it.
    pub fn observe_pointer(&self, now: Instant, poll: bool) {
        self.keep_view();
        let visible = self.presence.get().visible();
        if visible && self.pointer.wanted() && !(poll && self.poll_pointer(now)) { self.pointer.observe(&self.panel, None); }
        self.pointer.sync_poll(visible, now);
    }
    pub fn set_input(&self, input: OverlayInput) {
        self.pointer.input.set(input);
        self.refresh_monitors();
        if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
    }
    /// AppKit applies cursor rects (winit's cursor) only in the key window, and an overlay is
    /// rarely key. While the pointer is over its hit area (`Some`), set the cursor directly and
    /// again on every mouse event; set the arrow once when it leaves (`None`).
    pub fn set_cursor(&self, cursor: Option<crate::el::Cursor>) {
        let was = self.pointer.cursor.replace(cursor);
        match cursor {
            Some(cursor) => set_ns_cursor(cursor),
            None if was.is_some() => set_ns_cursor(crate::el::Cursor::Default),
            None => {}
        }
        if was.is_some() != cursor.is_some() { self.refresh_monitors(); }
    }
    pub fn set_follow_mode(&self, follow: FollowMode, track: Option<FollowTrack>) {
        self.follow_mode.set(follow);
        self.pointer.follow.set(follow);
        self.pointer.follow_track.set(track);
        self.refresh_monitors();
    }
    pub(super) fn refresh_monitors(&self) {
        if !self.presence.get().visible() { return; }
        self.pointer.sync_poll(true, crate::time::now());
        if self.needs_monitors() { self.start_monitors(); }
        else { self.monitors.borrow_mut().take(); }
    }
    pub fn set_regions(&self, regions: &[[f32; 4]]) {
        let visible = self.presence.get().visible();
        if !self.pointer.set_regions(regions, visible, crate::time::now()) { return; }
        let panel = borrow_objc2_panel(&self.panel);
        self.pointer.trace(panel, "regions", None);
        if visible { self.pointer.observe_rune(panel, None); }
    }

    fn needs_monitors(&self) -> bool {
        self.follow_mode.get().is_active() || self.pointer.input.get() == OverlayInput::Regions || self.pointer.captured()
            || self.pointer.cursor.get().is_some()
    }

    #[allow(unsafe_code)]
    fn start_monitors(&self) {
        if self.monitors.borrow().is_some() || !self.needs_monitors() { return; }
        // Monitors wake the loop; position/button state is sampled there. A local down
        // owns its drag until winit has delivered Up, including outside the hit region.
        let movement = NSEventMask::MouseMoved
            | NSEventMask::LeftMouseDragged
            | NSEventMask::RightMouseDragged
            | NSEventMask::OtherMouseDragged;
        let mask = movement | NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp;
        let (pointer, panel, window, wake) = (
            self.pointer.clone(),
            retain_objc2_panel(&self.panel),
            retain_objc2_window(&self.window),
            self.wake.clone(),
        );
        let global = move |ev: &NSEvent| {
            pointer.trace(&panel, "global", Some(ev));
            pointer.reapply_cursor(&panel);
            pointer.follow_event(&panel, &window, ev);
            if let Some(wake) = &wake { wake(); }
        };
        let (pointer, panel, window, wake) = (
            self.pointer.clone(),
            retain_objc2_panel(&self.panel),
            retain_objc2_window(&self.window),
            self.wake.clone(),
        );
        let local = move |ev: &NSEvent| {
            pointer.trace(&panel, "local", Some(ev));
            pointer.reapply_cursor(&panel);
            pointer.follow_event(&panel, &window, ev);
            let kind = ev.event_type();
            let is_down = kind == NSEventType::LeftMouseDown;
            let panel_win: &NSWindow = &panel;
            if (is_down || kind == NSEventType::LeftMouseUp)
                && ev.window().as_deref().is_some_and(|w| std::ptr::eq(w, panel_win))
            {
                // TODO(rune-objc): Drop cast once `popup_menu` takes `&rune_objc::app_kit::NSEvent`.
                // SAFETY: Both `NSEvent` types are align-1 opaque wrappers around `NSEvent *`.
                let objc_ev = unsafe { &*std::ptr::from_ref(ev).cast::<objc2_app_kit::NSEvent>() };
                if is_down && crate::popup_menu::will_suppress_left_mouse_down(objc_ev) {
                    return;
                }
                let point = ev.location_in_window();
                let frame = panel.frame();
                let (x, y) = (point.x as f32, (frame.size.height - point.y) as f32);
                pointer.record_click(is_down, x, y);
            }
            if let Some(wake) = &wake { wake(); }
        };
        *self.monitors.borrow_mut() = Some(MouseMonitors::install_rune(mask, global, local));
        self.pointer.observe_rune(borrow_objc2_panel(&self.panel), self.wake.as_ref());
    }

    pub(super) fn stop_pointer(&self) {
        self.pointer.poll.set(None);
        self.monitors.borrow_mut().take();
        self.pointer.step(Event::Stopped);
        self.pointer.pending.set(None);
        self.pointer.last.set(None);
        self.pointer.inside.set(false);
        self.pointer.origin_dirty.set(false);
        self.pointer.display_changed.set(false);
        self.pointer.recovered_release.set(None);
        self.set_cursor(None);
    }
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
