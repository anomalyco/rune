use std::sync::Arc;
use std::time::Duration;

use super::{
    RestFlushTarget, can_minimize, flush_rest_side_effects_core, rest_frame_requested,
    rest_hook_ran,
};
use crate::clipboard::{Client as ClipboardClient, MemoryClipboard};
use crate::quit::After;
use crate::runtime::Waker;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::host::lifecycle::{ShellCloseAction, take_shell_action};
use crate::window::state::rest::{
    PRESSED_AFTER, REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step,
};
use crate::window::surface::Redraw;
use crate::{App, AppSpec, Cx, El, Tx, WakeKey, el};

#[test]
fn can_minimize_policy_matrix() {
    // Resizable borderless windows minimize on Windows and Linux when MINIMIZE is enabled.
    assert_eq!(can_minimize(false, false, false, true, true, true), Ok(()));
    // Non-resizable borderless windows (HUDs, pop-ups, launchers) remain rejected.
    assert_eq!(can_minimize(false, false, false, true, false, true), Err("a window without a minimize button"));
    // Click-through overlays (WindowOptions::overlay) never minimize.
    assert_eq!(can_minimize(false, false, true, true, true, true), Err("an overlay"));
    // Adopted panels and launchers never minimize on any platform.
    assert_eq!(can_minimize(false, true, false, true, true, true), Err("a panel"));
    assert_eq!(can_minimize(true, true, false, false, true, true), Err("a panel"));
    // macOS cannot miniaturize borderless windows even when resizable.
    assert_eq!(can_minimize(true, false, false, true, true, true), Err("a window without a minimize button"));
    // Decorated windows (resizable or fixed-size) minimize on every OS when MINIMIZE is enabled.
    assert_eq!(can_minimize(false, false, false, false, true, true), Ok(()));
    assert_eq!(can_minimize(false, false, false, false, false, true), Ok(()));
    assert_eq!(can_minimize(true, false, false, false, true, true), Ok(()));
    assert_eq!(can_minimize(true, false, false, false, false, true), Ok(()));
    // A window without WindowButtons::MINIMIZE never minimizes.
    assert_eq!(can_minimize(false, false, false, false, true, false), Err("a window without a minimize button"));
    assert_eq!(can_minimize(false, false, false, true, true, false), Err("a window without a minimize button"));
    assert_eq!(can_minimize(true, false, false, false, true, false), Err("a window without a minimize button"));

    // Exhaustive check across all 64 flag combinations.
    for bits in 0u8..64 {
        let is_macos = (bits & 1) != 0;
        let is_panel = (bits & 2) != 0;
        let click_through = (bits & 4) != 0;
        let borderless = (bits & 8) != 0;
        let resizable = (bits & 16) != 0;
        let has_minimize_button = (bits & 32) != 0;
        let expected = if is_panel {
            Err("a panel")
        } else if click_through {
            Err("an overlay")
        } else if !has_minimize_button || (borderless && (is_macos || !resizable)) {
            Err("a window without a minimize button")
        } else {
            Ok(())
        };
        assert_eq!(
            can_minimize(is_macos, is_panel, click_through, borderless, resizable, has_minimize_button),
            expected,
            "is_macos={is_macos} is_panel={is_panel} click_through={click_through} borderless={borderless} resizable={resizable} has_minimize_button={has_minimize_button}",
        );
    }
}

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

#[derive(Default)]
struct RestState {
    calls: usize,
    last_clock: f64,
    dirty: bool,
    wake_after: Option<Duration>,
    request_poll: bool,
    wake_key: Option<(WakeKey, Duration)>,
    cancel_key: Option<WakeKey>,
    copy: Option<&'static str>,
    clear_secret: bool,
    close_window: bool,
    quit: bool,
    title: Option<&'static str>,
    keep_awake: Option<bool>,
    nested_copy: Option<&'static str>,
    nested_wake: Option<Duration>,
}

fn rest_view(_: &RestState, _: &mut Cx<RestState>) -> El {
    el()
}

fn on_rest_hook(s: &mut RestState, tx: &mut Tx) -> bool {
    s.calls += 1;
    s.last_clock = tx.clock();
    if let Some(delay) = s.wake_after.take() {
        tx.wake_after(delay);
    }
    if std::mem::take(&mut s.request_poll) {
        tx.request_poll();
    }
    if let Some((key, delay)) = s.wake_key.take() {
        tx.wake_after_key(key, delay);
    }
    if let Some(key) = s.cancel_key.take() {
        tx.cancel_wake(key);
    }
    if let Some(text) = s.copy.take() {
        tx.copy(text);
    }
    if std::mem::take(&mut s.clear_secret) {
        tx.clear_secret_clipboard();
    }
    if std::mem::take(&mut s.close_window) {
        tx.close_window();
    }
    if std::mem::take(&mut s.quit) {
        tx.quit();
    }
    if let Some(title) = s.title.take() {
        tx.set_title(title);
    }
    if let Some(keep) = s.keep_awake.take() {
        tx.set_keep_awake(keep);
    }
    s.dirty
}

fn render_frame(app: &mut TypedWindowApp<RestState>, dt: f64) -> bool {
    let mut animating = false;
    app.with_driver(&mut |core, driver| {
        animating = core.frame(driver, dt);
    });
    animating
}

struct FakeRestHost {
    rest: Rest,
    app: TypedWindowApp<RestState>,
    clipboard: ClipboardClient,
    mem: MemoryClipboard,
    drawable: bool,
    redraw: Option<Redraw>,
    keep_running: bool,
    ended: bool,
    trace: Vec<&'static str>,
    clipboard_at_shell: Option<String>,
    shell_action: Option<ShellCloseAction>,
    applied_title: Option<String>,
    applied_keep_awake: Option<bool>,
    published_count: usize,
    scheduled_count: usize,
}

impl FakeRestHost {
    fn new(configure: impl FnOnce(&mut RestState)) -> Self {
        let app = App::new(AppSpec::new("RestFlush", (200.0, 120.0), RestState::default, rest_view))
            .on_rest(on_rest_hook);
        let mut win = TypedWindowApp::from_app(app, noop_waker());
        assert!(!render_frame(&mut win, 0.0));
        win.rt.with_state_mut(configure);
        let mem = crate::clipboard::memory();
        let mut clipboard = ClipboardClient::default();
        clipboard.use_memory(&mem);
        Self {
            rest: Rest::default(),
            app: win,
            clipboard,
            mem,
            drawable: true,
            redraw: Some(Redraw::Idle),
            keep_running: false,
            ended: false,
            trace: Vec::new(),
            clipboard_at_shell: None,
            shell_action: None,
            applied_title: None,
            applied_keep_awake: None,
            published_count: 0,
            scheduled_count: 0,
        }
    }

    fn run_rest_step_only(&mut self, event: RestEvent) -> bool {
        let before = self.rest;
        for effect in step(&mut self.rest, event) {
            match effect {
                RestEffect::TrimUnused => {
                    self.app.rt_mut().trim_unused();
                }
                RestEffect::GiveBackUnused => {
                    self.app.rt_mut().rest();
                    self.app.run_on_rest();
                }
                RestEffect::GiveBackAll => {
                    self.app.rt_mut().drop_images();
                    self.app.rt_mut().rest();
                    self.app.run_on_rest();
                }
            }
        }
        rest_hook_ran(before, self.rest)
    }

    fn mem_text(&self) -> Option<String> {
        self.mem.text().map(|z| z.as_str().to_owned())
    }
}

impl RestFlushTarget for FakeRestHost {
    fn flush_clipboard(&mut self) {
        self.trace.push("clipboard");
        self.clipboard.flush_core(self.app.rt_mut());
    }

    fn run_shell(&mut self) {
        self.trace.push("shell");
        self.clipboard_at_shell = self.mem_text();
        if let Some(title) = self.app.rt_mut().host.window_title.take_change() {
            self.applied_title = Some(title.to_owned());
        }
        if let Some(keep) = self.app.rt_mut().host.window_keep_awake.take() {
            self.applied_keep_awake = Some(keep);
        }
        let action = take_shell_action(self.app.rt_mut());
        self.shell_action = Some(action);
        match action {
            ShellCloseAction::Quit(_) => {
                self.ended = true;
            }
            ShellCloseAction::ProgrammaticClose => {
                if self.keep_running {
                    self.drawable = false;
                    self.app.rt.with_state_mut(|s| {
                        s.copy = s.nested_copy.take();
                        s.wake_after = s.nested_wake.take();
                    });
                    // Mirrors `hide_window` issuing `RestEvent::Unseen` (`Idle -> Rested`).
                    let nested = self.run_rest_step_only(RestEvent::Unseen);
                    assert!(nested, "hiding an Idle keep_running window transitions Idle -> Rested");
                } else {
                    self.drawable = false;
                    self.ended = true;
                }
            }
            ShellCloseAction::UserCloseRequest | ShellCloseAction::Minimize | ShellCloseAction::None => {}
        }
    }

    fn publish_visible(&mut self) {
        self.trace.push("publish");
        self.published_count += 1;
    }

    fn is_ended(&self) -> bool {
        self.ended
    }

    fn has_frame_requested(&self) -> bool {
        rest_frame_requested(self.rest, self.drawable, self.redraw)
    }

    fn schedule_pending_wakes(&mut self) {
        self.trace.push("schedule_wakes");
        self.scheduled_count += 1;
        self.app.rt_mut().schedule_pending_wakes();
    }
}

#[test]
fn rest_hook_ran_matches_every_rest_state_machine_transition() {
    let t0 = crate::time::now();
    let mut state = Rest::default();

    let check = |state: &mut Rest, event: RestEvent, expected: Option<RestEffect>, label: &str| {
        let before = *state;
        let effects: Vec<_> = step(state, event).into_iter().collect();
        let expected_vec: Vec<_> = expected.into_iter().collect();
        assert_eq!(effects, expected_vec, "{label}: unexpected effects");
        assert_eq!(
            rest_hook_ran(before, *state),
            !effects.is_empty(),
            "{label}: rest_hook_ran mismatch for {before:?} -> {state:?}",
        );
    };

    check(&mut state, RestEvent::Woke { now: t0 }, None, "rested wake");
    check(&mut state, RestEvent::Unseen, None, "rested unseen");
    check(&mut state, RestEvent::Drew { now: t0, low: false }, None, "first draw");
    check(&mut state, RestEvent::Woke { now: t0 + Duration::from_secs(1) }, None, "mid-draw wake");
    check(&mut state, RestEvent::Drew { now: t0 + Duration::from_secs(1), low: false }, None, "repeat draw preserves soft_due");
    check(&mut state, RestEvent::Woke { now: t0 + Duration::from_secs(1) + REST_AFTER }, Some(RestEffect::GiveBackUnused), "idle rest at REST_AFTER");
    check(&mut state, RestEvent::Woke { now: t0 + Duration::from_secs(60) }, None, "repeated idle wake");
    check(&mut state, RestEvent::Unseen, Some(RestEffect::GiveBackAll), "idle to unseen");
    check(&mut state, RestEvent::Unseen, None, "repeat unseen");

    // Low-memory PRESSED_AFTER rest transition.
    let t1 = t0 + Duration::from_secs(100);
    check(&mut state, RestEvent::Drew { now: t1, low: true }, None, "low-mem draw");
    check(&mut state, RestEvent::Woke { now: t1 + PRESSED_AFTER }, Some(RestEffect::GiveBackUnused), "low-mem rest");

    // Sustained active drawing emits TrimUnused at SUSTAINED_TRIM_AFTER (advances soft_due).
    let t2 = t1 + Duration::from_secs(10);
    check(&mut state, RestEvent::Drew { now: t2, low: false }, None, "start sustained draw");
    for sec in 1..30 {
        check(&mut state, RestEvent::Drew { now: t2 + Duration::from_secs(sec), low: false }, None, "keep drawing");
    }
    check(&mut state, RestEvent::Woke { now: t2 + SUSTAINED_TRIM_AFTER }, Some(RestEffect::TrimUnused), "sustained trim");
    check(&mut state, RestEvent::Unseen, Some(RestEffect::GiveBackAll), "drawing to unseen");
}

#[test]
fn rest_frame_requested_only_defers_for_drawable_non_rested_pending_redraw() {
    let at = crate::time::now();
    let drawing = Rest::Drawing { due: at + REST_AFTER, soft_due: at + SUSTAINED_TRIM_AFTER };

    for rest in [Rest::Idle, drawing] {
        assert!(!rest_frame_requested(rest, true, None));
        assert!(!rest_frame_requested(rest, true, Some(Redraw::Idle)));
        assert!(!rest_frame_requested(rest, true, Some(Redraw::Satisfied)));
        assert!(rest_frame_requested(rest, true, Some(Redraw::Asked { at })));
        assert!(rest_frame_requested(rest, true, Some(Redraw::Wants)));
        assert!(rest_frame_requested(rest, true, Some(Redraw::Painting)));
        assert!(rest_frame_requested(rest, true, Some(Redraw::PaintingAgain)));
        // Hidden, covered, minimized, or backing-off hosts cannot rely on a queued redraw.
        assert!(!rest_frame_requested(rest, false, Some(Redraw::Asked { at })));
    }

    // Unseen transitions (Rest::Rested) never defer pending wakes even with a stale Asked redraw.
    assert!(!rest_frame_requested(Rest::Rested, true, Some(Redraw::Asked { at })));
    assert!(!rest_frame_requested(Rest::Rested, true, Some(Redraw::Wants)));
    assert!(!rest_frame_requested(Rest::Rested, false, Some(Redraw::Idle)));
}

#[test]
fn on_rest_false_return_flushes_wake_after_request_poll_keyed_wake_and_cancellation() {
    let t0 = crate::time::now();
    const KEY: WakeKey = WakeKey::new(42);

    // 1. Tx::wake_after stays unscheduled until flush_rest_side_effects_core runs.
    let mut host = FakeRestHost::new(|s| s.wake_after = Some(Duration::from_secs(5)));
    assert!(!host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert_eq!(host.app.rt().poll_wake_deadline(), None, "without flush, wake_after stalls in frame.pending");
    assert_eq!(host.app.rt().wake_deadline(), None);
    assert!(host.app.rt().has_pending_wakes());

    let ended = flush_rest_side_effects_core(&mut host);
    assert!(!ended);
    assert_eq!(host.app.rt.with_state_ref(|s| s.calls), 1);
    let clock = host.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(host.app.rt().poll_wake_deadline(), Some(clock + 5.0));
    assert_eq!(host.app.rt().wake_deadline(), Some(clock + 5.0));
    assert_eq!(host.trace, vec!["clipboard", "shell", "clipboard", "publish", "schedule_wakes"]);

    // 2. Tx::request_poll schedules an immediate wake at tx.clock().
    let mut poll_host = FakeRestHost::new(|s| s.request_poll = true);
    assert!(!poll_host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(poll_host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert_eq!(poll_host.app.rt().poll_wake_deadline(), None);
    assert!(!flush_rest_side_effects_core(&mut poll_host));
    let poll_clock = poll_host.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(poll_host.app.rt().poll_wake_deadline(), Some(poll_clock));

    // 3. Keyed wake arms on rest and cancels immediately on a later rest.
    let mut keyed = FakeRestHost::new(|s| s.wake_key = Some((KEY, Duration::from_secs(12))));
    assert!(!keyed.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(keyed.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert!(!flush_rest_side_effects_core(&mut keyed));
    let arm_clock = keyed.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(keyed.app.rt().poll_wake_deadline(), Some(arm_clock + 12.0));

    let t1 = t0 + Duration::from_secs(20);
    keyed.app.rt.with_state_mut(|s| s.cancel_key = Some(KEY));
    assert!(!keyed.run_rest_step_only(RestEvent::Drew { now: t1, low: false }));
    assert!(keyed.run_rest_step_only(RestEvent::Woke { now: t1 + REST_AFTER }));
    assert!(!flush_rest_side_effects_core(&mut keyed));
    assert_eq!(keyed.app.rt().poll_wake_deadline(), None, "cancelled keyed wake must disarm immediately");
    assert!(!keyed.app.rt().has_pending_wakes());
}

#[test]
fn on_rest_false_return_flushes_clipboard_and_shell_requests_in_order() {
    let t0 = crate::time::now();

    // 1. Tx::copy flushes BEFORE Tx::close_window runs in shell; finished host skips wake scheduling.
    let mut close_host = FakeRestHost::new(|s| {
        s.copy = Some("rest backup");
        s.close_window = true;
        s.wake_after = Some(Duration::from_secs(9));
    });
    assert!(!close_host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(close_host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert_eq!(close_host.mem_text(), None, "copy waits until flush_core");
    assert!(flush_rest_side_effects_core(&mut close_host), "closing a non-keep_running host ends the turn");
    assert_eq!(close_host.clipboard_at_shell.as_deref(), Some("rest backup"), "clipboard flushed before shell close");
    assert_eq!(close_host.shell_action, Some(ShellCloseAction::ProgrammaticClose));
    assert_eq!(close_host.published_count, 1);
    assert_eq!(close_host.scheduled_count, 0, "finished host must not schedule pending wakes");
    assert_eq!(close_host.trace, vec!["clipboard", "shell", "clipboard", "publish"]);

    // 2. Tx::copy flushes BEFORE Tx::quit runs in shell.
    let mut quit_host = FakeRestHost::new(|s| {
        s.copy = Some("before quit");
        s.quit = true;
    });
    assert!(!quit_host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(quit_host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert!(flush_rest_side_effects_core(&mut quit_host));
    assert_eq!(quit_host.clipboard_at_shell.as_deref(), Some("before quit"));
    assert_eq!(quit_host.shell_action, Some(ShellCloseAction::Quit(After::Exit)));
    assert_eq!(quit_host.scheduled_count, 0);

    // 3. Tx::clear_secret_clipboard + window shell properties flush on clean false return.
    let mut secret_host = FakeRestHost::new(|_| {});
    let _dirty = secret_host.app.rt.update_if(|_, tx| {
        let _handle = tx.copy_secret("top-secret", Duration::from_secs(60));
        false
    });
    secret_host.clipboard.flush_core(secret_host.app.rt_mut());
    assert_eq!(secret_host.mem_text().as_deref(), Some("top-secret"));

    secret_host.app.rt.with_state_mut(|s| {
        s.clear_secret = true;
        s.title = Some("Idle");
        s.keep_awake = Some(false);
    });
    assert!(!secret_host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(secret_host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert!(!flush_rest_side_effects_core(&mut secret_host));
    assert_eq!(secret_host.mem_text(), None, "secret clipboard cleared immediately at rest");
    assert_eq!(secret_host.applied_title.as_deref(), Some("Idle"));
    assert_eq!(secret_host.applied_keep_awake, Some(false));

    // 4. keep_running window closing during rest hides and runs nested Unseen on_rest; follow-up
    //    clipboard write and wake_after both flush cleanly without recursion.
    let mut keep_host = FakeRestHost::new(|s| {
        s.copy = Some("visible backup");
        s.close_window = true;
        s.nested_copy = Some("hidden backup");
        s.nested_wake = Some(Duration::from_secs(30));
    });
    keep_host.keep_running = true;
    keep_host.redraw = Some(Redraw::Asked { at: t0 });
    assert!(!keep_host.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(keep_host.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    assert!(!flush_rest_side_effects_core(&mut keep_host), "keep_running hide keeps host alive");
    assert_eq!(keep_host.clipboard_at_shell.as_deref(), Some("visible backup"));
    assert_eq!(keep_host.mem_text().as_deref(), Some("hidden backup"), "post-shell flush sends nested copy");
    assert_eq!(keep_host.rest, Rest::Rested);
    assert_eq!(keep_host.scheduled_count, 1);
    assert_eq!(keep_host.app.rt.with_state_ref(|s| s.calls), 2, "visible rest + nested unseen rest both ran");
    let nested_clock = keep_host.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(keep_host.app.rt().poll_wake_deadline(), Some(nested_clock + 30.0));
}

#[test]
fn on_rest_defers_wake_scheduling_only_when_drawable_frame_is_requested() {
    let t0 = crate::time::now();

    // Visible idle rest with a drawable redraw queued: clipboard and shell flush immediately,
    // while pending wakes stay in frame.pending until that frame runs.
    let mut dirty = FakeRestHost::new(|s| {
        s.dirty = true;
        s.copy = Some("dirty copy");
        s.title = Some("Dirty");
        s.wake_after = Some(Duration::from_secs(7));
    });
    assert!(!dirty.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    assert!(dirty.run_rest_step_only(RestEvent::Woke { now: t0 + REST_AFTER }));
    dirty.redraw = Some(Redraw::Asked { at: t0 + REST_AFTER });

    assert!(!flush_rest_side_effects_core(&mut dirty));
    assert_eq!(dirty.mem_text().as_deref(), Some("dirty copy"));
    assert_eq!(dirty.applied_title.as_deref(), Some("Dirty"));
    assert_eq!(dirty.published_count, 1);
    assert_eq!(dirty.scheduled_count, 0, "queued drawable frame schedules wakes itself");
    assert_eq!(dirty.app.rt().poll_wake_deadline(), None);
    assert!(dirty.app.rt().has_pending_wakes());

    assert!(!render_frame(&mut dirty.app, 0.0));
    let clock = dirty.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(dirty.app.rt().poll_wake_deadline(), Some(clock + 7.0));

    // Unseen transition (GiveBackAll) flushes wakes even when a stale Asked redraw was set.
    let mut unseen = FakeRestHost::new(|s| {
        s.copy = Some("unseen copy");
        s.wake_after = Some(Duration::from_secs(15));
    });
    assert!(!unseen.run_rest_step_only(RestEvent::Drew { now: t0, low: false }));
    unseen.redraw = Some(Redraw::Asked { at: t0 });
    assert!(unseen.run_rest_step_only(RestEvent::Unseen));
    assert_eq!(unseen.rest, Rest::Rested);
    assert!(!flush_rest_side_effects_core(&mut unseen));
    assert_eq!(unseen.mem_text().as_deref(), Some("unseen copy"));
    assert_eq!(unseen.scheduled_count, 1);
    let unseen_clock = unseen.app.rt.with_state_ref(|s| s.last_clock);
    assert_eq!(unseen.app.rt().poll_wake_deadline(), Some(unseen_clock + 15.0));
}

#[test]
fn minimize_uses_effective_click_through_after_synchronous_promotion() {
    let handle = crate::WindowHandle::new("promoted-preview");
    let stale_option = true;
    assert!(handle.seed_click_through(stale_option));
    assert_eq!(
        can_minimize(true, false, handle.resolve_click_through(stale_option), false, true, true),
        Err("an overlay"),
    );

    // Synchronous promotion clears click-through even while the creation-time option remains `true`.
    assert_eq!(handle.apply_click_through_with(false, |_| Ok(())), Ok(()));
    assert!(!handle.resolve_click_through(stale_option));
    assert_eq!(
        can_minimize(true, false, handle.resolve_click_through(stale_option), false, true, true),
        Ok(()),
    );
    assert_eq!(
        can_minimize(false, false, handle.resolve_click_through(stale_option), false, true, true),
        Ok(()),
    );

    // Structural guard: `Host::minimize` must resolve the live handle flag instead of raw `options.click_through`.
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rune-host/src/window/host/shell_requests.rs"),
    )
    .expect("read shell_requests.rs");
    let minimize_fn = src
        .split("pub fn minimize(&mut self)")
        .nth(1)
        .and_then(|s| s.split("pub fn show_title(&mut self)").next())
        .expect("locate Host::minimize");
    assert!(
        minimize_fn.contains("self.native_handle.resolve_click_through(self.options.click_through)"),
        "Host::minimize must read effective click_through via native_handle.resolve_click_through",
    );
}
