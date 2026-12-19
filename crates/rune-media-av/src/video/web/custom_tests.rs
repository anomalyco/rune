use super::custom::CustomSourceSlot;
use super::state::{
    HAVE_METADATA, WebMediaHost, effective_duration, element_cross_origin_for_source,
    item_from_dom, parse_metadata, run_web_turn,
};
use crate::video::phases::{Event, Item, step};
use crate::video::{Control, Kind, MediaSource, Meta, PlayerState};
use std::cell::Cell;
use std::rc::Rc;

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
        for cleanup in self.pending_cleanups.drain(..) {
            cleanup();
        }
        if let Some(attach) = self.pending_attach.take() {
            self.cleanup = attach();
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
        self.pending_attach = None;
        self.exists = false;
        self.slot.close();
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
        if self.pending_attach.is_some() {
            return;
        }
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
    assert!(empty.take_attach().is_none());
    empty.close();
    assert!(!empty.is_custom());

    let attached = Rc::new(Cell::new(0usize));
    let attached_ref = Rc::clone(&attached);
    let mut slot: CustomSourceSlot<TestAttach> = CustomSourceSlot::Pending(Box::new(move || {
        attached_ref.set(attached_ref.get() + 1);
        None
    }));
    assert!(slot.is_custom());
    let cb = slot.take_attach().expect("first take_attach returns callback");
    assert!(slot.is_custom());
    assert!(slot.take_attach().is_none(), "second take_attach must return None");
    assert_eq!(attached.get(), 0);
    assert!(cb().is_none());
    assert_eq!(attached.get(), 1);

    slot.close();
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
    slot.close();
    assert!(!called.get());
    assert!(dropped.get());
    assert!(slot.is_custom());
    assert!(slot.take_attach().is_none());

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
