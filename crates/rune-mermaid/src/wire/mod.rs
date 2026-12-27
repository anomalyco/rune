//! Versioned `MD01` binary wire protocol shared between the browser `wasm32` host (`wasm_host.rs`)
//! and the `mermaid.wasm` guest (`tools/mermaid-wasm`), with strict bounds, UTF-8, float-finiteness,
//! index, and trailing-byte validation.

mod decode;
mod encode;
#[cfg(test)]
mod tests;
#[allow(dead_code)]
pub(crate) mod worker;

use crate::compat::Color;

use crate::DiagramStyle;
use crate::canvas::Scene;
use crate::canvas::model::Hover;
use crate::error::MermaidError;
use crate::steady_mem::SteadyMemory;

#[allow(dead_code, unused_imports)]
pub(crate) use decode::{decode_scene_result, decode_style_request, decode_svg_result};
#[allow(dead_code, unused_imports)]
pub(crate) use encode::{encode_scene_result, encode_style_request, encode_svg_result};

/// Magic prefix identifying version 1 of the Mermaid binary wire format.
pub(crate) const WIRE_MAGIC: [u8; 4] = *b"MD01";
/// Magic prefix identifying version 2 style requests with custom `FlowchartGeometry` or scenes with route cuts.
pub(crate) const WIRE_MAGIC_V2: [u8; 4] = *b"MD02";

/// Scene with exact routed ports and shaft provenance.
pub(crate) const WIRE_MAGIC_V3: [u8; 4] = *b"MD03";

pub(crate) const KIND_STYLE_REQ: u8 = 1;
pub(crate) const KIND_SCENE_RES: u8 = 2;
pub(crate) const KIND_SVG_RES: u8 = 3;

/// `render_scene` flag: execute inside `steady::build` and return updated [`SteadyMemory`].
#[allow(dead_code)]
pub(crate) const FLAG_GROWING: u32 = 1 << 0;
/// `render_scene` flag: also serialize raw `Scene::ops` (used in round-trip tests; omitted on the
/// normal browser `wasm32` render path to avoid duplicating geometry already stored in `pieces`).
#[allow(dead_code)]
pub(crate) const FLAG_INCLUDE_OPS: u32 = 1 << 1;
/// `render_scene` flag: retain and reuse `SteadyMemory` inside the guest's 8-slot LRU cache
/// keyed by `(FenceKey, font_epoch)` instead of round-tripping `SteadyMemory` over the wire.
#[allow(dead_code)]
pub(crate) const FLAG_USE_FENCE_SLOT: u32 = 1 << 2;
/// `render_scene` flag: clear any existing guest `SteadyMemory` slot for `FenceKey` before
/// running this growing build (used when a fence's source was rewritten rather than appended).
#[allow(dead_code)]
pub(crate) const FLAG_RESET_FENCE_SLOT: u32 = 1 << 3;
/// `render_svg` flag: wrap the emitted SVG in the rounded surface card frame.
#[allow(dead_code)]
pub(crate) const FLAG_SVG_FRAMED: u32 = 1 << 0;

/// Maximum UTF-8 Mermaid source size accepted across the host/guest boundary (512 KiB).
#[allow(dead_code)]
pub(crate) const MAX_SRC_BYTES: usize = 512 * 1024;
/// Maximum encoded style + optional `SteadyMemory` request size (2 MiB + 4 KiB).
#[allow(dead_code)]
pub(crate) const MAX_STYLE_BYTES: usize = 2 * 1024 * 1024 + 4 * 1024;
/// Maximum encoded output payload returned by `render_scene` or `render_svg` (16 MiB).
pub(crate) const MAX_WIRE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum byte length of a single string field (label, key, title, diagram name, statement).
pub(crate) const MAX_STR_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PIECES: usize = 16_384;
pub(crate) const MAX_LABELS: usize = 16_384;
pub(crate) const MAX_HOVERS: usize = 16_384;
pub(crate) const MAX_OPS: usize = 131_072;
pub(crate) const MAX_POINTS_PER_OP: usize = 65_536;
pub(crate) const MAX_TOTAL_POINTS: usize = 2_000_000;
pub(crate) const MAX_PATH_COMMANDS: usize = 65_536;
pub(crate) const MAX_CODE_RANGES: usize = 4_096;
pub(crate) const MAX_HOVER_LABELS: usize = 4_096;
pub(crate) const MAX_STEADY_LAYOUTS: usize = 256;
pub(crate) const MAX_STEADY_NODES: usize = 4_096;
pub(crate) const MAX_STEADY_RANK: usize = 4_096;
#[allow(dead_code)]
pub(crate) const MAX_MEASURED_LINES: usize = 4_096;

/// Failure returned when encoding or decoding an `MD01` wire payload violates schema or limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireError {
    BadMagic,
    BadKind,
    Truncated,
    TrailingBytes,
    InvalidTag,
    NonFiniteFloat,
    NegativeDimension,
    NonPositiveScale,
    InvalidUtf8,
    InvalidCodeRange,
    InvalidLabelIndex,
    LimitExceeded,
}

/// Decoded request parameters sent from host to guest for `render_scene` and `render_svg`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StyleRequest {
    pub style: DiagramStyle,
    /// Owned font family list when `style.font.family` was `Family::Named(name)` on the host.
    pub family_name: Option<String>,
    pub hover: Option<(Hover, Color)>,
    pub prev_steady: Option<SteadyMemory>,
}

/// Decoded response returned from guest `render_scene` to the host.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SceneWireResponse {
    pub result: Result<Scene, MermaidError>,
    pub steady: Option<SteadyMemory>,
}
