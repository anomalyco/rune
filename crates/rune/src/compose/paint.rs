//! Frame UI preparation and default draw helpers built on [`crate::Runtime::paint_buffers_mut`].

use super::Frame;
use crate::render::Instance;

impl<S: 'static> Frame<'_, S> {
    /// Syncs [`Self::fade_stops`] and uploads this frame's laid-out UI instances and glyph atlas
    /// into [`Self::ui`] via [`Renderer::prepare`](crate::render::Renderer::prepare).
    ///
    /// Use this before [`Renderer::draw`](crate::render::Renderer::draw),
    /// [`Renderer::draw_with`](crate::render::Renderer::draw_with), or
    /// [`Renderer::draw_with_backdrop`](crate::render::Renderer::draw_with_backdrop) in custom
    /// [`Compositor::render`](crate::Compositor::render) implementations instead of splitting
    /// `&mut f.rt.text.atlas` and `&f.rt.instances` directly.
    ///
    /// Unlike [`Self::draw_ui`], this does not sync element shaders, layer masks, or layer motion
    /// blurs, does not run the default-pass `Renderer::prepare_ui` path, and does not encode a
    /// render pass; call [`Self::draw_ui`] when you want Rune's full default pass.
    ///
    /// When you also need simultaneous access to `f.rt.state`, `marks`, `surfaces`, or `images`
    /// alongside `f.ui` or `f.encoder`, call
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut) or
    /// [`Runtime::split_state_and_paint_mut`](crate::Runtime::split_state_and_paint_mut) on `f.rt`
    /// directly so only `f.rt` is borrowed.
    #[inline]
    pub fn prepare_ui(&mut self) {
        self.ui.set_fade_stops(self.rt.fade_stops());
        let paint = self.rt.paint_buffers_mut();
        self.ui.prepare(
            self.device,
            self.queue,
            paint.atlas,
            paint.instances,
            self.size,
        );
    }

    /// Uploads custom instance `lists` back to back into [`Self::ui`] via
    /// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists), syncing
    /// [`Self::fade_stops`] and borrowing [`Self::rt`]'s glyph atlas through
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut).
    #[inline]
    pub fn prepare_ui_lists(&mut self, lists: &[&[Instance]]) -> Vec<std::ops::Range<u32>> {
        self.ui.set_fade_stops(self.rt.fade_stops());
        let paint = self.rt.paint_buffers_mut();
        self.ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size)
    }

    /// The default frame: every instance into the target, cleared to the window colour.
    pub fn draw_ui(&mut self) {
        let clear = self.rt.clear_color();
        if self.ui.try_consume_staged_pose(
            self.device,
            self.queue,
            self.encoder,
            self.target,
            self.rt.core_mut(),
            self.size,
            clear,
        ) {
            return;
        }
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_element_shaders(self.rt.element_shaders());
        self.ui.set_layer_masks(self.rt.layer_masks());
        self.ui.set_layer_motion_blurs(self.rt.layer_motion_blurs());
        let paint = self.rt.paint_buffers_mut();
        self.ui.prepare_ui(
            self.device,
            self.queue,
            paint.atlas,
            paint.instances,
            self.size,
        );
        self.ui.draw(self.encoder, self.target, clear);
    }
}
