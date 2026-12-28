//! Pure-Rust web island startup validation, unsupported-mode rejection, and mounted canvas
//! registry (`IslandRegistry`).

use crate::App;
use crate::app::Shared;

use super::SHARED_ISLANDS_UNSUPPORTED_ERR;

/// Whether a web `App<S>` should run through `SharedWebApp<S>` so `App::web_island` and
/// `AppHandle::mount_web_island` share live state `S` across sibling canvases.
#[doc(hidden)] pub fn app_uses_shared_islands<S: 'static>(app: &App<S>) -> bool {
    app.compositor.is_none() && app.playground.is_none()
}

/// Human-readable reason an app running on `TypedWebApp<S>` cannot host shared-state islands.
#[doc(hidden)] pub fn unsupported_islands_reason<S: 'static>(app: &App<S>) -> &'static str {
    match (app.compositor.is_some(), app.playground.is_some()) {
        (true, true) => "custom compositor and playground",
        (true, false) => "custom compositor",
        (false, true) => "playground",
        (false, false) => "this app mode",
    }
}

/// Marks every pre-queued shared-state island handle on `app` (both `App::web_island` and
/// pre-startup `AppHandle::mount_web_island`) as failed with `err`.
#[doc(hidden)] pub fn fail_pending_web_islands<S: 'static>(app: &mut App<S>, err: &str) {
    for (_, handle) in &app.web_islands {
        handle.inner.fail(err);
    }
    for (_, handle) in app.shared.take_web_islands() {
        handle.inner.fail(err);
    }
    for (_, handle) in app.shared.take_shared_windows() {
        handle.mark_closed(Some(err.to_owned()));
    }
}

/// Validates that `app` can start on web, failing any pre-queued `IslandHandle`s when startup
/// rejects shared-state islands or unsupported window modes.
#[doc(hidden)] pub fn check_pending_web_app<S: 'static>(app: &mut App<S>) -> Result<(), String> {
    let unsupported_window_mode =
        !app.open || app.on_window.is_some() || app.on_window_released.is_some();
    let shared_islands_unsupported =
        (!app.web_islands.is_empty() || app.shared.has_web_islands())
            && !app_uses_shared_islands(app);
    let res: Result<(), String> = if unsupported_window_mode {
        Err("web does not support windowless apps or native window hooks".into())
    } else if shared_islands_unsupported {
        Err(SHARED_ISLANDS_UNSUPPORTED_ERR.into())
    } else {
        Ok(())
    };
    if let Err(err) = &res {
        fail_pending_web_islands(app, err);
    }
    res
}

/// Drains dynamically queued `WebIsland<S>` requests on an app whose mode (`custom compositor`
/// or `playground`) cannot host shared-state islands, marks each handle failed, and invokes
/// `report(canvas_id, message)` so the host surfaces the error loudly.
#[doc(hidden)] pub fn reject_queued_web_islands<S: 'static>(
    shared: &Shared<S>,
    reason: &str,
    mut report: impl FnMut(&str, &str),
) -> usize {
    let queued = shared.take_web_islands();
    let count = queued.len();
    for (island, handle) in queued {
        let display_id = island.canvas_id().to_owned();
        let msg = format!(
            "cannot mount web island #{display_id}: web shared-state islands do not support {reason}",
        );
        handle.inner.fail(msg.clone());
        report(&display_id, &msg);
    }
    count
}

/// Pure-Rust registry tracking mounted web canvas IDs, duplicate-canvas rejection, and whether
/// the shared browser event loop still has any live canvas keeping it alive.
#[derive(Default)]
#[doc(hidden)] pub struct IslandRegistry {
    primary_canvas: Option<String>,
    primary_alive: bool,
    primary_inline: bool,
    islands: Vec<(u64, String)>,
}

impl IslandRegistry {
    #[doc(hidden)] pub fn new(primary_canvas: Option<String>, primary_alive: bool, primary_inline: bool) -> Self {
        Self {
            primary_canvas,
            primary_alive,
            primary_inline,
            islands: Vec::new(),
        }
    }

    /// Validates that `canvas_id` is non-empty and not already claimed by any live island.
    #[doc(hidden)] pub fn validate_canvas_id(canvas_id: &str) -> Result<(), String> {
        if canvas_id.trim().is_empty() {
            return Err("web island canvas_id must not be empty".into());
        }
        Ok(())
    }

    #[doc(hidden)] pub fn has_canvas(&self, canvas_id: &str) -> bool {
        (self.primary_alive && self.primary_canvas.as_deref() == Some(canvas_id))
            || self.islands.iter().any(|(_, id)| id == canvas_id)
    }

    /// Registers a new island on `canvas_id`, rejecting blank or duplicate IDs.
    #[doc(hidden)] pub fn register(&mut self, island_id: u64, canvas_id: &str) -> Result<(), String> {
        Self::validate_canvas_id(canvas_id)?;
        if self.has_canvas(canvas_id) {
            return Err(already_mounted(canvas_id));
        }
        self.islands.push((island_id, canvas_id.to_owned()));
        Ok(())
    }

    /// Unregisters an island on unmount, freeing its `canvas_id` for future remounts.
    #[doc(hidden)] pub fn unregister(&mut self, island_id: u64) -> bool {
        let before = self.islands.len();
        self.islands.retain(|(id, _)| *id != island_id);
        self.islands.len() != before
    }

    /// Marks the primary canvas retired (for example when its `AppHandle::quit` runs while
    /// independent sibling islands remain mounted).
    #[doc(hidden)] pub fn retire_primary(&mut self) {
        self.primary_alive = false;
        self.primary_canvas = None;
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn primary_alive(&self) -> bool {
        self.primary_alive
    }

    /// Returns `true` once neither the primary canvas nor any island remains mounted.
    #[doc(hidden)] pub fn should_exit_loop(&self) -> bool {
        !self.primary_alive && self.islands.is_empty()
    }

    /// Decides whether an incoming `App::try_run()` call can attach as an inline island on the
    /// currently running event loop instead of returning `BUSY`.
    #[doc(hidden)] pub fn can_attach_inline_app(
        &self,
        canvas_id: Option<&str>,
        embedded: bool,
        document: bool,
    ) -> Result<bool, String> {
        if !embedded || document {
            return Ok(false);
        }
        if self.primary_alive && !self.primary_inline {
            return Ok(false);
        }
        let Some(id) = canvas_id else {
            return Ok(false);
        };
        Self::validate_canvas_id(id)?;
        if self.has_canvas(id) {
            return Err(already_mounted(id));
        }
        Ok(true)
    }
}

/// Whether closing a web island should mark its `SharedCore` invisible (`set_visible(false)`).
///
/// A shared-state `WebIsland<S>` (or a sub-island spawned by an independent island) shares its
/// owner's `Arc<SharedCore>`, so unmounting one sibling must leave `SharedCore` visible while the
/// owning primary canvas or any other mounted slot sharing that `SharedCore` remains alive.
#[doc(hidden)] pub const fn should_mark_shared_invisible_on_close(
    other_slots_sharing_core: bool,
    shares_primary_core: bool,
    primary_alive: bool,
) -> bool {
    !other_slots_sharing_core && !(shares_primary_core && primary_alive)
}

/// The duplicate-canvas rejection, outlined so `register` and `can_attach_inline_app` keep
/// their formatting machinery off the success path.
#[cold]
#[inline(never)]
fn already_mounted(canvas_id: &str) -> String {
    format!("canvas #{canvas_id} is already mounted by a Rune island")
}
