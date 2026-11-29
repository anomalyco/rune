//! Starting an OS drag from a window's or an overlay's pointer move.

use super::DragOutStart;

/// Where a drag without its own image takes a picture of what it drags: the surface's last frame.
pub(crate) struct SnapshotSource<'a> {
    pub(crate) gpu: &'a crate::render::Gpu,
    pub(crate) renderer: &'a crate::render::Renderer,
    /// The drawable's physical size.
    pub(crate) size: (u32, u32),
    pub(crate) scale: f32,
}

/// Starts the OS drag `start` armed on `window`: pictures what it drags from `source` unless the
/// item brings its own image, and when the drag ends queues its outcome for the runtime
/// (`drag_end_sink`) and calls `wake` so the host runs it.
pub(crate) fn begin_from(
    window: &winit::window::Window,
    rt: &crate::runtime::RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: impl FnOnce() + 'static,
) {
    let image = source.filter(|_| start.item.drag_image().is_none()).and_then(|s| {
        super::snapshot(s.gpu, s.renderer, s.size, s.scale, rt.clear_color(), start.rect)
    });
    start.item.image_shown(image.as_ref());
    let (sink, path) = (rt.drag_end_sink(), start.path.clone());
    super::begin(window, start, image, Box::new(move |outcome| {
        sink.borrow_mut().push((path, outcome));
        wake();
    }));
}
