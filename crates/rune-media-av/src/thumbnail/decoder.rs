//! Pluggable single-pass GOP thumbnail decoder contract.

use super::ThumbnailStripError;
use super::cache::{ThumbnailAssetId, ThumbnailQuality};
use super::gop::GopIndex;
use super::request::StripCancelToken;
use super::sizing::{ThumbnailLayout, ThumbnailSizeSpec};
use crate::clock::RationalTime;
use crate::frame::{DisplayGeometry, VideoFrame};

/// One GOP-scoped decode request issued by [`super::ThumbnailStripPool`] to a
/// [`GopDecoderSession`].
///
/// `targets` is guaranteed non-empty and sorted strictly ascending so the decoder performs a
/// single seek to `seek_pts` and walks forward through the GOP once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GopDecodeRequest {
    /// Asset / take identifier being decoded.
    pub asset_id: ThumbnailAssetId,
    /// Leading keyframe presentation timestamp to seek to once.
    pub seek_pts: RationalTime,
    /// Exclusive upper bound (start of the next GOP), if known.
    pub next_keyframe_pts: Option<RationalTime>,
    /// Strictly ascending target presentation timestamps within this GOP.
    pub targets: Vec<RationalTime>,
    /// Requested upright thumbnail sizing specification.
    pub size_spec: ThumbnailSizeSpec,
    /// When `true`, the decoder may emit a fast [`ThumbnailQuality::KeyframePreview`] frame (for
    /// example right after decoding the leading I-frame at `seek_pts`) before delivering exact
    /// inter-frame targets.
    pub emit_keyframe_preview: bool,
}

/// One decoded thumbnail frame produced by [`GopDecoderSession::decode_gop_batch`].
#[derive(Clone, Debug)]
pub struct DecodedThumbnail {
    /// Target presentation timestamp this frame satisfies.
    ///
    /// For a GOP-wide progressive keyframe preview, setting `requested_pts` to
    /// `request.seek_pts` and `quality` to [`ThumbnailQuality::KeyframePreview`] lets the pool
    /// fan the preview out (zero-copy via [`VideoFrame`] clone) to every still-pending target slot
    /// in the GOP.
    pub requested_pts: RationalTime,
    /// Actual presentation timestamp of the decoded picture.
    pub actual_pts: RationalTime,
    /// Refcounted downscaled [`VideoFrame`].
    pub frame: VideoFrame,
    /// Resolved upright [`ThumbnailLayout`] derived from the source [`DisplayGeometry`].
    pub layout: ThumbnailLayout,
    /// Progressive quality tier of this decoded picture.
    pub quality: ThumbnailQuality,
}

/// Stateful per-asset decoder session able to decode all targets in a GOP during a single forward
/// pass.
pub trait GopDecoderSession: Send {
    /// Returns the stream's keyframe/GOP index used by [`super::plan_gop_batches`].
    fn gop_index(&self) -> GopIndex;

    /// Returns the stream's normalized [`DisplayGeometry`] (coded dimensions, clean-aperture crop,
    /// sample aspect ratio, and rotation/flip).
    fn source_geometry(&self) -> DisplayGeometry;

    /// Seeks once to `request.seek_pts` and decodes all `request.targets` in a single forward
    /// pass, invoking `on_frame` as each progressive preview or exact frame lands.
    ///
    /// Implementations should poll `cancel.is_cancelled()` between decoded frames and return
    /// `Err(ThumbnailStripError::Cancelled)` (or `Ok(())`) promptly once cancelled.
    fn decode_gop_batch(
        &mut self,
        request: &GopDecodeRequest,
        cancel: &StripCancelToken,
        on_frame: &mut dyn FnMut(DecodedThumbnail),
    ) -> Result<(), ThumbnailStripError>;
}

/// Factory opening [`GopDecoderSession`] instances for [`super::ThumbnailStripPool`] workers.
pub trait GopDecoderFactory: Send + Sync {
    /// Opens a fresh [`GopDecoderSession`] for `asset_id`.
    fn open(
        &self,
        asset_id: ThumbnailAssetId,
    ) -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError>;
}

impl<F> GopDecoderFactory for F
where
    F: Fn(ThumbnailAssetId) -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError>
        + Send
        + Sync,
{
    fn open(
        &self,
        asset_id: ThumbnailAssetId,
    ) -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
        self(asset_id)
    }
}