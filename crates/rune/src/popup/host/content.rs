//! Retained per-popup `El` subtree runner backed by a lightweight [`Runtime`].

use std::cell::RefCell;

use crate::runtime::RuntimeCore;
use crate::{Cx, El, Env, Runtime, el};

use super::super::placement::sanitize_scale_factor;
use super::super::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupOutcome, PopupSpec};
use super::PopupHost;

/// Retained popup view builder receiving the configured rectangle (in immediate-parent logical
/// points) and active HiDPI scale factor.
pub(super) type PopupBuilder = Box<dyn FnMut(PopupAnchorRect, f32) -> El>;

/// Explicit dirty state for a popup's retained `El` subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContentDirty {
    Clean,
    Dirty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticMount {
    Unmounted,
    Mounted,
}

enum ContentSource {
    Empty,
    Static {
        pending: RefCell<Option<El>>,
        mounted: RefCell<StaticMount>,
    },
    Builder(RefCell<PopupBuilder>),
}

struct PopupViewState {
    rect: PopupAnchorRect,
    scale_factor: f32,
    source: ContentSource,
}

fn render_popup_view(state: &PopupViewState, _: &mut Cx<PopupViewState>) -> El {
    match &state.source {
        ContentSource::Empty => el().w_full().h_full(),
        ContentSource::Static { pending, mounted } => {
            if let Some(tree) = pending.borrow_mut().take() {
                *mounted.borrow_mut() = StaticMount::Mounted;
                tree
            } else {
                el().w_full().h_full()
            }
        }
        ContentSource::Builder(builder) => (builder.borrow_mut())(state.rect, state.scale_factor),
    }
}

/// Per-popup retained [`Runtime`] preserving layout nodes, glyph atlas entries, and decoded image
/// caches across resizes and repaints without exposing raw OS handles.
pub(super) struct PopupContent {
    rt: Runtime<PopupViewState>,
    last_rect: Option<PopupAnchorRect>,
    last_scale: f32,
    last_dark: bool,
    last_srgb: bool,
    dirty: ContentDirty,
}

impl PopupContent {
    pub(super) fn new(
        initial_size: (f32, f32),
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
    ) -> Self {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (initial_size.0.max(1.0), initial_size.1.max(1.0));
        let state = PopupViewState {
            rect: PopupAnchorRect::new(0.0, 0.0, size.0, size.1),
            scale_factor: scale,
            source: ContentSource::Empty,
        };
        // Inherit the active app/thread fonts, families, and emoji preference without calling
        // `measure::note_fonts*` so opening a popup never overwrites custom fonts or bumps
        // `font_epoch()`.
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut text = crate::text::TextSystem::for_child_surface();
        #[cfg(test)]
        text.set_respect_user_font_smoothing(false);
        let mut rt = Runtime::with_text(
            state,
            render_popup_view,
            size,
            Env::new(system_dark, scale),
            text,
        );
        rt.set_srgb_blend(srgb_blend);
        rt.set_renderer_kind(crate::RendererKind::Gpu);
        rt.core_mut().transparent = true;
        Self {
            rt,
            last_rect: None,
            last_scale: scale,
            last_dark: system_dark,
            last_srgb: srgb_blend,
            dirty: ContentDirty::Dirty,
        }
    }

    pub(super) fn set_static(&mut self, tree: El) {
        self.rt.update(move |s, _| {
            s.source = ContentSource::Static {
                pending: RefCell::new(Some(tree)),
                mounted: RefCell::new(StaticMount::Unmounted),
            };
        });
        self.dirty = ContentDirty::Dirty;
    }

    pub(super) fn set_builder(&mut self, builder: PopupBuilder) {
        self.rt.update(move |s, _| {
            s.source = ContentSource::Builder(RefCell::new(builder));
        });
        self.dirty = ContentDirty::Dirty;
    }

    fn is_mounted_static(&self) -> bool {
        matches!(
            &self.rt.state.source,
            ContentSource::Static { pending, mounted }
                if pending.borrow().is_none() && *mounted.borrow() == StaticMount::Mounted
        )
    }

    pub(super) fn mark_dirty(&mut self) {
        if matches!(self.rt.state.source, ContentSource::Builder(_)) {
            self.rt.invalidate();
        }
        self.dirty = ContentDirty::Dirty;
    }

    /// Re-queues presentation after a transient `PresentOutcome::Deferred` miss without forcing
    /// an unnecessary view invalidation.
    pub(super) fn mark_deferred_dirty(&mut self) {
        self.dirty = ContentDirty::Dirty;
    }

    /// Immediately updates `env.system_dark` on the popup's retained runtime (preserving a
    /// mounted one-shot static `El` without tripping `commit.dirty`) and marks it dirty.
    pub(super) fn sync_system_dark(&mut self, dark: bool) {
        let mounted_static = self.is_mounted_static();
        self.rt.set_system_dark(dark);
        if mounted_static {
            self.rt.core_mut().commit.dirty = false;
        }
        self.last_dark = dark;
        self.dirty = ContentDirty::Dirty;
    }

    /// Immediately updates `srgb_blend` on the popup's retained runtime (preserving a mounted
    /// one-shot static `El` without leaving `commit.dirty` stuck `true`) and marks it dirty.
    pub(super) fn sync_srgb_blend(&mut self, enabled: bool) {
        let mounted_static = self.is_mounted_static();
        self.rt.set_srgb_blend(enabled);
        if mounted_static {
            self.rt.core_mut().commit.dirty = false;
        }
        self.last_srgb = enabled;
        self.dirty = ContentDirty::Dirty;
    }

    pub(super) const fn is_dirty(&self) -> bool {
        matches!(self.dirty, ContentDirty::Dirty)
    }

    /// Runs the retained layout and paint pass when dirty or when `rect`, `scale_factor`, theme,
    /// or blend mode changed. Invoked strictly outside any Wayland controller `RefCell` borrow.
    pub(super) fn prepare(
        &mut self,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
    ) {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (rect.width().max(1.0), rect.height().max(1.0));
        let rect_changed = self.last_rect != Some(rect);
        let scale_changed = (self.last_scale - scale).abs() > f32::EPSILON;
        let dark_changed = self.last_dark != system_dark;
        let srgb_changed = self.last_srgb != srgb_blend;

        let is_mounted_static = self.is_mounted_static();
        let is_builder = matches!(self.rt.state.source, ContentSource::Builder(_));

        if srgb_changed {
            self.rt.set_srgb_blend(srgb_blend);
            if is_mounted_static {
                self.rt.core_mut().commit.dirty = false;
            }
            self.last_srgb = srgb_blend;
        }
        if dark_changed {
            self.rt.set_system_dark(system_dark);
            if is_mounted_static {
                self.rt.core_mut().commit.dirty = false;
            }
            self.last_dark = system_dark;
        }

        self.rt.set_viewport(size, scale);

        let needs_frame =
            self.is_dirty() || rect_changed || scale_changed || dark_changed || srgb_changed;
        if is_builder && needs_frame {
            self.rt.update(move |s, _| {
                s.rect = rect;
                s.scale_factor = scale;
            });
            let _ = self.rt.frame(0.0);
        } else if is_mounted_static {
            // A one-shot static `El` has already been moved into the retained tree. Clear any
            // `commit.dirty` bit set by `set_srgb_blend`, `set_system_dark`, or renderer
            // format rebuilds so `frame(0.0)` never re-runs `render_popup_view` (which would
            // overwrite it with an empty element) while still running relayout and repaint.
            self.rt.core_mut().commit.dirty = false;
            if (rect_changed || scale_changed || srgb_changed || dark_changed || self.is_dirty())
                && !self.rt.needs_commit()
            {
                let _ = self.rt.frame(0.0);
            }
        } else if needs_frame {
            let _ = self.rt.frame(0.0);
        }

        self.last_rect = Some(rect);
        self.last_scale = scale;
        self.dirty = ContentDirty::Clean;
    }

    pub(super) fn core_mut(&mut self) -> &mut RuntimeCore {
        self.rt.core_mut()
    }
}

impl PopupHost {
    /// Updates the dark/light system appearance forwarded to popup [`Env`](crate::Env) instances
    /// (defaults to `true`, matching [`Env::default`]; call this to match a light parent window).
    /// Immediately updates `env.system_dark` on live popup runtimes and queues a repaint for the
    /// next [`Self::poll_events`] or [`Self::render_popup`].
    pub fn set_system_dark(&mut self, dark: bool) {
        if self.system_dark == dark {
            return;
        }
        self.system_dark = dark;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.sync_system_dark(dark);
            }
        }
    }

    /// Updates whether popup surfaces blend in gamma-encoded sRGB space (defaults to `true`,
    /// matching Rune's default `App` windows; call with `false` for linear-light parent windows).
    /// Immediately updates `srgb_blend` on live popup runtimes without blocking resize relayout of
    /// static content.
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        if self.srgb_blend == enabled {
            return;
        }
        self.srgb_blend = enabled;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.sync_srgb_blend(enabled);
            }
        }
    }

    /// Opens an anchored popup described by `spec` and attaches a retained `El` view builder
    /// invoked with `(configured_rect, scale_factor)` on configure, resize, rescale, and redraw.
    ///
    /// **Handler state note:** Popup subtrees run inside an internal per-popup runtime backed by
    /// private `PopupViewState`, not the parent window's `AppState`. Do not attach app-state-typed
    /// handlers (such as `on_press(|s: &mut AppState| ...)` or `on_layout`) expecting the parent
    /// app's state type; route popup pointer clicks via `PopupNotification::PointerButtonOnPopup`.
    pub fn open_with(
        &mut self,
        spec: &PopupSpec,
        builder: impl FnMut(PopupAnchorRect, f32) -> El + 'static,
    ) -> PopupOutcome {
        let outcome = self.open(spec);
        if let PopupOutcome::Native(handle) = outcome {
            let _ = self.set_content_builder(handle.id(), builder);
        }
        outcome
    }

    /// Replaces the retained [`El`] subtree rendered into `id`'s native popup surface and marks it
    /// dirty for presentation on the next configure, [`Self::poll_events`], or
    /// [`Self::render_popup`]. Prefer [`Self::open_with`] / [`Self::set_content_builder`] when the
    /// popup adapts to live resizes or theme changes. Returns `false` if `id` is not open.
    ///
    /// **Handler state note:** Popup subtrees run inside an internal per-popup runtime backed by
    /// private `PopupViewState`, not the parent window's `AppState`. Do not attach app-state-typed
    /// `on_press` or `on_layout` handlers expecting the parent app's state type.
    pub fn set_content(&mut self, id: PopupId, content: El) -> bool {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let default_scale = self.scale_factor;
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return false;
        };
        let scale = entry.state.scale_factor().unwrap_or(default_scale);
        let size = entry
            .state
            .rect()
            .map_or(entry.initial_size, |r| (r.width(), r.height()));
        let slot = entry
            .content
            .get_or_insert_with(|| Box::new(PopupContent::new(size, scale, dark, srgb)));
        slot.set_static(content);
        true
    }

    /// Installs or replaces a retained [`El`] view builder for `id` and marks it dirty. Returns
    /// `false` if `id` is not open. Popup subtrees run against internal `PopupViewState`, not
    /// the parent window's `AppState` (see [`Self::open_with`]).
    pub fn set_content_builder(
        &mut self,
        id: PopupId,
        builder: impl FnMut(PopupAnchorRect, f32) -> El + 'static,
    ) -> bool {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let default_scale = self.scale_factor;
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return false;
        };
        let scale = entry.state.scale_factor().unwrap_or(default_scale);
        let size = entry
            .state
            .rect()
            .map_or(entry.initial_size, |r| (r.width(), r.height()));
        let slot = entry
            .content
            .get_or_insert_with(|| Box::new(PopupContent::new(size, scale, dark, srgb)));
        slot.set_builder(Box::new(builder));
        true
    }

    /// Marks `id`'s retained content dirty so the next [`Self::poll_events`] or
    /// [`Self::render_popup`] re-evaluates its builder and commits a fresh buffer. Returns `false`
    /// if `id` is not open.
    pub fn request_redraw(&mut self, id: PopupId) -> bool {
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return false;
        };
        if let Some(content) = entry.content.as_deref_mut() {
            content.mark_dirty();
        }
        true
    }

    /// Synchronously renders and commits a fresh buffer for an already-mapped popup `id`.
    /// On surface failure, tears down `id` cleanly (dropping its GPU surface first) and emits
    /// [`PopupNotification::FallbackRequired`] + [`PopupNotification::Dismissed`].
    pub fn render_popup(&mut self, id: PopupId) -> Result<(), PopupFallbackReason> {
        let Some((rect, scale)) = self.entries.get(&id).and_then(|e| {
            e.state.is_mapped().then(|| {
                let rect = e.state.rect()?;
                Some((rect, e.state.scale_factor().unwrap_or(self.scale_factor)))
            })?
        }) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        match self.present_mapped_surface(id, rect, scale) {
            Ok(super::PresentOutcome::Presented | super::PresentOutcome::Deferred) => Ok(()),
            Err(reason) => {
                self.fail_popup_surface(id, reason);
                Err(reason)
            }
        }
    }
}
