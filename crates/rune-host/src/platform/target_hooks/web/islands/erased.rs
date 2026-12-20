//! Non-generic core setup, panic-recovery guards, and update/driver bookkeeping shared across
//! all [`super::SharedIslandRuntime`] instantiations.

#![forbid(unsafe_code)]

use std::any::Any;

use crate::el::Tx;
use crate::runtime::panic_recovery::LocationScopeGuard;
use crate::runtime::shared_state::{CoreSlot, catch_unwind_erased};
use crate::runtime::{AppDriver, RuntimeCore, ViewDriver};
use crate::text::TextSystem;
use crate::{Env, Waker};

use super::SharedIslandDefaults;

pub(super) struct SiblingCoreOpts<'a> {
    pub(super) canvas_id: &'a str,
    pub(super) pointer_hook: Option<crate::window::spec::options::SharedSendWindowPointer>,
    pub(super) transparent: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) fit_content_height: bool,
    pub(super) recover_panics: bool,
    pub(super) capture_panic_location: bool,
}

#[inline(never)]
pub(super) fn init_sibling_core(
    defaults: &SharedIslandDefaults,
    opts: SiblingCoreOpts<'_>,
    viewport: (f32, f32),
    env: Env,
    live_wake: Waker,
) -> CoreSlot {
    let text = TextSystem::for_window(defaults.fonts, defaults.families);
    crate::app::runtime_init::seed_default_svg_fonts(defaults.fonts, defaults.families);
    let mut core = RuntimeCore::new(viewport, env, text);
    core.enable_motion_needs_cause();
    core.set_live_waker(live_wake);
    core.enable_view_reads();
    core.set_window_key(Some(opts.canvas_id));
    if let Some(cb) = opts.pointer_hook {
        core.set_window_pointer_hook(Some(crate::window::spec::options::wrap_send_window_pointer(cb)));
    }
    core.set_srgb_blend(defaults.srgb_blend);
    core.host.test_id_attribute = defaults.test_id_attribute.clone();
    core.set_subtree_capture_hosted(true);
    core.set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
    core.transparent = opts.transparent;
    core.set_preserve_host_focus(opts.preserve_host_focus);
    core.host.keep_awake = defaults.keep_awake;
    core.host.inhibit_shortcuts = defaults.inhibit_shortcuts;
    core.host.web_automation = defaults.web_automation;
    core.host.set_fit_height(opts.fit_content_height);
    core.set_panic_recovery_enabled(opts.recover_panics);
    core.set_panic_location_capture_enabled(opts.capture_panic_location);
    CoreSlot::new(core)
}

#[inline(never)]
pub(super) fn expect_core_ref(core: &CoreSlot) -> &RuntimeCore {
    core.as_ref().expect("shared island core is lent to a temporary Runtime<S>")
}

#[inline(never)]
pub(super) fn expect_core_mut(core: &mut CoreSlot) -> &mut RuntimeCore {
    core.as_mut().expect("shared island core is lent to a temporary Runtime<S>")
}

#[cold]
#[inline(never)]
pub(super) fn expect_hooks_lent() -> ! {
    panic!("shared island hooks are lent to a temporary Runtime<S>")
}

#[inline(never)]
pub(super) fn run_caught_if_enabled(
    core: &CoreSlot,
    run: &mut dyn FnMut(),
) -> (Option<Box<dyn Any + Send>>, Option<LocationScopeGuard>) {
    let (recover, capture_loc) = core
        .as_ref()
        .map_or((false, false), |c| (c.panic_recovery_enabled(), c.panic_location_capture_enabled()));
    if recover {
        let loc = LocationScopeGuard::enter(capture_loc);
        (catch_unwind_erased(run), Some(loc))
    } else {
        run();
        (None, None)
    }
}

#[inline(never)]
pub(super) fn run_with_driver(
    core: &mut RuntimeCore,
    driver: &mut dyn AppDriver,
    f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
) -> bool {
    let rebuilds_before = core.stats.rebuilds;
    f(core, driver);
    core.stats.rebuilds != rebuilds_before
}

#[inline(never)]
pub(super) fn run_in_quit_scope(scope: crate::quit::ScopedQuit, f: &mut dyn FnMut()) {
    crate::quit::with_scoped_quit(scope, f);
}

pub(super) trait IslandUpdateHost {
    fn view_driver(&self) -> &dyn ViewDriver;
    fn app_driver_mut(&mut self) -> &mut dyn AppDriver;
    fn invoke(&mut self, tx: &mut Tx) -> bool;
    fn redraw_key_unchanged(&self) -> Option<bool>;
}

const _: Option<&dyn IslandUpdateHost> = None;

#[derive(Clone, Copy)]
pub(super) enum UpdateKind {
    Queued,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Hook(&'static str),
    AlwaysChanged(&'static str),
}

pub(super) struct UpdateOutcome {
    pub(super) stale: bool,
    pub(super) extra_mutated: bool,
}

#[inline(never)]
pub(super) fn run_island_update(
    core: &mut RuntimeCore,
    host: &mut dyn IslandUpdateHost,
    kind: UpdateKind,
) -> UpdateOutcome {
    let (mut one, stall) = core.begin_update(host.view_driver());
    let loc = core
        .panic_recovery_enabled()
        .then(|| LocationScopeGuard::enter(core.panic_location_capture_enabled()));
    let mut changed = false;
    let payload = if loc.is_some() {
        catch_unwind_erased(&mut || {
            changed = host.invoke(&mut one);
        })
    } else {
        changed = host.invoke(&mut one);
        None
    };
    if let Some(payload) = payload {
        drop(one);
        let stall_name = match kind {
            UpdateKind::Queued => "an `update` closure",
            UpdateKind::Hook(name) | UpdateKind::AlwaysChanged(name) => name,
        };
        stall.end_named(stall_name);
        core.handle_caught_panic(host.app_driver_mut(), crate::PanicPhase::Update, payload);
        return UpdateOutcome { stale: true, extra_mutated: true };
    }
    match kind {
        UpdateKind::Queued => {
            let unchanged_for_primary = host
                .redraw_key_unchanged()
                .unwrap_or_else(|| core.view_reads_unchanged());
            let (primary_changed, suppressed) = if changed && !one.stays_local() && unchanged_for_primary {
                (false, true)
            } else {
                (changed, false)
            };
            let stale = core.finish_update(host.app_driver_mut(), stall, one, primary_changed, false).0;
            UpdateOutcome { stale, extra_mutated: suppressed }
        }
        UpdateKind::Hook(_) => {
            core.finish_update(host.app_driver_mut(), stall, one, changed, false);
            UpdateOutcome { stale: changed, extra_mutated: false }
        }
        UpdateKind::AlwaysChanged(_) => {
            core.finish_update(host.app_driver_mut(), stall, one, true, false);
            UpdateOutcome { stale: false, extra_mutated: false }
        }
    }
}
