//! Type-erased `SharedWindowSpec<S>` popup metadata and conversion for `platform::web`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::app::{IslandHandle, OnWindow, Shared, SharedCore};
use crate::runtime::shared_state::SplitRuntime;
use crate::{SharedWindowSpec, WindowHandle};

use super::super::islands::{
    SharedIslandRuntime, downcast_shared_window_requests, shared_window_initial_position,
    shared_window_initial_size,
};
use super::{QueuedWebIsland, RawStartFn, SharedWebApp};

/// Type-erased metadata for a `SharedWindowSpec<S>` hosted in a real `window.open` browser popup.
#[doc(hidden)]
pub struct QueuedWebPopup {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub position: Option<(f64, f64)>,
    #[doc(hidden)] pub centered: bool,
    #[doc(hidden)] pub resizable: bool,
    #[doc(hidden)] pub open_inactive: bool,
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[doc(hidden)] pub rest_after: Option<std::time::Duration>,
    #[doc(hidden)] pub handle: WindowHandle,
    #[doc(hidden)] pub on_created: Option<Box<dyn FnOnce(WindowHandle) + Send>>,
    #[doc(hidden)] pub on_open_failed: Option<Box<dyn FnOnce(&str)>>,
    #[doc(hidden)] pub on_close_before_start: Option<Box<dyn FnOnce()>>,
}

impl QueuedWebPopup {
    /// Marks the caller's `WindowHandle` closed with `reason` and schedules `on_open_failed` (if
    /// registered) on the owning app's update queue.
    #[doc(hidden)]
    pub fn fail(mut self, reason: &str) {
        self.handle.mark_closed(Some(reason.to_owned()));
        if let Some(cb) = self.on_open_failed.take() {
            cb(reason);
        }
    }
}

/// Converts a `SharedWindowSpec<S>` into a [`QueuedWebIsland`] carrying `popup: Some(...)`.
pub(super) fn queued_from_shared_window<S: 'static>(
    parent: &SharedIslandRuntime<S>,
    mut spec: SharedWindowSpec<S>,
    handle: WindowHandle,
    shared_core: Arc<SharedCore>,
) -> QueuedWebIsland {
    let (state, defaults) = parent.sibling_blueprint();
    let shared_typed = parent.shared_handle();
    let key = spec.key.clone();
    let title = spec.title.clone();
    let size = shared_window_initial_size(&spec);
    let position = shared_window_initial_position(&spec);
    let centered = spec.placement.centered && position.is_none();
    let resizable = spec.options.resizable;
    let open_inactive = spec.open_inactive;
    let ambient_period = spec.ambient_period.flatten();
    let unfocused_period = spec.unfocused_period.flatten();
    let rest_after = spec.options.rest_after_override().or(spec.rest_after);
    let srgb_blend = spec.srgb_blend.unwrap_or(defaults.srgb_blend);
    let inhibit_shortcuts = spec.inhibit_shortcuts;
    let whole_frames = spec.options.is_whole_frames() || defaults.whole_frames;
    let transparent = spec.options.transparent;
    let fit_height = spec.fit_content_height;
    let prewarm_shaders = spec.prewarm_shaders.take().unwrap_or_default();
    let on_created = spec.on_created.take();
    let on_ready = spec.on_ready.take().map(|f| f as OnWindow);
    let on_frame_encoded = spec.on_frame_encoded.take().map(|mut f| {
        Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded
    });
    let on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>> =
        spec.on_frame_drawn.take().map(|f| f as crate::frame::encoded::OnFrameDrawn<S>);
    let on_open_failed = spec.on_open_failed.zip(shared_typed.clone()).map(|(hook, shared)| {
        Box::new(move |reason: &str| {
            let reason = reason.to_owned();
            shared.queue_update(Box::new(move |state: &mut S, tx| {
                hook(state, &reason, tx);
                true
            }));
            shared.core.wake();
        }) as Box<dyn FnOnce(&str)>
    });
    let on_close_before_start = spec.on_close.zip(shared_typed.clone()).map(|(hook, shared)| {
        Box::new(move || {
            shared.queue_update(Box::new(move |state: &mut S, tx| {
                hook(state, tx);
                true
            }));
            shared.core.wake();
        }) as Box<dyn FnOnce()>
    });
    let island_handle = IslandHandle::new(key.clone());
    let id = island_handle.inner.id();
    let spec_fonts = defaults.fonts;
    let prewarm_effects = defaults.prewarm_effects;
    let keep_awake = defaults.keep_awake;
    let web_idle_surface_reconfigure = defaults.web_idle_surface_reconfigure;
    let cpu_first = defaults.cpu_first;
    let shared_for_app = shared_core.clone();
    let start: RawStartFn = Box::new(move |_fonts, viewport, env, wake, live_wake| {
        let (sibling, observability) = SharedIslandRuntime::start_shared_window(
            state, defaults, &mut spec, viewport, env, live_wake,
        );
        let app = Box::new(SharedWebApp {
            rt: sibling.with_shared(shared_typed),
            shared_core: shared_for_app,
            initial_shared: Vec::new(),
            on_frame_drawn,
        });
        let mut started = super::core::finish_sibling_start(app, spec_fonts, observability, wake);
        started.prewarm_shaders = prewarm_shaders;
        started
    });
    QueuedWebIsland {
        id,
        canvas_id: key.clone(),
        size,
        fit_height,
        transparent,
        srgb_blend,
        prewarm_effects,
        click_through_empty: false,
        preserve_host_focus: false,
        keep_awake,
        inhibit_shortcuts,
        web_idle_surface_reconfigure,
        whole_frames,
        cpu_first,
        on_ready,
        on_frame_encoded,
        shared: shared_core,
        control: island_handle.inner,
        popup: Some(QueuedWebPopup {
            key,
            title,
            position,
            centered,
            resizable,
            open_inactive,
            ambient_period,
            unfocused_period,
            rest_after,
            handle,
            on_created,
            on_open_failed,
            on_close_before_start,
        }),
        start,
    }
}

/// Rejects queued `SharedWindowSpec<S>` requests on a `TypedWebApp<S>` whose mode (custom
/// compositor or playground) cannot host shared-state windows.
pub(super) fn reject_queued_shared_windows<S: 'static>(
    rt: &mut SplitRuntime<S>,
    shared: &Shared<S>,
    reason: &str,
) {
    let mut queued = shared.take_shared_windows();
    if !rt.core().host.pending_shared_windows.is_empty() {
        let raw = std::mem::take(&mut rt.core_mut().host.pending_shared_windows);
        downcast_shared_window_requests(raw, &mut queued);
    }
    for (spec, handle) in queued {
        let msg = format!(
            "cannot open shared window {:?}: web shared-state windows do not support {reason}",
            spec.key
        );
        handle.mark_closed(Some(msg.clone()));
        if let Some(hook) = spec.on_open_failed {
            rt.update(|state, tx| hook(state, &msg, tx));
        }
    }
}
