//! Built-in streaming-edge presets for [`super::StreamEdge`] (research/18 §1).
use super::StreamEdge;

pub const FEATHER: StreamEdge = StreamEdge {
    name: "feather",
    mask_max: 24.0,
    floor: 0.0,
    shrink: 300.0,
    catch_up: 1.0,
    duration: 1.0,
    clip: true,
    overflow: false,
    word_fade: 0.10,
    line_lag: true,
    trail: 0.0,
    accel: 0.0,
};
pub const FAST_FEATHER: StreamEdge = StreamEdge {
    name: "fast-feather",
    mask_max: 12.0,
    floor: 6.0,
    shrink: 4.0 * 60.0,
    catch_up: 2.4,
    duration: 0.55,
    clip: true,
    overflow: false,
    word_fade: 0.18,
    line_lag: true,
    trail: 0.0,
    accel: 0.0,
};
pub const NO_MASK: StreamEdge = StreamEdge {
    name: "no-mask",
    mask_max: 0.0,
    floor: 0.0,
    shrink: 28.0 * 60.0,
    catch_up: 1.0,
    duration: 1.0,
    clip: false,
    overflow: false,
    word_fade: 0.0,
    line_lag: true,
    trail: 0.0,
    accel: 0.0,
};
pub const WORD_FADE: StreamEdge = StreamEdge {
    name: "word-fade",
    mask_max: 0.0,
    floor: 0.0,
    shrink: 28.0 * 60.0,
    catch_up: 1.0,
    duration: 1.0,
    clip: false,
    overflow: false,
    word_fade: 0.36,
    line_lag: true,
    trail: 0.0,
    accel: 0.0,
};
pub const ALL: [StreamEdge; 4] = [FEATHER, FAST_FEATHER, NO_MASK, WORD_FADE];