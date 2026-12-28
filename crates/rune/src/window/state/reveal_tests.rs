use super::{Found, Reveal, RevealEffect::*};

fn effects(reveal: Reveal, found: Found) -> Vec<super::RevealEffect> { reveal.effects(found).into_iter().collect() }

const HIDDEN: Found = Found::Hidden { minimized: false };
const SHOWN: Found = Found::Shown { covered: false, minimized: false };
const COVERED: Found = Found::Shown { covered: true, minimized: false };
const MINIMIZED: Found = Found::Shown { covered: false, minimized: true };

#[test]
fn show_and_open_bring_a_hidden_window_back_alike_but_for_focus() {
    let common = [ReadSystem, Build, Place, OrderIn { focus: false }, Settle, Shown { live: true }, CancelTimerFrame, Number];
    assert_eq!(effects(Reveal::Show, HIDDEN), [&common[..], &[Redraw]].concat());
    assert_eq!(effects(Reveal::Open, HIDDEN), [&common[..], &[Focus, Redraw]].concat());
}

#[test]
fn an_open_reads_the_system_style_before_it_builds() {
    // A hidden window may have missed a new accent's or scroller style's redraw. `show` re-read
    // them before building what changed; `open` built with the stale ones.
    for found in [HIDDEN, MINIMIZED, Found::Missing] {
        let steps = effects(Reveal::Open, found);
        assert_eq!(steps.first(), Some(&ReadSystem), "{found:?}");
    }
}

#[test]
fn a_cached_reveal_cancels_the_timer_frame_as_every_show_does() {
    assert_eq!(effects(Reveal::Cached, HIDDEN), [ApplyFrame, Place, OrderIn { focus: true }, Shown { live: true }, CancelTimerFrame, Number, RedrawIfMoving]);
    assert_eq!(effects(Reveal::Cached, SHOWN), [OrderIn { focus: true }, Shown { live: true }, CancelTimerFrame, Number, RedrawIfMoving]);
    for reveal in [Reveal::Show, Reveal::Open] {
        assert!(effects(reveal, SHOWN).contains(&CancelTimerFrame), "{reveal:?}");
    }
    assert!(effects(Reveal::Cached, Found::Missing).is_empty(), "a launcher reveal never creates");
}

#[test]
fn a_hidden_cached_reveal_applies_pending_frame_and_placement_before_ordering_in() {
    let steps = effects(Reveal::Cached, HIDDEN);
    let apply = steps.iter().position(|e| *e == ApplyFrame).expect("applies pending window_frame");
    let place = steps.iter().position(|e| *e == Place).expect("re-places at the new height");
    let order = steps.iter().position(|e| *e == OrderIn { focus: true }).expect("orders in");
    assert!(apply < place && place < order, "frame and placement precede order-in: {steps:?}");
    assert!(!effects(Reveal::Cached, SHOWN).contains(&ApplyFrame), "an already-shown launcher keeps its frame animation");
}

#[test]
fn showing_a_covered_window_settles_however_it_is_asked() {
    // Its occlusion event then finds it uncovered already and doesn't settle.
    for reveal in [Reveal::Show, Reveal::Open] {
        assert!(effects(reveal, COVERED).contains(&Settle), "{reveal:?}");
    }
}

#[test]
fn showing_a_window_already_on_screen_lands_no_motion() {
    for reveal in [Reveal::Show, Reveal::Open] {
        let steps = effects(reveal, SHOWN);
        assert!(!steps.contains(&Settle) && !steps.contains(&Build) && !steps.iter().any(|e| matches!(e, OrderIn { .. })), "{reveal:?}");
    }
}

#[test]
fn only_open_restores_a_minimized_window() {
    assert_eq!(effects(Reveal::Open, MINIMIZED),
        [ReadSystem, Build, Place, Unminimize, Settle, Shown { live: true }, CancelTimerFrame, Number, Focus, Redraw]);
    let show = effects(Reveal::Show, MINIMIZED);
    assert!(!show.contains(&Unminimize) && !show.contains(&Settle));
    assert!(show.contains(&Shown { live: cfg!(target_os = "macos") }), "it stays minimised, and isn't live but on macOS");
}

#[test]
fn a_missing_window_is_created() {
    assert_eq!(effects(Reveal::Show, Found::Missing), [ReadSystem, Create]);
    assert_eq!(effects(Reveal::Open, Found::Missing), [ReadSystem, Create]);
}

#[test]
fn wayland_visible_false_defers_creation_at_resume_without_changing_other_platforms() {
    use super::{ResumeAction, resume_action};

    // Wayland + WindowOptions { visible: false } defers native creation until first show/open.
    assert_eq!(resume_action(false, true, false, true), ResumeAction::Defer);
    // Wayland + visible: true still opens at launch.
    assert_eq!(resume_action(false, true, true, true), ResumeAction::Open);
    // App::windowless (open_at_start: false) defers on every platform.
    assert_eq!(resume_action(false, false, true, true), ResumeAction::Defer);
    assert_eq!(resume_action(false, false, false, true), ResumeAction::Defer);
    assert_eq!(resume_action(false, false, true, false), ResumeAction::Defer);
    assert_eq!(resume_action(false, false, false, false), ResumeAction::Defer);
    // X11 / macOS / Windows keep creating visible: false windows hidden at launch.
    assert_eq!(resume_action(false, true, false, false), ResumeAction::Open);
    assert_eq!(resume_action(false, true, true, false), ResumeAction::Open);
    // macOS launcher panels keep their dedicated hidden-prewarm path.
    for wayland in [false, true] {
        assert_eq!(resume_action(true, true, false, wayland), ResumeAction::Launcher { reveal: false });
        assert_eq!(resume_action(true, true, true, wayland), ResumeAction::Launcher { reveal: true });
        assert_eq!(resume_action(true, false, true, wayland), ResumeAction::Launcher { reveal: false });
        assert_eq!(resume_action(true, false, false, wayland), ResumeAction::Launcher { reveal: false });
    }
}

#[test]
fn wayland_deferred_visible_false_window_creates_visibly_on_first_open_and_show() {
    use super::{ResumeAction, create_visible, resume_action};
    use crate::window::host::lifecycle::reveal_focus;
    use crate::window::Life;

    // Launch on Wayland with visible: false: defer creation, keep Life::Unopened, set started = true.
    assert_eq!(resume_action(false, true, false, true), ResumeAction::Defer);
    let mut life = Life::Unopened;
    assert!(!life.finished() && !life.shown());
    let started = true;
    let shown = false;

    // First show() or open() sees Found::Missing, creates the native window, and maps it visibly.
    assert_eq!(effects(Reveal::Show, Found::Missing), [ReadSystem, Create]);
    assert_eq!(effects(Reveal::Open, Found::Missing), [ReadSystem, Create]);
    assert!(
        create_visible(false, started, false),
        "a Wayland-deferred visible: false window must map visibly on its first open()/show()",
    );
    assert!(!reveal_focus(Reveal::Show, false, shown, false), "show() creates without taking focus");
    assert!(reveal_focus(Reveal::Open, false, shown, false), "open() focuses when open_inactive is false");
    assert!(!reveal_focus(Reveal::Open, true, shown, false), "first open() still respects open_inactive");
    assert!(life.show() && life.uncovered());

    // Non-Wayland launch creation (started = false) still honors visible: false, and launchers
    // always create hidden.
    assert!(!create_visible(false, false, false));
    assert!(create_visible(false, false, true));
    assert!(!create_visible(true, false, true));
    assert!(!create_visible(true, true, true));
}

#[test]
fn host_resume_and_try_create_route_through_resume_action_and_create_visible() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let events = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/events/mod.rs")).unwrap();
    let create = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/create/plan.rs")).unwrap();

    assert!(
        events.contains("resume_action(self.launcher(), self.open_at_start, self.options.visible, self.wayland)"),
        "Host::resume must route launch creation through resume_action so Wayland defers visible: false windows",
    );
    assert!(
        create.contains("create_visible(launcher, self.started, self.options.visible)"),
        "Host::try_create must route creation visibility through create_visible",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wayland_found_and_reveal_preserve_confirmed_system_cover_until_unsuspended() {
    use super::found_for_window;
    use crate::window::state::{Cover, Life, Sight};

    let sys_covered = Life::Shown { sight: Sight::Seen.step(Cover::System, true) };
    let surf_covered = Life::Shown { sight: Sight::Seen.step(Cover::Surface, true) };
    let seen = Life::Shown { sight: Sight::Seen };
    let hidden = Life::Hidden { at: 1 };

    // Wayland keeps confirmed Cover::System on an existing toplevel.
    assert_eq!(found_for_window(sys_covered, false, true, true), Found::ShownSuspended);
    // Speculative Cover::Surface, visible windows, hidden windows, and non-Wayland keep normal paths.
    assert_eq!(found_for_window(surf_covered, false, true, true), COVERED);
    assert_eq!(found_for_window(seen, false, true, true), SHOWN);
    assert_eq!(found_for_window(hidden, false, true, true), HIDDEN);
    assert_eq!(found_for_window(sys_covered, false, true, false), COVERED);

    // Reveal::Show keeps Cover::System without settling, focusing, or redrawing.
    assert_eq!(
        effects(Reveal::Show, Found::ShownSuspended),
        [ReadSystem, Place, KeepSystemCover, CancelTimerFrame, Number],
    );
    // Reveal::Open (including AppHandle::activate) still sends Focus (xdg_activation_v1) so valid
    // tokens can restore the window, while keeping Cover::System intact if the token is denied.
    assert_eq!(
        effects(Reveal::Open, Found::ShownSuspended),
        [ReadSystem, Place, KeepSystemCover, CancelTimerFrame, Number, Focus],
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wayland_suspended_visibility_lifecycle_deduplicates_survives_denied_activate_and_resets_on_recreate() {
    use super::found_for_window;
    use crate::{Cx, Env, Runtime, el};
    use crate::window::state::{Cover, Life};

    #[derive(Default)]
    struct Seen {
        events: Vec<bool>,
        poll_visible: Vec<bool>,
    }

    let mut rt = Runtime::new(
        Seen::default(),
        |_: &Seen, _: &mut Cx<Seen>| el(),
        (100.0, 50.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.hooks.on_visibility = Some(|seen, visible, tx| {
        assert_eq!(tx.window_visible(), visible);
        seen.events.push(visible);
    });
    rt.poll = Some(|seen, _, tx| {
        seen.poll_visible.push(tx.window_visible());
        false
    });

    // Initial visible frame (xdg-shell v6 initial configure without SUSPENDED, or v5 compositor).
    let mut life = Life::Unopened;
    assert!(life.show() && life.uncovered());
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert!(rt.state.events.is_empty(), "pre-frame setup must not emit on_visibility");
    assert_eq!(std::mem::take(&mut rt.state.poll_visible), vec![true]);

    let apply_occluded = |life: &mut Life, rt: &mut Runtime<Seen>, occluded: bool| {
        life.cover(Cover::System, occluded);
        rt.set_live_visible(life.uncovered());
    };

    // Minimize -> SUSPENDED -> Occluded(true) -> on_visibility(false) once.
    apply_occluded(&mut life, &mut rt, true);
    assert_eq!(std::mem::take(&mut rt.state.events), vec![false]);
    assert!(!rt.live_visible());

    // Repeated SUSPENDED configure -> deduplicated (no duplicate on_visibility(false)).
    apply_occluded(&mut life, &mut rt, true);
    assert!(rt.state.events.is_empty());

    // Denied AppHandle::activate(expired_token) while minimized -> Focus runs, cover preserved.
    let open_effects = effects(Reveal::Open, found_for_window(life, false, true, true));
    assert!(open_effects.contains(&KeepSystemCover) && open_effects.contains(&Focus));
    assert!(!open_effects.iter().any(|e| matches!(e, Shown { .. } | Settle | Redraw)));
    assert!(life.show_preserving_system_cover() && life.covered_by(Cover::System));
    rt.set_live_visible(false);
    assert!(rt.state.events.is_empty(), "denied activation must not emit on_visibility(true)");
    assert!(!rt.live_visible());

    // AppHandle::show() while minimized -> cover preserved without Focus.
    let show_effects = effects(Reveal::Show, found_for_window(life, false, true, true));
    assert!(show_effects.contains(&KeepSystemCover) && !show_effects.contains(&Focus));
    assert!(life.show_preserving_system_cover() && life.covered_by(Cover::System));
    rt.set_live_visible(false);
    assert!(rt.state.events.is_empty());

    // Restore -> compositor clears SUSPENDED -> Occluded(false) -> on_visibility(true) once.
    apply_occluded(&mut life, &mut rt, false);
    assert_eq!(std::mem::take(&mut rt.state.events), vec![true]);
    assert!(rt.live_visible());

    // Repeated visible configure -> deduplicated.
    apply_occluded(&mut life, &mut rt, false);
    assert!(rt.state.events.is_empty());

    // Minimize again, then close/unmap and recreate -> visibility resets fresh.
    apply_occluded(&mut life, &mut rt, true);
    assert_eq!(std::mem::take(&mut rt.state.events), vec![false]);
    life.hide(|| 1);
    assert_eq!(effects(Reveal::Open, Found::Missing), [ReadSystem, Create]);
    assert!(life.show() && life.uncovered());
    rt.set_live_visible(true);
    assert_eq!(std::mem::take(&mut rt.state.events), vec![true]);
    assert!(rt.live_visible());
}

#[test]
fn host_show_and_vendored_winit_wire_wayland_suspended_occlusion() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let show = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/lifecycle/show.rs")).unwrap();
    assert!(
        show.contains("found_for_window(self.life, w.is_minimized_native(), w.is_visible_native(), self.wayland)"),
        "Host::found must route through found_for_window",
    );
    assert!(
        show.contains("RevealEffect::KeepSystemCover =>")
            && show.contains("self.life.show_preserving_system_cover();"),
        "Host::reveal must preserve Cover::System on RevealEffect::KeepSystemCover",
    );
}

#[test]
fn found_for_window_treats_natively_hidden_shown_window_as_hidden() {
    use super::found_for_window;
    use crate::window::state::{Cover, Life, Sight};

    let seen = Life::Shown { sight: Sight::Seen };
    let covered = Life::Shown { sight: Sight::Seen.step(Cover::Surface, true) };
    let sys_covered = Life::Shown { sight: Sight::Seen.step(Cover::System, true) };
    let hidden = Life::Hidden { at: 7 };

    // Externally hidden while `Life::Shown` (non-minimized): Open orders in + focuses, Show omits Focus.
    let found = found_for_window(seen, false, false, false);
    assert_eq!(found, Found::Hidden { minimized: false });
    let open = effects(Reveal::Open, found);
    assert!(open.contains(&OrderIn { focus: false }) && open.contains(&Focus));
    let show = effects(Reveal::Show, found);
    assert!(show.contains(&OrderIn { focus: false }) && !show.contains(&Focus));

    // Externally hidden while `Life::Shown` and minimized: Open orders in + unminimizes + focuses; Show omits Unminimize.
    let found_min = found_for_window(seen, true, false, false);
    assert_eq!(found_min, Found::Hidden { minimized: true });
    let open_min = effects(Reveal::Open, found_min);
    assert!(open_min.contains(&OrderIn { focus: false }) && open_min.contains(&Unminimize) && open_min.contains(&Focus));
    let show_min = effects(Reveal::Show, found_min);
    assert!(show_min.contains(&OrderIn { focus: false }) && !show_min.contains(&Unminimize) && !show_min.contains(&Focus));

    // `!native_visible` takes precedence over Wayland `ShownSuspended`, while visible Wayland stays suspended.
    assert_eq!(found_for_window(sys_covered, false, false, true), Found::Hidden { minimized: false });
    assert_eq!(found_for_window(sys_covered, false, true, true), Found::ShownSuspended);

    // Natively visible minimized window stays `Found::Shown { covered, minimized: true }`.
    assert_eq!(found_for_window(seen, true, true, false), Found::Shown { covered: false, minimized: true });
    assert_eq!(found_for_window(covered, true, true, false), Found::Shown { covered: true, minimized: true });

    // `Unopened` and `Hidden` remain `Found::Hidden` regardless of `native_visible`.
    for native_visible in [false, true] {
        assert_eq!(found_for_window(Life::Unopened, false, native_visible, false), Found::Hidden { minimized: false });
        assert_eq!(found_for_window(hidden, true, native_visible, false), Found::Hidden { minimized: true });
    }
}

#[test]
fn first_present_hold_state_machine_is_one_shot_and_handles_retry_and_cancel() {
    use super::{FirstPresentEffect, FirstPresentEvent, FirstPresentHold};

    let step = |s: &mut FirstPresentHold, ev: FirstPresentEvent| -> Vec<FirstPresentEffect> {
        s.step(ev).into_iter().collect()
    };

    // Default (disabled): never holds and release is a no-op.
    let mut off = FirstPresentHold::new(false);
    assert_eq!(off, FirstPresentHold::Released);
    assert!(!off.hold_on_create(true, true));
    assert!(step(&mut off, FirstPresentEvent::Release).is_empty());

    // Armed -> Held on visible creation; retry while Held stays Held; CreateFailed re-arms.
    let mut hold = FirstPresentHold::new(true);
    assert_eq!(hold, FirstPresentHold::Armed);
    assert!(!hold.is_held());
    assert!(hold.hold_on_create(true, true));
    assert_eq!(hold, FirstPresentHold::Held { focus: true });
    assert!(hold.is_held());
    assert!(hold.hold_on_create(true, false));
    assert_eq!(hold, FirstPresentHold::Held { focus: false });
    hold.create_failed();
    assert_eq!(hold, FirstPresentHold::Armed);

    // Release emits Reveal once and never re-arms on later creations (hide/recreate cycles).
    assert!(hold.hold_on_create(true, true));
    assert_eq!(step(&mut hold, FirstPresentEvent::Release), [FirstPresentEffect::Reveal { focus: true }]);
    assert_eq!(hold, FirstPresentHold::Released);
    assert!(step(&mut hold, FirstPresentEvent::Release).is_empty());
    assert!(!hold.hold_on_create(true, true));

    // Pre-create release (e.g. queued before Host::resume) clears Armed without revealing.
    let mut early = FirstPresentHold::new(true);
    assert!(step(&mut early, FirstPresentEvent::Release).is_empty());
    assert_eq!(early, FirstPresentHold::Released);
    assert!(!early.hold_on_create(true, true));

    // A hidden creation (visible(false)) does not enter Held, so Release won't unexpectedly show it.
    let mut hidden = FirstPresentHold::new(true);
    assert!(!hidden.hold_on_create(false, true));
    assert_eq!(hidden, FirstPresentHold::Armed);
    assert!(step(&mut hidden, FirstPresentEvent::Release).is_empty());
    assert_eq!(hidden, FirstPresentHold::Released);

    // Explicit hide or show cancels an active hold so a late Release is a no-op.
    let mut cancelled = FirstPresentHold::new(true);
    assert!(cancelled.hold_on_create(true, true));
    cancelled.cancel();
    assert_eq!(cancelled, FirstPresentHold::Released);
    assert!(step(&mut cancelled, FirstPresentEvent::Release).is_empty());
}

#[test]
fn first_present_reveal_and_cpu_first_bypass_policies() {
    use super::{FirstPresentHold, first_present_reveal};
    use crate::CpuFirst;

    // Wayland maps on first buffer commit using the creation-time activation token (no tokenless
    // attention request); other desktop platforms preserve the deferred focus request.
    assert_eq!(first_present_reveal(true, true), Reveal::Show);
    assert_eq!(first_present_reveal(false, true), Reveal::Show);
    assert_eq!(first_present_reveal(true, false), Reveal::Open);
    assert_eq!(first_present_reveal(false, false), Reveal::Show);

    // Only an actively Held creation with a compiled-in GPU backend bypasses CPU-first startup,
    // and explicit CpuFirst::Only always stays on the CPU renderer.
    let mut held = FirstPresentHold::new(true);
    assert!(!held.bypasses_cpu_first(CpuFirst::Auto, true));
    assert!(held.hold_on_create(true, true));
    assert!(held.bypasses_cpu_first(CpuFirst::Auto, true));
    assert!(held.bypasses_cpu_first(CpuFirst::Gpu, true));
    assert!(held.bypasses_cpu_first(CpuFirst::Off, true));
    assert!(!held.bypasses_cpu_first(CpuFirst::Only, true));
    assert!(!held.bypasses_cpu_first(CpuFirst::Auto, false));
    assert!(!FirstPresentHold::Released.bypasses_cpu_first(CpuFirst::Auto, true));
}

#[test]
fn window_options_defer_first_present_preserves_size_and_survives_apply_pending_extra() {
    use crate::{LinuxWindowOptions, MacWindowOptions, ResizeEdges, WindowOptions, WindowsWindowOptions};
    use crate::window::spec::TransientSpec;

    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<WindowOptions>() <= 64);

    let default_opts = WindowOptions::default();
    assert!(!default_opts.is_first_present_deferred());
    assert!(default_opts.extra.is_none());

    // Setting false on a fresh WindowOptions avoids allocating Box<WindowOptionsExtra>.
    let explicit_false = WindowOptions::default().defer_first_present(false);
    assert!(!explicit_false.is_first_present_deferred());
    assert!(explicit_false.extra.is_none());

    let mut deferred = WindowOptions::default()
        .macos(|m| m.shadow(false))
        .defer_first_present(true);
    assert!(deferred.is_first_present_deferred());

    let mut mac = MacWindowOptions::default();
    let mut win = WindowsWindowOptions::default();
    let mut linux = LinuxWindowOptions::default();
    let mut edges = ResizeEdges::default();
    let mut tr = TransientSpec::default();
    deferred.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert_eq!(mac.shadow, Some(false));
    assert!(deferred.is_first_present_deferred());

    // Clearing back to false drops the extra box on the next apply_pending_extra.
    let mut cleared = deferred.defer_first_present(false);
    assert!(!cleared.is_first_present_deferred());
    cleared.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert!(cleared.extra.is_none());
}

#[test]
fn release_first_present_queues_on_window_and_app_handles() {
    use crate::WindowHandle;
    use crate::app::SharedCore;
    use crate::window::WakeEvent;
    use crate::window::host::gpu_loss::{LatchedWakeAction, classify_latched_wake_event};

    let handle = WindowHandle::new("deferred");
    handle.release_first_present();
    let taken = handle.take_headless();
    assert!(matches!(taken[..], [WakeEvent::ReleaseFirstPresent(0)]));
    assert_eq!(
        classify_latched_wake_event(&WakeEvent::ReleaseFirstPresent(0)),
        LatchedWakeAction::Drop,
    );

    let shared = SharedCore::default();
    shared.release_first_present();
    let reqs = shared.take_window();
    assert!(reqs.release_first_present);
    assert!(!reqs.only_updates());
    assert!(!reqs.poll_only());
}
