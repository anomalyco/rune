//! Starting an OS drag from a window's or an overlay's pointer move.

use super::{DragImage, DragItem, DragOutStart};

/// Where a drag without its own image takes a picture of what it drags: the surface's last frame.
pub(crate) struct SnapshotSource<'a> {
    pub(crate) gpu: &'a crate::render::Gpu,
    pub(crate) renderer: &'a crate::render::Renderer,
    /// The drawable's physical size.
    pub(crate) size: (u32, u32),
    pub(crate) scale: f32,
}

/// Captures an element snapshot from `source` when `item` carries no custom image, then notifies
/// [`DragItem::on_image`] with whichever picture the drag will show.
pub(crate) fn capture_and_notify(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    let image = source.filter(|_| item.drag_image().is_none()).and_then(|s| {
        super::snapshot(s.gpu, s.renderer, s.size, s.scale, clear, rect)
    });
    item.image_shown(image.as_ref());
    image
}

/// Starts the OS drag `start` armed on `window`: pictures what it drags from `source` unless the
/// item brings its own image, and when the drag ends queues its outcome for the runtime
/// (`drag_end_sink`) and calls `wake` so the host runs it.
pub(crate) fn begin_from(
    window: &winit::window::Window,
    rt: &crate::runtime::RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: impl Fn() + Send + Sync + 'static,
) {
    let mut image = capture_and_notify(&start.item, rt.clear_color(), start.rect, source);
    if let Some(img) = image.as_mut() {
        img.align_snapshot_to_bounds(start.rect, start.bounds, start.press);
    }
    let (sink, path) = (rt.drag_end_sink(), start.path.clone());
    let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(wake);
    let wake_done = wake.clone();
    super::begin(window, start, image, wake, Box::new(move |outcome| {
        sink.borrow_mut().push((path, outcome));
        wake_done();
    }));
}
