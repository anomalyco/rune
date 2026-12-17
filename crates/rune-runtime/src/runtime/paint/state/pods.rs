//! Plain-old-data and marker types stored directly on [`PaintState`](super::PaintState) so core
//! `rune-runtime` never depends on the paint modules moving into `crates/rune-runtime-paint`.

use rune_motion::NodeId;

use crate::DotCycle;
use crate::color::Color;
use crate::pixels::Held;

/// Still image placed by the current node's `El::pixels`, consumed by `keep_painted`.
#[derive(Clone, Copy, Default)]
#[doc(hidden)]
pub enum NodeImage {
    #[default]
    None,
    Held(Held),
    Unkeepable,
}

/// Frame-continuation marker returned when scale settling or pixel snapping needs another paint.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct AnotherFrame;

/// One visible, unobstructed [`crate::DotCycle`] element eligible for platform Core Animation
/// offload, in physical device pixels and paint order.
#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct HostDotCycleDraw {
    /// Stable element identity across frames while mounted.
    #[doc(hidden)]
    pub id: NodeId,
    /// Element rect `[x, y, w, h]` from the window's top left in physical device pixels.
    #[doc(hidden)]
    pub rect: [f32; 4],
    /// Effective rectangular clip `[x, y, w, h]` in physical device pixels (already intersected
    /// with ancestor clips and the window viewport).
    #[doc(hidden)]
    pub clip: [f32; 4],
    /// Base sRGB ink colour (`Color`).
    #[doc(hidden)]
    pub color: Color,
    /// Element opacity multiplier (`1.0` for eligible layers).
    #[doc(hidden)]
    pub opacity: f32,
    /// Continuous corner curve (`El::continuous_corners`).
    #[doc(hidden)]
    pub continuous: bool,
    /// Mirror dots horizontally inside a right-to-left layout flow.
    #[doc(hidden)]
    pub mirror_x: bool,
    /// Dot grid definition (view box, static dots slice, cycle curves).
    #[doc(hidden)]
    pub spec: DotCycle,
}

impl HostDotCycleDraw {
    /// Converts physical device pixels to window points using `scale` (`RuntimeCore::window_scale`).
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), target_os = "macos")),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)]
    pub fn points(&self, scale: f32) -> ([f64; 4], [f64; 4]) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|v| f64::from(v) / s),
        )
    }
}

/// Pending Core Animation offload candidate recorded during the paint walk before later
/// overlapping instances (modals, popups, tooltips, sticky headers, drag previews) have painted.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[derive(Clone)]
#[doc(hidden)]
pub struct CaDotCandidate {
    #[doc(hidden)]
    pub node: usize,
    #[doc(hidden)]
    pub id: NodeId,
    /// Instance index right after this node's own non-dot instances; every later primitive sits
    /// at `>= after_instance`.
    #[doc(hidden)]
    pub after_instance: usize,
    /// Eligible retained layers already captured before this candidate during `build()`.
    #[doc(hidden)]
    pub retained_slot: usize,
    #[doc(hidden)]
    pub rect: [f32; 4],
    #[doc(hidden)]
    pub visible_edges: [f32; 4],
    #[doc(hidden)]
    pub content_clip: [f32; 4],
    #[doc(hidden)]
    pub packed_fade: [u32; 4],
    #[doc(hidden)]
    pub color: Color,
    #[doc(hidden)]
    pub opacity: f32,
    #[doc(hidden)]
    pub srgb: bool,
    #[doc(hidden)]
    pub continuous: bool,
    #[doc(hidden)]
    pub mirror_x: bool,
    #[doc(hidden)]
    pub mark: u32,
    #[doc(hidden)]
    pub wakes: bool,
    #[doc(hidden)]
    pub node_time_scale: f32,
    #[doc(hidden)]
    pub spec: DotCycle,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl CaDotCandidate {
    /// Converts this unobstructed candidate into the host draw emitted for Core Animation offload.
    #[inline]
    #[doc(hidden)]
    pub fn to_host_draw(&self) -> HostDotCycleDraw {
        let v = self.visible_edges;
        HostDotCycleDraw {
            id: self.id,
            rect: self.rect,
            clip: [v[0], v[1], (v[2] - v[0]).max(0.0), (v[3] - v[1]).max(0.0)],
            color: self.color,
            opacity: self.opacity,
            continuous: self.continuous,
            mirror_x: self.mirror_x,
            spec: self.spec,
        }
    }
}

/// Lean stub candidate stored in [`PaintState::ca_dot_candidates`](super::PaintState::ca_dot_candidates)
/// when compiled without `retained-paint`.
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[derive(Clone)]
#[doc(hidden)]
pub struct CaDotCandidate {
    #[doc(hidden)]
    pub after_instance: usize,
}
