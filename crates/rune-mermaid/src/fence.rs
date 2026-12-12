//! A [`FenceId`] names one ````mermaid```` fence across the frames of a stream, so its last
//! good drawing can hold while newer complete lines draw nothing.
//!
//! [`render_streaming`](crate::render_streaming) draws each frame's complete lines on their own.
//! Applied to a fence, that means a complete line which reads into no drawing at all (a diagram
//! grown past `DiagramStyle::max_items`, say) leaves nothing to paint where a card was: the
//! holder blinks empty for a frame, and a closing fence then shows the source. Passing the
//! fence's identity to [`try_render_streaming_fence`] instead keeps the last drawing that did
//! paint, at its size and with its keys, until a later line draws again, the fence closes, or the
//! stream ends.

use rune::{Color, El};

use crate::canvas::fences;
use crate::{DiagramStyle, Hover, MermaidError};

/// Identity of one fence across the frames of a stream: the document (or source part) it sits
/// in, its index among that document's code blocks, and where its source begins.
///
/// The same document may hold several fences; the same offset in two documents is two fences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FenceId {
    /// The document or source part the fence is drawn in, stable while it streams.
    pub document: u64,
    /// The fence's index among the document's code blocks, in document order.
    pub index: usize,
    /// The fence's source start offset in that document, when known.
    pub offset: usize,
}

/// What an open, streaming fence drew this frame.
#[non_exhaustive]
pub struct FenceDrawing {
    /// The card: this frame's complete lines, or the last drawing they could not paint.
    pub el: El,
    /// Whether `el` is the fence's last good drawing, held over complete lines that drew nothing.
    pub held: bool,
}

/// Draws one open, streaming fence from `src` (its complete lines: no unfinished trailing line),
/// held to the last build of the same `fence`.
///
/// Returns the fence's last good drawing, marked `held`, when `src`'s complete lines draw
/// nothing, and [`Err`] when they draw nothing and no drawing was painted before. The caller
/// still decides what an open fence that has never drawn shows: [`may_draw`](crate::may_draw)
/// holds a quiet line of room for a supported header, and an unsupported one shows its source.
pub fn try_render_streaming_fence(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
    fence: FenceId,
) -> Result<FenceDrawing, MermaidError> {
    let hover = (hover != Hover::Off).then_some((hover, color));
    let (scene, held) = fences::growing_fence(fence, src, style, hover);
    let scene = scene?;
    Ok(FenceDrawing {
        el: scene.el(style, true),
        held,
    })
}

/// Forgets what `fence` held: its closing line arrived, its stream ended, or it unmounted. The
/// next `fence` drawn under the same identity starts over, drawing its own lines or none.
pub fn forget_fence(fence: FenceId) {
    fences::forget_fence(fence);
}
