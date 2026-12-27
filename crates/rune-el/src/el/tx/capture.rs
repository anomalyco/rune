//! Isolated element-subtree pixel capture requests on [`Tx`].

use std::cell::Cell;
use std::rc::Rc;

use crate::Tx;

/// Default maximum raw straight-alpha RGBA8 byte budget for a single subtree capture (256 MiB).
pub const DEFAULT_SUBTREE_CAPTURE_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Configuration for [`Tx::capture_subtree_with`] and [`Tx::capture_subtree_with_erased`].
///
/// Start from [`Self::new`] or [`Default::default`] and chain optional builder setters:
/// - [`Self::scale`]: render at a caller-chosen device-pixel-per-view-point density instead of the
///   window's physical scale (for example `2.0` or `300.0 / 72.0`), switching subpixel RGB font
///   smoothing to its grayscale twin.
/// - [`Self::rect`]: capture a slice `[x, y, width, height]` in element-local points (clamped to
///   the element's bounds; `Err` if empty) so long documents can be captured page-by-page.
/// - [`Self::max_bytes`]: cap the output RGBA8 buffer (`width * height * 4`), defaulting to
///   [`DEFAULT_SUBTREE_CAPTURE_MAX_BYTES`] (`256 MiB`) and strictly bounded by that ceiling so
///   oversized exports return an error instead of exhausting memory.
///
/// When the target width or height in device pixels exceeds the GPU's maximum 2D texture dimension
/// while staying within `max_bytes`, GPU hosts automatically render the capture in tiles and
/// stitch the rows into one [`Pixels`](crate::Pixels) result.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct SubtreeCaptureOptions {
    /// Target scale in device pixels per view point, or `None` to use the window's scale.
    pub scale: Option<f32>,
    /// Optional crop rectangle `[x, y, width, height]` in element-local points from the keyed
    /// element's top-left corner, clamped to the element's bounds.
    pub rect: Option<[f32; 4]>,
    /// Maximum raw RGBA8 byte budget (`width * height * 4`) for the captured image (capped at
    /// [`DEFAULT_SUBTREE_CAPTURE_MAX_BYTES`]).
    pub max_bytes: u64,
}

impl SubtreeCaptureOptions {
    /// Default maximum raw RGBA8 byte budget (`256 MiB`).
    pub const DEFAULT_MAX_BYTES: u64 = DEFAULT_SUBTREE_CAPTURE_MAX_BYTES;

    /// Creates default subtree capture options (`scale = None`, `rect = None`,
    /// `max_bytes = 256 MiB`).
    #[inline]
    pub const fn new() -> Self {
        Self {
            scale: None,
            rect: None,
            max_bytes: DEFAULT_SUBTREE_CAPTURE_MAX_BYTES,
        }
    }

    /// Sets the target capture density in device pixels per view point (must be finite and
    /// positive; otherwise the capture callback receives `Err`).
    #[inline]
    pub const fn scale(mut self, scale: f32) -> Self {
        self.scale = Some(scale);
        self
    }

    /// Restricts the capture to `[x, y, width, height]` in element-local points from the keyed
    /// element's top-left corner (finite, positive size; clamped to bounds, `Err` if empty).
    #[inline]
    pub const fn rect(mut self, rect: [f32; 4]) -> Self {
        self.rect = Some(rect);
        self
    }

    /// Sets the maximum raw RGBA8 byte budget (`width * height * 4`) for the capture output.
    ///
    /// Values above [`DEFAULT_SUBTREE_CAPTURE_MAX_BYTES`] (`256 MiB`) are clamped to that ceiling.
    #[inline]
    pub const fn max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }
}

impl Default for SubtreeCaptureOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

#[doc(hidden)] pub type SubtreeCaptureFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<crate::Pixels, String>, &mut Tx)>;

/// Target of a queued [`SubtreeCaptureRequest`]: either a mounted element key or a detached
/// [`El`](crate::El) tree laid out at an explicit logical size.
#[doc(hidden)] pub enum SubtreeCaptureTarget {
    Key(String),
    Detached {
        root: Box<crate::El>,
        size: (f32, f32),
    },
}

/// A [`Tx::capture_subtree`], [`Tx::capture_subtree_with`], or [`Tx::capture_el`] request. `Tx`
/// is `Clone`; clones share the payload slot and the runtime takes it once when latching.
#[derive(Clone)]
#[doc(hidden)] pub struct SubtreeCaptureRequest {
    key: String,
    options: Option<SubtreeCaptureOptions>,
    payload: Rc<Cell<Option<(SubtreeCaptureTarget, SubtreeCaptureFn)>>>,
}

impl SubtreeCaptureRequest {
    #[doc(hidden)] pub fn take(self) -> Option<(SubtreeCaptureTarget, Option<SubtreeCaptureOptions>, SubtreeCaptureFn)> {
        self.payload.take().map(|(target, cb)| (target, self.options, cb))
    }
}

impl std::fmt::Debug for SubtreeCaptureRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtreeCaptureRequest")
            .field("key", &self.key)
            .field("options", &self.options)
            .finish()
    }
}

impl Tx {
    /// Captures the isolated element subtree named `key` from the next painted frame into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at the window's physical scale.
    ///
    /// Only the element named `key` and its descendants are rendered, translated so the
    /// element's top-left sits at `(0, 0)` over a transparent background. Surrounding siblings,
    /// ancestor backgrounds, ancestor clips, and overlapping overlays outside the subtree are
    /// excluded.
    ///
    /// `on_result` runs on a subsequent frame with `Ok(pixels)` once capture finishes
    /// (asynchronously on GPU hosts without blocking the frame loop), or `Err(message)` when
    /// `key` is not mounted, has zero size, or cannot be captured.
    ///
    /// For a caller-chosen scale, element-local `rect` slicing, byte cap, or automatic tiling
    /// across GPU max texture dimensions, use [`Self::capture_subtree_with`].
    ///
    /// ```
    /// # use rune::{Pixels, Tx};
    /// # struct App { snapshot: Option<Pixels> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_subtree("card", |s: &mut App, result, _| {
    ///     if let Ok(pixels) = result {
    ///         s.snapshot = Some(pixels);
    ///     }
    /// });
    /// # }
    /// ```
    pub fn capture_subtree<S: 'static>(
        &mut self,
        key: impl Into<String>,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.push_subtree_capture::<S>(key, None, on_result);
    }

    /// Captures the isolated element subtree named `key` from the next painted frame into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) configured by `options` (explicit `scale`,
    /// element-local `rect` slice, checked `max_bytes` cap, and automatic GPU band-tiling when
    /// physical width or height exceeds the GPU's maximum 2D texture dimension).
    ///
    /// Preserves all subtree isolation and [`El::secure`](crate::El::secure) masking invariants of
    /// [`Self::capture_subtree`]. When `options.scale` is set, subpixel RGB font smoothing switches
    /// to its grayscale twin for the capture without altering the live frame.
    ///
    /// ```
    /// # use rune::{Pixels, SubtreeCaptureOptions, Tx};
    /// # struct App { page: Option<Pixels> }
    /// # fn _capture(tx: &mut Tx) {
    /// let opts = SubtreeCaptureOptions::new()
    ///     .scale(2.0)
    ///     .rect([0.0, 0.0, 612.0, 792.0]);
    /// tx.capture_subtree_with("document", opts, |s: &mut App, result, _| {
    ///     if let Ok(pixels) = result {
    ///         s.page = Some(pixels);
    ///     }
    /// });
    /// # }
    /// ```
    pub fn capture_subtree_with<S: 'static>(
        &mut self,
        key: impl Into<String>,
        options: SubtreeCaptureOptions,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.push_subtree_capture::<S>(key, Some(options), on_result);
    }

    /// [`Self::capture_subtree`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can capture element subtrees
    /// without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn capture_subtree_erased(
        &mut self,
        key: impl Into<String>,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.push_subtree_capture_erased(key, None, on_result);
    }

    /// [`Self::capture_subtree_with`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can capture element subtrees
    /// with [`SubtreeCaptureOptions`] without naming `S`.
    pub fn capture_subtree_with_erased(
        &mut self,
        key: impl Into<String>,
        options: SubtreeCaptureOptions,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.push_subtree_capture_erased(key, Some(options), on_result);
    }

    /// Renders a detached [`El`](crate::El) tree offscreen at logical `size` (`(width, height)` in
    /// view points) and `scale` (device pixels per point) over a transparent background (alpha 0),
    /// delivering straight-alpha sRGB RGBA8 [`Pixels`](crate::Pixels) to `on_result` on a
    /// subsequent frame.
    ///
    /// Reuses the running window's GPU device (with automatic tiling when the target exceeds the
    /// GPU's maximum 2D texture dimension), registered fonts, `Env::system_dark`, and sRGB/linear
    /// blend mode without mounting `root` in the window or opening a second GPU device. On
    /// CPU-first, headless, and web CPU-canvas hosts it renders through Rune's CPU painter.
    /// Subpixel RGB font smoothing switches to its grayscale twin so text composites cleanly over
    /// transparent backgrounds.
    ///
    /// Returns `Err` when `size` or `scale` is non-finite or non-positive, or when the output
    /// exceeds [`DEFAULT_SUBTREE_CAPTURE_MAX_BYTES`]. Use [`Self::capture_el_with`] to pass an
    /// explicit crop `rect` or `max_bytes` cap, and `Pixels::to_rgba` / `Pixels::size` to inspect
    /// the returned bytes.
    pub fn capture_el<S: 'static>(
        &mut self,
        root: crate::El,
        size: (f32, f32),
        scale: f32,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.capture_el_with::<S>(root, size, SubtreeCaptureOptions::new().scale(scale), on_result);
    }

    /// Like [`Self::capture_el`], configured with [`SubtreeCaptureOptions`] (optional `scale`
    /// defaulting to the window's scale, optional `rect` crop in root-local points, and
    /// `max_bytes` budget).
    pub fn capture_el_with<S: 'static>(
        &mut self,
        root: crate::El,
        size: (f32, f32),
        options: SubtreeCaptureOptions,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            if let Some(s) = states.cast::<S>() { on_result(s, result, tx); }
        });
        self.push_capture_request(
            String::new(),
            SubtreeCaptureTarget::Detached { root: Box::new(root), size },
            Some(options),
            cb,
        );
    }

    /// [`Self::capture_el`] delivering the active state via [`StateAccess`](crate::StateAccess) so
    /// non-generic handlers can render detached element trees without naming `S`.
    pub fn capture_el_erased(
        &mut self,
        root: crate::El,
        size: (f32, f32),
        scale: f32,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        self.capture_el_with_erased(root, size, SubtreeCaptureOptions::new().scale(scale), on_result);
    }

    /// [`Self::capture_el_with`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can render detached element
    /// trees with [`SubtreeCaptureOptions`] without naming `S`.
    pub fn capture_el_with_erased(
        &mut self,
        root: crate::El,
        size: (f32, f32),
        options: SubtreeCaptureOptions,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            on_result(crate::states::StateAccess::new(states), result, tx);
        });
        self.push_capture_request(
            String::new(),
            SubtreeCaptureTarget::Detached { root: Box::new(root), size },
            Some(options),
            cb,
        );
    }

    fn push_subtree_capture<S: 'static>(
        &mut self,
        key: impl Into<String>,
        options: Option<SubtreeCaptureOptions>,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        let key = key.into();
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            if let Some(s) = states.cast::<S>() { on_result(s, result, tx); }
        });
        self.push_capture_request(key.clone(), SubtreeCaptureTarget::Key(key), options, cb);
    }

    fn push_subtree_capture_erased(
        &mut self,
        key: impl Into<String>,
        options: Option<SubtreeCaptureOptions>,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        let key = key.into();
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            on_result(crate::states::StateAccess::new(states), result, tx);
        });
        self.push_capture_request(key.clone(), SubtreeCaptureTarget::Key(key), options, cb);
    }

    fn push_capture_request(
        &mut self,
        key: String,
        target: SubtreeCaptureTarget,
        options: Option<SubtreeCaptureOptions>,
        cb: SubtreeCaptureFn,
    ) {
        // Latch before enqueueing so Thin LTO strips subtree readback when unused.
        crate::el::used::mark_subtree_capture();
        self.cold_mut().subtree_captures.push(SubtreeCaptureRequest {
            key,
            options,
            payload: Rc::new(Cell::new(Some((target, cb)))),
        });
    }
}