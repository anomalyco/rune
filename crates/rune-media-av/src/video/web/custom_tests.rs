use super::custom::{AttachGuard, CustomSourceSlot, create_for_custom};
use super::state::{
    HAVE_METADATA, WebMediaHost, effective_duration, element_cross_origin_for_source,
    item_from_dom, parse_metadata, run_web_turn,
};
use crate::video::phases::{Event, Item, step};
use crate::video::{Control, Kind, MediaSource, Meta, PlayerState};
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::sync::Mutex;

type TestCleanup = Box<dyn FnOnce()>;
type TestAttach = Box<dyn FnOnce() -> Option<TestCleanup>>;

struct CustomFakeHost {
    slot: CustomSourceSlot<TestAttach>,
    exists: bool,
    ready_state: u16,
    duration: f64,
    size: (u32, u32),
    current_time: f64,
    next_frame: Option<f64>,
    ended: bool,
    error: Option<(u16, String)>,
    pending_attach: Option<TestAttach>,
    dropped_attaches: Vec<TestAttach>,
    cleanup: Option<TestCleanup>,
    pending_cleanups: Vec<TestCleanup>,
    create_urls: Vec<String>,
    drop_calls: usize,
    prime_plays: usize,
    seek_calls: Vec<(f64, bool)>,
    restart_calls: usize,
}

impl CustomFakeHost {
    fn new(attach: TestAttach) -> Self {
        Self {
            slot: CustomSourceSlot::Pending(attach),
            exists: false,
            ready_state: 0,
            duration: f64::NAN,
            size: (0, 0),
            current_time: 0.0,
            next_frame: None,
            ended: false,
            error: None,
            pending_attach: None,
            dropped_attaches: Vec::new(),
            cleanup: None,
            pending_cleanups: Vec::new(),
            create_urls: Vec::new(),
            drop_calls: 0,
            prime_plays: 0,
            seek_calls: Vec::new(),
            restart_calls: 0,
        }
    }

    fn flush_hooks(&mut self) {
        self.dropped_attaches.clear();
        for cleanup in self.pending_cleanups.drain(..) {
            cleanup();
        }
        if let Some(attach) = self.pending_attach.take() {
            self.cleanup = attach();
            self.slot.finish_attach();
        }
    }
}

impl Drop for CustomFakeHost {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

impl WebMediaHost for CustomFakeHost {
    fn has_element(&self) -> bool {
        self.exists
    }

    fn is_custom_source(&self) -> bool {
        self.slot.is_custom()
    }

    fn is_custom_attaching(&self) -> bool {
        self.slot.is_attaching()
    }

    fn create_element(
        &mut self,
        url: &str,
        _kind: Kind,
        _muted: bool,
        _volume: f32,
    ) -> Result<(), String> {
        if let Some(cleanup) = self.cleanup.take() {
            self.pending_cleanups.push(cleanup);
        }
        self.exists = false;
        let Some(attach) = self.slot.take_attach() else {
            return Err("custom web media source is no longer attached".into());
        };
        self.exists = true;
        self.pending_attach = Some(attach);
        self.create_urls.push(url.to_owned());
        Ok(())
    }

    fn drop_element(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            self.pending_cleanups.push(cleanup);
        }
        if let Some(attach) = self.pending_attach.take() {
            self.dropped_attaches.push(attach);
        }
        self.exists = false;
        if let Some(uninvoked) = self.slot.close() {
            self.dropped_attaches.push(uninvoked);
        }
        self.drop_calls += 1;
    }

    fn item(&mut self, kind: Kind) -> Item {
        item_from_dom(
            self.error.as_ref().map(|(c, m)| (*c, m.as_str())),
            self.ready_state,
            effective_duration(self.duration, false),
            self.size.0,
            self.size.1,
            kind,
        )
    }

    fn meta(&self, kind: Kind) -> Option<Meta> {
        parse_metadata(effective_duration(self.duration, false), self.size.0, self.size.1, kind)
    }

    fn set_muted(&mut self, _muted: bool) {}
    fn set_volume(&mut self, _volume: f32) {}

    fn seek_to(&mut self, at: f64, exact: bool) {
        self.seek_calls.push((at, exact));
        self.current_time = at;
    }

    fn set_rate(&mut self, _rate: f32) {}

    fn restart(&mut self, _rate: f32) {
        self.restart_calls += 1;
        self.ended = false;
        self.current_time = 0.0;
    }

    fn prime_play(&mut self, _rate: f32) {
        self.prime_plays += 1;
    }

    fn cancel_prime_play(&mut self) {}
    fn current_time(&self) -> f64 {
        self.current_time
    }
    fn seeking(&self) -> bool {
        false
    }
    fn ended(&self) -> bool {
        self.ended
    }
    fn arm_video_frame(&mut self) {}
    fn maybe_push_frame(
        &mut self,
        _next_id: &mut dyn FnMut() -> u64,
    ) -> Result<Option<f64>, String> {
        Ok(self.next_frame.take())
    }
}

#[test]
fn custom_source_slot_is_default_without_callback_bound_and_single_shot() {
    let mut empty: CustomSourceSlot<TestAttach> = CustomSourceSlot::default();
    assert!(!empty.is_custom());
    assert!(!empty.is_pending());
    assert!(!empty.is_attaching());
    assert!(empty.take_attach().is_none());
    assert!(empty.close().is_none());
    assert!(!empty.is_custom());

    let attached = Rc::new(Cell::new(0usize));
    let attached_ref = Rc::clone(&attached);
    let mut slot: CustomSourceSlot<TestAttach> = CustomSourceSlot::Pending(Box::new(move || {
        attached_ref.set(attached_ref.get() + 1);
        None
    }));
    assert!(slot.is_custom());
    assert!(slot.is_pending());
    assert!(!slot.is_attaching());
    let cb = slot.take_attach().expect("first take_attach returns callback");
    assert!(slot.is_custom());
    assert!(!slot.is_pending());
    assert!(slot.is_attaching());
    assert!(slot.take_attach().is_none(), "second take_attach must return None");
    assert_eq!(attached.get(), 0);
    assert!(cb().is_none());
    assert_eq!(attached.get(), 1);
    slot.finish_attach();
    assert!(!slot.is_pending());
    assert!(!slot.is_attaching());

    assert!(slot.close().is_none());
    slot.finish_attach();
    assert!(!slot.is_pending());
    assert!(!slot.is_attaching());
    assert!(slot.is_custom(), "closed custom slot stays custom to prevent src fallback");
    assert!(slot.take_attach().is_none());
}

#[test]
fn custom_source_slot_close_and_drop_skip_uninvoked_callback() {
    let called = Rc::new(Cell::new(false));
    let dropped = Rc::new(Cell::new(false));
    struct DropFlag(Rc<Cell<bool>>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let c1 = Rc::clone(&called);
    let d1 = DropFlag(Rc::clone(&dropped));
    let mut slot: CustomSourceSlot<TestAttach> = CustomSourceSlot::Pending(Box::new(move || {
        let _keep = d1;
        c1.set(true);
        None
    }));
    let uninvoked = slot.close().expect("closing Pending slot returns uninvoked callback");
    assert!(!called.get());
    assert!(!dropped.get(), "close must return uninvoked callback without dropping it");
    assert!(slot.is_custom());
    assert!(!slot.is_attaching());
    assert!(slot.take_attach().is_none());
    drop(uninvoked);
    assert!(!called.get());
    assert!(dropped.get());

    // Dropping a Pending slot directly also drops without invoking.
    dropped.set(false);
    let c2 = Rc::clone(&called);
    let d2 = DropFlag(Rc::clone(&dropped));
    let slot2: CustomSourceSlot<TestAttach> = CustomSourceSlot::Pending(Box::new(move || {
        let _keep = d2;
        c2.set(true);
        None
    }));
    drop(slot2);
    assert!(!called.get());
    assert!(dropped.get());
}

#[test]
fn custom_source_turn_defers_attach_supports_vod_controls_and_runs_cleanup_on_failure() {
    // Non-live custom <video> keeps crossOrigin = "anonymous" so WebGPU/WebGL2 uploads work
    // when an attach callback falls back to native HLS via video.src.
    assert_eq!(element_cross_origin_for_source(Kind::Video, false), Some("anonymous"));

    let attach_count = Rc::new(Cell::new(0usize));
    let cleanup_count = Rc::new(Cell::new(0usize));
    let ac = Rc::clone(&attach_count);
    let cc = Rc::clone(&cleanup_count);
    let mut host = CustomFakeHost::new(Box::new(move || {
        ac.set(ac.get() + 1);
        let cc2 = Rc::clone(&cc);
        Some(Box::new(move || cc2.set(cc2.get() + 1)))
    }));
    let source = MediaSource::Url("custom:".into());
    let mut ctl = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let now = rune_core::time::now();

    // Pressing play before attach must not prime play() until attach runs, and create_element
    // receives an empty URL (skipping URL validation / src assignment).
    step(&mut ctl, Event::Play);
    assert!(run_web_turn(&mut ctl, &source, &[], &mut host, now, false));
    assert_eq!(host.create_urls, vec![String::new()]);
    assert_eq!(host.prime_plays, 0);
    assert_eq!(attach_count.get(), 0);
    host.flush_hooks();
    assert_eq!(attach_count.get(), 1);
    assert_eq!(cleanup_count.get(), 0);

    // VOD metadata (finite duration) enables seek, restart after end, and looping.
    host.ready_state = HAVE_METADATA;
    host.duration = 120.0;
    host.size = (1280, 720);
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(ctl.duration, Some(120.0));

    step(&mut ctl, Event::Seek { to: 42.5, exact: true });
    host.next_frame = Some(42.5);
    run_web_turn(&mut ctl, &source, &[], &mut host, now, true);
    assert_eq!(host.seek_calls, vec![(42.5, true)]);

    host.current_time = 120.0;
    host.ended = true;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Ended);

    step(&mut ctl, Event::Play);
    host.ended = false;
    host.next_frame = Some(0.0);
    run_web_turn(&mut ctl, &source, &[], &mut host, now, true);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(host.seek_calls, vec![(42.5, true), (0.0, true)]);

    ctl.looping = true;
    host.current_time = 120.0;
    host.ended = true;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(host.restart_calls, 1);

    // Media error drops the element, runs cleanup once after the turn, and closes the slot.
    host.error = Some((4, "fatal hls error".into()));
    assert!(!run_web_turn(&mut ctl, &source, &[], &mut host, now, false));
    assert!(matches!(ctl.state(), PlayerState::Failed(_)));
    assert_eq!(host.drop_calls, 1);
    assert_eq!(cleanup_count.get(), 0, "cleanup stays deferred until flush after locks drop");
    host.flush_hooks();
    assert_eq!(cleanup_count.get(), 1);
    assert!(host.create_element("", Kind::Video, true, 1.0).is_err());
    assert_eq!(cleanup_count.get(), 1);
}

#[test]
fn custom_source_live_infinity_duration_maps_to_none_and_pre_create_failure_closes_slot() {
    let called = Rc::new(Cell::new(false));
    let called_ref = Rc::clone(&called);
    let mut host = CustomFakeHost::new(Box::new(move || {
        called_ref.set(true);
        None
    }));
    let source = MediaSource::Url("custom:".into());
    let mut ctl = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let now = rune_core::time::now();

    ctl.fail("failed before create".into());
    assert!(!run_web_turn(&mut ctl, &source, &[], &mut host, now, false));
    assert!(!called.get());
    assert_eq!(host.drop_calls, 1);
    assert!(host.create_urls.is_empty());

    // Live HLS reporting +Infinity resolves Ready with duration() == None, and dropping the host
    // invokes the installed teardown callback directly once.
    let cleaned = Rc::new(Cell::new(0usize));
    let cleaned_ref = Rc::clone(&cleaned);
    let mut live_host = CustomFakeHost::new(Box::new(move || {
        let c = Rc::clone(&cleaned_ref);
        Some(Box::new(move || c.set(c.get() + 1)))
    }));
    let mut live_ctl = Control { muted: true, kind: Kind::Video, ..Control::default() };
    run_web_turn(&mut live_ctl, &source, &[], &mut live_host, now, false);
    live_host.flush_hooks();
    live_host.ready_state = HAVE_METADATA;
    live_host.duration = f64::INFINITY;
    live_host.size = (1920, 1080);
    run_web_turn(&mut live_ctl, &source, &[], &mut live_host, now, false);
    assert_eq!(live_ctl.state(), PlayerState::Ready);
    assert_eq!(live_ctl.duration, None);
    drop(live_host);
    assert_eq!(cleaned.get(), 1);
}

struct SharedFakeNative {
    slot: CustomSourceSlot<TestAttach>,
    exists: bool,
    fail_create: bool,
    panic_create: bool,
    error: Option<(u16, String)>,
    prime_plays: usize,
    primed_play: bool,
    volumes: Vec<f32>,
    cleanup: Option<TestCleanup>,
}

#[derive(Default)]
struct FakeDeferred {
    pending_attach: Option<TestAttach>,
    pending_cleanups: Vec<TestCleanup>,
    dropped_attaches: Vec<TestAttach>,
}

struct TransientTurnHost<'a> {
    native: &'a mut SharedFakeNative,
    deferred: &'a mut FakeDeferred,
}

impl WebMediaHost for TransientTurnHost<'_> {
    fn has_element(&self) -> bool {
        self.native.exists
    }

    fn is_custom_source(&self) -> bool {
        self.native.slot.is_custom()
    }

    fn is_custom_attaching(&self) -> bool {
        self.native.slot.is_attaching()
    }

    fn create_element(
        &mut self,
        _url: &str,
        _kind: Kind,
        _muted: bool,
        _volume: f32,
    ) -> Result<(), String> {
        if let Some(cleanup) = self.native.cleanup.take() {
            self.deferred.pending_cleanups.push(cleanup);
        }
        self.native.exists = false;
        let fail_create = self.native.fail_create;
        let panic_create = self.native.panic_create;
        let (attach, _) = create_for_custom(
            &mut self.native.slot,
            &mut self.deferred.dropped_attaches,
            || {
                if panic_create {
                    panic!("simulated create panic");
                }
                if fail_create {
                    return Err("simulated create failure".into());
                }
                Ok(())
            },
        )?;
        self.native.exists = true;
        if let Some(prev) = self.deferred.pending_attach.replace(attach) {
            self.deferred.dropped_attaches.push(prev);
        }
        Ok(())
    }

    fn drop_element(&mut self) {
        if let Some(cleanup) = self.native.cleanup.take() {
            self.deferred.pending_cleanups.push(cleanup);
        }
        if let Some(attach) = self.deferred.pending_attach.take() {
            self.deferred.dropped_attaches.push(attach);
        }
        self.native.exists = false;
        if let Some(uninvoked) = self.native.slot.close() {
            self.deferred.dropped_attaches.push(uninvoked);
        }
    }

    fn item(&mut self, kind: Kind) -> Item {
        item_from_dom(
            self.native.error.as_ref().map(|(c, m)| (*c, m.as_str())),
            0,
            f64::NAN,
            0,
            0,
            kind,
        )
    }

    fn meta(&self, _kind: Kind) -> Option<Meta> {
        None
    }

    fn set_muted(&mut self, _muted: bool) {}

    fn set_volume(&mut self, volume: f32) {
        self.native.volumes.push(volume);
    }

    fn seek_to(&mut self, _at: f64, _exact: bool) {}
    fn set_rate(&mut self, _rate: f32) {}
    fn restart(&mut self, _rate: f32) {}

    fn prime_play(&mut self, _rate: f32) {
        self.native.primed_play = true;
        self.native.prime_plays += 1;
    }

    fn cancel_prime_play(&mut self) {}
    fn current_time(&self) -> f64 {
        0.0
    }
    fn seeking(&self) -> bool {
        false
    }
    fn ended(&self) -> bool {
        false
    }
    fn arm_video_frame(&mut self) {}

    fn maybe_push_frame(
        &mut self,
        _next_id: &mut dyn FnMut() -> u64,
    ) -> Result<Option<f64>, String> {
        Ok(None)
    }
}

struct FakePlayer {
    native: Mutex<SharedFakeNative>,
    ctl: Mutex<Control>,
}

fn new_fake_player() -> Rc<FakePlayer> {
    Rc::new(FakePlayer {
        native: Mutex::new(SharedFakeNative {
            slot: CustomSourceSlot::None,
            exists: false,
            fail_create: false,
            panic_create: false,
            error: None,
            prime_plays: 0,
            primed_play: false,
            volumes: Vec::new(),
            cleanup: None,
        }),
        ctl: Mutex::new(Control { muted: true, kind: Kind::Video, ..Control::default() }),
    })
}

fn drive_fake_player(player: &FakePlayer) {
    let source = MediaSource::Url("custom:".into());
    let now = rune_core::time::now();
    struct FakeTurnDeferred<'a>(&'a FakePlayer, FakeDeferred);
    impl Drop for FakeTurnDeferred<'_> {
        fn drop(&mut self) {
            let deferred = std::mem::take(&mut self.1);
            if deferred.pending_attach.is_some() {
                crate::lock::lock(&self.0.native).slot.finish_attach();
            }
            drop(deferred);
        }
    }
    let mut deferred = FakeTurnDeferred(player, FakeDeferred::default());
    {
        let mut native = crate::lock::lock(&player.native);
        let mut ctl = crate::lock::lock(&player.ctl);
        let mut host = TransientTurnHost { native: &mut native, deferred: &mut deferred.1 };
        let _ = run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    }
    let hooks = std::mem::take(&mut deferred.1);
    drop(deferred);
    let deferred = hooks;
    let mut guard = AttachGuard::new(deferred.pending_attach.is_some(), || {
        crate::lock::lock(&player.native).slot.finish_attach();
    });
    drop(deferred.dropped_attaches);
    for cleanup in deferred.pending_cleanups {
        cleanup();
    }
    let Some(attach) = deferred.pending_attach else {
        return;
    };
    let cleanup = attach();
    let mut stale_cleanup = None;
    let mut replaced_cleanup = None;
    {
        let mut native = crate::lock::lock(&player.native);
        native.slot.finish_attach();
        guard.disarm();
        let ctl = crate::lock::lock(&player.ctl);
        if native.exists {
            replaced_cleanup = std::mem::replace(&mut native.cleanup, cleanup);
            if !ctl.failed() && ctl.playing() && !ctl.stage.ready() && !native.primed_play {
                native.primed_play = true;
                native.prime_plays += 1;
            }
        } else {
            stale_cleanup = cleanup;
        }
    }
    drop(replaced_cleanup);
    if let Some(cleanup) = stale_cleanup {
        cleanup();
    }
}

fn make_unlocked_drop_attach(
    player: &Rc<FakePlayer>,
    dropped: &Rc<Cell<bool>>,
    called: &Rc<Cell<bool>>,
) -> TestAttach {
    struct UnlockedDrop {
        player: Weak<FakePlayer>,
        dropped: Rc<Cell<bool>>,
    }
    impl Drop for UnlockedDrop {
        fn drop(&mut self) {
            let player = self.player.upgrade().expect("player alive during deferred drop");
            assert!(
                !matches!(player.native.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                "attach dropped while native mutex held",
            );
            assert!(
                !matches!(player.ctl.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                "attach dropped while ctl mutex held",
            );
            self.dropped.set(true);
        }
    }
    let guard = UnlockedDrop { player: Rc::downgrade(player), dropped: Rc::clone(dropped) };
    let called = Rc::clone(called);
    Box::new(move || {
        let _keep = guard;
        called.set(true);
        None
    })
}

#[test]
fn reentrant_drive_during_attach_suppresses_prime_play() {
    let player = new_fake_player();
    let weak = Rc::downgrade(&player);
    let attach_calls = Rc::new(Cell::new(0usize));
    let ac = Rc::clone(&attach_calls);
    crate::lock::lock(&player.native).slot = CustomSourceSlot::Pending(Box::new(move || {
        ac.set(ac.get() + 1);
        let p = weak.upgrade().expect("player alive during attach");
        assert!(crate::lock::lock(&p.native).slot.is_attaching());
        // Simulate `player.set_volume(0.4)` before assigning the custom source, triggering a
        // nested `drive` backed by a fresh transient `TransientTurnHost`.
        crate::lock::lock(&p.ctl).volume = 0.4;
        drive_fake_player(&p);
        let native = crate::lock::lock(&p.native);
        assert_eq!(native.volumes, vec![0.4]);
        assert_eq!(
            native.prime_plays, 0,
            "nested drive must not invoke prime_play before attach finishes",
        );
        assert!(native.slot.is_attaching(), "nested drive must not clear outer attaching flag");
        None
    }));

    step(&mut crate::lock::lock(&player.ctl), Event::Play);
    drive_fake_player(&player);

    let native = crate::lock::lock(&player.native);
    assert_eq!(attach_calls.get(), 1);
    assert!(!native.slot.is_attaching());
    assert_eq!(native.volumes, vec![0.4]);
    assert_eq!(native.prime_plays, 1, "play() primes once after attach returns");
}

#[test]
fn uninvoked_attach_drops_after_both_mutexes_release() {
    // 1. Pre-create failure triggers `drop_element` -> `slot.close()`.
    let pre_fail = new_fake_player();
    let dropped = Rc::new(Cell::new(false));
    let called = Rc::new(Cell::new(false));
    crate::lock::lock(&pre_fail.native).slot =
        CustomSourceSlot::Pending(make_unlocked_drop_attach(&pre_fail, &dropped, &called));
    crate::lock::lock(&pre_fail.ctl).fail("failed before create".into());
    drive_fake_player(&pre_fail);
    assert!(dropped.get());
    assert!(!called.get());
    assert!(!crate::lock::lock(&pre_fail.native).slot.is_attaching());

    // 2. `create_element` failure after taking the attach callback.
    let create_fail = new_fake_player();
    let dropped = Rc::new(Cell::new(false));
    let called = Rc::new(Cell::new(false));
    {
        let mut native = crate::lock::lock(&create_fail.native);
        native.fail_create = true;
        native.slot =
            CustomSourceSlot::Pending(make_unlocked_drop_attach(&create_fail, &dropped, &called));
    }
    drive_fake_player(&create_fail);
    assert!(dropped.get());
    assert!(!called.get());
    assert!(!crate::lock::lock(&create_fail.native).slot.is_attaching());

    // 3. Same-turn media error cancels `pending_attach` in `drop_element`.
    let immediate_err = new_fake_player();
    let dropped = Rc::new(Cell::new(false));
    let called = Rc::new(Cell::new(false));
    {
        let mut native = crate::lock::lock(&immediate_err.native);
        native.error = Some((4, "immediate media error".into()));
        native.slot = CustomSourceSlot::Pending(make_unlocked_drop_attach(
            &immediate_err,
            &dropped,
            &called,
        ));
    }
    drive_fake_player(&immediate_err);
    assert!(dropped.get());
    assert!(!called.get());
    assert!(!crate::lock::lock(&immediate_err.native).slot.is_attaching());
}

#[test]
fn attach_guard_clears_attaching_on_drop_and_respects_disarm_and_closed() {
    let slot: Mutex<CustomSourceSlot<TestAttach>> =
        Mutex::new(CustomSourceSlot::Pending(Box::new(|| None)));
    let _cb = crate::lock::lock(&slot).take_attach().expect("pending attach");
    assert!(crate::lock::lock(&slot).is_attaching());

    // Unarmed guard does nothing.
    {
        let _guard = AttachGuard::new(false, || crate::lock::lock(&slot).finish_attach());
    }
    assert!(crate::lock::lock(&slot).is_attaching());

    // Disarmed guard does nothing.
    {
        let mut guard = AttachGuard::new(true, || crate::lock::lock(&slot).finish_attach());
        guard.disarm();
    }
    assert!(crate::lock::lock(&slot).is_attaching());

    // Armed guard clears `Attaching` to `Attached` on drop.
    {
        let _guard = AttachGuard::new(true, || crate::lock::lock(&slot).finish_attach());
    }
    assert!(!crate::lock::lock(&slot).is_attaching());
    assert!(crate::lock::lock(&slot).is_custom());
    assert!(crate::lock::lock(&slot).take_attach().is_none());

    // Reentrant `close()` during `Attaching` stays `Closed` when the guard drops.
    let closed_slot: Mutex<CustomSourceSlot<TestAttach>> =
        Mutex::new(CustomSourceSlot::Pending(Box::new(|| None)));
    let _cb2 = crate::lock::lock(&closed_slot).take_attach().expect("pending attach");
    {
        let _guard = AttachGuard::new(true, || crate::lock::lock(&closed_slot).finish_attach());
        assert!(crate::lock::lock(&closed_slot).close().is_none());
        assert!(!crate::lock::lock(&closed_slot).is_attaching());
    }
    assert!(!crate::lock::lock(&closed_slot).is_attaching());
    assert!(crate::lock::lock(&closed_slot).is_custom());
    assert!(crate::lock::lock(&closed_slot).take_attach().is_none());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn attach_guard_clears_attaching_when_attach_panics() {
    let slot: Mutex<CustomSourceSlot<TestAttach>> =
        Mutex::new(CustomSourceSlot::Pending(Box::new(|| None)));
    let _cb = crate::lock::lock(&slot).take_attach().expect("pending attach");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = AttachGuard::new(true, || crate::lock::lock(&slot).finish_attach());
        assert!(crate::lock::lock(&slot).is_attaching());
        panic!("simulated attach panic");
    }));
    assert!(outcome.is_err());
    assert!(!crate::lock::lock(&slot).is_attaching());
    assert!(crate::lock::lock(&slot).is_custom());
    assert!(crate::lock::lock(&slot).take_attach().is_none());
}

#[test]
fn create_for_custom_skips_builder_when_slot_is_not_pending() {
    let mut slot: CustomSourceSlot<TestAttach> = CustomSourceSlot::Pending(Box::new(|| None));
    let _claimed = slot.take_attach().expect("pending attach");
    let mut dropped = Vec::new();
    let mut builder_calls = 0usize;

    assert!(
        create_for_custom(&mut slot, &mut dropped, || {
            builder_calls += 1;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(builder_calls, 0);
    assert!(dropped.is_empty());
    assert!(slot.is_attaching());

    assert!(slot.close().is_none());
    assert!(
        create_for_custom(&mut slot, &mut dropped, || {
            builder_calls += 1;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(builder_calls, 0);
    assert!(dropped.is_empty());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn panic_during_create_preserves_pending_attach_and_never_drops_under_lock() {
    let player = new_fake_player();
    let dropped = Rc::new(Cell::new(false));
    let called = Rc::new(Cell::new(false));
    {
        let mut native = crate::lock::lock(&player.native);
        native.panic_create = true;
        native.slot =
            CustomSourceSlot::Pending(make_unlocked_drop_attach(&player, &dropped, &called));
    }

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drive_fake_player(&player);
    }));
    assert!(outcome.is_err(), "simulated create panic must unwind");
    assert!(!called.get(), "attach must not run when element creation panics");
    assert!(!dropped.get(), "attach must stay pending rather than dropping under lock");
    {
        let mut native = crate::lock::lock(&player.native);
        assert!(native.slot.is_custom());
        assert!(native.slot.is_pending());
        assert!(!native.slot.is_attaching());
        assert!(!native.exists);
        native.panic_create = false;
    }

    // A subsequent turn after clearing the failure consumes the preserved callback once.
    drive_fake_player(&player);
    assert!(called.get());
    assert!(dropped.get());
    assert!(!crate::lock::lock(&player.native).slot.is_attaching());
}
